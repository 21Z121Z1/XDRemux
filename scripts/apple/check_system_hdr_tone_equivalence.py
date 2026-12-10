#!/usr/bin/env python3
"""Test-only NumPy oracle for the original system HDR tone scorer."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np

from score_system_hdr_tone import score as reference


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
    binary = str(Path(sys.argv[1]).resolve())
    if len(sys.argv) == 4:
        root, receipt = map(Path, sys.argv[2:])
        with tempfile.TemporaryDirectory() as raw:
            candidate = Path(raw) / "shape.json"
            result = subprocess.run([binary, str(root), str(candidate)], check=True,
                                    capture_output=True, text=True, timeout=120)
            actual = json.loads(candidate.read_text())
            assert json.loads(result.stdout) == actual
            compare(json.loads(receipt.read_text()), actual)
        print("PASS: real native texture Rust/NumPy comparison")
        return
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
    # A one-pixel texture makes byte-boundary cases explicit.
    cases.append(tuple(np.full((1, 1, 4), x, dtype="<f2") for x in (.125, .25, .75)))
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
                texture = renderer / "_outputImageTexture.bin"
                image.astype("<f2").tofile(texture)
            destination = root / "shape.json"
            result = subprocess.run([binary, str(root), str(destination)], capture_output=True,
                                    text=True, timeout=30)
            expected = reference(root)
            actual = json.loads(destination.read_text())
            assert json.loads(result.stdout) == actual
            compare(expected, actual)
            valid = expected["tone_changes_render"] and expected["matches_earlier_asymmetric_shape"]
            assert result.returncode == (0 if valid else 1), result.stderr
            if index == len(cases) - 1:
                valid_bytes = texture.read_bytes()
                previous = destination.read_bytes()
                for malformed in (b"", valid_bytes[:-2], valid_bytes[:-1],
                                  valid_bytes + b"\xff", valid_bytes + b"\xff\x00",
                                  valid_bytes * 2):
                    texture.write_bytes(malformed)
                    message = f"expected 8 texture bytes, got {len(malformed)}"
                    try:
                        reference(root)
                    except ValueError as error:
                        assert message in str(error), error
                    else:
                        raise AssertionError("NumPy accepted malformed texture bytes")
                    rejected = subprocess.run([binary, str(root), str(destination)],
                                              capture_output=True, text=True, timeout=30)
                    assert rejected.returncode != 0
                    assert message in rejected.stderr, rejected.stderr
                    assert not rejected.stdout
                    assert destination.read_bytes() == previous
    print(f"PASS: {len(cases)} Rust/NumPy tone reports and exit verdicts")


if __name__ == "__main__":
    main()
