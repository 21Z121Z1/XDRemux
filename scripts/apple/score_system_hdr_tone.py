#!/usr/bin/env python3
"""Compatibility entry point for the Rust three-tone research scorer."""

import os
from pathlib import Path
import sys

if __name__ == "__main__":
    manifest = Path(__file__).resolve().parents[2] / "Cargo.toml"
    os.execvp("cargo", [
        "cargo", "run", "--quiet", "--locked", "--manifest-path", str(manifest),
        "-p", "xdremux-cli", "--example", "score_system_hdr_tone", "--",
        *sys.argv[1:],
    ])
