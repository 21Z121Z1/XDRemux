"""Run portable inference on an orientation-correct SDR photo preview."""

import argparse
import hashlib
import io
import json
import platform
import tempfile
from dataclasses import dataclass
from pathlib import Path

import numpy as np
import onnxruntime as ort
from PIL import Image, ImageCms, ImageOps

SEGMENTATION_SHA256 = "3e5c18a4be395f16646438d54c42377ddc202edfa33d5eced0c9506de75c44c2"
DEPTH_SHA256 = "afb6a5c28f3b6bf1618c6e43f02073ef9dfdc70e937502d51603e57b0a1df10c"
SELFIE_SHA256 = "c6748b1253a99067ef71f7e26ca71096cd449baefa8f101900ea23016507e0e0"
PPHUMANSEG_SHA256 = "552d8a984054e59b5d773d24b9b12022b22046ceb2bbc4c9aaeaceb36a9ddf24"
U2NET_SKY_SHA256 = "ab9c34c64c3d821220a2886a4a06da4642ffa14d5b30e8d5339056a089aa1d39"
SIGLIP_SHA256 = "6f4f2d66dac783d6a72204961df627789fc559c98ab76f8ea36c4f6b1ba89058"
SIGLIP_TOKENIZER_SHA256 = "4a17c975210be5ab4c36b47d8dae4eefb866dbfb1e676e394aad85dc30a3ae08"
ADE_ROLES = {"person": 12, "sky": 2}
SCENE_PROMPTS = {
    "food": "a meal or food ready to eat",
    "sunset": "a sunset or sunrise",
    "indoor": "an indoor scene",
    "outdoor": "an outdoor scene",
}


@dataclass(frozen=True)
class InferenceOptions:
    models: Path
    threads: int
    human_attributes: bool
    person_model: str
    sky_model: str
    scene_classifier: bool


def sha256(path: Path) -> str:
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def checkpoint_bytes(path: Path, digest: str) -> bytes:
    payload = path.read_bytes()
    if hashlib.sha256(payload).hexdigest() != digest:
        raise ValueError(f"unexpected checkpoint bytes: {path}")
    return payload


def load_preview(encoded: bytes) -> Image.Image:
    with Image.open(io.BytesIO(encoded)) as image:
        preview = ImageOps.exif_transpose(image)
        if preview.mode != "RGB":
            raise ValueError("provide an RGB SDR preview of the source photo")
        profile = preview.info.get("icc_profile")
        if profile:
            return ImageCms.profileToProfile(
                preview, ImageCms.ImageCmsProfile(io.BytesIO(profile)),
                ImageCms.createProfile("sRGB"), outputMode="RGB",
            )
        return preview


def onnx_session(model: Path, digest: str, threads: int) -> ort.InferenceSession:
    options = ort.SessionOptions()
    options.intra_op_num_threads = threads
    return ort.InferenceSession(
        checkpoint_bytes(model, digest), options, providers=["CPUExecutionProvider"],
    )


def imagenet_tensor(preview: Image.Image, size: tuple[int, int],
                    resample: Image.Resampling) -> np.ndarray:
    pixels = np.asarray(preview.resize(size, resample), dtype=np.float32) / 255
    mean = np.array([0.485, 0.456, 0.406], dtype=np.float32)
    std = np.array([0.229, 0.224, 0.225], dtype=np.float32)
    return np.ascontiguousarray(((pixels - mean) / std).transpose(2, 0, 1)[None])


def inference(model: Path, digest: str, preview: Image.Image, size: tuple[int, int],
              resample: Image.Resampling, output: str, threads: int) -> np.ndarray:
    session = onnx_session(model, digest, threads)
    tensor = imagenet_tensor(preview, size, resample)
    values, = session.run([output], {"pixel_values": tensor})
    if values.shape[0] != 1 or not np.isfinite(values).all():
        raise ValueError(f"invalid inference output: {output}")
    return values[0]


def siglip_scene_logits(models: Path, preview: Image.Image, threads: int) -> dict[str, float]:
    from tokenizers import Tokenizer

    tokenizer_path = models / "siglip-tokenizer.json"
    tokenizer_bytes = checkpoint_bytes(tokenizer_path, SIGLIP_TOKENIZER_SHA256)
    tokenizer = Tokenizer.from_str(tokenizer_bytes.decode("utf-8"))
    tokenizer.enable_padding(length=64, pad_token="</s>", pad_id=1)
    prompts = tokenizer.encode_batch([f"This is a photo of {label}." for label in SCENE_PROMPTS.values()])
    tokens = np.array([prompt.ids for prompt in prompts], dtype=np.int64)
    view = preview.resize((224, 224), Image.Resampling.BICUBIC)
    pixels = np.asarray(view, dtype=np.float32) / 127.5 - 1.0
    session = onnx_session(models / "siglip.onnx", SIGLIP_SHA256, threads)
    logits, = session.run(["logits_per_image"], {
        "input_ids": tokens,
        "pixel_values": np.ascontiguousarray(pixels.transpose(2, 0, 1)[None]),
    })
    if logits.shape != (1, len(SCENE_PROMPTS)) or not np.isfinite(logits).all():
        raise ValueError(f"invalid SigLIP scene logits: {logits.shape}")
    return dict(zip(SCENE_PROMPTS, map(float, logits[0]), strict=True))


def fitted_size(width: int, height: int, limit: int) -> tuple[int, int]:
    scale = min(1, limit / max(width, height))
    return max(1, round(width * scale)), max(1, round(height * scale))


def infer_relative_depth(model: Path, preview: Image.Image, threads: int) -> np.ndarray:
    # Bound the long side for CPU use on panoramas and respect the 14-pixel patch grid.
    size = tuple(max(14, 14 * round(side / 14)) for side in fitted_size(*preview.size, 518))
    depth = inference(model, DEPTH_SHA256, preview, size, Image.Resampling.BICUBIC,
                      "predicted_depth", threads)
    if depth.shape != size[::-1] or float(np.ptp(depth)) <= 0:
        raise ValueError(f"unexpected or flat relative depth observation: {depth.shape}")
    return depth


def selfie_probabilities(model: Path, preview: Image.Image,
                         grid: tuple[int, int]) -> dict[str, np.ndarray]:
    import mediapipe as mp

    vision = mp.tasks.vision
    options = vision.ImageSegmenterOptions(
        base_options=mp.tasks.BaseOptions(model_asset_buffer=checkpoint_bytes(model, SELFIE_SHA256)),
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


def pphumanseg_person(model: Path, preview: Image.Image, threads: int) -> np.ndarray:
    rgb = np.asarray(preview.resize((192, 192), Image.Resampling.BILINEAR), dtype=np.float32)
    tensor = np.ascontiguousarray((rgb.transpose(2, 0, 1)[None] / 127.5) - 1)
    session = onnx_session(model, PPHUMANSEG_SHA256, threads)
    result, = session.run(["save_infer_model/scale_0.tmp_1"], {"x": tensor})
    if (result.shape != (1, 2, 192, 192) or not np.isfinite(result).all()
            or np.any((result < 0) | (result > 1))):
        raise ValueError(f"invalid PP-HumanSeg probabilities: {result.shape}")
    return result[0, 1]


def u2net_sky(model: Path, preview: Image.Image, threads: int) -> np.ndarray:
    session = onnx_session(model, U2NET_SKY_SHA256, threads)
    tensor = imagenet_tensor(preview, (320, 320), Image.Resampling.BILINEAR)
    result, = session.run(["1959"], {"input.1": tensor})
    if (result.shape != (1, 1, 320, 320) or not np.isfinite(result).all()
            or np.any((result < 0) | (result > 1))):
        raise ValueError(f"invalid U²-Net sky probabilities: {result.shape}")
    return result[0, 0]


def save_observations(photo: Path, output: Path, options: InferenceOptions) -> None:
    if output.exists() or output.is_symlink():
        raise FileExistsError(output)
    encoded = photo.read_bytes()
    preview = load_preview(encoded)
    grid = fitted_size(*preview.size, 1024)
    models, threads = options.models, options.threads
    probabilities = {}
    model_hashes = {"depth": DEPTH_SHA256}
    segformer_roles = [
        role for role, producer in (("person", options.person_model), ("sky", options.sky_model))
        if producer == "segformer"
    ]
    if segformer_roles:
        logits = inference(
            models / "segmentation.onnx", SEGMENTATION_SHA256, preview, (512, 512),
            Image.Resampling.BILINEAR, "logits", threads,
        )
        if logits.shape != (150, 128, 128):
            raise ValueError(f"unexpected ADE20K logits shape: {logits.shape}")
        weights = np.exp(logits - logits.max(axis=0))
        mass = weights.sum(axis=0)
        probabilities.update({role: weights[ADE_ROLES[role]] / mass for role in segformer_roles})
        model_hashes["segmentation"] = SEGMENTATION_SHA256
    if options.person_model == "pphumanseg":
        probabilities["person"] = pphumanseg_person(models / "person-pphumanseg.onnx", preview, threads)
        model_hashes["person"] = PPHUMANSEG_SHA256
    if options.sky_model == "u2net":
        probabilities["sky"] = u2net_sky(models / "sky-u2net.onnx", preview, threads)
        model_hashes["sky"] = U2NET_SKY_SHA256
    if options.human_attributes:
        probabilities.update(selfie_probabilities(
            models / "selfie_multiclass.tflite", preview, grid,
        ))
        model_hashes["human_attributes"] = SELFIE_SHA256
    depth = infer_relative_depth(models / "depth.onnx", preview, threads)
    scene = None
    if options.scene_classifier:
        scene = siglip_scene_logits(models, preview, threads)
        model_hashes.update(scene=SIGLIP_SHA256, scene_tokenizer=SIGLIP_TOKENIZER_SHA256)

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
                "encoding": "L8 class probability",
                "sha256": sha256(path),
            }
        path = directory / "relative_inverse_depth.npy"
        np.save(path, depth.astype("<f4", copy=False), allow_pickle=False)
        observations["relative_inverse_depth"] = {
            "file": path.name, "width": depth.shape[1], "height": depth.shape[0],
            "encoding": "float32 relative inverse depth (larger is nearer)",
            "sha256": sha256(path),
        }
        manifest = {
            "schema_version": 1,
            "preview_sha256": hashlib.sha256(encoded).hexdigest(),
            "preview_size": list(preview.size),
            "coordinates": "display upright, top-left origin, full image extent",
            "onnxruntime": ort.__version__,
            "host": {"system": platform.system(), "machine": platform.machine()},
            "threads": threads,
            "model_sha256": model_hashes,
            "observations": observations,
        }
        if scene is not None:
            manifest["scene_logits"] = scene
        receipt = directory / "observations.json"
        receipt.write_text(
            json.dumps(manifest, indent=2) + "\n", encoding="utf-8",
        )
        # Reserve a new output directory and publish the receipt after its files.
        output.mkdir()
        moved = []
        try:
            names = [item["file"] for item in observations.values()]
            for name in names + [receipt.name]:
                target = output / name
                (directory / name).rename(target)
                moved.append(target)
        except BaseException:
            for target in moved:
                target.unlink()
            output.rmdir()
            raise


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("photo", type=Path, help="RGB SDR preview covering the full photo")
    parser.add_argument("--models", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--human-attributes", action="store_true",
                        help="also estimate hair and skin with MediaPipe")
    parser.add_argument("--person-model", choices=("segformer", "pphumanseg"), default="segformer")
    parser.add_argument("--sky-model", choices=("segformer", "u2net"), default="segformer")
    parser.add_argument("--scene-classifier", action="store_true", help="also record SigLIP scene logits")
    parser.add_argument("--threads", type=int, default=2)
    args = parser.parse_args()
    if args.threads < 1:
        parser.error("--threads must be positive")
    options = InferenceOptions(
        models=args.models,
        threads=args.threads,
        human_attributes=args.human_attributes,
        person_model=args.person_model,
        sky_model=args.sky_model,
        scene_classifier=args.scene_classifier,
    )
    save_observations(args.photo, args.output, options)


if __name__ == "__main__":
    main()
