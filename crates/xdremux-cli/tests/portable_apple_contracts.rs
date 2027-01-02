//! Cross-platform behavioral contracts offloaded from repeated real Apple Framework
//! invocations on macOS runners.
//!
//! Every portable invariant (HEIF graph, `hvc1` preservation, Key 1 identity SHA-256,
//! source-derived GTC & exposure metadata, Texture v3 plist assembly, plain-baseline
//! rejection, atomic failure non-clobber, OPPO Portrait Vision-forbidding & concurrent
//! determinism, Live Photo `pair`/`pvt` packaging, batch `-j` / `--resume` provenance
//! isolation, `hdr-look`-inside-`.pvt` rejection, and Mode A auxiliary track / zero-Key-1
//! MOV structure) is verified here purely in cross-platform Rust without Apple frameworks.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use serde_json::Value;
use xdremux_engine::{apple_live_texture_metadata, LivePhotoOutput, APPLE_STYLE_IDENTITY_SHA256};
use xdremux_motion_photo::{
    add_apple_live_style_tracks_with_options, auxiliary_hvc1_sample_entry,
    live_primary_video_timeline, AppleLiveStyleAuxTrack, AppleLiveStyleControls,
    AppleLiveStyleFrames, AppleLiveStyleMovieOptions, PERSON_MATTE_VIDEO_TAG, SKIN_MATTE_VIDEO_TAG,
    SKY_MATTE_VIDEO_TAG,
};
use xdremux_runtime::{
    inspect_heif_graph, inspect_live_style_movie, motion_photo_checkpoint_path, plan_batch_items,
    prepare_portable_live_styles, BatchPlanOptions,
};

const CLI: &str = env!("CARGO_BIN_EXE_xdremux");
const DEV_CLI: &str = env!("CARGO_BIN_EXE_xdremux-dev");

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn run_cmd(cmd: &mut Command) -> std::process::Output {
    cmd.stdin(Stdio::null()).output().expect("spawn subprocess")
}

/// Write a tiny cross-platform deterministic fake `xdremux-infer` helper.
/// When `with_person` is true, returns one person mask, face, skin, hair, and
/// instance mask; when false, returns empty people/faces so zero-person Texture
/// outputs are exercised without template fabrication.
fn write_fake_infer_helper(dir: &Path, name: &str, with_person: bool, fail: bool) -> PathBuf {
    let py_body = format!(
        r#"import hashlib, json, pathlib, sys

WITH_PERSON = {with_person}
SHOULD_FAIL = {fail}

def write_mask(stage, filename, value, w=16, h=16):
    p = pathlib.Path(stage) / filename
    raw = bytes([value] * (w * h))
    p.write_bytes(raw)
    return {{
        "path": str(p),
        "width": w,
        "height": h,
        "sha256": hashlib.sha256(raw).hexdigest(),
        "byte_len": len(raw),
    }}

for line in sys.stdin:
    if not line.strip():
        continue
    req = json.loads(line)
    if SHOULD_FAIL:
        sys.stderr.write("injected portable inference failure\n")
        sys.exit(73)
    op = req.get("operation")
    if op == "capabilities":
        resp = {{
            "schema_version": 1,
            "ok": True,
            "capabilities": {{
                "profile": "standard",
                "manifest_sha256": "0" * 64,
                "execution_provider": "CPUExecutionProvider",
                "onnxruntime_available": True,
                "available_roles": ["person", "sky", "skin", "hair", "faces"],
                "research_models_enabled": [],
            }},
        }}
    elif op == "infer-styles-and-texture":
        stage = req["staging_dir"]
        masks = {{
            "sky": write_mask(stage, "sky.l8", 64),
            "person": write_mask(stage, "person.l8", 220 if WITH_PERSON else 0),
            "skin": write_mask(stage, "skin.l8", 180 if WITH_PERSON else 0),
            "hair": write_mask(stage, "hair.l8", 140 if WITH_PERSON else 0),
        }}
        if WITH_PERSON:
            person_instances = {{"person-0": write_mask(stage, "inst-0.l8", 220)}}
            # 76 normalized landmarks distributed across a realistic face ROI.
            landmarks = [[0.35 + 0.30 * ((i % 10) / 9.0), 0.25 + 0.35 * ((i // 10) / 7.0)] for i in range(76)]
            faces = [{{
                "bbox_xywh": [0.30, 0.20, 0.40, 0.45],
                "confidence": 0.94,
                "pose_deg": [3.5, -6.0, 1.2],
                "landmarks_76": landmarks,
            }}]
        else:
            person_instances = {{}}
            faces = []
        resp = {{
            "schema_version": 1,
            "ok": True,
            "styles_and_texture": {{
                "manifest_sha256": "1" * 64,
                "execution_provider": "CPUExecutionProvider",
                "masks": masks,
                "person_instances": person_instances,
                "faces": faces,
                "hands": [],
                "scene_logits": None,
            }},
        }}
    else:
        resp = {{"schema_version": 1, "ok": False, "error": f"unexpected op: {{op}}"}}
    print(json.dumps(resp), flush=True)
"#,
        with_person = if with_person { "True" } else { "False" },
        fail = if fail { "True" } else { "False" },
    );

    let py_path = dir.join(format!("{name}.py"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::write(&py_path, format!("#!/usr/bin/env python3\n{py_body}")).unwrap();
        fs::set_permissions(&py_path, fs::Permissions::from_mode(0o755)).unwrap();
        py_path
    }
    #[cfg(windows)]
    {
        fs::write(&py_path, py_body).unwrap();
        let cmd_path = dir.join(format!("{name}.cmd"));
        fs::write(&cmd_path, format!("@python \"%~dp0{name}.py\" %*\r\n")).unwrap();
        cmd_path
    }
}

fn hvc1_sha256_counts(audit: &xdremux_runtime::HeifGraphAudit) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for item in &audit.items {
        if item.item_type.as_deref() == Some("hvc1") {
            if let Some(sha) = &item.payload_sha256 {
                *counts.entry(sha.clone()).or_insert(0) += 1;
            }
        }
    }
    counts
}

fn assert_styled_heif_contracts(styled_path: &Path, baseline_path: &Path, expect_people: bool) {
    let baseline = inspect_heif_graph(baseline_path).expect("audit plain baseline HEIF");
    assert!(baseline.style_metadata.is_none());
    assert!(baseline.texture_metadata.is_none());

    // Plain baseline must be rejected by --apple-styles validation.
    let plain_reject = run_cmd(Command::new(DEV_CLI).args([
        "validate",
        baseline_path.to_str().unwrap(),
        "--apple-styles",
        "--inference-backend",
        "portable",
        "--json",
    ]));
    assert!(
        !plain_reject.status.success(),
        "plain HDR baseline must fail --apple-styles validation"
    );

    // Styled output must pass both standard and portable --apple-styles validation.
    let styled_validate = run_cmd(Command::new(DEV_CLI).args([
        "validate",
        styled_path.to_str().unwrap(),
        "--apple-styles",
        "--inference-backend",
        "portable",
        "--json",
    ]));
    assert!(
        styled_validate.status.success(),
        "styled validation failed: {}",
        String::from_utf8_lossy(&styled_validate.stderr)
    );

    // Exercise xdremux-dev inspect-heif-graph JSON output directly as well.
    let cli_audit = run_cmd(Command::new(DEV_CLI).args([
        "inspect-heif-graph",
        styled_path.to_str().unwrap(),
        "--json",
    ]));
    assert!(
        cli_audit.status.success(),
        "inspect-heif-graph failed: {}",
        String::from_utf8_lossy(&cli_audit.stderr)
    );
    let audit_json: Value = serde_json::from_slice(&cli_audit.stdout).unwrap();
    assert_eq!(audit_json["schema_version"], 1);

    let graph = inspect_heif_graph(styled_path).expect("audit styled HEIF");
    assert!(graph
        .items
        .iter()
        .any(|i| i.item_type.as_deref() == Some("uri ")));
    assert!(graph
        .items
        .iter()
        .any(|i| i.item_type.as_deref() == Some("grid")));
    assert!(!graph.references.is_empty());

    // Primary and Gain Map hvc1 payloads from plain baseline must be preserved verbatim.
    let base_hvc1 = hvc1_sha256_counts(&baseline);
    let styled_hvc1 = hvc1_sha256_counts(&graph);
    assert!(!base_hvc1.is_empty());
    for (sha, count) in &base_hvc1 {
        assert!(
            styled_hvc1.get(sha).copied().unwrap_or(0) >= *count,
            "primary or Gain Map hvc1 payload {sha} changed after Styles/Texture assembly"
        );
    }

    // Standard Key 1 identity SHA-256 + source-derived non-identity GTC & exposure metadata.
    let style = graph
        .style_metadata
        .as_ref()
        .expect("styleMetadata present");
    assert_eq!(style.version, Some(15));
    assert_eq!(style.key1_bytes, 51840);
    assert_eq!(
        style.key1_sha256.as_deref(),
        Some(APPLE_STYLE_IDENTITY_SHA256)
    );
    assert_eq!(style.key3_bytes, 516);
    assert!(
        !style.key3_is_identity_gtc,
        "GTC must be source-derived, not identity"
    );
    assert!(
        style.baseline_exposure.is_some_and(|v| v > 0.0),
        "{style:?}"
    );
    assert!(style.base_gain.is_some_and(|v| v > 0.0), "{style:?}");
    assert!(style.gain_dict_gain.is_some_and(|v| v > 0.0), "{style:?}");

    // Texture v3 plist invariants (person-bearing vs zero-person).
    let texture = graph
        .texture_metadata
        .as_ref()
        .expect("texture_styles present");
    assert_eq!(texture.version, Some(3));
    assert_eq!(texture.preset.as_deref(), Some("Standard"));
    if expect_people {
        assert!(
            !texture.people.is_empty(),
            "expected person entries in Texture metadata"
        );
        let keys: BTreeSet<_> = texture
            .people
            .iter()
            .filter_map(|p| p.instance_mask_reference_key.as_ref())
            .collect();
        assert_eq!(
            keys.len(),
            texture.people.len(),
            "instanceMaskReferenceKey must be unique"
        );
        for person in &texture.people {
            assert!(
                person.mattify_non_empty,
                "Mattify group must be non-empty: {person:?}"
            );
            for angle in [person.face_pitch, person.face_yaw, person.face_roll] {
                assert!(
                    angle.is_some_and(|a| a.abs() <= 360.0),
                    "bad face angle: {person:?}"
                );
            }
        }
        assert!(
            graph
                .aux_types
                .iter()
                .any(|aux| aux.ends_with(":semanticpersoninstances")),
            "person-bearing Texture HEIF must include semanticpersoninstances auxC"
        );
    } else {
        assert!(
            texture.people.is_empty(),
            "zero-person fixture must not fabricate template people: {texture:?}"
        );
    }
}

#[test]
fn still_styles_and_texture_portable_graph_policy_concurrency_and_atomic_failure() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    fs::create_dir(&models_dir).unwrap();
    let person_helper = write_fake_infer_helper(dir.path(), "infer-person", true, false);
    let empty_helper = write_fake_infer_helper(dir.path(), "infer-empty", false, false);
    let failing_helper = write_fake_infer_helper(dir.path(), "infer-fail", true, true);
    let absent_adapter = dir.path().join("no-apple-adapter");

    let person_fixture =
        repo_root().join("fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-02.heic");
    let non_person_fixture = repo_root().join("fixtures/proxdr/oppo/find-x7-ultra/lhdr-v2-01.heic");

    // 1. Produce plain baselines and concurrent styled outputs across two threads (matching -j 2).
    let person_base = dir.path().join("person-base.heic");
    let non_person_base = dir.path().join("non-person-base.heic");
    let person_styled_a = dir.path().join("person-styled-a.heic");
    let person_styled_b = dir.path().join("person-styled-b.heic");
    let non_person_styled = dir.path().join("non-person-styled.heic");

    for (src, dst) in [
        (&person_fixture, &person_base),
        (&non_person_fixture, &non_person_base),
    ] {
        let out = run_cmd(Command::new(CLI).args([
            "convert",
            src.to_str().unwrap(),
            "-o",
            dst.to_str().unwrap(),
        ]));
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let convert_styled = |src: &Path, dst: &Path, helper: &Path| {
        let out = run_cmd(
            Command::new(CLI)
                .env("XDREMUX_INFER", helper)
                .env("XDREMUX_APPLE_ADAPTER", &absent_adapter)
                .args([
                    "convert",
                    src.to_str().unwrap(),
                    "-o",
                    dst.to_str().unwrap(),
                    "--apple",
                    "styles",
                    "--inference-backend",
                    "portable",
                    "--models-dir",
                    models_dir.to_str().unwrap(),
                ]),
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    thread::scope(|scope| {
        let t1 = scope.spawn(|| convert_styled(&person_fixture, &person_styled_a, &person_helper));
        let t2 = scope.spawn(|| convert_styled(&person_fixture, &person_styled_b, &person_helper));
        let t3 =
            scope.spawn(|| convert_styled(&non_person_fixture, &non_person_styled, &empty_helper));
        t1.join().unwrap();
        t2.join().unwrap();
        t3.join().unwrap();
    });

    assert_styled_heif_contracts(&person_styled_a, &person_base, true);
    assert_styled_heif_contracts(&person_styled_b, &person_base, true);
    assert_styled_heif_contracts(&non_person_styled, &non_person_base, false);

    // 2. Atomic failure must preserve an existing published output untouched.
    let sentinel = dir.path().join("existing-published.heic");
    let sentinel_bytes = b"previous published output must survive inference failure";
    fs::write(&sentinel, sentinel_bytes).unwrap();
    let failed = run_cmd(
        Command::new(CLI)
            .env("XDREMUX_INFER", &failing_helper)
            .env("XDREMUX_APPLE_ADAPTER", &absent_adapter)
            .args([
                "convert",
                person_fixture.to_str().unwrap(),
                "-o",
                sentinel.to_str().unwrap(),
                "--apple",
                "styles",
                "--inference-backend",
                "portable",
                "--models-dir",
                models_dir.to_str().unwrap(),
            ]),
    );
    assert!(
        !failed.status.success(),
        "failing helper must fail conversion"
    );
    assert_eq!(fs::read(&sentinel).unwrap(), sentinel_bytes);
}

#[test]
fn oppo_portrait_portable_concurrency_no_vision_and_atomic_failure() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("must-never-be-invoked");
    let fixtures = [
        (
            repo_root().join("fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-01.heic"),
            false,
        ),
        (
            repo_root().join("fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-02.heic"),
            true,
        ),
    ];

    let convert_one = |src: &Path, dst: &Path| {
        let out = run_cmd(
            Command::new(CLI)
                .env("XDREMUX_APPLE_ADAPTER", &absent)
                .env("XDREMUX_INFER", &absent)
                .args([
                    "convert",
                    src.to_str().unwrap(),
                    "-o",
                    dst.to_str().unwrap(),
                    "--apple",
                    "portrait-oppo",
                    "--inference-backend",
                    "portable",
                    "--models-dir",
                    absent.to_str().unwrap(),
                ]),
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // Single serial conversions vs concurrent conversions must produce identical auxiliary facts.
    let mut serial_outputs = Vec::new();
    for (idx, (src, has_mattes)) in fixtures.iter().enumerate() {
        let dst = dir.path().join(format!("serial-{idx}.heic"));
        convert_one(src, &dst);
        let bytes = fs::read(&dst).unwrap();
        let facts =
            xdremux_heif::validate_portable_oppo_portrait_heif(&bytes, *has_mattes, *has_mattes)
                .expect("valid portable OPPO portrait HEIF");
        assert!(facts.has_focus_xmp && facts.has_hdr_gain_map);
        serial_outputs.push(dst);
    }

    let parallel_0 = dir.path().join("parallel-0.heic");
    let parallel_1 = dir.path().join("parallel-1.heic");
    thread::scope(|scope| {
        let a = scope.spawn(|| convert_one(&fixtures[0].0, &parallel_0));
        let b = scope.spawn(|| convert_one(&fixtures[1].0, &parallel_1));
        a.join().unwrap();
        b.join().unwrap();
    });

    for ((dst, has_mattes), serial) in [(&parallel_0, false), (&parallel_1, true)]
        .into_iter()
        .zip(&serial_outputs)
    {
        let bytes = fs::read(dst).unwrap();
        let facts =
            xdremux_heif::validate_portable_oppo_portrait_heif(&bytes, has_mattes, has_mattes)
                .expect("parallel OPPO portrait valid");
        assert!(facts.has_focus_xmp && facts.has_hdr_gain_map);
        let validate = run_cmd(Command::new(DEV_CLI).args(["validate", dst.to_str().unwrap()]));
        assert!(validate.status.success());
        assert_eq!(bytes.len(), fs::metadata(serial).unwrap().len() as usize);
    }

    // Unsupported non-portrait source must fail preflight without clobbering existing output.
    let sentinel = dir.path().join("preserved-portrait.heic");
    let sentinel_bytes = b"existing output must survive failed preflight";
    fs::write(&sentinel, sentinel_bytes).unwrap();
    let unsupported = repo_root().join("fixtures/proxdr/oppo/find-x9-ultra/uhdr-hr-01.heic");
    let failed = run_cmd(
        Command::new(CLI)
            .env("XDREMUX_APPLE_ADAPTER", &absent)
            .env("XDREMUX_INFER", &absent)
            .args([
                "convert",
                unsupported.to_str().unwrap(),
                "-o",
                sentinel.to_str().unwrap(),
                "--apple",
                "portrait-oppo",
                "--inference-backend",
                "portable",
                "--models-dir",
                absent.to_str().unwrap(),
            ]),
    );
    assert!(!failed.status.success());
    assert_eq!(fs::read(&sentinel).unwrap(), sentinel_bytes);
}

#[test]
fn live_photo_pair_pvt_batch_resume_provenance_isolation_hdr_look_and_mode_a_tracks() {
    let dir = tempfile::tempdir().unwrap();
    let fixture =
        repo_root().join("fixtures/motion-photo/oppo/coloros16-dualstream-ultrahdr-01.jpg");

    // 1. Plain batch conversion + --resume reuse + plain-vs-styled provenance isolation.
    // Atomic exclusive `.pvt` directory publication is Linux/macOS-only (matching `live_photo_pvt.rs`).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let formats = [
        ("pair", LivePhotoOutput::Pair),
        ("pvt", LivePhotoOutput::Pvt),
    ];
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let formats = [("pair", LivePhotoOutput::Pair)];
    for (fmt, live_output) in formats {
        let out_dir = dir.path().join(format!("batch-{fmt}"));
        fs::create_dir(&out_dir).unwrap();

        let first = run_cmd(Command::new(CLI).args([
            "convert",
            fixture.to_str().unwrap(),
            "-o",
            out_dir.to_str().unwrap(),
            "--motion-format",
            fmt,
            "-j",
            "2",
            "--json",
        ]));
        assert!(
            first.status.success(),
            "convert ({fmt}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&first.stdout),
            String::from_utf8_lossy(&first.stderr)
        );
        let first_json: Value = serde_json::from_slice(&first.stdout).unwrap();
        assert_eq!(first_json["successes"][0]["status"], "converted");
        let plain_output =
            PathBuf::from(first_json["successes"][0]["outputs"][0].as_str().unwrap());

        let validate = run_cmd(Command::new(DEV_CLI).args([
            "validate",
            "--json",
            plain_output.to_str().unwrap(),
        ]));
        assert!(validate.status.success());
        let val_json: Value = serde_json::from_slice(&validate.stdout).unwrap();
        assert_eq!(val_json["valid"], true);
        assert_eq!(val_json["kind"], "live-photo");

        // Same plain request with --resume must reuse the validated output.
        let resumed = run_cmd(Command::new(CLI).args([
            "convert",
            fixture.to_str().unwrap(),
            "-o",
            out_dir.to_str().unwrap(),
            "--motion-format",
            fmt,
            "--resume",
            "--json",
        ]));
        assert!(
            resumed.status.success(),
            "resume ({fmt}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&resumed.stdout),
            String::from_utf8_lossy(&resumed.stderr)
        );
        let resumed_json: Value = serde_json::from_slice(&resumed.stdout).unwrap();
        assert_eq!(resumed_json["successes"][0]["status"], "skipped-existing");
        assert_eq!(
            fs::canonicalize(resumed_json["successes"][0]["outputs"][0].as_str().unwrap()).unwrap(),
            fs::canonicalize(&plain_output).unwrap()
        );

        // Plain provenance must NEVER authorize a photographic_styles: true --resume plan.
        let checkpoint = motion_photo_checkpoint_path(Some(&out_dir), None);
        let styled_plan = plan_batch_items(
            std::slice::from_ref(&fixture),
            &BatchPlanOptions {
                output_dir: Some(out_dir.clone()),
                checkpoint_path: checkpoint,
                reuse_existing: true,
                categorize_output: false,
                cinematic_output: false,
                photographic_styles: true,
                live_photo_output: live_output,
                motion_target: None,
                motion_video_compatibility: xdremux_engine::MotionVideoCompatibility::Preserve,
                target: None,
            },
        )
        .expect("styled resume plan must allocate a fresh path");
        assert_eq!(styled_plan.len(), 1);
        assert_ne!(
            fs::canonicalize(&styled_plan[0].output)
                .unwrap_or_else(|_| styled_plan[0].output.clone()),
            fs::canonicalize(&plain_output).unwrap(),
            "plain Live Photo provenance must not authorize a styled batch --resume for {fmt}"
        );

        // hdr-look must reject output paths inside an existing .pvt bundle without damaging it.
        if fmt == "pvt" {
            let cover = plain_output.join(format!(
                "{}.heic",
                plain_output.file_stem().unwrap().to_str().unwrap()
            ));
            let child = plain_output.join("unwanted");
            let rejected = run_cmd(Command::new(CLI).args([
                "hdr-look",
                cover.to_str().unwrap(),
                "-o",
                child.to_str().unwrap(),
            ]));
            assert!(
                !rejected.status.success(),
                "hdr-look must reject output inside .pvt"
            );
            assert!(!child.exists(), "hdr-look created directory inside .pvt");
            let after = run_cmd(Command::new(DEV_CLI).args([
                "validate",
                "--json",
                plain_output.to_str().unwrap(),
            ]));
            assert!(after.status.success());
        }
    }

    // 2. Mode A Live Photo MOV auxiliary track & zero-Key-1 contract on the real 89-frame HLG MOV.
    let mov_path = dir
        .path()
        .join("batch-pair/coloros16-dualstream-ultrahdr-01.xdremux.mov");
    let mov_bytes = fs::read(&mov_path).unwrap();
    let timeline = live_primary_video_timeline(&mov_bytes).expect("parse real 89-frame HLG MOV");
    let frame_count = timeline.boundaries.len() - 1;
    assert_eq!(
        frame_count, 89,
        "expected 89 frames in ColorOS 16 HLG fixture"
    );

    // Feed deterministic 4x4 RGB48LE observations for all 89 frames into prepare_portable_live_styles.
    let pts = &timeline.boundaries[..frame_count];
    let mut rgb48 = Vec::with_capacity(frame_count * 4 * 4 * 6);
    for frame_idx in 0..frame_count {
        let base: u16 = 16000 + (frame_idx as u16) * 200;
        for px in 0..16_u16 {
            let r = base.saturating_add(px * 300);
            let g = base.saturating_add(px * 200);
            let b = base.saturating_add(px * 100);
            rgb48.extend_from_slice(&r.to_le_bytes());
            rgb48.extend_from_slice(&g.to_le_bytes());
            rgb48.extend_from_slice(&b.to_le_bytes());
        }
    }
    let guides = prepare_portable_live_styles(&mov_bytes, pts, 4, 4, &rgb48)
        .expect("compute 89-frame Mode A style guides");
    assert_eq!(guides.frames.len(), 89);

    let dummy_hvcc = vec![
        1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 2, 0, 0, 0, 0,
    ];
    let aux_entry = auxiliary_hvc1_sample_entry(64, 48, &dummy_hvcc, None, None).unwrap();
    let aux_samples: Vec<Vec<u8>> = (0..frame_count)
        .map(|i| vec![0, 0, 0, 2, 0x26, (i as u8).wrapping_add(1)])
        .collect();
    let style_properties: Vec<Vec<u8>> = guides.frames.iter().map(|f| f.metadata.clone()).collect();
    let neutral_texture = apple_live_texture_metadata().unwrap();
    let make_aux = |tag: &'static str| AppleLiveStyleAuxTrack {
        tag,
        width: 64,
        height: 48,
        sample_entry: &aux_entry,
        boundaries: &guides.timing.boundaries,
        samples: &aux_samples,
    };
    let extra_tracks = [
        make_aux(PERSON_MATTE_VIDEO_TAG),
        make_aux(SKIN_MATTE_VIDEO_TAG),
        make_aux(SKY_MATTE_VIDEO_TAG),
    ];
    let options = AppleLiveStyleMovieOptions {
        frames: AppleLiveStyleFrames {
            track_id: guides.timing.track_id,
            timescale: guides.timing.timescale,
            boundaries: &guides.timing.boundaries,
            width: 64,
            height: 48,
            hvcc: &dummy_hvcc,
            thumbnail_samples: &aux_samples,
            style_properties: &style_properties,
            texture_properties: &neutral_texture,
            aac: &timeline.aac,
        },
        per_frame_texture_properties: &[],
        extra_auxiliary_tracks: &extra_tracks,
        controls: AppleLiveStyleControls::default(),
    };
    let styled_mov = add_apple_live_style_tracks_with_options(&mov_bytes, &options)
        .expect("assemble 89-frame Mode A styled MOV");
    let styled_mov_path = dir.path().join("mode-a-styled.mov");
    fs::write(&styled_mov_path, &styled_mov).unwrap();

    let report = inspect_live_style_movie(&styled_mov_path).expect("inspect Mode A styled MOV");
    let expected_tags: BTreeSet<&str> = ["smart-style-linear-thumbnail", "person", "skin", "sky"]
        .into_iter()
        .collect();
    let actual_tags: BTreeSet<&str> = report
        .aux_tracks
        .iter()
        .map(|t| t.tag.rsplit('.').next().unwrap_or(&t.tag))
        .collect();
    assert_eq!(actual_tags, expected_tags);
    assert!(report
        .aux_tracks
        .iter()
        .all(|t| t.sample_count == 89 && t.vmap_target == Some(report.primary_track_id)));
    assert_eq!(report.smartstyle_frame_count, 89);
    assert_eq!(report.texture_frame_count, 89);
    assert!(
        report.key1_byte_lengths.is_empty(),
        "Mode A must not carry reverse Key 1"
    );
    assert!(
        report
            .smartstyle_key_sets
            .keys()
            .all(|keys| !keys.split_whitespace().any(|k| k == "1")),
        "Mode A smartstyle metadata must not contain key 1: {:?}",
        report.smartstyle_key_sets
    );
    assert!(
        report.distinct_key3_count > 1,
        "frame-derived Key 3 tone curve must vary over the 89-frame clip"
    );
}
