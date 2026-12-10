use std::io::Write;
use std::path::PathBuf;

use crate::i18n::Language;
use crate::CliOutcome;
use clap::Args;
use xdremux_engine::LivePhotoOutput;

#[derive(Debug, Args)]
pub(super) struct HdrLookArgs {
    /// HEIC/HEIF photos, Live Photo MOV companions, or directories.
    #[arg(required = true, value_name = "INPUT")]
    inputs: Vec<PathBuf>,
    /// Output directory. Defaults to a new HDR-Look folder beside the first input.
    #[arg(long, value_name = "DIR")]
    output_dir: Option<PathBuf>,
    /// Search subdirectories and skip symlinks, PVT packages, and generated outputs.
    #[arg(long)]
    recursive: bool,
    /// Remove local tone mapping using the original Photographic Styles data (default).
    #[arg(long, conflicts_with = "no_de_ltm")]
    de_ltm: bool,
    /// Preserve the source tone mapping.
    #[arg(long)]
    no_de_ltm: bool,
    /// Enable HDR upconversion (default). With De-LTM off, copy stills with a valid Gain Map.
    #[arg(long, conflicts_with = "no_hdr_upconvert")]
    hdr_upconvert: bool,
    /// Disable HDR upconversion. De-LTM must remain enabled.
    #[arg(long)]
    no_hdr_upconvert: bool,
    /// Output a Live Photo as a HEIC/MOV pair (default) or a PVT package.
    #[arg(long, default_value = "pair", value_name = "pair|pvt")]
    live_photo_output: LivePhotoOutput,
    /// Limit the De-LTM Gain Map long edge. Zero uses half the source long edge.
    #[arg(long, default_value_t = 0, value_name = "PIXELS")]
    max_edge: u32,
    /// List planned inputs and outputs without writing files or calling the native adapter.
    #[arg(long)]
    dry_run: bool,
    /// Emit results as JSON on stdout. No report files are saved.
    #[arg(long)]
    json: bool,
}

pub(super) fn run(
    language: Language,
    args: HdrLookArgs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let plan = match xdremux_runtime::plan_hdr_look_with_live_output(
        &args.inputs,
        args.output_dir.as_deref(),
        args.recursive,
        args.de_ltm || !args.no_de_ltm,
        args.hdr_upconvert || !args.no_hdr_upconvert,
        args.max_edge,
        args.live_photo_output,
    ) {
        Ok(plan) => plan,
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            return CliOutcome::Usage;
        }
    };
    if args.dry_run {
        let ok =
            serde_json::to_writer_pretty(&mut *stdout, &plan).is_ok() && writeln!(stdout).is_ok();
        return CliOutcome::from_success(ok);
    }
    #[cfg(not(target_os = "macos"))]
    let adapter: Option<PathBuf> = None;
    #[cfg(target_os = "macos")]
    let adapter = super::resolve_apple_adapter_executable().ok();
    let receipt = match xdremux_runtime::render_hdr_look(&plan, adapter.as_deref(), |index, row| {
        if !args.json {
            let status = match row.status {
                xdremux_runtime::HdrLookStatus::Success => language.text("done", "完成"),
                xdremux_runtime::HdrLookStatus::Failed => language.text("failed", "失败"),
            };
            let _ = write!(
                stderr,
                "[{}/{}] {status}: {}",
                index + 1,
                plan.items.len(),
                row.item.input.display()
            );
            if let Some(error) = &row.error {
                let _ = write!(stderr, " — {error}");
            }
            let _ = writeln!(stderr);
        }
    }) {
        Ok(receipt) => receipt,
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            return CliOutcome::Failure;
        }
    };
    let written = if args.json {
        serde_json::to_writer_pretty(&mut *stdout, &receipt)
            .map_err(std::io::Error::other)
            .and_then(|_| writeln!(stdout))
    } else {
        writeln!(
            stdout,
            "{}: {}\n{}: {}",
            language.text("Output directory", "输出目录"),
            receipt.output_dir.display(),
            language.text("Failed", "失败数量"),
            receipt.failures
        )
    };
    CliOutcome::from_success(receipt.failures == 0 && written.is_ok())
}

#[cfg(test)]
mod tests {
    #[test]
    fn dry_run_resolves_the_toggle_matrix_without_writes_or_native_calls() {
        let t = tempfile::tempdir().unwrap();
        let input = t.path().join("中文 source.HEIC");
        std::fs::write(&input, b"no decoding needed").unwrap();
        let output = t.path().join("new results");
        let base = [
            "hdr-look",
            input.to_str().unwrap(),
            "--output-dir",
            output.to_str().unwrap(),
            "--dry-run",
            "--json",
        ];
        for (switches, de_ltm, hdr_upconvert) in [
            (&[][..], true, true),
            (&["--de-ltm", "--hdr-upconvert"][..], true, true),
            (&["--de-ltm", "--no-hdr-upconvert"][..], true, false),
            (&["--no-de-ltm", "--hdr-upconvert"][..], false, true),
            (&["--no-de-ltm"][..], false, true),
        ] {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = crate::run_from(
                base.into_iter().chain(switches.iter().copied()),
                &mut out,
                &mut err,
            );
            assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
            let plan: serde_json::Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(plan["de_ltm"], de_ltm);
            assert_eq!(plan["hdr_upconvert"], hdr_upconvert);
            assert_eq!(plan["items"].as_array().unwrap().len(), 1);
            assert!(!output.exists());
        }
        for switches in [
            ["--no-de-ltm", "--no-hdr-upconvert"],
            ["--de-ltm", "--no-de-ltm"],
            ["--hdr-upconvert", "--no-hdr-upconvert"],
            ["--headroom", "8"],
        ] {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            assert_eq!(
                crate::run_from(base.into_iter().chain(switches), &mut out, &mut err),
                2
            );
            assert!(out.is_empty());
            assert!(!output.exists());
        }
    }

    #[test]
    fn dry_run_records_live_photo_pair_and_pvt_formats() {
        let t = tempfile::tempdir().unwrap();
        let input = t.path().join("capture.HEIC");
        std::fs::write(&input, b"still").unwrap();
        std::fs::write(input.with_extension("MOV"), b"video").unwrap();
        let output = t.path().join("out");
        for format in ["pair", "pvt"] {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = crate::run_from(
                [
                    "hdr-look",
                    input.to_str().unwrap(),
                    "--output-dir",
                    output.to_str().unwrap(),
                    "--dry-run",
                    "--live-photo-output",
                    format,
                    "--json",
                ],
                &mut out,
                &mut err,
            );
            assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
            let document: serde_json::Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(document["live_photo_output"], format);
            assert!(document["items"][0]["input_video"]
                .as_str()
                .unwrap()
                .ends_with("capture.MOV"));
            assert!(document["items"][0]["output"]
                .as_str()
                .unwrap()
                .ends_with(if format == "pvt" { ".pvt" } else { ".heic" }));
            assert!(!output.exists());
        }
    }
}
