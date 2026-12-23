"""Portable behavioral checks for the same-runner Styles diagnostic owner."""
from pathlib import Path
import json
import os
import io
import plistlib
import struct
from contextlib import nullcontext, redirect_stderr, redirect_stdout
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

from scripts.performance import compare_apple_styles_revisions as comparison
from scripts.diagnostics.inspect_oppo_heif import apple_makernote_fields


class StylesRevisionComparisonTests(unittest.TestCase):
    def test_normal_measure_disables_inherited_profiling_and_uses_real_adapter_directly(self):
        arm = {"cli": {"path": "/candidate/cli"}, "adapter": {"path": "/candidate/adapter"}}
        def run(command, cwd, env, stdout, stderr, timeout):
            self.assertEqual(command[:3], [str(comparison.TIME), "-l", "/candidate/cli"])
            self.assertEqual(command[-1], "--apple-styles")
            self.assertEqual(env["XDREMUX_APPLE_ADAPTER"], "/candidate/adapter")
            self.assertNotIn("XDREMUX_STYLES_PROFILE", env)
            Path(command[command.index("--output") + 1]).write_bytes(b"output")
            stderr.write("1.00 real 0.75 user 0.10 sys\n100 maximum resident set size\n")
            return 0
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            with mock.patch.dict(os.environ, {"XDREMUX_STYLES_PROFILE": "1"}), \
                 mock.patch.object(comparison, "run_process", side_effect=run):
                result = comparison.measure(arm, root / "fixture", root / "output.heic", root)
            self.assertEqual(result["user_seconds"], 0.75)
            self.assertNotIn("stages", result)

    def test_failed_profile_conversion_retains_completed_spans_and_cpu_receipt(self):
        arm = {"cli": {"path": "/cli"}, "adapter": {"path": "/adapter"}}
        def run(command, cwd, env, stdout, stderr, timeout):
            self.assertEqual(env["XDREMUX_STYLES_PROFILE"], "1")
            stderr.write("xdremux_styles_profile stage=source_analysis seconds=0.010000000\n"
                         "native failed\n1.00 real 0.75 user 0.10 sys\n100 maximum resident set size\n")
            return 1
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            report = {"summary": {"sentinel": 1}}
            with mock.patch.object(comparison, "run_process", side_effect=run), \
                 mock.patch.object(comparison, "run_logged") as validate, redirect_stdout(io.StringIO()):
                with self.assertRaisesRegex(RuntimeError, "conversion exited 1"):
                    comparison.profile_revision(arm, root / "fixture", root, root, report)
                validate.assert_not_called()
            saved = json.loads((root / "report.json").read_text())
            self.assertEqual(saved["candidate_profile"]["status"], "failed")
            self.assertEqual(saved["candidate_profile"]["partial_stages"],
                             [{"stage": "source_analysis", "wall_seconds": 0.01}])
            self.assertEqual(saved["candidate_profile"]["user_seconds"], 0.75)
            self.assertEqual(saved["summary"], {"sentinel": 1})

    def test_profile_receipt_requires_complete_unique_finite_stages(self):
        labels = ["source_analysis", "base_conversion", "semantic_production", "resource_prepare",
                  "scene_hdr_reconstruction", "scene_linear_area_reduction", "scene_derivation",
                  "thumbnail_encode", "key1_fit", "style_metadata",
                  "native_style_properties", "style_assembly", "texture_generation",
                  "final_validation", "publication"]
        receipt = "native diagnostic\n" + "".join(
            f"xdremux_styles_profile stage={label} seconds=0.010000000\n" for label in labels)
        stages = comparison.profile_facts(receipt)
        self.assertEqual([stage["stage"] for stage in stages], labels)
        self.assertTrue(all(stage["wall_seconds"] == 0.01 for stage in stages))
        for broken in ("", receipt.rsplit("xdremux_styles_profile", 1)[0],
                       receipt + "xdremux_styles_profile stage=publication seconds=1\n",
                       receipt.replace("seconds=0.010000000", "seconds=nan", 1),
                       receipt.replace("stage=key1_fit", "stage=unknown", 1)):
            with self.subTest(receipt=broken[-100:]):
                with self.assertRaisesRegex(RuntimeError, "profile receipt"):
                    comparison.profile_facts(broken)

    def test_successful_conversion_without_profile_receipt_is_rejected(self):
        arm = {"cli": {"path": "/cli"}, "adapter": {"path": "/adapter"}}
        def run(command, cwd, env, stdout, stderr, timeout):
            self.assertEqual(env["XDREMUX_STYLES_PROFILE"], "1")
            Path(command[command.index("--output") + 1]).write_bytes(b"output")
            stderr.write("1.00 real 0.75 user 0.10 sys\n100 maximum resident set size\n")
            return 0
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            with mock.patch.object(comparison, "run_process", side_effect=run):
                with self.assertRaisesRegex(RuntimeError, "profile receipt"):
                    comparison.measure(arm, root / "fixture", root / "output.heic", root, profile=True)

    def test_portrait_profile_and_reference_guard_preserve_exact_bytes(self):
        arm = {"adapter": {"path": "/adapter"}}
        env = comparison.conversion_environment(arm, profile=True, feature="apple-portrait")
        self.assertEqual(env["XDREMUX_PORTRAIT_PROFILE"], "1")
        self.assertNotIn("XDREMUX_STYLES_PROFILE", env)
        receipt = "".join(f"xdremux_portrait_profile stage={stage} seconds=0.01\n"
                          for stage in comparison.PORTRAIT_PROFILE_STAGES)
        profile = comparison.workload_profile(receipt, "apple-portrait")
        self.assertEqual(len(profile["stages"]), len(comparison.PORTRAIT_PROFILE_STAGES))
        report = {"output_comparison": comparison.compare_output_hashes([
            {"arm": "baseline", "output_sha256": "same"},
            {"arm": "candidate", "output_sha256": "same"},
        ]), "candidate_profile": {"output_sha256": "same"}}
        comparison.require_identical_outputs(report, "Portrait")
        report["candidate_profile"]["output_sha256"] = "changed"
        with self.assertRaisesRegex(RuntimeError, "profile differs"):
            comparison.require_identical_outputs(report, "Portrait")
        report["output_comparison"]["all_outputs_byte_identical"] = False
        with self.assertRaisesRegex(RuntimeError, "candidate output differs"):
            comparison.require_identical_outputs(report, "Portrait")

    def test_profile_is_candidate_only_outside_the_interleaved_summary(self):
        arm = {"cli": {"path": "/candidate/cli"}, "adapter": {"path": "/candidate/adapter"}}
        events = []
        def measure(actual_arm, fixture, output, logs, *, profile=False, feature):
            self.assertIs(actual_arm, arm)
            self.assertTrue(profile)
            self.assertEqual(feature, "apple-styles")
            output.write_bytes(b"profile output")
            events.append("profile")
            return {"wall_seconds": 2, "user_seconds": 1.5, "sys_seconds": 0.2,
                    "stages": [{"stage": "key1_fit", "wall_seconds": 0.5}],
                    "output_sha256": comparison.digest(output)}
        def validate(command, cwd, env, log, timeout):
            self.assertEqual(events, ["profile"])
            self.assertEqual(command, ["/candidate/cli", "validate", command[2], "--apple-styles"])
            self.assertNotIn("XDREMUX_STYLES_PROFILE", env)
            events.append("validate")
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            owned, directory = root / "owned", root / "logs"
            owned.mkdir(); directory.mkdir()
            report = {"samples": [{"status": "validated"}], "summary": {"sentinel": 1}}
            with mock.patch.object(comparison, "measure", side_effect=measure), \
                 mock.patch.object(comparison, "run_logged", side_effect=validate), \
                 mock.patch.dict(os.environ, {"XDREMUX_STYLES_PROFILE": "1"}):
                comparison.profile_revision(arm, root / "fixture", owned, directory, report)
            self.assertEqual(events, ["profile", "validate"])
            self.assertEqual(report["samples"], [{"status": "validated"}])
            self.assertEqual(report["summary"], {"sentinel": 1})
            self.assertEqual(report["candidate_profile"]["status"], "validated")
            self.assertTrue(report["candidate_profile"]["outside_budget_and_comparison_samples"])

    def test_failed_profile_validation_preserves_the_original_summary(self):
        arm = {"cli": {"path": "/cli"}, "adapter": {"path": "/adapter"}}
        def measure(arm, fixture, output, logs, *, profile=False, feature):
            output.write_bytes(b"profile output")
            return {"output_sha256": comparison.digest(output)}
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            report = {"summary": {"sentinel": 1}}
            with mock.patch.object(comparison, "measure", side_effect=measure), \
                 mock.patch.object(comparison, "run_logged", side_effect=RuntimeError("native profile rejection")), \
                 redirect_stdout(io.StringIO()):
                with self.assertRaisesRegex(RuntimeError, "native profile rejection"):
                    comparison.profile_revision(arm, root / "fixture", root, root, report)
            saved = json.loads((root / "report.json").read_text())
            self.assertEqual(saved["candidate_profile"]["status"], "validation_failed")
            self.assertEqual(saved["summary"], {"sentinel": 1})

    def test_profile_validation_cannot_change_the_measured_output(self):
        arm = {"cli": {"path": "/cli"}, "adapter": {"path": "/adapter"}}
        def measure(arm, fixture, output, logs, *, profile=False, feature):
            output.write_bytes(b"original")
            return {"output_sha256": comparison.digest(output)}
        def validate(command, cwd, env, log, timeout):
            Path(command[2]).write_bytes(b"changed by validation")
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            report = {}
            with mock.patch.object(comparison, "measure", side_effect=measure), \
                 mock.patch.object(comparison, "run_logged", side_effect=validate), \
                 redirect_stdout(io.StringIO()):
                with self.assertRaisesRegex(RuntimeError, "changed the measured output"):
                    comparison.profile_revision(arm, root / "fixture", root, root, report)
            self.assertEqual(report["candidate_profile"]["status"], "validation_failed")

    def test_reference_build_uses_the_workflow_release_scope_and_records_features(self):
        commands = []
        def logged(command, cwd, env, log, timeout):
            commands.append(command)
            log.write_text("feature graph or build output\n")
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            report = {}
            with mock.patch.object(comparison, "run_logged", side_effect=logged), \
                 mock.patch.object(comparison, "git", return_value=""), \
                 mock.patch.object(comparison, "commit", return_value="a" * 40), \
                 mock.patch.object(comparison, "binary", return_value={"path": "/binary"}), \
                 mock.patch.object(comparison, "checked_fixture", return_value="fixture"), \
                 mock.patch.object(comparison.subprocess, "check_output", return_value="/swift/bin"), \
                 mock.patch.object(comparison.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "", "")):
                with comparison.reference_build(root, "a" * 40, root, root, report) as arm:
                    self.assertIn(["cargo", "build", "--locked", "--workspace", "--all-targets", "--release"], commands)
                    self.assertIn(["cargo", "tree", "--locked", "--workspace", "--edges", "features"], commands)
                    self.assertEqual(arm["feature_graph"]["sha256"], comparison.digest(root / "reference-cargo-features.log"))
                    self.assertEqual(arm["build_commands"][0], commands[1])

    def test_feature_graph_identity_distinguishes_features_from_worktree_paths(self):
        def logged(command, cwd, env, log, timeout):
            log.write_text(f"crate v0.1.0 ({cwd}/crates/crate)\nfeature: enabled\n")
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            with mock.patch.object(comparison, "run_logged", side_effect=logged):
                left = comparison.feature_graph(root / "baseline", {}, root, "baseline")
                right = comparison.feature_graph(root / "candidate", {}, root, "candidate")
            self.assertNotEqual(left["sha256"], right["sha256"])
            self.assertEqual(left["source_path_normalized_sha256"], right["source_path_normalized_sha256"])

    @unittest.skipUnless(hasattr(os, "symlink"), "worktree path alias test requires symlinks")
    def test_feature_graph_identity_handles_real_symlink_cwd_and_keeps_feature_changes(self):
        real_logged = comparison.run_logged
        feature = "enabled"
        def logged(command, cwd, env, log, timeout):
            # A real child resolves cwd through the filesystem, as Cargo does.
            program = ("import os; print('crate (' + os.getcwd() + '/crates/crate)'); "
                       "print('requested (' + os.environ['REQUESTED_SOURCE'] + '/crates/crate)'); "
                       "print('feature: ' + os.environ['TEST_FEATURE'])")
            real_logged([sys.executable, "-c", program], cwd,
                        {**os.environ, "REQUESTED_SOURCE": str(cwd), "TEST_FEATURE": feature}, log, timeout)
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            source = root / "source"
            source.mkdir()
            alias = source / "nested-alias"
            try:
                alias.symlink_to(source, target_is_directory=True)
            except OSError as error:
                self.skipTest(f"cannot create the test directory symlink: {error}")
            with mock.patch.object(comparison, "run_logged", side_effect=logged):
                canonical = comparison.feature_graph(source, {}, root, "canonical")
                through_alias = comparison.feature_graph(alias, {}, root, "alias")
                feature = "different"
                changed = comparison.feature_graph(alias, {}, root, "changed")
            self.assertNotEqual(canonical["sha256"], through_alias["sha256"])
            self.assertEqual(canonical["source_path_normalized_sha256"], through_alias["source_path_normalized_sha256"])
            self.assertNotEqual(through_alias["source_path_normalized_sha256"], changed["source_path_normalized_sha256"])

    def test_interleaving_keeps_one_warmup_and_five_samples_per_arm(self):
        order = comparison.sample_order()
        self.assertEqual(order[:2], [(True, 0, "baseline"), (True, 0, "candidate")])
        self.assertEqual(len(order), 12)
        for iteration in range(5):
            pair = order[2 + 2 * iteration:4 + 2 * iteration]
            self.assertEqual({row[2] for row in pair}, {"baseline", "candidate"})
            self.assertTrue(all(not warmup and index == iteration for warmup, index, _ in pair))
            self.assertEqual(pair[0][2], "baseline" if iteration % 2 == 0 else "candidate")

    def test_time_receipts_require_cpu_and_rss(self):
        facts = comparison.time_facts("  1.50 real  2.00 user  0.25 sys\n 1048576  maximum resident set size\n")
        self.assertEqual(facts, {"time_real_seconds": 1.5, "user_seconds": 2.0,
                                 "sys_seconds": 0.25, "peak_rss_bytes": 1048576})
        for broken in ("", "1.5 real 2 user .25 sys\n"):
            with self.assertRaisesRegex(RuntimeError, "receipt"):
                comparison.time_facts(broken)

    def test_validation_runs_after_all_timed_samples_and_preserves_outputs(self):
        events = []
        arms = {name: {"cli": {"path": f"/{name}/cli"}, "adapter": {"path": f"/{name}/adapter"}}
                for name in ("baseline", "candidate")}

        def measure(arm, fixture, output, logs, *, feature):
            self.assertEqual(feature, "apple-styles")
            events.append(("convert", arm["cli"]["path"]))
            output.write_bytes(b"real conversion stand-in")
            return {"wall_seconds": 2, "time_real_seconds": 2, "user_seconds": 1, "sys_seconds": 0.1,
                    "peak_rss_bytes": 100, "output_sha256": comparison.digest(output)}

        def validate(command, cwd, env, log, timeout):
            self.assertEqual(len([e for e in events if e[0] == "convert"]), 12)
            self.assertEqual(env["XDREMUX_APPLE_ADAPTER"], command[0].replace("cli", "adapter"))
            self.assertEqual(command[1], "validate")
            self.assertEqual(command[-1], "--apple-styles")
            events.append(("validate", command[0]))

        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            directory, owned = root / "logs", root / "owned"
            directory.mkdir(); owned.mkdir()
            report = {"samples": []}
            with mock.patch.object(comparison, "measure", side_effect=measure), \
                 mock.patch.object(comparison, "run_logged", side_effect=validate), \
                 redirect_stdout(io.StringIO()):
                comparison.collect(arms, root / "fixture.heic", owned, directory, report)
            self.assertEqual(len(events), 24)
            self.assertTrue(all(row["status"] == "validated" for row in report["samples"]))
            self.assertEqual(comparison.summarize(report)["candidate_over_baseline_median"], 1)

    def test_failed_validation_leaves_failure_receipt_instead_of_success_summary(self):
        arms = {name: {"cli": {"path": name}, "adapter": {"path": name}}
                for name in ("baseline", "candidate")}
        def measure(arm, fixture, output, logs, *, feature):
            self.assertEqual(feature, "apple-styles")
            output.write_bytes(b"output")
            return {"wall_seconds": 1, "time_real_seconds": 1, "user_seconds": 0.5, "sys_seconds": 0.1,
                    "peak_rss_bytes": 100, "output_sha256": comparison.digest(output)}
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            directory, owned = root / "logs", root / "owned"
            directory.mkdir(); owned.mkdir()
            report = {"samples": []}
            with mock.patch.object(comparison, "measure", side_effect=measure), \
                 mock.patch.object(comparison, "run_logged", side_effect=RuntimeError("native rejection")), \
                 redirect_stdout(io.StringIO()):
                with self.assertRaisesRegex(RuntimeError, "native rejection"):
                    comparison.collect(arms, root / "fixture", owned, directory, report)
            saved = json.loads((directory / "report.json").read_text())
            self.assertEqual(saved["samples"][0]["status"], "validation_failed")
            with self.assertRaisesRegex(RuntimeError, "validated samples"):
                comparison.summarize(saved)

    def test_portrait_uses_the_same_interleaving_and_reports_different_output_hashes(self):
        arms = {name: {"cli": {"path": name}, "adapter": {"path": name}}
                for name in ("baseline", "candidate")}
        conversions = []
        def convert(command, cwd, env, stdout, stderr, timeout):
            self.assertEqual(command[-1], "--apple-portrait")
            self.assertNotIn("XDREMUX_STYLES_PROFILE", env)
            output = Path(command[command.index("--output") + 1])
            self.assertEqual(output.name, "portrait.heic")
            output.write_text(command[2])
            stderr.write("1.00 real 0.75 user 0.10 sys\n100 maximum resident set size\n")
            conversions.append(command[2])
            return 0
        def validate(command, cwd, env, log, timeout):
            self.assertEqual(len(conversions), 12)
            self.assertEqual(command[1], "validate")
            self.assertEqual(command[-1], "--semantic")
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            directory, owned = root / "logs", root / "owned"
            directory.mkdir()
            owned.mkdir()
            report = {"samples": []}
            with mock.patch.object(comparison, "run_process", side_effect=convert), \
                 mock.patch.object(comparison, "run_logged", side_effect=validate), \
                 redirect_stdout(io.StringIO()):
                comparison.collect(arms, root / "fixture.heic", owned, directory, report,
                                   feature="apple-portrait")
            self.assertEqual(conversions, [arm for _, _, arm in comparison.sample_order()])
            self.assertEqual(comparison.summarize(report)["baseline"]["max_peak_rss_bytes"], 100)
            hashes = comparison.compare_output_hashes(report["samples"])
            self.assertFalse(hashes["all_outputs_byte_identical"])
            self.assertNotEqual(hashes["sha256"]["baseline"], hashes["sha256"]["candidate"])

    def test_build_failure_removes_only_the_owned_reference_worktree(self):
        commands = []
        def logged(command, cwd, env, log, timeout):
            commands.append(command)
            if command[0] == "cargo":
                raise RuntimeError("build failed")
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            owned, logs = root / "owned", root / "logs"
            owned.mkdir(); logs.mkdir()
            report = {}
            with mock.patch.object(comparison, "run_logged", side_effect=logged), \
                 mock.patch.object(comparison, "git", return_value=""), \
                 mock.patch.object(comparison.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "", "")) as remove:
                with self.assertRaisesRegex(RuntimeError, "build failed"):
                    with comparison.reference_build(root, "a" * 40, owned, logs, report):
                        self.fail("a failed build cannot yield binaries")
            self.assertEqual(remove.call_args.args[0], ["git", "worktree", "remove", "--force", str(owned / "reference-source")])
            self.assertEqual(report["owned_worktree_cleanup"]["returncode"], 0)

    @unittest.skipUnless(os.name == "posix", "process-group termination requires POSIX")
    def test_timeout_reaps_the_owned_process(self):
        with tempfile.TemporaryFile() as log:
            with self.assertRaises(subprocess.TimeoutExpired):
                comparison.run_process([sys.executable, "-c", "import time; time.sleep(30)"],
                                       Path.cwd(), os.environ.copy(), log, log, 0.02)

    @unittest.skipUnless(os.name == "posix", "real diagnostic process/worktree lifecycle requires POSIX")
    def test_real_same_repository_worktree_is_cleaned_after_build_failure(self):
        real_logged = comparison.run_logged
        def fail_build(command, cwd, env, log, timeout):
            if command[0] == "cargo":
                raise RuntimeError("deliberate build failure before native compilation")
            real_logged(command, cwd, env, log, timeout)
        with tempfile.TemporaryDirectory(prefix="xdremux-comparison-test-") as raw:
            owned = Path(raw)
            logs = owned / "logs"
            logs.mkdir()
            report = {}
            with mock.patch.object(comparison, "run_logged", side_effect=fail_build):
                with self.assertRaisesRegex(RuntimeError, "deliberate build failure"):
                    with comparison.reference_build(comparison.ROOT, comparison.commit(comparison.ROOT, "HEAD"), owned, logs, report):
                        self.fail("the deliberately failed build must not yield")
            self.assertFalse((owned / "reference-source").exists())
            registry = comparison.git(comparison.ROOT, "worktree", "list", "--porcelain")
            self.assertNotIn(f"worktree {owned / 'reference-source'}", registry.splitlines())
            self.assertIn(f"worktree {comparison.ROOT}", registry.splitlines())
            self.assertEqual(report["owned_worktree_cleanup"]["returncode"], 0)

    def test_same_sha_is_explicitly_non_attributable_and_diagnostic_only(self):
        sha = "a" * 40
        arm = {"sha": sha, "tracked_status": "", "fixture_sha256": "fixture",
               "cli": {"path": "/cli"}, "adapter": {"path": "/adapter"}}
        def collect(arms, fixture, owned, directory, report, *, feature):
            self.assertEqual(feature, "apple-styles")
            report["samples"] = [
                {"arm": name, "warmup": warmup, "status": "validated", "wall_seconds": 1,
                 "user_seconds": 0.5, "sys_seconds": 0.1, "peak_rss_bytes": 10,
                 "output_sha256": "same"}
                for warmup, _, name in comparison.sample_order()
            ]
        def profile(arm, fixture, owned, directory, report, *, feature, role):
            self.assertEqual((feature, role), ("apple-styles", "candidate"))
            self.assertEqual(len(report["samples"]), 12)
            self.assertTrue(all(row["status"] == "validated" for row in report["samples"]))
            self.assertIn("candidate_over_baseline_median", report["summary"])
            report["candidate_profile"] = {"status": "validated"}
        with tempfile.TemporaryDirectory() as raw:
            output = Path(raw) / "report"
            arguments = ["compare", "--cli", "/cli", "--apple-adapter", "/adapter",
                         "--baseline-ref", sha, "--expected-head", sha, "--output-dir", str(output)]
            with mock.patch.object(sys, "argv", arguments), \
                 mock.patch.object(comparison.platform, "system", return_value="Darwin"), \
                 mock.patch.object(comparison, "commit", return_value=sha), \
                 mock.patch.object(comparison, "git", return_value=""), \
                 mock.patch.object(comparison, "checked_fixture", return_value="fixture"), \
                 mock.patch.object(comparison, "binary", return_value={"path": "/binary"}), \
                 mock.patch.object(comparison, "reference_build", return_value=nullcontext(arm)), \
                 mock.patch.object(comparison, "collect", side_effect=collect), \
                 mock.patch.object(comparison, "feature_graph", return_value={"sha256": "features"}), \
                 mock.patch.object(comparison, "profile_revision", side_effect=profile), \
                 mock.patch.object(comparison.subprocess, "check_output", return_value="toolchain"), \
                 redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                self.assertEqual(comparison.main(), 0)
            report = json.loads((output / "report.json").read_text())
            self.assertFalse(report["distinct_revisions"])
            self.assertTrue(report["diagnostic_only"])
            self.assertTrue(report["absolute_budget_unchanged"])
            self.assertTrue(any("same revision" in limit for limit in report["comparison_limits"]))
            self.assertTrue(report["output_comparison"]["all_outputs_byte_identical"])

    def test_strict_hash_failure_keeps_both_workloads_and_hash_only_diagnostics(self):
        sha = "b" * 40
        arm = {"sha": sha, "tracked_status": "", "fixture_sha256": "fixture",
               "cli": {"path": "/cli"}, "adapter": {"path": "/adapter"}}
        fixture = comparison.ROOT / comparison.FIXTURE
        def collect(arms, source, owned, directory, report, *, feature):
            checksums = {"baseline": "base", "candidate": "changed"}
            report["samples"] = [
                {"arm": name, "warmup": warmup, "status": "validated", "wall_seconds": 1,
                 "user_seconds": 0.5, "sys_seconds": 0.1, "peak_rss_bytes": 10,
                 "output_sha256": checksums[name]}
                for warmup, _, name in comparison.sample_order()
            ]
            return {checksum: fixture for checksum in checksums.values()}
        def profile(arm, source, owned, directory, report, *, feature, role):
            report[f"{role}_profile"] = {"status": "validated", "output_sha256": "profile"}
            return fixture
        with tempfile.TemporaryDirectory() as raw:
            output = Path(raw) / "report"
            arguments = ["compare", "--cli", "/cli", "--apple-adapter", "/adapter",
                         "--baseline-ref", sha, "--expected-head", sha, "--output-dir", str(output),
                         "--include-portrait", "--profile-reference", "--require-byte-identical"]
            with mock.patch.object(sys, "argv", arguments), \
                 mock.patch.object(comparison.platform, "system", return_value="Darwin"), \
                 mock.patch.object(comparison, "commit", return_value=sha), \
                 mock.patch.object(comparison, "git", return_value=""), \
                 mock.patch.object(comparison, "checked_fixture", return_value="fixture"), \
                 mock.patch.object(comparison, "binary", return_value={"path": "/binary"}), \
                 mock.patch.object(comparison, "reference_build", return_value=nullcontext(arm)), \
                 mock.patch.object(comparison, "collect", side_effect=collect), \
                 mock.patch.object(comparison, "feature_graph", return_value={"sha256": "features"}), \
                 mock.patch.object(comparison, "profile_revision", side_effect=profile), \
                 mock.patch.object(comparison.subprocess, "check_output", return_value="toolchain"), \
                 redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                self.assertEqual(comparison.main(), 1)
            report = json.loads((output / "report.json").read_text())
            self.assertIn("Styles candidate output differs", report["error"])
            self.assertIn("Portrait candidate output differs", report["error"])
            for workload in (report, report["portrait_comparison"]):
                self.assertEqual(len(workload["samples"]), 12)
                self.assertEqual(workload["baseline_profile"]["status"], "validated")
                manifests = workload["output_resource_manifest"]
                self.assertEqual(set(manifests), {"base", "changed", "profile"})
                self.assertTrue(manifests["changed"]["items"])
                for item in manifests["changed"]["items"]:
                    self.assertEqual(set(item), {"id", "type", "payload_length", "payload_sha256"})
                self.assertTrue(all(manifests["changed"]["exif_fields"].values()))
                self.assertNotIn("payload_prefix", json.dumps(manifests))
                self.assertNotIn(str(fixture), json.dumps(manifests))

    def test_scoped_styles_equivalence_preserves_every_other_byte_and_type(self):
        def box(kind, payload):
            return struct.pack(">I4s", 8 + len(payload), kind) + payload

        def media(values, extra=b"pixel", tag=84):
            raw = plistlib.dumps(values, fmt=plistlib.FMT_BINARY, sort_keys=False)
            maker = (b"Apple iOS\x00\x00\x01MM" + struct.pack(">H", 2)
                     + struct.pack(">HHII", 25, 9, 1, 1)
                     + struct.pack(">HHII", tag, 7, len(raw), 44)
                     + bytes(4) + raw)
            tiff = (b"MM\x00\x2a" + struct.pack(">I", 8)
                    + struct.pack(">HHHIII", 1, 0x8769, 4, 1, 26, 0)
                    + struct.pack(">HHHIII", 1, 0x927C, 7, len(maker), 44, 0)
                    + maker)
            exif = bytes(4) + tiff
            infe = box(b"infe", b"\x02\x00\x00\x00" + struct.pack(">HH4s", 1, 0, b"Exif") + b"\x00")
            iinf = box(b"iinf", bytes(4) + struct.pack(">H", 1) + infe)
            def meta(offset):
                iloc = box(b"iloc", bytes(4) + b"\x44\x00"
                           + struct.pack(">HHHHII", 1, 1, 0, 1, offset, len(exif)))
                return box(b"meta", bytes(4) + iinf + iloc)
            header = meta(len(meta(0)) + 8)
            return header + box(b"mdat", exif + extra)

        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            paths = [root / f"{i}.heic" for i in range(2)]
            def compare(a, b, *, feature="Styles"):
                for path, data in zip(paths, (a, b)):
                    path.write_bytes(data)
                outputs = {comparison.digest(path): path for path in paths}
                checksums = [comparison.digest(path) for path in paths]
                report = {"output_comparison": comparison.compare_output_hashes([
                    {"arm": role, "output_sha256": checksum}
                    for role, checksum in zip(("baseline", "candidate"), checksums)
                ])}
                comparison.require_equivalent_outputs(report, feature, outputs)
                return report["output_comparison"]

            a = media({"0": 1, "1": 0})
            b = media({"1": 0, "0": 1})
            self.assertNotEqual(a, b)
            self.assertEqual(compare(a, b)["equivalence"], "apple-makernote-tag84-only")
            self.assertEqual(compare(a, a)["equivalence"], "byte-identical")
            for changed in (media({"0": 0, "1": 1}),
                            media({"0": True, "1": 0}),
                            media({"1": 0, "0": 1}, extra=b"other"),
                            media({"1": 0, "0": 1}, tag=85)):
                with self.assertRaises(RuntimeError):
                    compare(a, changed)
            with self.assertRaises(RuntimeError):
                compare(a, b, feature="Portrait")

    def test_styles_equivalence_ignores_only_unreferenced_slack_bplist_order(self):
        # ImageIO can leave an older ExifIFD/MakerNote copy in unreachable Exif
        # slack. Its binary plist key order may vary just like live tag 84, while
        # reachable tag 25, live tag 84 semantics, and bytes outside the item stay
        # under the strict comparison contract.
        base_plist = {"0": 1, "1": 0, "2": 1, "10": 0}
        live = plistlib.dumps(base_plist, fmt=plistlib.FMT_BINARY, sort_keys=True)
        maker = (b"Apple iOS\x00\x00\x01MM" + struct.pack(">H", 2)
                 + struct.pack(">HHII", 25, 9, 1, 1)
                 + struct.pack(">HHII", 84, 7, len(live), 44)
                 + bytes(4) + live)

        def with_slack(slack_values, *, tag25_value=1, live_values=None):
            live_raw = plistlib.dumps(live_values or base_plist, fmt=plistlib.FMT_BINARY, sort_keys=True)
            slack = plistlib.dumps(slack_values, fmt=plistlib.FMT_BINARY, sort_keys=False)
            ifd0_offset = 8
            exif_ifd_offset = ifd0_offset + 2 + 12 + 4
            slack_tiff_offset = exif_ifd_offset + 2 + 12 + 4
            note_offset = slack_tiff_offset + len(slack)
            note = (b"Apple iOS\x00\x00\x01MM" + struct.pack(">H", 2)
                    + struct.pack(">HHII", 25, 9, 1, tag25_value)
                    + struct.pack(">HHII", 84, 7, len(live_raw), 44)
                    + bytes(4) + live_raw)
            tiff = (b"MM\x00\x2a" + struct.pack(">I", ifd0_offset)
                    + struct.pack(">H", 1)
                    + struct.pack(">HHII", 0x8769, 4, 1, exif_ifd_offset)
                    + struct.pack(">I", 0)
                    + struct.pack(">H", 1)
                    + struct.pack(">HHII", 0x927C, 7, len(note), note_offset)
                    + struct.pack(">I", 0)
                    + slack + note)
            exif = bytes(4) + tiff
            def box(kind, payload):
                return struct.pack(">I4s", 8 + len(payload), kind) + payload
            infe = box(b"infe", b"\x02\x00\x00\x00" + struct.pack(">HH4s", 1, 0, b"Exif") + b"\x00")
            iinf = box(b"iinf", bytes(4) + struct.pack(">H", 1) + infe)
            def meta(offset):
                iloc = box(b"iloc", bytes(4) + b"\x44\x00"
                           + struct.pack(">HHHHII", 1, 1, 0, 1, offset, len(exif)))
                return box(b"meta", bytes(4) + iinf + iloc)
            header = meta(len(meta(0)) + 8)
            return header + box(b"mdat", exif + b"pixel")

        with tempfile.TemporaryDirectory() as raw:
            paths = [Path(raw) / f"{i}.heic" for i in range(2)]
            def compare(a, b):
                for path, data in zip(paths, (a, b)):
                    path.write_bytes(data)
                outputs = {comparison.digest(path): path for path in paths}
                checksums = [comparison.digest(path) for path in paths]
                report = {"output_comparison": comparison.compare_output_hashes([
                    {"arm": role, "output_sha256": checksum}
                    for role, checksum in zip(("baseline", "candidate"), checksums)
                ])}
                comparison.require_equivalent_outputs(report, "Styles", outputs)
                return report["output_comparison"]

            a = with_slack({"0": 1, "10": 2, "2": 0})
            b = with_slack({"2": 0, "10": 2, "0": 1})
            self.assertNotEqual(a, b)
            self.assertEqual(compare(a, b)["equivalence"], "apple-makernote-tag84-only")
            with self.assertRaises(RuntimeError):
                compare(a, with_slack({"2": 0, "10": 2, "0": 1}, tag25_value=2))
            with self.assertRaises(RuntimeError):
                compare(a, with_slack({"2": 0, "10": 2, "0": 1}, live_values={"0": 1, "1": 1, "2": 1, "10": 0}))

    def test_styles_equivalence_ignores_tiff_pointer_offset_and_tag84_position_shifts(self):
        base_values = {"0": 1, "1": 0}
        live_bplist = plistlib.dumps(base_values, fmt=plistlib.FMT_BINARY, sort_keys=False)

        def build(*, extra_ifd0_tags=(), pad_before=0, tag25_value=1, extra_values=None):
            values = live_bplist if extra_values is None else extra_values
            maker = (b"Apple iOS\x00\x00\x01MM" + struct.pack(">H", 2)
                     + struct.pack(">HHII", 25, 9, 1, tag25_value)
                     + struct.pack(">HHII", 84, 7, len(values), 44)
                     + bytes(4) + values)
            # Pad before ExifIFD and compensate with trailing slack after MakerNote
            # so Exif item byte length (and thus iloc extents) stays identical while
            # both ExifIFD's offset and tag 84's physical file offset move.
            max_pad = 96
            entry_count = 1 + len(extra_ifd0_tags)
            ifd0_offset = 8
            ifd0_size = 2 + 12 * entry_count + 4
            pad_after = max_pad - pad_before - 12 * len(extra_ifd0_tags)
            exif_ifd_offset = ifd0_offset + ifd0_size + pad_before
            note_offset = exif_ifd_offset + 2 + 12 + 4
            entries = [(0x8769, 4, 1, exif_ifd_offset), *extra_ifd0_tags]
            ifd0 = (struct.pack(">H", len(entries))
                    + b"".join(struct.pack(">HHII", *e) for e in sorted(entries))
                    + bytes(4))
            exif_ifd = (struct.pack(">H", 1)
                        + struct.pack(">HHII", 0x927C, 7, len(maker), note_offset)
                        + bytes(4))
            tiff = (b"MM\x00\x2a" + struct.pack(">I", ifd0_offset)
                    + ifd0 + b"\x5a" * pad_before + exif_ifd + maker + b"\xa5" * pad_after)
            exif = bytes(4) + tiff
            def box(kind, payload):
                return struct.pack(">I4s", 8 + len(payload), kind) + payload
            infe = box(b"infe", b"\x02\x00\x00\x00" + struct.pack(">HH4s", 1, 0, b"Exif") + b"\x00")
            iinf = box(b"iinf", bytes(4) + struct.pack(">H", 1) + infe)
            def meta(offset):
                iloc = box(b"iloc", bytes(4) + b"\x44\x00"
                           + struct.pack(">HHHHII", 1, 1, 0, 1, offset, len(exif)))
                return box(b"meta", bytes(4) + iinf + iloc)
            header = meta(len(meta(0)) + 8)
            return header + box(b"mdat", exif + b"pixel")

        with tempfile.TemporaryDirectory() as raw:
            paths = [Path(raw) / f"{i}.heic" for i in range(2)]
            def compare(a, b):
                for path, data in zip(paths, (a, b)):
                    path.write_bytes(data)
                outputs = {comparison.digest(path): path for path in paths}
                checksums = [comparison.digest(path) for path in paths]
                report = {"output_comparison": comparison.compare_output_hashes([
                    {"arm": role, "output_sha256": checksum}
                    for role, checksum in zip(("baseline", "candidate"), checksums)
                ])}
                comparison.require_equivalent_outputs(report, "Styles", outputs)
                return report["output_comparison"]

            a = build(pad_before=0)
            b_extra_field = build(pad_before=37,
                                  extra_ifd0_tags=[(0x010E, 2, 4, int.from_bytes(b"abc\x00", "big"))])
            # The extra IFD0 field is reachable live metadata, so b must differ.
            with self.assertRaises(RuntimeError):
                compare(a, b_extra_field)
            b2 = build(pad_before=37)
            self.assertNotEqual(a, b2)
            with tempfile.TemporaryDirectory() as pos_check:
                pa, pb = Path(pos_check) / "a.heic", Path(pos_check) / "b.heic"
                pa.write_bytes(a)
                pb.write_bytes(b2)
                self.assertNotEqual(comparison.styles_tag84_span(a),
                                    comparison.styles_tag84_span(b2))
            self.assertEqual(compare(a, b2)["equivalence"], "apple-makernote-tag84-only")
            reordered = plistlib.dumps({"1": 0, "0": 1}, fmt=plistlib.FMT_BINARY, sort_keys=False)
            self.assertEqual(compare(a, build(pad_before=61, extra_values=reordered))["equivalence"],
                             "apple-makernote-tag84-only")
            with self.assertRaises(RuntimeError):
                compare(a, build(pad_before=37, tag25_value=2))

    def test_matching_complete_byte_variants_need_no_metadata_normalization(self):
        # Reproduce the real CI observation: both arms emit both exact hashes.
        # The raw-byte-only mode and Portrait still demand one unique hash.
        with tempfile.TemporaryDirectory() as raw:
            paths = [Path(raw) / f"{i}.heic" for i in range(3)]
            for i, path in enumerate(paths):
                path.write_bytes(f"variant-{i}".encode())
            hashes = [comparison.digest(path) for path in paths]
            outputs = dict(zip(hashes[:2], paths[:2]))
            report = {"output_comparison": comparison.compare_output_hashes([
                {"arm": arm, "output_sha256": checksum}
                for arm in ("baseline", "candidate")
                for checksum in hashes[:2]
            ]), "candidate_profile": {"output_sha256": hashes[0]}}
            with mock.patch.object(comparison, "styles_equivalence_key",
                                   side_effect=AssertionError("must not normalize exact matches")):
                comparison.require_equivalent_outputs(report, "Styles", outputs)
            self.assertEqual(report["output_comparison"]["equivalence"], "matching-byte-variant-sets")
            self.assertFalse(report["output_comparison"]["all_outputs_byte_identical"])
            with self.assertRaises(RuntimeError):
                comparison.require_identical_outputs(report, "Styles")
            with self.assertRaises(RuntimeError):
                comparison.require_equivalent_outputs(report, "Portrait", outputs)

            # A profile-only novel hash is not part of the matching sets.
            report["candidate_profile"]["output_sha256"] = hashes[2]
            with self.assertRaisesRegex(RuntimeError, "tag84_diagnostics"):
                comparison.require_equivalent_outputs(report, "Styles", dict(zip(hashes, paths)))
            self.assertIn("reason", report["output_comparison"]["tag84_diagnostics"][hashes[2]])

            # Hash equality never excuses changed on-disk bytes.
            report["candidate_profile"]["output_sha256"] = hashes[0]
            paths[0].write_bytes(b"changed")
            with self.assertRaisesRegex(RuntimeError, "identities changed"):
                comparison.require_equivalent_outputs(report, "Styles", outputs)

    def test_candidate_subset_of_baseline_variants_passes_without_excusing_novel_candidate_hashes(self):
        # Reproduce PR #116 / #117 CI observation: baseline emits two Apple
        # variants {H0, H1}, while candidate only draws {H1} (every candidate
        # output is byte-identical to a real baseline output).
        with tempfile.TemporaryDirectory() as raw:
            paths = [Path(raw) / f"{i}.heic" for i in range(3)]
            for i, path in enumerate(paths):
                path.write_bytes(f"variant-{i}".encode())
            hashes = [comparison.digest(path) for path in paths]
            outputs = dict(zip(hashes[:2], paths[:2]))
            report = {"output_comparison": comparison.compare_output_hashes([
                {"arm": "baseline", "output_sha256": hashes[0]},
                {"arm": "baseline", "output_sha256": hashes[1]},
                {"arm": "candidate", "output_sha256": hashes[1]},
            ]), "candidate_profile": {"output_sha256": hashes[1]}}
            with mock.patch.object(comparison, "styles_equivalence_key",
                                   side_effect=AssertionError("must not normalize baseline-matched variants")):
                comparison.require_equivalent_outputs(report, "Styles", outputs)
            self.assertEqual(report["output_comparison"]["equivalence"], "candidate-subset-of-baseline-variants")

            # Candidate profile drawing the other baseline variant is also covered.
            report["output_comparison"].pop("equivalence")
            report["candidate_profile"]["output_sha256"] = hashes[0]
            with mock.patch.object(comparison, "styles_equivalence_key",
                                   side_effect=AssertionError("must not normalize baseline-matched variants")):
                comparison.require_equivalent_outputs(report, "Styles", outputs)
            self.assertEqual(report["output_comparison"]["equivalence"], "candidate-subset-of-baseline-variants")

            # Portrait still requires a single byte-identical hash.
            with self.assertRaises(RuntimeError):
                comparison.require_equivalent_outputs(report, "Portrait", outputs)

            # Symmetric asymmetry (candidate emits a variant baseline never emitted)
            # must NOT bypass the strict Tag 84 proof.
            novel_report = {"output_comparison": comparison.compare_output_hashes([
                {"arm": "baseline", "output_sha256": hashes[0]},
                {"arm": "candidate", "output_sha256": hashes[0]},
                {"arm": "candidate", "output_sha256": hashes[1]},
            ]), "candidate_profile": {"output_sha256": hashes[0]}}
            with self.assertRaisesRegex(RuntimeError, "tag84_diagnostics"):
                comparison.require_equivalent_outputs(novel_report, "Styles", outputs)

    def test_makernote_plist_receipt_distinguishes_field_values_from_serialization_order(self):
        def receipt(values):
            binary = plistlib.dumps(values, fmt=plistlib.FMT_BINARY, sort_keys=False)
            note = b"Apple iOS\0\0\x01MM" + struct.pack(">HHHIII", 1, 84, 7, len(binary), 32, 0) + binary
            field, = apple_makernote_fields(note)
            return field

        first = receipt({"0": 1, "1": 0})
        reordered = receipt({"1": 0, "0": 1})
        changed = receipt({"0": 1, "1": 1})
        self.assertEqual(first["tag"], 84)
        self.assertNotEqual(first["sha256"], reordered["sha256"])
        self.assertEqual(first["sorted_plist_sha256"], reordered["sorted_plist_sha256"])
        self.assertNotEqual(first["sorted_plist_sha256"], changed["sorted_plist_sha256"])

    def test_workflow_keeps_absolute_failure_and_records_the_actual_base(self):
        workflow = (comparison.ROOT / ".github/workflows/performance.yml").read_text()
        step = workflow.split("- name: Compare exact Styles revisions on the same runner", 1)[1].split("- name:", 1)[0]
        self.assertIn("github.event_name == 'pull_request'", step)
        self.assertIn("github.event_name == 'workflow_dispatch'", step)
        self.assertIn("comparison_args+=(--require-equivalent)", step)
        self.assertIn("comparison_args+=(--require-byte-identical)", step)
        self.assertIn("github.event.pull_request.base.sha", step)
        self.assertIn("refs/remotes/origin/main", step)
        self.assertIn("--include-portrait", step)
        self.assertNotIn("continue-on-error", step)
        self.assertNotIn("|| true", step)
        self.assertLess(workflow.index("- name: Enforce stable-runner performance regression budget"),
                        workflow.index("- name: Compare exact Styles revisions on the same runner"))


if __name__ == "__main__":
    unittest.main()
