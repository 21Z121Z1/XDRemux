"""Compare monocular relative depth with an OPPO photo's recorded disparity."""

import argparse
import json
import shutil
import subprocess
import tempfile
from pathlib import Path

import numpy as np
from PIL import Image

from .probe import DEPTH_SHA256, infer_relative_depth, load_preview, sha256


def ranks(values: np.ndarray) -> np.ndarray:
    _, groups, counts = np.unique(values, return_inverse=True, return_counts=True)
    return (np.cumsum(counts) - (counts - 1) * 0.5)[groups]


def compare_depth(photo: Path, writer: Path, model: Path, threads: int) -> dict:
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
        # OPPO stores the disparity in the unblurred JPEG's coded coordinates.
        # Applying EXIF to only one surface would transpose the comparison.
        preview = load_preview((root / "source.jpg").read_bytes(), display_upright=False)
        if width * preview.height != height * preview.width:
            raise ValueError("producer disparity and source JPEG do not share a coded aspect")
        recorded = np.fromfile(root / "disparity.f16", dtype="<f2").reshape(height, width)
        recorded = recorded.astype(np.float32)
        if not np.isfinite(recorded).all() or not np.isfinite(span) or span <= 0:
            raise ValueError("invalid recorded disparity")
        raw = infer_relative_depth(model, preview, threads)
        inferred = np.asarray(Image.fromarray(raw).resize((width, height), Image.Resampling.BILINEAR))
        if min(np.ptp(recorded), np.ptp(inferred)) <= 0:
            raise ValueError("constant disparity gives undefined rank correlation")
        rank_correlation = np.corrcoef(ranks(inferred.ravel()), ranks(recorded.ravel()))[0, 1]
        rows, columns = np.ogrid[:height, :width]
        fit = (columns // 64 + rows // 64) % 2 == 0
        if fit.all() or not np.ptp(inferred[fit]) > 0:
            raise ValueError("insufficient spatial variation for the within-photo fit")
        slope, offset = np.linalg.lstsq(
            np.column_stack([inferred[fit], np.ones(np.count_nonzero(fit))]), recorded[fit], rcond=None,
        )[0]
        residual = (slope * inferred[~fit] + offset - recorded[~fit]) / span
        return {
            "source_sha256": sha256(source),
            "model_sha256": DEPTH_SHA256,
            "coordinates": "coded orientation of the unblurred OPPO source JPEG",
            "producer_focus_disparity": header["focus_disparity"],
            "producer_focus_xmp_sha256": sha256(root / "focus.xmp"),
            "source_size": list(preview.size),
            "reference_size": [width, height],
            "model_size": list(raw.shape[::-1]),
            "spearman": float(rank_correlation),
            "within_photo_affine_slope": float(slope),
            "within_photo_affine_offset": float(offset),
            "held_out_64px_block_mae_fraction_of_span": float(np.abs(residual).mean()),
        }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("photo", type=Path)
    parser.add_argument("--heif-writer", required=True, type=Path)
    parser.add_argument("--depth-model", required=True, type=Path)
    parser.add_argument("--threads", type=int, default=2)
    args = parser.parse_args()
    if args.threads < 1:
        parser.error("--threads must be positive")
    print(json.dumps(compare_depth(args.photo, args.heif_writer, args.depth_model, args.threads),
                     indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
