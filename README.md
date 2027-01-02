# XDRemux

[English](README.en.md) | 简体中文

XDRemux 将受支持的厂商 ProXDR 照片转换为 ISO/TS 21496-1 HDR HEIC，也将受支持的 Android Motion Photo 转换为 Apple Live Photo 文件对。

Rust `xdremux` CLI 自动识别源类型、HDR 结构和转换路径。源兼容性取决于实际文件结构和可用资源，而不是仅看设备型号。

## 支持的任务

| 任务 | 结果或命令 |
| --- | --- |
| 转换 ProXDR 或双层 HDR 静态照片 | `xdremux convert <INPUT>...` 输出 ISO/TS 21496-1 HDR HEIC（无损 HEVC 重封装）或双图 HDR JPEG（`.jpg`/`.jpeg`）。 |
| 转换受支持的 Motion Photo | 默认输出配对的 Apple Live Photo，或通过 `--target` / `--motion-format` 输出 Android/Google Motion Photo。 |
| 打包 Live Photo | `--motion-format pvt` 生成包含已验证文件对和元数据的 `.pvt` 目录包。 |
| 请求 OPPO 相册兼容输出 | `--target oppo` 同时适用于 ProXDR 静态照片与 OPPO 实况照片目标。 |
| 添加 Apple 编辑资源 | `--apple portrait\|portrait-oppo\|styles\|cinematic` 选择 Apple 人像、摄影与纹理风格（含 DNG 预览风格）或实验性待预处理电影效果元数据。 |
| 渲染 HDR 观感 | `xdremux hdr-look <INPUT>...` 为静态照片和实况照片生成 De-LTM 或保留原观感的 HDR。 |
| 批量转换集合 | 直接向 `xdremux convert` 传入多个文件或目录（可选 `-r`、`-o <DIR>`、`-j <N>`、`--resume`、`--categorize`、`--json`）。 |
| 分类整理资源 | `xdremux categorize <INPUT>... -o <DIR>` 或 `xdremux convert --categorize` 按资源类型与拍摄模式归档。 |
| 检查本地跨平台 ONNX 模型 | `xdremux models list` 与 `xdremux models verify` 离线检查 `--inference-backend portable` 所需的 `models.json`。 |
| 内部诊断与验证 | 不随发布包分发的 `xdremux-dev`（`inspect`、`validate`、`reconstruct-styles`、`live-style-bench`）供开发者与 CI 使用。 |

完整 Mac 产品面向 Apple silicon（`arm64`）与 macOS 27。同时为 Linux（`x86_64`）和 Windows（`x86_64`）构建附带固定版本原生 HEVC 库的 CLI 归档，并保留可移植源码构建和测试。可移植构建不能证明 Apple 框架支持或「照片」编辑行为。

选择编辑功能前，请先阅读[受支持设备与源证据](docs/supported-devices.md)和[Apple 编辑功能](docs/apple-features.md)。

## 构建或下载 Rust CLI

源码构建需要新版 Rust 工具链和带 HEVC 支持的 libheif。完整 Mac 包还需要 Apple 适配器，构建环境为 Xcode 27 和 macOS 27 部署目标。

```bash
git clone https://github.com/21Z121Z1/XDRemux.git
cd XDRemux
cargo build --locked --release -p xdremux-cli
./target/release/xdremux --help
```

下文示例假设 `xdremux` 位于 `PATH` 中。使用源码构建时，将 `xdremux` 替换为 `./target/release/xdremux`。

开发时可通过 Cargo 调用 CLI：

```bash
cargo run --locked -p xdremux-cli -- --help
```

Apple 适配器以及 macOS、Linux、Windows 可重定位打包步骤见[开发指南](docs/development.md)。

## 转换单张照片或目录

> [!NOTE]
> 省略 `-o`/`--output` 绝不覆盖原文件：XDRemux 会在源文件旁写入新文件（例如 `IMG_001.xdremux.heic`）。如需原地替换 ProXDR 或 ISO HDR 静态照片，请显式传入 `--in-place`。

转换受支持的 ProXDR 静态照片：

```bash
xdremux convert IMG_001.heic -o IMG_001_hdr.heic
xdremux convert IMG_001.heic --in-place
```

转换受支持的 Motion Photo：

```bash
xdremux convert IMG_001.jpg
xdremux convert IMG_001.jpg --target xiaomi -o IMG_001MP.jpg
```

未指定 `--target` 时，Motion Photo 转换会生成配对的 HEIC 与 MOV，并保持原文件不变。`--target` 接受 `apple`、`android-standard`（别名 `standard` 和 `google`，共用同一规划和相同输出字节）、`samsung`、`oppo`、`vivo`、`xiaomi`、`huawei` 或 `honor`。写入前会打印该输入的预检证据。非交互会话需要传入 `-y`/`--yes`，但该选项不能启用尚不存在的编码器。OnePlus 与 realme 使用 `oppo`。`xiaomi` 和 `android-standard` 写入公开 Motion Photo。`oppo` 在 JPEG 上沿用已有 `OpCamera` 字段；17.10.62 和 25.17.35 都要求 `image/jpeg`，因此不声称 HEIF 播放支持。`vivo` 保留已同时具备两个 UUID 盒子的样本，其他 JPEG Motion Photo 则写作单 JPEG 附带原 MP4（视频前带 ExtInfo）。HEIC 静态图在重编码前停止；10.0.10.42 是 Y04s/W20 安装包，而非机型识别结果。`huawei` 仅保留原本就是 OpenHarmony HEIC 静态图加追加 MP4 的文件，不凭空构造 `videoId`，也不发布 Android 相册 11.0.19.478 的 40 字节尾部；鸿蒙相册导入未经验证。`--target oppo` 面对 HEIC 源时按 JPEG Motion Photo 规划并在重编码前停止。保留的视频字节保持不变。结构检查不代表相册播放结果。详见 [CLI 参考](docs/cli.md)。

如需生成面向 OPPO 相册的 ProXDR 静态照片，使用 `--target oppo`：

```bash
xdremux convert IMG_001.heic -o IMG_001_oppo.heic --target oppo
```

使用同一个 `convert` 命令批量转换目录或多个文件：

```bash
xdremux convert photo_dump/ -r -o converted/
xdremux convert photo_dump/ -r -o converted/ --resume --json
```

多文件与目录转换会在写入前统一规划输出路径，通过 `-j`/`--jobs` 控制并发，并逐项汇报失败。Live Photo `--resume` 仅在 `-o <DIR>` 中持久化来源与输出身份匹配时复用已完成项目。详见[批量与恢复选项](docs/cli.md#批量与恢复选项)。

## 渲染 HDR 观感

```bash
xdremux hdr-look photo_dump/ -r -o hdr-look-out/
xdremux hdr-look capture.HEIC capture.MOV --motion-format pvt -o hdr-look-out/
```

`hdr-look` 使用 De-LTM（默认）或原观感模式（`--no-de-ltm --hdr-upconvert`）渲染 HDR 静态照片和实况照片。

## 分类整理资源

```bash
xdremux categorize photo_dump/ -r -o categorized/ --dry-run
xdremux categorize photo_dump/ -r -o categorized/
```

第一条命令仅输出规划而不写入文件，第二条命令将资源复制到分类目录。目录递归默认关闭，需通过 `-r`/`--recursive` 显式开启。已验证的 Live Photo 静态图和 MOV 保持为同一资源。使用 `xdremux convert --categorize` 可将转换结果直接归档到分类目录。

## Apple 编辑功能

Rust 负责功能选择、资源准备、结果验证与发布。Swift 适配器执行需要 Apple 框架的操作；`--inference-backend portable` 通过本地 ONNX 模型（`xdremux models verify`）在跨平台环境执行静态照片人像和摄影风格推理。

`--apple portrait` 请求完整人像资源集；`--apple portrait-oppo` 使用 OPPO 深度与已有蒙版而不调用 Vision，效果受限且仍需要 macOS 公开 ImageIO 与 Core Image API。

`--apple styles` 为 HDR 静态照片、受支持的 OPPO DNG 预览图和 macOS 实况照片生成摄影风格与纹理风格；`--apple cinematic` 为普通视频生成待处理的电影效果元数据，但待处理状态不保证「照片」可处理所有输入。

源要求与验证边界见[Apple 编辑功能](docs/apple-features.md)和[电影效果契约](docs/cinematic.md)。

## 代码与文档

CLI 调用 Rust 运行时，运行时通过媒体 crate 和平台适配器执行引擎生成的计划。产品策略保留在 Rust。Python 工具用于研究与模型训练。

| 文档 | 用途 |
| --- | --- |
| [CLI 参考](docs/cli.md) | 选项、默认值、输出安全规则与退出码。 |
| [架构说明](docs/architecture.md) | 模块职责与媒体契约。 |
| [开发指南](docs/development.md) | 构建、打包与贡献者检查。 |
| [测试策略](docs/quality/testing.md) | 各类变更所需的验证证据。 |
| [文档索引](docs/README.md) | 研究工具、验证记录及其他指南。 |

`fixtures/` 中受版本管理的媒体用于真实文件测试。样本身份与来源始终是测试契约的一部分。

## 许可证

XDRemux 原创源代码采用 [GPL-3.0-only](LICENSE) 许可，并对作者在 v1.0–v1.4 中的代码附带补充授权。照片/视频样本及 Core ML 模型权重**不**适用 GPL 许可；详见[许可范围与历史版本](LICENSING.zh-CN.md)。
