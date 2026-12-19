# XDRemux CLI reference

English | [简体中文](cli.md)

XDRemux has one product entry point: the Rust `xdremux` CLI. Source type, ProXDR or Motion Photo routing, and HDR structure are detected automatically. Standard conversion does not require a device-generation, format, or codec switch.

Complete Mac product delivery targets Apple silicon (`arm64`) and macOS 27. The Rust core retains Linux, Windows, and macOS builds and portable tests. A portable build does not establish availability of Styles SPI or other Apple features. Those features need the documented SDK, runtime APIs, hardware, and native checks.

The Swift package provides the Apple adapter. Python tools support research and training. They no longer define new CLI product semantics or a separate product policy.

## Commands

### Public `xdremux` CLI

| Command | Input and result |
| --- | --- |
| `convert` | One or more files or directories. Converts supported ProXDR stills, ISO HDR HEIF, Motion Photos (Motion Photos are automatically converted to Live Photos by default), DNG previews with `--apple styles`, or ordinary video with `--apple cinematic`. |
| `hdr-look` | Render HDR stills and Apple Live Photos with De-LTM or the original look. |
| `categorize` | Copy photo assets into folders by asset type and primary capture mode. No conversion. |
| `models` | Inspect (`list`) or verify (`verify`) local portable ONNX model manifests (`models.json`) and `xdremux-infer` readiness. No conversion or downloads. |

### Internal `xdremux-dev` CLI (unpackaged)

Built alongside `xdremux` for development, CI, and research; never bundled in release archives.

| Command | Input and result |
| --- | --- |
| `xdremux-dev inspect` | Parsed source facts. No conversion. |
| `xdremux-dev validate` | Supported ISO HDR HEIF, two-image JPEG, Apple Portrait HEIF, Styles/Texture HEIF, a Live Photo member, or a PVT directory. No conversion. |
| `xdremux-dev reconstruct-styles` | Reconstruct relative scene HDR from embedded Apple Styles data while preserving SDR (macOS). |

```bash
xdremux --help
xdremux convert --help
```

The option definitions are in [the CLI source](../crates/xdremux-cli/src/lib.rs). Classification, HDR look, portable model checks, and validation use their own [categorize](../crates/xdremux-cli/src/categorize.rs), [hdr_look](../crates/xdremux-cli/src/hdr_look.rs), [models](../crates/xdremux-cli/src/models.rs), and [validate](../crates/xdremux-cli/src/validate.rs) modules.

## Unified I/O convention

`convert`, `hdr-look`, and `categorize` share the same I/O interface:

- Positional `<INPUT>...`: one or more files or directories (mixed inputs allowed).
- `-o, --output <PATH>`: for single-file `convert`, an explicit file/package path OR an output directory (when pointing to an existing non-`.pvt` directory, a path with a trailing slash, or an extensionless non-existent path); for multi-file/directory `convert`, `hdr-look`, and `categorize`, an output directory.
- `-r, --recursive`: opt-in directory recursion across all three commands. Symlinks are never followed.
- **Default safety**: omitting `-o`/`--output` never overwrites originals. Only `convert --in-place` overwrites ProXDR/ISO HDR stills in place.

## Terminal language

`--lang en` selects English. `--lang zh-CN` selects Simplified Chinese. The global option can occur before or after a subcommand.

Language selection uses the first applicable value in this order:

1. `--lang`
2. `XDREMUX_LANG`
3. `LC_ALL`
4. `LC_MESSAGES`
5. `LANG`
6. English

Empty environment values are ignored. Supported `zh` locales, including `zh_CN.UTF-8`, select Simplified Chinese. `C` and `POSIX` select English. Unsupported environment locales fall back to English. An unsupported explicit `--lang` value is a usage error.

Language changes human help, labels, and error context owned by the CLI. It does not change JSON, command names, option names, enum values, paths, or exit codes. Clap parser details and lower-level library or native errors may remain English.

## `convert`

One or more positional `<INPUT>` paths (files or directories) are required. `-o`/`--output` is optional; omitting it never replaces an input file.

| Source or feature | Without `-o`/`--output` | Source preservation |
| --- | --- | --- |
| ProXDR or ISO HDR still (including `--apple portrait` / `--apple styles`) | A new `*.xdremux.heic` file beside the source (numbered on collision). | The source is preserved unless `--in-place` is explicitly passed. |
| OPPO DNG with `--apple styles` | A new `*.xdremux.heic` file beside the source. | The DNG source is never replaced (`--in-place` is rejected). |
| Motion Photo with default pair output | A new HEIC basename beside the source, with a matching MOV. | The source is not replaced. Selected names must not collide with existing pair members. |
| Motion Photo with `--motion-format pvt` | A new `.pvt` directory beside the source. | The source is not replaced. |
| Motion Photo with Google JPEG/HEIC target | A new `*MP.jpg` or `*MP.heic` file beside the source. | The source is not replaced; existing files are never overwritten. |
| `--apple cinematic` | `SOURCE.xdremux.mov` beside the source. | The source is not replaced. An existing destination is rejected. |

```bash
xdremux convert IMG_001.heic -o IMG_001_hdr.heic
xdremux convert IMG_001.heic --in-place
xdremux convert IMG_001.jpg
xdremux convert photo_dump/ -r -o converted/
```

The third example requires a supported Motion Photo. The file extension alone does not establish support.

### Dual-layer HDR output

A `.jpg` or `.jpeg` destination selects the two-image JPEG container. The primary image is re-encoded as JPEG and keeps the source ICC profile. The Gain Map keeps its dimensions and operation metadata but is quantized to eight bits and re-encoded; its decoded samples are not preserved exactly. ISO 21496-1 APP2 carriers retain the operation parameters. An MPF index describes both images. Every other destination extension keeps HEIF output.

```bash
xdremux convert IMG_001.heic -o IMG_001_hdr.jpg
```

JPEG output requires identity orientation and cannot carry the OPPO camera tail or Apple editing resources. A conversion that requests one of these fails before publication. Multi-file/directory `convert` writes HEIF output for ProXDR stills.

A file that carries a standard dual-layer HEIF graph but no vendor extension block is read through the standard graph path. This covers an earlier XDRemux HEIF output and an ISO 21496-1 file from another producer. For HEIF output, the compressed base, source tone-map payload, and compressed Gain Map tiles keep their bytes and precision, including 10- and 12-bit HEVC sources. Remux requires uniform tiles, identical hvcC configuration, compatible compression colour declarations, and preserved ordered orientation. A layout the remux cannot preserve is refused.

### Destination presets (`--target`) and `--motion-format`

Select the destination; XDRemux chooses its conversion route from the inspected source:

```bash
xdremux convert capture.jpg --target apple
xdremux convert capture.jpg --target google -y
xdremux convert capture.heic --target oppo
xdremux convert originals/ -r -o converted/ --target android-standard --resume -y --json
```

| Target | Current route |
| --- | --- |
| `apple` (default) | Apple Live Photo HEIC+MOV for Motion Photo; standard ISO HDR HEIC for ProXDR stills. |
| `android-standard` (aliases `standard` and `google`) | One public Motion Photo 1.0 target. The names share the same plan and the same output bytes. The specification is not a player. A historical Google Photos playback note lacks the device model, app version, and output identity needed to verify this build; its consumer status remains `unknown`. ProXDR stills use standard ISO HDR HEIC. |
| `samsung` | Public Motion Photo. SEF and a secondary autoplay stream are left out and named. A HEIC result keeps top-level `mpvd` last, with a normal 32-bit size whose payload runs to EOF. |
| `oppo` | OPPO Gallery-compatible output for ProXDR stills. For Motion Photos, public JPEG Motion Photo with any source `OpCamera` fields (HEIF input falls back to public HEIF Motion Photo). OnePlus and realme use this target. |
| `vivo` | Preserves combined JPEG samples with both vivo UUID sections, or writes a combined JPEG with the original video. A HEIF input falls back to public HEIF Motion Photo. |
| `xiaomi` | Public JPEG Motion Photo using `MotionPhotoVersion=1`. A HEIF input falls back to public HEIF Motion Photo. |
| `huawei` | An existing OpenHarmony file: HEIC still plus an appended MP4, with `com.openharmony.covertime` as a big-endian float32 in milliseconds and a source `videoId`. Other Motion Photo inputs fall back to Android Motion Photo 1.0 after confirmation. Harmony gallery playback remains unverified. |
| `honor` | Uses the Android standard fallback after confirmation. Compatibility of XDRemux outputs remains unverified. |

`convert` prints the Motion Photo route preflight before writing when an unverified `--target` is selected. Answer `y` at a terminal or pass `-y`/`--yes` in non-interactive runs. Passing `-y`/`--yes` does not enable a missing encoder.

`--motion-format pair|pvt|jpeg|heic` explicitly overrides the Motion Photo output container:

- `pair`: Apple Live Photo HEIC + MOV pair (default for Apple target).
- `pvt`: Apple Live Photo `.pvt` directory package.
- `jpeg`: Single-file Google Motion Photo JPEG (`*MP.jpg`). With `oppo`, `vivo`, or `xiaomi`, an admitted HEIF still can transcode to 8-bit sRGB JPEG after a loss warning; the movie stays byte-for-byte.
- `heic`: Single-file Google Motion Photo HEIC (`*MP.heic`).

Google Motion Photo outputs retain the original video container bytes (`preserve`) and exact presentation timestamp. No silent resource drop is performed.

### Conversion options

| Option | Requirement and effect |
| --- | --- |
| `-o, --output PATH` | Output file/package (single input) or directory. Conflicts with `--in-place`. |
| `--in-place` | Replace ProXDR or ISO HDR stills in place. Conflicts with `-o`, `--categorize`, `--resume`; rejected for Motion Photos, DNG, and Cinematic. |
| `-r, --recursive` | Recurse into input directories. Symlinks are never followed. |
| `--target TARGET` | Destination preset (default `apple`): `apple`, `android-standard` (`standard`, `google`), `samsung`, `oppo`, `vivo`, `xiaomi`, `huawei`, `honor`. |
| `--motion-format FORMAT` | Explicit Motion Photo format: `pair`, `pvt`, `jpeg`, or `heic`. |
| `--apple FEATURES` | Comma-separated Apple features: `portrait`, `portrait-oppo`, `styles`, `cinematic`. Currently one feature per run; combining multiple features (e.g. `portrait,styles`) exits with status `2`. Requires `--target apple` if `--target` is set. |
| `--inference-backend auto\|portable\|apple` | Default `auto`. The explicit `portable` backend uses no models for single-file `portrait-oppo` and center-focus `cinematic`. Other features have separate model and platform requirements. |
| `--models-dir DIR` | Directory containing local `models.json` and ONNX weights for `--inference-backend portable` (overrides `XDREMUX_MODELS_DIR`). |
| `--model-profile standard\|high-quality` | Default `standard`. Selects the commercially safe portable ONNX model profile from `models.json`. |
| `--allow-research-models` | Explicitly admits user-supplied research-only weights (such as Depth Pro 2) marked `research_only: true` for non-commercial research use. |
| `--focus-point X,Y` | Requires `--apple portrait`. Normalized upright focus coordinates in `[0, 1]` overriding automatic subject selection. |
| `--portrait-aperture F` | Requires `--apple portrait`. Simulated f-number in `[1.0, 32.0]` for single-photo Portrait rendering metadata. |
| `--focal-length-35mm MM` | Requires `--apple cinematic`. Overrides automatic recorded-metadata or GeoCalib focal selection. |
| `--aperture F` | Requires `--apple cinematic`. Defaults to `2.8`. Supplies an assumed capture aperture. |
| `-j, --jobs N` | Positive integer. Defaults to available parallelism capped at `4`, fallback `1`. |
| `--resume` | Requires `-o <DIR>`. Reuses completed Motion Photo work from `.xdremux-motion-photo-checkpoint.jsonl.v4` inside `-o` only when durable provenance matches, then retries remaining items. |
| `--categorize` | Publishes converted assets directly into classification folders. Incompatible with `--in-place` and `--apple cinematic`. |
| `-y, --yes` | Confirms unverified target warnings in non-interactive runs. |
| `--json` | Emits one machine-readable JSON receipt (`"command": "convert"`) for both single-file and batch runs. |

A failed feature does not silently switch to another profile. Required source data or native capabilities must exist before publication.

### DNG Photographic Styles

```bash
xdremux convert photo.dng --apple styles -o photo.heic
xdremux convert photo.dng --apple styles -o photo.heic --inference-backend portable --models-dir ./models
```

Passing an OPPO Find X9 Ultra DNG (with a full-size Display P3 JPEG and half-size ISO Gain Map) to `xdremux convert --apple styles` produces a new HEIC containing B-conservative Photographic Styles V1 and Texture Styles (macOS 27 on Apple silicon with the Apple adapter, Metal/Vision, and LibRaw `dcraw_emu` on `PATH`). `--inference-backend` controls whether Texture Styles uses the macOS Apple adapter (`apple`, or `auto` by default) or the portable ONNX + clean-room CPU path (`portable`, or `auto` with `--models-dir` / `--model-profile high-quality` / `--allow-research-models`). Existing destinations and `--in-place` are always rejected. See [DNG Photographic Styles](apple-features.en.md#dng-photographic-styles).

### PVT directory output

```bash
xdremux convert IMG_001.heic -o capture.pvt --motion-format pvt
xdremux-dev validate capture.pvt --json
```

This example requires a supported Motion Photo. `capture.pvt` contains `capture.heic`, `capture.mov`, and `metadata.plist`. The plist stores `PFVideoComplementMetadataVersionKey` as the string `"1"`.

Packaging preserves the generated pair's bytes, identifier, and cover time. Existing files, directories, and symbolic links are preserved and rejected. Existing PVT packages and their members are never conversion inputs for `convert`, `hdr-look`, or `categorize`.

### Apple Portrait and Live Photo Styles

```bash
xdremux convert portrait.heic -o portrait_apple.heic --apple portrait
xdremux convert portrait.heic -o portrait_oppo.heic --apple portrait-oppo
xdremux convert portrait.heic -o source_masks.heic --apple portrait-oppo --inference-backend portable
xdremux convert portraits/ -r -o converted/ --apple portrait-oppo -j 2
xdremux convert motion.jpg --apple styles --motion-format pvt -o motion.pvt
xdremux convert motion.jpg --apple styles --inference-backend portable --models-dir ./models --motion-format pvt -o motion.pvt
xdremux convert motion.jpg --apple styles --apply-style amber --style-tone -0.25 --style-color 0.2 --style-intensity 0.9 --motion-format pvt -o styled.pvt
```

`--apple portrait` requests the complete 5-matte Apple Portrait resource set (macOS Apple adapter or cross-platform `--inference-backend portable`). `--apple portrait-oppo` uses OPPO depth and available masks without Vision (reduced effects). For a single input, select `--inference-backend portable` to write a new HEIC without an adapter or models. This path requires the original OPPO resources. It rejects in-place and batch requests. `--apple styles` supports HDR stills (macOS or portable), supported DNG previews (macOS), and Apple Live Photos (macOS Apple adapter by default, or cross-platform via explicit `--inference-backend portable`, which uses local `xdremux-infer` models, FFmpeg for video decoding and Mode B primary encoding, and in-process `libheif` + `x265` for auxiliary HEVC tracks).

Mode B and portable Live Photo Styles are experimental. Mode B accepts one Motion Photo with a new pair or PVT destination. Batch and resume do not support Mode B. Verify the result on the target device before relying on Photos editing, saving or reopening.

Passing `--apply-style <CAST>` (`standard`, `amber`, `gold`, `rose-gold`, `neutral`, `cool-rose`, `vibrant`, `natural`, `luminous`, `dramatic`, `quiet`, `cozy`, `ethereal`, `muted-bw`, `stark-bw`), `--style-tone <F32>` (`[-1.0, 1.0]`), `--style-color <F32>` (`[-1.0, 1.0]`), or `--style-intensity <F32>` (`[0.0, 1.0]`) enables opt-in Mode B (`bypassed = 0`), actively applying the style to the Live Photo video (re-encoding the primary video track) and attaching per-frame reverse `Key 1` (1,152 bytes) and `StyleDeltaMap` auxiliary track. These flags require `--apple styles`.

### Batch and recovery options

Passing multiple inputs, a directory, `-o <DIR>`, `--resume`, or `--categorize` runs the deterministic batch planner:

- Directory scanning is non-recursive unless `-r`/`--recursive` is set, and skips symbolic links, hidden entries, PVT directories, and generated `.xdremux` outputs.
- Normal discovery selects HEIC, HEIF, JPG, and JPEG candidates; `--apple cinematic` selects MOV, MP4, M4V, AVI, and MKV candidates.
- `--resume` requires `-o <DIR>` and stores the v4 Motion Photo journal at `<DIR>/.xdremux-motion-photo-checkpoint.jsonl.v4`, binding source SHA-256, output route, format, editing intent, and member digests.
- Each item reports its own success or failure; earlier successful outputs remain intact if another item fails.

Portable tests do not establish native gallery support. Use the [Android device verification matrix](validation/android-motion-gallery-matrix.en.md) before claiming Google Photos, OPPO Gallery, or Samsung Gallery acceptance.

## `hdr-look`

```bash
xdremux hdr-look capture.HEIC capture.MOV --motion-format pvt -o results
xdremux hdr-look /path/to/folder -r -o results
xdremux hdr-look capture.HEIC --no-de-ltm --hdr-upconvert -o native-look
```

Both `--de-ltm` and `--hdr-upconvert` default to enabled.

- **De-LTM** renders stills from the embedded Photographic Styles resources. Stills keep their compressed SDR primary and use an ISO 21496-1 RGB Gain Map for HDR. Live Photo video uses unstyled color, a 203-nit diffuse white, and a 1000-nit shoulder.
- **Original look** with `--no-de-ltm --hdr-upconvert` copies a still with a valid ISO or Apple HDR Gain Map byte for byte. Live Photo video keeps its styled color and diffuse tone mapping, matching highlight gain to the paired still.

Disabling both `--no-de-ltm` and `--no-hdr-upconvert` exits with usage status `2`. De-LTM and Live Photo HLG require Apple silicon, macOS 27 or newer, and the Apple adapter.

Live Photo video uses Main 10 HEVC with BT.2020 HLG. `--motion-format pair` creates sibling HEIC and MOV files by default; `--motion-format pvt` publishes a `.pvt` package. Standalone photos produce a single HEIC in either setting.

Without `-o`/`--output`, XDRemux creates an `HDR-Look-<id>` directory beside the first input. `-r`/`--recursive` scans subdirectories while skipping symlinks, PVT packages, and generated outputs. `--dry-run` emits a JSON plan without writing files or calling the adapter. `--json` emits a batch receipt on stdout.

## `categorize`

```bash
xdremux categorize photo_dump/ -r -o categorized/ --dry-run --json
xdremux categorize photo_dump/ -r -o categorized/
```

Positional `<INPUT>...` and `-o`/`--output <DIR>` are required. Directory scanning is non-recursive by default; pass `-r`/`--recursive` to descend into subdirectories. `--dry-run` reports the plan without publishing files. `--json` produces a structured receipt.

The command copies assets into folders by asset type and primary capture mode. A validated Live Photo still and MOV are one asset. Explicit symbolic-link inputs are rejected. Directory discovery skips symbolic links and PVT directories.

## `models`

```bash
xdremux models list --models-dir /path/to/models --json
xdremux models verify --models-dir /path/to/models --model-profile standard
xdremux models verify --models-dir /path/to/models --allow-research-models
```

Inspects or verifies a local `models.json` manifest and `xdremux-infer` ONNX Runtime availability without downloading files. `verify` checks SHA-256 checksums for every profile model and rejects entries marked `research_only: true` (including `kind: "depth_pro_2"`) unless `--allow-research-models` is explicitly passed.

## Portable Cinematic center focus

```bash
xdremux convert ordinary.mov --apple cinematic --inference-backend portable --focal-length-35mm 35 -o pending.mov
```

The portable path writes one new MOV with a virtual center focus region. Supply a fixed 35 mm equivalent. The structural check covers a restricted set of unrotated AVC inputs. See [input limits and independent validation](cinematic.en.md). An Apple consumer still needs to preprocess this file.

## Cinematic video on macOS

```bash
xdremux convert ordinary.mp4 -o pending.mov --apple cinematic
xdremux convert videos/ -r -o converted/ --apple cinematic -j 2
```

The command generates new pending Cinematic metadata from decoded video frames and copies compressed video and audio samples into a new MOV. The destination must have a `.mov` extension and must not exist. The source is never replaced.

Before publication, public `CNAssetInfo` must report `needsPreprocessing`, resource status `ready`, and `isPreprocessed == false`. The MOV has no materialized raster disparity track.

Focal input is chosen automatically: explicit `--focal-length-35mm MM`, then a fixed recorded 35mm-equivalent tag read by ExifTool, then the installed GeoCalib helper when the tag is absent or unknown. `--aperture F` defaults to `2.8`. Both parameters require `--apple cinematic`. See the [Cinematic envelope contract](cinematic.en.md).

## Internal `xdremux-dev` commands

Build with `cargo build --locked -p xdremux-cli` (produces both `target/debug/xdremux` and `target/debug/xdremux-dev`).

### `xdremux-dev inspect`

```bash
xdremux-dev inspect IMG_001.heic
xdremux-dev inspect IMG_001.heic --json
```

Reports parsed source facts (asset kind, HDR mode, Gain Map data, Motion Photo video range, presentation timestamp).

### `xdremux-dev validate`

```bash
xdremux-dev validate output.heic --semantic --json
xdremux-dev validate output.heic --apple-styles --json
xdremux-dev validate output.heic --apple-portrait --json
xdremux-dev validate capture.pvt --json
xdremux-dev validate IMG_001_pq.heic --hdr-profile bt2020-pq --decode-hdr --json
```

Checks supported ISO HDR HEIF, two-image JPEG, Apple Portrait HEIF (`--apple-portrait`), Styles/Texture HEIF (`--apple-styles`), a Live Photo pair member, or a three-member PVT directory. `--inference-backend auto|portable|apple` selects native macOS framework readback (`evidence_class: "native-framework"`) or pure-Rust structural validation (`evidence_class: "portable-structural"`).

### `xdremux-dev reconstruct-styles`

```bash
xdremux-dev reconstruct-styles --input original.HEIC --output-dir reconstructed
```

Reconstructs relative scene HDR from embedded Apple Photographic Styles data while preserving SDR (macOS). Supports `--max-edge` and `--display-headroom 2|4|8`. See [Photographic Styles HDR reconstruction](styles-reconstruction.en.md).

### `xdremux-dev live-style-bench`

```bash
xdremux-dev live-style-bench strip native.pvt -o stripped/
xdremux-dev live-style-bench splice --native native.mov --candidate candidate.mov --ablation D -o ablated_d.mov
xdremux-dev live-style-bench inspect movie.mov --json
```

Supports self-supervised paired Live Photo Styles benchmarking and single-variable ablations (`A` Linear Thumbnail, `B` Key 3 GTC, `C` Key 4 + `h` + scaled Linear Thumbnail, `D` Person/Skin/Sky semantic mattes, `E` Texture metadata, `F` full candidate overlay) without modifying primary compressed video, audio, or `still-image-time` tracks.

## Exit status and JSON

| Exit code | Meaning |
| --- | --- |
| `0` | Success, help, or version output. |
| `1` | Runtime conversion, validation, or output failure. A batch can have successful items and still return `1`. |
| `2` | Syntax, usage, input discovery, or planning error. |

`convert`, `hdr-look`, `categorize`, `models`, `xdremux-dev inspect`, and `xdremux-dev validate` accept `--json`. Human output is the default. Language selection leaves the structured schemas unchanged.

## Product policy and Apple adapter

The engine and runtime select source reconstruction, Gain Map layout, metadata routing, camera-tail handling, and codecs. Use `xdremux-dev inspect`, structured results, and development checks to observe these decisions.

Rust owns feature policy, data models, metadata assembly, validation, and publication. `xdremux-apple-adapter` calls ImageIO, Vision, Core Image, Core ML, VideoToolbox, and other required Apple APIs. It returns operation results and observed facts.

A successful parser or adapter check proves only the contract that it tested. Visual equivalence and interactive Photos editing require separate evidence from the relevant environment.
