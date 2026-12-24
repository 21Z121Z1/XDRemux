# XDRemux CLI 参考

[English](cli.en.md) | 简体中文

XDRemux 的唯一产品入口是 Rust `xdremux` CLI。工具会自动识别源类型、ProXDR 或 Motion Photo 路由以及 HDR 结构。标准转换不需要指定设备代数、格式或编解码器开关。

完整 Mac 产品交付面向 Apple silicon（`arm64`）和 macOS 27。Rust 核心保留 Linux、Windows、macOS 构建及可移植测试。可移植构建不证明 Styles SPI 或其他 Apple 功能可用；这些功能需要文档规定的 SDK、运行时 API、硬件和原生检查。

Swift 包提供 Apple 适配器，Python 工具用于研究和训练，不再定义新的 CLI 产品语义或单独的产品策略。

## 命令

### 公开 `xdremux` CLI

| 命令 | 输入与结果 |
| --- | --- |
| `convert` | 一个或多个文件或目录。转换受支持的 ProXDR 静态照片、ISO HDR HEIF、Motion Photo（Motion Photo 默认自动转换为 Live Photo）、搭配 `--apple styles` 的 DNG 预览图，或搭配 `--apple cinematic` 的普通视频。 |
| `hdr-look` | 为静态照片和 Apple Live Photo 生成 De-LTM 或保留原观感的 HDR。 |
| `categorize` | 按资源类型和主要拍摄模式复制照片资源到确定目录。不执行转换。 |
| `models` | 查看（`list`）或校验（`verify`）本地跨平台便携式 ONNX 模型清单（`models.json`）及 `xdremux-infer` 就绪状态。不转换，也不下载文件。 |

### 内部 `xdremux-dev` CLI（不随发布包分发）

随 `xdremux` 一起编译，用于开发、CI 与研究，绝不打包进用户发布归档。

| 命令 | 输入与结果 |
| --- | --- |
| `xdremux-dev inspect` | 输出解析得到的源文件事实。不执行转换。 |
| `xdremux-dev validate` | 验证受支持的 ISO HDR HEIF、双图 JPEG、Apple Portrait HEIF、摄影/纹理风格 HEIF、Live Photo 成员文件或 PVT 目录。不执行转换。 |
| `xdremux-dev reconstruct-styles` | 在保留 SDR 的前提下使用内嵌 Apple 摄影风格数据重建相对场景 HDR（macOS）。 |

```bash
xdremux --help
xdremux convert --help
```

选项定义位于 [CLI 源码](../crates/xdremux-cli/src/lib.rs)。分类、HDR 观感、模型校验与验证分别位于 [categorize](../crates/xdremux-cli/src/categorize.rs)、[hdr_look](../crates/xdremux-cli/src/hdr_look.rs)、[models](../crates/xdremux-cli/src/models.rs) 和 [validate](../crates/xdremux-cli/src/validate.rs)。

## 统一输入输出约定

`convert`、`hdr-look` 与 `categorize` 遵循同一套 I/O 约定：

- 位置参数 `<INPUT>...`：一个或多个文件或目录（允许混合传入）。
- `-o, --output <PATH>`：单文件 `convert` 中可为明确输出文件/包路径或输出目录（当路径指向已有非 `.pvt` 目录、以斜杠结尾，或为无扩展名的新路径时按目录处理）；多文件/目录 `convert`、`hdr-look` 与 `categorize` 中均为输出目录。
- `-r, --recursive`：三个命令默认均不递归，传入 `-r`/`--recursive` 才递归扫描子目录，且绝不跟随符号链接。
- **默认安全**：省略 `-o`/`--output` 绝不覆盖原文件；仅 `convert --in-place` 显式允许原地替换 ProXDR/ISO HDR 静态照片。

## 终端语言

`--lang en` 选择英文，`--lang zh-CN` 选择简体中文。该全局选项可放在子命令前或后。

语言按以下顺序选取第一个适用项：

1. `--lang`
2. `XDREMUX_LANG`
3. `LC_ALL`
4. `LC_MESSAGES`
5. `LANG`
6. 英文

空环境变量会被忽略。`zh_CN.UTF-8` 等受支持的 `zh` 区域设置选择简体中文，`C` 和 `POSIX` 选择英文。不支持的环境语言回退到英文。显式传入不支持的 `--lang` 值返回用法错误。

语言只影响 CLI 自身的人类可读帮助、标签和错误说明，不改变 JSON、子命令名、选项名、枚举值、路径和退出码。Clap 解析细节及底层库或原生错误仍可能为英文。

## `convert`

必须传入至少一个位置 `<INPUT>` 路径（文件或目录）。`-o`/`--output` 可选，省略时不会替换原文件。

| 源类型或功能 | 省略 `-o`/`--output` 时的默认位置 | 源文件保护 |
| --- | --- | --- |
| ProXDR 或 ISO HDR 静态照片（含 `--apple portrait` / `--apple styles`） | 在源文件旁生成新的 `*.xdremux.heic`（重名时自动编号）。 | 保留源文件，除非显式传入 `--in-place`。 |
| 搭配 `--apple styles` 的 OPPO DNG | 在源文件旁生成新的 `*.xdremux.heic`。 | 绝不覆盖 DNG 原文件（拒绝 `--in-place`）。 |
| 默认文件对输出的 Motion Photo | 在源文件旁生成新的 HEIC 及同名 MOV。 | 不替换原文件，选定名称不会与现有成员冲突。 |
| `--motion-format pvt` 的 Motion Photo | 在源文件旁生成新的 `.pvt` 目录包。 | 不替换原文件。 |
| Google JPEG/HEIC 目标的 Motion Photo | 在源文件旁生成新的 `*MP.jpg` 或 `*MP.heic`。 | 不替换原文件，也不覆盖已有文件。 |
| `--apple cinematic` | 在源文件旁生成 `SOURCE.xdremux.mov`。 | 不替换原文件，已有目标路径直接拒绝。 |

```bash
xdremux convert IMG_001.heic -o IMG_001_hdr.heic
xdremux convert IMG_001.heic --in-place
xdremux convert IMG_001.jpg
xdremux convert photo_dump/ -r -o converted/
```

第三条示例要求输入是受支持的 Motion Photo；仅靠扩展名不能证明受支持。

### 双层 HDR 输出

`.jpg` 或 `.jpeg` 目标路径选择双图 JPEG 容器。主图重编码为 JPEG 并保留源 ICC 配置文件；Gain Map 保留尺寸与运算元数据，但会量化为 8 位并重编码。ISO 21496-1 APP2 载体保留参数，MPF 索引描述两张图像。其余目标扩展名保持 HEIF 输出。

```bash
xdremux convert IMG_001.heic -o IMG_001_hdr.jpg
```

JPEG 输出要求正向方向，且不能携带 OPPO 相机尾部或 Apple 编辑资源；请求此类组合会在发布前失败。多文件或目录 `convert` 对 ProXDR 静态照片输出 HEIF。

不含厂商扩展块的标准双层 HEIF 会经由标准图路径读取（包括 XDRemux 历史输出和其他实现生成的 ISO 21496-1 文件）。HEIF 输出完整保留压缩基图、色调映射载荷与压缩 Gain Map 分块（含 10/12 位 HEVC 源）。重封装要求均匀分块、一致的 `hvcC` 配置、兼容的压缩色彩声明及有序方向变换；无法保留的布局会被拒绝。

### 目标预设（`--target`）与 `--motion-format`

选择目标平台后，XDRemux 根据检查得到的源文件自动决定转换路由：

```bash
xdremux convert capture.jpg --target apple
xdremux convert capture.jpg --target google -y
xdremux convert capture.heic --target oppo
xdremux convert originals/ -r -o converted/ --target android-standard --resume -y --json
```

| 目标 | 当前路由 |
| --- | --- |
| `apple`（默认） | Motion Photo 输出 Apple Live Photo HEIC+MOV；ProXDR 静态照片输出标准 ISO HDR HEIC。 |
| `android-standard`（别名 `standard` 和 `google`） | 公开 Motion Photo 1.0 目标，三个名字共享同一规划与相同输出字节。规范不等于播放器，相册实机播放状态仍为 `unknown`。ProXDR 静态照片输出标准 ISO HDR HEIC。 |
| `samsung` | 公开 Motion Photo，明确剔除并报告 SEF 及次级自动播放流；HEIC 结果将顶层 `mpvd` 置于末尾。 |
| `oppo` | ProXDR 静态照片输出 OPPO 相册兼容布局；Motion Photo 输出公开 JPEG Motion Photo 并沿用源文件已有 `OpCamera` 字段（HEIF 输入回退为公开 HEIF Motion Photo）。OnePlus 与 realme 使用此目标。 |
| `vivo` | 保留已有双 UUID 盒子的 JPEG 样本，或写作单 JPEG 附带原视频；HEIF 输入回退为公开 HEIF Motion Photo。 |
| `xiaomi` | 使用 `MotionPhotoVersion=1` 的公开 JPEG Motion Photo；HEIF 输入回退为公开 HEIF Motion Photo。 |
| `huawei` | 保留已是 OpenHarmony 布局（HEIC + 追加 MP4、`com.openharmony.covertime` 与源 `videoId`）的文件；其他 Motion Photo 在确认后回退到 Android Motion Photo 1.0。鸿蒙相册播放未经验证。 |
| `honor` | 确认后回退为 Android 标准格式。XDRemux 输出兼容性尚未验证。 |

选择未经真机验证的 `--target` 时，`convert` 会在写入前输出实况预检信息。交互终端下输入 `y`，非交互运行中传入 `-y`/`--yes` 确认；`-y`/`--yes` 不能启用尚不存在的编码器。

`--motion-format pair|pvt|jpeg|heic` 显式覆盖实况照片容器：

- `pair`：Apple Live Photo HEIC + MOV 文件对（Apple 目标默认）。
- `pvt`：Apple Live Photo `.pvt` 目录包。
- `jpeg`：单文件 Google Motion Photo JPEG（`*MP.jpg`）。配合 `oppo`、`vivo` 或 `xiaomi` 时，允许的 HEIF 静态图在给出有损提示后可转码为 8 位 sRGB JPEG，视频字节原样保留。
- `heic`：单文件 Google Motion Photo HEIC（`*MP.heic`）。

Google Motion Photo 输出逐字节保留源视频容器（`preserve`）和精确显示时间戳，不静默丢弃资源。

### 转换选项

| 选项 | 要求与作用 |
| --- | --- |
| `-o, --output PATH` | 单文件输入时的输出文件/包路径，或输出目录。与 `--in-place` 冲突。 |
| `--in-place` | 原地替换 ProXDR 或 ISO HDR 静态照片。与 `-o`、`--categorize`、`--resume` 冲突；拒绝 Motion Photo、DNG 与 Cinematic。 |
| `-r, --recursive` | 递归扫描输入目录，绝不跟随符号链接。 |
| `--target TARGET` | 目标预设（默认 `apple`）：`apple`、`android-standard`（`standard`、`google`）、`samsung`、`oppo`、`vivo`、`xiaomi`、`huawei`、`honor`。 |
| `--motion-format FORMAT` | 显式实况格式：`pair`、`pvt`、`jpeg` 或 `heic`。 |
| `--apple FEATURES` | 逗号分隔的 Apple 编辑功能：`portrait`、`portrait-oppo`、`styles`、`cinematic`。当前每次转换支持单个特性；传入多特性组合（如 `portrait,styles`）返回退出码 `2`。指定 `--target` 时需为 `apple`。 |
| `--inference-backend auto\|portable\|apple` | 默认 `auto`。显式选择 `portable` 时，单文件 `portrait-oppo` 和中心对焦 `cinematic` 无须模型。其他功能的平台和模型要求见各节。 |
| `--models-dir DIR` | 包含本地 `models.json` 与 ONNX 权重的目录（覆盖 `XDREMUX_MODELS_DIR`）。 |
| `--model-profile standard\|high-quality` | 默认 `standard`。从 `models.json` 选择可商用便携式 ONNX 模型档位。 |
| `--allow-research-models` | 显式准入标记 `research_only: true` 的用户自备研究权重（如 Depth Pro 2），仅供非商业研究使用。 |
| `--focus-point X,Y` | 需配合 `--apple portrait`。覆盖自动主体选择的归一化正向对焦坐标（`[0, 1]`）。 |
| `--portrait-aperture F` | 需配合 `--apple portrait`。单张人像渲染元数据的模拟光圈 f 值（`[1.0, 32.0]`）。 |
| `--focal-length-35mm MM` | 需配合 `--apple cinematic`。覆盖自动读取或 GeoCalib 估计的 35mm 等效焦距。 |
| `--aperture F` | 需配合 `--apple cinematic`，默认 `2.8`，假定拍摄光圈。 |
| `-j, --jobs N` | 正整数。默认取可用并发数上限 `4`（回退 `1`）。 |
| `--resume` | 需配合 `-o <DIR>`。仅在 `-o` 目录中的 `.xdremux-motion-photo-checkpoint.jsonl.v4` 来源指纹与输出身份一致时复用已完成实况，并重试其余项目。 |
| `--categorize` | 直接按资源类型与拍摄模式归档转换结果。与 `--in-place` 及 `--apple cinematic` 不兼容。 |
| `-y, --yes` | 非交互运行中确认未经验证的目标警告。 |
| `--json` | 单文件与批量转换均输出统一结构的机器可读 JSON 回执（`"command": "convert"`）。 |

功能失败不会静默切换回退模式；必需源数据或原生能力缺失时在发布前失败。

### DNG 摄影风格

```bash
xdremux convert photo.dng --apple styles -o photo.heic
xdremux convert photo.dng --apple styles -o photo.heic --inference-backend portable --models-dir ./models
```

向 `xdremux convert --apple styles` 传入 OPPO Find X9 Ultra DNG（含全尺寸 Display P3 JPEG 与半尺寸 ISO Gain Map）会生成包含 B-conservative 摄影风格 V1 与纹理风格的新 HEIC（需 Apple silicon、macOS 27 及以上、Apple 适配器、Metal/Vision 与 `PATH` 中的 LibRaw `dcraw_emu`）。`--inference-backend` 决定纹理风格走 macOS Apple 适配器（`apple`，或默认 `auto`）还是跨平台 ONNX + 纯 Rust CPU 路径（`portable`，或带 `--models-dir` / `--model-profile high-quality` / `--allow-research-models` 的 `auto`）。始终拒绝覆盖已有文件或 `--in-place`。详见[DNG 摄影风格](apple-features.md#dng-摄影风格)。

### PVT 目录包输出

```bash
xdremux convert IMG_001.heic -o capture.pvt --motion-format pvt
xdremux-dev validate capture.pvt --json
```

此示例要求输入为受支持的 Motion Photo。`capture.pvt` 内含 `capture.heic`、`capture.mov` 和 `metadata.plist`（其中 `PFVideoComplementMetadataVersionKey` 为字符串 `"1"`）。

打包完整保留已生成文件对的字节、配对标识与封面时间，且绝不覆盖已有文件、目录或符号链接。现有 PVT 包及其内部成员均不可作为 `convert`、`hdr-look` 或 `categorize` 的输入。

### Apple 人像与实况摄影风格

```bash
xdremux convert portrait.heic -o portrait_apple.heic --apple portrait
xdremux convert portrait.heic -o portrait_oppo.heic --apple portrait-oppo
xdremux convert portrait.heic -o source_masks.heic --apple portrait-oppo --inference-backend portable
xdremux convert portraits/ -r -o converted/ --apple portrait-oppo -j 2
xdremux convert motion.jpg --apple styles --motion-format pvt -o motion.pvt
xdremux convert motion.jpg --apple styles --inference-backend portable --models-dir ./models --motion-format pvt -o motion.pvt
xdremux convert motion.jpg --apple styles --apply-style amber --style-tone -0.25 --style-color 0.2 --style-intensity 0.9 --motion-format pvt -o styled.pvt
```

`--apple portrait` 生成完整 5 路语义蒙版（macOS Apple 适配器或跨平台 `--inference-backend portable`）；`--apple portrait-oppo` 使用 OPPO 深度与已有蒙版而不调用 Vision（效果受限）。单文件可指定 `--inference-backend portable`，无须适配器或模型即可写出新 HEIC。此路径要求原始 OPPO 资源，拒绝原地替换和批处理。`--apple styles` 支持 HDR 静态图（macOS 或 portable）、受支持的 DNG 预览图（macOS）与 Apple 实况照片（默认使用 macOS Apple 适配器，或显式传入 `--inference-backend portable` 跨平台执行。可移植模式使用本地 `xdremux-infer` 模型，FFmpeg 负责视频解码和 Mode B 主视频编码，进程内 `libheif` + `x265` 负责辅助 HEVC 轨道编码）。

Mode B 与可移植实况照片摄影风格仍处于实验阶段。Mode B 仅接受单个动态照片输入和新的配对或 PVT 输出，不支持批处理与断点续传。在依赖照片 App 编辑、保存或重新打开结果前，请先在目标设备上验证。

传入 `--apply-style <CAST>`（`standard`、`amber`、`gold`、`rose-gold`、`neutral`、`cool-rose`、`vibrant`、`natural`、`luminous`、`dramatic`、`quiet`、`cozy`、`ethereal`、`muted-bw`、`stark-bw`）、`--style-tone <F32>`（`[-1.0, 1.0]`）、`--style-color <F32>`（`[-1.0, 1.0]`）或 `--style-intensity <F32>`（`[0.0, 1.0]`）可显式启用 Mode B（`bypassed = 0`），主动向实况视频应用摄影风格（重编码主视频轨道），并写入逐帧逆向 `Key 1`（1,152 字节）与 `StyleDeltaMap` 辅助轨道。这些参数需要配合 `--apple styles` 使用。

### 批量与恢复选项

传入多个输入、目录、`-o <DIR>`、`--resume` 或 `--categorize` 时会自动启用确定性批量规划器：

- 目录扫描默认不递归（需 `-r`/`--recursive`），跳过符号链接、隐藏项、PVT 目录与已生成的 `.xdremux` 输出。
- 常规扫描发现 HEIC、HEIF、JPG、JPEG；`--apple cinematic` 扫描 MOV、MP4、M4V、AVI、MKV。
- `--resume` 需配合 `-o <DIR>`，在 `<DIR>/.xdremux-motion-photo-checkpoint.jsonl.v4` 保存 v4 实况检查点日志，绑定源 SHA-256、输出路由、格式、编辑意图和已发布成员摘要。
- 每项独立汇报成功或失败；某一项失败不影响已发布的其他结果。

可移植测试不代表原生相册验收。声明 Google Photos、OPPO 相册或三星相册兼容前，请参考[Android 设备验证矩阵](validation/android-motion-gallery-matrix.md)。

## `hdr-look`

```bash
xdremux hdr-look capture.HEIC capture.MOV --motion-format pvt -o results
xdremux hdr-look /path/to/folder -r -o results
xdremux hdr-look capture.HEIC --no-de-ltm --hdr-upconvert -o native-look
```

`--de-ltm` 与 `--hdr-upconvert` 默认均为启用状态。

- **De-LTM**：使用内嵌摄影风格资源重建静态图 HDR（保留压缩 SDR 主图并使用 ISO 21496-1 RGB Gain Map）；实况视频使用无风格色彩、203-nit 漫反射白与 1000-nit 高光肩部。
- **原观感模式**（`--no-de-ltm --hdr-upconvert`）：逐字节复制带有效 ISO 或 Apple HDR Gain Map 的静态照片；实况视频保留风格色彩与漫反射色调映射，仅使高光增益匹配配对静态图。

同时传入 `--no-de-ltm` 与 `--no-hdr-upconvert` 会以用法退出码 `2` 终止。De-LTM 与实况 HLG 需要 Apple silicon、macOS 27 或更新版本及 Apple 适配器。

实况视频编码为 Main 10 HEVC BT.2020 HLG。`--motion-format pair` 默认输出同目录 HEIC + MOV 配对；`--motion-format pvt` 输出 `.pvt` 包。独立照片在两种模式下均输出单张 HEIC。

省略 `-o`/`--output` 时，XDRemux 在首个输入旁新建 `HDR-Look-<id>` 目录。`-r`/`--recursive` 扫描子目录并跳过符号链接、PVT 包和已生成输出。`--dry-run` 输出 JSON 计划而不写文件或调用适配器；`--json` 在标准输出写入批量回执。

## `categorize`

```bash
xdremux categorize photo_dump/ -r -o categorized/ --dry-run --json
xdremux categorize photo_dump/ -r -o categorized/
```

位置参数 `<INPUT>...` 与 `-o`/`--output <DIR>` 为必填项。目录扫描默认不递归，传入 `-r`/`--recursive` 才扫描子目录。`--dry-run` 仅输出规划而不发布文件，`--json` 输出结构化回执。

命令按资源类型与主要拍摄模式复制照片到确定目录，已验证的 Live Photo 静态图与 MOV 视为同一资源。显式符号链接输入会被拒绝，目录扫描跳过符号链接与 PVT 目录。

## `models`

```bash
xdremux models list --models-dir /path/to/models --json
xdremux models verify --models-dir /path/to/models --model-profile standard
xdremux models verify --models-dir /path/to/models --allow-research-models
```

离线查看或校验本地 `models.json` 清单及 `xdremux-infer` ONNX Runtime 可用性，不联网下载任何文件。`verify` 核对所选档位所有模型的 SHA-256，并在未显式传入 `--allow-research-models` 时拒绝标记 `research_only: true` 的模型（包括 `kind: "depth_pro_2"`）。

## 跨平台电影效果中心对焦

```bash
xdremux convert ordinary.mov --apple cinematic --inference-backend portable --focal-length-35mm 35 -o pending.mov
```

便携路径写入含虚拟中心对焦区域的新 MOV。需要显式指定固定的 35 mm 等效焦距。结构验证只覆盖部分未旋转的 AVC 输入，详见[输入限制与独立验证](cinematic.md)。Apple 消费端仍需预处理该文件。

## macOS 电影效果视频

```bash
xdremux convert ordinary.mp4 -o pending.mov --apple cinematic
xdremux convert videos/ -r -o converted/ --apple cinematic -j 2
```

命令从解码视频帧推导待处理的 Cinematic 元数据，并将压缩视频与音频样本原样复制到新的 `.mov` 文件。目标路径须以 `.mov` 结尾且不存在，源文件绝不被替换。

发布前，公开 `CNAssetInfo` 须报告 `needsPreprocessing`、资源状态 `ready` 且 `isPreprocessed == false`，且 MOV 不含已物化的光栅视差轨道。

焦距按以下优先级自动选取：显式 `--focal-length-35mm MM`、ExifTool 读取到的固定 35mm 等效焦距标签、缺失时调用已安装的 GeoCalib 辅助工具。`--aperture F` 默认 `2.8`。两个参数均需配合 `--apple cinematic`。详见[电影效果契约](cinematic.md)。

## 内部 `xdremux-dev` 命令

执行 `cargo build --locked -p xdremux-cli` 会同时构建 `target/debug/xdremux` 与 `target/debug/xdremux-dev`。

### `xdremux-dev inspect`

```bash
xdremux-dev inspect IMG_001.heic
xdremux-dev inspect IMG_001.heic --json
```

报告解析出的源文件事实（资源类型、HDR 模式、Gain Map 字节数、Motion Photo 视频范围与显示时间戳）。

### `xdremux-dev validate`

```bash
xdremux-dev validate output.heic --semantic --json
xdremux-dev validate output.heic --apple-styles --json
xdremux-dev validate output.heic --apple-portrait --json
xdremux-dev validate capture.pvt --json
xdremux-dev validate IMG_001_pq.heic --hdr-profile bt2020-pq --decode-hdr --json
```

验证受支持的 ISO HDR HEIF、双图 JPEG、Apple 人像 HEIF（`--apple-portrait`）、摄影/纹理风格 HEIF（`--apple-styles`）、Live Photo 成员或三成员 PVT 目录。`--inference-backend auto|portable|apple` 选择 macOS 原生框架回读（`evidence_class: "native-framework"`）或纯 Rust 结构验证（`evidence_class: "portable-structural"`）。

### `xdremux-dev reconstruct-styles`

```bash
xdremux-dev reconstruct-styles --input original.HEIC --output-dir reconstructed
```

在保留 SDR 的前提下，根据内嵌 Apple 摄影风格资源重建相对场景 HDR（macOS），支持 `--max-edge` 与 `--display-headroom 2|4|8`。详见[摄影风格 HDR 重建](styles-reconstruction.md)。

### `xdremux-dev live-style-bench`

```bash
xdremux-dev live-style-bench strip native.pvt -o stripped/
xdremux-dev live-style-bench splice --native native.mov --candidate candidate.mov --ablation D -o ablated_d.mov
xdremux-dev live-style-bench inspect movie.mov --json
```

用于实况照片摄影风格自监督配对基准测试与单变量消融实验（`A` Linear Thumbnail、`B` Key 3 GTC、`C` Key 4 + `h` + 匹配缩略图尺度、`D` Person/Skin/Sky 语义蒙版、`E` Texture 元数据、`F` 完整候选叠加），不修改原始主视频压缩数据、音频或 `still-image-time` 轨道。

## 退出码与 JSON

| 退出码 | 含义 |
| --- | --- |
| `0` | 成功、帮助信息或版本输出。 |
| `1` | 运行时转换、验证或输出失败。批量转换部分成功但存在失败项时仍返回 `1`。 |
| `2` | 语法、用法、输入发现或规划错误。 |

`convert`、`hdr-look`、`categorize`、`models`、`xdremux-dev inspect` 与 `xdremux-dev validate` 均支持 `--json`。默认输出人类可读文本；切换终端语言不改变 JSON 结构。

## 产品策略与 Apple 适配器

引擎和运行时负责源重建、Gain Map 布局、元数据路由、相机尾部处理与编解码策略。可通过 `xdremux-dev inspect`、结构化回执和开发检查观测这些决策。

Rust 拥有功能策略、数据模型、元数据组装、验证和发布。`xdremux-apple-adapter` 仅调用 ImageIO、Vision、Core Image、Core ML、VideoToolbox 等必需 Apple API，返回操作结果与观测事实。

解析器或适配器检查通过仅证明所测契约成立；视觉一致性和「照片」交互编辑需要对应环境的独立证据。
