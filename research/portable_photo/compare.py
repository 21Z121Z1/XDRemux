"""Compare upright L8 observations covering the same photo and framing."""

import argparse
import json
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


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidate", type=Path, help="candidate L8 PNG")
    parser.add_argument("reference", type=Path, help="aligned reference L8 PNG")
    args = parser.parse_args()
    print(json.dumps(compare(args.candidate, args.reference), indent=2))


if __name__ == "__main__":
    main()
