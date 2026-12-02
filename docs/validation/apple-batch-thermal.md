# Apple 照片的持续批处理

[English](apple-batch-thermal.en.md) | 简体中文

移动端验收目标为连续处理 20 分钟，热状态维持低于 `serious`，每张通过验证的照片至少降低 25% 能耗，稳态吞吐至少达到参考版。先通过精确输出门槛。每张照片继续使用当前的源图推理和原生验证，并在同系统、同设备上与参考版逐字节核对完整成品。

## 减少同一张照片的重复计算

Portrait 把 Vision 产生并验证过的 L8 文件直接交给 Core Image。Rust 读取人物蒙版以检查前景，其余蒙版由 Core Image 按原有尺寸、方向和采样方式渲染。

Styles 对每张照片推理出完整的 Texture 蒙版。同一张照片内，尺寸和像素完全相同的蒙版共用一次通过回读的 ImageIO 编码。Rust 核验各角色的原始蒙版，并分别发布应有的资源和人像实例引用。解码、几何、推理与最终原生回读仍以当次照片为准。

普通照片批处理规划分配输出路径时省去对每份源文件的全量预读。格式选择、分类或从检查点恢复需要检查源文件时，仍按原有路径读取。

通过 `performance.yml` 的配对模式在同一台 Mac 上对照两个发布构建，记录墙钟时间、用户态与内核态 CPU 时间之和、原生操作计数与峰值 RSS。Texture 记录角色数和实际编码数。Portrait 记录 Vision 字节、Rust 读取和复制的字节。CPU 时间受硬件和调度影响，GPU 与神经网络引擎的计算需要独立追踪。计算量降低百倍的目标需要同时取得 CPU 和加速器证据。

## 逐张准入

```bash
xdremux batch --input-dir ./photos --output-dir ./portrait \
  --apple-portrait --thermal-aware --json
```

macOS 上的可选批处理模式在开始下一张前读取 `ProcessInfo.thermalState` 和低电量模式。获准的照片执行完整转换和原子发布。停止准入时会保留已经完成的成品。整个批次共用一个轻量监测会话，每张照片各用原有转换会话。

| 信号 | 准入规则 |
| --- | --- |
| Nominal | 上一张结束即可开工。 |
| Fair 或低电量模式 | 空闲至少上一张实际处理时间再开工。 |
| Serious | 暂停新任务，采样连续处于 Nominal 十秒后恢复。 |
| Critical | 停止本批次的准入。 |

获准的转换会继续到完成。等待期间，macOS 调用方至少每秒查询一次。等待超过 120 秒时，批处理报告还未开始的项目。空闲和恢复时间是实机实验的起始参数。手机宿主可用前台通知驱动 Rust 策略，并在后台任务到期时停止准入。[Apple 电源和热状态通知](https://developer.apple.com/documentation/xcode/responding-to-power-notifications)

## iPhone 实机测量

1. 先建立后端等价性。当前的完整产物依赖 macOS 适配器及其 Vision、CMImaging 接口。手机宿主需要进程内调用、等价的原生能力、独立回读以及同样的成品验证。Rust 调度策略可以独立为 iOS ARM64 构建。App Store 分发要求使用公开 API。[App Review Guidelines §2.5.1](https://developer.apple.com/app-store/review/guidelines/#software-requirements)
2. 对照使用同一台 iPhone、同一系统版本、同一有序照片列表，并控制起始热状态、电量区间、环境温度、手机壳、亮度和无线开关。电池测量断开充电。每轮交换先后顺序，再回到起始热状态。
3. 标记每张照片的准入、推理、编码、验证和发布。记录热状态变更、CPU 时间、内存，以及能拿到的 GPU 与神经网络引擎活动。在断开充电时使用无线或机内记录。对 Power Profiler 的每小时电池消耗比例按整轮时间积分，包含空闲时间。应用的功耗影响曲线用于定位子系统。[Apple Power Profiler](https://developer.apple.com/documentation/xcode/measuring-your-app-s-power-use-with-power-profiler)
4. 用通过验证的照片数除以包含暂停的总耗时。记录最后十分钟的吞吐、从准入到发布的 p95 延迟、内存峰值、各热状态的停留时间和每张能耗。p95 的目标是不超过参考版。先完成前台对照。若后续支持用户主动发起后继续后台运行，还要验证任务到期、可恢复发布，以及对应设备是否允许后台 GPU。[Apple 长任务文档](https://developer.apple.com/documentation/backgroundtasks/performing-long-running-tasks-on-ios-and-ipados)

macOS 原生对照覆盖测试照片的成品等价性。持续热状态和能耗以手机实机记录为准。
