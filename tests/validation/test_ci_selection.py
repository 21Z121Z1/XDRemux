"""CI scheduling contracts and real Git change selection, without native tools."""

from __future__ import annotations

import errno
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from scripts.ci.agent_completion_gate import enforce_evidence_policy, load_plan
from scripts.ci.select_checks import RESEARCH, select


ROOT = Path(__file__).resolve().parents[2]


class CheckSelectionTests(unittest.TestCase):
    def selected_jobs(self, paths):
        result = select(paths)
        return {name for name in RESEARCH if result[name] == "true"}

    def test_documentation_changes_use_linux_without_native_experiments(self):
        for path in ("README.md", "docs/cli.en.md", "research/video_styles/README.md",
                     "crates/xdremux-runtime/README.md"):
            with self.subTest(path=path):
                result = select([path])
                self.assertEqual(result["runner"], "ubuntu-latest")
                self.assertEqual(result["plan"], "documentation")
                self.assertEqual(self.selected_jobs([path]), set())
                policy = enforce_evidence_policy(load_plan(ROOT / "scripts/ci/documentation-plan.json"), [path])
                self.assertFalse(policy["production_changed"])
                self.assertFalse(policy["source_changed"])

    def test_product_crate_changes_do_not_launch_unrelated_research_experiments(self):
        for path, expected_runner, expected_plan in (
            ("crates/xdremux-classification/src/lib.rs", "ubuntu-latest", "portable"),
            ("crates/xdremux-heif/src/styles.rs", "ubuntu-latest", "portable"),
            ("crates/xdremux-cli/src/lib.rs", "ubuntu-latest", "portable"),
            ("crates/xdremux-runtime/src/apple_live_styles.rs", "xcode-27", "product"),
            ("crates/xdremux-runtime/src/live_styles_shared.rs", "xcode-27", "product"),
            ("crates/xdremux-runtime/src/style_reconstruction.rs", "xcode-27", "product"),
            ("Cargo.lock", "xcode-27", "product"),
            ("Package.swift", "xcode-27", "product"),
        ):
            with self.subTest(path=path):
                self.assertEqual(self.selected_jobs([path]), set())
                result = select([path])
                self.assertEqual(result["runner"], expected_runner)
                self.assertEqual(result["plan"], expected_plan)
                draft_result = select([path], draft=True)
                self.assertEqual(draft_result["runner"], "ubuntu-latest")
                self.assertEqual(draft_result["plan"], "portable")
                self.assertEqual(draft_result["packaging"], "false")

    def test_product_plan_change_does_not_launch_unrelated_research_experiments(self):
        self.assertEqual(self.selected_jobs(["scripts/ci/product-plan.json"]), {"portable-evidence"})

    def test_video_constructor_change_selects_its_native_consumer(self):
        self.assertEqual(self.selected_jobs(["research/video_styles/CarrierProbe.swift"]),
                         {"portable-evidence", "video-carrier"})

    def test_pvt_probe_change_does_not_launch_style_experiments(self):
        self.assertEqual(self.selected_jobs(["scripts/apple/pvt_native_import/readiness_control.py"]),
                         {"pvt-native-import"})
        self.assertEqual(self.selected_jobs(["crates/xdremux-cli/examples/pvt_boot_status.rs"]),
                         {"pvt-native-import"})

    def test_style_research_script_change_selects_its_native_measurement(self):
        self.assertEqual(self.selected_jobs(["scripts/apple/check_style_tone_response.py"]),
                         {"portable-evidence", "style-tone-response"})
        self.assertEqual(self.selected_jobs(["scripts/apple/probe_system_heif_hdr_api.sh"]),
                         {"portable-evidence", "system-heif-hdr-api"})
        self.assertEqual(self.selected_jobs(["crates/xdremux-cli/examples/score_system_hdr_tone.rs"]),
                         {"system-heif-hdr-api"})
        self.assertEqual(self.selected_jobs(["scripts/apple/check_styles_version_hypothesis.sh"]),
                         {"portable-evidence", "styles-version-control"})

    def test_shared_ci_changes_run_selector_parity_without_native_experiments(self):
        for path in ("scripts/ci/select_checks.py", "scripts/ci/check-selection.tsv",
                     ".github/workflows/research.yml", ".github/actions/setup-rust-ci/action.yml",
                     "scripts/ci/rust/src/select_checks.rs", "scripts/ci/rust/Cargo.toml"):
            with self.subTest(path=path):
                self.assertEqual(self.selected_jobs([path]), {"portable-evidence"})
                self.assertEqual(select([path])["plan"], "product")
                self.assertEqual(self.selected_jobs([path, "scripts/apple/pvt_native_import/run.py"]),
                                 {"portable-evidence", "pvt-native-import"})

    def test_pvt_replay_only_uses_a_head_bound_linux_regression(self):
        paths = ["tests/test_pvt_reader.py", "tests/fixtures/pvt_boot_status/ready.txt", "README.md"]
        self.assertEqual(self.selected_jobs(paths), set())
        for changed in (paths, [*paths, "scripts/apple/pvt_native_import/reader.swift"]):
            result = select(changed)
            self.assertEqual(result["runner"], "ubuntu-latest")
            self.assertEqual(result["plan"], "pvt")
            plan = load_plan(ROOT / "scripts/ci/pvt-plan.json")
            self.assertTrue(enforce_evidence_policy(plan, changed)["source_changed"])
            self.assertEqual(select(changed, manual=True)["plan"], "product")
            for path in ("crates/xdremux-cli/examples/pvt_boot_status.rs", "Sources/adapter.swift",
                         "Cargo.lock", "tests/new_check.py", "scripts/unclassified.sh"):
                with self.subTest(path=path):
                    expected = (
                        "product"
                        if path in ("Sources/adapter.swift", "Cargo.lock")
                        or any(p.startswith("scripts/apple/") for p in changed)
                        else "portable"
                    )
                    self.assertEqual(select([*changed, path])["plan"], expected)

    def test_apple_only_pr_still_needs_native_product_but_not_portable_rebuilds(self):
        paths = ["Sources/XDRemuxAppleAdapter/main.swift", "Package.swift",
                 "scripts/apple/check_apple_adapter_handshake.sh", "docs/cli.md"]
        result = select(paths)
        self.assertEqual(result["product"], "true")
        self.assertEqual(result["runner"], "xcode-27")
        self.assertEqual(result["portable"], "false")
        self.assertEqual(result["packaging"], "true")
        self.assertEqual(select(paths, manual=True)["portable"], "true")
        self.assertEqual(select(paths, push=True)["packaging"], "true")
        self.assertEqual(select(["Sources/XDRemuxAppleAdapter/main.swift"])["packaging"], "false")
        for extra in ("Cargo.lock", "scripts/distribution/windows.py"):
            with self.subTest(extra=extra):
                mixed = select([*paths, extra])
                self.assertEqual(mixed["portable"], "true")
                self.assertEqual(mixed["packaging"], "true")
        for extra in ("crates/xdremux-cli/src/lib.rs", "models/person.onnx",
                      ".github/workflows/rust-cli-core.yml",
                      "crates/old\nSources/Foo.swift", "unknown.file"):
            with self.subTest(extra=extra):
                mixed = select([*paths, extra])
                self.assertTrue(mixed["portable"] == "true" or mixed["portable_ubuntu"] == "true")
                self.assertEqual(select([*paths, extra], push=True)["portable"], "true")

    def test_manual_replay_preserves_every_experiment(self):
        result = select([], manual=True)
        self.assertEqual(result["plan"], "product")
        self.assertEqual(result["runner"], "xcode-27")
        self.assertTrue(all(result[name] == "true" for name in RESEARCH))

    def test_product_plan_preserves_unique_checks_from_both_old_owners(self):
        plan = load_plan(ROOT / "scripts/ci/product-plan.json")
        checks = {check["name"]: check for check in plan["checks"]}
        for name in ("rust-workspace-tests", "apple-capability-adapter-handshake",
                     "rust-driven-apple-portrait-cli", "rust-driven-oppo-native-portrait-cli",
                     "rust-driven-apple-styles-consumer", "rust-native-texture-and-app-switch",
                     "oriented-heif-imageio-readback",
                     "rust-component-conformance", "engine-plan-vectors",
                     "rust-motion-photo-real-fixtures"):
            self.assertIn(name, checks)
        workspace_tests = [check for check in plan["checks"]
                           if "cargo test" in " ".join(check["command"])
                           and "--workspace" in " ".join(check["command"])]
        self.assertEqual(len(workspace_tests), 1)

    def test_documentation_plan_needs_only_the_standard_python_runtime(self):
        plan = load_plan(ROOT / "scripts/ci/documentation-plan.json")
        self.assertTrue(all(check["command"][:3] == ["python3", "-m", "unittest"]
                            for check in plan["checks"]))


class GitSelectionCommandTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.repo = Path(self.tmp.name)
        self.git("init", "-q")
        self.git("config", "user.name", "CI selection fixture")
        self.git("config", "user.email", "ci-fixture@example.invalid")
        self.write("README.md", "baseline")
        self.write("crates/xdremux-runtime/src/lib.rs", "baseline")
        self.write("scripts/apple/pvt_native_import/probe.py", "baseline")
        self.commit()
        self.base = self.git("rev-parse", "HEAD")

    def git(self, *args):
        return subprocess.run(["git", *args], cwd=self.repo, check=True,
                              capture_output=True, text=True).stdout.strip()

    def write(self, name, content):
        path = self.repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)

    def commit(self):
        self.git("add", ".")
        self.git("commit", "-qm", "selection fixture")

    def run_selector(self, *, base=None, head=None, event="pull_request"):
        request = ["--base", self.base if base is None else base,
                   "--head", self.git("rev-parse", "HEAD") if head is None else head,
                   "--event", event]
        result = subprocess.run(
            [sys.executable, "-m", "scripts.ci.select_checks", *request],
            cwd=self.repo, env=dict(os.environ, PYTHONPATH=str(ROOT)),
            capture_output=True, text=True, check=False)
        if binary := os.environ.get("XDREMUX_CI_SELECTOR"):
            migrated = subprocess.run([binary, *request], cwd=self.repo, capture_output=True,
                                      text=True, check=False, timeout=30)
            self.assertEqual(migrated.returncode, result.returncode, migrated.stderr)
            self.assertEqual(migrated.stdout, result.stdout)
        return result

    def outputs(self, result):
        self.assertEqual(result.returncode, 0, result.stderr)
        return dict(line.split("=", 1) for line in result.stdout.splitlines())

    def test_cli_selects_docs_from_the_requested_commit(self):
        self.write("docs/new guide.md", "documentation")
        self.commit()
        output = self.outputs(self.run_selector())
        self.assertEqual(output["base"], self.base)
        self.assertEqual(output["plan"], "documentation")

    def test_moving_portable_source_into_apple_tree_keeps_portable_coverage(self):
        self.write("Sources/adapter.swift", "apple only")
        self.commit()
        self.assertEqual(self.outputs(self.run_selector())["portable"], "false")
        self.git("mv", "crates/xdremux-runtime/src/lib.rs", "Sources/moved.rs")
        self.commit()
        output = self.outputs(self.run_selector())
        self.assertTrue(output["portable"] == "true" or output["portable_ubuntu"] == "true")
        self.assertEqual(self.outputs(self.run_selector(event="push"))["portable"], "true")

    def test_move_out_of_product_scope_keeps_the_removed_owner_visible(self):
        self.git("mv", "crates/xdremux-runtime/src/lib.rs", "retired.md")
        self.commit()
        output = self.outputs(self.run_selector())
        self.assertEqual(output["plan"], "portable")
        self.assertEqual(output["pvt-native-import"], "false")

    def test_move_out_of_research_scope_keeps_the_removed_owner_visible(self):
        self.git("mv", "scripts/apple/pvt_native_import/probe.py", "retired-pvt.md")
        self.commit()
        output = self.outputs(self.run_selector())
        self.assertEqual(output["plan"], "pvt")
        self.assertEqual(output["pvt-native-import"], "true")

    def test_newline_in_a_source_path_cannot_turn_it_into_documentation(self):
        self.write("crates/new\nREADME.md/file.rs", "source")
        self.commit()
        self.assertEqual(self.outputs(self.run_selector())["plan"], "portable")

    @unittest.skipUnless(os.name == "posix", "requires Git's byte-valued filenames")
    def test_non_utf8_replay_path_keeps_its_regression_plan(self):
        try:
            self.write(os.fsdecode(b"tests/test_pvt_\xff.py"), "source")
        except OSError as error:
            if error.errno != errno.EILSEQ:
                raise
            self.skipTest("the filesystem rejects non-UTF-8 names")
        self.commit()
        output = self.outputs(self.run_selector())
        self.assertEqual(output["plan"], "pvt")
        self.assertEqual(output["pvt-native-import"], "false")

    def test_deleted_research_file_keeps_its_owner_visible(self):
        self.git("rm", "scripts/apple/pvt_native_import/probe.py")
        self.commit()
        self.assertEqual(self.outputs(self.run_selector())["pvt-native-import"], "true")

    def test_pr_uses_the_merge_base_when_the_base_branch_advances(self):
        self.git("switch", "-c", "updated-base")
        self.write("scripts/apple/pvt_native_import/probe.py", "base-only change")
        self.commit()
        updated_base = self.git("rev-parse", "HEAD")
        self.git("switch", "--detach", self.base)
        self.write("README.md", "candidate documentation")
        self.commit()
        output = self.outputs(self.run_selector(base=updated_base))
        self.assertEqual(output["base"], updated_base)
        self.assertEqual(output["plan"], "documentation")
        self.assertEqual(output["pvt-native-import"], "false")

    def test_research_owners_match_individual_path_rules(self):
        paths = {
            "video-carrier": "research/video_styles/a/nested/input.json",
            "coreml-candidate": "research/oppo_styles/models/synthetic.mlmodel",
            "texture-probe-build": "research/texture_styles/traces/selected.json",
            "styles-version-control": "research/oppo_styles/tools/probe_style_version.py",
            "style-tone-response": "scripts/apple/check_style_tone_response.py",
            "system-heif-hdr-api": "scripts/apple/probe_system_heif_hdr_api.sh",
            "pvt-native-import": "scripts/apple/pvt_native_import/probe.py",
        }
        for job, path in paths.items():
            with self.subTest(job=job):
                base = self.git("rev-parse", "HEAD")
                self.write(path, f"changed for {job}")
                self.commit()
                output = self.outputs(self.run_selector(base=base, event="push"))
                self.assertEqual({key for key in RESEARCH if output[key] == "true"},
                                 {job} if job == "pvt-native-import" else {"portable-evidence", job})

    def test_mixed_probe_change_keeps_the_product_plan_and_both_research_owners(self):
        self.write("scripts/apple/pvt_native_import/probe.py", "new")
        self.write("scripts/ci/rust/src/select_checks.rs", "new")
        self.commit()
        result = self.outputs(self.run_selector())
        self.assertEqual(result["plan"], "product")
        self.assertEqual({name for name in RESEARCH if result[name] == "true"},
                         {"portable-evidence", "pvt-native-import"})

    def test_manual_replay_uses_a_real_parent_and_runs_all_consumers(self):
        self.write("README.md", "second commit")
        self.commit()
        output = self.outputs(self.run_selector(base="", event="workflow_dispatch"))
        self.assertEqual(output["base"], self.base)
        self.assertTrue(all(output[name] == "true" for name in RESEARCH))

    def test_invalid_base_and_mismatched_head_do_not_emit_skip_decisions(self):
        self.write("README.md", "second commit")
        self.commit()
        for args in ({"base": ""}, {"base": "missing-base"}, {"head": self.base}):
            with self.subTest(args=args):
                result = self.run_selector(**args)
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn("product=", result.stdout)


if __name__ == "__main__":
    unittest.main()
