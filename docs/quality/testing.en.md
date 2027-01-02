# Testing policy

English | [简体中文](testing.md)

A change is complete only when the evidence covers the behavior that changed. Select checks from the layers below. Commands are in the [test guide](../../tests/README.en.md). Receipt procedures are in the [validation runbook](../validation/README.en.md).

## Match the evidence to the claim

| Evidence | Command or source | Scope of the result |
| --- | --- | --- |
| Unit and contract tests | `cargo test --workspace --locked` | Rust product, parser, format, Apple-feature policy, and transaction behavior. |
| Repository policy tests | `python3 -m unittest discover -s tests -t . -v` | Cross-file rules, Python behavior, documentation, and architecture contracts. |
| Real media tests | `fixtures/` and `xdremux-ci motion-fixtures` | Behavior on the versioned or supplied media. |
| Native framework tests | macOS validation jobs | The ImageIO, PhotoKit, or other Apple framework behavior exercised by the test. |
| Device tests | Recorded or manual device validation | Behavior on the tested gallery, Photos version, display, and device. |
| Completion receipt | `xdremux-ci gate` (`scripts/ci/rust/`) | The declared checks passed for the specified commit. |

Source-inspection tests establish static contracts. They do not establish conversion behavior. A parser pass does not establish device behavior or correct gallery rendering.

## Select the minimum complete checks

The complete product gate targets arm64/macOS 27. It includes the app, adapter, relocated package, source preservation, HDR, Styles, and performance checks. Rust core tests remain enabled on Linux, Windows, and macOS. Intel product packages are outside the supported distribution scope.

An unavailable native environment, a failed operation, or an untested device behavior remains a gap. The platform scope does not make those checks pass.

| Change | Minimum evidence |
| --- | --- |
| Documentation only | Documentation policy and link checks. |
| CLI parser or messages | Tests for the affected parser and output behavior. |
| HDR or containers | Unit tests and a real conversion or an equivalent functional fixture. |
| Motion Photo | Parser and writer tests, plus the applicable real-fixture checks. |
| Apple features | Structural tests and the applicable native framework or device checks. |
| App behavior | App build and the affected model or UI tests. |
| Verification framework | Completion-gate self-tests and a real gate run. |

When practical, add a regression assertion that fails for the original source defect. Use the smallest set of checks that covers the changed behavior.

### CI execution owners

[`ci.yml`](../../.github/workflows/ci.yml) owns the required `exact-head` check and executes product verification through the zero-dependency Rust CI runner [`xdremux-ci`](../../scripts/ci/rust/Cargo.toml). Portable static, policy, CLI smoke, conformance, Motion Photo corpus, ProXDR corpus, and 3-way sharded workspace tests run in parallel on `ubuntu-latest` ([portable checks plan](../../scripts/ci/portable-checks-plan.json) and `portable-tests-shard-{1,2,3}-plan.json`). Only minimal irreducible macOS Apple Framework checks and performance budgets run on the single `xcode-27` slot ([Apple native plan](../../scripts/ci/apple-native-plan.json)). The `exact-head` aggregator on `ubuntu-latest` requires all expected upstream jobs to succeed and runs `xdremux-ci gate merge-verify` (cross-checked by the standalone `completion_receipt` binary) to bind every partial receipt to the same checked-out commit. For single-host local acceptance on macOS, the combined [product plan](../../scripts/ci/product-plan.json) remains available via `xdremux-ci local-accept`.

Every plan verifies the checked-out SHA and publishes a fresh receipt. A failed selector fails the required check. The Actions log shows each check as it starts. The job summary reports its duration and any failure or timeout. Independent checks still run after a failure.

| Changed files outside Markdown | Required plan |
| --- | --- |
| None | [Documentation and link checks](../../scripts/ci/documentation-plan.json) on Linux. |
| Only the PVT probe, its Python tests or boot recordings | [PVT regression checks](../../scripts/ci/pvt-plan.json) on Linux, including Rust and Python boot observations, simulator replays, documentation and CI policy. |
| Portable-only product changes on a PR (excluding macOS/Apple adapter, Styles, Texture, Portrait, orientation, CI, or dependency inputs) | Parallel [portable checks](../../scripts/ci/portable-checks-plan.json) and 3-shard portable workspace tests on Linux; `apple-native` is skipped on the PR and always runs on `main` pushes and manual dispatches. |
| Any macOS/Apple-touching path, Cargo/Swift manifests, CI configuration, `push` to `main`, or manual dispatch | Parallel Linux portable checks and 3-shard workspace tests plus [Apple native checks](../../scripts/ci/apple-native-plan.json) on `xcode-27`, merged by `exact-head`. |

The [Rust change selector](../../scripts/ci/rust/src/select_checks.rs) reads a NUL-delimited Git diff that includes both sides of moves and deletions. [Path rules](../../scripts/ci/check-selection.tsv) select native research jobs for their respective inputs. Shared CI changes exercise workflow checks and `xdremux-ci` Rust unit tests. In GitHub Actions, **Research evidence** accepts a single `job` and **Rust CLI portability** accepts a platform or the macOS package as `target`. Both manual inputs default to `all`.

`rust-proxdr-real-fixtures.yml` owns fixture hashes, inspection, and representative real conversions. The portability workflow owns the Linux and Windows unit suites; the fixture job does not repeat them. Cross-platform Rust tests and relocated package checks remain in `rust-cli-core.yml`, backed by exact-key sealed native HEVC prefix caches (`xdremux-ci native-cache seal` / `verify`, with no fuzzy `restore-keys`). For PRs confined to `Sources/`, `Package.swift` or Apple scripts, the portability workflow skips the portable matrix. Mixed changes, pushes to main and full manual runs retain the platform matrix.

Compatible workflows share Cargo dependency caches keyed by platform, host ABI, toolchain, manifests, build profile, and native provider. CI uses optimization level 2 (`debug = 0`) for debug jobs with overflow checks and debug assertions enabled. Release profiles are unchanged. Every job builds the checked-out workspace and records fresh verification evidence.

`performance.yml` retains automatic product timing, RSS, helper-launch limits, and the native release RGB8 check. Isolated codec/VideoToolbox measurements run on manual replay. Pull requests also compare Styles and Portrait against the exact PR base on the same runner. Portrait must remain byte-identical. Styles accepts matching sets of observed complete-file hashes (including each arm's profile within its timed set), or requires matching Styles equivalence keys: non-Exif item bytes are identical, Exif items keep identical container byte lengths with all reachable IFD tag values equal (ignoring unreferenced slack bytes and physical IFD pointer offsets), and typed MakerNote tag 84 binary-plist semantic values match (ignoring bplist key serialization order). HEVC tiles, matte pixels, other MakerNote tags, and physical Exif container sizes are never relaxed. Matching sampled sets establish exact cross-revision counterparts, not determinism of every future render. Manual replay supports an explicit comparison base and a raw-byte-only mode. These comparisons supplement the unchanged performance budgets and do not establish real-device Photos behavior.

### Preserve performance reference values

The [macOS 27 budget](../../benchmarks/macos27-arm64-product-baseline.json) retains its original measurements. The `apple-styles` case permits twice the historical median and p95 wall times. This allowance covers full-resolution HDR reconstruction before Linear Thumbnail reduction.

The RSS and helper-launch limits remain unchanged. Other workloads use the shared wall-time tolerance. The [measurement guide](evals.en.md) defines current reports and the limits of performance conclusions.

## Preserve fixtures and restrict uploaded media

The `fixtures/` directory contains versioned real Motion Photo files. Their exact bytes are part of the test contract. `fixtures/SHA256SUMS` records their identities. Strict Rust CI checks use these files across JPEG and HEIC/HEIF layouts.

Some older ProXDR, Apple-feature, and device-only samples can remain private or outside the repository. Do not describe every real sample as private.

Native checks can create media and pixel buffers on the runner. Automatic Actions uploads must contain only the named diagnostic reports, hashes, and logs. Do not upload source photos, converted portraits, rendered comparisons, or pixel dictionaries.

Keep media generation, native readback, and failure assertions in the tests. Restrict uploads without skipping those checks. For device validation, produce Photos import files locally.

## Report device limits

Claims about Photos editing, OPPO Gallery display, or another device UI need evidence from that environment. If the environment is unavailable, report only the behavior actually tested. Do not mark untested device behavior as passed.

## Keep documentation consistent with code

Command names, options, defaults, output-safety rules, and support limits are product contracts. When code changes a contract, update both language versions in the same change. Follow the [technical writing guide](../style-guide.en.md).

## Keep research evidence separate

The reusable [`research.yml`](../../.github/workflows/research.yml) workflow contains portable research tests, native carrier readback, and the pinned Photographic Styles tone sweep. It also contains the provisional system HEIF HDR measurement and PVT admission probe.

Jobs use the exact PR or `main` SHA with read-only permissions. Manual replay accepts no alternate source or secrets. Native tone and system HEIF jobs use `xcode-27` and retain measurement artifacts for one day.

Research results do not supply the `exact-head` product gate. They do not establish Photos editing, slider response, save/reopen behavior, or gallery acceptance.

### Interpret the PVT probe

The simulator runs automatically for changes to `scripts/apple/pvt_native_import/` or `crates/xdremux-cli/examples/pvt_boot_status.rs`. Replay tests and recordings alone stay on Linux. To request native evidence for another change, run `gh workflow run research.yml --ref <branch> -f job=pvt-native-import` and verify the source SHA in the report. A replay pass leaves simulator and device admission unverified.

The readiness control and product probe use one clean checkout. CI requires the installed iOS 27.0 runtime and iPhone 11 device type. A missing or incompatible pair stops the control before simulator creation. Direct runs that omit both pin options retain catalog-based selection.

Before simulator creation, the job checks that the selected runtime supports the chosen iPhone type. It also checks the device type's runtime version bounds and independently verifies membership in the supported list.

The product probe runs at most once. It starts only after the control simulator passes and the job verifies deletion of that simulator. The control passes its exact pair through `--required-runtime` and `--required-device-type`. The product checks that pair against fresh catalogs without selecting a replacement. After build and preparation, it checks the same pair again immediately before simulator creation. A changed or incompatible pair blocks creation.

The control submits one application-inventory query with a 120-second deadline.
A timeout keeps readiness blocked and collects bounded host diagnostics for the
owned simulator before cleanup. These diagnostics do not establish readiness or
Photos admission.

The product probe permits at most three startup inventory queries, each with a
120-second deadline. A real inventory reply is required before its single reader
installation. The registration query after that command and each owned app/data container
readback use the same 120-second query deadline. The reader may be installed
only once; matching installed bytes and both owned containers are required
before the native probe continues. A timeout does not establish admission.

The file promise uses the package interchange type declared readable by
`PHLivePhoto`, rather than assuming the filesystem's content-type alias is a
Photos reader type. Before sharing, a separate provider must load the exact
whole directory through that native reader, with positive dimensions and
unchanged member hashes. UIKit receives that native decoder result, with its
object class and the opaque whole-package origin bound to the input receipt.
Receipts distinguish native decoding from the later system save callback and
independent library readback; decoding alone is not admission. They retain both
the filesystem/provider facts and the consumer type, native decode and hashes.
Neither a Live Photo object type label nor assembly from extracted resources can
substitute for whole-package decoding, system save and independent readback.

All system share sheets use the invoking button as their popover source view
and its bounds as the source rectangle. The image availability control and both
whole-package routes use the same presentation path, including regular-width
windows.

When the UI test fails, the probe collects a bounded native log for its reader
inside the owned simulator before deletion. A failed diagnostic query preserves
the original test failure and does not prevent cleanup.

The product receipt must identify the same source SHA, runtime, and device type. A passing control does not prove PVT admission. Admission requires whole-package identity and independent PhotoKit readback.

The control and product boot monitors require a zero process exit and an owned-device `Finished` terminal record. Migration failure, an already-booted shortcut, or unknown output blocks inventory or installation. This check does not replace inventory, Photos Save, or independent PhotoKit readback.

Stage observations identify the source and session. Each stage retains monotonic times within its named process clock. An unstarted or timed-out stage leaves admission unobserved.

Cleanup command results and independent observations that resources are absent are separate facts. Later absence does not change a failed or uncertain original receipt. The control wrapper stores overall acceptance in `status` and native facts in `product_observations`. A cleanup failure does not erase verified admission observations.

Each owned simulator receives one shutdown command with a 180-second deadline,
then one delete command with a 60-second deadline and an independent absence
query with a 20-second deadline. Guest service teardown has its own window;
timeouts remain failures even when later deletion confirms absence.

Portable event and history replays test the probe's reporting behavior only. To claim that a changed native runner works, execute it with a simulator created for that run. Photos admission still requires the complete save and independent readback sequence. See the [Motion Photo verification recipe](../../.agents/skills/xdremux-verify/features/motion-photo.md).

Keep experiment commands and promotion criteria beside their code. Do not create a workflow for each hypothesis. Product orientation readback runs in `ci.yml` at the same SHA as Rust product tests. ImageIO reads the synthetic oriented HEIF and checks its expected geometry.
