# 参考资料索引

本目录保存有长期使用价值、但不构成仓库设计或工程规则的资料。发生冲突时，服从
代码、`docs/standards/` 与 `docs/design/`。

- [示例目录](../../examples/README.md)：可独立运行的 Peri 工程配置示例，含最小 MetaHarness 与 Parallel Search MCP。
- [领域术语](glossary.md) · [Sandbox 镜像部署](sandbox-image.md)
- Agent 分析器研究方法：[分析约定](agent-defect-analyzer/analysis.md)、[注意力漂移](agent-defect-analyzer/focus-drift.md)、[任务评审](agent-defect-analyzer/task-evaluation.md)。

- [mcp-ecosystem.md](mcp-ecosystem.md)：MCP 生态背景与外部互通参考。
- [wasm-host-ecosystem.md](wasm-host-ecosystem.md)：历史研究（WASM 宿主已随 #613 退役），涵盖协调、鉴权、实时同步、对象存储、模型网关与队列；候选方案不构成已批准设计。
- [artifact-remote-storage.md](artifact-remote-storage.md)：artifact 上传的远程存储配置与对接契约（使用者视角）。
- [swarm-mini.md](swarm-mini.md)：单用户本机运行、PGX 与双库隔离，使用前核对能力和信任边界。
- [peri-swarm.openapi.yaml](peri-swarm.openapi.yaml)：`peri-swarm` HTTP 接口的 OpenAPI 3.2 生成文档（由 `peri-swarm/src/http/openapi` 的 utoipa 注解决定，勿手改；运行 `UPDATE_OPENAPI=1 bash scripts/check-swarm-openapi.sh` 重新生成）。
- [swarm-agent-integration.md](swarm-agent-integration.md)：外部 Agent 接入 Peri Swarm 的单一入口（连接与门禁、会话、SSE、用量、MCP 声明、宿主丢失后的状态与恢复、关联字段、多会话观察、部署差异与未验证项）；可运行 TypeScript 示例见 [swarm-mini-ops](../../examples/swarm-mini-ops/README.md)。
- [langfuse-data-integrity.md](langfuse-data-integrity.md)：Langfuse 数据检查手册。
- [openai-responses.md](openai-responses.md)：Responses API key、ChatGPT 计划登录、账户身份绑定与 profile 配置。
- [tui-manual-verification.md](tui-manual-verification.md)：可重复执行的 TUI 手工验证清单。
- [i386-static-build.md](i386-static-build.md)：cargo-zigbuild 32 位 x86 Linux 静态构建与容器验证。
- [loongarch64-build.md](loongarch64-build.md)：cargo-zigbuild 64 位 LoongArch Linux 静态构建与模拟器验证。
- [dev-build-cache.md](dev-build-cache.md)：本机 sccache 编译缓存（opt-in）的收益特征、能力边界、用法与回退。
- [oxidizer-fetch-upstream-research.md](oxidizer-fetch-upstream-research.md)：历史研究（`peri-wasm` 已随 #613 退役）；Oxidizer `fetch` 的 HTTP 抽象与 Wasm 适配约束，以及 Peri 请求边界评估。
- [time-platform-research.md](time-platform-research.md)：时间库的 Emscripten 支持范围与计时器行为；权威目标见[时间能力边界](../design/28-time-runtime.md)。

参考资料不记录某次执行的勾选状态、临时日志或 active issue 进度。

- [功能目录](feature-catalog.md)：稳定 ID 与分级登记；评级提案/未决项以 [登记标准](../standards/features.md) 为准，不复制运行时控制权威。
- [功能验收映射](../verification/feature-acceptance.md)：基线代码定位、历史证据和本轮缺口；不将登记视为通过。
- [#446 文档处置清单](../verification/authority-inventory-446.md)：静态盘点与实际处置记录。
