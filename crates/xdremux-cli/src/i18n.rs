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
        "xdremux" => "转换、整理并重塑 ProXDR、Motion Photo 与摄影风格资源的 HDR 观感。",
        "xdremux-dev" => "XDRemux 内部开发、验证与研究诊断工具。",
        "convert" => "转换一个或多个支持的输入文件或目录。",
        "hdr-look" => "为静态照片和实况照片生成 De-LTM 或保留原观感的 HDR。",
        "categorize" => "分类照片资源并发布到确定的目录中。",
        "models" => "查看或校验本地跨平台便携式 ONNX 模型清单与运行环境。",
        "list" => "列出本地模型目录中的模型角色、许可证与文件状态。",
        "verify" => "校验 models.json、SHA-256 哈希、研究用途门禁与 ONNX Runtime 状态。",
        "inspect" => "检查一个输入文件，不进行转换。",
        "validate" => "验证一个标准输出，不进行转换。",
        "reconstruct-styles" => "使用内嵌摄影风格资源重建相对场景 HDR（macOS）。",
        "live-style-bench" => "剥离、拼接或检查实况照片摄影风格资源，用于配对基准与消融实验。",
        "strip" => "从原生实况照片中剥离摄影风格、纹理与蒙版资源并输出到隔离目录。",
        "splice" => "从候选 MOV 中拼接单类资源（A–F）到原生参考 MOV 中。",
        _ => "",
    }
}

fn description(command: &str, id: &str) -> Option<&'static str> {
    Some(match (command, id) {
        (_, "help") => "显示帮助信息",
        (_, "version") => "显示版本信息",
        (_, "lang") => "终端显示语言（en 或 zh-CN）；JSON 始终保持不变。",
        ("convert", "inputs") => "输入文件或目录，可指定多个路径。",
        ("convert", "output") => "输出文件（单文件输入）或输出目录；省略时写入源文件旁且不覆盖原文件。",
        ("convert", "in_place") => "原地替换 ProXDR/ISO 静态照片输入（仅支持静态照片）。",
        ("convert", "recursive") => "递归扫描输入目录；不跟随符号链接。",
        ("convert", "target") => {
            "目标平台或厂商预设（默认 apple）：apple、android-standard（别名 standard 和 google）、samsung、oppo、vivo、xiaomi、huawei、honor。"
        }
        ("convert", "motion_format") => {
            "显式指定实况照片封装或容器：pair、pvt、jpeg 或 heic。"
        }
        ("convert", "apple") => {
            "Apple 编辑功能（逗号分隔：portrait、portrait-oppo、styles、cinematic）。"
        }
        ("convert", "apply_style") => {
            "可选 Mode B：主动向实况视频应用指定的 Apple 摄影风格预设（重编码主视频并附带可逆 Key 1 与 StyleDeltaMap）。"
        }
        ("convert", "style_tone") => "可选 Mode B 实况摄影风格明暗偏置，范围 [-1.0, 1.0]（默认 0.0）。",
        ("convert", "style_color") => "可选 Mode B 实况摄影风格色彩偏置，范围 [-1.0, 1.0]（默认 0.0）。",
        ("convert", "style_intensity") => "可选 Mode B 实况摄影风格强度，范围 [0.0, 1.0]（默认 1.0）。",
        ("convert", "focal_length_35mm") => "覆盖 Cinematic 已记录或自动估计的 35mm 等效焦距。",
        ("convert", "aperture") => "为 Cinematic 渲染元数据假定拍摄光圈。",
        ("convert", "jobs") => "最大并行转换数，必须大于零。",
        ("convert", "resume") => "从输出目录中的持久化检查点恢复已完成的实况照片，并重试其余项目。",
        ("convert", "categorize") => "按资源类型和主要拍摄模式归档转换后的资源。",
        ("convert", "yes") => {
            "在非交互运行中确认未经真机验证的目标警告；不能启用尚不存在的编码器。"
        }
        ("convert", "json") => "输出一个稳定的 JSON 回执，而不是终端进度信息。",
        ("hdr-look", "inputs") => "HEIC/HEIF 照片、实况照片 MOV 或目录，可指定多个路径。",
        ("hdr-look", "output") => "输出目录。省略时在首个输入旁新建 HDR-Look 目录。",
        ("hdr-look", "recursive") => "扫描子目录，跳过符号链接、PVT 包和已生成的输出。",
        ("hdr-look", "de_ltm") => "使用原始摄影风格数据移除局部色调映射（默认）。",
        ("hdr-look", "no_de_ltm") => "保留源照片的局部色调映射。",
        ("hdr-look", "hdr_upconvert") => "启用 HDR 升转换（默认）。关闭 De-LTM 时原样复制带有效 Gain Map 的静态照片。",
        ("hdr-look", "no_hdr_upconvert") => "关闭 HDR 升转换。De-LTM 必须保持开启。",
        ("hdr-look", "motion_format") => "实况照片输出为 HEIC/MOV 配对（默认）或 PVT 包。",
        ("hdr-look", "dry_run") => "只列出计划，不写入文件，也不调用原生适配器。",
        ("hdr-look", "json") => "将结果写到标准输出，不保存报告或清单文件。",
        ("categorize", "inputs") => "输入图像或目录，可指定多个路径。",
        ("categorize", "output") => "按资源类型和拍摄模式分类的输出根目录。",
        ("categorize", "recursive") => "递归扫描输入目录；不跟随符号链接。",
        ("categorize", "dry_run") => "仅规划并报告分类结果，不发布文件。",
        ("categorize", "json") => "输出一个稳定的 JSON 回执，而不是终端进度信息。",
        ("inspect", "input") => "输入 ProXDR HEIC 或支持的 Motion Photo。",
        ("inspect", "movie") => "要检查的实况照片 MOV 路径。",
        ("inspect", "json") => "输出稳定的机器可读检查 schema。",
        ("strip", "input") => "原生实况照片路径（.pvt 目录、含伴随 .mov 的 .heic 或 .mov）。",
        ("strip", "output") => "输出剥离后干净输入对的目标目录。",
        ("splice", "native") => "原生参考实况照片 MOV 路径。",
        ("splice", "candidate") => "XDRemux 生成的候选实况照片 MOV 路径。",
        ("splice", "ablation") => "单变量消融项：A/linear-thumbnail、B/key3、C/exposure、D/mattes、E/texture、F/full。",
        ("splice", "output") => "拼接后消融 MOV 的输出路径（不能已存在）。",
        ("validate", "input") => {
            "ISO HDR HEIC/HEIF、Apple Live Photo 文件对中的一个资源，或 PVT 目录。"
        }
        ("validate", "semantic") => "同时检查 Gain Map 数值元数据与 HDR 输出色彩属性。",
        ("validate", "hdr_profile") => "验证指定的 BT.2020 双层 HDR 配置、方向、色彩及可选元数据。",
        ("validate", "decode_hdr") => {
            "从最终文件解码并重建相对线性 BT.2020 像素；须指定 HDR 配置。"
        }
        ("validate", "apple_portrait") => {
            "验证 Apple Portrait 的视差图、Focus XMP 与 5 张语义遮罩（支持 HDR 与纯 SDR）。"
        }
        ("validate", "apple_styles") => {
            "还须验证生成的 Photographic Styles 和 Texture 数据。"
        }
        ("validate", "json") => "输出一个稳定的机器可读验证文档。",
        ("reconstruct-styles", "inputs") => "原始摄影风格 HEIC/HEIF 照片，可重复指定。",
        ("reconstruct-styles", "output_dir") => "研究输出目录，保留 HDR HEIC、EXR 和验证报告。",
        ("reconstruct-styles", "max_edge") => "处理与 Gain Map 长边；0 使用原始像素。",
        ("reconstruct-styles", "display_headroom") => "生成指定亮度余量的显示目标：2、4 或 8。",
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
        (_, "json") => "输出一个稳定的 JSON 回执，而不是终端进度信息。",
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
            resolve(&args(&["convert", "--", "--lang=zh-CN"]), env),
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
            assert!(
                !about(command.get_name()).is_empty(),
                "missing about translation for {}",
                command.get_name()
            );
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

        let mut dev_command = crate::DevCli::command();
        dev_command.build();
        check(&dev_command);
    }
}
