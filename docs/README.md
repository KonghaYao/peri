# Peri 文档入口

按任务选择一个入口。领域及包级契约、工程规则和验收证据分别由下面的目录维护。

| 要回答的问题 | 从哪里开始 |
| --- | --- |
| 系统应如何工作，哪些是已批准目标？ | [设计总览](design/README.md) |
| 修改有哪些工程约束？ | [工程标准](standards/index.md) |
| 代码与测试在哪里？ | [工作区源码与独立包索引](code-index/README.md) |
| 一个术语或功能 ID 具体指什么？ | [领域术语](reference/glossary.md) · [功能目录](reference/feature-catalog.md) |
| 哪些行为已经验证，还缺什么证据？ | [验收映射](verification/feature-acceptance.md)及其链接的专项记录 |
| 如何部署、操作或复核研究方法？ | [参考资料](reference/README.md) |

## 按交付方式查找

| 工作 | 实现和约束 | 验证边界 |
| --- | --- | --- |
| 本地 CLI / TUI | [安装](../README.md) · [开关生效](design/05-beta-flags.md) · [协调与验收](design/35-coordinator-kanban.md) | [TUI 手工检查](reference/tui-manual-verification.md)与[场景](verification/tui-integration-cases/README.md) |
| 外部客户端 | [ACP v2 stdio](design/41-acp-stdio.md) · [TypeScript SDK](../npm-packages/@peri-sdk/README.md) | [stdio](verification/acp-v2-stdio.md) 与 [History V2](verification/history-v2-acceptance.md) 分别验收 |
| 本地托管 | [Mini](reference/swarm-mini.md) · [NSH](https://github.com/KonghaYao/peri-nsh/blob/main/README.md) | [PGX](verification/swarm-mini-pgx.md) · [客户端联调](https://github.com/KonghaYao/peri-nsh/blob/main/docs/verification/nsh-mini.md) |
| 多副本与执行环境 | [Cluster](../deploy/README.md) · [HTTP 接入](reference/swarm-agent-integration.md) · [Sandbox API](design/peri-sandbox-v1.openapi.yaml) | [运行调度](design/65-swarm-session-scheduling.md) · [Sandbox](verification/peri-sandbox-native-v1.md) |

发布说明与源码不同步时，先核对[变更日志](../CHANGELOG.md)所指的产品和标签。运行实证须回到记录中的提交、平台与负载，不能用新主线倒推旧结果。

包级设计也从这里查阅：[Workflow 集成](design/33-workflow-integration.md)、[SDK 部署归属](design/45-sdk-ownership.md)、[Sandbox 实例](design/67-sandbox-instance.md)、[长期记忆插件](design/70-memory-plugin.md)、[遥测导出](design/71-telemetry-export.md)。

项目启动指令由仓库根的 [AGENTS.md](../AGENTS.md) 指向 [CLAUDE.md](../CLAUDE.md)；根与模块 README 保留各自的使用入口。归属规则见[文档标准](standards/documentation.md#doc-authority-001)。
