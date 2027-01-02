use std::io::Write;
use std::path::PathBuf;

use clap::Args;
use xdremux_runtime::inspect_heif_graph;

use crate::CliOutcome;

#[derive(Debug, Args)]
pub(crate) struct InspectHeifGraphArgs {
    /// Input HEIF/HEIC file to audit without modification.
    #[arg(value_name = "INPUT")]
    input: PathBuf,
    /// Emit machine-readable JSON (always emitted; flag accepted for CLI symmetry).
    #[arg(long)]
    json: bool,
}

pub(crate) fn run(
    args: InspectHeifGraphArgs,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> CliOutcome {
    let _ = args.json;
    match inspect_heif_graph(&args.input)
        .map_err(|e| e.to_string())
        .and_then(|report| serde_json::to_string_pretty(&report).map_err(|e| e.to_string()))
    {
        Ok(json) => {
            let _ = writeln!(stdout, "{json}");
            CliOutcome::Success
        }
        Err(error) => {
            let _ = writeln!(stderr, "inspect-heif-graph failed: {error}");
            CliOutcome::Failure
        }
    }
}
