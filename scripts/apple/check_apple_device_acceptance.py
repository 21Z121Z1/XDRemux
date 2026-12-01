#!/usr/bin/env python3
"""Validate exact-HEAD SHA-bound Apple device acceptance bundles."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path


REQUIRED_OBSERVATIONS = (
    "tested",
    "device",
    "os_version",
    "photos_imported",
    "feature_recognized",
    "editing_ui_available",
    "edited_render_matches_expected_behavior",
    "revert_or_round_trip_succeeds",
)


class AcceptanceError(ValueError):
    pass


def validate_acceptance(manifest_path: Path, expected_head: str) -> None:
    root = manifest_path.parent.resolve()
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    if data.get("head") != expected_head:
        raise AcceptanceError(f"manifest head {data.get('head')!r} is not exact-head {expected_head!r}")
    outputs = data.get("outputs")
    if not isinstance(outputs, dict) or not outputs:
        raise AcceptanceError("manifest outputs must be a non-empty object")
    for name, entry in outputs.items():
        if not isinstance(entry, dict):
            raise AcceptanceError(f"output {name!r} must be an object")
        rel = entry.get("path")
        if not isinstance(rel, str) or not rel:
            raise AcceptanceError(f"output {name!r} missing path")
        asset = (root / rel).resolve()
        if not asset.is_relative_to(root):
            raise AcceptanceError(f"output {name!r} path must stay inside bundle root")
        payload = asset.read_bytes()
        if len(payload) != entry.get("size_bytes"):
            raise AcceptanceError(f"output {name!r} size changed")
        if hashlib.sha256(payload).hexdigest() != entry.get("sha256"):
            raise AcceptanceError(f"output {name!r} SHA-256 changed")
        obs = entry.get("device_acceptance")
        if not isinstance(obs, dict):
            raise AcceptanceError(f"output {name!r} missing device_acceptance")
        for key in REQUIRED_OBSERVATIONS:
            val = obs.get(key)
            if val is None or val is False or val == "":
                raise AcceptanceError(f"output {name!r} incomplete observation: {key}")
