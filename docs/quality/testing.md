# 测试政策

[English](testing.en.md) | 简体中文

验证证据必须覆盖实际修改的行为，才能认为修改完成。根据下列层级选择检查。命令见[测试指南](../../tests/README.md)，回执操作见[验证操作指南](../validation/README.md)。

## 让证据与结论对应

| 证据 | 命令或来源 | 能证明的范围 |
| --- | --- | --- |
| 单元与契约测试 | `cargo test --workspace --locked` | Rust 产品、解析器、格式、Apple 功能策略和事务行为。 |
| 仓库规则检查 | `python3 -m unittest discover -s tests -t . -v` | 跨文件规则、Python 行为、文档和架构契约。 |
| 真实媒体测试 | `fixtures/` 与 `xdremux-ci motion-fixtures` | 版本化或提供的媒体上的行为。 |
| 原生框架测试 | macOS 验证任务 | 测试实际调用的 ImageIO、PhotoKit 或其他 Apple 框架行为。 |
| 真机测试 | 记录或手动执行的设备验证 | 被测相册、Photos 版本、显示器和设备上的行为。 |
| 完成回执 | `xdremux-ci gate`（`scripts/ci/rust/`） | 声明的检查在指定提交上通过。 |

源码检查只能证明静态契约，不能证明转换行为。解析器检查通过不能证明设备行为或相册渲染正确。

## 选择最小且完整的检查集

完整产品门禁面向 arm64/macOS 27，包含 App、适配器、解包运行、源文件保全、HDR、Styles 和性能检查。Linux、Windows 和 macOS 继续运行 Rust 核心测试。Intel 产品包不在支持的分发范围内。

原生环境不可用、操作失败或设备行为未经测试时，仍须列为缺口。平台范围的规定不能使这些检查自动通过。

| 修改类型 | 最低验证要求 |
| --- | --- |
| 仅文档 | 文档规则和链接检查。 |
| CLI 解析器或消息 | 受影响的解析和输出行为测试。 |
| HDR 或容器 | 单元测试，以及真实转换或等价功能样本。 |
| Motion Photo | 解析器、写入器测试，以及适用的真实样本检查。 |
| Apple 功能 | 结构测试，以及适用的原生框架或真机检查。 |
| App 行为 | App 构建，以及受影响的模型或 UI 测试。 |
| 验证框架 | 完成门禁自测，以及一次实际门禁运行。 |

可行时，添加能够在原源码缺陷上失败的回归断言。检查集应当尽量小，但必须覆盖修改的行为。

### CI 执行职责

[`ci.yml`](../../.github/workflows/ci.yml) 负责必需的 `exact-head` 检查，通过零依赖的 Rust CI 工具 [`xdremux-ci`](../../scripts/ci/rust/Cargo.toml) 执行产品验证。可移植静态检查、规则回归、CLI 冒烟、组件一致性、Motion Photo 样张、ProXDR 样张以及 3 路分片工作区测试在 `ubuntu-latest` 上并行执行（[可移植检查计划](../../scripts/ci/portable-checks-plan.json)与 `portable-tests-shard-{1,2,3}-plan.json`）；仅不可替代的最小 macOS Apple 框架检查与性能预算运行在单个 `xcode-27` 节点上（[Apple 原生计划](../../scripts/ci/apple-native-plan.json)）。`ubuntu-latest` 上的 `exact-head` 汇总任务要求所有预期上游任务成功，并执行 `xdremux-ci gate merge-verify`（由独立 `completion_receipt` 二进制交叉核验）将各分片回执绑定到同一次检出的提交。本地 macOS 单机验收仍可通过 `xdremux-ci local-accept` 运行合并后的[产品计划](../../scripts/ci/product-plan.json)。

所有计划都核对检出的 SHA，并生成新的回执。改动选择器失败时，必需检查也会失败。Actions 日志逐项显示开始时间，任务摘要列出每项耗时、失败退出码或超时。单项失败后仍会执行其他独立检查。

| 除 Markdown 外的改动 | 必需检查 |
| --- | --- |
| 无 | 在 Linux 上执行[文档和链接检查](../../scripts/ci/documentation-plan.json)。 |
| 仅涉及 PVT 探针、其 Python 测试或启动记录 | 在 Linux 上执行[PVT 回归检查](../../scripts/ci/pvt-plan.json)，覆盖 Rust 和 Python 启动状态观测、模拟器记录回放、文档与 CI 规则。 |
| PR 上仅涉及可移植产品代码（不涉及 macOS/Apple 适配器、Styles、Texture、Portrait、方向、CI 或依赖输入） | 在 Linux 上并行执行[可移植检查](../../scripts/ci/portable-checks-plan.json)和 3 路分片工作区测试；PR 跳过 `apple-native`，但推送到 `main` 和手动触发始终运行。 |
| 涉及 macOS/Apple 路径、Cargo/Swift 清单、CI 配置、推送到 `main` 或手动触发 | 在 Linux 上并行执行可移植检查与 3 路分片测试，同时在 `xcode-27` 上执行[Apple 原生检查](../../scripts/ci/apple-native-plan.json)，由 `exact-head` 汇总验证。 |

[Rust 改动选择器](../../scripts/ci/rust/src/select_checks.rs) 读取以 NUL 分隔的 Git diff，涵盖移动和删除涉及的路径。[路径规则](../../scripts/ci/check-selection.tsv) 按各自的输入选择原生研究任务。修改共享 CI 配置时，验证工作流规则与 `xdremux-ci` Rust 单元测试。在 GitHub Actions 中，**Research evidence** 可通过 `job` 选择单个研究任务，**Rust CLI portability** 可通过 `target` 选择平台或 macOS 打包。两者的手动选项均默认为 `all`。

`rust-proxdr-real-fixtures.yml` 负责样张哈希、检查和代表性真实转换。Linux 和 Windows 单元测试由可移植性工作流负责，样张 job 不再重复执行。跨平台 Rust 测试和迁移目录后的安装包检查仍归入 `rust-cli-core.yml`，并由精确键封印的原生 HEVC 依赖前缀缓存加速（`xdremux-ci native-cache seal` / `verify`，不使用模糊 `restore-keys`）。PR 只涉及 `Sources/`、`Package.swift` 或 Apple 脚本时，可移植性工作流跳过可移植矩阵。混合改动、推送到 main 以及手动全量运行仍覆盖所有平台。

兼容的工作流按平台、主机 ABI、工具链、清单、构建配置和原生依赖提供方共享 Cargo 依赖缓存。CI 的调试任务使用 2 级优化（`debug = 0`），保留溢出检查和调试断言。发布配置不变。各任务按检出的提交构建工作区并生成新的验证证据。

`performance.yml` 保留自动执行的产品耗时、RSS、helper 启动次数预算及原生 release RGB8 检查。独立 codec、VideoToolbox 测量通过手动重放执行。PR 还在同一 runner 上对照准确的 PR base 比较 Styles 和 Portrait。Portrait 必须逐字节一致。Styles 接受完全相同的实测完整文件哈希集合（每个版本的 profile 输出也必须属于其计时样本集合），否则要求 Styles 等价键完全一致：非 Exif item 字节逐字节相同，Exif item 容器总字节数不变且所有可达 IFD 标签值相同（忽略未被引用的空隙字节与物理 IFD 指针偏移），MakerNote Tag 84 二进制 plist 的类型化语义值一致（忽略 bplist 键序列化顺序）。HEVC 瓦片、蒙版像素、其它 MakerNote 字段与物理 Exif 容器大小绝不放宽。样本集合一致证明跨版本存在逐字节相同的对应输出，不代表未来每次渲染均确定。手动重放支持指定比较基准及原始字节严格一致模式。这些比较补充未变更的性能预算检查，不能证明真机「照片」行为。

### 保留性能参考值

[macOS 27 预算](../../benchmarks/macos27-arm64-product-baseline.json)保留原始测量值。`apple-styles` 用例允许历史中位数和 p95 耗时的两倍，用于容纳 Linear Thumbnail 缩小前的全分辨率 HDR 重建。

RSS 和辅助进程启动次数的限制保持不变。其他工作负载使用公共耗时容差。[测量指南](evals.md)说明当前报告要求及性能结论的边界。

## 保留样本并限制媒体上传

`fixtures/` 包含版本化的真实 Motion Photo 文件。文件的准确字节属于测试契约，`fixtures/SHA256SUMS` 记录文件身份。严格 Rust CI 检查使用这些文件验证 JPEG 和 HEIC/HEIF 布局。

部分旧 ProXDR、Apple 功能和只可真机验证的样本可以保持私有或留在仓库之外。不要将所有真实样本都描述为私有样本。

原生检查可以在运行器中生成媒体和像素缓冲区。Actions 自动上传必须仅包含明确命名的诊断报告、哈希和日志。不得上传原片、转换后的人像、渲染对比图或像素字典。

测试必须保留媒体生成、原生回读和失败断言。限制上传内容时，不得跳过这些检查。需要真机验证时，在本地生成 Photos 导入文件。

## 报告设备验证边界

Photos 编辑、OPPO 相册显示或其他设备 UI 的结论，必须有对应环境的证据。环境不可用时，只报告实际测试的行为。不得将未经测试的设备行为标记为通过。

## 保持文档与代码一致

命令名、选项、默认值、输出安全规则和支持范围都属于产品契约。代码改变契约时，同一修改必须更新中英文文档。写作遵循[技术写作规范](../style-guide.md)。

## 单独说明研究证据

可复用的 [`research.yml`](../../.github/workflows/research.yml) 工作流包含可移植研究测试、原生载体回读和固定版本的 Photographic Styles 影调扫描。它还包含临时的系统 HEIF HDR 测量和 PVT 接受探针。

各任务使用准确的 PR 或 `main` SHA，并采用只读权限。手动重放不接受替代源码或密钥。原生影调和系统 HEIF 任务使用 `xcode-27`，测量产物保留一天。

研究结果不代替 `exact-head` 产品门禁，也不能证明 Photos 编辑、滑块响应、保存重开或相册接受情况。

### 解释 PVT 探针结果

修改 `scripts/apple/pvt_native_import/` 或 `crates/xdremux-cli/examples/pvt_boot_status.rs` 时自动运行模拟器。只改回放测试或启动记录时仅在 Linux 上验证。其他改动需要原生证据时，可运行 `gh workflow run research.yml --ref <branch> -f job=pvt-native-import`，并核对报告中的源码 SHA。回放通过后，模拟器和真机接受情况仍待验证。

就绪控制与产品探针使用同一份干净检出。CI 要求已安装的 iOS 27.0 运行时和 iPhone 11 机型。配对缺失或不兼容时，控制在创建模拟器前停止。直接运行且不提供两个固定选项时，仍从运行时和机型清单中选择。

创建模拟器前，任务检查所选运行时是否支持选定的 iPhone 类型，同时检查机型的运行时版本范围，并独立复核支持列表。

产品探针最多运行一次。只有控制模拟器检查通过，且任务已确认删除该模拟器后，才启动产品探针。控制通过 `--required-runtime` 和 `--required-device-type` 传入准确的配对。产品探针依据最新清单检查该配对，不另选替代项。构建和准备完成后，创建模拟器前再次检查同一配对。配对改变或不兼容时停止创建。

控制流程只提交一次应用清单查询，截止时间为 120 秒。超时后仍视为就绪受阻，并在清理前收集绑定本次模拟器的有界宿主诊断。这些诊断不能证明服务已就绪或 Photos 已接受导入。

产品探针最多进行三次启动清单查询，每次截止时间为 120 秒。只有取得真实清单回复后，才允许安装一次 reader。安装命令后的注册查询与本次模拟器的 App/Data 容器读回均采用 120 秒查询截止时间。reader 最多安装一次；只有核验安装字节一致且两个容器均属于本次模拟器，才可继续原生验证。超时不能作为导入成功的依据。

文件 promise 使用 `PHLivePhoto` 声明可读取的包交换类型，不假定文件系统的内容类型别名就是 Photos 的读取类型。分享前，独立 provider 必须通过该原生 reader 加载准确的整个目录，并取得正数尺寸和不变的成员哈希。UIKit 接收该原生解码结果，输入回执绑定其对象类和完整不透明包来源。回执把原生解码、后续系统保存回调与独立相册回读分开；仅解码通过不代表已接受导入。同时保留文件系统与 provider 的事实、消费者类型、原生解码和成员哈希。仅标注 Live Photo 对象类型或从解包资源组装对象，都不能替代整个包的解码、系统保存及独立回读。

所有系统分享面板都使用触发分享的按钮及其边界作为弹出层的来源视图和来源矩形。图片可用性对照与两种整包路径使用同一个呈现入口，覆盖普通宽度窗口。

UI 测试失败时，探针在删除本次模拟器前，收集其中 reader 的有界原生日志。诊断查询失败时保留原测试失败原因，并继续清理。

产品回执必须标明同一源码 SHA、运行时和机型。控制检查通过不能证明 PVT 已被接受。接受结论需要整个包的身份校验和独立 PhotoKit 回读。

控制和产品的启动监视器要求进程零退出，并报告本次持有设备的 `Finished` 终态记录。迁移失败、已启动快捷返回或未知输出都会阻止应用清单查询或安装。这项检查不替代应用清单查询、Photos Save 或独立 PhotoKit 回读。

阶段观察记录源码和会话，并在各自标明的进程时钟内保存单调时间。阶段未开始或超时时，接受情况仍为未观察。

清理命令的结果，与独立观察到资源已经不存在，是两类不同事实。后续观察到资源消失，不会改变原回执的失败或不确定状态。控制包装层将整体接受状态写入 `status`，将原生事实写入 `product_observations`。清理失败不会抹去已验证的接受观察。

每个本次持有的模拟器只执行一次关闭命令，截止时间为 180 秒；随后执行一次限时 60 秒的删除命令，以及限时 20 秒的独立缺席查询。客体服务退出使用独立时间窗口；即使后续删除确认资源不存在，先前超时仍视为失败。

可移植事件测试和历史重放只验证探针的报告行为。要声明修改后的原生运行程序可用，必须使用本次创建的模拟器实际执行。Photos 接受结论仍需要完整保存和独立回读流程。参见 [Motion Photo 验证步骤](../../.agents/skills/xdremux-verify/features/motion-photo.md)。

实验命令和纳入产品的条件放在对应代码附近，不为每个假设新建工作流。产品方向回读在 `ci.yml` 中运行，与 Rust 产品测试使用同一 SHA。ImageIO 读取合成方向 HEIF，并检查预期几何信息。
