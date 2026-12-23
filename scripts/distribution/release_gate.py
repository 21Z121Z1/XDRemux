#!/usr/bin/env python3
"""Fail-closed release eligibility gate for an exact Git commit SHA.

Before ``release.yml`` creates a Draft Release, every required product workflow must have a
completed, successful push/workflow_dispatch run on the exact commit SHA being packaged, and
critical named checks (exact-head, rust-performance, all three portable-cli jobs, and real
ProXDR fixtures) must have completed successfully on that same SHA. Cancelled, skipped,
in-progress, missing, or foreign-SHA evidence is never accepted as success.

Packaging and Draft Release creation do not replace product CI, so this module lives inside
the existing release workflow rather than running or re-implementing any test suite.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import quote
from urllib.request import Request, urlopen

if __package__:
    from .release import validate_release_metadata
else:
    from release import validate_release_metadata

REQUIRED_WORKFLOWS = (
    ".github/workflows/ci.yml",
    ".github/workflows/rust-cli-core.yml",
    ".github/workflows/performance.yml",
    ".github/workflows/rust-proxdr-real-fixtures.yml",
)

# Exact check-run names that must individually report completed+success on the target SHA.
REQUIRED_NAMED_CHECKS = (
    "exact-head",
    "rust-performance",
    "portable-cli (ubuntu-latest)",
    "portable-cli (windows-latest)",
    "portable-cli (macos-latest)",
)


def _latest_run_for_workflow(workflow_runs: list[dict], workflow_path: str, sha: str) -> dict | None:
    candidates = [
        run for run in workflow_runs
        if str(run.get("path", "")).split("@", 1)[0] == workflow_path
        and run.get("head_sha") == sha
        and run.get("event") in ("push", "workflow_dispatch")
    ]
    if not candidates:
        return None
    return max(candidates, key=lambda r: (int(r.get("run_number") or 0), int(r.get("run_attempt") or 0)))


def evaluate_release_gate(
    workflow_runs: list[dict],
    check_runs: list[dict],
    sha: str,
    repo_meta: dict[str, str],
) -> dict:
    problems: list[str] = []
    workflows_report: list[dict] = []
    for workflow_path in REQUIRED_WORKFLOWS:
        run = _latest_run_for_workflow(workflow_runs, workflow_path, sha)
        if run is None:
            problems.append(
                f"No push/workflow_dispatch run for {workflow_path} on exact SHA {sha}; "
                f"dispatch it on this commit before releasing"
            )
            workflows_report.append({"path": workflow_path, "status": "missing", "passed": False})
            continue
        status = run.get("status")
        conclusion = run.get("conclusion")
        ok = status == "completed" and conclusion == "success"
        if not ok:
            problems.append(
                f"{workflow_path} run {run.get('id')} on {sha} is {status}/{conclusion} (requires completed/success)"
            )
        workflows_report.append({
            "path": workflow_path,
            "id": run.get("id"),
            "url": run.get("html_url"),
            "head_sha": run.get("head_sha"),
            "status": status,
            "conclusion": conclusion,
            "passed": ok,
        })

    # Deduplicate check runs by name keeping the highest attempt/id on the target SHA.
    latest_by_name: dict[str, dict] = {}
    for check in check_runs:
        if check.get("head_sha") != sha:
            continue
        name = str(check.get("name", ""))
        previous = latest_by_name.get(name)
        if previous is None or int(check.get("id") or 0) > int(previous.get("id") or 0):
            latest_by_name[name] = check

    checks_report: list[dict] = []
    for name in REQUIRED_NAMED_CHECKS:
        check = latest_by_name.get(name)
        ok = check is not None and check.get("status") == "completed" and check.get("conclusion") == "success"
        if not ok:
            state = "missing" if check is None else f"{check.get('status')}/{check.get('conclusion')}"
            problems.append(f"Required check {name!r} on {sha} is {state} (requires completed/success)")
        checks_report.append({
            "name": name,
            "status": "missing" if check is None else check.get("status"),
            "conclusion": None if check is None else check.get("conclusion"),
            "passed": ok,
        })

    proxdr_successes = [
        check for check in latest_by_name.values()
        if str(check.get("name", "")).startswith("real-proxdr")
        and check.get("status") == "completed"
        and check.get("conclusion") == "success"
    ]
    if not proxdr_successes:
        problems.append(f"No successful real-proxdr check run found on exact SHA {sha}")

    return {
        "schema_version": 1,
        "sha": sha,
        "tag": repo_meta.get("tag"),
        "semver": repo_meta.get("semver"),
        "notes": repo_meta.get("notes"),
        "bilingual_notes": repo_meta.get("bilingual_notes"),
        "workflows": workflows_report,
        "required_checks": checks_report,
        "proxdr_success_count": len(proxdr_successes),
        "problems": problems,
        "passed": not problems,
    }


class GitHubReader:
    def __init__(self, repository: str, token: str) -> None:
        if "/" not in repository:
            raise ValueError(f"GITHUB_REPOSITORY must be owner/repo, got {repository!r}")
        if not token:
            raise ValueError("GH_TOKEN or GITHUB_TOKEN is required to query GitHub Actions")
        self.base = f"https://api.github.com/repos/{repository}"
        self.token = token

    def _get_json(self, path: str) -> dict:
        request = Request(
            f"{self.base}{path}",
            headers={
                "Accept": "application/vnd.github+json",
                "Authorization": f"Bearer {self.token}",
                "X-GitHub-Api-Version": "2022-11-28",
                "User-Agent": "xdremux-release-gate",
            },
        )
        try:
            with urlopen(request, timeout=60) as response:
                return json.loads(response.read().decode("utf-8"))
        except HTTPError as error:
            body = error.read().decode("utf-8", errors="replace")[:300]
            raise RuntimeError(f"GitHub API {path} failed with HTTP {error.code}: {body}") from error

    def workflow_runs(self, sha: str) -> list[dict]:
        runs: list[dict] = []
        for page in range(1, 6):
            data = self._get_json(
                f"/actions/runs?head_sha={quote(sha)}&per_page=100&page={page}&exclude_pull_requests=true"
            )
            batch = data.get("workflow_runs") or []
            runs.extend(run for run in batch if run.get("head_sha") == sha)
            if len(batch) < 100:
                break
        return runs

    def check_runs(self, sha: str) -> list[dict]:
        checks: list[dict] = []
        for page in range(1, 11):
            data = self._get_json(f"/commits/{quote(sha)}/check-runs?per_page=100&page={page}")
            batch = data.get("check_runs") or []
            checks.extend(check for check in batch if check.get("head_sha") == sha)
            if len(batch) < 100:
                break
        return checks


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=Path("."))
    parser.add_argument("--sha", required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--notes", default="")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()

    repo = args.repo.resolve()
    meta = validate_release_metadata(repo, args.tag, args.notes)
    notes_text = (repo / meta["notes"]).read_text(encoding="utf-8")
    if "## English" not in notes_text or "## 简体中文" not in notes_text:
        raise SystemExit(
            f"Release notes {meta['notes']} must contain both '## English' and '## 简体中文' sections"
        )
    meta["bilingual_notes"] = True

    repository = os.environ.get("GITHUB_REPOSITORY", "21Z121Z1/XDRemux")
    token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN") or ""
    reader = GitHubReader(repository, token)
    report = evaluate_release_gate(
        reader.workflow_runs(args.sha), reader.check_runs(args.sha), args.sha, meta,
    )
    payload = json.dumps(report, indent=2) + "\n"
    if args.output is not None:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(payload, encoding="utf-8")
    print(payload, end="")
    if not report["passed"]:
        raise SystemExit("Release eligibility gate failed for exact SHA " + args.sha)


if __name__ == "__main__":
    main()
