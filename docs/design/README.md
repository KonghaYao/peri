# Peri 权威设计

从[总体架构](01-architecture.md)进入。一次交互依次经过客户端、ACP 宿主和会话执行循环；Agent 在每轮推理时取得当前工具视图，提交消息与结果后，客户端从事件更新界面。Swarm 复用同一条执行链，另行管理远端会话路由、环境和持久投影。

## 阅读顺序

| 入口 | 这一章回答的问题 | 常用专题 |
| --- | --- | --- |
| [01 总体架构](01-architecture.md) | 谁装配策略，谁执行，哪些状态跨轮保留？ | [Middleware](04-middleware-system.md) · [系统提示词](07-system-prompt.md) |
| [10 Agent 执行循环](10-agent-loop.md) | 输入何时成为历史，异步结果如何继续原会话？ | [收件箱](14-thread-mq.md) · [中断恢复](17-session-durability.md) · [内存与回收](19-resource-lifetimes.md) |
| [20 工具发现与调用](20-tool-system.md) | 用户选了插件，模型怎样取得并调用对应能力？ | [插件选择](21-plugin-selection.md) · [MCP 准入](22-mcp-admission.md) · [内置路由](23-mcp-builtin-routing.md) · [Registry 客户端](32-mcp-registry-client.md) · [Coordinator 与外部 rs-board](35-coordinator-board.md) |
| [30 Workflow 编排](30-workflow.md) | 工作流怎样提交、回填、取消和恢复任务？ | [Workflow MCP](31-workflow-mcp.md) · [集成协议](33-workflow-integration.md) |
| [34 会话 Cron 与后台任务](34-session-cron.md) | 内存计划何时生效，谁确认一次触发，底部任务区能显示什么？ | [会话异步任务](16-session-async-tasks.md) · [时间](28-time-runtime.md) · [TUI 数据流](50-tui-data-flow.md) |
| [40 ACP 连接与会话协议](40-acp-protocol.md) | 客户端与宿主怎样协商、重连、审批和关闭？ | [stdio v2](41-acp-stdio.md) · [宿主 SDK](44-sdk-chat.md) · [本地沙箱](67-sandbox-instance.md) |
| [50 TUI 事件与视图](50-tui-data-flow.md) | 用户发出操作后，哪层更新界面，哪层持有事实？ | [对话工作台](51-tui-chat-workbench.md) · [流式 Markdown](53-tui-streaming-markdown.md) · [Quest 实验](55-tui-quest-mode.md) |
| [60 Swarm 托管宿主](60-swarm-host.md) | 同一个 Agent 如何远程运行，资源归谁，断线后如何继续？ | [65 Mini 与 Cluster 会话调度](65-swarm-session-scheduling.md) · [托管 API](61-swarm-managed-api.md) · [环境](63-swarm-environments.md) · [Vault 运行时](68-sandbox-vault-runtime.md) · [注册表与自动化](62-swarm-registry.md) |

**跨层入口**　NSH 通过[本机启动器](https://github.com/KonghaYao/peri-nsh/blob/main/bridge/README.md) 复用 Mini 的 [Managed Agents HTTP](61-swarm-managed-api.md)，不直接操作 TUI 或替代 ACP 宿主。Coordinator 的 [工作区 Board](35-coordinator-board.md)、[会话任务](16-session-async-tasks.md) 与 [Workflow](30-workflow.md) 分别保存协作、运行和编排信息。

**专门集成**　[70 长期记忆接入](70-memory-plugin.md) · [71 遥测导出](71-telemetry-export.md)。

每章主文给出执行路径、责任归属与专题入口。子文档说明可观察行为、失败边界和验证位置。**现行设计**描述源码已采用的契约；**已批准目标**标出仍需实现或验收的部分。规模、跨平台和长时运行结论以注明版本和负载的验证记录为准。

## 维护入口

功能变更从[功能目录](../reference/feature-catalog.md)找到唯一契约，同步[验收映射](../verification/feature-acceptance.md)。L1–L4 对应可观察的用户结果，尚未复验的能力保留缺口。评级与 E2E 要求见[分级规则](../standards/features.md)和[测试标准](../standards/testing.md)。

工程不变量由[标准索引](../standards/index.md)维护，源码入口见[代码索引](../code-index/README.md)，实施和验收进度见[GitHub Issues](https://github.com/KonghaYao/peri/issues)。完整分区见[权威文档总入口](../README.md)。
