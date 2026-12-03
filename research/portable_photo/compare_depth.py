"""Compare monocular relative depth with an OPPO photo's recorded disparity."""

import argparse
import io
import json
import shutil
import subprocess
import tempfile
from dataclasses import dataclass
from itertools import permutations
from pathlib import Path

import numpy as np
import onnxruntime as ort
from PIL import Image

from .probe import DEPTH_SHA256, imagenet_tensor, infer_relative_depth, load_preview, onnx_session, sha256

METRIC_INDOOR_SHA256 = "573938dbaa0f3c8fb56bf32b89292821155f34ad0c8ed0dc256e49944058db03"
DISPLAY_TO_CODED = {
    1: None,
    2: Image.Transpose.FLIP_LEFT_RIGHT,
    3: Image.Transpose.ROTATE_180,
    4: Image.Transpose.FLIP_TOP_BOTTOM,
    5: Image.Transpose.TRANSPOSE,
    6: Image.Transpose.ROTATE_90,
    7: Image.Transpose.TRANSVERSE,
    8: Image.Transpose.ROTATE_270,
}


@dataclass(frozen=True)
class MetricDisparityFit:
    inverse: np.ndarray
    recorded: np.ndarray
    observed_span: float
    slope: float
    offset: float


def ranks(values: np.ndarray) -> np.ndarray:
    _, groups, counts = np.unique(values, return_inverse=True, return_counts=True)
    return (np.cumsum(counts) - (counts - 1) * 0.5)[groups]


def compare_depth(photo: Path, writer: Path, model: Path, threads: int,
                  metric_session: ort.InferenceSession | None = None) -> tuple[dict, MetricDisparityFit | None]:
    with tempfile.TemporaryDirectory(prefix="xdremux-depth-") as workspace:
        root = Path(workspace)
        source = root / "portrait.heic"
        shutil.copyfile(photo, source)
        completed = subprocess.run(
            [writer.resolve(), "portrait-reference", source, root], check=True,
            text=True, stdout=subprocess.PIPE, timeout=180,
        )
        header = json.loads(completed.stdout)
        width, height, span = header["width"], header["height"], header["span"]
        encoded = (root / "source.jpg").read_bytes()
        with Image.open(io.BytesIO(encoded)) as source_jpeg:
            orientation = source_jpeg.getexif().get(274, 1)
            coded_width, coded_height = source_jpeg.size
        if orientation not in DISPLAY_TO_CODED or width * coded_height != height * coded_width:
            raise ValueError("producer disparity and source JPEG do not share a coded aspect")
        preview = load_preview(encoded)

        def coded_surface(samples: np.ndarray) -> np.ndarray:
            image = Image.fromarray(samples)
            transform = DISPLAY_TO_CODED[orientation]
            if transform is not None:
                image = image.transpose(transform)
            return np.asarray(image.resize((width, height), Image.Resampling.BILINEAR))

        recorded = np.fromfile(root / "disparity.f16", dtype="<f2").reshape(height, width)
        recorded = recorded.astype(np.float32)
        if not np.isfinite(recorded).all() or not np.isfinite(span) or span <= 0:
            raise ValueError("invalid recorded disparity")
        raw = infer_relative_depth(model, preview, threads)
        inferred = coded_surface(raw)
        if min(np.ptp(recorded), np.ptp(inferred)) <= 0:
            raise ValueError("constant disparity gives undefined rank correlation")
        recorded_ranks = ranks(recorded.ravel())
        rank_correlation = np.corrcoef(ranks(inferred.ravel()), recorded_ranks)[0, 1]
        rows, columns = np.ogrid[:height, :width]
        fit = (columns // 64 + rows // 64) % 2 == 0
        if fit.all() or not np.ptp(inferred[fit]) > 0:
            raise ValueError("insufficient spatial variation for the within-photo fit")
        slope, offset = np.linalg.lstsq(
            np.column_stack([inferred[fit], np.ones(np.count_nonzero(fit))]), recorded[fit], rcond=None,
        )[0]
        residual = (slope * inferred[~fit] + offset - recorded[~fit]) / span
        report = {
            "source_sha256": sha256(source),
            "model_sha256": DEPTH_SHA256,
            "coordinates": "coded orientation of the unblurred OPPO source JPEG",
            "inference_orientation": orientation,
            "producer_focus_disparity": header["focus_disparity"],
            "producer_focus_xmp_sha256": sha256(root / "focus.xmp"),
            "source_size": [coded_width, coded_height],
            "preview_size": list(preview.size),
            "reference_size": [width, height],
            "model_size": list(raw.shape[::-1]),
            "spearman": float(rank_correlation),
            "within_photo_affine_slope": float(slope),
            "within_photo_affine_offset": float(offset),
            "held_out_64px_block_mae_fraction_of_span": float(np.abs(residual).mean()),
        }
        metric = None
        if metric_session is not None:
            tensor = imagenet_tensor(preview, (518, 518), Image.Resampling.BICUBIC)
            depth, = metric_session.run(["depth"], {"image": tensor})
            if depth.shape != (1, 518, 518) or not np.isfinite(depth).all() or depth.min() <= 0:
                raise ValueError("metric model returned invalid depth in meters")
            inverse = coded_surface(1.0 / depth[0])
            if np.ptp(inverse) <= 0:
                raise ValueError("constant metric disparity gives undefined rank correlation")
            design = np.stack([inverse.ravel(), np.ones(inverse.size)], axis=1)
            slope, offset = np.linalg.lstsq(design, recorded.ravel(), rcond=None)[0]
            observed_span = float(np.ptp(recorded))
            report["metric_indoor"] = {
                "model_sha256": METRIC_INDOOR_SHA256,
                "depth_meters_p05_p95": np.percentile(depth, [5, 95]).tolist(),
                "inverse_depth_spearman": float(np.corrcoef(ranks(inverse.ravel()), recorded_ranks)[0, 1]),
                "direct_inverse_mae_fraction_of_observed_range": float(np.abs(inverse - recorded).mean() / observed_span),
                "within_photo_slope": float(slope),
                "within_photo_offset": float(offset),
            }
            metric = MetricDisparityFit(inverse, recorded, observed_span, float(slope), float(offset))
        return report, metric


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("photos", type=Path, nargs="+")
    parser.add_argument("--heif-writer", required=True, type=Path)
    parser.add_argument("--depth-model", required=True, type=Path)
    parser.add_argument("--metric-depth-model", type=Path, help="also compare the pinned indoor metric model")
    parser.add_argument("--threads", type=int, default=2)
    args = parser.parse_args()
    if args.threads < 1:
        parser.error("--threads must be positive")
    metric_session = None
    if args.metric_depth_model:
        metric_session = onnx_session(args.metric_depth_model, METRIC_INDOOR_SHA256, args.threads)
    comparisons = [
        compare_depth(photo, args.heif_writer, args.depth_model, args.threads, metric_session)
        for photo in args.photos
    ]
    reports, metrics = zip(*comparisons)
    if len(reports) == 1:
        output = reports[0]
    else:
        output = {"photos": reports}
        if metric_session is not None:
            output["metric_transfer"] = [
                {
                    "fitted_source_sha256": train_report["source_sha256"],
                    "tested_source_sha256": test_report["source_sha256"],
                    "mae_fraction_of_observed_range": float(
                        np.abs(train.slope * test.inverse + train.offset - test.recorded).mean()
                        / test.observed_span
                    ),
                }
                for (train_report, train), (test_report, test) in permutations(
                    (report, fit) for report, fit in zip(reports, metrics) if fit is not None
                )
            ]
    print(json.dumps(output, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
