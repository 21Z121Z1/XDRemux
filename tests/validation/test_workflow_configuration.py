#!/usr/bin/env python3
"""Regression tests for the repository's GitHub Actions configuration."""

from __future__ import annotations

from pathlib import Path
import fnmatch
import re
import subprocess
import unittest

REPOSITORY_ROOT = Path(__file__).resolve().parents[2]
WORKFLOW_ROOT = REPOSITORY_ROOT / ".github" / "workflows"


def research_jobs_from_rules() -> tuple[str, ...]:
    jobs: list[str] = []
    for line in (REPOSITORY_ROOT / "scripts/ci/check-selection.tsv").read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        job = stripped.split("\t", 1)[0]
        if job not in jobs:
            jobs.append(job)
    return tuple(jobs)


RESEARCH = research_jobs_from_rules()
CONCURRENCY = (
    "concurrency:\n"
    "  group: ${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}\n"
    "  cancel-in-progress: true"
)
PRODUCT_CONCURRENCY_GROUP = (
    "group: ${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}"
)
PRODUCT_CANCEL_IN_PROGRESS = "cancel-in-progress: ${{ github.event_name == 'pull_request' }}"


class WorkflowConfigurationTests(unittest.TestCase):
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

    def test_product_uploads_keep_receipts_without_media_or_pixel_dictionaries(self):
        for path in ("artifacts/product-integration/rust-tests.log",
                     "artifacts/product-integration/texture/result.json",
                     "artifacts/product-integration/orientation/expected.json",
                     "artifacts/styles-acceptance/linear-thumbnail-roundtrip.json"):
            with self.subTest(path=path):
                self.assertTrue(self.uploaded("ci.yml", path))
        for path in ("artifacts/product-integration/texture/case/styles-texture.heic",
                     "artifacts/product-integration/texture/native/context/working.png",
                     "artifacts/product-integration/texture/native/context/face.l8",
                     "artifacts/product-integration/texture/native/context/stored-person-pixels.json",
                     "artifacts/styles-acceptance/photo.heic"):
            with self.subTest(path=path):
                self.assertFalse(self.uploaded("ci.yml", path), "media must stay on the runner")

    def test_research_uploads_keep_scores_without_photos_or_render_buffers(self):
        for path in ("${{ runner.temp }}/styles-version-native.json",
                     "artifacts/tone-response/report/tone-response.json",
                     "artifacts/tone-response/asymmetry/asymmetry.json",
                     "artifacts/system-heif-hdr-measurement/tone-shape.json",
                     "artifacts/system-heif-hdr-measurement/tone/consumer-run.json",
                     "artifacts/system-heif-hdr-measurement/tone/diagnostics/consumer.stderr.log"):
            with self.subTest(path=path):
                self.assertTrue(self.uploaded("research.yml", path))
        for path in ("${{ runner.temp }}/styles-photos-import/styles-v15.heic",
                     "artifacts/tone-response/generated/portrait.heic",
                     "artifacts/tone-response/report/comparisons/portrait.png",
                     "artifacts/tone-response/xdremux/photo/tone-0/renderer-0/_outputImageTexture.bin",
                     "artifacts/tone-response/xdremux/photo/pixels.json",
                     "artifacts/system-heif-hdr-measurement/lhdr-v1-01.system.heic",
                     "artifacts/system-heif-hdr-measurement/tone/photo/pixels.f32",
                     "artifacts/system-heif-hdr-measurement/tone/photo/tone-0/renderer-0/trace.json",
                     "artifacts/system-heif-hdr-measurement/tone/photo/tone-0/facts.json",
                     "artifacts/system-heif-hdr-measurement/tone/consumer-compat/heif_dump.py"):
            with self.subTest(path=path):
                self.assertFalse(self.uploaded("research.yml", path), "only scored reports may leave the runner")

    def test_pvt_native_import_uses_an_owned_simulator_and_keeps_only_receipts(self):
        workflow = self.workflow("research.yml")
        job = workflow.split("  pvt-native-import:\n", 1)[1]
        self.assertIn("runs-on: xcode-27", job)
        self.assertIn("EXPECTED_HEAD: ${{ github.event.pull_request.head.sha || github.sha }}", job)
        steps = re.split(r"(?m)^      - ", job)[1:]
        checkouts = [step for step in steps if step.startswith("uses: actions/checkout@")]
        self.assertEqual(len(checkouts), 1, "the current product and probe share one clean source checkout")
        self.assertIn("ref: ${{ env.EXPECTED_HEAD }}", checkouts[0])
        self.assertIn("persist-credentials: false", checkouts[0])
        self.assertNotIn("path:", checkouts[0])
        execution = next(step for step in steps if "readiness_control.py" in step)
        self.assertIn('python3 "$GITHUB_WORKSPACE/scripts/apple/pvt_native_import/readiness_control.py"', execution)
        self.assertIn('--repo "$GITHUB_WORKSPACE"', execution)
        self.assertIn('--expected-head "$EXPECTED_HEAD"', execution)
        self.assertIn('--required-runtime com.apple.CoreSimulator.SimRuntime.iOS-27-0', execution)
        self.assertIn('--required-device-type com.apple.CoreSimulator.SimDeviceType.iPhone-11', execution)
        self.assertIn('CARGO_TARGET_DIR: ${{ github.workspace }}/target', job)
        self.assertNotIn("--expected-product-head", execution)
        self.assertNotIn("--expected-harness-head", execution)
        self.assertNotRegex(job, r"\b[0-9a-f]{40}\b", "the current-source experiment must not freeze a historical pin")
        self.assertIn("needs: changes", job, "only check selection precedes the single control/product job")
        self.assertIn("github.event.repository.private == false", job)
        self.assertIn("github.event.repository.visibility == 'public'", job)
        self.assertIn("--execute-owned-simulator", job)
        self.assertNotIn("continue-on-error", job)
        self.assertNotIn("|| true", job)
        self.assertNotRegex(job, r"runs-on: .*-(?:large|xlarge)")
        prefix = "${{ runner.temp }}/pvt-native-import/pvt-native-owned/"
        for name in ("result.json", "baseline.json", "after.json", "share.json", "share-transfer.json", "test-share-ui.stderr"):
            self.assertTrue(self.uploaded("research.yml", prefix + name))
        for name in ("synthetic-motion.jpg", "synthetic.mp4", "capture.pvt/image.heic",
                     "readback/resource-0.bin", "PVTReadback.app/Info.plist", "share-results.xcresult/Info.plist"):
            self.assertFalse(self.uploaded("research.yml", prefix + name))
        control_prefix = "${{ runner.temp }}/pvt-readiness-control/control-owned/"
        self.assertTrue(self.uploaded("research.yml", control_prefix + "result.json"))
        self.assertTrue(self.uploaded("research.yml", control_prefix + "control-listapps.stdout"))
        self.assertFalse(self.uploaded("research.yml", control_prefix + "capture.pvt/image.heic"))

    @staticmethod
    def workflow(name: str) -> str:
        return (WORKFLOW_ROOT / name).read_text(encoding="utf-8")

    @staticmethod
    def event_block(workflow: str, event: str) -> str:
        match = re.search(rf"(?m)^  {re.escape(event)}:\n", workflow)
        if match is None:
            raise AssertionError(f"workflow is missing on.{event}")
        remaining = workflow[match.end() :]
        next_top_level = re.search(r"(?m)^  [A-Za-z0-9_-]+:", remaining)
        return remaining[: next_top_level.start() if next_top_level else None]

    def test_completion_gate_has_the_required_exact_head_check_context(self) -> None:
        workflow = self.workflow("ci.yml")
        self.assertRegex(workflow, r"(?m)^  exact-head:\n    name: exact-head$")
        self.assertIn("EXPECTED_HEAD: ${{ github.event.pull_request.head.sha || github.sha }}", workflow)
        self.assertIn("ref: ${{ env.EXPECTED_HEAD }}", workflow)
        self.assertIn('--base "$XDREMUX_GATE_BASE"', workflow)
        self.assertIn("github.event.pull_request.base.sha || github.event.before", workflow)
        self.assertIn("XDREMUX_GATE_BASE: ${{ needs.changes.outputs.base }}", workflow)
        job = workflow.split("  exact-head:\n", 1)[1]
        self.assertIn("!cancelled()", job)
        self.assertIn("github.event.pull_request.draft", job)
        self.assertIn('test "$CHANGES_RESULT" = success', job)
        self.assertIn('test "$PORTABLE_CHECKS_RESULT" = success', job)
        self.assertIn('test "$PORTABLE_TESTS_RESULT" = success', job)
        self.assertIn('test "$APPLE_NATIVE_RESULT" = success', job)
        self.assertIn("xdremux-ci gate merge-verify", job)
        self.assertIn("XDREMUX_RECEIPT_VERIFY", job)

    def test_completion_gate_pr_trigger_is_always_on_without_paths(self) -> None:
        workflow = self.workflow("ci.yml")
        pull_request = self.event_block(workflow, "pull_request")
        self.assertNotIn("paths", pull_request)
        self.assertIn("ready_for_review", pull_request)

    def test_product_workflows_avoid_queue_timeouts_and_draft_runner_contention(self) -> None:
        for name in ("ci.yml", "performance.yml", "rust-cli-core.yml", "rust-proxdr-real-fixtures.yml"):
            with self.subTest(workflow=name):
                workflow = self.workflow(name)
                self.assertIn(PRODUCT_CANCEL_IN_PROGRESS, workflow)
                self.assertNotIn("cancel-in-progress: true", workflow)
        # Portable CLI tests run on their native OS pools only (never macos-latest
        # competing on xcode-27 with exact-head), and macOS packages are manual replay.
        cli_core = self.workflow("rust-cli-core.yml")
        self.assertIn("name: portable-cli (${{ matrix.os }})", cli_core)
        self.assertIn("\n    runs-on: ${{ matrix.os }}\n", cli_core)
        self.assertIn('fromJSON(\'["ubuntu-latest", "windows-latest"]\')', cli_core)
        macos_package_if = cli_core.split("  macos-package:\n", 1)[1].split("    runs-on:", 1)[0]
        self.assertIn("github.event_name == 'workflow_dispatch'", macos_package_if)
        # Deep performance diagnostics are manual-only so main/PR runs have one
        # xcode-27 owner (ci.yml exact-head). Non-draft PRs still run exact-head fully.
        performance = self.workflow("performance.yml")
        performance_events = performance.split("permissions:", 1)[0]
        self.assertIn("  workflow_dispatch:", performance_events)
        self.assertNotIn("  pull_request:", performance_events)
        self.assertNotIn("  push:", performance_events)
        self.assertIn("!github.event.pull_request.draft", performance.split("  rust-performance:\n", 1)[1])
        self.assertIn("!github.event.pull_request.draft", self.workflow("ci.yml").split("  exact-head:\n", 1)[1])
        self.assertFalse((WORKFLOW_ROOT / "weekly-agent-fix.yml").exists())

    def test_release_gate_is_single_runner_and_non_competing(self) -> None:
        release_gate_rs = (REPOSITORY_ROOT / "scripts/ci/rust/src/release_gate.rs").read_text(encoding="utf-8")
        self.assertIn('REQUIRED_WORKFLOWS: [&str; 1] = [".github/workflows/ci.yml"]', release_gate_rs)
        self.assertIn('REQUIRED_NAMED_CHECKS: [&str; 1] = ["exact-head"]', release_gate_rs)
        ci = self.workflow("ci.yml")
        # Exactly one job in ci.yml allocates an xcode-27 runner (apple-native);
        # portable checks/tests and the exact-head aggregator run on ubuntu-latest.
        self.assertEqual(len(re.findall(r"(?m)^    runs-on: xcode-27$", ci)), 1)
        apple_job = ci.split("  apple-native:\n", 1)[1].split("\n  exact-head:\n", 1)[0]
        self.assertIn("runs-on: xcode-27", apple_job)
        for step in (
            "Build targeted release product and Apple adapter once",
            "Run minimal real Apple Framework consumer DAG",
            "Measure and enforce stable-runner performance budget",
        ):
            self.assertIn(f"- name: {step}", apple_job)
        self.assertIn("scripts/performance/check_performance_budget.py", apple_job)
        self.assertIn("performance_numeric", apple_job)
        self.assertIn("characterize_apple_adapter_launches.py", apple_job)
        self.assertNotIn("--workspace --all-targets --release", apple_job)
        self.assertNotIn("rust-performance", ci)
        self.assertNotIn("cargo test", ci)
        self.assertNotIn("Temporary ", ci)
        self.assertNotIn("probe_photos_style_capability", ci)
        # Hosted macOS runners still ship bash 3.2: expanding an empty array
        # under `set -u` aborts with "unbound variable". Optional flags must
        # stay scalars expanded via `${flag:+...}`.
        for name in ("ci.yml", "performance.yml"):
            self.assertNotIn("advisory_args", self.workflow(name))
        self.assertIn('advisory_flag=""', apple_job)
        self.assertIn('${advisory_flag:+"$advisory_flag"}', apple_job)
        exact_job = ci.split("  exact-head:\n", 1)[1]
        self.assertIn("runs-on: ubuntu-latest", exact_job)
        self.assertIn("needs: [changes, docs-or-pvt, portable-checks, portable-tests, apple-native]", exact_job)

    def test_optional_ci_flags_survive_macos_bash_3_2_under_set_u(self) -> None:
        # Exercise the exact scalar idiom used by ci.yml and performance.yml
        # so reverting to an optional bash array fails on the hosted bash 3.2.
        script = (
            "set -euo pipefail\n"
            'advisory_flag=""\n'
            'if [[ "${1:-}" == pull_request ]]; then advisory_flag="--advisory-timing"; fi\n'
            'printf "[%s]" ${advisory_flag:+"$advisory_flag"}\n'
        )
        for event, expected in (("workflow_dispatch", "[]"), ("pull_request", "[--advisory-timing]")):
            with self.subTest(event=event):
                completed = subprocess.run(
                    ["/bin/bash", "-c", script, "workflow", event],
                    capture_output=True, text=True, check=True,
                )
                self.assertEqual(completed.stdout, expected)

    def test_required_workflow_pushes_are_main_only(self) -> None:
        for name in ("ci.yml", "rust-proxdr-real-fixtures.yml"):
            with self.subTest(workflow=name):
                push = self.event_block(self.workflow(name), "push")
                self.assertRegex(
                    push,
                    r"(?m)(?:^    branches:\s*\[main\]$|^    branches:\n(?:      - main\n)+)",
                )
        for name in ("performance.yml", "rust-cli-core.yml"):
            with self.subTest(no_push_workflow=name):
                events = self.workflow(name).split("permissions:", 1)[0]
                self.assertIsNone(re.search(r"(?m)^  push:\n", events))

    def test_push_path_filters_remain_present(self) -> None:
        for name in ("rust-proxdr-real-fixtures.yml",):
            with self.subTest(workflow=name):
                push = self.event_block(self.workflow(name), "push")
                self.assertRegex(push, r"(?m)^    paths(?:-ignore)?:")

    def test_workflow_set_stays_minimal(self) -> None:
        expected = {
            "ci.yml",
            "performance.yml",
            "rust-cli-core.yml",
            "rust-proxdr-real-fixtures.yml",
            # One reusable research-evidence workflow, not a product gate or
            # another per-hypothesis writer. Historical one-shot workflows stay out.
            "research.yml",
            # One reusable Draft Release workflow for tagged or manually dispatched releases.
            "release.yml",
        }
        actual = {path.name for path in WORKFLOW_ROOT.glob("*.yml")}
        self.assertEqual(actual, expected,
                         "Use ci.yml for product regressions or research.yml for experiments; "
                         "a new workflow needs a distinct maintained owner.")

    def test_research_evidence_is_read_only_exact_head_and_separate(self) -> None:
        workflow = self.workflow("research.yml")
        self.assertIn("permissions:\n  contents: read", workflow)
        self.assertIn("ref: ${{ github.event.pull_request.head.sha || github.sha }}", workflow)
        self.assertIn(CONCURRENCY, workflow)
        self.assertIn("    branches: [main]", self.event_block(workflow, "push"))
        for owner in ("research.yml", "ci.yml"):
            with self.subTest(workflow=owner):
                changes = self.workflow(owner).split("\n  changes:\n", 1)[1]
                job = re.split(r"(?m)^  [a-z][a-z0-9-]*:", changes, maxsplit=1)[0]
                self.assertIn("cargo run --quiet --offline --locked --manifest-path scripts/ci/rust/Cargo.toml", job)
                self.assertIn('--base "$BASE_SHA" --head "$EXPECTED_HEAD" --event "$EVENT_NAME"', job)
                self.assertIn('>> "$GITHUB_OUTPUT"', job)
                self.assertIn("sparse-checkout: scripts/ci", job)
        for forbidden in ("contents: write", "secrets.", "pull_request_target", "git push",
                          "agent_completion_gate.py"):
            self.assertNotIn(forbidden, workflow)
        self.assertIn("research.video_styles.smoke", workflow)

    def test_manual_evidence_runs_are_read_only_and_accept_no_inputs(self) -> None:
        # Exact-main acceptance sometimes needs a workflow whose path filter
        # did not fire. Manual replay may not accept alternate code or secrets.
        workflow = self.workflow("rust-proxdr-real-fixtures.yml")
        self.assertRegex(workflow, r"(?m)^  workflow_dispatch:\s*\n\npermissions:")
        self.assertIn("permissions:\n  contents: read", workflow)
        for forbidden in ("inputs:", "contents: write", "secrets.", "pull_request_target"):
            self.assertNotIn(forbidden, workflow)

    def test_manual_selection_only_accepts_supported_jobs_and_defaults_to_all(self):
        for name, field, supported in (
            ("research.yml", "job", RESEARCH),
            ("rust-cli-core.yml", "target", (
                "ubuntu-latest", "windows-latest",
                "linux-package", "windows-package", "macos-package",
            )),
        ):
            with self.subTest(workflow=name):
                workflow = self.workflow(name)
                dispatch = self.event_block(workflow, "workflow_dispatch")
                self.assertEqual(re.findall(r"(?m)^      ([\w-]+):$", dispatch), [field])
                self.assertIn("type: choice", dispatch)
                self.assertIn("default: all", dispatch)
                self.assertEqual(set(re.findall(r"(?m)^          - ([\w-]+)$", dispatch)), {"all", *supported})
                self.assertIn("permissions:\n  contents: read", workflow)
                self.assertNotRegex(workflow, r"(?m)^ +ref:.*inputs\.")
        self.assertIn('--research-job "$REQUESTED_JOB"', self.workflow("research.yml"))
        self.assertIn("github.event_name != 'workflow_dispatch'", self.workflow("rust-cli-core.yml"))

    def test_rust_jobs_share_platform_and_provider_scoped_dependency_caches(self):
        action = (REPOSITORY_ROOT / ".github/actions/setup-rust-ci/action.yml").read_text()
        for required in ("shared-key:", "ImageOS XDREMUX_NATIVE_", "PKG_CONFIG_",
                         "cache-bin: false", "cache-workspace-crates: false", "cache-on-failure: false"):
            self.assertIn(required, action)
        self.assertNotIn("ImageVersion", action)
        for name in ("ci.yml", "research.yml", "rust-cli-core.yml", "rust-proxdr-real-fixtures.yml"):
            with self.subTest(workflow=name):
                self.assertIn("cache-group: system-hevc-debug", self.workflow(name))
        for name in ("research.yml", "rust-proxdr-real-fixtures.yml"):
            with self.subTest(workflow=name):
                for consumer in re.findall(r"uses: \./\.github/actions/setup-rust-ci\n(?:        [^\n]*\n)+", self.workflow(name)):
                    self.assertIn("save-cache: false", consumer)
        self.assertIn("cache-group: system-hevc-release", self.workflow("performance.yml"))
        self.assertIn("cache-group: pinned-hevc-release", self.workflow("rust-cli-core.yml"))

    def test_native_dependency_cache_preserves_installation_and_release_smoke_test(self):
        workflow = self.workflow("rust-cli-core.yml")
        native_action = (REPOSITORY_ROOT / ".github/actions/setup-native-hevc/action.yml").read_text(encoding="utf-8")
        portable = workflow.split("  linux-package:", 1)[0]
        self.assertIn("uses: ./.github/actions/setup-native-hevc", portable)
        self.assertIn('rustc-link-lib = ["heif"]', portable)
        self.assertIn("Copy-Item $cargoConfig .cargo/config.toml", portable)
        self.assertIn(r"xdremux-native\prefix\bin", portable)
        self.assertIn("cache-group: pinned-hevc-debug", portable)
        self.assertNotIn("vcpkg.exe", portable)
        self.assertIn("scripts/distribution/smoke_macos.py", workflow)
        self.assertNotIn("cache-hit", workflow)
        # Sealed exact-key native prefix cache: no fuzzy restore-keys, no ImageVersion churn, fail-closed verify on hit.
        self.assertIn("uses: actions/cache@v6", native_action)
        self.assertIsNone(re.search(r"(?m)^\s*restore-keys:", native_action))
        self.assertNotIn("ImageVersion", native_action)
        self.assertIn("ImageOS", native_action)
        self.assertIn("xdremux-ci native-cache verify", native_action)
        self.assertIn("xdremux-ci native-cache seal", native_action)
        self.assertIn("scripts/distribution/linux.py build-native", native_action)
        self.assertIn("scripts/distribution/windows.py build-native", native_action)
        self.assertIn("scripts/distribution/build_native.py", native_action)
        self.assertIn("uses: ./.github/actions/setup-native-hevc", self.workflow("release.yml"))

    def test_portability_and_fixtures_test_the_requested_exact_head(self) -> None:
        for name in ("rust-cli-core.yml", "rust-proxdr-real-fixtures.yml"):
            with self.subTest(workflow=name):
                workflow = self.workflow(name)
                self.assertIn("ref: ${{ github.event.pull_request.head.sha || github.sha }}", workflow)
                self.assertIn("persist-credentials: false", workflow)
                self.assertIn("EXPECTED_HEAD: ${{ github.event.pull_request.head.sha || github.sha }}", workflow)
                self.assertIn('test "$(git rev-parse HEAD)" = "$EXPECTED_HEAD"', workflow)

    def test_real_media_baseline_reports_warnings_while_candidate_stays_strict(self) -> None:
        workflow = self.workflow("rust-proxdr-real-fixtures.yml")
        steps = re.split(r"(?m)^      - ", workflow)
        baseline_step = next(step for step in steps if "name: Build the baseline Rust CLI" in step)
        candidate_step = next(step for step in steps if "name: Build canonical Rust CLI" in step)
        self.assertIn("CARGO_BUILD_WARNINGS: warn", baseline_step)
        self.assertNotIn("CARGO_BUILD_WARNINGS", candidate_step)
        self.assertEqual(workflow.count("CARGO_BUILD_WARNINGS"), 1)

    def test_native_research_failure_artifacts_are_not_a_success_waiver(self) -> None:
        workflow = self.workflow("research.yml")
        self.assertIn("- uses: actions/upload-artifact@v7\n        if: ${{ always() }}", workflow)
        self.assertIn('> "$RUNNER_TEMP/video-style-evidence.json"', workflow)
        self.assertNotIn("continue-on-error", workflow)
        self.assertNotIn("|| true", workflow)

    def test_workflows_with_new_concurrency_policy_have_the_shared_group(self) -> None:
        for name in ("rust-cli-core.yml", "rust-proxdr-real-fixtures.yml"):
            with self.subTest(workflow=name):
                workflow = self.workflow(name)
                self.assertIn(PRODUCT_CONCURRENCY_GROUP, workflow)
                self.assertIn(PRODUCT_CANCEL_IN_PROGRESS, workflow)
        self.assertIn(CONCURRENCY, self.workflow("research.yml"))

    def test_rust_cli_workflow_is_portability_only(self) -> None:
        workflow = self.workflow("rust-cli-core.yml")
        self.assertIn("name: Rust CLI portability", workflow)
        self.assertIn('fromJSON(\'["ubuntu-latest", "windows-latest"]\')', workflow)
        self.assertNotIn("agent_completion_gate.py", workflow)
        self.assertNotIn("cargo clippy", workflow)
        self.assertNotIn("cargo fmt", workflow)

    def test_macos_packages_share_portability_owner_and_require_relocated_runtime(self) -> None:
        workflow = self.workflow("rust-cli-core.yml")
        package_job = workflow.split("  macos-package:\n", 1)[1]
        # Full product packages target Apple silicon/macOS 27; the portable
        # Rust core keeps the three-OS job above.
        self.assertIn("runs-on: xcode-27", package_job)
        self.assertNotIn("matrix", package_job)
        self.assertNotIn("x86_64", package_job)
        self.assertNotIn("macos-26-intel", package_job)
        self.assertIn('MACOSX_DEPLOYMENT_TARGET: "27.0"', package_job)
        self.assertIn("--target aarch64-apple-darwin", package_job)
        self.assertNotRegex(package_job, r"runs-on: .*-(?:large|xlarge)")
        self.assertIn("swift build -c release --product xdremux-apple-adapter", package_job)
        self.assertNotIn("platforms/apple", package_job)
        self.assertIn("uses: ./.github/actions/setup-native-hevc", package_job)
        self.assertIn("scripts/distribution/macos.py archive", package_job)
        self.assertIn("scripts/distribution/smoke_macos.py", package_job)
        self.assertIn('--fixtures "$GITHUB_WORKSPACE/fixtures"', package_job)
        self.assertLess(package_job.index("scripts/distribution/smoke_macos.py"),
                        package_job.index("actions/upload-artifact@"))
        self.assertNotIn("continue-on-error", package_job)
        self.assertNotIn("|| true", package_job)
        for event in ("pull_request",):
            self.assertIn('"scripts/distribution/**"', self.event_block(workflow, event))
            self.assertIn('"Package.swift"', self.event_block(workflow, event))
            self.assertIn('"Sources/**"', self.event_block(workflow, event))

    def test_performance_workflow_does_not_duplicate_completion(self) -> None:
        workflow = self.workflow("performance.yml")
        self.assertIn("scripts/performance/benchmark_rust_product.py", workflow)
        self.assertIn("scripts/performance/check_performance_budget.py", workflow)
        self.assertIn("tests.test_product_benchmark", workflow)
        self.assertNotIn("--historical-replay", workflow,
                         "current CI cannot use archived summary-only reports")
        self.assertNotIn("scripts/ci/agent_completion_gate.py", workflow)
        self.assertNotIn("scripts/validation/check_rust_cli_smoke.sh", workflow)
        self.assertNotIn("XDRemuxAppModelTests", workflow)

    def test_style_tone_sweep_is_read_only_and_pins_the_published_harness(self) -> None:
        workflow = self.workflow("research.yml")
        self.assertIn("permissions:\n  contents: read", workflow)
        self.assertIn("runs-on: xcode-27", workflow)
        self.assertIn("ref: 37dd551a949047ed14580efa0c0a2556922791b5", workflow)
        self.assertIn("ref: ${{ github.event.pull_request.head.sha || github.sha }}", workflow)
        self.assertIn("retention-days: 1", workflow)
        self.assertIn("cancel-in-progress: true", workflow)
        self.assertIn("workflow_dispatch:", workflow)
        for forbidden in (
            "contents: write",
            "secrets.",
            "pull_request_target",
            "git push",
            "agent_completion_gate.py",
        ):
            self.assertNotIn(forbidden, workflow)

    def test_system_heif_hdr_api_probe_is_read_only(self) -> None:
        workflow = self.workflow("research.yml")
        self.assertIn("permissions:\n  contents: read", workflow)
        self.assertIn("runs-on: xcode-27", workflow)
        self.assertIn("ref: ${{ github.event.pull_request.head.sha || github.sha }}", workflow)
        self.assertIn("retention-days: 1", workflow)
        self.assertIn("cancel-in-progress: true", workflow)
        self.assertIn("scripts/apple/probe_system_heif_hdr_api.sh", workflow)
        self.assertIn("workflow_dispatch:", workflow)
        for forbidden in (
            "contents: write",
            "secrets.",
            "pull_request_target",
            "git push",
            "agent_completion_gate.py",
        ):
            self.assertNotIn(forbidden, workflow)

    def test_oriented_imageio_readback_uses_the_product_exact_head(self) -> None:
        workflow = self.workflow("ci.yml")
        self.assertIn("ref: ${{ env.EXPECTED_HEAD }}", workflow)
        self.assertIn("XDREMUX_ORIENTATION_OUTPUT:", workflow)
        apple_plan = (REPOSITORY_ROOT / "scripts/ci/apple-native-plan.json").read_text(encoding="utf-8")
        product_plan = (REPOSITORY_ROOT / "scripts/ci/product-plan.json").read_text(encoding="utf-8")
        apple_checks = (REPOSITORY_ROOT / "scripts/ci/rust/src/apple_checks.rs").read_text(encoding="utf-8")
        self.assertIn("apple-orientation", apple_plan)
        self.assertIn("apple-orientation", product_plan)
        self.assertIn("scripts/apple/read_oriented_heif_imageio.swift", apple_checks)
        self.assertIn("artifacts/product-integration/orientation", apple_checks)

    def test_completion_gate_owns_repository_policy_regressions(self) -> None:
        workflow = self.workflow("ci.yml")
        self.assertIn('scripts/ci/$PLAN-plan.json', workflow)
        self.assertIn('scripts/ci/portable-checks-plan.json', workflow)
        for plan_name in ("portable-checks-plan.json", "product-plan.json"):
            plan = (REPOSITORY_ROOT / "scripts/ci" / plan_name).read_text(encoding="utf-8")
            self.assertIn("xdremux-ci-unit-and-clippy", plan)
            self.assertIn("tests.validation.test_workflow_configuration", plan)
            self.assertIn("engine-plan-vectors", plan)

    def test_product_checks_have_one_execution_owner(self):
        self.assertFalse((WORKFLOW_ROOT / "completion-gate.yml").exists())
        ci = self.workflow("ci.yml")
        self.assertIn("xdremux-ci gate run", ci)
        self.assertIn("xdremux-ci gate merge-verify", ci)
        self.assertNotIn("agent_completion_gate.py", ci)
        self.assertNotIn("cargo test", ci)

    def test_research_jobs_require_relevant_changes(self):
        workflow = self.workflow("research.yml")
        for job in ("video-carrier", "coreml-candidate", "texture-probe-build",
                    "styles-version-control", "style-tone-response", "system-heif-hdr-api",
                    "pvt-native-import"):
            block = re.split(r"(?m)^  [a-z][a-z0-9-]*:", workflow.split("  " + job + ":\n", 1)[1], 1)[0]
            self.assertIn("needs.changes.outputs.", block, job)

    def test_system_heif_hdr_builds_its_tone_scorer_before_using_it(self):
        workflow = self.workflow("research.yml")
        job = workflow.split("\n  system-heif-hdr-api:\n", 1)[1].split("\n  pvt-native-import:\n", 1)[0]
        build = re.search(r"(?m)^\s*cargo build[^\n]*--example score_system_hdr_tone\b", job)
        self.assertIsNotNone(build, "the system HEIF job has its own checkout and build directory")
        self.assertLess(build.start(), job.index("check_system_hdr_tone_equivalence.py"))

    def test_real_fixture_job_does_not_repeat_portable_unit_suite(self):
        workflow = self.workflow("rust-proxdr-real-fixtures.yml")
        self.assertNotIn("cargo test", workflow)
        self.assertIn("sha256sum -c SHA256SUMS", workflow)

    def test_real_fixture_job_runs_one_rust_verifier_per_event(self):
        workflow = self.workflow("rust-proxdr-real-fixtures.yml")
        self.assertNotIn("python3", workflow)
        example = "target/debug/examples/revision_equivalence"
        self.assertRegex(workflow, r"cargo build[^\n]*--bin xdremux --example revision_equivalence")
        steps = re.split(r"(?m)^      - ", workflow)
        standalone, differential = [step for step in steps if f"run: {example}" in step]
        self.assertIn("if: github.event_name != 'pull_request'", standalone)
        self.assertIn(f"{example} --check-only target/debug/xdremux", standalone)
        self.assertIn("if: github.event_name == 'pull_request'", differential)
        self.assertIn("archive/differential-base/target/debug/xdremux target/debug/xdremux", differential)

    def test_broad_performance_diagnostics_require_manual_replay(self):
        workflow = self.workflow("performance.yml")
        for name in ("Measure isolated portable Gain Map codec primitives",
                     "Measure Apple VideoToolbox primitive separately"):
            block = workflow.split("- name: " + name, 1)[1].split("- name:", 1)[0]
            self.assertIn("github.event_name == 'workflow_dispatch'", block)
        for name in ("Measure representative end-to-end product workloads",
                     "Characterize Apple adapter process lifecycle",
                     "Enforce stable-runner performance regression budget"):
            block = workflow.split("- name: " + name, 1)[1].split("- name:", 1)[0]
            self.assertNotIn("workflow_dispatch", block)
        native = workflow.split("- name: Compare exact Styles revisions on the same runner", 1)[1].split("- name:", 1)[0]
        self.assertIn("github.event_name == 'pull_request'", native)
        self.assertIn("--require-equivalent", native)
        self.assertNotIn("continue-on-error", native)


    def test_runner_paths_are_defined_after_runner_allocation(self):
        workflow = self.workflow("ci.yml")
        for job_name in ("docs-or-pvt", "portable-checks", "portable-tests", "apple-native", "exact-head"):
            block = workflow.split(f"  {job_name}:\n", 1)[1]
            job_env_match = re.search(r"(?ms)^    env:\n(.*?)^    steps:", block)
            if job_env_match:
                self.assertNotIn("runner.", job_env_match[1], job_name)
        apple_gate_step = workflow.split("- name: Run minimal real Apple Framework consumer DAG", 1)[1].split("- name:", 1)[0]
        self.assertIn("XDREMUX_DERIVED_DATA:", apple_gate_step)
        self.assertIn("runner.temp", apple_gate_step)

    def test_portable_packages_run_relocated_smoke_before_upload(self) -> None:
        workflow = self.workflow("rust-cli-core.yml")
        linux_job = workflow.split("  linux-package:\n", 1)[1].split("\n  windows-package:\n", 1)[0]
        windows_job = workflow.split("  windows-package:\n", 1)[1].split("\n  macos-package:\n", 1)[0]
        self.assertIn("uses: ./.github/actions/setup-native-hevc", linux_job)
        self.assertIn("scripts/distribution/linux.py archive", linux_job)
        self.assertIn("scripts/distribution/linux.py smoke", linux_job)
        self.assertLess(linux_job.index("scripts/distribution/linux.py smoke"), linux_job.index("actions/upload-artifact@"))
        self.assertIn("uses: ./.github/actions/setup-native-hevc", windows_job)
        self.assertIn("scripts/distribution/windows.py archive", windows_job)
        self.assertIn("scripts/distribution/windows.py smoke", windows_job)
        self.assertLess(windows_job.index("scripts/distribution/windows.py smoke"), windows_job.index("actions/upload-artifact@"))
        for job in (linux_job, windows_job):
            self.assertNotIn("continue-on-error", job)
            self.assertNotIn("|| true", job)

    def test_release_workflow_is_exact_head_draft_only_and_verified(self) -> None:
        workflow = self.workflow("release.yml")
        self.assertIn("permissions:\n  contents: read", workflow)
        self.assertIn("scripts/distribution/release.py validate-tag", workflow)
        self.assertIn("xdremux-ci release-gate", workflow)
        self.assertIn("scripts/distribution/release.py verify-smoke", workflow)
        self.assertIn("scripts/distribution/linux.py smoke", workflow)
        self.assertIn("scripts/distribution/windows.py smoke", workflow)
        self.assertIn("scripts/distribution/smoke_macos.py", workflow)
        self.assertIn("ref: ${{ env.EXPECTED_HEAD }}", workflow)
        self.assertIn('test "$(git rev-parse HEAD)" = "$EXPECTED_HEAD"', workflow)
        self.assertIn("--draft", workflow)
        self.assertIn("Refusing to modify an already-published release", workflow)
        self.assertNotIn("continue-on-error", workflow)
        self.assertNotIn("|| true", workflow)
        self.assertNotIn("pull_request_target", workflow)


if __name__ == "__main__":
    unittest.main()
