from __future__ import annotations

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import textwrap
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "product_benchmark_under_test", ROOT / "scripts/performance/benchmark_rust_product.py"
)
BENCHMARK = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = BENCHMARK
SPEC.loader.exec_module(BENCHMARK)


class ProductBenchmarkTests(unittest.TestCase):
    def test_rust_timing_primitive_preserves_process_and_rss_contract(self):
        helper = os.environ.get("XDREMUX_PERF_MEASURE")
        if not helper:
            self.skipTest("Rust timing example is built by the macOS performance workflow")
        env = dict(os.environ)
        command = ["/bin/sh", "-c", "printf 'timed-output'; printf 'timed-error\\n' >&2"]
        original_env = {key: value for key, value in env.items() if key != "XDREMUX_PERF_MEASURE"}
        original = BENCHMARK.run_timed(command, original_env)
        rust = BENCHMARK.run_timed(command, env)
        for elapsed, rss, stdout, stderr in (original, rust):
            self.assertGreater(elapsed, 0)
            self.assertGreater(rss, 0)
            self.assertEqual(stdout, "timed-output")
            self.assertIn("timed-error", stderr)
            self.assertEqual(rss, int(BENCHMARK.RSS_RE.search(stderr).group(1)))
        for active_env in (original_env, env):
            with self.assertRaises(RuntimeError) as caught:
                BENCHMARK.run_timed(
                    ["/bin/sh", "-c", "echo failed-output; echo failed-error >&2; exit 7"],
                    active_env,
                )
            self.assertIn("failed-output", str(caught.exception))
            self.assertIn("failed-error", str(caught.exception))
            self.assertIn("7", str(caught.exception))

    def test_workflow_summary_keeps_partial_failure_observable(self):
        workflow = (ROOT / ".github/workflows/performance.yml").read_text()
        block = workflow.split("if [[ -s artifacts/performance/product-benchmark.json ]]; then", 1)[1]
        code = textwrap.dedent(block.split("\n", 2)[2].split("\n          PY", 1)[0])
        report = {"status": "failed", "errors": [{"error": "command exited 7"}], "cases": [
            {"name": "motion-heif", "status": "failed", "samples": [{"status": "failed"}],
             "errors": [{"error": "command exited 7"}]},
        ]}
        with tempfile.TemporaryDirectory() as raw:
            work = Path(raw)
            path = work / "artifacts/performance/product-benchmark.json"
            path.parent.mkdir(parents=True)
            path.write_text(json.dumps(report))
            result = subprocess.run([sys.executable, "-c", code], cwd=work,
                                    text=True, capture_output=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("failed", result.stdout)
        self.assertIn("command exited 7", result.stdout)
        self.assertIn("0/1", result.stdout)

    def test_nonempty_invalid_output_fails_canonical_validation(self):
        with tempfile.TemporaryDirectory() as raw:
            work = Path(raw)
            source = work / "source.heic"
            source.write_bytes(b"input")
            (work / "output.heic").write_bytes(b"invalid but nonempty")
            case = BENCHMARK.Case("hdr", (source,), ("convert",), ("output.heic",))
            rejected = subprocess.CompletedProcess([], 1, json.dumps({
                "schema_version": 1, "command": "validate", "valid": False,
            }), "invalid media")
            with mock.patch.object(BENCHMARK.subprocess, "run", return_value=rejected) as run:
                with self.assertRaisesRegex(RuntimeError, "canonical validation failed"):
                    BENCHMARK.validate_outputs(case, Path("xdremux"), work, "", {})
            self.assertEqual(run.call_args.args[0][1:], ["validate", str((work / "output.heic").resolve()), "--json"])

    def test_partial_batch_receipt_cannot_be_counted_as_three_conversions(self):
        with tempfile.TemporaryDirectory() as raw:
            work = Path(raw)
            (work / "batch").mkdir()
            (work / "batch/output.heic").write_bytes(b"nonempty")
            case = BENCHMARK.Case("batch-3", tuple(work / f"input-{n}.heic" for n in range(3)),
                                  ("convert", "--json"), ("batch",))
            receipt = {"command": "convert", "processed": 3, "succeeded": 2,
                       "failed": 0, "skipped_existing": 1, "successes": [], "failures": []}
            with self.assertRaisesRegex(RuntimeError, "does not match expected work"):
                BENCHMARK.validate_outputs(case, Path("xdremux"), work, json.dumps(receipt), {})

    def test_failed_sample_remains_observable_before_scratch_cleanup(self):
        with tempfile.TemporaryDirectory() as raw:
            source = Path(raw) / "source.heic"
            source.write_bytes(b"source bytes")
            case = BENCHMARK.Case("hdr", (source,), ("convert",), ("output.heic",))
            observations = []
            def observe(value):
                observations.append(json.loads(json.dumps(value)))
            with mock.patch.object(BENCHMARK, "run_timed", side_effect=RuntimeError("command exited 1")):
                with self.assertRaisesRegex(RuntimeError, "command exited 1"):
                    BENCHMARK.measure_case(case, Path("xdremux"), {}, 0, 5, observe)
            final = observations[-1]
            self.assertEqual(final["status"], "failed")
            self.assertEqual(final["samples"][0]["status"], "failed")
            self.assertEqual(final["errors"], [{"run": 0, "warmup": False, "error": "command exited 1"}])
            self.assertNotIn("median_wall_seconds", final)
            self.assertEqual(source.read_bytes(), b"source bytes")

    def test_validation_observes_only_a_finished_timed_conversion(self):
        with tempfile.TemporaryDirectory() as raw:
            source = Path(raw) / "source.heic"
            source.write_bytes(b"source")
            case = BENCHMARK.Case("hdr", (source,), ("convert",), ("output.heic",))
            events = []
            def timed(command, env):
                events.append("timed")
                return 0.25, 1024, "", ""
            def validated(*args):
                events.append("validated")
                return {"completed_work": 1}
            with mock.patch.object(BENCHMARK, "run_timed", side_effect=timed), \
                 mock.patch.object(BENCHMARK, "validate_outputs", side_effect=validated):
                result = BENCHMARK.measure_case(case, Path("xdremux"), {}, 1, 5)
            self.assertEqual(events, ["timed", "validated"] * 6)
            self.assertEqual(result["status"], "complete")
            self.assertEqual(len(result["samples"]), 5)
            self.assertEqual(result["warmup_completed"], 1)

    def test_batch_aliases_are_bound_while_files_exist(self):
        import copy
        spec = importlib.util.spec_from_file_location(
            "budget_alias_test", ROOT / "scripts/performance/check_performance_budget.py")
        checker = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(checker)
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            real = root / "private-var"
            real.mkdir()
            alias = root / "var"
            alias.symlink_to(real, target_is_directory=True)
            work = alias / "work"
            (work / "batch").mkdir(parents=True)
            sources = tuple(real / f"input-{i}.heic" for i in range(3))
            successes = []
            for i, source in enumerate(sources):
                source.write_bytes(f"input-{i}".encode())
                (work / f"batch/{i}.heic").write_bytes(f"output-{i}".encode())
                successes.append({"input": str(alias / source.name), "status": "converted",
                                  "outputs": [str(work / f"batch/{i}.heic")]})
            receipt = {"command": "convert", "processed": 3, "succeeded": 3,
                       "failed": 0, "skipped_existing": 0, "successes": successes, "failures": []}
            original = copy.deepcopy(receipt)
            case = BENCHMARK.Case("batch-3", sources, ("convert", "--json"), ("batch",))
            def validate(command, **kwargs):
                return subprocess.CompletedProcess(command, 0, json.dumps({
                    "schema_version": 1, "command": "validate", "valid": True,
                    "kind": "iso-hdr-heif", "details": {"kind": "iso-hdr-heif",
                    "value": {"input": command[2]}}}), "")
            with mock.patch.object(BENCHMARK.subprocess, "run", side_effect=validate):
                validation = BENCHMARK.validate_outputs(case, Path("cli"), work, json.dumps(receipt), {})
            self.assertEqual(validation["batch_receipt"], original)
            self.assertEqual(len(validation["batch_bindings"]), 3)
            def unrelated_report(command, **kwargs):
                result = validate(command, **kwargs)
                report = json.loads(result.stdout)
                report["details"]["value"]["input"] = str(root / "other" / Path(command[2]).name)
                result.stdout = json.dumps(report)
                return result
            with mock.patch.object(BENCHMARK.subprocess, "run", side_effect=unrelated_report):
                with self.assertRaisesRegex(RuntimeError, "does not bind"):
                    BENCHMARK.validate_outputs(case, Path("cli"), work, json.dumps(receipt), {})
            identities = [BENCHMARK.file_identity(path) for path in sources]
            outputs = {output["report"]["details"]["value"]["input"]: output
                       for output in validation["outputs"]}
            # Offline verification must not inspect the collector's filesystem.
            with mock.patch.object(Path, "resolve", side_effect=AssertionError("offline resolve")):
                checker.batch_receipt(validation, identities, outputs, 3, "batch-3")
            for mutation in ("other-directory", "hash", "missing", "receipt"):
                bad = copy.deepcopy(validation)
                if mutation == "other-directory":
                    bad["batch_bindings"][0]["output"]["path"] = str(root / "other/0.heic")
                elif mutation == "hash":
                    bad["batch_bindings"][0]["output"]["sha256"] = "0" * 64
                elif mutation == "missing":
                    bad.pop("batch_bindings")
                else:
                    bad["batch_receipt"]["successes"][0]["outputs"] = [str(root / "other/0.heic")]
                with self.subTest(mutation=mutation), self.assertRaises(RuntimeError):
                    checker.batch_receipt(bad, identities, outputs, 3, "batch-3")
            # A different directory with the same basename is not an alias.
            other = root / "other"
            other.mkdir()
            (other / sources[0].name).write_bytes(sources[0].read_bytes())
            wrong = copy.deepcopy(receipt)
            wrong["successes"][0]["input"] = str(other / sources[0].name)
            with self.assertRaisesRegex(RuntimeError, "input receipt"):
                BENCHMARK.validate_outputs(case, Path("cli"), work, json.dumps(wrong), {})
            wrong = copy.deepcopy(receipt)
            (other / "0.heic").write_bytes(b"output-0")
            wrong["successes"][0]["outputs"] = [str(other / "0.heic")]
            real_identity = BENCHMARK.file_identity
            def owned_identity(path):
                self.assertNotEqual(path, other / "0.heic", "foreign output must not be read")
                return real_identity(path)
            with mock.patch.object(BENCHMARK, "file_identity", side_effect=owned_identity):
                with self.assertRaisesRegex(RuntimeError, "outside"):
                    BENCHMARK.validate_outputs(case, Path("cli"), work, json.dumps(wrong), {})


if __name__ == "__main__":
    unittest.main()
