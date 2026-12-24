"""Unit tests for the exact-SHA release eligibility gate."""
from __future__ import annotations

import unittest

from scripts.distribution.release_gate import (
    REQUIRED_NAMED_CHECKS,
    REQUIRED_WORKFLOWS,
    evaluate_release_gate,
)

SHA = "7ede8c74fb2061653f5be3ad6f347bf89a0cec41"
OTHER_SHA = "0000000000000000000000000000000000000000"
META = {"tag": "v1.5", "semver": "1.5.0", "notes": "docs/releases/v1.5.md", "english_notes": "docs/releases/v1.5.en.md"}


def _runs(conclusion: str = "success", status: str = "completed") -> list[dict]:
    return [
        {
            "id": 100 + index,
            "run_number": 10 + index,
            "run_attempt": 1,
            "path": path,
            "head_sha": SHA,
            "event": "push",
            "status": status,
            "conclusion": conclusion,
        }
        for index, path in enumerate(REQUIRED_WORKFLOWS)
    ]


def _checks(conclusion: str = "success", status: str = "completed") -> list[dict]:
    return [
        {"id": 500 + index, "name": name, "head_sha": SHA, "status": status, "conclusion": conclusion}
        for index, name in enumerate(REQUIRED_NAMED_CHECKS)
    ]


class ReleaseGateTests(unittest.TestCase):
    def test_release_gate_is_owned_by_the_single_runner_ci_workflow(self) -> None:
        self.assertEqual(REQUIRED_WORKFLOWS, (".github/workflows/ci.yml",))
        self.assertEqual(REQUIRED_NAMED_CHECKS, ("exact-head",))

    def test_all_green_on_exact_sha_passes_for_push_and_dispatch(self) -> None:
        report = evaluate_release_gate(_runs(), _checks(), SHA, META)
        self.assertTrue(report["passed"], report["problems"])
        self.assertEqual(report["sha"], SHA)

        dispatch_runs = _runs()
        for run in dispatch_runs:
            run["event"] = "workflow_dispatch"
        dispatch_report = evaluate_release_gate(dispatch_runs, _checks(), SHA, META)
        self.assertTrue(dispatch_report["passed"], dispatch_report["problems"])

    def test_cancelled_workflow_or_job_blocks_even_when_other_evidence_passes(self) -> None:
        runs = _runs()
        runs[0]["conclusion"] = "cancelled"
        report = evaluate_release_gate(runs, _checks(), SHA, META)
        self.assertFalse(report["passed"])
        self.assertTrue(any("ci.yml" in p for p in report["problems"]))

        checks = _checks()
        next(c for c in checks if c["name"] == "exact-head")["conclusion"] = "cancelled"
        report = evaluate_release_gate(_runs(), checks, SHA, META)
        self.assertFalse(report["passed"])
        self.assertTrue(any("exact-head" in p for p in report["problems"]))

    def test_missing_skipped_or_foreign_sha_evidence_never_passes(self) -> None:
        report = evaluate_release_gate([], _checks(), SHA, META)
        self.assertFalse(report["passed"])

        report = evaluate_release_gate(_runs(), [], SHA, META)
        self.assertFalse(report["passed"])

        skipped_checks = _checks()
        skipped_checks[0]["conclusion"] = "skipped"
        report = evaluate_release_gate(_runs(), skipped_checks, SHA, META)
        self.assertFalse(report["passed"])

        foreign_runs = _runs()
        foreign_runs[0]["head_sha"] = OTHER_SHA
        foreign_checks = _checks()
        for check in foreign_checks:
            check["head_sha"] = OTHER_SHA
        report = evaluate_release_gate(foreign_runs, foreign_checks, SHA, META)
        self.assertFalse(report["passed"])

    def test_pull_request_runs_do_not_satisfy_push_dispatch_requirement(self) -> None:
        runs = _runs()
        for run in runs:
            run["event"] = "pull_request"
        report = evaluate_release_gate(runs, _checks(), SHA, META)
        self.assertFalse(report["passed"])

    def test_latest_run_on_sha_must_be_successful(self) -> None:
        runs = _runs()
        newer_failure = {**runs[0], "id": 999, "run_number": 99, "conclusion": "failure"}
        report = evaluate_release_gate([*runs, newer_failure], _checks(), SHA, META)
        self.assertFalse(report["passed"])

        newer_success = {**runs[0], "id": 1000, "run_number": 100, "conclusion": "success"}
        report = evaluate_release_gate([*runs, newer_failure, newer_success], _checks(), SHA, META)
        self.assertTrue(report["passed"], report["problems"])

    def test_non_gate_workflows_do_not_gate_or_duplicate_single_runner_release_ci(self) -> None:
        extra_runs = [
            {
                "id": 700,
                "run_number": 5,
                "run_attempt": 1,
                "path": ".github/workflows/rust-cli-core.yml",
                "head_sha": SHA,
                "event": "workflow_dispatch",
                "status": "completed",
                "conclusion": "cancelled",
            },
            {
                "id": 701,
                "run_number": 5,
                "run_attempt": 1,
                "path": ".github/workflows/performance.yml",
                "head_sha": SHA,
                "event": "workflow_dispatch",
                "status": "completed",
                "conclusion": "failure",
            },
        ]
        extra_checks = [
            {"id": 800, "name": "portable-cli (windows-latest)", "head_sha": SHA,
             "status": "completed", "conclusion": "failure"},
        ]
        report = evaluate_release_gate([*_runs(), *extra_runs], [*_checks(), *extra_checks], SHA, META)
        self.assertTrue(report["passed"], report["problems"])


if __name__ == "__main__":
    unittest.main()
