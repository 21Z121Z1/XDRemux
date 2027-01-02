# XDRemux CLI (Portable Linux / Windows Package)

## English

### Requirements

Keep the complete directory together. Running this package does not require a repository checkout, Rust, CMake, Homebrew, apt, or vcpkg.

- **Linux (`x86_64`)**: requires a compatible glibc and libstdc++ runtime (see `manifest.json` for the exact build host and glibc version). `bin/xdremux` loads its bundled shared libraries from `lib/` via `$ORIGIN/../lib`.
- **Windows (`x86_64`)**: runs on 64-bit Windows 10/11. `bin\xdremux.exe` loads its bundled DLLs from `bin\`. The binaries are unsigned.

This portable package covers Rust CLI commands: ProXDR to ISO/TS 21496-1 HDR conversion, dual-layer HDR HEIF/JPEG output, Motion Photo to Live Photo or Android Motion Photo conversion, unified single/batch `convert`, `hdr-look`, `categorize`, and `models` (plus cross-platform still-image `--apple portrait` and `--apple styles` via `--inference-backend portable` with bring-your-own ONNX models and ONNX Runtime).

Apple-framework editing features — including `--apple portrait-oppo` (requires macOS ImageIO/Core Image), `--apple cinematic` (requires macOS Apple adapter / AVFoundation and Cinematic metadata), Live Photo `--apple styles`, OPPO DNG preview `--apple styles`, and native Apple Vision/Core ML inference — require the macOS arm64 package on Apple silicon and macOS 27.

### Run a conversion

Omitting `-o`/`--output` writes a new file beside the source without overwriting originals (pass `--in-place` to replace ProXDR stills in place).

```bash
# Linux
./bin/xdremux --lang en --help
./bin/xdremux convert "/path/to/IMG_001.heic" -o "/path/to/IMG_001_hdr.heic"
```

```powershell
# Windows
.\bin\xdremux.exe --lang en --help
.\bin\xdremux.exe convert "C:\path\to\IMG_001.heic" -o "C:\path\to\IMG_001_hdr.heic"
```

libheif is compiled with built-in libde265, x265, and libsharpyuv support and plugin loading disabled. No runtime environment-variable setup is required.

### Select a language

The selection order is `--lang`, `XDREMUX_LANG`, `LC_ALL`, `LC_MESSAGES`, `LANG`, then `en`. Empty environment values are ignored. Supported `zh` locales, including `zh_CN.UTF-8`, select Simplified Chinese. `C` and `POSIX` select English.

Unsupported environment locales fall back to English. An unsupported explicit `--lang` value is a usage error. JSON, subcommands, option names, enum values, schemas, and exit codes remain unchanged.

### Portable ONNX inference (`xdremux-infer`)

`bin/xdremux-infer` is bundled beside `bin/xdremux` and discovered automatically from `bin/` (`XDREMUX_INFER` overrides it). Model weights are bring-your-own via `models.json` plus ONNX files. Verify availability with `./bin/xdremux models verify --models-dir "/path/to/models" --json` (non-zero exit code when ONNX Runtime cannot be loaded, even if model hashes match).

ONNX Runtime (**1.23.2**, MIT) is intentionally not inside the archive. Fetch the verified official library and its MIT `LICENSE` with `scripts/distribution/fetch_onnxruntime.py`:

- Linux x86_64: `--target linux-x64`, archive SHA-256 `1fa4dcaef22f6f7d5cd81b28c2800414350c10116f5fdd46a2160082551c5f9b`; put `libonnxruntime.so` in `bin/` next to `xdremux-infer`.
- Windows x86_64: `--target windows-x64`, archive SHA-256 `0b38df9af21834e41e73d602d90db5cb06dbd1ca618948b8f1d66d607ac9f3cd`; put `onnxruntime.dll` in `bin\` next to `xdremux-infer.exe`.

Alternatively set `ORT_DYLIB_PATH` to the absolute library path. Retain the MIT `LICENSE` when redistributing ONNX Runtime.

### Signatures and notices

The Windows package is unsigned. SmartScreen or download-origin warnings require user review; do not disable system-wide security protections.

`share/licenses/xdremux/` contains the complete **GPL-3.0-only** text and the project's licensing scope. The original photographs/videos in `fixtures/` and Core ML model packages are excluded from that grant. `share/licenses/rust/` preserves resolved Rust dependencies' original notices and `share/licenses/rust-dependencies.json` inventories their versions, source identities, and notice checksums. Native dependency notices are in `share/licenses/`; their pinned source archives are in `share/sources/`. x265 is GPL-2.0-or-later; libheif and libde265 are LGPL-3.0-or-later; libwebp is BSD-3-Clause.

`CORRESPONDING_SOURCE.md` links to the **exact XDRemux source revision** recorded in `manifest.json` and the relevant build instructions. Retain these files when redistributing. A passing package test does not itself establish compliance with every applicable license, patent, or source-offer obligation.

## 简体中文

### 运行条件

请保持完整目录结构。运行此包不需要克隆仓库，也不需要安装 Rust、CMake、apt 或 vcpkg。

- **Linux（`x86_64`）**：需要兼容版本的 glibc 与 libstdc++ 运行时（构建环境与 glibc 版本见 `manifest.json`）。`bin/xdremux` 通过 `$ORIGIN/../lib` 从 `lib/` 加载随包附带的动态库。
- **Windows（`x86_64`）**：运行于 64 位 Windows 10/11。`bin\xdremux.exe` 直接从 `bin\` 同级目录加载随包 DLL。二进制文件未签名。

此可移植包包含 Rust CLI 通用能力：ProXDR 转 ISO/TS 21496-1 HDR、双层 HDR HEIF/JPEG 输出、Motion Photo 转 Live Photo 或 Android Motion Photo、统一的单文件/批量 `convert`、`hdr-look`、`categorize` 与 `models`（并支持通过 `--inference-backend portable` 搭配自备 ONNX 模型与 ONNX Runtime 跨平台生成静态图 `--apple portrait` 与 `--apple styles`）。

依赖 Apple 框架的编辑功能——包括 `--apple portrait-oppo`（需 macOS ImageIO/Core Image）、`--apple cinematic`（需 macOS Apple 适配器 / AVFoundation 与电影效果元数据）、实况 `--apple styles`、OPPO DNG 预览 `--apple styles` 以及 macOS 原生 Vision/Core ML 推理——需要 Apple silicon 与 macOS 27 上的 macOS arm64 包。

### 执行转换

省略 `-o`/`--output` 时会在源文件旁写出新文件而不覆盖原图（需要原地替换 ProXDR 静态照片时请显式传入 `--in-place`）。

```bash
# Linux
./bin/xdremux --lang zh-CN --help
./bin/xdremux convert "/path/to/IMG_001.heic" -o "/path/to/IMG_001_hdr.heic"
```

```powershell
# Windows
.\bin\xdremux.exe --lang zh-CN --help
.\bin\xdremux.exe convert "C:\path\to\IMG_001.heic" -o "C:\path\to\IMG_001_hdr.heic"
```

libheif 已内建 libde265、x265 和 libsharpyuv 并关闭动态插件加载，无需配置额外环境变量。

### 选择语言

选择顺序为 `--lang`、`XDREMUX_LANG`、`LC_ALL`、`LC_MESSAGES`、`LANG`，最后为 `en`。空环境变量会被忽略。`zh_CN.UTF-8` 等受支持的 `zh` 区域设置选择简体中文，`C` 和 `POSIX` 选择英文。

不支持的环境语言回退到英文。显式指定不支持的 `--lang` 值时返回用法错误。JSON、子命令、选项名、枚举值、模式和退出码保持不变。

### 跨平台 ONNX 推理（`xdremux-infer`）

`bin/xdremux-infer` 随包放在 `bin/` 中并会被自动查找（`XDREMUX_INFER` 可覆盖路径）。模型权重由用户通过 `models.json` 与 ONNX 文件自备。使用 `./bin/xdremux models verify --models-dir "/path/to/models" --json` 校验可用性：当 ONNX Runtime 无法加载时，即使模型文件哈希匹配也返回非零退出码。

ONNX Runtime（**1.23.2**，MIT 许可证）不内置于压缩包内。请用仓库脚本 `scripts/distribution/fetch_onnxruntime.py` 获取经过 SHA-256 校验的官方运行库及 MIT `LICENSE`：

- Linux x86_64：`--target linux-x64`，压缩包 SHA-256 为 `1fa4dcaef22f6f7d5cd81b28c2800414350c10116f5fdd46a2160082551c5f9b`；把 `libonnxruntime.so` 放到 `bin/`（与 `xdremux-infer` 同目录）。
- Windows x86_64：`--target windows-x64`，压缩包 SHA-256 为 `0b38df9af21834e41e73d602d90db5cb06dbd1ca618948b8f1d66d607ac9f3cd`；把 `onnxruntime.dll` 放到 `bin\`（与 `xdremux-infer.exe` 同目录）。

也可设置 `ORT_DYLIB_PATH` 指向动态库绝对路径。再分发 ONNX Runtime 时请保留 MIT `LICENSE` 文件。

### 签名与许可声明

Windows 二进制未进行代码签名。下载来源或 SmartScreen 提示需由用户自行核验，不要关闭全系统安全保护。

`share/licenses/xdremux/` 包含项目完整的 **GPL-3.0-only** 许可证和适用范围说明。`fixtures/` 中的照片、视频及 Core ML 模型包不在 GPL 授权范围内。`share/licenses/rust/` 收录 Rust 依赖的原始许可文本，`share/licenses/rust-dependencies.json` 记录依赖版本、来源与许可文件校验和。`share/licenses/` 还保留原生依赖声明，`share/sources/` 提供固定校验和的原生依赖源码包。x265 使用 GPL-2.0-or-later，libheif 与 libde265 使用 LGPL-3.0-or-later，libwebp 使用 BSD-3-Clause。

`CORRESPONDING_SOURCE.md` 提供与 `manifest.json` 所记载提交**精确对应**的项目源码地址及构建说明。再分发时保留这些文件。包测试通过本身不等于所有许可、专利及源码提供义务均已满足。
