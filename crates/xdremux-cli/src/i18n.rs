//! CLI presentation only. Never pass a Language into product/runtime/format crates.
use clap::Command;
use std::ffi::{OsStr, OsString};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Language {
    #[default]
    En,
    ZhCn,
}

impl Language {
    pub(crate) fn parse(raw: &str) -> Result<Self, String> {
        let normalized = raw.trim().to_ascii_lowercase().replace('_', "-");
        let base = normalized.split(['.', '@']).next().unwrap_or("");
        match base {
            "c" | "posix" | "en" => Ok(Self::En),
            "zh" => Ok(Self::ZhCn),
            value if value.starts_with("en-") => Ok(Self::En),
            value if value.starts_with("zh-") => Ok(Self::ZhCn),
            _ => Err("supported languages: en, zh-CN".to_owned()),
        }
    }
    pub(crate) fn text(self, en: &'static str, zh: &'static str) -> &'static str {
        match self {
            Self::En => en,
            Self::ZhCn => zh,
        }
    }
    pub(crate) fn disposition(self, value: &str) -> &str {
        match (self, value) {
            (Self::ZhCn, "copied") => "已复制",
            (Self::ZhCn, "duplicate") => "重复",
            (Self::ZhCn, "dry-run") => "预演",
            (Self::ZhCn, "failed") => "失败",
            (Self::ZhCn, "converted") => "已转换",
            (Self::ZhCn, "skipped-existing") => "已跳过现有文件",
            _ => value,
        }
    }
}

/// Preselect help/error language without consuming or rewriting arguments.
/// Clap remains authoritative for syntax, conflicts, and unsupported values.
/// Arguments following `--` and non-Unicode file names stay opaque.
pub(crate) fn resolve(
    args: &[OsString],
    mut environment: impl FnMut(&str) -> Option<OsString>,
) -> Language {
    let mut explicit = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == OsStr::new("--") {
            break;
        }
        if arg == OsStr::new("--lang") {
            explicit = iter.next().and_then(|value| value.to_str());
        } else if let Some(value) = arg.to_str().and_then(|arg| arg.strip_prefix("--lang=")) {
            explicit = Some(value);
        }
    }
    if let Some(raw) = explicit {
        return Language::parse(raw).unwrap_or_default();
    }
    for name in ["XDREMUX_LANG", "LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Some(raw) = environment(name) {
            if raw.is_empty() {
                continue;
            }
            return raw
                .to_str()
                .and_then(|value| Language::parse(value).ok())
                .unwrap_or_default();
        }
    }
    Language::En
}

/// Translate descriptions before clap renders usage, never by replacing output
/// substrings (which could change a user's file name, an enum, or JSON).
pub(crate) fn command(mut command: Command, language: Language) -> Command {
    if language == Language::En {
        return command;
    }
    command.build();
    localize(&mut command);
    command
}

fn about(name: &str) -> &'static str {
    match name {
        "xdremux" => "使用统一的 Rust runtime 转换和检查 ProXDR 与 Motion Photo 资源。",
        "inspect" => "检查一个输入文件，不进行转换。",
        "convert" => "使用统一的 Rust engine/runtime 转换一个支持的输入文件。",
        "batch" => "以确定的顺序批量转换支持的资源。",
        "categorize" => "分类照片资源并发布到确定的目录中。",
        "validate" => "验证一个标准输出，不进行转换。",
        "models" => "查看或校验本地跨平台便携式 ONNX 模型清单与运行环境。",
        "list" => "列出本地模型目录中的模型角色、许可证与文件状态。",
        "verify" => "校验 models.json、SHA-256 哈希、研究用途门禁与 ONNX Runtime 状态。",
        "hdr-look" => "为静态照片和实况照片生成 De-LTM 或保留原观感的 HDR。",
        "reconstruct-styles" => "使用内嵌摄影风格资源重建相对场景 HDR（macOS）。",
        "dng-styles" => "从 DNG 和内嵌 HDR JPEG 推理 B-conservative 摄影风格与纹理风格（macOS）。",
        _ => "",
    }
}

fn description(command: &str, id: &str) -> Option<&'static str> {
    Some(match (command, id) {
        (_, "help") => "显示帮助信息",
        ("hdr-look", "inputs") => "HEIC/HEIF 照片、实况照片 MOV 或目录，可指定多个路径。",
        ("hdr-look", "output_dir") => "输出目录。省略时在首个输入旁新建 HDR-Look 目录。",
        ("hdr-look", "recursive") => "扫描子目录，跳过符号链接、PVT 包和已生成的输出。",
        ("hdr-look", "de_ltm") => "使用原始摄影风格数据移除局部色调映射（默认）。",
        ("hdr-look", "no_de_ltm") => "保留源照片的局部色调映射。",
        ("hdr-look", "hdr_upconvert") => "启用 HDR 升转换（默认）。关闭 De-LTM 时原样复制带有效 Gain Map 的静态照片。",
        ("hdr-look", "no_hdr_upconvert") => "关闭 HDR 升转换。De-LTM 必须保持开启。",
        ("hdr-look", "live_photo_output") => "实况照片输出为 HEIC/MOV 配对（默认）或 PVT 包。",
        ("hdr-look", "max_edge") => "限制 De-LTM Gain Map 长边。0 使用主图长边的一半。",
        ("hdr-look", "dry_run") => "只列出计划，不写入文件，也不调用原生适配器。",
        ("hdr-look", "json") => "将结果写到标准输出，不保存报告或清单文件。",
        ("reconstruct-styles", "inputs") => "原始摄影风格 HEIC/HEIF 照片，可重复指定。",
        ("reconstruct-styles", "output_dir") => "研究输出目录，保留 HDR HEIC、EXR 和验证报告。",
        ("reconstruct-styles", "max_edge") => "处理与 Gain Map 长边；0 使用原始像素。",
        ("reconstruct-styles", "display_headroom") => "生成指定亮度余量的显示目标：2、4 或 8。",
        ("dng-styles", "input") => "内含全尺寸 Display P3 JPEG 和 ISO 增益图的 OPPO Find X9 Ultra DNG。",
        ("dng-styles", "output") => "新的 HEIC 文件，已有文件不会被覆盖。",
        (_, "version") => "显示版本信息",
        (_, "lang") => "终端显示语言（en 或 zh-CN）；JSON 始终保持不变。",
        ("convert", "input") => "输入 ProXDR、Motion Photo，或搭配 --apple-cinematic 的普通视频。",
        ("inspect", "input") => "输入 ProXDR HEIC 或支持的 Motion Photo。",
        ("validate", "input") => {
            "ISO HDR HEIC/HEIF、Apple Live Photo 文件对中的一个资源，或 PVT 目录。"
        }
        ("categorize", "inputs") => "输入图像或目录；可重复指定多个路径，目录会递归查找。",
        (_, "inputs") => "输入文件；可重复指定多个文件。",
        (_, "input_dirs") => {
            "查找图像输入；搭配 --apple-cinematic 时查找视频。可重复指定多个目录。"
        }
        ("inspect", "json") => "输出稳定的机器可读检查 schema。",
        ("validate", "json") => "输出一个稳定的机器可读验证文档。",
        ("validate", "semantic") => "同时检查 Gain Map 数值元数据与 HDR 输出色彩属性。",
        ("validate", "hdr_profile") => "验证指定的 BT.2020 双层 HDR 配置、方向、色彩及可选元数据。",
        ("validate", "decode_hdr") => {
            "从最终文件解码并重建相对线性 BT.2020 像素；须指定 HDR 配置。"
        }
        (_, "hdr_profile") => "显式选择 ProXDR 静态照片的 HDR 配置；compatible 保留默认布局。",
        (_, "json") => "输出一个稳定的 JSON 回执，而不是终端进度信息。",
        (_, "oppo_compatible") => "转换 ProXDR 静态照片时保留 OPPO 相册兼容性。",
        (_, "jpeg_registered_metadata") => {
            "在双层 JPEG 中写入注册 APP8 声明；简化视图偏移尚未经独立样本确认。"
        }
        (_, "live_photo_output") => {
            "实况照片封装：pair（默认文件对）或 pvt 目录包；其他资源保持原格式。"
        }
        ("convert", "motion_target") => {
            "实况照片输出目标：Apple 文件对、PVT 或 Google JPEG/HEIC 单文件；Google 路径不隐式转码。"
        }
        ("convert", "target") | ("batch", "target") => {
            "目标：apple、android-standard（别名 standard 和 google，同一规划）、samsung、oppo、vivo、xiaomi、huawei、honor。厂商目标会写出文件；私有字段只沿用源文件里已有的内容。"
        }
        ("batch", "motion_target") => {
            "批量实况照片输出目标：Google JPEG/HEIC 单文件；未指定时保留 Apple 文件对或 PVT 输出。"
        }
        ("convert", "motion_video") => "与输入 HEIC 配对的 Apple Live Photo MOV 文件；仅适用于 google-heic。",
        ("convert", "motion_video_compat") => "Google 视频容器策略：仅支持原样保留，不转码。",
        ("batch", "motion_video_compat") => "批量 Google 视频容器策略：仅支持原样保留，不转码。",
        ("convert", "motion_report_json") => "向标准输出写入完整的 Google Motion Photo 资源处置和验证 JSON 报告。",
        ("convert", "accept_unverified_target") | ("batch", "accept_unverified_target") => {
            "在非交互运行中接受「目标相册版本可能不支持，且未经真机验证」的警告。不能启用尚不存在的编码器。"
        }
        ("validate", "apple_portrait") => {
            "验证 Apple Portrait 的视差图、Focus XMP 与 5 张语义遮罩（支持 HDR 与纯 SDR）。"
        }
        (_, "apple_portrait") => "生成或保留完整的 Apple Portrait 编辑资源（跨平台）。",
        (_, "apple_portrait_oppo") => {
            "使用 OPPO 景深及已有遮罩，不使用 Vision；人像效果受限（macOS）。"
        }
        ("validate", "apple_styles") => {
            "还须验证生成的 Photographic Styles 和 Texture 数据。"
        }
        (_, "apple_styles") => "生成 Photographic Styles 和 Texture Styles（HDR 静态图跨平台，Live Photo 需 macOS 27）。",
        (_, "inference_backend") => {
            "推理/验证后端：auto（默认）、portable（跨平台 ONNX/纯 Rust）或 apple（macOS 原生框架）。"
        }
        (_, "models_dir") => "包含 models.json 与 ONNX 权重文件的本地模型目录。",
        (_, "model_profile") => "便携式 ONNX 模型档位：standard（默认）或 high-quality。",
        (_, "allow_research_models") => {
            "显式允许用户自备的仅供研究用途模型权重（如 Depth Pro 2）。"
        }
        (_, "focus_point") => "便携式人像转换的显式归一化对焦点 X,Y（范围 [0,1]）。",
        (_, "portrait_aperture") => "便携式人像转换的模拟光圈 f 值（范围 1.0..=32.0）。",
        (_, "apple_cinematic") => "为普通视频推导待处理的 Cinematic 编辑元数据（macOS 27）。",
        (_, "cinematic_camera_estimate") => "使用绑定源视频的固定视角相机估计；显式焦距优先。",
        (_, "focal_length_35mm") => "覆盖 Cinematic 已记录或自动估计的 35mm 等效焦距。",
        (_, "aperture") => "为 Cinematic 渲染元数据假定拍摄光圈。",
        ("convert", "output") => "输出 HEIC、MOV 或 Google Motion Photo 文件；Cinematic 默认生成新的 .xdremux.mov 文件。",
        (_, "output") => "输出 HEIC 或 MOV；Cinematic 默认生成新的 .xdremux.mov 文件。",
        (_, "recursive") => "递归查找输入目录；不跟随符号链接。",
        ("categorize", "output_dir") => "按资源类型和拍摄模式分类的根目录。",
        ("categorize", "require_plan") => "只在来源、文件指纹和目的地仍与此预览标识匹配时复制。",
        (_, "output_dir") => "输出目录；省略时写入源文件旁，使用 .xdremux 后缀。",
        (_, "skip_existing") => "仅在持久化来源记录匹配时复用已完成的 Live Photo 文件对。",
        (_, "resume") => "从持久化检查点恢复已完成的 Live Photo，并重试其余项目。",
        (_, "checkpoint") => "Motion Photo 检查点基础路径，v4 日志文件名追加 .motion-photo.v4。",
        (_, "categorize") => "按资源类型和主要拍摄模式归档转换后的资源。",
        (_, "jobs") => "最大并行转换数，必须大于零。",
        (_, "dry_run") => "仅规划并报告分类结果，不发布文件。",
        _ => return None,
    })
}

fn localize(command: &mut Command) {
    let name = command.get_name().to_owned();
    let arguments = command
        .get_arguments()
        .map(|arg| (arg.get_id().clone(), arg.is_positional()))
        .collect::<Vec<_>>();
    let mut localized = command.clone().about(about(&name)).long_about(about(&name))
        .subcommand_help_heading("命令")
        .help_template("{before-help}{name} {version}\n{about-with-newline}\n用法： {usage}\n\n{all-args}{after-help}");
    for (id, positional) in arguments {
        if let Some(text) = description(&name, id.as_str()) {
            localized = localized.mut_arg(id, |arg| {
                arg.help(text).long_help(text).help_heading(if positional {
                    "参数"
                } else {
                    "选项"
                })
            });
        }
    }
    for child in localized.get_subcommands_mut() {
        localize(child);
    }
    *command = localized;
}

// Both literals live at the call site, preserving Rust format! capture hygiene.
macro_rules! message {
    ($language:expr, $en:literal, $zh:literal $(, $arg:expr)* $(,)?) => {
        match $language {
            $crate::i18n::Language::En => format!($en $(, $arg)*),
            $crate::i18n::Language::ZhCn => format!($zh $(, $arg)*),
        }
    };
}
pub(crate) use message;

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    #[test]
    fn normalizes_supported_locales() {
        for raw in [
            "zh",
            "zh-CN",
            "zh_CN.UTF-8",
            "zh-Hans-CN",
            "zh_TW",
            "ZH_cn@Hans",
        ] {
            assert_eq!(Language::parse(raw), Ok(Language::ZhCn));
        }
        for raw in ["en", "en_US.UTF-8", "C", "C.UTF-8", "POSIX"] {
            assert_eq!(Language::parse(raw), Ok(Language::En));
        }
        assert!(Language::parse("fr").is_err());
        assert!(Language::parse("").is_err());
    }
    #[test]
    fn precedence_and_empty_values_are_deterministic() {
        let args = |values: &[&str]| values.iter().map(OsString::from).collect::<Vec<_>>();
        let env = |name: &str| match name {
            "XDREMUX_LANG" => Some("en".into()),
            _ => Some("zh_CN.UTF-8".into()),
        };
        assert_eq!(
            resolve(&args(&["convert", "--lang=zh-CN"]), env),
            Language::ZhCn
        );
        assert_eq!(resolve(&[], env), Language::En);
        assert_eq!(
            resolve(&args(&["inspect", "--", "--lang=zh-CN"]), env),
            Language::En
        );
        let keys = ["XDREMUX_LANG", "LC_ALL", "LC_MESSAGES", "LANG"];
        for (index, expected_key) in keys.iter().enumerate() {
            let selected = resolve(&[], |key| {
                let position = keys.iter().position(|candidate| *candidate == key).unwrap();
                Some(
                    if position < index {
                        ""
                    } else if key == *expected_key {
                        "zh_CN.UTF-8"
                    } else {
                        "en"
                    }
                    .into(),
                )
            });
            assert_eq!(selected, Language::ZhCn);
        }
        assert_eq!(resolve(&[], |_| None), Language::En);
        assert_eq!(resolve(&[], |_| Some("unsupported".into())), Language::En);
    }
    #[test]
    fn every_public_description_has_a_translation() {
        fn check(command: &Command) {
            assert!(!about(command.get_name()).is_empty());
            for arg in command.get_arguments() {
                assert!(
                    description(command.get_name(), arg.get_id().as_str()).is_some(),
                    "{}: {}",
                    command.get_name(),
                    arg.get_id()
                );
            }
            for child in command.get_subcommands() {
                check(child);
            }
        }
        let mut command = crate::Cli::command();
        command.build();
        check(&command);
    }
}
