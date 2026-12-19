#!/usr/bin/env python3
"""Offline model manifest generator and SHA-256 verifier for XDRemux portable ONNX models.

XDRemux never downloads weights automatically during conversion. Use this tool
explicitly to hash locally prepared ONNX weights into `models.json` or audit an
existing `models.json` directory before running `xdremux convert`.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import sys


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def cmd_lock(args: argparse.Namespace) -> int:
    manifest_path = args.models_dir / "models.json"
    if not manifest_path.is_file():
        print(f"error: {manifest_path} does not exist", file=sys.stderr)
        return 1
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    updated = 0
    for profile_name, roles in data.get("profiles", {}).items():
        for role, spec in roles.items():
            if not isinstance(spec, dict) or "path" not in spec:
                continue
            target = (args.models_dir / spec["path"]).resolve()
            if not target.is_file():
                print(
                    f"skip [{profile_name}.{role}]: missing {spec['path']}",
                    file=sys.stderr,
                )
                continue
            digest = sha256_file(target)
            spec["sha256"] = digest
            updated += 1
            print(f"locked [{profile_name}.{role}] {spec['path']} -> {digest}")
            if spec.get("decoder_path"):
                dec = (args.models_dir / spec["decoder_path"]).resolve()
                if dec.is_file():
                    dec_digest = sha256_file(dec)
                    spec["decoder_sha256"] = dec_digest
                    print(
                        f"locked [{profile_name}.{role}.decoder] {spec['decoder_path']} -> {dec_digest}"
                    )
    manifest_path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
    print(f"updated {updated} role checksum(s) in {manifest_path}")
    return 0


def cmd_verify(args: argparse.Namespace) -> int:
    manifest_path = args.models_dir / "models.json"
    if not manifest_path.is_file():
        print(f"error: {manifest_path} does not exist", file=sys.stderr)
        return 1
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    profiles = data.get("profiles", {})
    if args.profile not in profiles:
        print(f"error: profile '{args.profile}' not in models.json", file=sys.stderr)
        return 1
    ok = True
    for role, spec in profiles[args.profile].items():
        if not isinstance(spec, dict):
            continue
        is_research = bool(spec.get("research_only")) or spec.get("kind") == "depth_pro_2"
        if is_research and not args.allow_research_models:
            print(
                f"FAIL [{role}]: research-only model ({spec.get('kind')} / {spec.get('license')}) requires --allow-research-models"
            )
            ok = False
            continue
        target = (args.models_dir / spec["path"]).resolve()
        if not target.is_file():
            print(f"FAIL [{role}]: missing file {spec['path']}")
            ok = False
            continue
        actual = sha256_file(target)
        if actual != spec.get("sha256"):
            print(f"FAIL [{role}]: SHA-256 mismatch (expected {spec.get('sha256')}, got {actual})")
            ok = False
            continue
        if spec.get("decoder_path"):
            dec = (args.models_dir / spec["decoder_path"]).resolve()
            if not dec.is_file() or sha256_file(dec) != spec.get("decoder_sha256"):
                print(f"FAIL [{role}]: decoder missing or SHA-256 mismatch")
                ok = False
                continue
        tag = "RESEARCH-ONLY" if is_research else spec.get("license", "unknown")
        print(f"OK   [{role}] {spec.get('kind')} ({tag})")
    return 0 if ok else 1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p_lock = sub.add_parser("lock", help="Compute and pin SHA-256 digests for local ONNX files")
    p_lock.add_argument("--models-dir", type=Path, required=True)
    p_lock.set_defaults(func=cmd_lock)

    p_verify = sub.add_parser("verify", help="Verify SHA-256 digests and license gates")
    p_verify.add_argument("--models-dir", type=Path, required=True)
    p_verify.add_argument("--profile", default="standard")
    p_verify.add_argument("--allow-research-models", action="store_true")
    p_verify.set_defaults(func=cmd_verify)

    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
