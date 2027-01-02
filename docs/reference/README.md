# 参考资料索引

本目录保存有长期使用价值、但不构成仓库设计或工程规则的资料。发生冲突时，服从
代码、`docs/standards/` 与 `docs/design/`。

- [示例目录](../../examples/README.md)：可独立运行的 Peri 工程配置示例，含最小 MetaHarness 与 Parallel Search MCP。
- [领域术语](glossary.md) · [Sandbox 镜像部署](sandbox-image.md)
- Agent 分析器研究方法：[分析约定](agent-defect-analyzer/analysis.md)、[注意力漂移](agent-defect-analyzer/focus-drift.md)、[任务评审](agent-defect-analyzer/task-evaluation.md)。

- [mcp-ecosystem.md](mcp-ecosystem.md)：MCP 生态背景与外部互通参考。
- [wasm-host-ecosystem.md](wasm-host-ecosystem.md)：历史研究（WASM 宿主已随 #613 退役），涵盖协调、鉴权、实时同步、对象存储、模型网关与队列；候选方案不构成已批准设计。
- [artifact-remote-storage.md](artifact-remote-storage.md)：artifact 上传的远程存储配置与对接契约（使用者视角）。
- [Mini 与 Sandbox 原生发行](mini-native.md) · [安装与接入 NSH](../../deploy/peri-mini-native/README.md) · [NSH 客户端](https://github.com/KonghaYao/peri-nsh)
- [swarm-mini.md](swarm-mini.md)：单用户本机运行、PGX 与双库隔离，使用前核对能力和信任边界。
- [swarm-agent-integration.md](swarm-agent-integration.md)：外部 Agent 接入 Peri Swarm 的单一入口（连接与门禁、会话、SSE、用量、MCP 声明、宿主丢失后的状态与恢复、关联字段、多会话观察、部署差异与未验证项）；可运行 TypeScript 示例见 [swarm-mini-ops](../../examples/swarm-mini-ops/README.md)。
- [langfuse-data-integrity.md](langfuse-data-integrity.md)：Langfuse 数据检查手册。
- [openai-responses.md](openai-responses.md)：Responses API key、ChatGPT 计划登录、账户身份绑定与 profile 配置。
- [tui-manual-verification.md](tui-manual-verification.md)：可重复执行的 TUI 手工验证清单。
- [i386-static-build.md](i386-static-build.md)：cargo-zigbuild 32 位 x86 Linux 静态构建与容器验证。
- [loongarch64-build.md](loongarch64-build.md)：cargo-zigbuild 64 位 LoongArch Linux 静态构建与模拟器验证。
- [dev-build-cache.md](dev-build-cache.md) 介绍如何按改动运行 Clippy 和 nextest、复用增量编译缓存和选用 sccache。
- [oxidizer-fetch-upstream-research.md](oxidizer-fetch-upstream-research.md)：历史研究（`peri-wasm` 已随 #613 退役）；Oxidizer `fetch` 的 HTTP 抽象与 Wasm 适配约束，以及 Peri 请求边界评估。
- [time-platform-research.md](time-platform-research.md)：时间库的 Emscripten 支持范围与计时器行为；权威目标见[时间能力边界](../design/28-time-runtime.md)。
- [deepseek-harness-ui-gui-research.md](deepseek-harness-ui-gui-research.md)：DeepSeek Harness（`dsh`）Web/Desktop 客户端分层、Slots、Remote 契约与插件模型研究；候选启示不构成已批准设计。
- [pi-roam-research.md](pi-roam-research.md)：Pi Roam 架构、三宿主插件 facet、things 权限与 UI 数据流研究及与 Peri 的边界对照；Alpha 现状与候选方向。
- [swarm-mini-gui-plugin-boundary.md](swarm-mini-gui-plugin-boundary.md)：基于源码核对 `peri-swarm` Mini 的调度、协议、存储与插件现状，分析 GUI/插件分离边界、能力缺口与风险。
- [peri-gui-plugin-architecture-research.md](peri-gui-plugin-architecture-research.md)：综合三份专题研究，提出以 Mini 为后端时 GUI/BFF、UI 扩展与插件体系的候选分层、契约缺口、阶段验证与开放问题；非批准设计。

参考资料不记录某次执行的勾选状态、临时日志或 active issue 进度。

- [功能目录](feature-catalog.md)：稳定 ID 与分级登记；评级提案/未决项以 [登记标准](../standards/features.md) 为准，不复制运行时控制权威。
- [功能验收映射](../verification/feature-acceptance.md)：基线代码定位、历史证据和本轮缺口；不将登记视为通过。
- [#446 文档处置清单](../verification/authority-inventory-446.md)：静态盘点与实际处置记录。
