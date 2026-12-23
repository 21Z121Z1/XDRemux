#!/usr/bin/env python3
"""Exercise the OPPO Live Photo Styles conversion in the macOS Photos renderer."""

import argparse
import json
import os
import statistics
import subprocess
import sys
import tempfile
import time
from fractions import Fraction
from math import sqrt
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
FIXTURE = ROOT / "fixtures/motion-photo/oppo/coloros16-dualstream-ultrahdr-01.jpg"


def run(*args, env=None):
    started = time.monotonic()
    try:
        process = subprocess.run(args, text=True, capture_output=True, env=env, timeout=180)
    except subprocess.TimeoutExpired as error:
        stderr = error.stderr or ""
        if isinstance(stderr, bytes):
            stderr = stderr.decode(errors="replace")
        raise RuntimeError(f"{error}\n{stderr[-16000:]}") from None
    if process.returncode:
        raise RuntimeError(f"{Path(args[0]).name} returned {process.returncode}\n{process.stderr}")
    if env and env.get("XDREMUX_TRACE_LIVE_STYLES") == "1" and args[1] == "convert":
        for line in process.stderr.splitlines():
            if line.startswith("live-styles +"):
                print(line, file=sys.stderr, flush=True)
        target = Path(args[args.index("-o") + 1]).name
        print(f"live-styles {target} total {time.monotonic() - started:.3f}s", file=sys.stderr, flush=True)
    return process.stdout


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def probe_movie(ffprobe, path, *options):
    return json.loads(run(
        ffprobe, "-v", "error", *options, "-show_packets", "-show_streams",
        "-show_entries",
        "stream=index,codec_name,codec_type,codec_tag_string,profile,color_transfer,color_primaries,time_base"
        ":packet=stream_index,pts,dts,duration,data_hash",
        "-show_data_hash", "sha256", "-of", "json", path,
    ))


def track_packets(movie, track):
    index = track["index"]
    return [packet for packet in movie["packets"] if packet["stream_index"] == index]


def pts(movie, track):
    scale = Fraction(track["time_base"])
    return sorted(packet["pts"] * scale for packet in track_packets(movie, track))


def compressed_packets(movie, track):
    scale = Fraction(track["time_base"])
    return [
        (p["pts"] * scale, p["dts"] * scale, p["duration"] * scale, p["data_hash"])
        for p in track_packets(movie, track)
    ]


def main_track(movie, kind):
    return next(track for track in movie["streams"] if track["codec_type"] == kind)


def hlg(track):
    return (track["codec_name"], track["profile"], track["color_transfer"], track["color_primaries"]) == (
        "hevc", "Main 10", "arib-std-b67", "bt2020",
    )


def rmse(first, second, plane):
    differences = []
    for a, b in zip(first, second, strict=True):
        if plane in a:
            differences.extend(x - y for x, y in zip(a[plane], b[plane], strict=True))
    return sqrt(statistics.mean(delta * delta for delta in differences))


def preview_full(probe, cover, movie, timeline, tone=0.0, color=0.0, enabled=True, texture="-"):
    result = json.loads(run(probe, cover, movie, str(tone), str(color), str(int(enabled)), texture))
    require(result["photographicStyles"] and result["textureStyles"], "Photos did not admit both Styles resources")
    require(result["compositor"] == "NUVideoPlaybackCompositorHDR", "Photos did not select the HDR compositor")
    frames = result["frames"]
    if timeline is not None:
        require([Fraction(*frame["pts"]) for frame in frames] == timeline, "preview PTS differ from the source video")
    require(all((f["transfer"], f["primaries"]) == ("ITU_R_2100_HLG", "ITU_R_2020") for f in frames),
            "a rendered preview frame lost HLG or BT.2020")
    return result


def preview(probe, cover, movie, timeline, tone=0.0, color=0.0, enabled=True, texture="-"):
    return preview_full(probe, cover, movie, timeline, tone=tone, color=color, enabled=enabled, texture=texture)["frames"]


def check_controls(result, *, bypassed, cast, tone, color, intensity):
    controls = result["movieStyleControls"]
    for key, expected in dict(bypassed=bypassed, cast=cast, tone=tone, color=color, intensity=intensity).items():
        require(key in controls and abs(controls[key] - expected) < 1e-6,
                f"saved {key} differs from {expected}: {controls}")
    return controls


def inspect_tracks(dev_cli, movie, env, *, active):
    report = json.loads(run(dev_cli, "live-style-bench", "inspect", movie, env=env))
    expected = {"smart-style-linear-thumbnail", "person", "skin", "sky"}
    if active:
        expected.add("smart-style-delta-map")
    tracks = report["aux_tracks"]
    require(len(tracks) == len(expected) and {t["tag"].rsplit(".", 1)[-1] for t in tracks} == expected,
            f"unexpected Styles auxiliary tracks: {tracks}")
    require(all(t["sample_count"] == 89 and t["vmap_target"] == report["primary_track_id"] for t in tracks),
            f"incomplete or unpaired Styles auxiliary tracks: {tracks}")
    require(report["smartstyle_frame_count"] == report["texture_frame_count"] == 89,
            "Style and Texture metadata must cover all 89 frames")
    require(report["key1_byte_lengths"] == ([1152] if active else []), "unexpected reverse coefficient size")
    require(all(("1" in keys.split()) == active for keys in report["smartstyle_key_sets"]),
            "unexpected reverse coefficient presence")
    return report


def compile_probe(temp):
    probe = temp / "live-style-headless"
    run(
        "xcrun", "clang", "-O2", "-fobjc-arc", "-Wno-deprecated-declarations",
        Path(__file__).with_name("live_style_headless.m"), "-o", probe, "-lz",
        "-framework", "Foundation", "-framework", "AVFoundation", "-framework", "CoreGraphics",
        "-framework", "CoreMedia", "-framework", "CoreVideo", "-framework", "ImageIO",
    )
    return probe


def dev_cli_for(cli):
    candidate = Path(cli).with_name("xdremux-dev")
    return candidate if candidate.is_file() else Path(cli)


def convert(options, temp, env, name, fmt, styled, extra_flags=()):
    extension = ".pvt" if fmt == "pvt" else ".heic"
    output = temp / (name + extension)
    flags = (["--apple", "styles"] if styled else []) + list(extra_flags)
    run(options.cli, "convert", FIXTURE, "--motion-format", fmt, "-o", output, *flags, env=env)
    cover = output / (name + ".heic") if extension == ".pvt" else output
    report = json.loads(run(dev_cli_for(options.cli), "validate", "--json", cover, env=env))
    require(report["valid"] and report["kind"] == "live-photo", f"{fmt} did not validate as a Live Photo")
    if styled:
        native = json.loads(run(dev_cli_for(options.cli), "validate", "--json", "--apple-styles",
                                "--inference-backend", "apple", cover, env=env))
        require(native["valid"] and native["evidence_class"] == "native-framework",
                f"{fmt} cover did not pass native Styles readback")
    return cover, cover.with_suffix(".mov")


def batch_styled(options, temp, env, fmt):
    dev_cli = dev_cli_for(options.cli)
    args = (options.cli, "convert", FIXTURE, "-o", temp / f"batch-{fmt}",
            "--motion-format", fmt, "--json")
    plain = json.loads(run(*args, env=env))["successes"][0]
    styled = json.loads(run(*args, "--apple", "styles", "--resume", env=env))["successes"][0]
    plain_paths = [Path(path).resolve(strict=True) for path in plain["outputs"]]
    styled_paths = [Path(path).resolve(strict=True) for path in styled["outputs"]]
    require(styled["status"] == "converted" and styled_paths != plain_paths,
            "plain Live Photo provenance authorized a batch Styles request")
    resumed = json.loads(run(*args, "--apple", "styles", "--resume", env=env))["successes"][0]
    resumed_paths = [Path(path).resolve(strict=True) for path in resumed["outputs"]]
    require(resumed["status"] == "skipped-existing" and resumed_paths == styled_paths,
            "batch Styles resume did not reuse its own validated output")

    output = Path(styled["outputs"][0])
    cover = output / (output.stem + ".heic") if fmt == "pvt" else output
    report = json.loads(run(dev_cli, "validate", "--json", output, env=env))
    require(report["valid"] and report["kind"] == "live-photo", "batch returned invalid Styles output")
    if fmt == "pvt":
        child = output / "unwanted"
        rejected = subprocess.run([options.cli, "hdr-look", cover, "-o", child],
                                  env=env, capture_output=True, timeout=30)
        require(rejected.returncode != 0 and not child.exists(),
                "HDR Look allowed an output directory inside an existing PVT")
        after = json.loads(run(dev_cli, "validate", "--json", output, env=env))
        require(after["valid"], "HDR Look changed the existing package")
    return cover, cover.with_suffix(".mov")


def check(options, temp):
    import shutil

    probe = compile_probe(temp)
    runtime_tags = json.loads(run(probe, "--probe-runtime-tags")) if options.probe_runtime_tags else None
    env = dict(os.environ, XDREMUX_APPLE_ADAPTER=str(options.adapter))
    _, unstyled_path = convert(options, temp, env, "base", "pair", False)
    cover, movie_path = convert(options, temp, env, "styled", "pvt", True)
    _, pair_path = convert(options, temp, env, "pair", "pair", True)
    batch_results = [batch_styled(options, temp, env, fmt) for fmt in ("pair", "pvt")]

    have_ffprobe = shutil.which(options.ffprobe) is not None
    dev_cli = dev_cli_for(options.cli)
    inspect_report = inspect_tracks(dev_cli, movie_path, env, active=False)

    if have_ffprobe:
        base = probe_movie(options.ffprobe, unstyled_path)
        movie = probe_movie(options.ffprobe, movie_path)
        pair = probe_movie(options.ffprobe, pair_path)
        video = main_track(movie, "video")
        timeline = pts(movie, video)
        require(hlg(video) and len(timeline) == 89, "converted primary video lost HLG or frames")
        for result in (movie, pair, *(probe_movie(options.ffprobe, path) for _, path in batch_results)):
            for kind in ("video", "audio"):
                require(
                    compressed_packets(result, main_track(result, kind)) == compressed_packets(base, main_track(base, kind)),
                    f"{kind} bytes or timestamps changed when generating Styles",
                )
            aligned_tracks = [track for track in result["streams"] if pts(result, track) == timeline]
            codec_tags = [track["codec_tag_string"] for track in aligned_tracks]
            require(codec_tags.count("hvc1") >= 2 and codec_tags.count("mebx") == 2,
                    f"Linear Thumbnail, matte, and Style tracks must cover every presentation timestamp (got {codec_tags})")
            hvc1_tracks = [t for t in aligned_tracks if t["codec_tag_string"] == "hvc1"]
            mebx_tracks = [t for t in aligned_tracks if t["codec_tag_string"] == "mebx"]
            for reference in (hvc1_tracks[1], mebx_tracks[0]):
                require(len({p["data_hash"] for p in track_packets(result, reference)}) > 1,
                        "the frame-derived thumbnail or tone curve did not vary over the clip")
    else:
        timeline = None

    tone_up_full = preview_full(probe, cover, movie_path, timeline, tone=0.25)
    saved_controls = check_controls(tone_up_full, bypassed=1, cast=1, tone=0, color=0, intensity=1)
    tone_up = tone_up_full["frames"]
    if timeline is None:
        timeline = [Fraction(*frame["pts"]) for frame in tone_up]
        require(len(timeline) == 89, f"expected 89 Live Photo frames, got {len(timeline)}")

    def render(**settings):
        return preview(probe, cover, movie_path, timeline, **settings)

    tone_down = render(tone=-0.25)
    color_up, color_down = render(color=0.35), render(color=-0.35)
    tone_rmse = rmse(tone_up, tone_down, "y")
    color_rmse = rmse(color_up, color_down, "uv")
    require(tone_rmse > 2 and color_rmse > 2, "Tone or Color did not affect the rendered video")
    # The dark mountain region is nearly static in this fixture. A 15 Hz
    # alternation in a 30 Hz clip reappears as a large odd/even difference.
    shadows = [frame["shadow"] for frame in tone_up[:72]]
    parity_delta = abs(statistics.mean(shadows[::2]) - statistics.mean(shadows[1::2]))
    require(parity_delta < 1, "the fixture shows alternating shadow brightness with Styles enabled")

    if options.require_semantic_candidates:
        cand = tone_up_full.get("semanticStyleCandidates", {})
        require(cand.get("windowsWithCandidates", 0) > 0,
                f"expected active PISemanticStyleLearnNode candidates, got {cand}")

    off, neutral = render(enabled=False), render()
    glowy = render(enabled=False, texture="Glowy")
    preview(probe, pair_path.with_suffix(".heic"), pair_path, timeline, tone=0.25)
    for batch_cover, batch_movie in batch_results:
        preview(probe, batch_cover, batch_movie, timeline, tone=0.25)
    export = temp / "edited.mov"
    run(probe, cover, movie_path, "0.25", "0.1", "1", "-", export)
    require(export.is_file() and export.stat().st_size > 0, "Photos export did not write edited.mov")
    exported_aac_packets = None
    if have_ffprobe:
        saved = probe_movie(options.ffprobe, export)
        saved_video = main_track(saved, "video")
        require(hlg(saved_video) and pts(saved, saved_video) == timeline, "Photos export lost HLG or video timestamps")
        # The edit list can trim visible audio. Compare its stored compressed
        # samples before applying that edit list.
        raw_audio = ("-ignore_editlist", "1", "-select_streams", "a:0")
        raw_original = probe_movie(options.ffprobe, movie_path, *raw_audio)
        raw_export = probe_movie(options.ffprobe, export, *raw_audio)
        require([p["data_hash"] for p in raw_export["packets"]] == [p["data_hash"] for p in raw_original["packets"]],
                "Photos export did not pass through the original AAC packets")
        exported_aac_packets = len(raw_export["packets"])

    summary = {
        "frames": len(timeline), "exportedAACPackets": exported_aac_packets,
        "movieStyleControls": saved_controls,
        "ffprobeUsed": have_ffprobe,
        "toneLumaRMSE": tone_rmse, "colorChromaRMSE": color_rmse,
        "shadowOddEvenDifference": parity_delta,
        "maxLumaCodeOff": statistics.median(f["max"] for f in off),
        "maxLumaCodeNeutral": statistics.median(f["max"] for f in neutral),
        "fractionAbove721Off": statistics.median(f["above721"] for f in off),
        "fractionAbove721Neutral": statistics.median(f["above721"] for f in neutral),
        "glowyOnlyLumaRMSE": rmse(glowy, off, "y"), "glowyOnlyChromaRMSE": rmse(glowy, off, "uv"),
        "auxiliaryTracks": tone_up_full.get("auxiliaryTracks", []),
        "inspectedAuxTracks": inspect_report.get("aux_tracks", []),
        "semanticStyleCandidates": tone_up_full.get("semanticStyleCandidates", {}),
    }
    if options.check_mode_b:
        mode_b_cover, mode_b_movie = convert(
            options, temp, env, "styled-mode-b", "pvt", True,
            extra_flags=("--apply-style", "amber", "--style-tone", "-0.25", "--style-color", "0.25", "--style-intensity", "0.85"),
        )
        mode_b_inspect = inspect_tracks(dev_cli, mode_b_movie, env, active=True)
        aux_tags = [t["tag"] for t in mode_b_inspect.get("aux_tracks", [])]
        require(any("delta-map" in tag for tag in aux_tags),
                f"Mode B MOV missing StyleDeltaMap auxiliary track: {aux_tags}")
        if have_ffprobe:
            active = probe_movie(options.ffprobe, mode_b_movie)
            primary = main_track(active, "video")
            require(hlg(primary) and pts(active, primary) == timeline,
                    "active Styles changed Main10 HLG signaling or presentation times")
            require(compressed_packets(active, main_track(active, "audio")) ==
                    compressed_packets(base, main_track(base, "audio")),
                    "active Styles changed the AAC packets")
            require([p["data_hash"] for p in track_packets(active, primary)] !=
                    [p["data_hash"] for p in track_packets(base, main_track(base, "video"))],
                    "active Styles did not replace the primary video")
        mode_b_off = preview_full(probe, mode_b_cover, mode_b_movie, timeline, enabled=False)
        mode_b_on = preview_full(probe, mode_b_cover, mode_b_movie, timeline, tone=0.25, enabled=True)
        on_off = rmse(mode_b_on["frames"], mode_b_off["frames"], "y")
        require(on_off > 0, "Mode B preview did not respond to enabling Styles and applying Tone")
        summary["modeB"] = {
            "movieStyleControls": check_controls(
                mode_b_on, bypassed=0, cast=2, tone=-0.25, color=0.25, intensity=0.85,
            ),
            "auxTracks": aux_tags,
            "offFrames": len(mode_b_off["frames"]),
            "onOffLumaRMSE": on_off,
            "semanticStyleCandidates": mode_b_on.get("semanticStyleCandidates", {}),
        }
    if runtime_tags is not None:
        summary["runtimeTags"] = runtime_tags
    print(json.dumps(summary, indent=2))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", required=True, type=Path)
    parser.add_argument("--adapter", required=True, type=Path)
    parser.add_argument("--ffprobe", default="ffprobe")
    parser.add_argument("--probe-runtime-tags", action="store_true")
    parser.add_argument("--require-semantic-candidates", action="store_true")
    parser.add_argument("--check-mode-b", action="store_true")
    options = parser.parse_args()
    options.cli = options.cli.resolve()
    options.adapter = options.adapter.resolve()
    with tempfile.TemporaryDirectory(prefix="xdremux-live-style-check-") as directory:
        check(options, Path(directory))


if __name__ == "__main__":
    main()
