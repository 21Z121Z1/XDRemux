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
import plistlib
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
from scripts.diagnostics.inspect_oppo_heif import TIFF_TYPE_SIZE, boxes, inspect, parse_iinf, parse_iloc

FIXTURE = Path("fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-01.heic")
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


def checked_fixture(root: Path) -> str:
    entries = dict(
        (name.strip(), checksum)
        for checksum, name in (
            line.split(None, 1)
            for line in (root / "fixtures/SHA256SUMS").read_text().splitlines()
            if line.strip()
        )
    )
    actual = digest(root / FIXTURE)
    expected = entries[str(FIXTURE.relative_to("fixtures"))]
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
def reference_build(root: Path, sha: str, owned: Path, logs: Path, report: dict):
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
            "fixture_sha256": checked_fixture(source),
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
    return {
        "stages": profile_facts(stderr, require_complete=require_complete, group=group, order=stages),
        "details": {group: profile_facts(stderr, require_complete=require_complete, group=group, order=order)
                    for group, order in PROFILE_DETAILS[feature].items()
                    if f"xdremux_{group}_profile stage=" in stderr},
    }


def dev_cli_path(arm: dict) -> Path:
    cli = Path(arm["cli"]["path"])
    dev = cli.with_name("xdremux-dev")
    return dev if dev.is_file() else cli


def convert_command(arm: dict, fixture: Path, output: Path, feature: str) -> list[str]:
    cli = Path(arm["cli"]["path"])
    if cli.with_name("xdremux-dev").is_file():
        apple_value = feature.removeprefix("apple-")
        return [str(TIME), "-l", str(cli), "convert", str(fixture),
                "-o", str(output), "--apple", apple_value]
    return [str(TIME), "-l", str(cli), "convert", "--input", str(fixture),
            "--output", str(output), f"--{feature}"]


def measure(arm: dict, fixture: Path, output: Path, logs: Path, *,
            profile: bool = False, feature: str = "apple-styles") -> dict:
    env = conversion_environment(arm, profile=profile, feature=feature)
    command = convert_command(arm, fixture, output, feature)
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
            run_logged([str(dev_cli_path(arm)), "validate", str(output), validation],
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
        run_logged([str(dev_cli_path(arm)), "validate", str(output), "--apple-styles" if styles else "--semantic"],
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
    for name in ("baseline", "candidate"):
        rows = [r for r in report["samples"] if r["arm"] == name and not r["warmup"]]
        if len(rows) != ITERATIONS or any(r["status"] != "validated" for r in rows):
            raise RuntimeError(f"{name} comparison is missing validated samples")
        summary[name] = {
            "median_wall_seconds": statistics.median(r["wall_seconds"] for r in rows),
            "median_user_seconds": statistics.median(r["user_seconds"] for r in rows),
            "median_sys_seconds": statistics.median(r["sys_seconds"] for r in rows),
            "max_peak_rss_bytes": max(r["peak_rss_bytes"] for r in rows),
        }
    summary["candidate_over_baseline_median"] = (
        summary["candidate"]["median_wall_seconds"] / summary["baseline"]["median_wall_seconds"]
    )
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


def unique_entry(entries, kind):
    matches = [entry for entry in entries if entry["type"] == kind]
    if len(matches) != 1:
        raise ValueError(f"expected one {kind} box")
    return matches[0]


def ifd_fields(data, order, offset):
    if offset < 8 or offset + 2 > len(data):
        raise ValueError("invalid IFD offset")
    count, = struct.unpack_from(order + "H", data, offset)
    end = offset + 6 + count * 12
    if end > len(data):
        raise ValueError("truncated IFD")
    fields = {}
    for entry in range(offset + 2, end - 4, 12):
        tag, kind, count, target = struct.unpack_from(order + "HHII", data, entry)
        if tag in fields or kind not in TIFF_TYPE_SIZE or count == 0:
            raise ValueError("ambiguous IFD field")
        size = TIFF_TYPE_SIZE[kind] * count
        start = entry + 8 if size <= 4 else target
        if (start < 8 or start + size > len(data)
                or (size > 4 and start < end and start + size > offset)):
            raise ValueError("invalid IFD value range")
        fields[tag] = (kind, count, start, start + size)
    return fields, end, struct.unpack_from(order + "I", data, end - 4)[0]


def byte_order(data):
    if data[:2] not in (b"II", b"MM"):
        raise ValueError("invalid TIFF byte order")
    return "<" if data[:2] == b"II" else ">"


def _inspect_apple_maker_payload(payload):
    # Accept only the observed Apple two-field MakerNote layout. Return both the
    # live tag 84 value range and a canonical digest of every reachable TIFF
    # field other than tag 84's serialized value. Unreferenced slack left inside
    # the Exif item by image encoders is deliberately excluded from that digest,
    # because encoders can keep an older copy of the serialized MakerNote there.
    tiff_start = 4 + struct.unpack_from(">I", payload)[0]
    if payload[tiff_start:tiff_start + 6] == b"Exif\x00\x00":
        tiff_start += 6
    tiff = payload[tiff_start:]
    order = byte_order(tiff)
    magic, first = struct.unpack_from(order + "HI", tiff, 2)
    if magic != 42:
        raise ValueError("invalid TIFF header")
    pending = [(first, "root", False)]
    visited = set()
    ranges = []
    note = None
    canonical = []
    while pending:
        offset, label, is_exif_ifd = pending.pop()
        if offset in visited or len(visited) >= 16:
            raise ValueError("ambiguous TIFF directory graph")
        visited.add(offset)
        fields, end, following = ifd_fields(tiff, order, offset)
        ranges.append((offset, end))
        canonical.append(("ifd", label, len(fields), bool(following)))
        if following:
            pending.append((following, f"{label}/next", False))
        for tag in sorted(fields):
            kind, count, start, stop = fields[tag]
            if tag == 0x927C:
                if not is_exif_ifd or kind != 7 or note is not None:
                    raise ValueError("ambiguous MakerNote")
                note = (start, stop)
                canonical.append(("maker-note", label, kind, count))
            elif tag in (0x8769, 0x8825, 0xA005):
                # Record the logical pointer target path, not the physical byte
                # offset stored in the entry, so moving IFDs inside TIFF slack
                # does not look like a metadata change.
                ranges.append((start, stop))
                child_label = f"{label}/{tag:#06x}"
                canonical.append(("ifd-pointer", tag, kind, count, child_label))
            else:
                ranges.append((start, stop))
                canonical.append(("field", tag, kind, count,
                                  hashlib.sha256(tiff[start:stop]).hexdigest()))
            if tag in (0x8769, 0x8825, 0xA005):
                if kind != 4 or count != 1:
                    raise ValueError("invalid IFD pointer")
                child, = struct.unpack_from(order + "I", tiff, start)
                pending.append((child, f"{label}/{tag:#06x}",
                                tag == 0x8769 and label == "root"))
            elif tag in (0x014A, 0x0111, 0x0144, 0x0201):
                # Do not normalize layouts with other indirect image resources.
                raise ValueError("unsupported indirect TIFF resource")
    if note is None:
        raise ValueError("missing MakerNote")
    start, stop = note
    if any(left < stop and start < right for left, right in ranges):
        raise ValueError("MakerNote overlaps another TIFF field")
    maker = tiff[start:stop]
    if not maker.startswith(b"Apple iOS\x00\x00\x01"):
        raise ValueError("not an Apple MakerNote")
    fields, end, following = ifd_fields(maker, byte_order(maker[12:]), 14)
    if set(fields) != {25, 84} or following != 0:
        raise ValueError("unexpected Apple MakerNote layout")
    kind, count, left, right = fields[84]
    if kind != 7 or count <= 4 or left < end:
        raise ValueError("invalid MakerNote tag 84")
    _, _, other_left, other_right = fields[25]
    if other_left < right and left < other_right:
        raise ValueError("overlapping MakerNote fields")
    canonical.append(("maker-header", maker[:14].hex(), kind, count))
    for tag in (25,):
        t_kind, t_count, t_left, t_right = fields[tag]
        canonical.append(("maker-field", tag, t_kind, t_count,
                          hashlib.sha256(maker[t_left:t_right]).hexdigest()))
    return (tiff_start + start + left, tiff_start + start + right,
            repr(sorted(canonical, key=repr)).encode("utf-8"))


def tag84_in_exif(payload):
    left, right, _ = _inspect_apple_maker_payload(payload)
    return left, right


def _exif_item_span(data):
    top = list(boxes(data, 0, len(data)))
    meta, mdat = unique_entry(top, "meta"), unique_entry(top, "mdat")
    children = list(boxes(data, meta["payload_start"] + 4, meta["end"]))
    items = parse_iinf(data, unique_entry(children, "iinf"))
    locations = parse_iloc(data, unique_entry(children, "iloc"))
    exif = [item_id for item_id, info in items.items() if info.get("type") == "Exif"]
    if len(exif) != 1 or -1 in items or set(items) != set(locations):
        raise ValueError("ambiguous HEIF Exif graph")
    location = locations[exif[0]]
    if location["construction_method"] != 0 or location["data_reference"] != 0:
        raise ValueError("unsupported Exif location")
    extent, = location["extents"]
    start, stop = extent["offset"], extent["offset"] + extent["length"]
    if extent["index"] or not mdat["payload_start"] <= start < stop <= mdat["end"]:
        raise ValueError("invalid Exif extent")
    for item_id, other in locations.items():
        if item_id == exif[0] or other["construction_method"] != 0:
            continue
        for part in other["extents"]:
            left, right = part["offset"], part["offset"] + part["length"]
            if left < stop and start < right:
                raise ValueError("Exif aliases another HEIF item")
    return start, stop


def styles_tag84_span(data):
    start, stop = _exif_item_span(data)
    left, right = tag84_in_exif(data[start:stop])
    return start + left, start + right


class UniquePlistDict(dict):
    def __setitem__(self, key, value):
        if type(key) is not str or key in self:
            raise ValueError("invalid or duplicate plist key")
        super().__setitem__(key, value)


def typed_plist(value):
    # Python equality alone conflates booleans, integers and floats.
    if isinstance(value, dict):
        return ("dict", tuple((key, typed_plist(item)) for key, item in sorted(value.items())))
    if type(value) is list:
        return ("array", tuple(typed_plist(item) for item in value))
    if type(value) is float and math.isfinite(value):
        return ("real", struct.pack(">d", value))
    if type(value) in (bool, int, str, bytes):
        return (type(value).__name__, value)
    raise ValueError("unsupported tag 84 plist value")


def styles_equivalence_key(path):
    data = path.read_bytes()
    start, stop = styles_tag84_span(data)
    raw = data[start:stop]
    if not raw.startswith(b"bplist00"):
        raise ValueError("tag 84 is not a binary plist")
    value = plistlib.loads(raw, fmt=plistlib.FMT_BINARY, dict_type=UniquePlistDict)
    if not isinstance(value, dict):
        raise ValueError("tag 84 must contain a dictionary")
    item_left, item_right = _exif_item_span(data)
    _, _, canonical_exif = _inspect_apple_maker_payload(data[item_left:item_right])
    # Hash every byte outside the Exif item plus canonical reachable Exif fields
    # outside tag 84. Tag 84 itself is represented by its typed plist value. Physical
    # file/TIFF offsets and unreferenced TIFF slack are layout artifacts, not live
    # metadata, so they never participate in the equivalence key.
    hasher = hashlib.sha256()
    hasher.update(len(data[:item_left]).to_bytes(8, "big"))
    hasher.update(data[:item_left])
    hasher.update(canonical_exif)
    hasher.update(len(data[item_right:]).to_bytes(8, "big"))
    hasher.update(data[item_right:])
    return (hasher.hexdigest(), typed_plist(value))


def require_equivalent_outputs(report, feature, outputs):
    comparison = report["output_comparison"]
    expected = set().union(*comparison["sha256"].values())
    expected.update(profile["output_sha256"] for role in ("baseline", "candidate")
                    if (profile := report.get(f"{role}_profile")))
    if (not expected or set(outputs) != expected
            or not all(digest(path) == checksum for checksum, path in outputs.items())):
        raise RuntimeError(f"{feature} comparison output identities changed")
    if len(expected) == 1:
        require_identical_outputs(report, feature)
        comparison["equivalence"] = "byte-identical"
        return
    if feature != "Styles":
        require_identical_outputs(report, feature)
        return
    # If every observed candidate output (timed + profile) is byte-identical to
    # an observed baseline output, no novel candidate byte variant exists and no
    # metadata normalization is needed. Strict set equality fails spuriously when
    # baseline samples two Apple non-deterministic variants while candidate only
    # draws one of them. Any candidate hash absent from baseline still requires
    # the narrow Tag 84 proof below.
    baseline_timed = set(comparison["sha256"]["baseline"])
    candidate_timed = set(comparison["sha256"]["candidate"])
    baseline_all = set(baseline_timed)
    if profile := report.get("baseline_profile"):
        baseline_all.add(profile["output_sha256"])
    candidate_all = set(candidate_timed)
    if profile := report.get("candidate_profile"):
        candidate_all.add(profile["output_sha256"])
    if baseline_all and candidate_all and candidate_all <= baseline_all:
        profiles_match = all(profile["output_sha256"] in comparison["sha256"][role]
                             for role in ("baseline", "candidate")
                             if (profile := report.get(f"{role}_profile")))
        if baseline_timed == candidate_timed and profiles_match:
            comparison["equivalence"] = "matching-byte-variant-sets"
        else:
            comparison["equivalence"] = "candidate-subset-of-baseline-variants"
        return

    # A novel observed byte variant still requires the narrow Tag 84 proof.
    # Keep bounded diagnostics per hash; never publish private payload bytes.
    keys = []
    ranges = {}
    diagnostics = comparison["tag84_diagnostics"] = {}
    for checksum, path in sorted(outputs.items()):
        try:
            key = styles_equivalence_key(path)
            ranges[checksum] = list(styles_tag84_span(path.read_bytes()))
        except (ValueError, IndexError, KeyError, TypeError, OSError, struct.error,
                plistlib.InvalidFileException, OverflowError, RecursionError) as error:
            diagnostics[checksum] = {"error_type": type(error).__name__, "reason": str(error)}
        else:
            keys.append(key)
            diagnostics[checksum] = {"range": ranges[checksum], "outside_sha256": key[0]}
    if len(keys) != len(outputs) or not all(key == keys[0] for key in keys):
        raise RuntimeError("Styles output differs beyond the permitted MakerNote tag 84 serialization; "
                           "see output_comparison.tag84_diagnostics")
    comparison["equivalence"] = "apple-makernote-tag84-only"
    comparison["tag84_range"] = next(iter(ranges.values()))
    comparison["outside_tag84_sha256"] = keys[0][0]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--apple-adapter", type=Path, required=True)
    parser.add_argument("--baseline-ref", required=True)
    parser.add_argument("--expected-head", required=True)
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--include-portrait", action="store_true",
                        help="interleave the Apple Portrait workload using the same two builds")
    parser.add_argument("--profile-reference", action="store_true")
    strict = parser.add_mutually_exclusive_group()
    strict.add_argument("--require-byte-identical", action="store_true")
    strict.add_argument("--require-equivalent", action="store_true",
                        help="require exact bytes except typed Apple MakerNote tag 84 serialization")
    args = parser.parse_args()
    directory = args.output_dir.resolve()
    directory.mkdir(parents=True, exist_ok=False)
    report = {"schema_version": 1, "diagnostic_only": True, "absolute_budget_unchanged": True,
              "status": "running", "warmup_per_arm": WARMUP, "iterations_per_arm": ITERATIONS,
              "baseline_ref": args.baseline_ref, "samples": [],
              "comparison_limits": [
                  "Cross-revision costs include all real producer and validation differences.",
                  "A main/candidate ratio does not establish the cause of a f9/ba2 cross-run change.",
                  "Independent validation is outside timing and uses each revision's own CLI/adapter.",
                  "The additional candidate profile is outside both the budget and interleaved samples.",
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
        report["fixture"] = str(FIXTURE)
        report["fixture_sha256"] = checked_fixture(ROOT)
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
            with reference_build(ROOT, baseline_sha, owned, directory, report) as baseline:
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
                for feature, label, work, logs, workload in workloads:
                    outputs = collect(report["arms"], ROOT / FIXTURE, work, logs, workload, feature=feature)
                    workload["summary"] = summarize(workload)
                    workload["output_comparison"] = compare_output_hashes(workload["samples"])
                    roles = ("candidate", "baseline") if args.profile_reference else ("candidate",)
                    for role in roles:
                        output = profile_revision(report["arms"][role], ROOT / FIXTURE, work, logs, workload,
                                                  feature=feature, role=role)
                        if args.require_byte_identical or args.require_equivalent:
                            outputs[workload[f"{role}_profile"]["output_sha256"]] = output
                    if args.require_byte_identical or args.require_equivalent:
                        try:
                            if args.require_equivalent:
                                require_equivalent_outputs(workload, label, outputs)
                            else:
                                require_identical_outputs(workload, label)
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
