# 仓库自动化

[English](README.en.md) | 简体中文

本目录的脚本用于构建、测量或验证 Rust 产品，不定义转换策略。示例命令从仓库根目录运行。

## 选择脚本目录

| 目录 | 职责 |
| --- | --- |
| `ci/` | CI 编排，以及绑定具体提交的完成回执。 |
| `validation/` | 可移植 Rust 契约、真实样本检查和 CLI 验收测试。 |
| `apple/` | 在要求的平台上执行 Apple 框架和真机验收。 |
| `diagnostics/` | 只读媒体检查与比较。 |
| `performance/` | 测量与预算检查，基线位于 `../benchmarks/`。 |
| `distribution/` | 固定原生依赖构建、macOS `arm64` / Linux `x86_64` / Windows `x86_64` 打包、动态库审计、归档、隔离运行检查与发布校验。 |

按任务选择适用命令：

```bash
cargo run --offline --locked --manifest-path scripts/ci/rust/Cargo.toml -- --help
cargo run --offline --locked --manifest-path scripts/ci/rust/Cargo.toml -- cli-smoke
python3 -m unittest tests.validation.test_repository_layout -v
```

## 理解产品包检查

`rust-cli-core.yml` 工作流测试可移植 Rust 核心，并构建 macOS（`xcode-27`、`arm64`、macOS 27 部署目标）、Linux（`x86_64`）与 Windows（`x86_64`）可迁移压缩包。`release.yml` 复用相同脚本生成已验证的 Draft Release。

打包时检查每个内置 Mach-O、ELF 或 PE 文件的架构与动态链接闭环，再在检出目录之外、仅含系统路径的隔离环境中执行真实转换。特定功能的原生检查仍须分别完成。

## 工具与所属实现放在一起

研究训练与导出工具放在所属研究目录，例如 [`research/oppo_styles/tools/`](../research/oppo_styles/tools/)。

Python 回归测试放在 [`tests/`](../tests/README.md)，真实媒体放在 [`fixtures/`](../fixtures/README.md)，小型合成向量放在 `tests/fixtures/`。生成报告保存到已忽略的 `artifacts/` 目录。

[验证指南](../docs/quality/evals.md)列出可复用检查。[测试政策](../docs/quality/testing.md)规定检查结果能够证明的范围。
