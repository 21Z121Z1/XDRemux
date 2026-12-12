# XDRemux CLI reference

English | [简体中文](cli.md)

XDRemux has one product entry point: the Rust `xdremux` CLI. Source type, ProXDR or Motion Photo routing, and HDR structure are detected automatically. Standard conversion does not require a device-generation, format, or codec switch.

Complete Mac product delivery targets Apple silicon (`arm64`) and macOS 27. The Rust core retains Linux, Windows, and macOS builds and portable tests. A portable build does not establish availability of Styles SPI or other Apple features. Those features need the documented SDK, runtime APIs, hardware, and native checks.

The Swift package provides the Apple adapter. Python tools support research and training. They no longer define new CLI product semantics or a separate product policy.

## Commands

| Command | Input and result |
| --- | --- |
| `convert` | One supported ProXDR still or Motion Photo. Supported Motion Photos are automatically converted to Live Photos. `--apple-cinematic` selects ordinary video instead. |
| `batch` | Repeated files or directories, with one result for each planned item. |
| `categorize` | Photo assets copied into folders by asset type and primary capture mode. No conversion. |
| `inspect` | Parsed source facts. No conversion. |
| `validate` | Supported ISO HDR HEIF, Apple Portrait HEIF, Styles/Texture HEIF, a Live Photo member, or a PVT directory. No conversion. |
| `models` | Inspect (`list`) or verify (`verify`) local portable ONNX model manifests (`models.json`) and `xdremux-infer` readiness. No conversion or downloads. |
| `dng-styles` | Infer Photographic Styles and Texture Styles from a supported OPPO DNG and its embedded HDR JPEG (experimental, macOS). |
| `reconstruct-styles` | Reconstruct relative scene HDR from embedded Apple Styles data while preserving SDR (macOS). |
| `hdr-look` | Render HDR stills and Apple Live Photos with De-LTM or the original look. |

```bash
xdremux --help
xdremux convert --help
```

The option definitions are in [the CLI source](../crates/xdremux-cli/src/lib.rs). Classification and validation use their own [categorize](../crates/xdremux-cli/src/categorize.rs) and [validate](../crates/xdremux-cli/src/validate.rs) modules.

## `dng-styles`

```bash
xdremux dng-styles --input photo.dng --output photo.heic
xdremux dng-styles --input photo.dng --output photo.heic --inference-backend portable --models-dir ./models
```

This experimental command takes one OPPO Find X9 Ultra DNG with a full-size Display P3 JPEG and a half-size ISO Gain Map. It requires Apple silicon, macOS 27 or newer, the Apple adapter, working Metal and Vision, and LibRaw's `dcraw_emu` on `PATH`.

The embedded JPEG supplies the primary image. The command re-encodes the primary and the Gain Map, so the result is lossy. The [B-conservative recipe](apple-features.en.md#dng-photographic-styles) produces Photographic Styles V1 together with Texture Styles from the DNG preview. `--inference-backend auto|portable|apple` selects how Texture Styles is generated (`auto` uses the Apple adapter by default on macOS, or `portable` when `--models-dir`, `--model-profile high-quality`, or `--allow-research-models` is given). `portable` runs `xdremux-infer` ONNX models and clean-room CPU Texture statistics with lossless `libheif` masks. It writes a new HEIC only after structural and native readback succeed. An existing destination is never replaced.

## `hdr-look`

```bash
xdremux hdr-look capture.HEIC capture.MOV --live-photo-output pvt --output-dir results
xdremux hdr-look /path/to/folder --recursive --output-dir results
xdremux hdr-look capture.HEIC --no-de-ltm --hdr-upconvert --output-dir native-look
```

Both `--de-ltm` and `--hdr-upconvert` default to enabled.

- **De-LTM** renders stills from the embedded Photographic Styles resources.
  Stills keep their compressed SDR primary and use an ISO 21496-1 RGB Gain
  Map for HDR. Live Photo video uses unstyled color, a 203-nit diffuse white
  and a 1000-nit shoulder.
- **Original look** with `--no-de-ltm --hdr-upconvert` copies a still with a valid
  ISO or Apple HDR Gain Map byte for byte. Live Photo video keeps its styled
  color and diffuse tone mapping. Its gain follows the paired still's own gain
  at each object point, measured against the video's physical scene luminance,
  so a sunlit diffuse surface stays diffuse and only the still's highlights
  brighten.

De-LTM produces the same result with either upconvert setting. Disabling both
options exits with usage status 2. De-LTM and Live Photo HLG require Apple
silicon, macOS 27 or newer, and the Apple adapter. Missing LinearThumbnail or
required Styles data fails the item. The original-look mode requires a valid
still Gain Map.

Live Photo video uses Main 10 HEVC with BT.2020 HLG at the source coded size
and presentation timestamps, encoded with frame reordering at the clip's own
frame rate. The target video bitrate is 2.2 times the source rate, bounded to
28–60 Mb/s. The source aperture, display matrix, companion tracks, and pairing
identifier travel with the output. `--live-photo-output pair` creates sibling
HEIC and MOV files by default. `pvt` publishes a package. Standalone photos
produce a single HEIC in either setting.

Directory discovery visits HEIC/HEIF files and their MOV companions.
`--recursive` includes subdirectories and skips symlinks, PVT packages, and
generated outputs. `--max-edge` caps the still's De-LTM Gain Map long edge.
The default value of 0 uses half the coded primary size. Without
`--output-dir`, XDRemux creates an `HDR-Look-<id>` directory beside the first
input. Output publication preserves source files and existing destinations.

`--dry-run` emits a JSON plan without writing files or invoking the adapter.
`--json` emits a batch receipt, including the movie frame count, still anchor, and bitrate facts
for successful Live Photos. The batch continues after an item fails.

## `reconstruct-styles`

```bash
xdremux reconstruct-styles --input original.HEIC --output-dir reconstructed
```

Repeat `--input` for a batch. Existing bundles are never replaced. `--max-edge` limits processing and Gain Map resolution; the final SDR primary keeps its original resolution and compressed bytes. The command returns JSON and fails explicitly when required embedded resources or native capabilities are unavailable. See [Photographic Styles HDR reconstruction](styles-reconstruction.en.md) for supported versions, output files, validation, and limits.

`--display-headroom 2`, `4`, or `8` selects a separate display rendering from the reconstructed scene reference. It uses a common scene-derived 8x master, reduces a coarse spatial-compensation proxy with headroom, and protects source chroma with linked semantic weights. The same encoded file is checked at seven headrooms. Each result has a `.display-<headroom>x.reconstructed` bundle and an additional `display_linear.exr`; `hdr.heic` carries that display target while preserving SDR. No Apple editor coordinate system is required.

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

`--input INPUT` is required. `--output OUTPUT` is optional, but its default depends on the source and requested feature.

| Source or feature | Without `--output` | Source preservation |
| --- | --- | --- |
| ProXDR still, including Styles or Portrait | The input path is the destination. | Successful conversion replaces the input through atomic publication. |
| ProXDR still with `--target` | A new `*.xdremux.heic` file beside the source (with a numbered suffix on collision). | The source is never replaced. |
| Motion Photo with default pair output | A new HEIC basename beside the source, with a matching MOV. | The source is not replaced. The selected names must not collide with existing pair members. |
| Motion Photo with PVT output | A new `.pvt` directory beside the source. | The source is not replaced. |
| Motion Photo with Google JPEG/HEIC target | A new `*MP.jpg` or `*MP.heic` file beside the source. | The source is not replaced; existing files are never overwritten. |
| `--apple-cinematic` | `SOURCE.xdremux.mov` beside the source. | The source is not replaced. An existing destination is rejected. |

> [!CAUTION]
> Without `--target`, a ProXDR conversion still replaces its input when `--output` is omitted. Use `--target` or set a separate `--output` path to keep the original.

```bash
xdremux convert --input IMG_001.heic --output IMG_001_hdr.heic
xdremux convert --input IMG_001.jpg
```

The second example requires a supported Motion Photo. The file extension alone does not establish support.

### Dual-layer HDR output

A `.jpg` or `.jpeg` destination selects the two-image JPEG container. The primary image is re-encoded as JPEG and keeps the source ICC profile. The Gain Map keeps its dimensions and operation metadata but is quantized to eight bits and re-encoded; its decoded samples are not preserved exactly. ISO 21496-1 APP2 carriers retain the operation parameters. An MPF index describes both images. Every other destination extension keeps HEIF output.

```bash
xdremux convert --input IMG_001.heic --output IMG_001_hdr.jpg
```

JPEG output requires identity orientation and cannot carry an explicit BT.2020 profile, the OPPO camera tail, or Apple editing resources. A conversion that requests one of these fails before publication. For ProXDR stills, `batch` writes HEIF output.

A file that carries a standard dual-layer HEIF graph but no vendor extension block is read through the standard graph path. This covers an earlier XDRemux HEIF output and an ISO 21496-1 file from another producer. For HEIF output, the compressed base, source tone-map payload, and compressed Gain Map tiles keep their bytes and precision, including 10- and 12-bit HEVC sources. Remux requires uniform tiles, identical hvcC configuration, compatible compression colour declarations, and preserved ordered orientation. A layout the remux cannot preserve is refused. Select `--hdr-profile bt2020-pq` or `bt2020-hlg` to match the source encoding: the default `compatible` layout declares BT.2020 PQ and refuses a source that declares another encoding. `--oppo-compatible` requires a ProXDR source.

`--jpeg-registered-metadata` adds paired registered APP8 carriers to the two-image JPEG. The base image declares the image count and two offsets to the enhanced image. The enhanced image carries the source registered metadata. Sources without registered enhanced metadata are refused. One Huawei camera sample uses a different reduced offset and is rejected by canonical validation. [Registered JPEG evidence](dual-layer-hdr.en.md#verification)

```bash
xdremux convert --input IMG_001_hlg.heic --output IMG_001_hlg_remux.heic --hdr-profile bt2020-hlg
```

### Destination presets (`--target`)

Select the destination; XDRemux chooses its existing conversion route from the inspected source:

```bash
xdremux convert --input capture.jpg --target apple
xdremux convert --input capture.jpg --target google
xdremux convert --input capture.heic --target oppo
xdremux batch --input-dir originals/ --output-dir converted/ --target android-standard --resume
```

| Target | Current route |
| --- | --- |
| `apple` | Apple Live Photo HEIC+MOV for Motion Photo; standard ISO HDR HEIC for ProXDR stills. |
| `android-standard` (aliases `standard` and `google`) | One public Motion Photo 1.0 target. The names share the same plan and the same output bytes. The specification is not a player. A historical Google Photos playback note lacks the device model, app version, and output identity needed to verify this build; its consumer status remains `unknown`. ProXDR stills use standard ISO HDR HEIC. |
| `samsung` | Public Motion Photo. SEF and a secondary autoplay stream are left out and named. A HEIC result keeps top-level `mpvd` last, with a normal 32-bit size whose payload runs to EOF. |
| `oppo` | Public JPEG Motion Photo with any source `OpCamera` fields. The traced Photos 17.10.62 and 25.17.35 readers require JPEG. A HEIF input falls back to public HEIF Motion Photo. OnePlus and realme use this target. |
| `vivo` | Preserves combined JPEG samples with both vivo UUID sections, or writes a combined JPEG with the original video. The traced Albums 10.0.10.42 reader requires JPEG. Gallery 3.2.10.4 uses a separate MP4. A HEIF input falls back to public HEIF Motion Photo. |
| `xiaomi` | Public JPEG Motion Photo using `MotionPhotoVersion=1`. The reviewed Gallery 4.3.1.15-global needs JPEG for its motion reader, so a HEIF input falls back to public HEIF Motion Photo. |
| `huawei` | An existing OpenHarmony file: HEIC still plus an appended MP4, with `com.openharmony.covertime` as a big-endian float32 in milliseconds and a source `videoId`. The HEIC prefix, video bytes, and any `v6` trailer stay unchanged. Other Motion Photo inputs fall back to Android Motion Photo 1.0 after confirmation. Harmony gallery playback remains unverified. |
| `honor` | Uses the Android standard fallback after confirmation. Honor documents playback of device-captured and certain shared files. Compatibility of XDRemux outputs remains unverified. |

`convert` and `batch` print the actual Motion Photo route before publication. If a reviewed gallery lacks support for the source container, the fallback keeps the source still container and movie bytes. HEIF uses the public HEIF writer and JPEG uses the public JPEG writer. The warning explains that playback on the requested platform remains unverified or unsupported on the reviewed build. Answer `y` at a terminal or pass `--accept-unverified-target`. The public writer refuses unmapped resources.

`--motion-target` takes precedence when given with `--target`. For example, `--target oppo --motion-target google-heic` keeps the explicit HEIF format. An explicit `google-jpeg` with the OPPO, vivo or Xiaomi preset can transcode an admitted HEIF still to an 8-bit sRGB JPEG after a loss warning. The movie stays byte-for-byte, the gain map is dropped, and unsupported HDR transfers are rejected. A combination the writer cannot produce fails without changing the output format. `--live-photo-output` and `--oppo-compatible` remain available when `--target` is absent. Apple editing still requires `--target apple` if a platform is supplied.

### Google Motion Photo output (`convert` and `batch`)

```bash
xdremux convert --input photo.jpg --motion-target google-jpeg
xdremux convert --input photo.heic --motion-target google-heic --output captureMP.heic
xdremux convert --input apple.heic --motion-video apple.mov --motion-target google-heic --output captureMP.heic --motion-report-json
xdremux convert --input photo.jpg --motion-target google-jpeg --motion-video-compat preserve --motion-report-json
```

`--motion-target` accepts `apple-pair`, `apple-pvt`, `google-jpeg`, or `google-heic`. It is mutually exclusive with the existing `--live-photo-output` option. Without either option, Apple pair output remains the default. Batch conversion retains its existing Apple behavior unless an explicit `--motion-target` is supplied.

Google targets use LibLivePhoto's `plan → execute` writer and produce one self-contained file. They retain the source's JPEG or HEIC still encoding, video container bytes, and exact presentation timestamp. The destination filename must end in `MP.jpg`, `MP.jpeg`, or `MP.heic` (matching the selected target). An omitted output name is generated automatically. No still transcode or silent resource drop is performed: unsupported source containers, unrepresentable timestamps, and unmapped vendor resources fail before publication. These writer guarantees do not imply that a particular Android Gallery app has accepted the output.

`--motion-video apple.mov` supplies an actual Apple HEIC+MOV pair as input, checks the embedded Apple pairing identity, and writes Google HEIC without re-encoding either stream. It requires `--motion-target google-heic`. A standalone HEIC is never implicitly paired by filename. The original Apple pair, Apple-to-Apple path, and default batch behavior are unchanged.

`--motion-video-compat` accepts only `preserve`, which is also the default. The original video container, including its `ftyp` brand, is copied byte-for-byte. The runtime rejects any video-byte or presentation-time change. This does not guarantee playback of an unsupported codec or track layout; no video transcode or remux is performed.

`--motion-report-json` replaces the human-readable success line with JSON containing every source resource's ID, role, type, byte length, all preservation/rewrite dispositions, generated resources, video-brand action, pairing evidence, and strict validation evidence. No source resource may be silently marked dropped/unmapped. Before publication, the runtime compares auxiliary image bytes (including Gain Map images and HEIF items), Gain Map XMP properties, still color/display metadata, exact video bytes or the explicitly allowed brand rewrite, and the exact presentation timestamp. No changes are made to the pixels or existing SDR output path.

### Product options

The following options are available to both `convert` and `batch`.

| Option | Requirement and effect |
| --- | --- |
| `--live-photo-output pair\|pvt` | Default `pair`. Selects a Live Photo file pair or PVT directory. Other assets keep their normal format. |
| `--hdr-profile compatible\|bt2020-pq\|bt2020-hlg` | Default `compatible`. Selects an explicit BT.2020 alternate encoding for ProXDR stills. Motion Photo items reject explicit BT.2020 profiles. |
| `--oppo-compatible` | Requests OPPO Gallery output for a ProXDR still. Motion Photo items reject this request. |
| `--jpeg-registered-metadata` | Writes paired registered APP8 carriers into a two-image JPEG. Requires source registered metadata and a `.jpg` or `.jpeg` destination. The reduced-view offset is not yet confirmed by an independent producer sample. |
| `--apple-portrait` | Requests the complete 5-matte Apple Portrait resource set. Supports OPPO Portrait HEIC and arbitrary HDR or pure SDR stills via `--inference-backend portable` (pure SDR never fabricates HDR). |
| `--apple-portrait-oppo` | Uses OPPO depth and available masks. Requires macOS ImageIO and Core Image. Effects are reduced. |
| `--apple-styles` | Generates Photographic Styles and Texture Styles for HDR Gain Map stills (macOS Apple adapter or cross-platform `--inference-backend portable`; pure SDR is rejected) and macOS Live Photos. |
| `--inference-backend auto\|portable\|apple` | Default `auto`. Selects the Apple framework adapter on macOS or the cross-platform Apple-SPI-free `xdremux-infer` backend on Linux, Windows, and macOS. |
| `--models-dir DIR` | Directory containing local `models.json` and ONNX weights for `--inference-backend portable` (overrides `XDREMUX_MODELS_DIR`). |
| `--model-profile standard\|high-quality` | Default `standard`. Selects the commercially safe portable ONNX model profile from `models.json`. |
| `--allow-research-models` | Explicitly admits user-supplied research-only weights (such as Depth Pro 2) marked `research_only: true` for non-commercial research use. |
| `--focus-point X,Y` | Requires `--apple-portrait`. Normalized upright focus coordinates in `[0, 1]` overriding automatic subject selection. |
| `--portrait-aperture F` | Requires `--apple-portrait`. Simulated f-number in `[1.0, 32.0]` for single-photo Portrait rendering metadata. |
| `--apple-cinematic` | Generates pending Cinematic metadata for ordinary video on macOS 27. Experimental. |
| `--focal-length-35mm MM` | Requires `--apple-cinematic`. Overrides automatic recorded-metadata or GeoCalib focal selection. |
| `--cinematic-camera-estimate PATH` | `convert` only. Supplies explicit source-bound camera observations below explicit focal input and above automatic selection. |
| `--aperture F` | Requires `--apple-cinematic`. Defaults to `2.8`. Supplies an assumed capture aperture. |

`--oppo-compatible`, `--apple-portrait`, `--apple-portrait-oppo`, `--apple-styles`, and `--apple-cinematic` are mutually exclusive. A failed feature does not silently switch to another profile. Required source data or native capabilities must exist before the program publishes output.

An explicit `--hdr-profile` option cannot be combined with these compatibility or Apple editing options. The BT.2020 profiles admit SDR bases with verified sRGB or Display P3 colorimetry and the sRGB transfer function. The exporter checks ICC transforms and coexisting color declarations. Unsupported color encodings, cropped geometry, and non-square pixels fail before publication. Registered matrix/LUT extension data is validated and preserved, but is not applied to the reconstructed pixels.

The BT.2020 profiles preserve the compressed SDR resources and their color data. The base, Gain Map, and derived HDR item share the same ordered rotation and mirror transforms. The derived item uses the base's coded dimensions and declares BT.2020 with PQ or HLG. Its Gain Map compression color property remains separate. An existing camera or display compatibility layout remains selected by `compatible`.

```bash
xdremux convert --input IMG_001.heic --output IMG_001_pq.heic --hdr-profile bt2020-pq
xdremux convert --input IMG_001.heic --output IMG_001_hlg.heic --hdr-profile bt2020-hlg
```

A conversion carries the HDR metadata that its source declares for the derived HDR image. The exporter reads `mdcv`, `clli`, and registered `it35` carriers only when the source associates them with the derived `tmap` item. A carrier that describes another image is reported as not applicable and is not copied. The published file declares exactly the retained carriers. The conversion re-reads them from the final bytes before publication. Static values that both carrier kinds declare must agree. A disagreement fails the conversion. Values are copied, not regenerated. A missing value stays missing.

Dynamic payloads receive syntax checks and retain their bytes. Applying dynamic display mapping is outside this exporter. The JPEG APP8 payload codec does not provide a dual-JFIF writer.

### PVT directory output

```bash
xdremux convert --input IMG_001.heic --output capture.pvt --live-photo-output pvt
xdremux validate capture.pvt --json
xdremux validate output.heic --semantic --json
xdremux validate IMG_001_pq.heic --hdr-profile bt2020-pq --decode-hdr --json
```

This example requires a supported Motion Photo. `capture.pvt` contains `capture.heic`, `capture.mov`, and `metadata.plist`. The plist stores `PFVideoComplementMetadataVersionKey` as the string `"1"`.

Packaging preserves the generated pair's bytes, identifier, and cover time. It does not encode the still or remux the MOV again. The preceding conversion can still add pairing metadata or encode a still when required. Omitted vendor resources remain reported, so PVT does not make conversion lossless.

An explicit package destination must end in `.pvt`. Existing files, directories, and symbolic links are preserved and rejected. Supported macOS and Linux filesystems use an atomic, exclusive directory rename. Unsupported platforms or filesystems fail without an overwriting fallback.

Failed publication may leave a complete staged package and report its path for recovery. This is not a guarantee of durability after power loss. A ZIP file renamed to `.pvt` is rejected.

PVT selection affects Motion Photo items only. A mixed batch retains normal HDR output for stills. A still cannot write disguised HEIF into an explicit `.pvt` destination. Batch JSON lists the package directory as one output.

Reuse requires matching source provenance and the requested container. An old flat pair or an unrelated valid package cannot satisfy a PVT request. Existing PVT packages and their members are not input assets for `convert`, `batch`, or `categorize`.

Directory discovery skips PVT directories. Output and checkpoint writers reject destinations inside an existing package, including paths through aliases.

Package generation and validation do not establish Photos import or dynamic wallpaper support. See [Live Photo integration](liblivephoto-integration.en.md).

### OPPO Gallery output

```bash
xdremux convert --input IMG_001.heic --output IMG_001_oppo.heic --oppo-compatible
```

The engine selects Gain Map encoding, metadata routing, and platform operations from the source and requested output. Motion Photo conversion fails if `--oppo-compatible` is set. In a mixed batch, those failures are reported per Motion Photo item.

### Apple Portrait

```bash
xdremux convert --input portrait.heic --output portrait_apple.heic --apple-portrait-oppo
xdremux batch --input-dir portraits/ --output-dir converted/ --apple-portrait-oppo --jobs 2
```

The OPPO profile converts source depth to disparity. It retains focus metadata, aperture, Rust-generated REND, and the ISO Gain Map. It adds valid OPPO person and hair masks when available. Empty or unusable masks remain absent.

This profile generates no skin, teeth, or glasses masks and makes no Vision requests. Subject and hair boundaries can be less accurate than with the complete profile. Semantic relighting and related edits can be limited.

The profile still requires public ImageIO and Core Image APIs on macOS. It is not a Linux or Windows Portrait writer. Photos editing depends on the consumer and OS version.

`--apple-portrait` requests the complete resource set with Vision semantics for supported ProXDR stills. Missing required OPPO depth or source data causes failure before publication.

### Apple Styles on a Motion Photo

```bash
xdremux convert --input motion.jpg --apple-styles --motion-target apple-pvt --output motion.pvt
```

Use `apple-pair` to write a HEIC and MOV pair. The motion Styles path requires an ISO HDR Gain Map on the converted cover and the macOS Apple adapter. Batch and Android output reject Motion Photo Styles. See [Apple editing features](apple-features.en.md#live-photos-from-motion-photos) for timing, HDR, and Texture behavior.

## `batch`

```bash
xdremux batch --input-dir photo_dump/ --recursive --output-dir converted/
xdremux batch --input-dir photo_dump/ --output-dir android/ --target google --resume --json
xdremux batch --input-dir photo_dump/ --output-dir google/ --motion-target google-jpeg --resume --json
xdremux batch --input photo.heic --output-dir google/ --motion-target google-heic --motion-video-compat preserve --resume
```

At least one `--input` or `--input-dir` is required. Both can occur more than once. Directory scanning is non-recursive unless `--recursive` is set. Scanning ignores symbolic links, hidden entries, PVT directories, and generated `.xdremux` outputs.

Normal directory discovery selects HEIC, HEIF, JPG, and JPEG candidates. `--apple-cinematic` selects MOV, MP4, M4V, AVI, and MKV candidates instead. Candidate discovery does not prove that a file can be decoded.

| Option | Default and behavior |
| --- | --- |
| `--input FILE` | Adds one explicit file. Repeatable. |
| `--input-dir DIR` | Adds one directory. Repeatable. |
| `--recursive` | Disabled by default. Descends into input directories. |
| `--output-dir DIR` | Without this option, generated outputs are beside their sources with an `.xdremux` suffix. |
| `--target apple\|android-standard\|google\|samsung\|oppo\|vivo\|xiaomi\|huawei\|honor` | Selects a platform/vendor preset. For mixed Android Motion Photo batches, selects JPEG or HEIC per input. |
| `--motion-target apple-pair\|apple-pvt\|google-jpeg\|google-heic` | Motion Photo destination. Default is Apple pair. Google writes one `*.xdremuxMP.jpg` or `*.xdremuxMP.heic` file without transcoding the still image. |
| `--motion-video-compat preserve` | Google targets only. Optional; `preserve` is the sole mode and is the default. No brand rewrite or transcode. |
| `--jobs N` | Positive integer. Defaults to available parallelism, capped at `4`, with fallback `1`. |
| `--checkpoint FILE` | Selects the checkpoint base path. The v4 journal appends `.motion-photo.v4`. Older `.motion-photo` files are read-only. |
| `--resume` | Reuses completed Apple or Google Motion Photo work only when provenance and output identity match, then retries remaining items. |
| `--skip-existing` | Applies the same provenance checks before reusing existing Motion Photo output. |
| `--categorize` | Publishes converted assets directly into classification folders. |
| `--json` | Writes one structured receipt instead of human output. |

The [product options](#product-options) also apply. `--resume` and `--skip-existing` require `--output-dir` or `--checkpoint`. Without an explicit checkpoint, `--output-dir` stores `.xdremux-motion-photo-checkpoint.jsonl.v4`.

The v4 Motion Photo journal binds the source SHA-256, output route, format, editing intent, and the digests of all published members. The journal protects inputs and output paths from aliasing and accepts one writer per journal. A prepared entry records the exact staged members before publication. On resume, an exact published result can be committed without encoding again. A partial, uncommitted pair can be completed using its verified staging files. Conflicting entries remain in place. Legacy ordinary Apple pair/PVT and Google checkpoints retain their prior provenance checks. A plain Live Photo record cannot satisfy a Styles request.

On macOS, both `convert` and `batch` support `--apple-styles` for Motion Photos going to Apple pairs or PVT. Batch can keep both the plain and Styles variants in the same output directory. When a journal write fails after a verified publication, the batch reports a failure with `published_unrecorded` and the observed `published_outputs`. The next `--resume` reconciles the prepared entry. `--apple-cinematic` rejects `--resume`, `--skip-existing`, `--checkpoint`, and `--categorize`.

Google targets reject ProXDR stills, incompatible JPEG/HEIC source containers, and unmapped vendor resources individually. `google-avif` and AVIF directory discovery are not supported. Batch does not infer an Apple HEIC+MOV pair from adjacent filenames; use `convert --motion-video` to supply an explicit pair.

Planning reserves source and output paths before writing starts. Reservations include the MOV companion of each Apple Live Photo, but only the single file for a Google Motion Photo. Generated `*.xdremuxMP.jpg` and `*.xdremuxMP.heic` files are ignored by subsequent directory scans. If another writer creates an output after planning, publication refuses to replace that output. Each item has its own success or failure result. Earlier successful outputs remain valid after another item fails.

Each newly converted Apple Live Photo success reports `omitted_resource_count` in JSON; Google outputs report `0` after their lossless resource checks. Human output reports a nonzero count. Reuse produces no new conversion report, so the field is `null`, not an assumed zero. Google results use `kind: "motion-photo"` and one output path.

Portable tests do not establish native gallery support. Use the [Android device verification matrix](validation/android-motion-gallery-matrix.en.md) before claiming Google Photos, OPPO Gallery, or Samsung Gallery acceptance.

## `categorize`

```bash
xdremux categorize --input photo_dump/ --output-dir categorized/ --dry-run --json
```

`--input PATH` is repeatable and required at least once. `--output-dir DIR` is required. Input directories are scanned recursively. `--dry-run` reports the plan without publishing files. `--json` produces a structured receipt.

The command copies assets into folders by asset type and primary capture mode. A validated Live Photo still and MOV are one asset. Explicit symbolic-link inputs are rejected. Directory discovery skips symbolic links and PVT directories.

The JSON preview includes a `plan_id`. Supply it as `--require-plan ID` on the copy command with the same inputs and destination to reject a changed source, layout, or plan before copying.

## `inspect`

```bash
xdremux inspect IMG_001.heic
xdremux inspect IMG_001.heic --json
```

The positional `INPUT` is required. `--json` selects structured output. Reported facts include asset kind, HDR mode, Gain Map data, Motion Photo video range, and presentation timestamp when available.

Inspection does not change conversion policy or guarantee that a source can be converted.

## `validate`

```bash
xdremux validate output.heic
xdremux validate output.mov --json
xdremux validate capture.pvt --json
```

The positional `INPUT` is required. Plain validation recognizes supported ISO HDR HEIF, a two-image JPEG, either member of a Live Photo pair, or a three-member PVT directory. It checks the corresponding media, pairing, and timing contract.

A two-image JPEG is checked for two complete images, an MPF index that reaches both real image boundaries, the primary ISO declaration, and the gain-map ISO parameters. The report gives both image geometries, the parameter-set count, and the declared headrooms.

`--semantic` additionally checks the final HEIF's numeric tone-map metadata and declared alternate color encoding. It rejects contradictory metadata and image channel counts. `--hdr-profile bt2020-pq` or `bt2020-hlg` also checks the selected color encoding, source colorimetry, coded dimensions, ordered orientation properties, and any supported HDR metadata carriers. `--hdr-profile` applies to standalone HEIF files.

`--semantic` on a two-image JPEG decodes both images and reports the reconstructed relative linear BT.2020 range. `--hdr-profile` and `--decode-hdr` apply to standalone HEIF files only.

`--decode-hdr` requires `--hdr-profile`. It decodes the final base and Gain Map without reducing component precision to eight bits. The decoder keeps coded coordinates. Reconstruction inverts Gain Map gamma before co-sited bilinear interpolation, applies gains and offsets in the declared application primaries, and converts to linear BT.2020. The JSON report gives actual decode precision and minimum and maximum relative RGB values. Negative gamut-conversion values are retained.

`valid: true` means that the selected checks passed. Missing optional HDR metadata is reported as missing. Pixel reconstruction is checked only with `--decode-hdr`. Relative linear reconstruction does not establish absolute display luminance, dynamic tone mapping, SDR equivalence to a separate source file, or device recognition. PQ and HLG transfer references are tested separately from display adaptation.

PVT validation also checks the XML plist's string version and unambiguous regular member files. It rejects missing, nested, symbolic-link, duplicate, or malformed members without changing them. This check is structural validation, not Photos import.

`validate STYLES_OUTPUT --apple-styles` checks Photographic Styles and Texture metadata. With `--inference-backend apple` (or `auto` on macOS when the adapter is present), it requires native macOS 27 ImageIO and Texture readback (`evidence_class: "native-framework"`). With `--inference-backend portable` (or on Linux/Windows), it runs pure-Rust structural validation (`evidence_class: "portable-structural"`). A plain HDR file fails the feature check.

`validate PORTRAIT_OUTPUT --apple-portrait` validates Apple Portrait disparity, Focus XMP, and all 5 semantic mattes on either HDR or pure SDR outputs (`portable-structural` everywhere, plus macOS ImageIO readback when the Apple backend is active).

## `models`

```bash
xdremux models list --models-dir /path/to/models --json
xdremux models verify --models-dir /path/to/models --model-profile standard
xdremux models verify --models-dir /path/to/models --allow-research-models
```

Inspects or verifies a local `models.json` manifest and `xdremux-infer` ONNX Runtime availability without downloading files. `verify` checks SHA-256 checksums for every profile model and rejects entries marked `research_only: true` (including `kind: "depth_pro_2"`) unless `--allow-research-models` is explicitly passed.

## Cinematic video on macOS

```bash
xdremux convert --input ordinary.mp4 --output pending.mov --apple-cinematic
xdremux batch --input-dir videos/ --output-dir converted/ --apple-cinematic --jobs 2
```

The command generates new metadata from decoded video frames. It copies compressed video and audio samples into a new MOV. The destination must have a `.mov` extension and must not exist. The source is never replaced.

Before publication, public `CNAssetInfo` must report `needsPreprocessing`, resource status `ready`, and `isPreprocessed == false`. The MOV has no materialized raster disparity track. This pending state is the conversion acceptance target. It does not establish Photos editing or rendering quality.

The adapter requires macOS 27, a macOS 27 SDK build, the relevant private framework methods, and supported inference and tracking resources. Missing SDK, OS, methods, or resources cause failure.

Import the pending MOV into Photos and enable Cinematic for native processing. This experimental path does not guarantee that every recognized pending asset can be processed. On macOS 27.0.1, an independent 1080p H.264 sample processed and rendered. A 640×360 H.264 sample reached the pending state, but Apple preprocessing rejected it as unsupported.

The command preserves encoded media without resizing or transcoding. AVFoundation decides whether discovered video candidates can be decoded. Batch results use kind `cinematic` and reserve unique MOV names.

Both entry points choose focal input automatically: explicit `--focal-length-35mm MM`, then a fixed recorded 35mm-equivalent tag read by ExifTool, then the installed GeoCalib helper when the tag is absent or unknown. Physical focal length alone is insufficient. There is no default 24 mm substitution. Missing dependencies, conflicting metadata or rejected model observations fail before output publication. `--aperture F` remains a separate assumption with default 2.8. Either explicit parameter requires `--apple-cinematic`. See the [Cinematic envelope contract](cinematic.en.md) for admitted tags, limits and native verification.


`convert --cinematic-camera-estimate camera.json` remains an explicit observation override above automatic selection. An explicit `--focal-length-35mm` takes priority. Normal use needs no JSON argument, and `batch` resolves each source independently. The [GeoCalib model adapter](../model_adapters/geocalib/README.en.md) requires one-time local setup and currently supports fixed-view SDR video. Rust owns admission and focal selection. It does not recover capture aperture, focus distance or unknown EIS crop, and low model uncertainty does not establish physical accuracy.

## Exit status and JSON

| Exit code | Meaning |
| --- | --- |
| `0` | Success, help, or version output. |
| `1` | Runtime conversion, validation, or output failure. A batch can have successful items and still return `1`. |
| `2` | Syntax, usage, input discovery, or planning error. |

`inspect`, `batch`, `categorize`, and `validate` accept `--json`. `convert` does not. Human output is the default. Language selection leaves the structured schemas unchanged.

## Product policy and Apple adapter

The engine and runtime select source reconstruction, Gain Map layout, metadata routing, camera-tail handling, and codecs. Use `inspect`, structured results, and development checks to observe these decisions.

Rust owns feature policy, data models, metadata assembly, validation, and publication. `xdremux-apple-adapter` calls ImageIO, Vision, Core Image, Core ML, VideoToolbox, and other required Apple APIs. It returns operation results and observed facts.

A successful parser or adapter check proves only the contract that it tested. Visual equivalence and interactive Photos editing require separate evidence from the relevant environment.
