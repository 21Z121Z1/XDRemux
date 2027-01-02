# Repository automation

English | [简体中文](README.md)

Scripts in this directory build, measure, or validate the Rust product. They do not define conversion policy. Run the examples from the repository root.

## Select the script owner

| Directory | Responsibility |
| --- | --- |
| `ci/` | CI coordination and completion receipts bound to a commit. |
| `validation/` | Portable Rust contracts, real-fixture checks, and CLI acceptance tests. |
| `apple/` | Apple framework and device acceptance on the required platform. |
| `diagnostics/` | Read-only media inspection and comparison. |
| `performance/` | Measurements and budget checks. Baselines are in `../benchmarks/`. |
| `distribution/` | Pinned native builds, macOS `arm64` / Linux `x86_64` / Windows `x86_64` packaging, linkage audits, archives, isolated smoke checks, and release validation. |

Start with the applicable command:

```bash
cargo run --offline --locked --manifest-path scripts/ci/rust/Cargo.toml -- --help
cargo run --offline --locked --manifest-path scripts/ci/rust/Cargo.toml -- cli-smoke
python3 -m unittest tests.validation.test_repository_layout -v
```

## Understand package checks

The `rust-cli-core.yml` workflow tests the portable Rust core and builds relocatable packages for macOS (`xcode-27`, `arm64`, macOS 27 deployment target), Linux (`x86_64`), and Windows (`x86_64`). `release.yml` uses the same scripts to create verified Draft Releases.

Packaging checks each bundled Mach-O, ELF, or PE file's architecture and dynamic-linkage closure, then runs real conversions outside the checkout with a clean system-only environment. Feature-specific native checks remain separate requirements.

## Keep tools with their owner

Research training and export tools belong to their research area, such as [`research/oppo_styles/tools/`](../research/oppo_styles/tools/).

Python regressions belong in [`tests/`](../tests/README.en.md). Real media belongs in [`fixtures/`](../fixtures/README.en.md). Small synthetic vectors belong in `tests/fixtures/`. Save generated reports in the ignored `artifacts/` directory.

The [validation guide](../docs/quality/evals.en.md) identifies reusable checks. The [testing policy](../docs/quality/testing.en.md) defines what their results can prove.
