//! Three-tone system HEIF HDR research scorer, not the 11-tone product scorer.
use half::f16;
use serde_json::{json, Value};
use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const TONES: [&str; 3] = ["-1", "0", "1"];
const Y: [f64; 3] = [0.22897456, 0.69173852, 0.07928691];

fn find_renderers(root: &Path, matches: &mut [Vec<PathBuf>; 3]) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        for (index, tone) in TONES.iter().enumerate() {
            if entry.file_name() == format!("tone-{tone}").as_str() {
                let renderer = path.join("renderer-0");
                if renderer.join("_outputImageTexture.bin").exists() {
                    matches[index].push(renderer);
                }
            }
        }
        // Match recursive glob without following directory symlinks.
        if entry.file_type()?.is_dir() {
            find_renderers(&path, matches)?;
        }
    }
    Ok(())
}

fn mean_luminance(renderer: &Path) -> Result<f64> {
    let trace: Value = serde_json::from_slice(&fs::read(renderer.join("trace.json"))?)?;
    let texture = &trace["textures"]["_outputImageTexture"];
    let dimension = |name: &str| -> Result<usize> {
        let value = texture[name]
            .as_u64()
            .ok_or_else(|| format!("{}: invalid {name}", renderer.display()))?;
        Ok(usize::try_from(value)?)
    };
    let pixels = dimension("width")?
        .checked_mul(dimension("height")?)
        .filter(|count| *count != 0)
        .ok_or("invalid texture geometry")?;
    let expected = pixels
        .checked_mul(8)
        .ok_or("texture byte count overflows")?;
    let raw = fs::read(renderer.join("_outputImageTexture.bin"))?;
    // NumPy's fromfile(<f2) ignores one incomplete trailing half-word.
    // Preserve that historical research-scorer contract, but reject extra samples.
    if raw.len() / 2 != expected / 2 {
        return Err(format!(
            "{}: expected {expected} texture bytes, got {}",
            renderer.display(),
            raw.len()
        )
        .into());
    }
    let mut sum = 0.0;
    let mut correction = 0.0;
    for pixel in raw.as_chunks::<8>().0 {
        // Every finite binary16 value is exactly representable in f64.
        // Alpha is not part of the original luminance measurement.
        let rgb = [0, 2, 4].map(|offset| {
            f16::from_bits(u16::from_le_bytes([pixel[offset], pixel[offset + 1]])).to_f64()
        });
        if !rgb.iter().all(|value| value.is_finite()) {
            return Err(format!("{}: non-finite RGB sample", renderer.display()).into());
        }
        let luminance = rgb[0] * Y[0] + rgb[1] * Y[1] + rgb[2] * Y[2];
        // Compensated accumulation reduces rounding drift over large textures.
        let adjusted = luminance - correction;
        let next = sum + adjusted;
        correction = (next - sum) - adjusted;
        sum = next;
    }
    Ok(sum / pixels as f64)
}

fn report(root: &Path) -> Result<(Value, bool)> {
    let mut matches: [Vec<PathBuf>; 3] = Default::default();
    find_renderers(root, &mut matches)?;
    let mut luminance = [0.0; 3];
    for (index, paths) in matches.iter().enumerate() {
        if paths.len() != 1 {
            return Err(format!(
                "{}: expected one tone {} render, found {}",
                root.display(),
                TONES[index],
                paths.len()
            )
            .into());
        }
        luminance[index] = mean_luminance(&paths[0])?;
    }
    let minus = luminance[0] - luminance[1];
    let plus = luminance[2] - luminance[1];
    let activated = plus.abs() > 1.0e-4;
    let shape = plus > 0.0 && minus.abs() < plus.abs();
    Ok((
        json!({
            "mean_luminance": {"-1": luminance[0], "0": luminance[1], "1": luminance[2]},
            "signed_luminance_at_minus_1": minus,
            "signed_luminance_at_plus_1": plus,
            "tone_changes_render": activated,
            "matches_earlier_asymmetric_shape": shape,
        }),
        activated && shape,
    ))
}

fn run(root: &Path, destination: &Path, stdout: &mut impl Write) -> Result<()> {
    let (report, valid) = report(root)?;
    let document = serde_json::to_string_pretty(&report)? + "\n";
    // Finite but failed shapes still publish their evidence.
    fs::write(destination, &document)?;
    stdout.write_all(document.as_bytes())?;
    if !valid {
        return Err("system gain-map Styles tone sweep did not keep the earlier shape".into());
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 2 {
        eprintln!("usage: score_system_hdr_tone ROOT DESTINATION");
        return ExitCode::FAILURE;
    }
    match run(
        Path::new(&args[0]),
        Path::new(&args[1]),
        &mut io::stdout().lock(),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(root: &Path, tone: &str, rgb: [f32; 3]) -> PathBuf {
        let path = root.join(format!("tone-{tone}/renderer-0"));
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("trace.json"),
            r#"{"textures":{"_outputImageTexture":{"width":1,"height":1}}}"#,
        )
        .unwrap();
        let raw = [rgb[0], rgb[1], rgb[2], f32::NAN]
            .into_iter()
            .flat_map(|value| f16::from_f32(value).to_bits().to_le_bytes())
            .collect::<Vec<_>>();
        fs::write(path.join("_outputImageTexture.bin"), raw).unwrap();
        path
    }

    #[test]
    fn scores_rgb_and_ignores_alpha() {
        let dir = tempfile::tempdir().unwrap();
        for (tone, value) in [("-1", 0.125), ("0", 0.25), ("1", 0.75)] {
            render(dir.path(), tone, [value, 0.0, 0.0]);
        }
        let (report, valid) = report(dir.path()).unwrap();
        assert!(valid);
        assert_eq!(report["mean_luminance"]["0"], json!(0.25 * Y[0]));
        let output = dir.path().join("shape.json");
        let mut stdout = Vec::new();
        run(dir.path(), &output, &mut stdout).unwrap();
        assert_eq!(stdout, fs::read(output).unwrap());
    }

    #[test]
    fn ignores_only_one_incomplete_trailing_half_word() {
        let dir = tempfile::tempdir().unwrap();
        let renderer = render(dir.path(), "0", [0.25, 0.5, 0.75]);
        let path = renderer.join("_outputImageTexture.bin");
        let expected = mean_luminance(&renderer).unwrap();
        let mut raw = fs::read(&path).unwrap();
        raw.push(0xff);
        fs::write(&path, &raw).unwrap();
        assert_eq!(mean_luminance(&renderer).unwrap(), expected);
        raw.push(0);
        fs::write(&path, &raw).unwrap();
        assert!(mean_luminance(&renderer).is_err());
        fs::write(&path, &raw[..7]).unwrap();
        assert!(mean_luminance(&renderer).is_err());
    }

    #[test]
    fn failed_shape_retains_report() {
        let dir = tempfile::tempdir().unwrap();
        for tone in TONES {
            render(dir.path(), tone, [0.25; 3]);
        }
        let output = dir.path().join("shape.json");
        let mut stdout = Vec::new();
        assert!(run(dir.path(), &output, &mut stdout).is_err());
        let value: Value = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
        assert_eq!(value["tone_changes_render"], json!(false));
        assert_eq!(value["matches_earlier_asymmetric_shape"], json!(false));
        assert_eq!(stdout, fs::read(output).unwrap());
    }

    #[test]
    fn malformed_inputs_preserve_previous_report() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("shape.json");
        fs::write(&output, b"previous report").unwrap();
        let fails = || {
            assert!(run(dir.path(), &output, &mut Vec::new()).is_err());
            assert_eq!(fs::read(&output).unwrap(), b"previous report");
        };
        fails();
        for tone in TONES {
            render(dir.path(), tone, [0.25; 3]);
        }
        let duplicate = render(&dir.path().join("duplicate"), "0", [0.25; 3]);
        fails();
        fs::remove_dir_all(duplicate.parent().unwrap()).unwrap();
        let bad = render(dir.path(), "0", [0.25; 3]);
        fs::write(bad.join("_outputImageTexture.bin"), [0; 7]).unwrap();
        fails();
        render(dir.path(), "0", [f32::INFINITY; 3]);
        fails();
    }
}
