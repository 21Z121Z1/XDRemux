# XDRemux CLI (Portable Linux / Windows Package)

## English

### Requirements

Keep the complete directory together. Running this package does not require a repository checkout, Rust, CMake, Homebrew, apt, or vcpkg.

- **Linux (`x86_64`)**: requires a compatible glibc and libstdc++ runtime (see `manifest.json` for the exact build host and glibc version). `bin/xdremux` loads its bundled shared libraries from `lib/` via `$ORIGIN/../lib`.
- **Windows (`x86_64`)**: runs on 64-bit Windows 10/11. `bin\xdremux.exe` loads its bundled DLLs from `bin\`. The binaries are unsigned.

This portable package covers Rust CLI commands: ProXDR to ISO/TS 21496-1 HDR conversion, dual-layer HDR HEIF/JPEG output, Motion Photo to Live Photo or Android Motion Photo conversion, `batch`, `categorize`, `inspect`, and portable `validate`.

Apple-framework editing features (`--apple-styles`, `--apple-portrait`, `--apple-portrait-oppo`, `--apple-cinematic`) require the macOS arm64 package on Apple silicon and macOS 27.

### Run a conversion

Specify a separate output path to retain the ProXDR source. Omitting `--output` for a ProXDR still replaces that source after conversion succeeds.

```bash
# Linux
./bin/xdremux --lang en --help
./bin/xdremux convert --input "/path/to/IMG_001.heic" --output "/path/to/IMG_001_hdr.heic"
./bin/xdremux validate "/path/to/IMG_001_hdr.heic"
```

```powershell
# Windows
.\bin\xdremux.exe --lang en --help
.\bin\xdremux.exe convert --input "C:\path\to\IMG_001.heic" --output "C:\path\to\IMG_001_hdr.heic"
.\bin\xdremux.exe validate "C:\path\to\IMG_001_hdr.heic"
```

libheif is compiled with built-in libde265, x265, and libsharpyuv support and plugin loading disabled. No runtime environment-variable setup is required.

### Select a language

The selection order is `--lang`, `XDREMUX_LANG`, `LC_ALL`, `LC_MESSAGES`, `LANG`, then `en`. Empty environment values are ignored. Supported `zh` locales, including `zh_CN.UTF-8`, select Simplified Chinese. `C` and `POSIX` select English.

Unsupported environment locales fall back to English. An unsupported explicit `--lang` value is a usage error. JSON, subcommands, option names, enum values, schemas, and exit codes remain unchanged.

### Signatures and notices

The Windows package is unsigned. SmartScreen or download-origin warnings require user review; do not disable system-wide security protections.

`share/licenses/xdremux/` contains the complete **GPL-3.0-only** text and the project's licensing scope. The original photographs/videos in `fixtures/` and Core ML model packages are excluded from that grant. `share/licenses/rust/` preserves resolved Rust dependencies' original notices and `share/licenses/rust-dependencies.json` inventories their versions, source identities, and notice checksums. Native dependency notices are in `share/licenses/`; their pinned source archives are in `share/sources/`. x265 is GPL-2.0-or-later; libheif and libde265 are LGPL-3.0-or-later; libwebp is BSD-3-Clause.

`CORRESPONDING_SOURCE.md` links to the **exact XDRemux source revision** recorded in `manifest.json` and the relevant build instructions. Retain these files when redistributing. A passing package test does not itself establish compliance with every applicable license, patent, or source-offer obligation.

## 简体中文

### 运行条件

请保持完整目录结构。运行此包不需要克隆仓库，也不需要安装 Rust、CMake、apt 或 vcpkg。

- **Linux（`x86_64`）**：需要兼容版本的 glibc 与 libstdc++ 运行时（构建环境与 glibc 版本见 `manifest.json`）。`bin/xdremux` 通过 `$ORIGIN/../lib` 从 `lib/` 加载随包附带的动态库。
- **Windows（`x86_64`）**：运行于 64 位 Windows 10/11。`bin\xdremux.exe` 直接从 `bin\` 同级目录加载随包 DLL。二进制文件未签名。

此可移植包包含 Rust CLI 通用能力：ProXDR 转 ISO/TS 21496-1 HDR、双层 HDR HEIF/JPEG 输出、Motion Photo 转 Live Photo 或 Android Motion Photo、`batch`、`categorize`、`inspect` 与可移植 `validate`。

依赖 Apple 框架的编辑功能（`--apple-styles`、`--apple-portrait`、`--apple-portrait-oppo`、`--apple-cinematic`）需要 Apple silicon 与 macOS 27 上的 macOS arm64 包。

### 执行转换

需要保留 ProXDR 源文件时，指定独立输出路径。ProXDR 静态照片省略 `--output` 后，会在转换成功时替换源文件。

```bash
# Linux
./bin/xdremux --lang zh-CN --help
./bin/xdremux convert --input "/path/to/IMG_001.heic" --output "/path/to/IMG_001_hdr.heic"
./bin/xdremux validate "/path/to/IMG_001_hdr.heic"
```

```powershell
# Windows
.\bin\xdremux.exe --lang zh-CN --help
.\bin\xdremux.exe convert --input "C:\path\to\IMG_001.heic" --output "C:\path\to\IMG_001_hdr.heic"
.\bin\xdremux.exe validate "C:\path\to\IMG_001_hdr.heic"
```

libheif 已内建 libde265、x265 和 libsharpyuv 并关闭动态插件加载，无需配置额外环境变量。

### 选择语言

选择顺序为 `--lang`、`XDREMUX_LANG`、`LC_ALL`、`LC_MESSAGES`、`LANG`，最后为 `en`。空环境变量会被忽略。`zh_CN.UTF-8` 等受支持的 `zh` 区域设置选择简体中文，`C` 和 `POSIX` 选择英文。

不支持的环境语言回退到英文。显式指定不支持的 `--lang` 值时返回用法错误。JSON、子命令、选项名、枚举值、模式和退出码保持不变。

### 签名与许可声明

Windows 二进制未进行代码签名。下载来源或 SmartScreen 提示需由用户自行核验，不要关闭全系统安全保护。

`share/licenses/xdremux/` 包含项目完整的 **GPL-3.0-only** 许可证和适用范围说明。`fixtures/` 中的照片、视频及 Core ML 模型包不在 GPL 授权范围内。`share/licenses/rust/` 收录 Rust 依赖的原始许可文本，`share/licenses/rust-dependencies.json` 记录依赖版本、来源与许可文件校验和。`share/licenses/` 还保留原生依赖声明，`share/sources/` 提供固定校验和的原生依赖源码包。x265 使用 GPL-2.0-or-later，libheif 与 libde265 使用 LGPL-3.0-or-later，libwebp 使用 BSD-3-Clause。

`CORRESPONDING_SOURCE.md` 提供与 `manifest.json` 所记载提交**精确对应**的项目源码地址及构建说明。再分发时保留这些文件。包测试通过本身不等于所有许可、专利及源码提供义务均已满足。
