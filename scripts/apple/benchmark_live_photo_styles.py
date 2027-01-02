#!/usr/bin/env python3
"""P0 Paired Self-Supervised Live Photo Styles Benchmark & Ablation Harness.

Strips Apple Photographic Styles / Texture Styles / semantic matte resources
from a native iPhone Live Photo into an isolated clean input, runs XDRemux
conversion, and performs:
  - Layer 1 (Metadata): SmartStyle / TextureStyle / auxiliary track diff
  - Layer 2 (Intermediate): Linear Thumbnail low-freq luminance EV MAE/P95
  - Layer 3 (Apple Photos Render): Edit-matrix comparison + Stage-1 targets
  - Single-variable ablations A–F via lossless MOV splicing
"""

from __future__ import annotations

import argparse
from dataclasses import asdict, dataclass
from fractions import Fraction
import json
import math
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
from typing import Any

def run_cmd(*args, env=None, timeout=180):
    try:
        process = subprocess.run(
            args, text=True, capture_output=True, env=env, timeout=timeout
        )
    except subprocess.TimeoutExpired as error:
        stderr = error.stderr or ""
        if isinstance(stderr, bytes):
            stderr = stderr.decode(errors="replace")
        raise RuntimeError(f"{error}\n{stderr[-16000:]}") from None
    if process.returncode:
        raise RuntimeError(
            f"{Path(args[0]).name} returned {process.returncode}\n{process.stderr}"
        )
    return process.stdout


def probe_movie(ffprobe, path, *options):
    return json.loads(
        run_cmd(
            ffprobe,
            "-v",
            "error",
            *options,
            "-show_packets",
            "-show_streams",
            "-show_entries",
            "stream=index,codec_name,codec_type,codec_tag_string,profile,color_transfer,color_primaries,time_base"
            ":packet=stream_index,pts,dts,duration,data_hash",
            "-show_data_hash",
            "sha256",
            "-of",
            "json",
            path,
        )
    )


def _track_packets(movie, track):
    index = track["index"]
    return [packet for packet in movie["packets"] if packet["stream_index"] == index]


def track_pts(movie, track):
    scale = Fraction(track["time_base"])
    return sorted(packet["pts"] * scale for packet in _track_packets(movie, track))


def compressed_packets(movie, track):
    scale = Fraction(track["time_base"])
    return [
        (p["pts"] * scale, p["dts"] * scale, p["duration"] * scale, p["data_hash"])
        for p in _track_packets(movie, track)
    ]


def main_track(movie, kind):
    return next(track for track in movie["streams"] if track["codec_type"] == kind)


def compile_probe(temp):
    probe = temp / "live-style-headless"
    run_cmd(
        "xcrun",
        "clang",
        "-O2",
        "-fobjc-arc",
        "-Wno-deprecated-declarations",
        Path(__file__).with_name("live_style_headless.m"),
        "-o",
        probe,
        "-lz",
        "-framework",
        "Foundation",
        "-framework",
        "AVFoundation",
        "-framework",
        "CoreGraphics",
        "-framework",
        "CoreMedia",
        "-framework",
        "CoreVideo",
        "-framework",
        "ImageIO",
    )
    return probe


def dev_cli_for(cli):
    candidate = Path(cli).with_name("xdremux-dev")
    return candidate if candidate.is_file() else Path(cli)

# Stage-1 research targets (from roadmap Section 6; experimental baseline, not Apple spec).
STAGE1_TARGETS = {
    "scene_lowfreq_mae_ev": 0.10,
    "scene_lowfreq_p95_ev": 0.30,
    "cover_video_boundary_ev": 0.10,
    "neutral_highlight_p99_ev": 0.10,
    "static_temporal_jitter_ev": 0.03,
    "slider_response_rel_error": 0.10,
}

# Full paired edit matrix from Section 6.
EDIT_MATRIX: tuple[dict[str, Any], ...] = (
    {"name": "styles_off", "enabled": False, "tone": 0.0, "color": 0.0, "intensity": 1.0, "texture": "-"},
    {"name": "neutral", "enabled": True, "tone": 0.0, "color": 0.0, "intensity": 1.0, "texture": "-"},
    *(
        {"name": f"tone_{v:+.2f}", "enabled": True, "tone": v, "color": 0.0, "intensity": 1.0, "texture": "-"}
        for v in (-1.0, -0.5, -0.25, 0.25, 0.5, 1.0)
    ),
    *(
        {"name": f"color_{v:+.2f}", "enabled": True, "tone": 0.0, "color": v, "intensity": 1.0, "texture": "-"}
        for v in (-1.0, -0.5, 0.5, 1.0)
    ),
    *(
        {"name": f"intensity_{v:.1f}", "enabled": True, "tone": 0.5, "color": 0.25, "intensity": v, "texture": "-"}
        for v in (0.0, 0.5, 1.0)
    ),
    {"name": "texture_standard", "enabled": True, "tone": 0.0, "color": 0.0, "intensity": 1.0, "texture": "Standard"},
    {"name": "texture_glowy", "enabled": True, "tone": 0.0, "color": 0.0, "intensity": 1.0, "texture": "Glowy"},
    {"name": "combo_tone_color_glowy", "enabled": True, "tone": 0.35, "color": 0.25, "intensity": 1.0, "texture": "Glowy"},
)

ABLATIONS = ("A", "B", "C", "D", "E", "F")


def hlg_code10_to_linear(code: float) -> float:
    """Convert 10-bit narrow-range BT.2100 HLG luma code [64, 940] to relative linear."""
    e = max(0.0, min(1.0, (code - 64.0) / 876.0))
    a = 0.17883277
    b = 1.0 - 4.0 * a
    c = 0.5 - a * math.log(4.0 * a)
    if e <= 0.5:
        return (e * e) / 3.0
    return (math.exp((e - c) / a) + b) / 12.0


def ev_delta(value_a: float, value_b: float, floor: float = 1e-4) -> float:
    """Signed exposure difference in stops (EV): log2(a / b)."""
    return math.log2(max(value_a, floor) / max(value_b, floor))


def quantile(sorted_values: list[float], q: float) -> float:
    if not sorted_values:
        return 0.0
    pos = max(0.0, min(1.0, q)) * (len(sorted_values) - 1)
    lo = int(math.floor(pos))
    hi = min(len(sorted_values) - 1, lo + 1)
    frac = pos - lo
    return sorted_values[lo] * (1.0 - frac) + sorted_values[hi] * frac


@dataclass
class Layer1MetadataDiff:
    native_frames: int
    candidate_frames: int
    native_aux_tags: list[str]
    candidate_aux_tags: list[str]
    native_distinct_key3: int
    candidate_distinct_key3: int
    native_distinct_key4: int
    candidate_distinct_key4: int
    native_distinct_key_h: int
    candidate_distinct_key_h: int
    native_key4_range: list[float] | None
    candidate_key4_range: list[float] | None
    native_key_h_range: list[float] | None
    candidate_key_h_range: list[float] | None
    primary_video_exact: bool
    primary_audio_exact: bool
    pts_exact: bool


@dataclass
class RenderCaseComparison:
    name: str
    luma_grid_mae_ev: float
    luma_grid_p95_ev: float
    chroma_grid_rmse: float
    highlight_p99_delta_ev: float
    temporal_jitter_native_ev: float
    temporal_jitter_candidate_ev: float
    extra_temporal_jitter_ev: float
    native_candidate_windows_active: int
    candidate_windows_active: int


@dataclass
class Stage1Scorecard:
    scene_lowfreq_mae_ev: float
    scene_lowfreq_p95_ev: float
    cover_video_boundary_ev: float | None
    neutral_highlight_p99_ev: float
    static_temporal_jitter_ev: float
    tone_response_rel_error: float | None
    color_response_rel_error: float | None
    semantic_candidates_active: bool
    primary_media_preserved: bool
    pts_preserved: bool
    checks: dict[str, bool]


def compare_render_frames(
    name: str,
    native_result: dict[str, Any],
    candidate_result: dict[str, Any],
) -> RenderCaseComparison:
    """Compare two `live-style-headless` preview JSON payloads across frames."""
    native_frames = native_result["frames"]
    cand_frames = candidate_result["frames"]
    if len(native_frames) != len(cand_frames):
        raise ValueError(
            f"{name}: frame count mismatch ({len(native_frames)} native vs {len(cand_frames)} candidate)"
        )
    ev_errors: list[float] = []
    uv_sq: list[float] = []
    p99_deltas: list[float] = []
    for nf, cf in zip(native_frames, cand_frames, strict=True):
        if "y" in nf and "y" in cf:
            for ny, cy in zip(nf["y"], cf["y"], strict=True):
                ev_errors.append(abs(ev_delta(hlg_code10_to_linear(cy), hlg_code10_to_linear(ny))))
        if "uv" in nf and "uv" in cf:
            for nuv, cuv in zip(nf["uv"], cf["uv"], strict=True):
                d = float(cuv) - float(nuv)
                uv_sq.append(d * d)
        if "lumaP99" in nf and "lumaP99" in cf:
            p99_deltas.append(
                abs(ev_delta(hlg_code10_to_linear(cf["lumaP99"]), hlg_code10_to_linear(nf["lumaP99"])))
            )

    def temporal_jitter_ev(frames: list[dict[str, Any]]) -> float:
        diffs = []
        for a, b in zip(frames, frames[1:]):
            la = hlg_code10_to_linear(a["shadow"])
            lb = hlg_code10_to_linear(b["shadow"])
            diffs.append(abs(ev_delta(lb, la)))
        return statistics.median(diffs) if diffs else 0.0

    jitter_nat = temporal_jitter_ev(native_frames)
    jitter_cand = temporal_jitter_ev(cand_frames)
    ev_sorted = sorted(ev_errors)
    nat_cand_stats = native_result.get("semanticStyleCandidates", {})
    cand_stats = candidate_result.get("semanticStyleCandidates", {})
    return RenderCaseComparison(
        name=name,
        luma_grid_mae_ev=statistics.mean(ev_sorted) if ev_sorted else 0.0,
        luma_grid_p95_ev=quantile(ev_sorted, 0.95),
        chroma_grid_rmse=math.sqrt(statistics.mean(uv_sq)) if uv_sq else 0.0,
        highlight_p99_delta_ev=statistics.median(p99_deltas) if p99_deltas else 0.0,
        temporal_jitter_native_ev=jitter_nat,
        temporal_jitter_candidate_ev=jitter_cand,
        extra_temporal_jitter_ev=max(0.0, jitter_cand - jitter_nat),
        native_candidate_windows_active=int(nat_cand_stats.get("windowsWithCandidates", 0)),
        candidate_windows_active=int(cand_stats.get("windowsWithCandidates", 0)),
    )


def slider_response_magnitude(
    frames_pos: list[dict[str, Any]],
    frames_neg: list[dict[str, Any]],
    plane: str,
) -> float:
    deltas = []
    for a, b in zip(frames_pos, frames_neg, strict=True):
        if plane in a and plane in b:
            deltas.extend(float(x) - float(y) for x, y in zip(a[plane], b[plane], strict=True))
    return math.sqrt(statistics.mean(d * d for d in deltas)) if deltas else 0.0


def evaluate_stage1_scorecard(
    layer1: Layer1MetadataDiff,
    comparisons: dict[str, RenderCaseComparison],
    tone_rel_error: float | None,
    color_rel_error: float | None,
    cover_video_ev: float | None,
) -> Stage1Scorecard:
    neutral = comparisons.get("neutral") or next(iter(comparisons.values()))
    candidates_ok = (
        neutral.candidate_windows_active > 0
        if neutral.native_candidate_windows_active > 0
        else True
    )
    checks = {
        "scene_lowfreq_mae_ev": neutral.luma_grid_mae_ev <= STAGE1_TARGETS["scene_lowfreq_mae_ev"],
        "scene_lowfreq_p95_ev": neutral.luma_grid_p95_ev <= STAGE1_TARGETS["scene_lowfreq_p95_ev"],
        "neutral_highlight_p99_ev": neutral.highlight_p99_delta_ev <= STAGE1_TARGETS["neutral_highlight_p99_ev"],
        "static_temporal_jitter_ev": neutral.extra_temporal_jitter_ev <= STAGE1_TARGETS["static_temporal_jitter_ev"],
        "semantic_candidates_active": candidates_ok,
        "primary_media_preserved": layer1.primary_video_exact and layer1.primary_audio_exact,
        "pts_preserved": layer1.pts_exact,
    }
    if cover_video_ev is not None:
        checks["cover_video_boundary_ev"] = cover_video_ev <= STAGE1_TARGETS["cover_video_boundary_ev"]
    if tone_rel_error is not None:
        checks["tone_response_rel_error"] = tone_rel_error <= STAGE1_TARGETS["slider_response_rel_error"]
    if color_rel_error is not None:
        checks["color_response_rel_error"] = color_rel_error <= STAGE1_TARGETS["slider_response_rel_error"]
    return Stage1Scorecard(
        scene_lowfreq_mae_ev=neutral.luma_grid_mae_ev,
        scene_lowfreq_p95_ev=neutral.luma_grid_p95_ev,
        cover_video_boundary_ev=cover_video_ev,
        neutral_highlight_p99_ev=neutral.highlight_p99_delta_ev,
        static_temporal_jitter_ev=neutral.extra_temporal_jitter_ev,
        tone_response_rel_error=tone_rel_error,
        color_response_rel_error=color_rel_error,
        semantic_candidates_active=candidates_ok,
        primary_media_preserved=layer1.primary_video_exact and layer1.primary_audio_exact,
        pts_preserved=layer1.pts_exact,
        checks=checks,
    )


def resolve_live_pair(path: Path) -> tuple[Path, Path]:
    if path.is_dir():
        heics = sorted(path.glob("*.heic")) + sorted(path.glob("*.HEIC"))
        movs = sorted(path.glob("*.mov")) + sorted(path.glob("*.MOV"))
        if not heics or not movs:
            raise RuntimeError(f"{path} does not contain a .heic and .mov pair")
        return heics[0], movs[0]
    if path.suffix.lower() in (".heic", ".heif"):
        mov = path.with_suffix(".mov")
        if not mov.is_file():
            mov = path.with_suffix(".MOV")
        if not mov.is_file():
            raise RuntimeError(f"companion .mov not found for {path}")
        return path, mov
    raise RuntimeError(f"expected .pvt directory or .heic pair, got {path}")


def run_preview_case(probe: Path, cover: Path, movie: Path, case: dict[str, Any], with_still: bool = False) -> dict[str, Any]:
    args = [
        str(probe),
        str(cover),
        str(movie),
        str(case["tone"]),
        str(case["color"]),
        str(int(bool(case["enabled"]))),
        str(case["texture"]),
        "--intensity",
        str(case.get("intensity", 1.0)),
        "--full-grid",
    ]
    if with_still:
        args.append("--with-still")
    return json.loads(run_cmd(*args))


def run_paired_comparison(
    probe: Path,
    dev_cli: Path,
    ffprobe: str,
    native_cover: Path,
    native_mov: Path,
    cand_cover: Path,
    cand_mov: Path,
    cases: tuple[dict[str, Any], ...],
) -> dict[str, Any]:
    nat_meta = json.loads(run_cmd(dev_cli, "live-style-bench", "inspect", native_mov))
    cand_meta = json.loads(run_cmd(dev_cli, "live-style-bench", "inspect", cand_mov))
    nat_probe = probe_movie(ffprobe, native_mov)
    cand_probe = probe_movie(ffprobe, cand_mov)

    nat_vid = main_track(nat_probe, "video")
    cand_vid = main_track(cand_probe, "video")
    primary_video_exact = compressed_packets(nat_probe, nat_vid) == compressed_packets(cand_probe, cand_vid)
    pts_exact = track_pts(nat_probe, nat_vid) == track_pts(cand_probe, cand_vid)
    try:
        nat_aud = main_track(nat_probe, "audio")
        cand_aud = main_track(cand_probe, "audio")
        primary_audio_exact = compressed_packets(nat_probe, nat_aud) == compressed_packets(cand_probe, cand_aud)
    except StopIteration:
        primary_audio_exact = True

    layer1 = Layer1MetadataDiff(
        native_frames=nat_meta["smartstyle_frame_count"],
        candidate_frames=cand_meta["smartstyle_frame_count"],
        native_aux_tags=sorted(t["tag"] for t in nat_meta["aux_tracks"]),
        candidate_aux_tags=sorted(t["tag"] for t in cand_meta["aux_tracks"]),
        native_distinct_key3=nat_meta["distinct_key3_count"],
        candidate_distinct_key3=cand_meta["distinct_key3_count"],
        native_distinct_key4=nat_meta["distinct_key4_count"],
        candidate_distinct_key4=cand_meta["distinct_key4_count"],
        native_distinct_key_h=nat_meta["distinct_key_h_count"],
        candidate_distinct_key_h=cand_meta["distinct_key_h_count"],
        native_key4_range=nat_meta.get("key4_range"),
        candidate_key4_range=cand_meta.get("key4_range"),
        native_key_h_range=nat_meta.get("key_h_range"),
        candidate_key_h_range=cand_meta.get("key_h_range"),
        primary_video_exact=primary_video_exact,
        primary_audio_exact=primary_audio_exact,
        pts_exact=pts_exact,
    )

    native_renders: dict[str, dict[str, Any]] = {}
    cand_renders: dict[str, dict[str, Any]] = {}
    comparisons: dict[str, RenderCaseComparison] = {}
    for case in cases:
        with_still = case["name"] == "neutral"
        native_renders[case["name"]] = run_preview_case(probe, native_cover, native_mov, case, with_still=with_still)
        cand_renders[case["name"]] = run_preview_case(probe, cand_cover, cand_mov, case, with_still=with_still)
        comparisons[case["name"]] = compare_render_frames(
            case["name"], native_renders[case["name"]], cand_renders[case["name"]]
        )

    tone_rel_error = None
    if "tone_+0.50" in native_renders and "tone_-0.50" in native_renders:
        nat_mag = slider_response_magnitude(native_renders["tone_+0.50"]["frames"], native_renders["tone_-0.50"]["frames"], "y")
        cand_mag = slider_response_magnitude(cand_renders["tone_+0.50"]["frames"], cand_renders["tone_-0.50"]["frames"], "y")
        if nat_mag > 1e-6:
            tone_rel_error = abs(cand_mag - nat_mag) / nat_mag

    color_rel_error = None
    if "color_+0.50" in native_renders and "color_-0.50" in native_renders:
        nat_mag = slider_response_magnitude(native_renders["color_+0.50"]["frames"], native_renders["color_-0.50"]["frames"], "uv")
        cand_mag = slider_response_magnitude(cand_renders["color_+0.50"]["frames"], cand_renders["color_-0.50"]["frames"], "uv")
        if nat_mag > 1e-6:
            color_rel_error = abs(cand_mag - nat_mag) / nat_mag

    cover_video_ev = None
    if "neutral" in cand_renders and cand_renders["neutral"].get("still", {}).get("available"):
        still_luma = cand_renders["neutral"]["still"]["lumaMean"]
        mid_frame = cand_renders["neutral"]["frames"][len(cand_renders["neutral"]["frames"]) // 2]
        vid_luma = hlg_code10_to_linear(mid_frame["lumaMean"])
        cover_video_ev = abs(ev_delta(still_luma, vid_luma))

    scorecard = evaluate_stage1_scorecard(layer1, comparisons, tone_rel_error, color_rel_error, cover_video_ev)
    return {
        "layer1_metadata": asdict(layer1),
        "layer3_render_cases": {k: asdict(v) for k, v in comparisons.items()},
        "stage1_scorecard": asdict(scorecard),
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", required=True, type=Path)
    parser.add_argument("--native", required=True, type=Path, help="Native iPhone Live Photo (.pvt or .heic)")
    parser.add_argument("--candidate", type=Path, help="Existing candidate Live Photo (.pvt or .heic); if omitted, strip & convert --native")
    parser.add_argument("--adapter", type=Path, help="Path to xdremux-apple-adapter (for auto-convert)")
    parser.add_argument("--ffprobe", default="ffprobe")
    parser.add_argument("--quick", action="store_true", help="Run a compact 6-case edit matrix instead of all 16 cases")
    parser.add_argument("--ablations", default="", help="Comma-separated ablation codes (e.g. A,B,C,D,E,F)")
    parser.add_argument("--output", type=Path, help="Write JSON report to this path")
    args = parser.parse_args()

    cli = args.cli.resolve()
    dev_cli = dev_cli_for(cli)
    native_cover, native_mov = resolve_live_pair(args.native.resolve())
    cases = (
        tuple(c for c in EDIT_MATRIX if c["name"] in ("styles_off", "neutral", "tone_+0.50", "tone_-0.50", "color_+0.50", "color_-0.50"))
        if args.quick
        else EDIT_MATRIX
    )

    with tempfile.TemporaryDirectory(prefix="xdremux-live-bench-") as tmp_str:
        tmp = Path(tmp_str)
        probe = compile_probe(tmp)
        if args.candidate:
            cand_cover, cand_mov = resolve_live_pair(args.candidate.resolve())
        else:
            stripped_dir = tmp / "stripped"
            strip_receipt = json.loads(run_cmd(dev_cli, "live-style-bench", "strip", args.native.resolve(), "-o", stripped_dir))
            env = dict(os.environ)
            if args.adapter:
                env["XDREMUX_APPLE_ADAPTER"] = str(args.adapter.resolve())
            cand_pvt = tmp / "candidate.pvt"
            run_cmd(cli, "convert", strip_receipt["still"], "--motion-format", "pvt", "--apple", "styles", "-o", cand_pvt, env=env)
            cand_cover, cand_mov = resolve_live_pair(cand_pvt)

        report: dict[str, Any] = {
            "native": {"cover": str(native_cover), "movie": str(native_mov)},
            "candidate": {"cover": str(cand_cover), "movie": str(cand_mov)},
            "paired": run_paired_comparison(probe, dev_cli, args.ffprobe, native_cover, native_mov, cand_cover, cand_mov, cases),
        }

        requested_ablations = [a.strip().upper() for a in args.ablations.split(",") if a.strip()]
        if requested_ablations:
            ablation_results: dict[str, Any] = {}
            ablation_cases = tuple(c for c in EDIT_MATRIX if c["name"] in ("neutral", "tone_+0.50", "tone_-0.50", "color_+0.50", "color_-0.50"))
            for code in requested_ablations:
                spliced_mov = tmp / f"ablation-{code}.mov"
                splice_receipt = json.loads(
                    run_cmd(
                        dev_cli, "live-style-bench", "splice",
                        "--native", native_mov, "--candidate", cand_mov,
                        "--ablation", code, "-o", spliced_mov,
                    )
                )
                ablation_results[code] = {
                    "splice": splice_receipt,
                    "comparison": run_paired_comparison(
                        probe, dev_cli, args.ffprobe, native_cover, native_mov, native_cover, spliced_mov, ablation_cases
                    ),
                }
            report["ablations"] = ablation_results

        serialized = json.dumps(report, indent=2)
        if args.output:
            args.output.write_text(serialized + "\n", encoding="utf-8")
        print(serialized)


if __name__ == "__main__":
    main()
