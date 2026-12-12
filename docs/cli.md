# XDRemux CLI 参考

[English](cli.en.md) | 简体中文

XDRemux 的产品入口是 Rust `xdremux` CLI。程序自动识别源类型、ProXDR 或 Motion Photo 转换方式及 HDR 结构。标准转换不需要选择设备代际、格式或编解码器。

完整 Mac 产品交付面向 Apple silicon（`arm64`）和 macOS 27。Rust 核心保留 Linux、Windows、macOS 构建及可移植测试。可移植构建不证明 Styles SPI 或其他 Apple 功能可用。这些功能需要文档规定的 SDK、运行时 API、硬件和原生检查。

Swift 包提供 Apple 适配器，Python 工具用于研究和训练。两者不再定义新的 CLI 产品语义，也不另设产品策略。

## 命令

| 命令 | 输入和结果 |
| --- | --- |
| `convert` | 转换一张支持的 ProXDR 静态照片或 Motion Photo。支持的 Motion Photo 自动转换为 Live Photo。`--apple-cinematic` 则选择普通视频。 |
| `batch` | 接受多个文件或目录，为每个计划项报告结果。 |
| `categorize` | 按资产类型和主要拍摄模式复制到分类目录，不转换媒体。 |
| `inspect` | 报告解析到的源数据，不转换媒体。 |
| `validate` | 检查支持的 ISO HDR HEIF、Apple 人像 HEIF、摄影风格/纹理风格 HEIF、Live Photo 成员或 PVT 目录，不转换媒体。 |
| `models` | 离线查看（`list`）或校验（`verify`）本地可移植 ONNX 模型清单（`models.json`）及 `xdremux-infer` 可用性，不转换也不下载文件。 |
| `dng-styles` | 从受支持的 OPPO DNG 和内嵌 HDR JPEG 推理摄影风格与纹理风格（实验性，macOS）。 |
| `reconstruct-styles` | 保留 SDR，使用内嵌 Apple Styles 数据重建相对场景 HDR（macOS）。 |
| `hdr-look` | 为静态照片和 Apple 实况照片生成 De-LTM 或保留原观感的 HDR。 |

```bash
xdremux --help
xdremux convert --help
```

参数定义见 [CLI 源码](../crates/xdremux-cli/src/lib.rs)。分类和验证分别由 [categorize](../crates/xdremux-cli/src/categorize.rs) 与 [validate](../crates/xdremux-cli/src/validate.rs) 模块实现。

## `dng-styles`

```bash
xdremux dng-styles --input photo.dng --output photo.heic
xdremux dng-styles --input photo.dng --output photo.heic --inference-backend portable --models-dir ./models
```

此实验性命令一次处理一张 OPPO Find X9 Ultra DNG，要求内含全尺寸 Display P3 JPEG 和宽高各为一半的 ISO 增益图。运行需要 Apple 芯片、macOS 27 或更高版本、Apple 适配器、可用的 Metal 和 Vision，以及 `PATH` 中的 LibRaw 工具 `dcraw_emu`。

主图取自内嵌 JPEG。主图与增益图都会重新编码，转换有损。[B-conservative 方案](apple-features.md#dng-摄影风格)在生成摄影风格 V1 的同时，基于 DNG 预览图生成纹理风格数据。可通过 `--inference-backend auto|portable|apple` 选择纹理生成后端（在 macOS 上，`auto` 默认使用 Apple 适配器；传入 `--models-dir`、`--model-profile high-quality` 或 `--allow-research-models` 时自动切换为 `portable`）。`portable` 后端调用 `xdremux-infer` ONNX 推理、纯 Rust 清洁室 CPU 纹理统计与无损 `libheif` 遮罩编码。命令仅在结构校验和原生回读全部通过后写出新 HEIC，已有目标文件不会被覆盖。

## `hdr-look`

```bash
xdremux hdr-look capture.HEIC capture.MOV --live-photo-output pvt --output-dir results
xdremux hdr-look /path/to/folder --recursive --output-dir results
xdremux hdr-look capture.HEIC --no-de-ltm --hdr-upconvert --output-dir native-look
```

`--de-ltm` 和 `--hdr-upconvert` 默认开启。

- **De-LTM** 通过内嵌摄影风格资源恢复静图亮度，保留压缩 SDR 主图，
  以 ISO 21496-1 RGB Gain Map 保存 HDR。实况照片视频使用去风格化色彩、
  203 nit 漫反射白点和 1000 nit 肩部。
- **原始观感** 使用 `--no-de-ltm --hdr-upconvert`，逐字节复制带有效 ISO
  或 Apple HDR Gain Map 的静图。实况视频保留摄影风格色彩及漫反射色调映射，
  逐点按配对静图自身的增益跟随高光：增益以视频的物理场景亮度衡量，
  阳光下漫反射表面保持漫反射，只有静图判定为高光的像素被提亮。

开启 De-LTM 时，两种 HDR 升转换设置的结果相同。关闭两个选项会以用法错误退出，
退出码为 2。De-LTM 和实况照片 HLG 需要 Apple 芯片、macOS 27 或更新版本以及
Apple 适配器。缺少 LinearThumbnail 或必需的 Styles 数据会使该项失败。
原始观感模式需要有效的静图 Gain Map。

实况视频使用 BT.2020 HLG HEVC Main 10，沿用源视频编码尺寸和呈现时间戳，
以帧重排序按片段自身帧率编码。目标码率为源码率的 2.2 倍，范围为 28–60 Mb/s。
输出保留源画幅、显示矩阵、伴随轨和配对标识。`--live-photo-output pair` 默认输出同名 HEIC 和 MOV 文件，
`pvt` 输出 PVT 包。独立静图在两种设置下都输出单个 HEIC。

目录扫描识别 HEIC/HEIF 和对应的 MOV。`--recursive` 递归扫描，跳过符号链接、
PVT 包和已生成的输出。`--max-edge` 限制静图 De-LTM Gain Map 长边，默认值 0
使用编码主图长边的一半。省略 `--output-dir` 时，命令会在首个输入旁新建
`HDR-Look-<id>` 目录。命令保留原件和已有目标。

`--dry-run` 输出 JSON 计划，无需写文件或调用适配器。`--json` 输出批处理回执，
包含成功实况照片的帧数、静图锚点和码率数据。单项失败时批次继续处理。

## `reconstruct-styles`

```bash
xdremux reconstruct-styles --input original.HEIC --output-dir reconstructed
```

重复 `--input` 可以批量处理，已有输出目录不会被替换。`--max-edge` 限制处理及 Gain Map 分辨率，最终 SDR 主图保留原始分辨率和压缩数据。命令返回 JSON；所需内嵌资源或原生能力不可用时明确报错。支持版本、输出文件、验证及限制见[摄影风格 HDR 重建](styles-reconstruction.md)。

`--display-headroom 2`、`4` 或 `8` 可从重建的场景参考生成单独的显示目标。它使用共同的场景参考 8x 主目标，随 headroom 减弱粗尺度空间补偿代理，并用关联的语义权重保护原图色度。同一份编码文件会检查七档 headroom。输出目录为 `.display-<headroom>x.reconstructed`，增加 `display_linear.exr`，`hdr.heic` 承载该显示目标并保留 SDR。不要求采用苹果编辑器坐标体系。

## 终端语言

`--lang en` 选择英文，`--lang zh-CN` 选择简体中文。这个全局选项可以放在子命令前，也可以放在子命令后。

语言按以下优先级选择首个适用值：

1. `--lang`
2. `XDREMUX_LANG`
3. `LC_ALL`
4. `LC_MESSAGES`
5. `LANG`
6. 英文

空环境变量会被忽略。`zh_CN.UTF-8` 等受支持的 `zh` 区域设置选择简体中文，`C` 和 `POSIX` 选择英文。不支持的环境语言回退到英文；显式传入不支持的 `--lang` 值则返回用法错误。

语言选项改变帮助、标签和 CLI 自身的错误上下文，不改变 JSON、命令名、选项名、枚举值、路径或退出码。Clap 参数诊断详情、底层库和原生错误仍可能使用英文。

## `convert`

`--input INPUT` 必填。`--output OUTPUT` 可省略，但默认行为取决于源类型和所选功能。

| 源类型或功能 | 省略 `--output` 时 | 输入保护 |
| --- | --- | --- |
| ProXDR 静态照片，包括摄影风格或人像 | 以输入路径为输出目标。 | 转换成功后，通过原子发布替换输入。 |
| 使用 `--target` 的 ProXDR 静态照片 | 在源文件旁生成新的 `*.xdremux.heic`，冲突时追加序号。 | 不替换源文件。 |
| Motion Photo，默认文件对输出 | 在源文件旁选择新的 HEIC 文件名，并生成同名 MOV。 | 不替换源文件，名称不能与已有文件对成员冲突。 |
| Motion Photo，PVT 输出 | 在源文件旁选择新的 `.pvt` 目录。 | 不替换源文件。 |
| Motion Photo，Google JPEG/HEIC 输出 | 在源文件旁生成新的 `*MP.jpg` 或 `*MP.heic` 单文件。 | 不替换源文件，也不覆盖已有文件。 |
| `--apple-cinematic` | 在源文件旁使用 `SOURCE.xdremux.mov`。 | 不替换源文件；目标已存在时拒绝写入。 |

> [!CAUTION]
> 不指定 `--target` 时，ProXDR 转换省略 `--output` 仍会在成功后替换输入。使用 `--target` 或单独指定 `--output` 可保留原图。

```bash
xdremux convert --input IMG_001.heic --output IMG_001_hdr.heic
xdremux convert --input IMG_001.jpg
```

第二条命令要求输入是支持的 Motion Photo。仅凭扩展名不能判断是否支持。

### 双层 HDR 输出

目标扩展名为 `.jpg` 或 `.jpeg` 时，使用双层 JPEG 容器。基本图像重新编码为 JPEG，并保留源 ICC 配置文件。增强图像保留尺寸和操作元数据，但会量化至 8 位并重新编码，解码采样不保证精确不变。ISO 21496-1 APP2 载体保留操作参数，MPF 索引描述两幅图像。其他扩展名仍输出 HEIF。

```bash
xdremux convert --input IMG_001.heic --output IMG_001_hdr.jpg
```

JPEG 输出要求方向为单位变换，且不能携带显式 BT.2020 配置、OPPO 相机尾部数据或 Apple 编辑资源。请求这些组合时，转换会在发布前失败。对于 ProXDR 静态照片，`batch` 输出 HEIF。

文件若带有标准双层 HEIF 图但没有厂商扩展块，会通过标准图路径读取。这包括较早的 XDRemux HEIF 输出，以及其他生产者生成的 ISO 21496-1 文件。输出 HEIF 时，压缩基础图像、源色调映射载荷与压缩增益图分块保留字节和精度，包括 10 位及 12 位 HEVC 源。重封装要求分块尺寸一致、hvcC 配置一致、压缩色彩声明相容，且保留方向变换顺序。无法保真的布局会被拒绝。请选择与源编码一致的 `--hdr-profile bt2020-pq` 或 `bt2020-hlg`：默认的 `compatible` 布局声明 BT.2020 PQ，并拒绝声明其他编码的源文件。`--oppo-compatible` 需要 ProXDR 源文件。

`--jpeg-registered-metadata` 为双层 JPEG 添加成对的注册 APP8 载体。基本图像声明图像数量以及指向增强图像的两个偏移，增强图像携带源文件中的注册元数据。若源文件未提供增强注册元数据，转换会拒绝。一份华为相机原图使用了不同的第二偏移，规范格式校验会拒绝该值。[注册 JPEG 证据](dual-layer-hdr.md#验证)

```bash
xdremux convert --input IMG_001_hlg.heic --output IMG_001_hlg_remux.heic --hdr-profile bt2020-hlg
```

### 目标预设（`--target`）

只选择输出目标，由 XDRemux 根据已识别的源资源使用现有转换路径：

```bash
xdremux convert --input capture.jpg --target apple
xdremux convert --input capture.jpg --target google
xdremux convert --input capture.heic --target oppo
xdremux batch --input-dir originals/ --output-dir converted/ --target android-standard --resume
```

| 目标 | 当前转换路径 |
| --- | --- |
| `apple` | Motion Photo 输出 Apple HEIC+MOV 文件对；ProXDR 静态照片输出标准 ISO HDR HEIC。 |
| `android-standard`（别名 `standard`、`google`） | 同一个公开 Motion Photo 1.0 目标。三个名字共用规划与输出字节。规范本身不是播放器。此前 Google Photos 播放部分样本的记录缺少验证本次构建所需的设备型号、应用版本和输出标识，因此消费者状态仍为 `unknown`。ProXDR 静态照片输出标准 ISO HDR HEIC。 |
| `samsung` | 公开 Motion Photo。SEF 和第二路自动播放视频留出并写明。HEIC 结果把顶层 `mpvd` 放在文件末尾，使用普通 32 位 size，载荷一直到文件尾。 |
| `oppo` | 公开 JPEG 实况，并沿用源文件中的 `OpCamera`。追踪过的 Photos 17.10.62 和 25.17.35 需要 JPEG，HEIF 输入回退到通用 HEIF 实况。一加和 realme 使用这个目标。 |
| `vivo` | 原样保留包含两段 vivo UUID 的 JPEG 单文件样本，其他 JPEG 可用原视频写成单文件。追踪过的 Albums 10.0.10.42 需要 JPEG，Gallery 3.2.10.4 使用独立 MP4。HEIF 输入回退到通用 HEIF 实况。 |
| `xiaomi` | 写入 `MotionPhotoVersion=1` 的公开 JPEG 实况。已查 Gallery 4.3.1.15-global 的实况读取器需要 JPEG，HEIF 输入回退到通用 HEIF 实况。 |
| `huawei` | 已有的 OpenHarmony 文件：HEIC 静帧加追加的 MP4。`com.openharmony.covertime` 是大端 float32 毫秒，`videoId` 只沿用源文件。HEIC 前缀、视频字节和已有的 `v6` 尾保持不变。其他实况输入经确认后回退到 Android Motion Photo 1.0。鸿蒙相册播放尚未验证。 |
| `honor` | 确认后使用通用 Android 回退方案。荣耀文档说明部分机型可播放本机拍摄和特定方式共享的实况。XDRemux 输出的兼容性尚未验证。 |

`convert` 和 `batch` 会在写入前显示实际实况格式。已查目标相册不支持源主图容器时，回退保留主图容器和视频字节。HEIF 使用通用 HEIF 写入器，JPEG 使用通用 JPEG 写入器。提示会说明目标相册播放是尚未确认，还是已查版本不支持。终端回答 `y`，或传入 `--accept-unverified-target`。通用写入器遇到无法映射的资源会停止。

同时指定 `--motion-target` 和 `--target` 时，显式实况格式优先。例如 `--target oppo --motion-target google-heic` 会按明确指定的 HEIF 格式输出。明确选择 `google-jpeg` 且使用 OPPO、vivo 或小米预设时，符合色彩准入条件的 HEIF 主图可在接受损失提示后转为 8 位 sRGB JPEG。视频字节保留，Gain Map 会丢弃，不支持的 HDR 传输曲线会被拒绝。无法生成显式指定的格式时停止转换。`--live-photo-output` 和 `--oppo-compatible` 在未指定 `--target` 时继续可用。指定平台时，Apple 编辑仍要求 `--target apple`。

### Google Motion Photo 输出（`convert` 和 `batch`）

```bash
xdremux convert --input photo.jpg --motion-target google-jpeg
xdremux convert --input photo.heic --motion-target google-heic --output captureMP.heic
xdremux convert --input apple.heic --motion-video apple.mov --motion-target google-heic --output captureMP.heic --motion-report-json
xdremux convert --input photo.jpg --motion-target google-jpeg --motion-video-compat preserve --motion-report-json
```

`--motion-target` 可选 `apple-pair`、`apple-pvt`、`google-jpeg`、`google-heic`，不能与原有的 `--live-photo-output` 同时使用。两个选项都不指定时，仍然默认输出 Apple 文件对。批处理只有显式指定目标时才改变原有 Apple 输出行为。

Google 目标通过 LibLivePhoto 的 `plan → execute` 写入器输出一个自包含文件。转换保留源 JPEG/HEIC 静态图像编码、视频容器字节和精确呈现时间。输出文件名须以 `MP.jpg`、`MP.jpeg` 或 `MP.heic` 结尾，并与目标类型相符；未指定输出路径时自动生成。不进行隐式转码或丢弃无法映射的资源：静态图像格式不匹配、时间戳无法精确表达、厂商资源无法保留时，发布前直接失败。文件结构通过检查不等于已在特定 Android 相册中通过实机验证。

`--motion-video apple.mov` 显式提供与输入 HEIC 关联的 Apple MOV 文件。程序核验两者的配对标识，再直接封装成 Google HEIC；照片和视频均不重新编码。此选项必须与 `--motion-target google-heic` 一起使用。不会仅凭同名文件自动推断 Apple 配对；原有 Apple 输出和批处理默认行为保持不变。

`--motion-video-compat` 仅接受 `preserve`，也是默认行为。完整视频容器（包括 `ftyp` 品牌）逐字节保留，运行时拒绝任何视频字节或呈现时间改动。该路径不执行视频转码或重封装，因此不能保证不兼容的编码或轨道布局在目标相册中播放。

`--motion-report-json` 将普通成功提示替换为 JSON：列出每项源资源的编号、角色、类型、字节长度、全部保留/重写处置、生成资源、视频品牌操作和严格验证证据。任何遗漏或不可映射资源都会阻止发布。发布前还要核对辅助图像（含 Gain Map、HEIF 图像项）的提取字节、Gain Map 的 XMP 属性、静态图像色彩与展示元数据、视频字节或显式品牌改写以及精确呈现时间。现有 SDR 输出路径不受影响。

### 产品选项

以下选项适用于 `convert` 和 `batch`。

| 选项 | 条件和效果 |
| --- | --- |
| `--live-photo-output pair\|pvt` | 默认为 `pair`。选择 Live Photo 文件对或 PVT 目录，其他资产保留原有格式。 |
| `--hdr-profile compatible\|bt2020-pq\|bt2020-hlg` | 默认为 `compatible`。为 ProXDR 静态照片显式选择 BT.2020 替代图像编码。Motion Photo 项拒绝显式 BT.2020 配置。 |
| `--oppo-compatible` | 为 ProXDR 静态照片请求 OPPO 相册兼容输出。Motion Photo 项拒绝此请求。 |
| `--jpeg-registered-metadata` | 在双层 JPEG 中写入成对的注册 APP8 载体。需要源文件注册元数据及 `.jpg` 或 `.jpeg` 目标。简化视图偏移尚未由独立生产者样本确认。 |
| `--apple-portrait` | 请求含完整 5 路语义蒙版的 Apple 人像资源集。通过 `--inference-backend portable` 同时支持 OPPO 人像 HEIC 与任意 HDR 或纯 SDR 静态照片（纯 SDR 绝不伪造 HDR）。 |
| `--apple-portrait-oppo` | 使用 OPPO 深度和已有有效蒙版，仍需 macOS ImageIO 与 Core Image，人像效果有所减少。 |
| `--apple-styles` | 为含 HDR 增益图的静态照片生成摄影风格与纹理风格（macOS Apple 适配器或跨平台 `--inference-backend portable`；纯 SDR 会被拒绝），并支持 macOS 实况照片。 |
| `--inference-backend auto\|portable\|apple` | 默认为 `auto`。在 macOS 选择 Apple 框架适配器，或在 Linux、Windows 和 macOS 选择无 Apple SPI 的跨平台 `xdremux-infer` 后端。 |
| `--models-dir DIR` | 指定 `--inference-backend portable` 使用的本地 `models.json` 与 ONNX 权重目录（覆盖 `XDREMUX_MODELS_DIR`）。 |
| `--model-profile standard\|high-quality` | 默认为 `standard`。从 `models.json` 选择可商用可移植 ONNX 模型配置。 |
| `--allow-research-models` | 显式允许用户自备的 `research_only: true` 研究用途权重（如 Depth Pro 2），仅供非商业研究使用。 |
| `--focus-point X,Y` | 需要 `--apple-portrait`。传入 `[0, 1]` 归一化正向显示焦点坐标，覆盖自动主体对焦。 |
| `--portrait-aperture F` | 需要 `--apple-portrait`。为单图人像渲染元数据指定 `[1.0, 32.0]` 范围内的模拟光圈值。 |
| `--apple-cinematic` | 在 macOS 27 上为普通视频生成待处理的电影效果元数据，属于实验性功能。 |
| `--focal-length-35mm MM` | 需要 `--apple-cinematic`，覆盖自动记录元数据或 GeoCalib 焦距选择。 |
| `--cinematic-camera-estimate PATH` | 仅用于 `convert`。提供绑定源视频的显式相机观测，优先级低于显式焦距、高于自动选择。 |
| `--aperture F` | 需要 `--apple-cinematic`，默认为 `2.8`，提供假定拍摄光圈。 |

`--oppo-compatible`、`--apple-portrait`、`--apple-portrait-oppo`、`--apple-styles` 和 `--apple-cinematic` 相互排斥。功能失败后不会静默切换模式。发布输出前，必须具备所需源数据和原生能力。

显式 `--hdr-profile` 选项不能与上述兼容性或 Apple 编辑选项组合。BT.2020 配置接受经验证采用 sRGB 或 Display P3 色域、sRGB 传递函数的 SDR 基础图像。导出器检查 ICC 变换及并存的色彩声明。不支持的色彩编码、裁剪几何与非方形像素会在发布前失败。注册矩阵与 LUT 扩展数据会经过校验并保留，但不会应用到重建像素。

BT.2020 配置保留 SDR 压缩资源及其色彩数据。基础图像、Gain Map 和 HDR 派生图像使用相同顺序的旋转与镜像变换。派生图像采用基础图像的编码尺寸，并声明 BT.2020 与 PQ 或 HLG。Gain Map 的压缩色彩属性独立保留。`compatible` 继续选择现有相机或显示兼容布局。

```bash
xdremux convert --input IMG_001.heic --output IMG_001_pq.heic --hdr-profile bt2020-pq
xdremux convert --input IMG_001.heic --output IMG_001_hlg.heic --hdr-profile bt2020-hlg
```

转换会保留源文件为派生 HDR 图像声明的 HDR 元数据。只有当源文件把这些载体关联到派生 `tmap` 项时，导出器才读取 `mdcv`、`clli` 和注册 `it35`。描述其他图像的载体按不适用报告，不会复制。发布文件只声明实际保留的载体。转换会在发布前从最终字节重新读回这些载体。两类载体同时声明的静态值必须一致。不一致会使转换失败。数值只做复制，不重新生成。缺失值保持缺失。

动态载荷接受语法检查，并保留原始字节。动态显示映射不属于此导出器的处理范围。JPEG APP8 载荷编解码器不提供双 JFIF 写入器。

### PVT 目录输出

```bash
xdremux convert --input IMG_001.heic --output capture.pvt --live-photo-output pvt
xdremux validate capture.pvt --json
xdremux validate output.heic --semantic --json
xdremux validate IMG_001_pq.heic --hdr-profile bt2020-pq --decode-hdr --json
```

示例要求输入是支持的 Motion Photo。`capture.pvt` 包含 `capture.heic`、`capture.mov` 和 `metadata.plist`。plist 中 `PFVideoComplementMetadataVersionKey` 的值为字符串 `"1"`。

封装保留已生成文件对的字节、标识和封面时间，不再次编码照片或重封装 MOV。此前的转换仍可能添加配对元数据，或按需要重新编码照片。厂商资源遗漏继续报告，因此 PVT 不等于无损转换。

显式包目标必须以 `.pvt` 结尾。已有文件、目录和符号链接均保留并拒绝覆盖。受支持的 macOS、Linux 文件系统通过一次原子排他目录重命名发布；不支持的平台或文件系统直接失败，不回退到覆盖式重命名。

发布失败可能保留完整暂存包，并报告恢复路径。这不构成断电持久性保证。将 ZIP 改名为 `.pvt` 会被拒绝。

PVT 选项只影响 Motion Photo 项。混合批次中的静态照片保持原有 HDR 输出，不会把 HEIF 伪装写入显式 `.pvt` 目标。批处理 JSON 将包目录列为一个输出。

复用要求来源记录和请求容器匹配。已有文件对或来源无关的有效包不能满足 PVT 请求。`convert`、`batch` 和 `categorize` 不把已有 PVT 或包内成员视为输入资产。

目录扫描跳过 PVT 目录。输出和检查点写入拒绝包内目标，也拒绝通过路径别名写入。

包生成和验证不证明 Photos 导入或动态墙纸可用，详见 [Live Photo 集成](liblivephoto-integration.md)。

### OPPO 相册输出

```bash
xdremux convert --input IMG_001.heic --output IMG_001_oppo.heic --oppo-compatible
```

engine 根据源数据和输出目标选择增益图编码、元数据关系和平台操作。Motion Photo 转换遇到 `--oppo-compatible` 会失败。混合批次逐项报告这些 Motion Photo 失败。

### Apple 人像

```bash
xdremux convert --input portrait.heic --output portrait_apple.heic --apple-portrait-oppo
xdremux batch --input-dir portraits/ --output-dir converted/ --apple-portrait-oppo --jobs 2
```

OPPO 模式将源深度转换为视差，保留焦点元数据、光圈、Rust 生成的 REND 和 ISO 增益图。存在有效 OPPO 人物、头发蒙版时才附加，空白或不可用蒙版保持缺失。

此模式不生成皮肤、牙齿或眼镜蒙版，不发送 Vision 请求。与完整模式相比，人物和头发边缘可能不够准确，语义光效及相关编辑可能受限。

此模式仍需 macOS 上公开的 ImageIO 和 Core Image API，不能在 Linux 或 Windows 上写入人像资源。Photos 编辑行为取决于消费端和系统版本。

`--apple-portrait` 为受支持的 ProXDR 静态照片请求含 Vision 语义的完整资源集。缺少必需的 OPPO 深度或源数据时，在发布前失败。

### Motion Photo 的 Apple 风格

```bash
xdremux convert --input motion.jpg --apple-styles --motion-target apple-pvt --output motion.pvt
```

使用 `apple-pair` 可输出 HEIC 和 MOV 文件对。实况风格需要封面包含 ISO HDR Gain Map，并使用 macOS Apple 适配器。批处理和 Android 输出会拒绝 Motion Photo 风格。时间戳、HDR 和纹理处理范围见 [Apple 编辑功能](apple-features.md#从-motion-photo-生成实况照片)。

## `batch`

```bash
xdremux batch --input-dir photo_dump/ --recursive --output-dir converted/
xdremux batch --input-dir photo_dump/ --output-dir android/ --target google --resume --json
xdremux batch --input-dir photo_dump/ --output-dir google/ --motion-target google-jpeg --resume --json
xdremux batch --input photo.heic --output-dir google/ --motion-target google-heic --motion-video-compat preserve --resume
```

至少提供一个 `--input` 或 `--input-dir`，两者都可以重复。目录默认不递归，使用 `--recursive` 才进入子目录。扫描忽略符号链接、隐藏项、PVT 目录及已生成的 `.xdremux` 输出。

普通目录扫描选择 HEIC、HEIF、JPG、JPEG 候选文件。`--apple-cinematic` 改为选择 MOV、MP4、M4V、AVI、MKV 候选。发现候选文件不代表文件能够解码。

| 选项 | 默认值和行为 |
| --- | --- |
| `--input FILE` | 添加一个显式文件，可重复。 |
| `--input-dir DIR` | 添加一个目录，可重复。 |
| `--recursive` | 默认关闭，启用后进入输入子目录。 |
| `--output-dir DIR` | 省略时，在源文件旁生成带 `.xdremux` 后缀的输出。 |
| `--target apple\|android-standard\|google\|samsung\|oppo\|vivo\|xiaomi\|huawei\|honor` | 选择平台/厂商预设。混合 Android Motion Photo 批处理会按每张主图的实际 JPEG 或 HEIC 编码选择输出。 |
| `--motion-target apple-pair\|apple-pvt\|google-jpeg\|google-heic` | 选择 Motion Photo 目标，默认 Apple 文件对。Google 输出单个 `*.xdremuxMP.jpg` 或 `*.xdremuxMP.heic`，不转码静态照片。 |
| `--motion-video-compat preserve` | 仅 Google 目标。可省略；`preserve` 是唯一模式且为默认值，不改写品牌或转码。 |
| `--jobs N` | 必须为正整数。默认使用可用并行度，上限为 `4`，无法获取时使用 `1`。 |
| `--checkpoint FILE` | 指定检查点基础路径，v4 日志追加 `.motion-photo.v4`，旧 `.motion-photo` 文件只读。 |
| `--resume` | 来源及输出身份匹配时复用已完成的 Apple 或 Google Motion Photo，再重试剩余项。 |
| `--skip-existing` | 复用已有 Motion Photo 输出前执行相同的来源校验。 |
| `--categorize` | 直接把转换结果发布到分类目录。 |
| `--json` | 输出一份结构化回执，替代终端文本。 |

[产品选项](#产品选项)同样适用。`--resume` 和 `--skip-existing` 须指定 `--output-dir` 或 `--checkpoint` 之一。未显式指定检查点时，日志位于输出目录中的 `.xdremux-motion-photo-checkpoint.jsonl.v4`。

Motion Photo v4 日志记录来源 SHA-256、目标路线、容器、编辑意图和全部输出成员的摘要。日志路径不能与输入或输出互为别名，同一日志只允许一个写入者。发布前先记录已验证的暂存成员。恢复时可以为完全匹配的已发布结果补记提交，或者用已验证的暂存文件补齐尚未提交的实况资源对。发现冲突时保留已有文件。旧普通 Apple 文件对、PVT 和 Google 日志沿用原有来源校验，普通实况记录无法满足风格请求。

macOS 上的 `convert` 和 `batch` 都支持用 `--apple-styles` 为 Apple 文件对和 PVT 生成实况风格。批处理可以在同一目录保留普通版本和风格版本。若已有经过验证的输出但日志提交失败，回执记录 `published_unrecorded` 和实测的 `published_outputs`。再次使用 `--resume` 时会核对准备记录。`--apple-cinematic` 拒绝 `--resume`、`--skip-existing`、`--checkpoint` 和 `--categorize`。

Google 目标逐项拒绝 ProXDR 静态照片、JPEG/HEIC 格式不匹配及无法保留厂商资源的输入。当前不支持 `google-avif`，目录扫描也不收集 AVIF。批处理不会根据同名文件推断 Apple HEIC+MOV 配对；须用 `convert --motion-video` 明确提供文件对。

规划在写入前保留源路径和输出路径。Apple 文件对还保留 MOV 路径；Google 单文件只保留自身路径。目录重新扫描时忽略已生成的 `*.xdremuxMP.jpg` 和 `*.xdremuxMP.heic`。其他写入者在规划后创建相同目标时，发布拒绝覆盖。各项分别报告成功或失败；后续失败不使此前成功输出失效。

新转换的 Apple Live Photo 在 JSON 中报告 `omitted_resource_count`；Google 输出通过无损资源校验后报告 `0`。终端文本报告非零遗漏数。复用不产生新的转换报告，因此该字段为 `null`，不会假定为零。Google 回执使用 `kind: "motion-photo"`，只列一个输出路径。

可移植测试不能证明原生相册兼容性；宣称 Google Photos、OPPO 相册或三星相册支持前，按 [Android 实机验证矩阵](validation/android-motion-gallery-matrix.md)测试。

## `categorize`

```bash
xdremux categorize --input photo_dump/ --output-dir categorized/ --dry-run --json
```

JSON 预览包含 `plan_id`。正式复制时对相同的输入和目标传入 `--require-plan ID`，来源、布局或计划变化时会在复制前报错。

`--input PATH` 至少提供一次，可以重复。`--output-dir DIR` 必填。输入目录递归扫描，`--dry-run` 只报告计划，不发布文件，`--json` 输出结构化回执。

命令按资产类型和主要拍摄模式复制文件。通过验证的 Live Photo 照片与 MOV 作为同一资产处理。显式符号链接输入会被拒绝，目录扫描跳过符号链接和 PVT 目录。

## `inspect`

```bash
xdremux inspect IMG_001.heic
xdremux inspect IMG_001.heic --json
```

位置参数 `INPUT` 必填，`--json` 选择结构化输出。可用信息包括资产类型、HDR 模式、增益图数据、Motion Photo 视频范围和显示时间戳。

检查结果不改变转换策略，也不保证源文件可以转换。

## `validate`

```bash
xdremux validate output.heic
xdremux validate output.mov --json
xdremux validate capture.pvt --json
```

位置参数 `INPUT` 必填。普通验证识别支持的 ISO HDR HEIF、双层 JPEG、Live Photo 任一成员或包含三个成员的 PVT 目录，检查对应的媒体、配对和时间约定。

双层 JPEG 验证检查两幅完整图像、指向两幅真实图像边界的 MPF 索引、基本图像的 ISO 声明，以及增强图像的 ISO 参数。报告给出两幅图像的几何、参数组数量和声明的档位。

`--semantic` 额外检查最终 HEIF 中的数值色调映射元数据和替代图像色彩编码声明，并拒绝矛盾的元数据与图像通道数。`--hdr-profile bt2020-pq` 或 `bt2020-hlg` 还检查所选色彩编码、源色彩信息、编码尺寸、方向属性顺序，以及存在的受支持 HDR 元数据载荷。`--hdr-profile` 适用于独立 HEIF 文件。

对双层 JPEG 使用 `--semantic` 会解码两幅图像并报告相对线性 BT.2020 重建范围。`--hdr-profile` 与 `--decode-hdr` 仅适用于独立 HEIF 文件。

`--decode-hdr` 需要 `--hdr-profile`。它从最终文件解码基础图像与 Gain Map，保留分量精度，不降低至八位。解码器保留编码坐标。重建先对 Gain Map 反伽马，再做共位双线性插值，在声明的应用色域中处理增益与偏移量，最后转换至线性 BT.2020。JSON 报告实际解码精度及相对 RGB 的最小值和最大值，并保留色域转换产生的负分量。

`valid: true` 表示所选检查通过。可选 HDR 元数据缺失时会如实报告。只有使用 `--decode-hdr` 才检查像素重建。相对线性重建不能证明绝对显示亮度、动态色调映射、与另一源文件的 SDR 等价性或设备识别。PQ 和 HLG 传递函数参考值的测试与显示适配分开进行。

PVT 验证还检查 XML plist 的字符串版本及无歧义的普通成员文件。成员缺失、嵌套、符号链接、重复或损坏时拒绝验证，且不改变文件。这是结构验证，不是 Photos 导入验证。

`validate STYLES_OUTPUT --apple-styles` 检查摄影风格与纹理风格元数据。使用 `--inference-backend apple`（或在安装适配器的 macOS 上使用 `auto`）时，要求完成 macOS 27 原生 ImageIO 与纹理回读（`evidence_class: "native-framework"`）；使用 `--inference-backend portable`（或在 Linux/Windows 上）时，执行纯 Rust 结构验证（`evidence_class: "portable-structural"`）。普通 HDR 文件不能通过这项功能检查。

`validate PORTRAIT_OUTPUT --apple-portrait` 验证 HDR 或纯 SDR 输出中的 Apple 人像视差、Focus XMP 与全部 5 路语义蒙版（全平台执行 `portable-structural`，启用 Apple 后端时额外执行 macOS ImageIO 回读）。

## `models`

```bash
xdremux models list --models-dir /path/to/models --json
xdremux models verify --models-dir /path/to/models --model-profile standard
xdremux models verify --models-dir /path/to/models --allow-research-models
```

离线检查或校验本地 `models.json` 清单以及 `xdremux-infer` 的 ONNX Runtime 可用性，不下载任何文件。`verify` 会逐项校验配置中所有模型的 SHA-256 摘要，并默认拒绝标记为 `research_only: true`（包含 `kind: "depth_pro_2"`）的模型条目，除非显式传入 `--allow-research-models`。

## macOS 电影效果视频

```bash
xdremux convert --input ordinary.mp4 --output pending.mov --apple-cinematic
xdremux batch --input-dir videos/ --output-dir converted/ --apple-cinematic --jobs 2
```

命令根据解码后的视频帧生成新元数据，把压缩的视频和音频样本复制到新 MOV。目标必须使用 `.mov` 扩展名且尚不存在，源文件不会被替换。

发布前，公共 `CNAssetInfo` 必须报告 `needsPreprocessing`、资源状态 `ready` 及 `isPreprocessed == false`。MOV 不含已生成的栅格视差轨道。待处理状态是转换验收目标，不证明 Photos 编辑或渲染质量。

适配器需要 macOS 27、使用 macOS 27 SDK 构建的程序、对应私有框架方法及受支持的推理和跟踪资源。SDK、系统、方法或资源缺失时失败。

将待处理 MOV 导入 Photos，并启用电影效果以进行原生处理。实验性流程不保证所有已识别的待处理资产都能完成处理。在 macOS 27.0.1 上，独立 1080p H.264 样本完成处理和渲染；640×360 H.264 样本达到待处理状态后，被 Apple 预处理以不受支持为由拒绝。

命令保留压缩媒体，不缩放或转码。候选视频能否解码由 AVFoundation 判断。批处理结果使用 `cinematic` 类型，并预留不冲突的 MOV 名称。

两个入口都自动选择焦距：显式 `--focal-length-35mm MM` 优先，然后是 ExifTool 读取的固定 35mm 等效焦距，字段缺失或未知时调用已安装的 GeoCalib helper。只有物理焦距还不够，不再默认代入 24 mm。依赖缺失、元数据冲突或模型观测被拒绝时，在发布输出前失败。`--aperture F` 仍是独立假设，默认为 2.8。显式传入任一参数都需要 `--apple-cinematic`。支持的标签、限制和原生验证见 [Cinematic 元数据封装约定](cinematic.md)。


`convert --cinematic-camera-estimate camera.json` 保留为高于自动选择的显式观测输入，显式 `--focal-length-35mm` 优先。正常使用不需要 JSON 参数，`batch` 会逐个解析输入。[GeoCalib 模型适配器](../model_adapters/geocalib/README.md) 需要一次性本地安装，目前支持固定视角 SDR 视频。准入和焦距选择由 Rust 持有。它不能恢复拍摄光圈、对焦距离或未知 EIS 裁切；模型不确定度较低也不等于物理精度已验证。

## 退出码与 JSON

| 退出码 | 含义 |
| --- | --- |
| `0` | 成功、帮助或版本输出。 |
| `1` | 运行时转换、验证或输出失败。部分项目成功的批次仍可能返回 `1`。 |
| `2` | 语法、用法、输入发现或规划错误。 |

`inspect`、`batch`、`categorize` 和 `validate` 支持 `--json`，`convert` 不支持。默认输出终端文本，语言选项不改变结构化模式。

## 产品策略与 Apple 适配器

engine 和 runtime 根据输入选择源图重建、增益图布局、元数据关系、相机尾部数据处理和编解码器。通过 `inspect`、结构化结果和开发检查观察这些决策。

Rust 负责功能策略、数据模型、元数据组装、验证和发布。`xdremux-apple-adapter` 调用 ImageIO、Vision、Core Image、Core ML、VideoToolbox 及其他必需 Apple API，返回操作结果和观察到的事实。

解析器或适配器检查成功，只能证明该检查实际覆盖的约定。视觉等价和 Photos 交互编辑仍需相应环境中的独立证据。
