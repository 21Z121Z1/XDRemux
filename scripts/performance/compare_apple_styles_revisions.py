#!/usr/bin/env python3
"""Compare Apple Styles and optionally Portrait on one runner.

This is separate evidence from the unchanged absolute performance gate. Each
timed conversion uses the real adapter directly. Native validation runs only
after every timed conversion, so its work cannot enter a sample's elapsed time.
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
import signal
import statistics
import struct
import subprocess
import sys
import tempfile
import time


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))
from scripts.diagnostics.inspect_oppo_heif import inspect

FIXTURE = Path("fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-01.heic")
FIXTURES = (FIXTURE, FIXTURE.with_name("uhdr-portrait-02.heic"))
TIME = Path("/usr/bin/time")
WARMUP = 1
ITERATIONS = 5
CARGO_RELEASE_COMMAND = ["cargo", "build", "--locked", "--workspace", "--all-targets", "--release"]
PROFILE_ENV = "XDREMUX_STYLES_PROFILE"
PORTRAIT_PROFILE_ENV = "XDREMUX_PORTRAIT_PROFILE"
PROFILE_STAGES = (
    "source_analysis", "base_conversion", "semantic_production", "resource_prepare",
    "scene_hdr_reconstruction", "scene_linear_area_reduction", "scene_derivation",
    "thumbnail_encode", "key1_fit", "style_metadata",
    "native_style_properties", "style_assembly", "texture_generation",
    "final_validation", "publication",
)
PORTRAIT_PROFILE_STAGES = (
    "input_staging", "source_preflight", "carrier_input", "carrier_encoding", "carrier_metadata",
    "carrier_readback", "auxiliary_payloads", "auxiliary_write", "focus_metadata", "final_validation",
    "publication",
)
PROFILE_DETAILS = {
    "apple-styles": {
        "styles_detail": ("scaffold_input", "vision_mattes", "matte_payloads", "semantic_scaffold"),
        "styles_metadata": ("image_statistics", "light_maps", "vision_scene", "property_list"),
        "texture": ("prepare", "infer", "statistics", "assembly", "readback"),
    },
    "apple-portrait": {
        "portrait_preflight": ("source_extract", "source_properties", "focus_disparity",
                               "prior_upsampling", "vision_mattes", "matte_render", "mask_fusion_and_metadata"),
    },
}


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def git(root: Path, *arguments: str) -> str:
    return subprocess.check_output(["git", "-C", str(root), *arguments], text=True).strip()


def commit(root: Path, reference: str) -> str:
    return git(root, "rev-parse", "--verify", "--end-of-options", reference + "^{commit}")


def write_report(directory: Path, report: dict) -> None:
    pending = directory / "report.pending.json"
    pending.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    pending.replace(directory / "report.json")


def checked_fixture(root: Path, fixture: Path = FIXTURE) -> str:
    entries = dict(
        (name.strip(), checksum)
        for checksum, name in (
            line.split(None, 1)
            for line in (root / "fixtures/SHA256SUMS").read_text().splitlines()
            if line.strip()
        )
    )
    actual = digest(root / fixture)
    expected = entries[str(fixture.relative_to("fixtures"))]
    if actual != expected:
        raise RuntimeError(f"fixture checksum differs from manifest in {root}")
    return actual


def run_process(command: list[str], cwd: Path, env: dict, stdout, stderr, timeout: int) -> int:
    with subprocess.Popen(command, cwd=cwd, env=env, stdout=stdout, stderr=stderr,
                          start_new_session=True) as child:
        try:
            return child.wait(timeout=timeout)
        except BaseException:
            # A timed-out /usr/bin/time or cargo process can own descendants.
            # Terminate only the fresh process group created for this command.
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            child.wait()
            raise


def run_logged(command: list[str], cwd: Path, env: dict, log: Path, timeout: int) -> None:
    with log.open("w", encoding="utf-8") as stream:
        status = run_process(command, cwd, env, stream, subprocess.STDOUT, timeout)
    if status:
        raise RuntimeError(f"command exited {status}: {command[0]}; see {log}")


def binary(path: Path) -> dict:
    path = path.resolve(strict=True)
    return {"path": str(path), "sha256": digest(path), "bytes": path.stat().st_size}


def feature_graph(source: Path, env: dict, directory: Path, name: str) -> dict:
    command = ["cargo", "tree", "--locked", "--workspace", "--edges", "features"]
    log = directory / f"{name}-cargo-features.log"
    run_logged(command, source, env, log, 120)
    normalized = log.read_text()
    # Darwin temporary paths can be spelled /var/... while Cargo prints the
    # canonical /private/var/... path. Normalize both without masking features.
    for prefix in sorted({str(source), str(source.resolve())}, key=len, reverse=True):
        normalized = normalized.replace(prefix, "<source>")
    return {"command": command, "log": log.name, "sha256": digest(log),
            "source_path_normalized_sha256": hashlib.sha256(normalized.encode()).hexdigest()}


@contextmanager
def reference_build(root: Path, sha: str, owned: Path, logs: Path, report: dict,
                    fixture: Path = FIXTURE):
    source = owned / "reference-source"
    cargo_target = owned / "reference-cargo-target"
    swift_scratch = owned / "reference-swift-scratch"
    # Every path is inside this invocation's fresh TemporaryDirectory. Never
    # prune the shared registry or remove a caller's existing worktree.
    added = False
    try:
        run_logged(["git", "worktree", "add", "--detach", str(source), sha], root,
                   os.environ.copy(), logs / "worktree-add.log", 120)
        added = True
        env = {**os.environ, "CARGO_TARGET_DIR": str(cargo_target)}
        run_logged(CARGO_RELEASE_COMMAND, source, env, logs / "reference-rust-build.log", 1800)
        swift = ["swift", "build", "--package-path", str(source), "--scratch-path",
                 str(swift_scratch), "-c", "release"]
        run_logged([*swift, "--product", "xdremux-apple-adapter"], source, env,
                   logs / "reference-swift-build.log", 1800)
        bin_path = subprocess.check_output([*swift, "--show-bin-path"], cwd=source,
                                           env=env, text=True).strip()
        yield {
            "sha": commit(source, "HEAD"),
            "tracked_status": git(source, "status", "--porcelain=v1", "--untracked-files=no"),
            "cli": binary(cargo_target / "release/xdremux"),
            "adapter": binary(Path(bin_path) / "xdremux-apple-adapter"),
            "fixture_sha256": checked_fixture(source, fixture),
            "build_commands": [CARGO_RELEASE_COMMAND, [*swift, "--product", "xdremux-apple-adapter"]],
            "feature_graph": feature_graph(source, env, logs, "reference"),
        }
    finally:
        registered = any(line == f"worktree {source}" for line in git(root, "worktree", "list", "--porcelain").splitlines())
        if added or registered:
            result = subprocess.run(["git", "worktree", "remove", "--force", str(source)],
                                    cwd=root, capture_output=True, text=True, check=False)
            (logs / "worktree-remove.log").write_text(result.stdout + result.stderr)
            report["owned_worktree_cleanup"] = {"path": str(source), "returncode": result.returncode}
            if result.returncode:
                report["cleanup_error"] = "failed to remove this diagnostic's owned worktree"
                if sys.exc_info()[0] is None:
                    raise RuntimeError(report["cleanup_error"])


def sample_order() -> list[tuple[bool, int, str]]:
    result = [(True, index, arm) for index in range(WARMUP) for arm in ("baseline", "candidate")]
    for index in range(ITERATIONS):
        arms = ("baseline", "candidate") if index % 2 == 0 else ("candidate", "baseline")
        result.extend((False, index, arm) for arm in arms)
    return result


def time_facts(stderr: str) -> dict:
    cpu = re.search(r"(?m)^\s*([0-9.]+)\s+real\s+([0-9.]+)\s+user\s+([0-9.]+)\s+sys\s*$", stderr)
    rss = re.search(r"(?m)^\s*(\d+)\s+maximum resident set size\s*$", stderr)
    if not cpu or not rss:
        raise RuntimeError("missing Darwin /usr/bin/time CPU or RSS receipt")
    return {"time_real_seconds": float(cpu[1]), "user_seconds": float(cpu[2]),
            "sys_seconds": float(cpu[3]), "peak_rss_bytes": int(rss[1])}


def profile_facts(stderr: str, *, require_complete: bool = True, group: str = "styles",
                  order: tuple[str, ...] = PROFILE_STAGES) -> list[dict]:
    stages = []
    prefix = f"xdremux_{group}_profile"
    for line in stderr.splitlines():
        if not line.startswith(prefix):
            continue
        match = re.fullmatch(rf"{prefix} stage=([a-z0-9_]+) seconds=([0-9]+(?:\.[0-9]+)?)", line)
        if not match or not math.isfinite(float(match[2])):
            raise RuntimeError(f"malformed {group} profile receipt")
        stages.append({"stage": match[1], "wall_seconds": float(match[2])})
    expected = order if require_complete else order[:len(stages)]
    if tuple(stage["stage"] for stage in stages) != expected:
        raise RuntimeError(f"incomplete, duplicate, or out-of-order {group} profile receipt")
    return stages


def conversion_environment(arm: dict, *, profile: bool = False, feature: str = "apple-styles") -> dict:
    env = {**os.environ, "XDREMUX_APPLE_ADAPTER": arm["adapter"]["path"]}
    env.pop(PROFILE_ENV, None)
    env.pop(PORTRAIT_PROFILE_ENV, None)
    if profile:
        env[PROFILE_ENV if feature == "apple-styles" else PORTRAIT_PROFILE_ENV] = "1"
    return env


def workload_profile(stderr: str, feature: str, *, require_complete: bool = True) -> dict:
    group, stages = ("styles", PROFILE_STAGES) if feature == "apple-styles" else (
        "portrait", PORTRAIT_PROFILE_STAGES
    )
    report = {
        "stages": profile_facts(stderr, require_complete=require_complete, group=group, order=stages),
        "details": {group: profile_facts(stderr, require_complete=require_complete, group=group, order=order)
                    for group, order in PROFILE_DETAILS[feature].items()
                    if f"xdremux_{group}_profile stage=" in stderr},
    }
    if counts := work_counts(stderr, feature):
        report["work"] = counts
    return report


def work_counts(stderr: str, feature: str) -> dict:
    prefix, fields = ("xdremux_texture_work", ("mask_roles", "carrier_encodes")) if feature == "apple-styles" else (
        "xdremux_portrait_work", ("vision_mask_bytes", "rust_mask_read_bytes", "rust_mask_copy_bytes")
    )
    lines = [line for line in stderr.splitlines() if line.startswith(prefix)]
    if not lines:
        return {}
    pattern = prefix + "".join(rf" {field}=([0-9]+)" for field in fields)
    match = re.fullmatch(pattern, lines[0])
    if len(lines) != 1 or match is None:
        raise RuntimeError("malformed native work receipt")
    return dict(zip(fields, map(int, match.groups()), strict=True))


def measure(arm: dict, fixture: Path, output: Path, logs: Path, *,
            profile: bool = False, feature: str = "apple-styles") -> dict:
    env = conversion_environment(arm, profile=profile, feature=feature)
    command = [str(TIME), "-l", arm["cli"]["path"], "convert", "--input", str(fixture),
               "--output", str(output), f"--{feature}"]
    label = "Styles" if feature == "apple-styles" else "Portrait"
    started = time.perf_counter()
    with (logs / "convert.stdout.log").open("w") as stdout, (logs / "convert.stderr.log").open("w") as stderr:
        status = run_process(command, ROOT, env, stdout, stderr, 1200)
    elapsed = time.perf_counter() - started
    if status:
        raise RuntimeError(f"{label} conversion exited {status}; see {logs}")
    if not output.is_file() or not output.stat().st_size:
        raise RuntimeError(f"{label} conversion did not produce a nonempty output; see {logs}")
    stderr = (logs / "convert.stderr.log").read_text()
    result = {"wall_seconds": elapsed, **time_facts(stderr),
              "output_bytes": output.stat().st_size, "output_sha256": digest(output)}
    if profile:
        result.update(workload_profile(stderr, feature))
    return result


def collect(arms: dict, fixture: Path, owned: Path, directory: Path, report: dict, *,
            feature: str = "apple-styles") -> dict[str, Path]:
    outputs = []
    styles = feature == "apple-styles"
    validation = "--apple-styles" if styles else "--semantic"
    for ordinal, (warmup, iteration, name) in enumerate(sample_order()):
        label = f"{ordinal:02d}-{name}-{'warmup' if warmup else iteration}"
        logs = directory / label
        logs.mkdir()
        work = owned / label
        work.mkdir()
        output = work / ("styles.heic" if styles else "portrait.heic")
        row = {"ordinal": ordinal, "arm": name, "warmup": warmup,
               "iteration": iteration, "logs": str(logs.relative_to(directory)), "status": "running"}
        report["samples"].append(row)
        write_report(directory, report)
        try:
            row.update(measure(arms[name], fixture, output, logs, feature=feature))
        except Exception as error:
            row.update(status="failed", error=str(error))
            write_report(directory, report)
            raise
        row["status"] = "converted"
        print(json.dumps({"workload": feature, "sample": {key: row[key] for key in (
            "ordinal", "arm", "warmup", "iteration", "wall_seconds", "time_real_seconds",
            "user_seconds", "sys_seconds", "peak_rss_bytes", "output_sha256")}}, sort_keys=True), flush=True)
        outputs.append((arms[name], output, logs, row))
        write_report(directory, report)
    # These are real native validations, deliberately outside all timed samples.
    for arm, output, logs, row in outputs:
        env = conversion_environment(arm)
        try:
            run_logged([arm["cli"]["path"], "validate", str(output), validation],
                       ROOT, env, logs / "validate.log", 300)
            if digest(output) != row["output_sha256"]:
                raise RuntimeError("validation changed the measured output bytes")
        except Exception as error:
            row.update(status="validation_failed", error=str(error))
            write_report(directory, report)
            raise
        row["status"] = "validated"
        write_report(directory, report)
    return {row["output_sha256"]: output for _, output, _, row in outputs}


def profile_revision(arm: dict, fixture: Path, owned: Path, directory: Path, report: dict, *,
                     feature: str = "apple-styles", role: str = "candidate") -> Path:
    logs = directory / f"{role}-profile"
    work = owned / f"{role}-profile-output"
    logs.mkdir(); work.mkdir()
    styles = feature == "apple-styles"
    output = work / ("styles.heic" if styles else "portrait.heic")
    row = {"arm": role, "status": "running", "logs": logs.name,
           "outside_budget_and_comparison_samples": True,
           "limits": "Single diagnostic conversion. Nested spans overlap their parent stages."}
    report[f"{role}_profile"] = row
    write_report(directory, report)
    try:
        row.update(measure(arm, fixture, output, logs, profile=True, feature=feature))
        row["status"] = "converted"
        write_report(directory, report)
        run_logged([arm["cli"]["path"], "validate", str(output), "--apple-styles" if styles else "--semantic"],
                   ROOT, conversion_environment(arm), logs / "validate.log", 300)
        if digest(output) != row["output_sha256"]:
            raise RuntimeError("profile validation changed the measured output bytes")
    except Exception as error:
        row.update(status="validation_failed" if row["status"] == "converted" else "failed", error=str(error))
        stderr_log = logs / "convert.stderr.log"
        if stderr_log.is_file():
            stderr = stderr_log.read_text()
            try:
                partial = workload_profile(stderr, feature, require_complete=False)
                row["partial_stages"] = partial["stages"]
                row["partial_details"] = partial["details"]
            except RuntimeError as receipt_error:
                row["profile_receipt_error"] = str(receipt_error)
            try:
                row.update(time_facts(stderr))
            except RuntimeError:
                pass
        write_report(directory, report)
        print(json.dumps({f"{role}_profile": row}, indent=2), flush=True)
        raise
    row["status"] = "validated"
    write_report(directory, report)
    return output


def summarize(report: dict) -> dict:
    summary = {}
    paired = {}
    for name in ("baseline", "candidate"):
        rows = [r for r in report["samples"] if r["arm"] == name and not r["warmup"]]
        if len(rows) != ITERATIONS or any(r["status"] != "validated" for r in rows):
            raise RuntimeError(f"{name} comparison is missing validated samples")
        by_iteration = {r["iteration"]: r for r in rows}
        if set(by_iteration) != set(range(ITERATIONS)):
            raise RuntimeError(f"{name} comparison is missing matched iteration numbers")
        paired[name] = by_iteration
        summary[name] = {
            "median_wall_seconds": statistics.median(r["wall_seconds"] for r in rows),
            "median_user_seconds": statistics.median(r["user_seconds"] for r in rows),
            "median_sys_seconds": statistics.median(r["sys_seconds"] for r in rows),
            "median_cpu_seconds": statistics.median(r["user_seconds"] + r["sys_seconds"] for r in rows),
            "max_peak_rss_bytes": max(r["peak_rss_bytes"] for r in rows),
        }
    summary["candidate_over_baseline_median"] = (
        summary["candidate"]["median_wall_seconds"] / summary["baseline"]["median_wall_seconds"]
    )
    metrics = ("wall_seconds", "user_seconds", "sys_seconds")
    deltas = [{metric: paired["candidate"][index][metric] - paired["baseline"][index][metric]
               for metric in metrics} for index in range(ITERATIONS)]
    for delta in deltas:
        delta["cpu_seconds"] = delta["user_seconds"] + delta["sys_seconds"]
    summary["paired_candidate_minus_baseline"] = {
        "iterations": deltas, "median": {
            metric: statistics.median(delta[metric] for delta in deltas)
            for metric in (*metrics, "cpu_seconds")
        },
    }
    return summary


def compare_output_hashes(samples: list[dict]) -> dict:
    hashes = {name: sorted({row["output_sha256"] for row in samples if row["arm"] == name})
              for name in ("baseline", "candidate")}
    return {"sha256": hashes, "all_outputs_byte_identical": (
        len(hashes["baseline"]) == 1 and hashes["baseline"] == hashes["candidate"]
    )}


def output_resource_manifest(outputs: dict[str, Path]) -> dict:
    manifests = {}
    for checksum, path in sorted(outputs.items()):
        try:
            data = inspect(path, include_exif_fields=True)
        except (ValueError, IndexError, OSError, struct.error) as error:
            manifests[checksum] = {"inspection_error": type(error).__name__}
            continue
        # Only describe resource relationships, sizes, and digests. The inspector
        # also extracts payload prefixes, which must stay off the artifact.
        manifests[checksum] = {
            "size": data["file"]["size"],
            "primary_item": data["primary_item"],
            "top_level": data["top_level"],
            "meta_children": data["meta_children"],
            "items": [{key: item[key] for key in ("id", "type", "payload_length", "payload_sha256")}
                      for item in data["items"]],
            "exif_fields": {item["id"]: item["exif_markers"].get("field_hashes", [])
                            for item in data["items"] if item["type"] == "Exif"},
            "properties": [{key: prop[key] for key in ("index", "type", "size", "sha256")}
                           for prop in data["properties"]],
            "references": data["references"],
            "associations": data["associations"],
            "extension_tail": {key: data["extension_tail"][key] for key in ("offset", "length", "sha256")},
        }
    return manifests


def require_identical_outputs(report: dict, feature: str) -> None:
    comparison = report["output_comparison"]
    if not comparison["all_outputs_byte_identical"]:
        raise RuntimeError(f"{feature} candidate output differs from the reference bytes")
    for arm in ("baseline", "candidate"):
        if (profile := report.get(f"{arm}_profile")) and profile["output_sha256"] not in comparison["sha256"][arm]:
            raise RuntimeError(f"{feature} {arm} profile differs from the timed output bytes")


def require_reference_outputs(report: dict, feature: str) -> None:
    """Each candidate artifact must equal a whole file emitted by the reference."""
    hashes = report["output_comparison"]["sha256"]
    baseline, candidate = (set(hashes[arm]) for arm in ("baseline", "candidate"))
    if profile := report.get("baseline_profile"):
        baseline.add(profile["output_sha256"])
    candidate.add(report["candidate_profile"]["output_sha256"])
    if candidate - baseline:
        raise RuntimeError(f"{feature} candidate produced bytes never observed in the reference")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--apple-adapter", type=Path, required=True)
    parser.add_argument("--baseline-ref", required=True)
    parser.add_argument("--expected-head", required=True)
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--fixture", type=Path, choices=FIXTURES, default=FIXTURE)
    parser.add_argument("--include-portrait", action="store_true",
                        help="interleave the Apple Portrait workload using the same two builds")
    parser.add_argument("--profile-reference", action="store_true")
    identity = parser.add_mutually_exclusive_group()
    identity.add_argument("--require-byte-identical", action="store_true")
    identity.add_argument("--require-reference-bytes", action="store_true",
                          help="require each candidate file to match an observed reference file exactly")
    args = parser.parse_args()
    directory = args.output_dir.resolve()
    directory.mkdir(parents=True, exist_ok=False)
    report = {"schema_version": 1, "diagnostic_only": True, "absolute_budget_unchanged": True,
              "status": "running", "warmup_per_arm": WARMUP, "iterations_per_arm": ITERATIONS,
              "byte_identity_check": ("single_digest" if args.require_byte_identical else
                                      "observed_reference" if args.require_reference_bytes else "report_only"),
              "baseline_ref": args.baseline_ref, "samples": [],
              "comparison_limits": [
                  "Cross-revision costs include all real producer and validation differences.",
                  "Same-host pairs reduce run-order drift. Measurements cover the selected fixture and host.",
                  "Independent validation is outside timing and uses each revision's own CLI/adapter.",
                  "Diagnostic profiles are outside both the budget and interleaved samples.",
                  "CPU seconds are host process accounting. Device energy and accelerator work require separate measurements.",
              ]}
    try:
        if platform.system() != "Darwin":
            raise RuntimeError("requires macOS and the real Apple adapter")
        candidate_sha = commit(ROOT, "HEAD")
        baseline_sha = commit(ROOT, args.baseline_ref)
        report.update(candidate_sha=candidate_sha, baseline_sha=baseline_sha,
                      distinct_revisions=baseline_sha != candidate_sha,
                      candidate_tracked_status=git(ROOT, "status", "--porcelain=v1", "--untracked-files=no"))
        if candidate_sha != args.expected_head or report["candidate_tracked_status"]:
            raise RuntimeError("candidate HEAD differs from expected SHA or tracked files are dirty")
        if not report["distinct_revisions"]:
            report["comparison_limits"].append("Both arms are the same revision; no code-change attribution is possible.")
        report["fixture"] = str(args.fixture)
        report["fixture_sha256"] = checked_fixture(ROOT, args.fixture)
        facts = {}
        for command in (["sw_vers"], ["uname", "-m"], ["xcodebuild", "-version"],
                        ["swift", "--version"], ["cargo", "--version"], ["rustc", "--version"],
                        ["pkg-config", "--modversion", "libheif"],
                        ["sysctl", "hw.model", "machdep.cpu.brand_string", "hw.physicalcpu", "hw.logicalcpu", "hw.memsize"]):
            facts[" ".join(command)] = subprocess.check_output(command, text=True).strip()
        report["toolchain_and_host"] = facts
        write_report(directory, report)
        candidate = {"sha": candidate_sha, "tracked_status": report["candidate_tracked_status"],
                     "cli": binary(args.cli), "adapter": binary(args.apple_adapter),
                     "fixture_sha256": report["fixture_sha256"],
                     "build_commands": [CARGO_RELEASE_COMMAND,
                                        ["swift", "build", "-c", "release", "--product", "xdremux-apple-adapter"]],
                     "build_owner": "performance.yml existing candidate release build",
                     "feature_graph": feature_graph(ROOT, os.environ.copy(), directory, "candidate")}
        report["arms"] = {"candidate": candidate}
        write_report(directory, report)
        with tempfile.TemporaryDirectory(prefix="xdremux-styles-compare-") as raw:
            owned = Path(raw)
            with reference_build(ROOT, baseline_sha, owned, directory, report, args.fixture) as baseline:
                report["arms"] = {"baseline": baseline, "candidate": candidate}
                if baseline["sha"] != baseline_sha or baseline["tracked_status"]:
                    raise RuntimeError("reference build changed its exact revision")
                if baseline["fixture_sha256"] != report["fixture_sha256"]:
                    raise RuntimeError("reference and candidate fixture identities differ")
                print(json.dumps({"arms": report["arms"]}, indent=2), flush=True)
                workloads = [("apple-styles", "Styles", owned, directory, report)]
                if args.include_portrait:
                    logs, work = directory / "portrait", owned / "portrait"
                    logs.mkdir()
                    work.mkdir()
                    portrait = report["portrait_comparison"] = {"samples": []}
                    workloads.append(("apple-portrait", "Portrait", work, logs, portrait))
                identity_failures = []
                check_identity = (require_identical_outputs if args.require_byte_identical else
                                  require_reference_outputs if args.require_reference_bytes else None)
                measured_outputs = {}
                for feature, _, work, logs, workload in workloads:
                    measured_outputs[feature] = collect(
                        report["arms"], ROOT / args.fixture, work, logs, workload, feature=feature)
                    workload["summary"] = summarize(workload)
                    workload["output_comparison"] = compare_output_hashes(workload["samples"])
                    write_report(logs, workload)
                # Save both measured workloads before extra diagnostic conversions.
                for feature, label, work, logs, workload in workloads:
                    outputs = measured_outputs[feature]
                    roles = ("candidate", "baseline") if args.profile_reference else ("candidate",)
                    for role in roles:
                        output = profile_revision(report["arms"][role], ROOT / args.fixture, work, logs, workload,
                                                  feature=feature, role=role)
                        if check_identity:
                            outputs[workload[f"{role}_profile"]["output_sha256"]] = output
                    if check_identity:
                        try:
                            check_identity(workload, label)
                        except RuntimeError as error:
                            identity_failures.append(str(error))
                            workload["output_resource_manifest"] = output_resource_manifest(outputs)
                    write_report(logs, workload)
                if identity_failures:
                    raise RuntimeError(". ".join(identity_failures))
        report["status"] = "completed"
        result = {key: report[key] for key in ("distinct_revisions", "diagnostic_only", "summary",
                                              "output_comparison", "candidate_profile")}
        if args.profile_reference:
            result["baseline_profile"] = report["baseline_profile"]
        if args.include_portrait:
            result["portrait_comparison"] = {
                key: value for key, value in portrait.items() if key != "samples"
            }
        print(json.dumps(result, indent=2))
        return 0
    except Exception as error:
        report["status"] = "failed"
        report["error"] = str(error)
        print(f"Styles comparison failed: {error}", file=sys.stderr)
        return 1
    finally:
        write_report(directory, report)


if __name__ == "__main__":
    raise SystemExit(main())
