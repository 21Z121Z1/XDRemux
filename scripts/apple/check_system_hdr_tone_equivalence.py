#!/usr/bin/env python3
"""Test-only NumPy oracle for the original system HDR tone scorer."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np

Y_WEIGHTS = np.array([0.22897456, 0.69173852, 0.07928691], dtype=np.float64)


def load_native_rgb(renderer: Path) -> np.ndarray:
    trace = json.loads((renderer / "trace.json").read_text())
    texture = trace["textures"]["_outputImageTexture"]
    width = int(texture["width"])
    height = int(texture["height"])
    raw = np.fromfile(renderer / "_outputImageTexture.bin", dtype="<f2")
    expected = height * width * 4
    if raw.size != expected:
        raise ValueError(f"{renderer}: expected {expected} half values, got {raw.size}")
    return raw.reshape(height, width, 4)[:, :, :3].astype(np.float32)


def renderer_for(root: Path, tone: float) -> Path:
    matches = sorted(root.glob(f"**/tone-{tone:g}/renderer-0/_outputImageTexture.bin"))
    if len(matches) != 1:
        raise ValueError(f"{root}: expected one tone {tone:g} render, found {len(matches)}")
    return matches[0].parent


def reference(root: Path) -> dict:
    images = {tone: load_native_rgb(renderer_for(root, tone)) for tone in (-1.0, 0.0, 1.0)}
    luminance = {
        tone: float((image.astype(np.float64) @ Y_WEIGHTS).mean()) for tone, image in images.items()
    }
    signed_minus = luminance[-1.0] - luminance[0.0]
    signed_plus = luminance[1.0] - luminance[0.0]
    activated = abs(signed_plus) > 1.0e-4
    shape_matches = signed_plus > 0.0 and abs(signed_minus) < abs(signed_plus)
    report = {
        "mean_luminance": {f"{tone:g}": value for tone, value in luminance.items()},
        "signed_luminance_at_minus_1": signed_minus,
        "signed_luminance_at_plus_1": signed_plus,
        "tone_changes_render": activated,
        "matches_earlier_asymmetric_shape": shape_matches,
    }
    return report


def compare(expected, actual):
    assert set(expected) == set(actual)
    assert set(expected["mean_luminance"]) == set(actual["mean_luminance"])
    for tone in expected["mean_luminance"]:
        np.testing.assert_allclose(actual["mean_luminance"][tone],
                                   expected["mean_luminance"][tone], rtol=1e-12, atol=1e-12)
    for key in ("signed_luminance_at_minus_1", "signed_luminance_at_plus_1"):
        np.testing.assert_allclose(actual[key], expected[key], rtol=1e-12, atol=1e-12)
    for key in ("tone_changes_render", "matches_earlier_asymmetric_shape"):
        assert actual[key] is expected[key], (key, actual, expected)


def main():
    if sys.argv[1] == "--actual":
        compare(reference(Path(sys.argv[2])), json.loads(Path(sys.argv[3]).read_text()))
        print("PASS: real native texture Rust/NumPy comparison")
        return
    binary = str(Path(sys.argv[1]).resolve())
    rng = np.random.default_rng(21496)
    base = rng.uniform(-0.5, 2.5, (129, 257, 4)).astype("<f2")
    cases = [(base - .125, base, base + .5), (base, base, base),
             (base - .5, base, base + .125), (base + .125, base, base - .5)]
    for plus in (.000099, .000101):
        arrays = [np.full((2, 3, 4), x, dtype="<f2") for x in (-.00001, 0, plus)]
        for array in arrays:
            array[:, :, 3] = np.nan
        cases.append(tuple(arrays))
    cases.append(tuple(np.full((i, i + 1, 4), x, dtype="<f2")
                       for i, x in enumerate((-.125, 0, .25), 1)))
    with tempfile.TemporaryDirectory() as raw:
        for index, images in enumerate(cases):
            root = Path(raw) / str(index)
            for tone, image in zip(("-1", "0", "1"), images):
                renderer = root / "photo" / f"tone-{tone}" / "renderer-0"
                renderer.mkdir(parents=True)
                h, w, _ = image.shape
                (renderer / "trace.json").write_text(json.dumps({
                    "textures": {"_outputImageTexture": {"width": w, "height": h}},
                }))
                image.astype("<f2").tofile(renderer / "_outputImageTexture.bin")
            destination = root / "shape.json"
            result = subprocess.run([binary, str(root), str(destination)], capture_output=True,
                                    text=True, timeout=30)
            expected = reference(root)
            actual = json.loads(destination.read_text())
            assert json.loads(result.stdout) == actual
            compare(expected, actual)
            valid = expected["tone_changes_render"] and expected["matches_earlier_asymmetric_shape"]
            assert result.returncode == (0 if valid else 1), result.stderr
    print(f"PASS: {len(cases)} Rust/NumPy tone reports and exit verdicts")


if __name__ == "__main__":
    main()
