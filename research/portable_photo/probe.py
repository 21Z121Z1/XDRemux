"""Run portable inference on an orientation-correct SDR photo preview."""

import argparse
import hashlib
import io
import json
import shutil
import subprocess
import tempfile
from dataclasses import dataclass
from pathlib import Path

import numpy as np
import onnxruntime as ort
from PIL import Image, ImageCms, ImageOps

SEGMENTATION_SHA256 = "3e5c18a4be395f16646438d54c42377ddc202edfa33d5eced0c9506de75c44c2"
DEPTH_SHA256 = "afb6a5c28f3b6bf1618c6e43f02073ef9dfdc70e937502d51603e57b0a1df10c"
SELFIE_SHA256 = "c6748b1253a99067ef71f7e26ca71096cd449baefa8f101900ea23016507e0e0"
RVM_SHA256 = "88d4531297118f595bf2fd60f6f566aec2e559393802d1f436c380f0cbbd2828"
PPHUMANSEG_SHA256 = "552d8a984054e59b5d773d24b9b12022b22046ceb2bbc4c9aaeaceb36a9ddf24"
U2NET_SKY_SHA256 = "ab9c34c64c3d821220a2886a4a06da4642ffa14d5b30e8d5339056a089aa1d39"
EASYPORTRAIT_SHA256 = "d3d2172f6fd2c97660a1c0c7f5f8480626eafcb902ba3f56f065bd1f5f1d9bdc"
SIGLIP_SHA256 = "6f4f2d66dac783d6a72204961df627789fc559c98ab76f8ea36c4f6b1ba89058"
SIGLIP_TOKENIZER_SHA256 = "4a17c975210be5ab4c36b47d8dae4eefb866dbfb1e676e394aad85dc30a3ae08"
FACE_DETECTOR_SHA256 = "b4578f35940bf5a1a655214a1cce5cab13eba73c1297cd78e1a04c2380b0152f"
FACE_PARSER_SHA256 = "5bab9bfb3cb979f3098ac3b934b1641dbf87f835e0b03c2ca6d88dcf18c83d27"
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
    eyeglasses: bool
    teeth: bool


def sha256(path: Path) -> str:
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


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
    if sha256(model) != digest:
        raise ValueError(f"unexpected ONNX checkpoint bytes: {model}")
    options = ort.SessionOptions()
    options.intra_op_num_threads = threads
    return ort.InferenceSession(str(model), options, providers=["CPUExecutionProvider"])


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


def siglip_scene_logits(models: Path, preview: Image.Image, threads: int) -> dict[str, float]:
    from tokenizers import Tokenizer

    tokenizer_path = models / "siglip-tokenizer.json"
    if sha256(tokenizer_path) != SIGLIP_TOKENIZER_SHA256:
        raise ValueError(f"unexpected SigLIP tokenizer bytes: {tokenizer_path}")
    tokenizer = Tokenizer.from_file(str(tokenizer_path))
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


def easyportrait_teeth(model: Path, preview: Image.Image, threads: int) -> np.ndarray:
    resized = preview.resize((1024, 1024), Image.Resampling.BILINEAR)
    bgr = np.asarray(resized, dtype=np.float32)[:, :, ::-1]
    mean = np.array([143.55267075, 132.96705975, 126.94924335], dtype=np.float32)
    std = np.array([60.2625333, 60.32740275, 59.30988645], dtype=np.float32)
    tensor = np.ascontiguousarray(((bgr - mean) / std).transpose(2, 0, 1)[None])
    session = onnx_session(model, EASYPORTRAIT_SHA256, threads)
    result, = session.run(["logits"], {"image": tensor})
    if result.shape != (1, 8, 1024, 1024) or not np.isfinite(result).all():
        raise ValueError(f"invalid EasyPortrait logits: {result.shape}")
    logits = result[0]
    weights = np.exp(logits - logits.max(axis=0))
    return weights[7] / weights.sum(axis=0)


def eyeglasses_probability(models: Path, preview: Image.Image, grid: tuple[int, int],
                           threads: int) -> tuple[np.ndarray, int]:
    import mediapipe as mp

    detector_model = models / "face-detector.tflite"
    if sha256(detector_model) != FACE_DETECTOR_SHA256:
        raise ValueError(f"unexpected face detector checkpoint bytes: {detector_model}")
    options = mp.tasks.vision.FaceDetectorOptions(
        base_options=mp.tasks.BaseOptions(model_asset_path=str(detector_model)),
        min_detection_confidence=0.5,
    )
    view = preview.resize(grid, Image.Resampling.BILINEAR)
    with mp.tasks.vision.FaceDetector.create_from_options(options) as detector:
        detections = detector.detect(
            mp.Image(image_format=mp.ImageFormat.SRGB, data=np.asarray(view))
        ).detections

    # The face parser is trained for face crops. Map its class scores back to the
    # same display grid as the other mattes and preserve overlapping detections.
    session = onnx_session(models / "face-parsing.onnx", FACE_PARSER_SHA256, threads)
    matte = np.zeros(grid[::-1], dtype=np.float32)
    for detection in detections:
        box = detection.bounding_box
        cx, cy = box.origin_x + box.width / 2, box.origin_y + box.height / 2
        radius = 0.75 * max(box.width, box.height)
        left, top = max(0, int(cx - radius)), max(0, int(cy - radius))
        right, bottom = min(grid[0], int(cx + radius)), min(grid[1], int(cy + radius))
        if right <= left or bottom <= top:
            raise ValueError("face detector produced an empty crop")
        crop = view.crop((left, top, right, bottom))
        tensor = imagenet_tensor(crop, (512, 512), Image.Resampling.BILINEAR)
        output, = session.run(["logits"], {"pixel_values": tensor})
        if output.shape != (1, 19, 128, 128) or not np.isfinite(output).all():
            raise ValueError(f"invalid face parsing logits: {output.shape}")
        logits = output[0]
        weights = np.exp(logits - logits.max(axis=0))
        # This checkpoint explicitly labels eyeglasses as class 3. Its mouth
        # interior class also includes tongue and shadow.
        eyewear = Image.fromarray(weights[3] / weights.sum(axis=0))
        patch = np.asarray(eyewear.resize(crop.size, Image.Resampling.BILINEAR))
        region = matte[top:bottom, left:right]
        np.maximum(region, patch, out=region)
    return matte, len(detections)


def save_observations(photo: Path, output: Path, options: InferenceOptions) -> None:
    if output.exists():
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
    if options.person_model == "rvm":
        probabilities["person"] = rvm_person_alpha(models / "person_rvm.onnx", preview, grid, threads)
        model_hashes["person"] = RVM_SHA256
    elif options.person_model == "pphumanseg":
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
    face_count = None
    if options.eyeglasses:
        probabilities["glasses"], face_count = eyeglasses_probability(models, preview, grid, threads)
        model_hashes.update(face_detector=FACE_DETECTOR_SHA256, face_parser=FACE_PARSER_SHA256)
    if options.teeth:
        probabilities["teeth"] = easyportrait_teeth(models / "face-teeth.onnx", preview, threads)
        model_hashes["teeth"] = EASYPORTRAIT_SHA256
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
                "encoding": "L8 alpha matte" if role == "person" and options.person_model == "rvm"
                else "L8 class probability",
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
            "model_sha256": model_hashes,
            "observations": observations,
        }
        if scene is not None:
            manifest["scene_logits"] = scene
        if face_count is not None:
            manifest["face_detector_count"] = face_count
        (directory / "observations.json").write_text(
            json.dumps(manifest, indent=2) + "\n", encoding="utf-8",
        )
        # An existing completed bundle is nonempty, so rename cannot replace it.
        directory.rename(output)


def build_heif_candidate(photo: Path, output: Path, writer: Path, options: InferenceOptions,
                         styles_candidate: bool, portrait_candidate: bool) -> None:
    if output.exists():
        raise FileExistsError(output)
    with tempfile.TemporaryDirectory(prefix=".photo-mattes-", dir=output.parent) as staging:
        work = Path(staging)
        original = work / "source.heic"
        shutil.copyfile(photo, original)
        writer = writer.resolve()
        source = original
        portrait_facts = None
        if portrait_candidate:
            portrait = work / "portrait"
            portrait.mkdir()
            observed = subprocess.run([writer, "portrait-carrier", original, portrait],
                                      text=True, stdout=subprocess.PIPE, check=True, timeout=240)
            portrait_facts = json.loads(observed.stdout)
            source = portrait / "portrait-carrier.heic"
        preview = work / "preview.ppm"
        subprocess.run([writer, "preview", source, preview], check=True, timeout=180)
        result = work / "result"
        save_observations(preview, result, options)

        manifest_path = result / "observations.json"
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        raw = work / "mattes"
        raw.mkdir()
        roles = []
        grid = None
        for role in ("person", "sky", "skin", "hair", "teeth", "glasses"):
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
            "scene_logits": manifest.get("scene_logits"),
        }), encoding="utf-8")
        candidate = result / "semantic-candidate.heic"
        subprocess.run([writer, "assemble", source, raw, candidate], check=True, timeout=180)
        manifest["heif_candidate"] = {
            "file": candidate.name,
            "sha256": sha256(candidate),
            "source_sha256": sha256(original),
            "mattes": roles,
        }
        if styles_candidate:
            from .encode_main10 import encode

            state = work / "styles"
            state.mkdir()
            derived = subprocess.run(
                [writer, "styles-state", source, raw, state], text=True, stdout=subprocess.PIPE,
                check=True, timeout=240,
            )
            facts = json.loads(derived.stdout)
            encoding = encode(state / "linear-thumbnail.rgb16le", facts["thumbnail_width"],
                              facts["thumbnail_height"], state / "main10")
            style_file = result / "styles-candidate.heic"
            subprocess.run([writer, "assemble-styles", candidate, state, style_file],
                           check=True, timeout=180)
            property_list = result / "styles.bplist"
            shutil.copyfile(state / "styles.bplist", property_list)
            manifest["styles_candidate"] = {
                **facts, "file": style_file.name, "sha256": sha256(style_file),
                "property_list_file": property_list.name,
                "property_list_sha256": sha256(property_list),
                "linear_thumbnail_sha256": sha256(state / "main10" / "thumbnail.hvc1"),
                "thumbnail_encoding": encoding,
            }
        if portrait_facts is not None:
            portrait_file = result / "portrait-candidate.heic"
            subprocess.run([writer, "assemble-portrait", candidate, portrait, portrait_file],
                           check=True, timeout=180)
            for name in ("focus.xmp", "disparity.xmp"):
                shutil.copyfile(portrait / name, result / name)
            manifest["portrait_candidate"] = {
                **portrait_facts, "file": portrait_file.name, "sha256": sha256(portrait_file),
                "unblurred_carrier_sha256": sha256(source),
                "focus_sha256": sha256(result / "focus.xmp"),
                "disparity_xmp_sha256": sha256(result / "disparity.xmp"),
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
    parser.add_argument("--person-model", choices=("segformer", "rvm", "pphumanseg"), default="segformer")
    parser.add_argument("--sky-model", choices=("segformer", "u2net"), default="segformer")
    parser.add_argument("--scene-classifier", action="store_true", help="also record SigLIP scene logits")
    parser.add_argument("--eyeglasses", action="store_true", help="enable the research face parser")
    parser.add_argument("--teeth", action="store_true", help="also estimate teeth with EasyPortrait")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--styles-candidate", action="store_true",
                       help="also generate a provisional Standard Styles HEIF with software Main 10")
    modes.add_argument("--portrait-candidate", action="store_true",
                       help="generate a Portrait experiment from the original OPPO capture data")
    parser.add_argument("--threads", type=int, default=2)
    args = parser.parse_args()
    if args.threads < 1:
        parser.error("--threads must be positive")
    if (args.styles_candidate or args.portrait_candidate) and args.heif_writer is None:
        parser.error("candidate generation requires --heif-writer")
    options = InferenceOptions(
        models=args.models,
        threads=args.threads,
        human_attributes=args.human_attributes or args.styles_candidate or args.portrait_candidate,
        person_model=args.person_model,
        sky_model=args.sky_model,
        scene_classifier=args.scene_classifier or args.styles_candidate,
        eyeglasses=args.eyeglasses,
        teeth=args.teeth or args.portrait_candidate,
    )
    if args.heif_writer:
        build_heif_candidate(args.photo, args.output, args.heif_writer, options, args.styles_candidate,
                             args.portrait_candidate)
    else:
        save_observations(args.photo, args.output, options)


if __name__ == "__main__":
    main()
