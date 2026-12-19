//! Admission of current schema-v2 performance evidence. No filesystem access:
//! the collector binds identities while files exist, and archived receipts may
//! be checked on a different host.
use super::{count, object, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

fn require(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn array<'a>(value: &'a Value, context: &str) -> Result<&'a Vec<Value>> {
    value
        .as_array()
        .ok_or_else(|| format!("{context} must be an array"))
}

fn text<'a>(value: &'a Value, context: &str) -> Result<&'a str> {
    value
        .as_str()
        .ok_or_else(|| format!("{context} must be a string"))
}

fn empty(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

fn nonblank(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn hex(value: &Value, length: usize) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == length
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn identity(value: &Value, name: &str) -> Result<()> {
    object(value, name)?;
    require(
        count(&value["bytes"], name)? > 0,
        "identity bytes must be positive",
    )?;
    require(
        hex(&value["sha256"], 64),
        "sha256 must identify the actual bytes",
    )
}

fn counts(value: &Value, fields: &[(&str, u64)], context: &str) -> Result<()> {
    for &(key, expected) in fields {
        if count(&value[key], &format!("{context} {key}"))? != expected {
            return Err(format!("{context}: {key} differs from completed workload"));
        }
    }
    Ok(())
}

fn contract(name: &str) -> Result<(u64, &'static str, &'static [&'static str])> {
    match name {
        "hdr-lhdr-mono400"
        | "hdr-uhdr-rgb444"
        | "oppo-compatible-lhdr-rgb420"
        | "oppo-compatible-uhdr-rgb420" => Ok((1, "iso-hdr-heif", &["output.heic"])),
        "motion-jpeg" | "motion-heif" => Ok((1, "live-photo", &["live.heic", "live.mov"])),
        "batch-3" => Ok((3, "iso-hdr-heif", &[])),
        "apple-portrait" => Ok((1, "iso-hdr-heif", &["portrait.heic"])),
        "apple-styles" => Ok((1, "iso-hdr-heif", &["styles.heic"])),
        _ => Err(format!("{name}: unknown workload contract")),
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::Number(v) => v.as_f64().is_some_and(|n| n != 0.0),
        Value::String(v) => !v.is_empty(),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
    }
}

fn report_identity(report: &Value, cases: &BTreeMap<&str, &Value>) -> Result<()> {
    require(
        report["status"] == "complete" && empty(&report["errors"]),
        "current benchmark report is incomplete or contains failures",
    )?;
    require(
        count(&report["iterations"], "iterations")? >= 5,
        "current benchmark report requires at least five completed measurements",
    )?;
    count(&report["warmup"], "warmup")?;
    identity(&report["cli_identity"], "CLI")?;
    identity(&report["cargo_lock_identity"], "Cargo.lock")?;
    let adapter = report
        .get("adapter_identity")
        .ok_or("adapter identity is missing")?;
    if !report["apple_adapter"].is_null() || cases.values().any(|c| truthy(&c["apple"])) {
        identity(adapter, "Apple adapter")?;
    } else {
        require(
            adapter.is_null(),
            "Apple adapter identity has no measured adapter",
        )?;
    }
    let execution = &report["execution"];
    object(execution, "execution")?;
    require(
        execution["id"]
            .as_str()
            .is_some_and(|id| xdremux_format::Uuid::parse_str(id).is_ok()),
        "execution id must be a UUID",
    )?;
    require(nonblank(&execution["host"]), "execution host is missing")?;
    require(
        count(&execution["logical_cpus"], "execution logical_cpus")? > 0,
        "execution logical_cpus must be positive",
    )?;
    for key in ["run_id", "run_attempt", "job", "runner"] {
        require(
            execution
                .get(key)
                .is_some_and(|v| v.is_null() || nonblank(v)),
            "execution must record its value or explicit null",
        )?;
    }
    let source = &report["source"];
    require(
        source.is_object()
            && source["head"] == report["head"]
            && source["tracked_tree_clean"] == true
            && hex(&source["tree"], 40),
        "current benchmark source must identify a clean exact-head tree",
    )
}

fn canonical<'a>(output: &'a Value, kind: &str) -> Result<(&'a str, PathBuf)> {
    let report = &output["report"];
    let details = &report["details"];
    require(
        report["command"] == "validate"
            && report["schema_version"].as_u64() == Some(1)
            && report["valid"] == true
            && report["kind"] == kind
            && details["kind"] == kind,
        "canonical validation receipt is missing or contradicts output",
    )?;
    let value = &details["value"];
    let raw = text(&value["input"], "canonical input")?;
    let path = Path::new(raw);
    let relative = Path::new(text(&output["relative_path"], "relative_path")?);
    let has_parent = |p: &Path| p.components().any(|c| c == Component::ParentDir);
    require(
        path.is_absolute()
            && !relative.is_absolute()
            && !has_parent(path)
            && !has_parent(relative)
            && relative.components().count() > 0
            && path.ends_with(relative),
        "canonical validation input does not bind the output",
    )?;
    let mut root = path.to_path_buf();
    for _ in relative.components() {
        require(root.pop(), "canonical work directory is missing")?;
    }
    if kind == "live-photo" {
        let still = path.with_extension("heic");
        let movie = still.with_extension("mov");
        require(
            value["image"].as_str() == still.to_str()
                && value["video"].as_str() == movie.to_str()
                && nonblank(&value["content_identifier"]),
            "canonical Live Photo member roles disagree",
        )?;
    }
    Ok((raw, root))
}

fn batch(
    validation: &Value,
    inputs: &BTreeMap<&str, &Value>,
    outputs: &BTreeMap<&str, &Value>,
    expected: u64,
) -> Result<()> {
    let receipt = &validation["batch_receipt"];
    require(
        matches!(receipt["command"].as_str(), Some("convert" | "batch")),
        "batch receipt is missing",
    )?;
    counts(
        receipt,
        &[
            ("processed", expected),
            ("succeeded", expected),
            ("failed", 0),
            ("skipped_existing", 0),
        ],
        "batch receipt",
    )?;
    let successes = array(&receipt["successes"], "batch successes")?;
    let bindings = array(&validation["batch_bindings"], "batch bindings")?;
    require(
        successes.len() as u64 == expected
            && bindings.len() as u64 == expected
            && empty(&receipt["failures"]),
        "batch receipt or bindings are incomplete",
    )?;
    let (mut sources, mut destinations, mut raw_sources, mut raw_outputs) = (
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
    );
    for (item, binding) in successes.iter().zip(bindings) {
        require(
            item["status"] == "converted",
            "batch receipt contains unconverted work",
        )?;
        let source = text(&item["input"], "batch receipt input")?;
        let members = array(&item["outputs"], "batch outputs")?;
        require(members.len() == 1, "batch receipt member count differs")?;
        let destination = text(&members[0], "batch receipt output")?;
        require(
            raw_sources.insert(source) && raw_outputs.insert(destination),
            "batch receipt contains duplicate work",
        )?;
        require(
            binding["receipt_input"] == source && binding["receipt_output"] == destination,
            "batch filesystem binding contradicts the raw receipt",
        )?;
        let input = &binding["input"];
        let output = &binding["output"];
        identity(input, "batch input binding")?;
        identity(output, "batch output binding")?;
        let source = text(&input["path"], "batch source path")?;
        let destination = text(&output["path"], "batch output path")?;
        require(
            sources.insert(source)
                && destinations.insert(destination)
                && inputs.get(source).copied() == Some(input),
            "batch input binding is missing, duplicated or changed",
        )?;
        let validated = outputs
            .get(destination)
            .ok_or("batch output binding not validated")?;
        require(
            output["bytes"] == validated["bytes"] && output["sha256"] == validated["sha256"],
            "batch output binding differs from canonical validation",
        )?;
    }
    require(
        sources.len() == inputs.len() && destinations.len() == outputs.len(),
        "batch receipt does not bind all inputs and validated outputs",
    )
}

fn sample_validation(
    validation: &Value,
    inputs: &BTreeMap<&str, &Value>,
    expected: u64,
    kind: &str,
    members: &[&str],
) -> Result<()> {
    counts(
        validation,
        &[
            ("expected_work", expected),
            ("completed_work", expected),
            ("failed_work", 0),
            ("skipped_work", 0),
        ],
        "sample validation",
    )?;
    let outputs = array(&validation["outputs"], "output validation")?;
    let mut seen = BTreeSet::new();
    let mut paths = BTreeMap::new();
    let mut roots = BTreeSet::new();
    let mut pairs = BTreeSet::new();
    require(
        outputs.len() as u64 == expected * if kind == "live-photo" { 2 } else { 1 },
        "output validation is incomplete",
    )?;
    for output in outputs {
        require(output["kind"] == kind, "output contract kind differs")?;
        identity(output, "output")?;
        let relative = text(&output["relative_path"], "output relative_path")?;
        require(
            !relative.is_empty() && seen.insert(relative),
            "output identity is missing or duplicated",
        )?;
        require(
            output["valid"] == true,
            "canonical output validation did not pass",
        )?;
        let (canonical, root) = canonical(output, kind)?;
        require(
            paths.insert(canonical, output).is_none(),
            "duplicate canonical output",
        )?;
        roots.insert(root);
        if kind == "live-photo" {
            pairs.insert(text(
                &output["report"]["details"]["value"]["content_identifier"],
                "pair identifier",
            )?);
        }
    }
    require(
        roots.len() == 1,
        "canonical outputs do not share one owned work directory",
    )?;
    if !members.is_empty() {
        require(
            seen == members.iter().copied().collect(),
            "output contract member roles disagree",
        )?;
    } else {
        require(
            seen.iter().all(|raw| {
                let path = Path::new(raw);
                path.parent() == Some(Path::new("batch"))
                    && path.extension().is_some_and(|v| v == "heic")
            }),
            "batch output contract member roles disagree",
        )?;
        batch(validation, inputs, &paths, expected)?;
    }
    if kind == "live-photo" {
        require(
            pairs.len() == 1,
            "canonical Live Photo pair identifiers disagree",
        )?;
    }
    Ok(())
}

pub(super) fn verify(report: &Value, cases: &BTreeMap<&str, &Value>) -> Result<()> {
    report_identity(report, cases)?;
    let iterations = count(&report["iterations"], "iterations")?;
    let warmup = count(&report["warmup"], "warmup")?;
    for (&name, &case) in cases {
        require(
            case["status"] == "complete" && empty(&case["errors"]),
            "measurement is incomplete or contains failures",
        )?;
        let (expected, kind, members) = contract(name)?;
        counts(
            case,
            &[
                ("iterations", iterations),
                ("warmup", warmup),
                ("warmup_completed", warmup),
                ("expected_work", expected),
            ],
            "workload contract",
        )?;
        let raw_inputs = array(&case["inputs"], "inputs")?;
        require(
            raw_inputs.len() as u64 == expected,
            "input count differs from expected work",
        )?;
        let mut inputs = BTreeMap::new();
        for item in raw_inputs {
            identity(item, "input")?;
            let path = text(&item["path"], "input path")?;
            require(
                !path.is_empty() && inputs.insert(path, item).is_none(),
                "input identity is missing or duplicated",
            )?;
        }
        for sample in array(&case["samples"], "samples")? {
            sample_validation(&sample["validation"], &inputs, expected, kind, members)
                .map_err(|error| format!("{name}: {error}"))?;
        }
    }
    Ok(())
}
