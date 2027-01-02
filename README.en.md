# XDRemux

English | [简体中文](README.md)

XDRemux converts supported vendor ProXDR photos to ISO/TS 21496-1 HDR HEIC. It also converts supported Android Motion Photos to Apple Live Photo pairs.

The Rust `xdremux` CLI detects source type, HDR structure, and conversion routing. Source compatibility depends on the actual file structure and available resources, not only the device name.

## Supported tasks

| Task | Result or command |
| --- | --- |
| Convert a ProXDR or dual-layer HDR still | `xdremux convert <INPUT>...` writes ISO/TS 21496-1 HDR HEIC (lossless HEVC remux) or two-image HDR JPEG (`.jpg`/`.jpeg`). |
| Convert a supported Motion Photo | A matched Apple Live Photo pair by default, or a target Android/Google Motion Photo via `--target` / `--motion-format`. |
| Package a Live Photo | `--motion-format pvt` creates a `.pvt` directory with the validated pair and metadata. |
| Request OPPO Gallery compatibility | `--target oppo` applies to ProXDR stills and OPPO Motion Photo targets. |
| Add Apple editing resources | `--apple portrait\|portrait-oppo\|styles\|cinematic` selects Apple Portrait, Photographic & Texture Styles (including DNG preview Styles), or experimental pending Cinematic video metadata. |
| Render HDR look | `xdremux hdr-look <INPUT>...` renders HDR stills and Live Photos with De-LTM or the original look. |
| Convert a collection | Pass multiple files or directories (with optional `-r`, `-o <DIR>`, `-j <N>`, `--resume`, `--categorize`, `--json`) directly to `xdremux convert`. |
| Sort assets | `xdremux categorize <INPUT>... -o <DIR>` or `xdremux convert --categorize` organizes assets by type and capture mode. |
| Inspect local portable ONNX models | `xdremux models list` and `xdremux models verify` inspect local `models.json` manifests for `--inference-backend portable`. |
| Internal diagnostics and validation | Unpackaged `xdremux-dev` (`inspect`, `validate`, `reconstruct-styles`, `live-style-bench`) supports contributor checks. |

The complete Mac product targets Apple silicon (`arm64`) and macOS 27. Prebuilt CLI archives are also produced for Linux (`x86_64`) and Windows (`x86_64`) with pinned native HEVC libraries, alongside portable source builds and tests. A portable build does not establish Apple framework support or Photos editing behavior.

See [supported devices and source evidence](docs/supported-devices.en.md) and [Apple feature requirements](docs/apple-features.en.md) before selecting an editing feature.

## Build or download the Rust CLI

Install a current Rust toolchain and libheif with HEVC support for portable source builds. The complete Mac package also requires the Apple adapter. Its build uses Xcode 27 and a macOS 27 deployment target.

```bash
git clone https://github.com/21Z121Z1/XDRemux.git
cd XDRemux
cargo build --locked --release -p xdremux-cli
./target/release/xdremux --help
```

The following examples assume that `xdremux` is on `PATH`. For a source build, substitute `./target/release/xdremux` for `xdremux`.

For development, invoke the CLI through Cargo:

```bash
cargo run --locked -p xdremux-cli -- --help
```

For the Apple adapter and relocatable packages on macOS, Linux, and Windows, use the [development guide](docs/development.en.md).

## Convert one photo or a collection

> [!NOTE]
> Omitting `-o`/`--output` never overwrites originals: XDRemux writes beside the source (for example `IMG_001.xdremux.heic`). Pass `--in-place` to explicitly replace ProXDR or ISO HDR stills in place.

Convert a supported ProXDR still:

```bash
xdremux convert IMG_001.heic -o IMG_001_hdr.heic
xdremux convert IMG_001.heic --in-place
```

Convert a supported Motion Photo:

```bash
xdremux convert IMG_001.jpg
xdremux convert IMG_001.jpg --target xiaomi -o IMG_001MP.jpg
```

Without `--target`, Motion Photo conversion creates a matched HEIC and MOV pair and keeps the source unchanged. `--target` accepts `apple`, `android-standard` (aliases `standard` and `google`; one plan and the same output bytes), `samsung`, `oppo`, `vivo`, `xiaomi`, `huawei`, or `honor`. It prints the evidence for this input before writing. A non-interactive run needs `-y`/`--yes`, which does not enable a missing encoder. OnePlus and realme use `oppo`. `xiaomi` and `android-standard` write a public Motion Photo. `oppo` carries existing OpCamera fields on JPEG. 17.10.62 and 25.17.35 both require `image/jpeg`, so this is not a HEIF playback claim. `vivo` keeps repository samples that already have both UUID boxes, and writes other JPEG Motion Photos as one JPEG plus the preserved MP4 with ExtInfo before the video. A HEIC still stops before re-encoding. 10.0.10.42 is the Y04s/W20 package, not a device-recognition result. `huawei` keeps a file only when it is already an OpenHarmony HEIC still plus an appended MP4. It does not invent `videoId`, and it does not publish the Android gallery 11.0.19.478 40-byte tail. Harmony gallery import is not verified. A HEIC source with `--target oppo` is planned as a JPEG Motion Photo and stops before the still is re-encoded. Preserved video bytes stay unchanged. A structural check is not a gallery result. See the [CLI reference](docs/cli.en.md).

For a ProXDR still intended for OPPO Gallery, use `--target oppo`:

```bash
xdremux convert IMG_001.heic -o IMG_001_oppo.heic --target oppo
```

Convert a directory or multiple files with the same `convert` command:

```bash
xdremux convert photo_dump/ -r -o converted/
xdremux convert photo_dump/ -r -o converted/ --resume --json
```

Multi-file and directory conversions plan output paths before writing files, limit concurrency with `-j`/`--jobs`, and report failures per item. Live Photo `--resume` reuses completed outputs inside `-o <DIR>` only when durable source and output provenance match. See [batch and recovery options](docs/cli.en.md#batch-and-recovery-options).

## Render HDR look

```bash
xdremux hdr-look photo_dump/ -r -o hdr-look-out/
xdremux hdr-look capture.HEIC capture.MOV --motion-format pvt -o hdr-look-out/
```

`hdr-look` renders HDR stills and Live Photos using De-LTM (default) or the original look (`--no-de-ltm --hdr-upconvert`).

## Categorize assets

```bash
xdremux categorize photo_dump/ -r -o categorized/ --dry-run
xdremux categorize photo_dump/ -r -o categorized/
```

The first command reports the plan without publishing files. The second copies assets into classification folders. Directory recursion is opt-in via `-r`/`--recursive`. A validated Live Photo still and MOV remain one asset. Use `xdremux convert --categorize` to place converted results directly in those folders.

## Apple editing features

Rust selects the feature, prepares resources, validates results, and publishes output. The Swift adapter performs operations that require Apple frameworks; `--inference-backend portable` runs cross-platform still-photo Portrait and Styles via local ONNX models (`xdremux models verify`).

`--apple portrait` requests the complete portrait resource set. `--apple portrait-oppo` uses OPPO depth and available masks without Vision segmentation. The latter has reduced effects and still requires public ImageIO and Core Image APIs on macOS.

`--apple styles` generates Photographic Styles and inferred Texture Styles for HDR stills, supported OPPO DNG previews, and macOS Live Photos. `--apple cinematic` generates pending metadata for ordinary video. A pending Cinematic state does not guarantee that Photos can process every input.

Use the [Apple feature guide](docs/apple-features.en.md) and [Cinematic contract](docs/cinematic.en.md) for source requirements and validation limits.

## Code and documentation

The CLI calls the Rust runtime. The runtime executes plans from the engine through media crates and platform adapters. Product policy stays in Rust. Python tools support research and model training.

| Document | Use it for |
| --- | --- |
| [CLI reference](docs/cli.en.md) | Options, defaults, output safety, and exit codes. |
| [Architecture](docs/architecture.en.md) | Module responsibilities and media contracts. |
| [Development](docs/development.en.md) | Builds, packaging, and contributor checks. |
| [Testing policy](docs/quality/testing.en.md) | Evidence required for each type of change. |
| [Documentation index](docs/README.en.md) | Research tools, validation records, and other guides. |

The versioned media in `fixtures/` supports real-file tests. Fixture identity and provenance remain part of the test contract.

## License

XDRemux's original source code is licensed under [GPL-3.0-only](LICENSE), including an additional grant for the author's code in v1.0–v1.4. Photographic/video fixtures and Core ML model weights are **not** GPL-licensed; see [licensing scope and historical versions](LICENSING.md).
