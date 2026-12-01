#!/usr/bin/env python3
"""Regression tests for the repository's GitHub Actions configuration."""

from __future__ import annotations

from pathlib import Path
import fnmatch
import re
import unittest

REPOSITORY_ROOT = Path(__file__).resolve().parents[2]
WORKFLOW_ROOT = REPOSITORY_ROOT / ".github" / "workflows"
CONCURRENCY = (
    "concurrency:\n"
    "  group: ${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}\n"
    "  cancel-in-progress: true"
)


class WorkflowConfigurationTests(unittest.TestCase):
    @staticmethod
    def workflow(name: str) -> str:
        return (WORKFLOW_ROOT / name).read_text(encoding="utf-8")

    @classmethod
    def uploaded(cls, workflow: str, path: str) -> bool:
        for step in re.split(r"(?m)^      - ", cls.workflow(workflow)):
            if "uses: actions/upload-artifact@" not in step:
                continue
            match = re.search(r"(?m)^          path: (.+)$", step)
            if match is None:
                continue
            if match[1] == "|":
                patterns = re.findall(r"(?m)^            (\S.*)$", step[match.end():])
            else:
                patterns = [match[1]]
            for pattern in patterns:
                if path.startswith(pattern.rstrip("/") + "/") or fnmatch.fnmatchcase(path, pattern):
                    return True
        return False

    @staticmethod
    def event_block(workflow: str, event: str) -> str:
        match = re.search(rf"(?m)^  {re.escape(event)}:\n", workflow)
        if match is None:
            raise AssertionError(f"workflow is missing on.{event}")
        remaining = workflow[match.end() :]
        next_top_level = re.search(r"(?m)^  [A-Za-z0-9_-]+:", remaining)
        return remaining[: next_top_level.start() if next_top_level else None]

    def test_workflow_set_stays_converged_to_two_owners(self) -> None:
        expected = {"ci.yml", "portable-fast.yml"}
        actual = {path.name for path in WORKFLOW_ROOT.glob("*.yml")}
        self.assertEqual(
            actual,
            expected,
            "Keep CI converged to portable-fast.yml (cross-platform + fixtures) and ci.yml (exact-head product integration).",
        )

    def test_product_uploads_keep_receipts_without_media_or_pixel_dictionaries(self) -> None:
        for path in (
            "artifacts/product-integration/rust-tests.log",
            "artifacts/product-integration/texture/result.json",
            "artifacts/product-integration/orientation/expected.json",
            "artifacts/styles-acceptance/linear-thumbnail-roundtrip.json",
        ):
            with self.subTest(path=path):
                self.assertTrue(self.uploaded("ci.yml", path))
        for path in (
            "artifacts/product-integration/texture/case/styles-texture.heic",
            "artifacts/product-integration/texture/native/context/working.png",
            "artifacts/product-integration/texture/native/context/face.l8",
            "artifacts/product-integration/texture/native/context/stored-person-pixels.json",
            "artifacts/styles-acceptance/photo.heic",
        ):
            with self.subTest(path=path):
                self.assertFalse(self.uploaded("ci.yml", path), "media must stay on the runner")

    def test_completion_gate_has_the_required_exact_head_check_context(self) -> None:
        workflow = self.workflow("ci.yml")
        self.assertRegex(workflow, r"(?m)^  exact-head:\n    name: exact-head$")
        self.assertIn("EXPECTED_HEAD: ${{ github.event.pull_request.head.sha || github.sha }}", workflow)
        self.assertIn("ref: ${{ env.EXPECTED_HEAD }}", workflow)
        self.assertIn('--base "$XDREMUX_GATE_BASE"', workflow)
        self.assertIn("github.event.pull_request.base.sha || github.event.before", workflow)
        self.assertIn("XDREMUX_GATE_BASE: ${{ needs.changes.outputs.base }}", workflow)
        job = workflow.split("  exact-head:\n", 1)[1]
        self.assertIn("if: ${{ !cancelled() }}", job)
        self.assertIn('test "$SELECTION_RESULT" = success', job)

    def test_completion_gate_pr_trigger_is_always_on_without_paths(self) -> None:
        workflow = self.workflow("ci.yml")
        pull_request = self.event_block(workflow, "pull_request")
        self.assertEqual(pull_request.strip(), "")

    def test_both_workflows_are_read_only_main_pushed_exact_head_and_cached(self) -> None:
        for name in ("ci.yml", "portable-fast.yml"):
            with self.subTest(workflow=name):
                workflow = self.workflow(name)
                self.assertIn("permissions:\n  contents: read", workflow)
                self.assertIn(CONCURRENCY, workflow)
                push = self.event_block(workflow, "push")
                self.assertRegex(
                    push,
                    r"(?m)(?:^    branches:\s*\[main\]$|^    branches:\n(?:      - main\n)+)",
                )
                self.assertIn("persist-credentials: false", workflow)
                self.assertIn('test "$(git rev-parse HEAD)" = "$EXPECTED_HEAD"', workflow)
                self.assertIn("Swatinem/rust-cache@v2", workflow)
                for forbidden in ("contents: write", "secrets.", "pull_request_target", "git push", "inputs:"):
                    self.assertNotIn(forbidden, workflow)

    def test_portable_fast_workflow_has_path_filters_fast_fail_matrix_and_real_fixtures(self) -> None:
        workflow = self.workflow("portable-fast.yml")
        for event in ("push", "pull_request"):
            self.assertRegex(self.event_block(workflow, event), r"(?m)^    paths(?:-ignore)?:")
        self.assertIn("fast-lint-and-policy:", workflow)
        self.assertIn("cargo fmt --all -- --check", workflow)
        self.assertIn("cargo clippy --locked --workspace --all-targets -- -D warnings", workflow)
        self.assertIn("cargo test --locked --workspace --test invariants_props", workflow)
        self.assertIn("os: [ubuntu-latest, macos-latest, windows-latest]", workflow)
        self.assertIn("needs: fast-lint-and-policy", workflow)
        self.assertIn("sha256sum -c SHA256SUMS", workflow)
        self.assertIn("Inspect every ProXDR fixture through Rust", workflow)
        self.assertIn("Convert representative real fixtures through Rust CLI", workflow)
        self.assertNotIn("agent_completion_gate.py", workflow)

    def test_ci_caches_swiftpm_and_preserves_oriented_imageio_readback(self) -> None:
        workflow = self.workflow("ci.yml")
        self.assertIn("actions/cache@v4", workflow)
        self.assertIn("path: .build", workflow)
        self.assertIn("XDREMUX_ORIENTATION_OUTPUT:", workflow)
        plan = (REPOSITORY_ROOT / "scripts/ci/product-plan.json").read_text()
        self.assertIn("scripts/apple/read_oriented_heif_imageio.swift", plan)
        self.assertIn("artifacts/product-integration/orientation/expected.json", plan)
        self.assertIn("tests.validation.test_agent_completion_gate", plan)
        self.assertIn("tests.validation.test_workflow_configuration", plan)
        self.assertIn("scripts/validation/check_engine_plan_vectors.sh", plan)
        self.assertNotIn("apps/macos/XDRemuxApp", plan)

    def test_product_checks_have_one_execution_owner(self) -> None:
        self.assertFalse((WORKFLOW_ROOT / "completion-gate.yml").exists())
        self.assertIn("agent_completion_gate.py run", self.workflow("ci.yml"))
        self.assertNotIn("cargo test", self.workflow("ci.yml"))

    def test_runner_paths_are_defined_after_runner_allocation(self) -> None:
        workflow = self.workflow("ci.yml")
        job = workflow.split("  exact-head:\n", 1)[1]
        job_env = re.search(r"(?ms)^    env:\n(.*?)^    steps:", job)[1]
        self.assertNotIn("runner.", job_env)
        gate_step = workflow.split("- name: Run exact-HEAD completion gate", 1)[1].split("- name:", 1)[0]
        self.assertIn("XDREMUX_DERIVED_DATA:", gate_step)
        self.assertIn("runner.temp", gate_step)


if __name__ == "__main__":
    unittest.main()
