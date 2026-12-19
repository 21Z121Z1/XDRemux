# Apple editing features

English | [简体中文](apple-features.md)

XDRemux exposes Apple editing features through the Rust `xdremux` CLI. Rust owns product policy and file publication. The Swift/Objective-C adapter performs the required Apple framework operations.

This guide describes Photographic Styles, Texture Styles, and Apple Portrait. The experimental video command has a separate [Cinematic guide](cinematic.en.md).

## Availability and commands

The complete product and Apple adapter require Apple silicon (`arm64`) and macOS 27 or newer. The adapter has no Intel build. It checks the host before it reports capabilities or executes an operation.

The portable Rust core retains Linux, Windows, and macOS tests. These checks do not establish Apple feature availability on those hosts. A supported host still needs the required APIs, source resources, GPU results, and final-file validation.

| `convert` `--apple` value | Requested result |
| --- | --- |
| `--apple styles` | Photographic Styles and Texture Styles for HDR Gain Map stills (macOS Apple adapter or cross-platform `--inference-backend portable`), supported OPPO DNG previews (macOS), and macOS Apple Live Photo output. |
| `--apple portrait` | Apple Portrait with the complete 5-matte semantic resource set, supporting OPPO Portrait HEIC and arbitrary HDR or pure SDR stills via `--inference-backend portable` (pure SDR never fabricates an HDR Gain Map). |
| `--apple portrait-oppo` | Apple Portrait from OPPO depth and available source masks, without Vision. |
| `--apple cinematic` | Experimental pending Cinematic metadata for ordinary video. See the [Cinematic guide](cinematic.en.md). |

`--apple` accepts a comma-separated list for future multi-feature support, while currently rejecting unsupported combinations (such as `portrait,styles` or `portrait,portrait-oppo`) with exit code 2. Apple editing features also require `--target apple` when `--target` is set. Low-level adapter, donor, backend, and solver controls are not public product options. The [CLI parser](../crates/xdremux-cli/src/lib.rs) defines the current combinations.

Standard HDR, OPPO-compatible output (`--target oppo`), Motion Photo conversion, batching, categorization, and portable model verification remain public Rust product operations; internal inspection and validation live in `xdremux-dev`.

## Platform boundary

| Layer | Responsibility |
| --- | --- |
| Rust CLI | Express the requested product operation. |
| Rust engine | Define resource models, compatibility rules, and validation policy. |
| Rust runtime | Run operations, assemble resources, validate output, and publish files. |
| Apple adapter | Call ImageIO, Core Image, Vision, Core ML, AVFoundation, VideoToolbox, and other required frameworks. |

`xdremux-apple-adapter` is a distributable component used by Rust. It is not a public conversion CLI.

The runtime communicates with the adapter through a versioned helper-process protocol with bounded messages and operation timeouts. Each conversion reuses one session that starts on demand. A timeout, crash, or framing error terminates that session. Transport remains private to the runtime.

ImageIO auxiliary probing reports concrete observations. These include ISO Gain Map, disparity, Portrait Effects Matte, and skin, hair, teeth, and glasses masks. The adapter does not decide whether the complete product result is valid. `xdremux-engine` makes that decision through `AppleImageAuxiliaryFacts` and the resource contract.

New adapter operations must return the framework facts or results that Rust needs. Product decisions remain in Rust. See [apple_adapter.rs](../crates/xdremux-runtime/src/apple_adapter.rs) and [apple.rs](../crates/xdremux-engine/src/apple.rs).

## Photographic Styles

Rust owns source-dependent style generation, constrained search, key 1 and plist synthesis, resource graphs, validation, and publication. The adapter supplies framework observations and encoding operations.

Research producers, model experiments, donor diagnostics, and RAW experiments remain research tools. They do not define another runtime or public conversion path.

### DNG Photographic Styles

Passing a `.dng` input to [`xdremux convert --apple styles`](cli.en.md#dng-photographic-styles) accepts a specific OPPO Find X9 Ultra DNG 1.4 layout. It checks the 16-bit BGGR mosaic, dual-illuminant camera profile, full-size Display P3 JPEG, matching orientation (Exif 1 or 6) and half-size ISO Gain Map. The map must use the base color space and one parameter set. A three-component map retains its RGB channels.

B-conservative registers the camera rendering against the embedded JPEG. The DNG profile guides a bounded correction to the JPEG. The producer uses 15% of the learned change for both the coefficients and the Delta target. It encodes the spatial Delta as a single Main10 HEVC image and fits the tone curve from the decoded Linear Thumbnail.

DNG `--apple styles` also generates Texture Styles from the DNG's embedded Display P3 preview before publication. With `--inference-backend apple` (or `auto` without portable overrides), it uses the macOS Apple adapter (`XDTextureNative`). With `--inference-backend portable` (or `auto` with `--models-dir`, `--model-profile high-quality`, or `--allow-research-models`), it orients the embedded preview JPEG and Display P3 linear guide upright (Exif 1 or 6), invokes `xdremux-infer`, computes clean-room CPU `Mattify`, `UnderEyeBrightening`, and `SkinSmoothingStandalone` statistics, encodes the 13 semantic masks plus matched person instances via `libheif`, and patches MakerApple tag 25 (`0x00202000`) while preserving every original primary, Gain Map, and Styles V1 payload.

Missing native capabilities, insufficient registration evidence, failed structural or Texture validation, or failed reverse rendering prevent publication. Before publishing, DNG `--apple styles` requires pure-Rust Styles + Texture structural validation, native `XDTextureNative` readback (with exact person count on the portable path), and preview-resolution `styles-decode-reverse` readback. The combined output satisfies `xdremux-dev validate --apple-styles`. These checks establish `portable-structural` and `native-framework` evidence only; interactive full-resolution Photos editing, Texture strength response, save, and reopen require separate device verification.

### Live Photos from Motion Photos

```bash
xdremux convert OPPO_MOTION.jpg --apple styles --motion-format pvt -o Live.pvt
```

Single-file `convert` supports Apple pair and PVT output on macOS with the Apple adapter. The source must produce a cover with an ISO HDR Gain Map and a decodable motion complement with exact frame times starting at zero. Batch and Android Motion Photo outputs reject this combination.

XDRemux decodes the source motion complement into a small linear-light BT.2020 image for each presentation time. It generates an Apple Log Linear Thumbnail and a tone curve for each frame, with a common exposure scale for the clip. Those resources and the neutral Texture state are timed to the original video. The output retains the original compressed video and audio samples and their presentation times. The cover uses the still-image Styles generator.

On macOS 27.3, the repository's [headless Photos check](../scripts/apple/check_live_photo_styles.py) uses the public ColorOS 16 HLG fixture. It verifies Tone and Color response over the clip and an edited Main10 HLG export with audio. Enabling Photographic Styles reduces highlight codes in this fixture. Photos reads the motion Texture state. With Photographic Styles disabled, Glowy produced no measured change on this motion complement. Interactive Photos controls, save/reopen, and display brightness require separate device verification.

### Texture Styles from the same switch

`--apple styles` generates Texture Styles as part of the same operation. There is no separate Texture option. Use `xdremux-dev validate --apple-styles` to check a Styles output; a plain HDR output does not satisfy that check.

Texture generation needs the private Vision and CMImaging APIs tested on macOS 27. A missing API or failed native operation rejects the entire Styles transaction before publication.

The analysis and output have different roles:

- ImageIO produces an upright sRGB analysis image with a maximum dimension of 1024 pixels.
- The output retains the full primary image, HDR Gain Map, Styles Linear Thumbnail, and existing item payloads.
- Analysis cannot recover RAW data or Apple capture-time processing.

Vision provides face landmarks, signed pose angles, person instances, and semantic masks. Maximum total mask overlap matches each measured face to a distinct person instance. Rust requests Mattify, UnderEyeBrighten, and SkinSmoothStandalone statistics for each matched person. All effects use the same inferred geometry and masks.

The native operation order is `setup`, `prewarm`, `prepareToProcess:`, `calculateStats`, `process`, GPU fence, and final `finishProcessing`. Analysis, inference, statistics, and final readback use separate typed requests and results. The Rust runtime's [adapter client](../crates/xdremux-runtime/src/apple_adapter/texture.rs) owns native report decoding and workfile names.

A helper acknowledgement alone does not prove statistics generation or permit publication. GPU completion, lifecycle, input binding, and final-byte readback checks still apply.

Rust combines only the statistics returned by the native operations. It omits successful but empty optional groups. A scene without matched faces gets an empty people array, not a template person. Nose, lip, eyebrow, and hand protection use regions derived from native landmarks or hand poses. Ear and tattoo protection are disabled for this derived edit. This does not reproduce the complete camera FSINC producer.

The Rust HEIF writer adds a version-3 Texture plist, separately encoded masks, and exact per-instance XMP reference keys. Its tuning profile selects a derived edit. It does not replace EXIF camera identity, exposure, lens, date, or capture UUID.

After relocation, the writer checks every original item payload. Before atomic publication, Apple's parser must read back the same person count, reference keys, geometry, and statistics.

On macOS 27, run the fixture check:

```bash
python3 scripts/apple/check_texture_styles.py --all-fixtures --output /absolute/path/new-texture-results
```

This checks real ProXDR conversion, batch conversion, unchanged primary and Gain Map HEVC, and preservation of existing output after failure. Earlier SDR research candidates have user-reported Photos activation. That feedback does not certify every full-resolution HDR product output, effect response, save, or reopen.

The implementation is in [apple_texture.rs](../crates/xdremux-runtime/src/apple_texture.rs) and [XDTextureNative](../Sources/XDTextureNative).

### SmartStyle edit state

The Standard Styles resource set also needs SmartStyle state in Apple MakerNote tag 84 (`0x0054`). The coefficient plist is a separate input. Successful plist parsing does not establish the photo's edit state.

Rust defines the required integer edit fields, including Standard Texture state. ImageIO merges those fields into the existing MakerApple dictionary. It does not add camera identity or a UUID. Other entries and unmodified cells remain intact.

Before publication, Rust stages the complete assembled file and asks ImageIO to read its integer dictionary cells. Missing or changed required fields reject the conversion before an existing output is replaced. An older adapter that ignores the added metadata request cannot silently publish an incomplete Styles file.

Native readback does not establish Photos controls, Tone/Color response, or save/reopen behavior. Those claims require device evidence.

### HDR reference for the Linear Thumbnail

The Styles Linear Thumbnail stores Apple Log codes for scene-linear Display P3 HDR reconstructed from the SDR base and Gain Map. It does not store a copy of the SDR image codes.

The Apple adapter reads the SDR and expanded HDR representations through Core Image at the base image's original resolution. The framework interprets the source ICC/nclx and `tmap` colorimetry, including the gain-map application primaries, gamma, offsets and headroom. It returns both images as extended-linear Display P3 RGBA32F. Rust preserves the float RGB samples and the bitmap's top-down row order. This path has no RGB8 intermediate or unconditional sRGB transfer-function decode.

Readback renders at most 128 rows per call and streams the float bytes to a temporary file before atomic publication. It releases each representation's rendering resources before reading the next. This bounds staging memory without reducing resolution or precision.

After reconstruction, an area box filter reduces the image in linear light to the 1024-pixel-class thumbnail. Rust divides each channel by `baseline_exposure`, stored in Styles plist key `4`, then applies Apple Log.

The Apple Log transfer, `[0, 1]` code range, and auxiliary color signaling remain unchanged. The encoder inverts the macOS 26A434 exponential decoder, `_appleLogToLinear` / `sw_appleLogToLinear`. That decoder does not use a quadratic toe, so this encoder does not use one. The camera-side encoder toe remains unverified.

The thumbnail uses Display P3 primaries after color conversion from the source. It does not use the BT.2020 color space used by Apple Log video. It also does not relabel the thumbnail as sRGB, PQ, HLG, or linear.

Coefficients use the decoded image in display orientation. Before RGB16 encoding, Rust reverses the primary item's complete rotation and mirror sequence. Stored Linear Thumbnail and Style Delta Map items use the primary coded geometry. They preserve the relative order of `irot` and `imir`.

A Gain Map or Styles item with an incompatible aspect ratio is rejected. `encoding_gain` is renderer metadata, not another exposure divisor.

The codec receives 16-bit Apple Log codes. VideoToolbox converts them to 10-bit video-range 4:2:0 and encodes Main10 HEVC. The input does not pass through RGB8 quantization, so the encoder can use the 10-bit range. HDR values above SDR white remain represented.

This reference derives from the rendered HDR appearance. It cannot recover RAW data or capture-time processing already lost from the source.

### Styles coefficient fields

The 26A434 `PISemanticStyleFilter` consumer determines how XDRemux constructs these fields.

| Field | Stored form | Construction and limit |
| --- | --- | --- |
| Key `3` | One 256-node curve, sampled independently for each channel. | The x value is `min(S, 1)` after the plist base gain. There is no luminance reduction or percentile normalization. |
| Keys `c` and `d` | Two 32×32 guide maps. | Each cell stores an area mean. `c` represents the primary image. `d` represents the linear thumbnail. |
| Key `1` | An x-major 12×9×8×10×3 half array. | Each spotlight cell and luminance plane is fit separately with a quadratic basis. Constant and linear residuals share the style's linear box; quadratic residuals use its quadratic box. Standard is 1/4 and 3/16, Gold is 3/4 and 5/8, and every other style is 3/8 and 1/4. |

Key `3` is the monotone projection of observed primary-channel means. The consumer's extra exposure `E` is a render parameter. It is not included in this curve.

Downstream `LinearGTCImage` statistics and the reported fit error use the written key-3 nodes after the measured macOS inverse-sRGB decode on the fixed 65535 scale. They do not use the pre-quantization fit. The 256 decoded nodes remain f32, and the repeated final wire word is ignored. The iPhone firmware endpoint-normalized half table belongs to a separate binding.

For keys `c` and `d`, the consumer upsamples both guides with its guided filter (`r = 1`, `eps ≈ 0.05`). It then forms:

```text
q = mix(mix(d, c, l_b), mix(d, c, l_f), m)
```

The maps do not use a fixed affine scale and do not multiply luminance directly. Later shader stages that consume `q` have not been inverted. These means therefore do not solve the local tone transform.

Key `1` uses the basis `[1, R, G, B, R², RG, RB, G², GB, B²]`. Its polynomial reads the displayed primary. A caller can fit that primary toward another RGB image; coefficients that local samples cannot identify retain the identity residual. Plane weights use the verified `inputIsLinear = false` formula in `f64`, not half precision. The optional 3×3 spatial filter is not applied.

The fit clamps each residual to the box for the style being written. `Standard` and `Gold` select their own boxes. Amber, Bright, Natural, and any other or unrecognized name use the third box. The plist does not store the box.

The generated Standard payload is the identity polynomial. Photos applies key 1 to the displayed primary. The ratio from that primary to the linear-thumbnail codes, including the per-channel ratio of a 3-channel gain map, does not fit in the Standard box. The clamped quadratic then uses cross-channel terms and paints a 12×9 color grid. The linear thumbnail and key 3 still carry the scene and the global tone curve.

At background and foreground local tone mapping (LTM) values of 1, the semantic-tone stage returns the primary image. This is the captured `tone=0` setting. The stage does not read the thumbnail or curve, so a tone-zero render cannot measure either resource.

Photos Tone ±1 and Color ±1 slider positions are not source facts. The portable formula check is `apple_style_semantic_tone_channel`. Baseline exposure and base gain retain the source-distribution calibration. The reconstruction does not replace those calibration coefficients.

The owning implementations are [apple_photographic_styles.rs](../crates/xdremux-engine/src/apple_photographic_styles.rs) and [apple_styles.rs](../crates/xdremux-runtime/src/apple_styles.rs).

### Native Styles checks

The native tone experiment runs separately from product conversion. It checks out `21Z121Z1/Photographic_Style_Research` at `37dd551`. It runs `consumer-model/harness/run_tone_sweep.py` on the `xcode-27` image through [research.yml](../.github/workflows/research.yml).

The test sets only `inputToneBias`. It has no color control. The tone values are −1, −0.75, −0.5, −0.35, −0.15, 0, 0.15, 0.35, 0.5, 0.75, and 1.

The Apple samples are `Apple_Native_Samples/IMG_0032.HEIC`, `IMG_0033.HEIC`, and `research/vm-native/samples/IMG_2600.HEIC`, `IMG_2604.HEIC`, and `IMG_2608.HEIC`. Three converted ProXDR fixtures use the same tone values. Before other renders are accepted, tone zero for `IMG_0032.HEIC` must report zero differing half components.

The report records mean luminance, channel means, monotonicity, tone-related plist fields, and `|L(−1)−L(0)| / |L(+1)−L(0)|`.

The product consumer regression uses RGB UHDR and monochrome LHDR fixtures. It decodes the encoded thumbnail and checks the HDR Log target and unchanged primary HEVC. Run it on the required Mac host:

```bash
bash scripts/apple/check_rust_style_consumer.sh
```

When `XDREMUX_STYLES_ACCEPTANCE_DIR` is set, the check retains the actual v15 product HEIC and its native Texture resources. It also retains each fixture's `linear-thumbnail-roundtrip.json` report. These files are diagnostics, not Photos acceptance evidence.

The read-only inspector follows declared file/idat storage and validates extent bounds. It does not patch the product to v16. The separate version-only research control remains a one-byte experiment. Photos import, editing, save, and reopen require device checks.

## Provisional system Gain Map

The default encoder writes XDRemux's own log gain. `XDREMUX_SYSTEM_GAIN_MAP=1` selects a separate prototype.

Rust reconstructs scene-linear Display P3 HDR and builds an HDR appearance with a provisional guided filter. SDR local weight 1 preserves the SDR appearance as an identity transform. Rust then submits both images to the Apple adapter.

The adapter calls `CIContext.writeHEIFRepresentationOfImage` with `.RGBA8` and Display P3 for the SDR image. It submits half-float linear HDR through `kCIImageRepresentationHDRImage`. It sets headroom with `-imageBySettingContentHeadroom:`. The header provides no Swift overlay name for that method.

`kCIImageRepresentationHDRGainMapAsRGB` is true, which requests a color ratio from Core Image. Rust does not supply `kCIImageRepresentationHDRGainMapImage`.

Styles coefficients and the Linear Thumbnail reuse the exact submitted SDR/HDR pair, including SDR quantization and half-float HDR. They do not interpret the new Gain Map with the original OPPO map's channel or scale parameters. Failed readback rejects the measurement before an existing output can be replaced.

### API requirements

The API names and introduction versions come from macOS 27 SDK headers. The inspected headers are `CIContext.h`, `CIImage.h`, `CGImage.h`, `CGImageSource.h`, `CGImageDestination.h`, and `CGImageProperties.h`.

| API or property | SDK introduction version or restriction |
| --- | --- |
| `writeHEIFRepresentationOfImage` | macOS 10.13.4. |
| HDR-image option and `contentHeadroom` | macOS 15. |
| `imageBySettingContentHeadroom` | macOS 26. Headroom in `(0, 1)` is not permitted. |
| `kCGImageDestinationEncodeGenerateGainMapWithBaseImage` | macOS 16. The dictionary value type is undocumented, so the prototype does not call it. |

These versions do not lower the complete product's arm64/macOS 27 requirement or establish availability of private Styles and Texture SPI. Rust sends `max(1, measured peak)` from the half-float values actually submitted to the encoder.

### Readback and unresolved behavior

Readback sets `kCGImageSourceDecodeRequest` to `kCGImageSourceDecodeToHDR`. It sets `kCGImageSourceGenerateImageSpecificLumaScaling` to false, then renders extended-linear Display P3 half-float values.

The report includes both `kCGImageAuxiliaryDataTypeHDRGainMap` and `kCGImageAuxiliaryDataTypeISOGainMap`. Their presence in an output is a measured result, not a consequence of header declarations.

Styles assembly still requires exactly one `tmap` item with its `dimg` graph. If the system output lacks that graph, assembly fails and the report records the conflict. Photos import and editing still require device evidence.

The guided filter is not a port of `guided.py`, which is absent from the public research checkout. Its provisional settings are radius 1, epsilon 0.05, half-size coefficients stored through `f16`, HDR local weight 0, and SDR local weight 1. `XDREMUX_SYSTEM_GAIN_MAP_MAX_EDGE` limits prototype geometry. The workflow sets it to 256.

See [system_heif_hdr.rs](../crates/xdremux-runtime/src/system_heif_hdr.rs) and [CoreImageHeifHdr.swift](../Sources/XDRemuxAppleAdapter/CoreImageHeifHdr.swift).

## Apple Portrait

Rust owns source preflight, OPPO block parsing, focus and orientation policy, container processing, Gain Map policy, REND generation, and auxiliary manifests. It also owns routing, output names, validation, and atomic publication. ImageIO reports auxiliary-resource facts. The adapter performs framework operations required by the Rust transaction.

For the complete profile, the adapter submits each Vision segmentation request through a separate image request handler. This avoids the compound-request path where mixed segmentation request types caused an observed macOS 27 beta crash. Required semantic roles and output validation remain unchanged.

A failed request stops the operation. The adapter does not retry that request or substitute the OPPO source-native profile.

### Source-native profile and reduced effects

`--apple portrait-oppo` uses OPPO source data without Vision. The default path uses ImageIO and Core Image on macOS. For a single file, `--inference-backend portable` uses Rust and libheif with no Apple adapter or inference model. Supply a new `.heic` destination. Batch and in-place operations are unavailable on this path.

The portable writer resizes each available mask in the unblurred JPEG's coded coordinates and applies the display transform through the carrier. Its structural check requires the source matte set, the primary Focus relationship, disparity and ISO gain. Bilinear interpolation can change edges relative to the native guided filter. A generic five-matte validation still requires all five roles.

| Resource | Source-native profile |
| --- | --- |
| ISO Gain Map | Preserved from the source. |
| Disparity, focus, aperture, and REND | Derived by Rust from OPPO depth, capture data, and source metadata. |
| Portrait Effects Matte | Added only when the OPPO person plane has credible foreground. |
| Hair matte | Added only when the OPPO hair plane has credible foreground. |
| Skin, teeth, and glasses mattes | Absent. No substitute masks are generated. |

Effects are reduced compared with the complete `--apple portrait` profile. Low-resolution or missing masks can reduce subject separation and hair detail. Semantic relighting and related edits can be limited.

A depth-only output can satisfy the source-native contract. It is not equivalent to the complete semantic resource set. An OPPO pet plane is never relabeled as a person or hair matte.

The source-native profile never falls back to Vision. Missing required depth or metadata causes failure before publication. The complete profile retains its strict resource requirements. Both profiles use the same Rust conversion and publication path.

The native regression uses two real OPPO Portrait fixtures. ImageIO checks single-file and serial or parallel batch output. The test rejects any attempted Vision operation. It also checks that failed preflight preserves existing output. Run it on the required Mac host:

```bash
python3 scripts/apple/check_rust_cli_oppo_portrait.py
```

## Live Photo Photographic Styles and compatibility policy

Ordinary Motion Photo to Live Photo conversion belongs to Rust and does not use the Apple adapter. Live Photo Photographic Styles (`--apple styles`) keeps all scene reconstruction, temporal matte stabilization, exposure/base-gain/GTC calibration, per-frame Texture face attitude metadata, and Mode B reverse Key 1 learning in Rust (`xdremux-hdr`, `xdremux-engine`, `xdremux-runtime`), while the Apple adapter or Portable backend provides only decoding, semantic observations, and HEVC encoding:

Mode B and portable Live Photo Styles are experimental. Verify the result on the target device before relying on Photos editing, saving or reopening.

- **Mode A (default, `bypassed = 1`)**: Preserves the original primary video and audio compressed bitstreams and exact presentation PTS. Attaches full-frame-rate 10-bit Main10 Linear Thumbnail, motion-compensated temporally stabilized Person/Skin/Sky semantic matte auxiliary tracks (preserving empty scenes without fabricating masks), joint still-cover + video low-frequency scene-linear calibration (with explicit single-video fallback when the cover lacks a Gain Map or geometric correlation `< 0.5`), decoupled storage exposure (`Key 4`) and Base Gain (`h`), constrained monotone GTC (`Key 3`), and per-frame `texturestyle-info` face attitudes.
- **Mode B (opt-in `--apply-style <CAST>` / `--style-tone` / `--style-color` / `--style-intensity`, `bypassed = 0`)**: Applies the requested Photographic Style cast and parameters to the Live Photo video, re-encodes the styled primary video while preserving presentation timestamps and companion tracks, learns per-frame `4×3×4×4×3` FP16 reverse `Key 1` (1,152 bytes) coefficients, and encodes the quantized-Key-1 residual `StyleDeltaMap` auxiliary track.
- **Self-supervised benchmark & ablation (`xdremux-dev live-style-bench` and `scripts/apple/benchmark_live_photo_styles.py`)**: Losslessly strips Photographic Styles, Texture, and semantic matte resources from native iPhone Live Photos and splices single-variable candidate resources (ablations A–F) for 3-layer paired evaluation (Metadata, Intermediate, Apple Photos Render) and `NUVideoUtilities` semantic-candidate verification.

Product compatibility decisions remain in Rust. These include source-resource requirements, conflicts with OPPO-compatible output, and publication rules for supported requests. Extending the adapter protocol must not move these decisions into the adapter.

## Cross-platform Apple-SPI-free inference (`--inference-backend portable`)

On Linux, Windows, and macOS without Apple SPI, `--inference-backend portable` (or `auto` when `xdremux-apple-adapter` is absent for stills) executes Apple Portrait, Photographic Styles, Texture Styles, and Live Photo Photographic Styles through the portable Rust stack plus the local `xdremux-infer` ONNX Runtime helper binary:

- **Portrait (`--apple portrait`)**: Supports both OPPO Portrait HEIC (`src.image` + zstd `rear.depth`, retaining unblurred primary, HDR Gain Map, captured depth, and priors) and arbitrary ordinary still photos (ProXDR HEIC, ISO HDR HEIC, Ultra HDR JPEG, pure SDR HEIC, and pure SDR JPEG). Pure SDR inputs stay pure SDR and never fabricate an HDR Gain Map. Focus follows the deterministic 5-tier priority: `--focus-point X,Y`, EXIF `SubjectArea`, primary detected face, person-mask centroid, then center fallback.
- **Photographic Styles and clean-room Texture Styles (`--apple styles`)**: Strictly requires an HDR Gain Map still (ProXDR HEIC, ISO HDR HEIC, or Ultra HDR JPEG) or supported OPPO DNG preview; pure SDR stills are explicitly rejected. The Linear Thumbnail is encoded in-process as 10-bit 4:2:0 Main10 HEVC (`libheif` + multi-lib `x265`), SmartStyle tag 84 and Texture tag 25 (`0x00202000`) are written by pure-Rust EXIF MakerApple patching, and Texture Styles computes all 3-group `imageStats` (`Mattify`, `UnderEyeBrightening`, `SkinSmoothingStandalone`), 13 semantic auxiliary masks, per-person instances, and version-3 plist using clean-room analytical Rust code with no copied vendor binary tables.
- **Portable Live Photo Photographic Styles (`--apple styles --inference-backend portable`)**: Shares the exact Rust P1–P5 pipeline with the macOS path. Uses external `ffmpeg` strictly for video frame decoding (failing closed if unavailable; and for opt-in Mode B primary video re-encoding), `xdremux-infer` for per-frame Person/Skin/Sky masks and face poses, and in-process `libheif` + `x265` to encode all auxiliary HEVC tracks (10-bit Main10 Linear Thumbnail, 8-bit Person/Skin/Sky mattes, and Mode B 10-bit `StyleDeltaMap`).
- **Model licensing and research-only opt-in**: Local weights are described in `models.json` and inspected offline with `xdremux models list` and `xdremux models verify` (prepared via `scripts/distribution/prepare_models.py`; conversions never download models). Default `standard` and `high-quality` profiles use commercially safe open weights (Apache-2.0 / MIT / GPL-3.0), including Apache-2.0 SAM/MobileSAM/SAM 2.1 Tiny prompting for teeth/glasses plus a clean-room Rust teeth fallback. User-supplied Depth Pro 2 (`kind: "depth_pro_2"`, `research_only: true`) is disabled by default and admitted only when `--allow-research-models` is explicitly passed for non-commercial research use.
- **Evidence distinction**: Pure-Rust validation (`xdremux-dev validate --apple-portrait` / `xdremux-dev validate --apple-styles --inference-backend portable`) emits `evidence_class: "portable-structural"`. On macOS 27, ImageIO, `XDStylesNative`, `XDTextureNative`, and headless Photos rendering (`live_style_headless.m`) establish `native-framework` evidence. Neither class substitutes for interactive Apple Photos editing, save, and reopen evidence on a physical iPhone or iPad.

## Validation and acceptance

| Evidence class | What it establishes |
| --- | --- |
| `portable-structural` | Expected HEIF/MOV resources, MakerApple tags, Focus XMP, and clean-room plists exist and satisfy pure-Rust structural checks across Linux, Windows, and macOS. |
| `native-framework` | The tested macOS Apple framework (`ImageIO`, `XDStylesNative`, `XDTextureNative`) accepts or exposes the expected resources on that host. |
| `device` | The recorded operation works on a specific device and Apple Photos version. |

The completion gate requires the Rust workspace and a real Rust-to-adapter handshake on macOS. Feature checks invoke the Rust CLI, then inspect native consumer results. Structural and native checks do not establish visual equivalence or Photos device acceptance.

CLI acceptance covers commands, media conversion, source-dependent resource contracts, and the Apple adapter. Reduced source-native effects remain a product tradeoff. Interactive Photos editing requires its own evidence.

Research models such as `ReverseKey1Ensemble` are training assets, not product modes. See the [model card](../research/oppo_styles/models/ReverseKey1Ensemble.model-card.en.md).
