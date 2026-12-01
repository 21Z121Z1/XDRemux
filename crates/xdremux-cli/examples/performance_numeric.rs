//! Numeric performance budget and measured-summary verification.
//! The existing evidence checker remains responsible for media identities,
//! exact canonical receipts, batch bindings and workload admission.
use clap::Parser;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

type Result<T> = std::result::Result<T, String>;
const MIB: f64 = 1_048_576.0;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    baseline: PathBuf,
    #[arg(long)]
    benchmark: PathBuf,
    #[arg(long)]
    launches: PathBuf,
    #[arg(long)]
    expected_head: String,
    #[arg(long)]
    historical_replay: bool,
    #[arg(long)]
    advisory_timing: bool,
}

fn load(path: &Path, version: u64) -> Result<Value> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    if value["schema_version"].as_u64() != Some(version) {
        return Err(format!(
            "{} requires schema_version {version}",
            path.display()
        ));
    }
    Ok(value)
}

fn number(value: &Value, context: &str) -> Result<f64> {
    value
        .as_f64()
        .filter(|x| x.is_finite() && *x >= 0.0)
        .ok_or_else(|| format!("{context} must be finite and non-negative numeric"))
}

fn count(value: &Value, context: &str) -> Result<u64> {
    value
        .as_u64()
        .ok_or_else(|| format!("{context} must be a non-negative integer"))
}

fn object<'a>(value: &'a Value, context: &str) -> Result<&'a serde_json::Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| format!("{context} must be an object"))
}

fn median(sorted: &[f64]) -> f64 {
    let middle = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        (sorted[middle - 1] + sorted[middle]) / 2.0
    } else {
        sorted[middle]
    }
}

fn p95(sorted: &[f64]) -> f64 {
    // statistics.quantiles(..., n=100, method="inclusive")[94].
    let rank = (sorted.len() - 1) as f64 * 0.95;
    let lower = rank.floor() as usize;
    let fraction = rank - lower as f64;
    sorted[lower] * (1.0 - fraction) + sorted[(lower + 1).min(sorted.len() - 1)] * fraction
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= (1.0e-12 * a.abs().max(b.abs())).max(1.0e-9)
}

fn verify_summary(case: &Value, iterations: u64, name: &str) -> Result<()> {
    let samples = case["samples"]
        .as_array()
        .ok_or_else(|| format!("{name}: samples must be an array"))?;
    if iterations < 5 || u64::try_from(samples.len()).ok() != Some(iterations) {
        return Err(format!(
            "{name}: actual sample count differs from declared measurements"
        ));
    }
    let mut wall = Vec::with_capacity(samples.len());
    let mut rss = Vec::with_capacity(samples.len());
    for (index, sample) in samples.iter().enumerate() {
        if sample["index"].as_u64() != Some(index as u64)
            || sample["status"] != "validated"
            || sample["process_return_code"].as_u64() != Some(0)
        {
            return Err(format!(
                "{name}: sample {index} did not complete successfully"
            ));
        }
        let elapsed = number(
            &sample["wall_seconds"],
            &format!("{name} sample wall_seconds"),
        )?;
        if elapsed == 0.0 {
            return Err(format!("{name}: sample wall_seconds must be positive"));
        }
        wall.push(elapsed);
        rss.push(count(
            &sample["peak_rss_bytes"],
            &format!("{name} sample peak_rss_bytes"),
        )?);
    }
    wall.sort_by(f64::total_cmp);
    rss.sort_unstable();
    let middle = rss.len() / 2;
    let median_rss = if rss.len().is_multiple_of(2) {
        // Integer truncation of the mean without overflowing u64.
        let a = rss[middle - 1];
        a + (rss[middle] - a) / 2
    } else {
        rss[middle]
    };
    for (metric, expected) in [
        ("median_wall_seconds", median(&wall)),
        ("p95_wall_seconds", p95(&wall)),
        ("median_peak_rss_bytes", median_rss as f64),
        ("max_peak_rss_bytes", rss[rss.len() - 1] as f64),
    ] {
        let observed = number(&case[metric], &format!("{name} {metric}"))?;
        if !close(observed, expected) {
            return Err(format!("{name}: {metric} disagrees with samples"));
        }
    }
    Ok(())
}

#[derive(Default)]
struct Verdict {
    failures: Vec<String>,
    warnings: Vec<String>,
}

struct Limits {
    wall_fraction: f64,
    wall_absolute: f64,
    rss_fraction: f64,
    rss_absolute: f64,
}

impl Limits {
    fn read(value: &Value) -> Result<Self> {
        Ok(Self {
            wall_fraction: number(&value["wall_fraction"], "wall_fraction")?,
            wall_absolute: number(&value["wall_absolute_seconds"], "wall_absolute_seconds")?,
            rss_fraction: number(&value["rss_fraction"], "rss_fraction")?,
            rss_absolute: number(&value["rss_absolute_mib"], "rss_absolute_mib")?,
        })
    }

    fn compare_case(
        &self,
        name: &str,
        reference: &Value,
        current: &Value,
        advisory: bool,
        verdict: &mut Verdict,
    ) -> Result<()> {
        object(reference, "performance baseline case")?;
        let wall_fraction = match reference.get("wall_fraction") {
            Some(value) => number(value, &format!("{name} wall_fraction"))?,
            None => self.wall_fraction,
        };
        for (metric, observed_metric, scale, fraction, absolute, unit) in [
            (
                "median_wall_seconds",
                "median_wall_seconds",
                1.0,
                wall_fraction,
                self.wall_absolute,
                "s",
            ),
            (
                "p95_wall_seconds",
                "p95_wall_seconds",
                1.0,
                wall_fraction,
                self.wall_absolute,
                "s",
            ),
            (
                "max_peak_rss_mib",
                "max_peak_rss_bytes",
                MIB,
                self.rss_fraction,
                self.rss_absolute,
                "MiB",
            ),
        ] {
            let reference = number(&reference[metric], &format!("{name} {metric} reference"))?;
            let observed = number(
                &current[observed_metric],
                &format!("{name} {metric} current"),
            )? / scale;
            let limit = (reference * (1.0 + fraction)).max(reference + absolute);
            println!(
                "  {name} {metric}: observed={observed:.3}{unit} reference={reference:.3}{unit} budget={limit:.3}{unit}"
            );
            if observed > limit {
                let message =
                    format!("{name} {metric} regressed: {observed:.3}{unit} > {limit:.3}{unit}");
                if advisory {
                    verdict.warnings.push(message);
                } else {
                    verdict.failures.push(message);
                }
            }
        }
        Ok(())
    }
}

fn evaluate(args: &Args) -> Result<Verdict> {
    let baseline = load(&args.baseline, 1)?;
    let measured = load(&args.benchmark, if args.historical_replay { 1 } else { 2 })?;
    let launches = load(&args.launches, 1)?;
    if measured["head"].as_str() != Some(args.expected_head.as_str())
        || launches["head"].as_str() != Some(args.expected_head.as_str())
    {
        return Err("performance evidence is not exact-head".into());
    }
    if measured["machine"] != "arm64"
        || launches["metric"] != "apple_adapter_process_launches_per_conversion"
    {
        return Err("unsupported performance machine or launch metric".into());
    }
    let limits = Limits::read(&baseline["tolerances"])?;
    let references = object(&baseline["cases"], "baseline cases")?;
    if references.is_empty() {
        return Err("performance baseline cases must be non-empty".into());
    }
    let mut cases = BTreeMap::new();
    for case in measured["cases"]
        .as_array()
        .ok_or("benchmark cases must be an array")?
    {
        let name = case["name"].as_str().ok_or("benchmark case needs a name")?;
        if cases.insert(name, case).is_some() {
            return Err(format!("benchmark contains duplicate case {name}"));
        }
        if !args.historical_replay {
            let iterations = count(&measured["iterations"], "iterations")?;
            verify_summary(case, iterations, name)?;
        }
    }
    let mut verdict = Verdict::default();
    println!("product performance regression budget (Rust numeric verification):");
    for (name, reference) in references {
        match cases.get(name.as_str()) {
            Some(current) => {
                limits.compare_case(
                    name,
                    reference,
                    current,
                    args.advisory_timing,
                    &mut verdict,
                )?;
            }
            None => verdict
                .failures
                .push(format!("missing benchmark case {name}")),
        }
    }
    println!("Apple adapter structural launch budget:");
    let observed = object(&launches["cases"], "current launches")?;
    for (name, reference) in object(&baseline["apple_adapter_process_launches"], "launch limits")? {
        let limit = count(reference, &format!("{name} launch limit"))?;
        match observed.get(name) {
            Some(value) => {
                let actual = count(value, &format!("{name} launch count"))?;
                println!("  {name}: observed={actual} max={limit}");
                if actual > limit {
                    verdict.failures.push(format!(
                        "{name} helper launches regressed: {actual} > {limit}"
                    ));
                }
            }
            None => verdict
                .failures
                .push(format!("missing Apple launch-count case {name}")),
        }
    }
    Ok(verdict)
}

fn main() -> ExitCode {
    match evaluate(&Args::parse()) {
        Err(error) => {
            eprintln!("performance numeric gate error: {error}");
            ExitCode::from(2)
        }
        Ok(verdict) => {
            if !verdict.warnings.is_empty() {
                println!("performance advisory warnings (non-blocking in --advisory-timing mode):");
                for warning in verdict.warnings {
                    println!("  - {warning}");
                }
            }
            if verdict.failures.is_empty() {
                println!("performance numeric gate passed");
                ExitCode::SUCCESS
            } else {
                eprintln!("performance numeric gate failed:");
                for failure in verdict.failures {
                    eprintln!("  - {failure}");
                }
                ExitCode::FAILURE
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inclusive_quantile_and_even_median() {
        assert_eq!(median(&[1.0, 3.0]), 2.0);
        assert_eq!(median(&[1.0, 3.0, 9.0]), 3.0);
        assert!(close(p95(&[1.0, 2.0, 3.0, 4.0, 5.0]), 4.8));
        assert!(close(p95(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]), 5.75));
    }

    #[test]
    fn numeric_inputs_reject_booleans_negative_and_fractional_counts() {
        for invalid in [serde_json::json!(true), serde_json::json!(-1), Value::Null] {
            assert!(number(&invalid, "metric").is_err());
            assert!(count(&invalid, "count").is_err());
        }
        assert!(count(&serde_json::json!(1.5), "count").is_err());
    }
}
