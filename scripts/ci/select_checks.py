#!/usr/bin/env python3
"""Select CI work from the same changed-path calculation as completion receipts."""

from __future__ import annotations

import argparse
import fnmatch

from scripts.ci.agent_completion_gate import changed_files, repository_root, resolve_commit

RUST_BUILD = ("Cargo.toml", "crates/*/Cargo.toml", "Cargo.lock", "rust-toolchain*", ".cargo/**")
SWIFT_BUILD = ("Package.swift", "Package.resolved")
APPLE_NATIVE = RUST_BUILD + SWIFT_BUILD + (
    ".github/workflows/ci.yml",
    "scripts/ci/**",
    "scripts/apple/**",
    "Sources/**",
    "crates/xdremux-cli/**",
    "crates/xdremux-engine/**",
    "crates/xdremux-runtime/**",
    "crates/xdremux-heif/**",
    "crates/xdremux-codec/**",
    "crates/xdremux-hdr/**",
    "crates/xdremux-format/**",
    "crates/xdremux-metadata/**",
    "crates/xdremux-source/**",
    "crates/xdremux-container/**",
    "crates/xdremux-motion-photo/**",
    "fixtures/**",
)


def select(paths: list[str], *, manual: bool = False) -> dict[str, str]:
    code_paths = [path for path in paths if not path.endswith(".md")]
    product = manual or bool(code_paths)
    apple_native = manual or any(
        fnmatch.fnmatchcase(path, pattern)
        for path in code_paths
        for pattern in APPLE_NATIVE
    )
    return {
        "runner": "xcode-27" if product else "ubuntu-latest",
        "plan": "product" if product else "documentation",
        "product": str(product).lower(),
        "apple_native": str(apple_native).lower(),
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", required=True)
    parser.add_argument("--head", required=True)
    parser.add_argument(
        "--event",
        choices=("pull_request", "push", "workflow_dispatch"),
        required=True,
    )
    args = parser.parse_args()
    repo = repository_root()
    head = resolve_commit(repo, args.head)
    if head != resolve_commit(repo, "HEAD"):
        parser.error("the checkout does not match the requested head")
    if not args.base and args.event != "workflow_dispatch":
        parser.error("automatic runs require the event base commit")
    base = resolve_commit(repo, args.base or "HEAD^")
    paths = changed_files(repo, base, head)
    print("base=" + base)
    for name, value in select(paths, manual=args.event == "workflow_dispatch").items():
        print(name + "=" + value)


if __name__ == "__main__":
    main()
