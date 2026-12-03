"""Run portable inference on an orientation-correct SDR photo preview."""

import argparse
import hashlib
import io
import json
import shutil
import subprocess
import tempfile
from pathlib import Path

import numpy as np
import onnxruntime as ort
from PIL import Image, ImageCms, ImageOps

SEGMENTATION_SHA256 = "3e5c18a4be395f16646438d54c42377ddc202edfa33d5eced0c9506de75c44c2"
DEPTH_SHA256 = "afb6a5c28f3b6bf1618c6e43f02073ef9dfdc70e937502d51603e57b0a1df10c"
SELFIE_SHA256 = "c6748b1253a99067ef71f7e26ca71096cd449baefa8f101900ea23016507e0e0"
RVM_SHA256 = "88d4531297118f595bf2fd60f6f566aec2e559393802d1f436c380f0cbbd2828"
ADE_ROLES = {"person": 12, "sky": 2}


def sha256(path: Path) -> str:
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def load_preview(encoded: bytes) -> Image.Image:
    with Image.open(io.BytesIO(encoded)) as image:
        upright = ImageOps.exif_transpose(image)
        if upright.mode != "RGB":
            raise ValueError("provide an RGB SDR preview of the source photo")
        profile = upright.info.get("icc_profile")
        if profile:
            return ImageCms.profileToProfile(
                upright, ImageCms.ImageCmsProfile(io.BytesIO(profile)),
                ImageCms.createProfile("sRGB"), outputMode="RGB",
            )
        return upright


def onnx_session(model: Path, digest: str, threads: int) -> ort.InferenceSession:
    if sha256(model) != digest:
        raise ValueError(f"unexpected ONNX checkpoint bytes: {model}")
    options = ort.SessionOptions()
    options.intra_op_num_threads = threads
    return ort.InferenceSession(str(model), options, providers=["CPUExecutionProvider"])


def inference(model: Path, digest: str, preview: Image.Image, size: tuple[int, int],
              resample: Image.Resampling, output: str, threads: int) -> np.ndarray:
    session = onnx_session(model, digest, threads)
    pixels = np.asarray(preview.resize(size, resample), dtype=np.float32) / 255
    mean = np.array([0.485, 0.456, 0.406], dtype=np.float32)
    std = np.array([0.229, 0.224, 0.225], dtype=np.float32)
    tensor = np.ascontiguousarray(((pixels - mean) / std).transpose(2, 0, 1)[None])
    values, = session.run([output], {"pixel_values": tensor})
    if values.shape[0] != 1 or not np.isfinite(values).all():
        raise ValueError(f"invalid inference output: {output}")
    return values[0]


def rvm_person_alpha(model: Path, preview: Image.Image, grid: tuple[int, int],
                     threads: int) -> np.ndarray:
    session = onnx_session(model, RVM_SHA256, threads)
    pixels = np.asarray(preview.resize(grid, Image.Resampling.BILINEAR), dtype=np.float32) / 255
    frame = np.ascontiguousarray(pixels.transpose(2, 0, 1)[None])
    # Every photo starts with empty recurrent state. The full-grid refinement
    # sees the original aspect ratio at a bounded inference size.
    zero = np.zeros((1, 1, 1, 1), dtype=np.float32)
    alpha, = session.run(["pha"], {
        "src": frame,
        "r1i": zero,
        "r2i": zero,
        "r3i": zero,
        "r4i": zero,
        "downsample_ratio": np.array([min(1, 512 / max(grid))], dtype=np.float32),
    })
    if alpha.shape != (1, 1, grid[1], grid[0]) or not np.isfinite(alpha).all():
        raise ValueError(f"invalid RVM alpha: {alpha.shape}")
    return alpha[0, 0]


def fitted_size(width: int, height: int, limit: int) -> tuple[int, int]:
    scale = min(1, limit / max(width, height))
    return max(1, round(width * scale)), max(1, round(height * scale))


def selfie_probabilities(model: Path, preview: Image.Image,
                         grid: tuple[int, int]) -> dict[str, np.ndarray]:
    import mediapipe as mp

    if sha256(model) != SELFIE_SHA256:
        raise ValueError(f"unexpected Selfie Multiclass checkpoint bytes: {model}")
    vision = mp.tasks.vision
    options = vision.ImageSegmenterOptions(
        base_options=mp.tasks.BaseOptions(model_asset_path=str(model)),
        output_confidence_masks=True,
        output_category_mask=False,
    )
    pixels = np.asarray(preview.resize(grid, Image.Resampling.BILINEAR))
    image = mp.Image(image_format=mp.ImageFormat.SRGB, data=pixels)
    with vision.ImageSegmenter.create_from_options(options) as segmenter:
        labels = ["background", "hair", "body-skin", "face-skin", "clothes", "others"]
        if segmenter.labels != labels:
            raise ValueError(f"unexpected Selfie Multiclass labels: {segmenter.labels}")
        result = segmenter.segment(image)
        masks = result.confidence_masks
        if masks is None or len(masks) != len(labels):
            raise ValueError("incomplete Selfie Multiclass output")
        scores = np.stack([mask.numpy_view().reshape(grid[::-1]) for mask in masks])
        if not np.isfinite(scores).all():
            raise ValueError("nonfinite Selfie Multiclass scores")
        return {"hair": scores[1], "skin": scores[2] + scores[3]}


def save_observations(photo: Path, output: Path, models: Path, threads: int,
                      human_attributes: bool, person_model: str = "segformer") -> None:
    if output.exists():
        raise FileExistsError(output)
    encoded = photo.read_bytes()
    preview = load_preview(encoded)
    grid = fitted_size(*preview.size, 1024)
    logits = inference(
        models / "segmentation.onnx", SEGMENTATION_SHA256, preview, (512, 512),
        Image.Resampling.BILINEAR, "logits", threads,
    )
    if logits.shape != (150, 128, 128):
        raise ValueError(f"unexpected ADE20K logits shape: {logits.shape}")
    weights = np.exp(logits - logits.max(axis=0))
    mass = weights.sum(axis=0)
    probabilities = {role: weights[index] / mass for role, index in ADE_ROLES.items()}
    model_hashes = {"segmentation": SEGMENTATION_SHA256, "depth": DEPTH_SHA256}
    if person_model == "rvm":
        probabilities["person"] = rvm_person_alpha(models / "person_rvm.onnx", preview, grid, threads)
        model_hashes["person"] = RVM_SHA256
    if human_attributes:
        probabilities.update(selfie_probabilities(
            models / "selfie_multiclass.tflite", preview, grid,
        ))
        model_hashes["human_attributes"] = SELFIE_SHA256
    # Bound the long side for CPU use on panoramas and respect the 14-pixel patch grid.
    depth_size = tuple(max(14, 14 * round(side / 14))
                       for side in fitted_size(*preview.size, 518))
    depth = inference(
        models / "depth.onnx", DEPTH_SHA256, preview, depth_size,
        Image.Resampling.BICUBIC, "predicted_depth", threads,
    )
    if depth.shape != depth_size[::-1] or float(np.ptp(depth)) <= 0:
        raise ValueError(f"unexpected or flat relative depth observation: {depth.shape}")

    with tempfile.TemporaryDirectory(prefix=".observations-", dir=output.parent) as staging:
        directory = Path(staging) / "result"
        directory.mkdir()
        observations = {}
        for role, probability in probabilities.items():
            samples = np.asarray(
                Image.fromarray(probability).resize(grid, Image.Resampling.BILINEAR)
            )
            mask = np.rint(np.clip(samples, 0, 1) * 255).astype(np.uint8)
            path = directory / f"{role}.png"
            Image.fromarray(mask).save(path)
            observations[role] = {
                "file": path.name, "width": grid[0], "height": grid[1],
                "encoding": "L8 alpha matte" if role == "person" and person_model == "rvm"
                else "L8 class probability",
                "sha256": sha256(path),
            }
        path = directory / "relative_inverse_depth.npy"
        np.save(path, depth.astype("<f4", copy=False), allow_pickle=False)
        observations["relative_inverse_depth"] = {
            "file": path.name, "width": depth_size[0], "height": depth_size[1],
            "encoding": "float32 relative inverse depth (larger is nearer)",
            "sha256": sha256(path),
        }
        manifest = {
            "schema_version": 1,
            "preview_sha256": hashlib.sha256(encoded).hexdigest(),
            "preview_size": list(preview.size),
            "coordinates": "display upright, top-left origin, full image extent",
            "onnxruntime": ort.__version__,
            "model_sha256": model_hashes,
            "observations": observations,
        }
        (directory / "observations.json").write_text(
            json.dumps(manifest, indent=2) + "\n", encoding="utf-8",
        )
        # An existing completed bundle is nonempty, so rename cannot replace it.
        directory.rename(output)


def build_heif_candidate(photo: Path, output: Path, writer: Path, models: Path,
                         threads: int, human_attributes: bool, person_model: str) -> None:
    if output.exists():
        raise FileExistsError(output)
    with tempfile.TemporaryDirectory(prefix=".photo-mattes-", dir=output.parent) as staging:
        work = Path(staging)
        source = work / "source.heic"
        shutil.copyfile(photo, source)
        writer = writer.resolve()
        preview = work / "preview.ppm"
        subprocess.run([writer, "preview", source, preview], check=True, timeout=180)
        result = work / "result"
        save_observations(preview, result, models, threads, human_attributes, person_model)

        manifest_path = result / "observations.json"
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        raw = work / "mattes"
        raw.mkdir()
        roles = []
        grid = None
        for role in ("person", "sky", "skin", "hair"):
            observation = manifest["observations"].get(role)
            if observation is None:
                continue
            with Image.open(result / observation["file"]) as mask:
                if mask.mode != "L" or mask.size != (observation["width"], observation["height"]):
                    raise ValueError(f"invalid L8 samples for {role}")
                if grid is not None and mask.size != grid:
                    raise ValueError("inferred masks use different display grids")
                grid = mask.size
                (raw / f"{role}.l8").write_bytes(mask.tobytes())
            roles.append(role)
        if grid is None:
            raise ValueError("no inferred mattes for the HEIF candidate")
        (raw / "mattes.json").write_text(json.dumps({
            "width": grid[0], "height": grid[1], "roles": roles,
        }), encoding="utf-8")
        candidate = result / "semantic-candidate.heic"
        subprocess.run([writer, "assemble", source, raw, candidate], check=True, timeout=180)
        manifest["heif_candidate"] = {
            "file": candidate.name,
            "sha256": sha256(candidate),
            "source_sha256": sha256(source),
            "mattes": roles,
        }
        manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
        result.rename(output)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("photo", type=Path, help="RGB SDR preview, or HDR HEIF with --heif-writer")
    parser.add_argument("--models", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--heif-writer", type=Path, help="path to the Rust portable_photo_mattes example")
    parser.add_argument("--human-attributes", action="store_true",
                        help="also estimate hair and skin with MediaPipe")
    parser.add_argument("--person-model", choices=("segformer", "rvm"), default="segformer")
    parser.add_argument("--threads", type=int, default=2)
    args = parser.parse_args()
    if args.threads < 1:
        parser.error("--threads must be positive")
    if args.heif_writer:
        build_heif_candidate(args.photo, args.output, args.heif_writer, args.models, args.threads,
                             args.human_attributes, args.person_model)
    else:
        save_observations(args.photo, args.output, args.models, args.threads, args.human_attributes,
                          args.person_model)


if __name__ == "__main__":
    main()
