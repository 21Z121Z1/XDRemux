"""Score an upright L8 observation against an aligned Vision reference PNG or the Apple adapter."""

import argparse
import hashlib
import json
import subprocess
import tempfile
from pathlib import Path

import numpy as np
from PIL import Image


def read_l8(path: Path, grid: tuple[int, int] | None = None) -> np.ndarray:
    with Image.open(path) as image:
        if image.mode != "L" or image.getexif().get(274, 1) != 1:
            raise ValueError(f"expected an upright L8 image: {path}")
        if grid is not None:
            expected_height = grid[0] * image.height / image.width
            if abs(expected_height - grid[1]) > max(2, grid[1] / image.height):
                raise ValueError("reference and candidate cover different aspect ratios")
            image = image.resize(grid, Image.Resampling.BILINEAR)
        return np.asarray(image)


def compare(candidate: Path, reference: Path) -> dict:
    observed = read_l8(candidate)
    expected = read_l8(reference, observed.shape[::-1])
    return score(observed, expected)


def score(observed: np.ndarray, expected: np.ndarray) -> dict:
    predicted_foreground = observed >= 128
    reference_foreground = expected >= 128
    union = np.count_nonzero(predicted_foreground | reference_foreground)
    return {
        "width": observed.shape[1],
        "height": observed.shape[0],
        "candidate_foreground": float(predicted_foreground.mean()),
        "reference_foreground": float(reference_foreground.mean()),
        "threshold_128_iou": (
            int(np.count_nonzero(predicted_foreground & reference_foreground)) / union
            if union else None
        ),
        "mean_absolute_l8_error": float(
            np.mean(np.abs(observed.astype(np.int16) - expected))
        ),
    }


def compare_with_adapter(bundle: Path, preview: Path, adapter: Path) -> dict:
    manifest = json.loads((bundle / "observations.json").read_text(encoding="utf-8"))
    encoded = preview.read_bytes()
    digest = hashlib.sha256(encoded).hexdigest()
    if manifest.get("schema_version") != 1 or digest != manifest.get("preview_sha256"):
        raise ValueError("bundle schema or preview hash does not match")
    observations = manifest["observations"]
    roles = [role for role in ("person", "sky", "skin", "hair", "teeth", "glasses") if role in observations]
    if not {"person", "sky"}.issubset(roles):
        raise ValueError("bundle must include person and sky")
    scene_comparison = None
    with tempfile.TemporaryDirectory(prefix="xdremux-vision-") as staging:
        directory = Path(staging)
        staged_preview = directory / ("preview" + preview.suffix)
        staged_preview.write_bytes(encoded)
        output = directory / "masks"
        request = {
            "schema_version": 2,
            "operation": "vision-semantic-mattes",
            "input_path": str(staged_preview),
            "output_path": str(output),
            "roles": roles,
        }
        completed = subprocess.run(
            [str(adapter.resolve())], input=json.dumps(request), text=True,
            stdout=subprocess.PIPE, check=True, timeout=180,
        )
        response = json.loads(completed.stdout)
        masks = response["semantic_masks"]
        if (response.get("schema_version") != 2 or len(masks) != len(roles)
                or {mask["role"] for mask in masks} != set(roles)):
            raise ValueError("adapter response schema or role set does not match")
        scores = {}
        for mask in masks:
            role = mask["role"]
            width, height = mask["width"], mask["height"]
            if (type(width) is not int or type(height) is not int
                    or min(width, height) <= 0 or width * height > 128 * 1024 * 1024
                    or mask["pixel_format"] != int.from_bytes(b"L008", "big")):
                raise ValueError(f"invalid Vision L8 geometry or format for {role}")
            raw = output / f"{role}.l8"
            if raw.stat().st_size != width * height:
                raise ValueError(f"wrong Vision L8 byte count for {role}")
            candidate = bundle / f"{role}.png"
            if hashlib.sha256(candidate.read_bytes()).hexdigest() != observations[role]["sha256"]:
                raise ValueError(f"candidate hash does not match for {role}")
            observed = read_l8(candidate)
            # The adapter applies the preview orientation. Vision samples the
            # full extent on a grid whose aspect ratio may differ slightly.
            reference = Image.frombytes("L", (width, height), raw.read_bytes())
            expected = np.asarray(reference.resize(observed.shape[::-1], Image.Resampling.BILINEAR))
            scores[role] = {
                "vision_request_class": mask["request_class"],
                "vision_revision": mask["revision"],
                "vision_width": width,
                "vision_height": height,
                "metrics": score(observed, expected),
            }
        if "scene_logits" in manifest:
            from .probe import load_preview

            upright = directory / "scene.png"
            load_preview(encoded).save(upright)
            scene_request = {
                "schema_version": 2,
                "operation": "vision-scene-classification",
                "input_path": str(upright),
            }
            reply = subprocess.run(
                [str(adapter.resolve())], input=json.dumps(scene_request), text=True,
                stdout=subprocess.PIPE, check=True, timeout=180,
            )
            native_scene = json.loads(reply.stdout)
            if native_scene.get("schema_version") != 2:
                raise ValueError("Vision scene response schema does not match")
            scene_comparison = {
                "siglip_logits": manifest["scene_logits"],
                "vision": native_scene["scene_classification"],
            }
    report = {
        "preview_sha256": digest,
        "model_sha256": manifest["model_sha256"],
        "roles": scores,
    }
    if scene_comparison is not None:
        report["scene"] = scene_comparison
    return report


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidate", type=Path, help="candidate PNG or observation bundle")
    parser.add_argument("reference", type=Path, help="reference PNG or original preview")
    parser.add_argument("--apple-adapter", type=Path)
    args = parser.parse_args()
    if args.apple_adapter:
        report = compare_with_adapter(args.candidate, args.reference, args.apple_adapter)
    else:
        report = compare(args.candidate, args.reference)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
