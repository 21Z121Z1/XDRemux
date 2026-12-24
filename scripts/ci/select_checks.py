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


def select(paths: list[str], *, manual: bool = False, draft: bool = False) -> dict[str, str]:
    code_paths = [path for path in paths if not path.endswith(".md")]
    pvt_only = not manual and bool(code_paths) and all(
        path.startswith(("scripts/apple/pvt_native_import/", "tests/fixtures/pvt_boot_status/"))
        or (path.count("/") == 1 and fnmatch.fnmatchcase(path, "tests/test_pvt*.py"))
        for path in code_paths
    )
    product = manual or (bool(code_paths) and not pvt_only)
    apple_only = bool(code_paths) and all(
        path == "Package.swift" or path.startswith(("Sources/", "scripts/apple/"))
        for path in code_paths
    )
    result = {
        "runner": "xcode-27" if product else "ubuntu-latest",
        "plan": "product" if product else "pvt" if pvt_only else "documentation",
        "product": str(product).lower(),
        "portable": str(manual or not apple_only).lower(),
    }
    for job, patterns in RESEARCH.items():
        # Draft PRs still run fast Linux policy regressions (portable-evidence)
        # but defer heavy or macOS-only experiments until ready_for_review.
        defer_draft = draft and not manual and job != "portable-evidence"
        selected = manual or (not defer_draft and any(
            fnmatch.fnmatchcase(path, pattern)
            for path in code_paths for pattern in patterns
        ))
        # The PVT plan already runs the portable replays, without the training stack.
        result[job] = str(selected and not (pvt_only and job == "portable-evidence")).lower()
    return result


def _parse_bool(value: str) -> bool:
    if value == "true":
        return True
    if value == "false":
        return False
    raise argparse.ArgumentTypeError(f"expected true or false, got {value!r}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", required=True)
    parser.add_argument("--head", required=True)
    parser.add_argument("--event", choices=("pull_request", "push", "workflow_dispatch"), required=True)
    parser.add_argument("--draft", type=_parse_bool, default=False)
    args = parser.parse_args()
    if args.draft and args.event != "pull_request":
        parser.error("--draft true is only valid for pull_request events")
    repo = repository_root()
    head = resolve_commit(repo, args.head)
    if head != resolve_commit(repo, "HEAD"):
        parser.error("the checkout does not match the requested head")
    if not args.base and args.event != "workflow_dispatch":
        parser.error("automatic runs require the event base commit")
    base = resolve_commit(repo, args.base or "HEAD^")
    paths = changed_files(repo, base, head)
    print("base=" + base)
    for name, value in select(paths, manual=args.event == "workflow_dispatch", draft=args.draft).items():
        print(name + "=" + value)


if __name__ == "__main__":
    main()
