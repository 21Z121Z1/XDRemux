# Develop and build XDRemux

English | [简体中文](development.md)

XDRemux has one product core: the Rust workspace. The only public CLI is the Rust `xdremux` binary. Rust owns new product behavior. Swift and its native targets provide Apple framework operations. Python provides research and training tools.

This guide describes component ownership, build commands, and packaging limits. User commands are defined in the [CLI reference](cli.en.md).

## Run the product checks

Run these commands from the repository root. The portable conversion stack requires a Rust toolchain and libheif with HEVC support. Native Apple checks also require the supported macOS and Xcode environment.

```bash
cargo metadata --locked --no-deps --format-version 1 >/dev/null
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- --deny warnings
cargo test --locked --workspace --all-targets
cargo run --locked -p xdremux-cli -- --help
```

The CLI passes work to the runtime. The runtime executes the engine's plan through the source, media, container, and codec crates. Portable providers and Apple adapters supply the required capabilities.

Keep user intent in the CLI, runtime, and engine. Expose an encoding, source-generation, routing, camera-tail, or container choice only when it represents a distinct user outcome.

## Keep each responsibility in its owner

| Crate | Responsibility |
| --- | --- |
| `xdremux-cli` | Public commands and their user-visible behavior. |
| `xdremux-infer` | Cross-platform ONNX Runtime helper binary returning bounded model observations (masks, metric depth, faces, landmarks, hands, scene scores) to `xdremux-runtime`. |
| `xdremux-runtime` | Filesystem operations, output publication, batch execution, recovery, and platform capability coordination. |
| `xdremux-engine` | User intent, source facts, deterministic policy, capability requirements, and conversion plans. |
| `xdremux-source` and `xdremux-classification` | Source inspection, asset identity, and classification. |
| `xdremux-motion-photo` | The LibLivePhoto interface used by the product, image geometry, and pair publication. |
| `xdremux-hdr` and `xdremux-metadata` | HDR and Gain Map calculations and metadata operations. |
| `xdremux-container`, `xdremux-heif`, `xdremux-codec`, and `xdremux-format` | Product container and codec operations. Shared binary types come from `liblivephoto-format`. |

A format operation in a lower crate does not automatically become a product mode. The engine and runtime decide when to use it. See [LibLivePhoto integration](liblivephoto-integration.en.md) for that library's boundary and the [architecture guide](architecture.en.md) for the product flow.

## Use Apple frameworks through the adapter

The Swift package publishes one executable, `xdremux-apple-adapter`. Its Swift source is in `Sources/XDRemuxAppleAdapter/`. The package also contains the `XDStylesNative`, `XDCinematicNative`, and `XDTextureNative` targets, which provide native Apple operations. The former Swift conversion, core, and oracle products have been removed.

Keep the boundary narrow:

- Rust owns requests, results, policy, routing, naming, classification, HDR, Motion Photo, batch behavior, validation, and fallback decisions.
- The adapter calls Apple frameworks and returns observations or operation results defined by the Rust contract.
- Do not add cross-platform product policy to Swift or the native targets.
- If framework facts are sufficient, return those facts. Let Rust decide whether an input is convertible or has valid Portrait resources.

The adapter ships as a platform component, not another public CLI. The runtime communicates with it through a versioned JSON protocol. Each helper process has a bounded lifetime. Machine-readable output uses stdout, and diagnostics use stderr.

`xdremux-runtime` owns this transport. The engine does not launch helper processes or implement the transport.

The adapter's ImageIO probe reports auxiliary resources such as Gain Map, disparity, Portrait Effects Matte, and semantic mattes. Rust decides whether those observations satisfy the Portrait editing contract. An adapter build checks the platform implementation. Rust tests and Rust-driven consumer checks establish the product behavior.

### Choose a transport for a new capability

For a sandboxed app, prefer XPC when a capability process needs separate sandboxing, entitlements, lifecycle management, or crash isolation. This guidance applies to future transport changes. The current adapter uses the JSON process protocol.

A transport change must preserve engine and public CLI behavior. Use an in-process C ABI only when the capability benefits from in-process interoperability. Avoid choosing FFI solely to remove a helper process.

Every helper invocation must have a time limit and must explicitly reap its child process. Keep diagnostics separate from machine-readable output. Check private Apple API compatibility at runtime. Do not call a private Objective-C selector through an ABI that its runtime signature does not support.

## Build and verify release packages

The complete macOS product targets Apple silicon (`arm64`) and macOS 27 or newer. The Swift package and macOS product archive use a macOS 27.0 deployment target. The adapter rejects unsupported hosts before it reports capabilities.

The [`rust-cli-core.yml`](../.github/workflows/rust-cli-core.yml) workflow builds and tests relocatable packages for macOS (`arm64` on `xcode-27`), Linux (`x86_64` on `ubuntu-latest`), and Windows (`x86_64` on `windows-latest`), alongside portable Rust core and `xdremux-infer` tests. The dedicated [`release.yml`](../.github/workflows/release.yml) workflow uses the same [`scripts/distribution/`](../scripts/distribution/) entry points to produce verified versioned archives and create or update a GitHub Draft Release. Portable checks establish `portable-structural` evidence; native Apple framework checks and real-device Photos acceptance remain distinct evidence classes.

Each package includes:

- The Rust `bin/xdremux` CLI and `bin/xdremux-infer` ONNX Runtime helper binary (plus `libexec/xdremux-apple-adapter` in the macOS package).
- Checksum-pinned native HEVC/SharpYUV libraries (`libde265`, 8/10/12-bit `x265`, `libwebp`, `libheif` with plugin loading disabled), their upstream source archives (`share/sources/`), and project, Rust, and native license notices (`share/licenses/`, `CORRESPONDING_SOURCE.md`).
- Audited self-contained dynamic linkage: `@loader_path` Mach-O relocation with ad-hoc signatures on macOS, `$ORIGIN` ELF relocation audited with `readelf` on Linux, and static-CRT binaries with co-located DLLs audited with a PE32+ import parser on Windows.

Before upload, CI extracts each archive outside the checkout with a clean system-only environment. It converts a real Samsung HEIF Motion Photo and an OPPO ProXDR fixture, validates the Live Photo pair and HDR output, checks input preservation, rejects a second write to the existing pair, and runs isolated `bin/xdremux-infer` ONNX Runtime checks (rejecting missing ORT, verifying with sibling ORT 1.23.2, and running portable `--apple styles` conversion and validation).

macOS checks `DYLD_PRINT_LIBRARIES` and Linux checks `LD_DEBUG=libs` to prove that bundled `libheif` loads from inside the package and no non-system library loads from outside it. Run the portable packaging unit tests with:

```bash
python3 -m unittest tests.test_macos_distribution tests.test_cross_platform_distribution
```

The package smoke tests establish portable conversion on the tested hosts. Photographic Styles, Texture Styles, Portrait, and Cinematic require macOS 27 and their own framework, runtime, hardware, and native acceptance evidence.

No Intel macOS package is built. An API introduced before macOS 27 does not lower the complete macOS product or private-SPI support requirement. Archive timestamps and owners are normalized for fixed staged bytes; this does not establish compiler-level reproducibility. macOS binaries carry ad-hoc signatures only (not Developer ID or notarized), and Windows binaries are unsigned.

## Install Python research tools

The Python package requires Python 3.11 or newer. It does not install a CLI, participate in the product runtime, or define product behavior.

Install it only for a research workflow that needs Python:

```bash
python -m pip install -e .
python -m unittest tests.test_apple_reverse_key1_training
```

The package depends on `Pillow` and `numpy`. The optional `training` dependency adds PyTorch. Training and evaluation code can remain in Python because it is research tooling.

The separate `model_adapters/geocalib/` component is a runtime ML primitive, outside the research package. Rust invokes the installed `xdremux-geocalib` helper through a bounded process boundary. It returns observations only; the engine owns their interpretation and admission. See [installation and the observation contract](../model_adapters/geocalib/README.en.md). Product archives do not include its Python environment, weights, FFmpeg or ExifTool. Automatic Cinematic input requires those local dependencies; explicit focal input bypasses them. No conversion downloads models automatically.


## Find the relevant files

| Path | Purpose |
| --- | --- |
| `crates/` | Rust product implementation, portable `xdremux-infer` helper, and Rust tests. |
| `models/` | Example local ONNX manifest (`manifest.example.json`) documenting model roles, licenses, and research-only opt-in fields. |
| `Sources/XDRemuxAppleAdapter/` | Swift Apple framework adapter called by the runtime. |
| `Sources/XDStylesNative/`, `Sources/XDCinematicNative/`, and `Sources/XDTextureNative/` | Native operations used by the adapter. |
| `model_adapters/` | Local model primitives that return observations to Rust. |
| `xdremux_py/` | Python research and training tools. |
| `tests/` | Python regressions, repository policy tests, verification self-tests, and small synthetic fixtures. |
| `fixtures/` | Versioned real media used by strict validation checks. |
| `scripts/` | [Repository automation](../scripts/README.en.md) for CI, validation, Apple checks, diagnostics, distribution, and performance. |
| `docs/` | Current guidance and validation records. Historical audits are in `docs/history/`. |
| `research/` | OPPO Styles, Texture Styles, video Styles, and Palette investigations. |
| `benchmarks/` | Versioned performance baselines. Generated measurements remain separate. |
| `research/oppo_styles/models/` | Optional research models and their documentation. |

## Keep research controls separate

Environment variables support encoding diagnostics, retained scratch files, style rendering, and research model selection.

Add a research variable to a normal user command only when product behavior requires it. Treat a research switch as a stable public interface only when the Rust product implementation and tests depend on it.
