# 工作区源码与独立包索引

本页只定位实现，不定义能力或验收结果。边界看[设计目录](../design/README.md)，测试命令看[测试标准](../standards/testing.md)。增删成员时比对[根清单](../../Cargo.toml)的 `workspace.members`；包名与目录不必相同。

## Cargo workspace

| 成员目录 | 包与源码入口 | 进一步定位 |
| --- | --- | --- |
| [`peri-config`](../../peri-config/Cargo.toml) | [`peri-config`](../../peri-config/src/lib.rs) | [代码索引](peri-config.md) |
| [`peri-genui`](../../peri-genui/Cargo.toml) | [`peri-genui`](../../peri-genui/src/lib.rs) | [语法与求值](../../peri-genui/src/evaluator.rs) · [TUI 渲染](../../peri-tui-components/src/genui/) |
| [`peri-acp`](../../peri-acp/Cargo.toml) | [`peri-acp`](../../peri-acp/src/lib.rs) | [代码索引](peri-acp.md) |
| [`peri-acp-types`](../../peri-acp-types/Cargo.toml) | [`peri-acp-types`](../../peri-acp-types/src/lib.rs) | [代码索引](peri-acp-types.md) |
| [`peri-agent`](../../peri-agent/Cargo.toml) | [`peri-agent`](../../peri-agent/src/lib.rs) | [代码索引](peri-agent.md) |
| [`peri-controller`](../../peri-controller/Cargo.toml) | [`peri-controller`](../../peri-controller/src/lib.rs) | [代码索引](peri-controller.md) |
| [`peri-middlewares`](../../peri-middlewares/Cargo.toml) | [`peri-middlewares`](../../peri-middlewares/src/lib.rs) | [代码索引](peri-middlewares.md) |
| [`mcp-packages/common`](../../mcp-packages/common/Cargo.toml) | [`peri-mcp-common`](../../mcp-packages/common/src/lib.rs) | [代码索引](mcp-packages.md) |
| [`peri-mcp-core`](../../peri-mcp-core/Cargo.toml) | [`peri-mcp-core`](../../peri-mcp-core/src/lib.rs) | [注册表](../../peri-mcp-core/src/registry/) · [调用](../../peri-mcp-core/src/invocation.rs) |
| [`mcp-packages/config`](../../mcp-packages/config/Cargo.toml) | [`peri-mcp-config`](../../mcp-packages/config/src/lib.rs) | [代码索引](mcp-packages.md) |
| [`mcp-packages/credentials`](../../mcp-packages/credentials/Cargo.toml) | [`peri-mcp-credentials`](../../mcp-packages/credentials/src/lib.rs) | [代码索引](mcp-packages.md) |
| [`mcp-packages/web`](../../mcp-packages/web/Cargo.toml) | [`peri-mcp-web`](../../mcp-packages/web/src/lib.rs) | [代码索引](mcp-packages.md) |
| [`mcp-packages/artifact`](../../mcp-packages/artifact/Cargo.toml) | [`peri-mcp-artifact`](../../mcp-packages/artifact/src/lib.rs) | [代码索引](mcp-packages.md) |
| [`mcp-packages/cron`](../../mcp-packages/cron/Cargo.toml) | [`peri-mcp-cron`](../../mcp-packages/cron/src/lib.rs) | [代码索引](mcp-packages.md) |
| [`mcp-packages/kanban`](../../mcp-packages/kanban/Cargo.toml) | [`peri-mcp-kanban`](../../mcp-packages/kanban/src/lib.rs) | [代码索引](mcp-packages.md) |
| [`mcp-packages/monitor`](../../mcp-packages/monitor/Cargo.toml) | [`peri-mcp-monitor`](../../mcp-packages/monitor/src/lib.rs) | [代码索引](mcp-packages.md) |
| [`mcp-packages/workspace`](../../mcp-packages/workspace/Cargo.toml) | [`peri-mcp-workspace`](../../mcp-packages/workspace/src/lib.rs) | [代码索引](mcp-packages.md) |
| [`mcp-packages/workflow`](../../mcp-packages/workflow/Cargo.toml) | [`peri-mcp-workflow`](../../mcp-packages/workflow/src/lib.rs) | [代码索引](mcp-packages.md) |
| [`peri-model`](../../peri-model/Cargo.toml) | [`peri-model`](../../peri-model/src/lib.rs) | [代码索引](peri-model.md) |
| [`peri-process`](../../peri-process/Cargo.toml) | [`peri-process`](../../peri-process/src/lib.rs) | [代码索引](peri-process.md) |
| [`peri-resources`](../../peri-resources/Cargo.toml) | [`peri-resources`](../../peri-resources/src/lib.rs) | [代码索引](peri-resources.md) |
| [`peri-sandbox-service`](../../peri-sandbox-service/Cargo.toml) | [`peri-sandbox`](../../peri-sandbox-service/src/lib.rs) | [代码索引](peri-sandbox.md) |
| [`peri-sandbox-protocol`](../../peri-sandbox-protocol/Cargo.toml) | [`peri-sandbox-protocol`](../../peri-sandbox-protocol/src/lib.rs) | [代码索引](peri-sandbox.md) |
| [`peri-time`](../../peri-time/Cargo.toml) | [`peri-time`](../../peri-time/src/lib.rs) | [代码索引](peri-time.md) |
| [`peri-runtime`](../../peri-runtime/Cargo.toml) | [`peri-runtime`](../../peri-runtime/src/lib.rs) | [代码索引](peri-runtime.md) |
| [`peri-swarm`](../../peri-swarm/Cargo.toml) | [`peri-swarm`](../../peri-swarm/src/lib.rs) | [代码索引](peri-swarm.md) |
| [`peri-tui`](../../peri-tui/Cargo.toml) | [`peri-tui`](../../peri-tui/src/lib.rs) | [代码索引](peri-tui.md) |
| [`peri-tui-components`](../../peri-tui-components/Cargo.toml) | [`peri-tui-components`](../../peri-tui-components/src/lib.rs) | [组件说明](../../peri-tui-components/README.md) · [TUI](peri-tui.md) |
| [`langfuse-client`](../../langfuse-client/Cargo.toml) | [`langfuse-client`](../../langfuse-client/src/lib.rs) | [代码索引](langfuse-client.md) |
| [`peri-js-runtime`](../../peri-js-runtime/Cargo.toml) | [`peri-js-runtime`](../../peri-js-runtime/src/lib.rs) | [代码索引](peri-js-runtime.md) |
| [`peri-workflow`](../../peri-workflow/Cargo.toml) | [`peri-workflow`](../../peri-workflow/src/lib.rs) | [代码索引](peri-workflow.md) |

## 根工作区之外与配套入口

- [NSH](https://github.com/KonghaYao/peri-nsh/blob/main/README.md) · [本机桥接](https://github.com/KonghaYao/peri-nsh/blob/main/bridge/README.md)：独立仓库维护客户端与网关生命周期核对。
- [TypeScript SDK](peri-ts-sdk.md) · [OpenUI](peri-openui.md) · [Workflow runner](../../npm-packages/@peri-workflow/README.md) · [长期记忆插件](../../npm-packages/memory-plugin/README.md)：各包按本身的依赖、脚本与分发版本验证。
- [部署](../../deploy/README.md) · [Mini](../../deploy/peri-swarm-mini/README.md) · [多节点 Sandbox](../../deploy/peri-sandbox-herdr/README.md) · [示例](../../examples/README.md)。
- [离线分析器](peri-analysis.md)和[聊天实验](../../side-projects/mcp-apps/chat/README.md)不属于根 Cargo 构建；用户站 `peri-cool` 是[独立子模块](../../.gitmodules)。
