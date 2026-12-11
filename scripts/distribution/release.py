#!/usr/bin/env python3
"""Validate release tag/version consistency and packaged smoke receipts."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import tomllib

TAG_PATTERN = re.compile(r"^v([0-9]+)\.([0-9]+)(?:\.([0-9]+))?$")
PY_VERSION_PATTERN = re.compile(r'^__version__\s*=\s*"([^"]+)"\s*$', re.M)


def tag_to_semver(tag: str) -> str:
    match = TAG_PATTERN.fullmatch(tag.strip())
    if match is None:
        raise ValueError(f"Unsupported release tag format (expected vMAJOR.MINOR[.PATCH]): {tag!r}")
    major, minor, patch = match.group(1), match.group(2), match.group(3) or "0"
    return f"{int(major)}.{int(minor)}.{int(patch)}"


def validate_release_metadata(repo: Path, tag: str, notes: str = "") -> dict[str, str]:
    semver = tag_to_semver(tag)
    resolved_notes = notes.strip() or f"docs/releases/{tag}.md"
    notes_path = (repo / resolved_notes).resolve()
    if not notes_path.is_relative_to(repo.resolve()):
        raise ValueError(f"Release notes path escapes repository: {resolved_notes}")
    if not notes_path.is_file() or not notes_path.stat().st_size:
        raise ValueError(f"Missing or empty release notes file: {resolved_notes}")

    with (repo / "Cargo.toml").open("rb") as stream:
        workspace = tomllib.load(stream)
    workspace_version = workspace.get("workspace", {}).get("package", {}).get("version")
    members = workspace["workspace"]["members"]
    if not members:
        raise ValueError("Cargo workspace defines no members")
    for member in members:
        manifest = repo / member / "Cargo.toml"
        with manifest.open("rb") as stream:
            crate = tomllib.load(stream)
        raw_version = crate["package"]["version"]
        if isinstance(raw_version, dict) and raw_version.get("workspace") is True:
            crate_version = workspace_version
        else:
            crate_version = raw_version
        if crate_version != semver:
            raise ValueError(
                f"Crate {crate['package']['name']} version {crate_version!r} does not match tag {tag} ({semver})"
            )

    py_init = repo / "xdremux_py/__init__.py"
    if py_init.is_file():
        py_match = PY_VERSION_PATTERN.search(py_init.read_text(encoding="utf-8"))
        py_version = py_match.group(1) if py_match else None
        if py_version != semver:
            raise ValueError(f"xdremux_py version {py_version!r} does not match tag {tag} ({semver})")

    return {
        "tag": tag,
        "semver": semver,
        "notes": notes_path.relative_to(repo.resolve()).as_posix(),
    }


def verify_smoke_receipt(smoke_json: Path, expected_semver: str) -> dict:
    report = json.loads(smoke_json.read_text(encoding="utf-8"))
    if report.get("passed") is not True:
        raise ValueError(f"Package smoke test did not pass: {smoke_json}")
    expected_version = f"xdremux {expected_semver}"
    actual_version = report.get("cli_version")
    if actual_version != expected_version:
        raise ValueError(
            f"Packaged CLI version mismatch: expected {expected_version!r}, got {actual_version!r}"
        )
    return report


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)

    check_tag = commands.add_parser("validate-tag")
    check_tag.add_argument("--repo", type=Path, default=Path("."))
    check_tag.add_argument("--tag", required=True)
    check_tag.add_argument("--notes", default="")

    check_smoke = commands.add_parser("verify-smoke")
    check_smoke.add_argument("--smoke-json", required=True, type=Path)
    check_smoke.add_argument("--expected-semver", required=True)

    args = parser.parse_args()
    if args.command == "validate-tag":
        result = validate_release_metadata(args.repo.resolve(), args.tag, args.notes)
        for key, value in result.items():
            print(f"{key}={value}")
    else:
        verify_smoke_receipt(args.smoke_json, args.expected_semver)


if __name__ == "__main__":
    main()
