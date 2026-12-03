import hashlib
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from PIL import Image

from research.portable_photo.compare import compare_with_adapter


class PortablePhotoComparisonTests(unittest.TestCase):
    def test_vision_samples_same_preview_on_different_grid(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            preview = root / "preview.png"
            Image.new("RGB", (40, 30)).save(preview)
            observations = {}
            for role in ("person", "sky"):
                candidate = root / f"{role}.png"
                Image.new("L", (40, 30), color=200).save(candidate)
                observations[role] = {"sha256": hashlib.sha256(candidate.read_bytes()).hexdigest()}
            (root / "observations.json").write_text(json.dumps({
                "schema_version": 1,
                "preview_sha256": hashlib.sha256(preview.read_bytes()).hexdigest(),
                "observations": observations,
                "model_sha256": {},
            }), encoding="utf-8")

            def native_grid(args, *, input, **kwargs):
                request = json.loads(input)
                self.assertEqual(Path(request["input_path"]).read_bytes(), preview.read_bytes())
                output = Path(request["output_path"])
                output.mkdir()
                masks = []
                for role in request["roles"]:
                    (output / f"{role}.l8").write_bytes(bytes([200]) * 117)
                    masks.append({
                        "role": role,
                        "width": 13,
                        "height": 9,
                        "pixel_format": int.from_bytes(b"L008", "big"),
                        "request_class": "fixture",
                        "revision": 1,
                    })
                return subprocess.CompletedProcess(args, 0, json.dumps({
                    "schema_version": 2,
                    "semantic_masks": masks,
                }))

            with patch("research.portable_photo.compare.subprocess.run", side_effect=native_grid):
                report = compare_with_adapter(root, preview, root / "fixture-adapter")

            for role in report["roles"].values():
                self.assertEqual((role["vision_width"], role["vision_height"]), (13, 9))
                self.assertEqual(role["metrics"]["threshold_128_iou"], 1.0)
                self.assertEqual(role["metrics"]["mean_absolute_l8_error"], 0.0)
