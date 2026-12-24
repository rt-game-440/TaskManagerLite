# TaskManagerLite 项目规则

- 本文件只写长期适用的规则，不收录功能介绍、命令清单或验收记录。
- 领域命名以根目录的 [GLOSSARY.md](GLOSSARY.md) 为准。按[领域文档约定](docs/agents/domain.md)将架构决策记入 [docs/adr/](docs/adr/)，与已有决策冲突时说明原因。
- `tml-core` 不依赖界面，不返回显示文案。状态、类型和来源用枚举表示，错误用结构化类型保留原因和系统错误码。
- 核心类型的显示文案统一在 `crates/app/src/texts.rs` 映射。界面文案以中文原文为键，Slint 用 `@tr`，Rust 用 `i18n::tr` 或 `i18n::trf`，同步更新英文译文。
- 优先复用已有采样数据，额外采集按需启停，耗时操作放到后台线程。
- 日志和测试钩子保持中文。日志不记录进程名、路径、命令行或网络地址等敏感信息，含真实网络地址的截图不入库。
- 优先在 VMware 虚拟机中运行测试，避免干扰宿主机上的其他工作。
- 测试需写入设置或注册表时，使用临时目录或测试键。只修改测试创建的进程和服务，结束后恢复现场。
- 按 [Issue 约定](docs/agents/issue-tracker.md)用 `gh` 管理 `rt-game-440/TaskManagerLite` 的议题，分诊使用[约定的五个标签](docs/agents/triage-labels.md)。
- 发布前先更新 `Cargo.toml` 的工作区版本，提交并推送到 main，再运行 `pwsh scripts/release.ps1` 在本地测试、打包、打 `v<版本>` 标签并发布。远程 CI 与 Release 工作流已停用，合并前在本地跑测试。winget 清单只生成和校验，不提交。
