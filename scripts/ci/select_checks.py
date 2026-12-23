#!/usr/bin/env python3
"""Select CI work from the same changed-path calculation as completion receipts."""

from __future__ import annotations

import argparse
import fnmatch
from pathlib import Path

from scripts.ci.agent_completion_gate import changed_files, repository_root, resolve_commit


def load_rules() -> dict[str, tuple[str, ...]]:
    groups: dict[str, list[str]] = {}
    for line in Path(__file__).with_name("check-selection.tsv").read_text(encoding="utf-8").splitlines():
        if line and not line.startswith("#"):
            job, pattern = line.split("\t", 1)
            groups.setdefault(job, []).append(pattern)
    return {name: tuple(patterns) for name, patterns in groups.items()}


RESEARCH = load_rules()

PACKAGING_FILES = (
    "Cargo.toml",
    "Cargo.lock",
    "Package.swift",
    "tests/test_macos_distribution.py",
    "tests/test_cross_platform_distribution.py",
    ".github/workflows/rust-cli-core.yml",
)
PACKAGING_PREFIXES = (
    "scripts/distribution/",
    ".github/actions/setup-rust-ci/",
)
NATIVE_EXACT_FILES = (
    "Package.swift",
    "Cargo.toml",
    "Cargo.lock",
)
NATIVE_PREFIXES = (
    "Sources/",
    "scripts/apple/",
    ".github/",
    "scripts/ci/",
)
NATIVE_BASENAME_PREFIXES = (
    "apple_",
    "live_styles",
    "style_reconstruction",
)


def _is_apple_only_path(path: str) -> bool:
    return path == "Package.swift" or path.startswith(("Sources/", "scripts/apple/"))


def _touches_packaging_or_deps(path: str) -> bool:
    return path in PACKAGING_FILES or path.startswith(PACKAGING_PREFIXES)


def _needs_native_product(path: str) -> bool:
    if path in NATIVE_EXACT_FILES or path.startswith(NATIVE_PREFIXES):
        return True
    name = path.rsplit("/", 1)[-1]
    return name.startswith(NATIVE_BASENAME_PREFIXES)


def _parse_bool(value: str) -> bool:
    if value == "true":
        return True
    if value == "false":
        return False
    raise argparse.ArgumentTypeError(f"expected true or false, got {value!r}")


def select(
    paths: list[str],
    *,
    manual: bool = False,
    push: bool = False,
    draft: bool = False,
) -> dict[str, str]:
    code_paths = [path for path in paths if not path.endswith(".md")]
    pvt_only = not manual and bool(code_paths) and all(
        path.startswith(("scripts/apple/pvt_native_import/", "tests/fixtures/pvt_boot_status/"))
        or (path.count("/") == 1 and fnmatch.fnmatchcase(path, "tests/test_pvt*.py"))
        for path in code_paths
    )
    has_code = bool(code_paths) and not pvt_only
    apple_only = bool(code_paths) and all(_is_apple_only_path(path) for path in code_paths)
    touches_packaging = any(_touches_packaging_or_deps(path) for path in code_paths)
    needs_native = manual or (has_code and not draft and (push or any(_needs_native_product(path) for path in code_paths)))
    if needs_native:
        plan = "product"
        runner = "xcode-27"
    elif pvt_only:
        plan = "pvt"
        runner = "ubuntu-latest"
    elif has_code:
        plan = "portable"
        runner = "ubuntu-latest"
    else:
        plan = "documentation"
        runner = "ubuntu-latest"
    product = plan == "product"
    packaging = manual or (has_code and not draft and (push or touches_packaging))
    portable = manual or (not draft and not apple_only and (push or touches_packaging))
    portable_ubuntu = not manual and not draft and not portable and not apple_only and product
    result = {
        "runner": runner,
        "plan": plan,
        "product": str(product).lower(),
        "portable": str(portable).lower(),
        "portable_ubuntu": str(portable_ubuntu).lower(),
        "packaging": str(packaging).lower(),
    }
    for job, patterns in RESEARCH.items():
        selected = manual or (not draft and any(
            fnmatch.fnmatchcase(path, pattern)
            for path in code_paths for pattern in patterns
        ))
        # The PVT plan already runs the portable replays, without the training stack.
        result[job] = str(selected and not (pvt_only and job == "portable-evidence")).lower()
    return result


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", required=True)
    parser.add_argument("--head", required=True)
    parser.add_argument(
        "--event",
        choices=("pull_request", "push", "workflow_dispatch", "schedule"),
        required=True,
    )
    parser.add_argument("--draft", type=_parse_bool, default=False)
    args = parser.parse_args()
    repo = repository_root()
    head = resolve_commit(repo, args.head)
    if head != resolve_commit(repo, "HEAD"):
        parser.error("the checkout does not match the requested head")
    manual = args.event in ("workflow_dispatch", "schedule")
    if not args.base and not manual:
        parser.error("automatic runs require the event base commit")
    base = resolve_commit(repo, args.base or "HEAD^")
    paths = changed_files(repo, base, head)
    print("base=" + base)
    for name, value in select(
        paths,
        manual=manual,
        push=args.event == "push",
        draft=args.draft,
    ).items():
        print(name + "=" + value)


if __name__ == "__main__":
    main()
