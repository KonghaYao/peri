# Changelog

[GitHub Releases](https://github.com/KonghaYao/peri/releases) 记录各 `agent-v*` 发布版本的变更和下载资产。主分支的改动不等于已经发布。

## 主线与已发布版本

以下按产品区分发布记录；日期按 GitHub Release 的 UTC 日期，提交用于固定源码。发布资产、版本间完整变更与校验值以对应 Release 为准。仓库 `Cargo.toml` 的 workspace 版本、npm 包版本和镜像标签不能互相推导。

### Agent

| 基线 | 用户能观察到的变化 |
| --- | --- |
| [主线 e20e4c2](https://github.com/KonghaYao/peri/commit/e20e4c2ad9d2dcc713bc6895c15b766e8e7007fc) · 2026-12-15（UTC+8 提交） | [#776](https://github.com/KonghaYao/peri/pull/776)：修复无标题会话、Herdr 图片宽度、查看器按钮与看板截断。晚于下面的 5.8.1，不属于该版本。 |
| [5.8.1](https://github.com/KonghaYao/peri/releases/tag/agent-v5.8.1) · 2026-12-14 · `d398967` | Managed Agents 与共享会话服务更新，ACP 统一为 v2，Mini 接入 PGX，新增 NSH 工作台源码，需单独启动。Workflow 计入后台工作。Coordinator 以普通消息委派 lead，再由 lead 拆给 worker；也可直派执行与独立验收；工作区看板最终为 task → item 两层，旧 goal 文件不读、不迁移、不删除。 |
| [5.8.0](https://github.com/KonghaYao/peri/releases/tag/agent-v5.8.0) · 2026-12-11 · `80d26a2` | Mini 双架构镜像、会话调度与回收，Compact Skill、会话 Cron、配置写锁。 |
| [5.7.1](https://github.com/KonghaYao/peri/releases/tag/agent-v5.7.1) · 2026-12-09 · `008fd90` | Mini 与 Cluster 共享执行逻辑；长会话重绘优化。 |
| [5.7.0](https://github.com/KonghaYao/peri/releases/tag/agent-v5.7.0) · 2026-12-07 · `1525d21` | Interview 可在访谈期间后台探索；托管沙箱按需启动，修正回合终态处理。 |

### 未发布破坏性变更（下一个发布窗口）

以下 D2/D3/D4 硬切已在当前变更中实现，但**尚未发布**，也未完成仓外组件验证。无兼容别名、双发或兼容窗口；新旧组件不能混跑。回滚只支持整批回退（Host/ACP、TUI、CLI/print、Swarm、`@peri-code/sdk` 与外部扩展回到同一兼容发布批次），不存在单组件降级或混合版本部署。

- **ACP 事件 schema 2**：保留 `protocolVersion: 2`，新增 `peri.eventSchema: 2` 能力门；声明 `peri.agentEvent` / `peri.agentActivity` / `peri.userInputQueue` 却未带 `peri.eventSchema: 2`（或值非整数 `2`）的客户端在 `initialize` 得到 `-32602` 与 `data.reason=unsupported_peri_event_schema`（`supported: [2]`）；成功时仅对事件能力回显 `2`，新 TUI / Swarm / SDK 校验回显，旧客户端不会静默降级。`AGENT_ACTIVITY_SCHEMA_VERSION` 为 `2`（`kind="attempt"`、`correlated("attempt", attempt_id)`）；`_peri/turn` 已由 `_peri/attempt`（`AttemptResult`）取代，旧路由返回 `-32601`，stdio 不暴露。
- **事件改名与删除**：`TurnCompleted`（每 Act 提交）→ `StepCommitted`；`TurnSuspended` → `AttemptSuspended`；`TurnStarted` / `TurnEnded` → `AttemptStarted` / `AttemptEnded`；`TurnError` → `AttemptError`（`AttemptErrorReason`）；wire `turn_committed` → `step_committed`（`{messages, steps}`），`turn_suspended` → `attempt_suspended`（`{attempt_id, agent_id}`）；`peri/agent_activity` 改为 `kind="attempt"` 与 `correlated("attempt", attempt_id)`。旧名、旧字段、旧 payload 解码分支与旧兼容测试一并删除，不保留兼容别名。`AttemptContext.turn_id` 仅作为遗留执行关联字段保留，不是事件/观测身份。
- **观测身份（D3）**：`EventEnvelope.turn_id` / `UnstampedEvent.turn_id` → `attempt_id`，值为该事件源的真实 AttemptId（与 `requestId`、legacy `turn_id`、`trace_id` 不同）；Langfuse metadata 键 `turn_id` → `attempt_id`，值为真实 AttemptId（旧值为 `trace_id`）；去重键改 `(session_id, attempt_id, session_seq)`；`trace_id` 仍自生成，采样与关联不变。`_peri/attempt` 一次调用对应一次 Attempt。
- **Swarm 等待与自动续跑（D4）**：自动续跑（后台结果、pending result、崩溃恢复）归开启它的原 Turn，恢复续跑是原 Turn 的下一 Attempt；复用既有 `status=waiting`，`waiting` 不产生新的官方 Turn 事件，终态延后；等待期仍占唯一 open Turn（有 live host 时普通新输入 `409 turn_in_progress`，显式 steer 为同 Turn 下一 Attempt）；无 live host 时只读 `turns.retrieve` 返回 `waiting`，`update` / `delete` / `cancel` 返回 `502 session_resume_required`（与 live open Turn 的 `409` 分开）；等待期取消立即写 `cancelled`、保留 `started_at` / `created_at` / `usage`，并在 `session/cancel` 入队前持有 steer 与准入锁；`usage` 跨已采纳 Attempt 累计，等待期与未采纳的并发执行（cron/scheduled 等）不计；无 per-Turn 墙钟（1800 s / 300 s 是每次 Attempt / steer 等待上限）；宿主丢失只把 `queued` 置 `failed`（#731），`in_progress` 规范为 `waiting`，`waiting` 保持；恢复失败、阻断、根 skipped 或无可恢复工作才 `failed`；活跃 Attempt 的取消等待宿主结算；取消后迟到的后台结果按无 Turn 独立 Attempt。`turns.*` 字段集合不变；不新增表/列/索引/约束，无 DDL，`SWARM_STATE_CONTRACT` 仍为 `peri.swarm.postgres/v1`。
- **ACP 会话级信号（schema 2 门控）**：`state_update` 的 `runKind` 固定为 `execution | queued | continuation`（不单列 `recovery`）；宿主在 Attempt 清理后、发布带 `stopReason` 的 idle `_meta.peri.pendingContinuation: bool`（初次附着/回放快照不带；查询失败不折算为 `true`；Swarm 收到缺失/非布尔值按 `false` 并告警）。
- **Swarm HTTP 契约**：`x-peri-swarm-contract` 为 `2`；请求带 `x-peri-swarm-expect: 1` 返回 `409 unsupported_contract`。普通路由 `details` 为 `{received, supported}`（`supported: "2"`）；`/v1/vaults*` 使用 Vault 错误信封（额外 `type`/`param`，`details: {}` 且不回显收到的头值）。不带 expect 的 OpenAI 兼容客户端仍可连接，但观察到 D4 语义（`waiting`、终态延后、`usage` 归属扩大）。

#### 同窗口锁步升级、外部迁移与回滚

| 组件 / 消费方 | 同窗口要求 | 状态 |
| --- | --- | --- |
| Host / ACP / TUI / CLI / print（同发行包） | 同一版本锁步部署；不允许新旧 TUI/Swarm 配旧/新 Host | 已实现，未发布 |
| Swarm（网关、Mini、Cluster） | 与 Host/TUI 同批发布；HTTP 契约 `2` 与 `waiting` 语义同窗口生效 | 已实现，未发布 |
| `@peri-code/sdk` | 主版本升级；声明 `peri.eventSchema: 2` 并校验回显；解码 `step_committed` / `attempt_suspended`、`runKind` 含 `continuation`；视图名 `TurnDone` / `TurnInterrupted` / `TurnSuspended`、`turn:<serial>`、`suspendedTurnId` 保留（取值改为真实 AttemptId）；仓库内构建不产生 npm 发布 | 仓内实现完成，未发布 |
| 外部 IDE / 扩展 / 插件 | 声明 Peri 事件能力者须声明 `peri.eventSchema: 2` 并消费新事件；只声明标准 ACP 的客户端不受影响；调用旧 `_peri/turn` 得到 `-32601`；旧 `turn_committed` / `turn_suspended` payload 被新解码拒绝；`peri/agent_activity` 按 schema 2 改 `kind="attempt"` 与 correlation | **owner 需通知，未验证** |
| OpenAI 兼容客户端 / 外部集成 | 无需 expect 头可继续连接，但需适配 `turns.*` 出现 `waiting`、终态延后、`usage` 归属扩大；带 `x-peri-swarm-expect: 1` 会被 `409 unsupported_contract` 拒绝；Vault 错误信封 `details` 为空 | **owner 需通知，未验证** |
| `peri-e2e`、外部 replay 仓库 | 同步新握手、新事件名、`_peri/attempt`、Swarm contract 2 与 D4 等待/恢复语义；本仓无独立 replay fixture 可改，外部 cassette/期望未检查 | **owner 需通知，未验证** |
| Hub / GUI（`peri/agent_activity` 消费方） | 按 `AGENT_ACTIVITY_SCHEMA_VERSION = 2` 更新 `kind="attempt"`、`correlated("attempt", attempt_id)` | **owner 需通知，未验证** |
| Langfuse 看板 / 查询 / 告警 | 同窗口把 metadata 过滤键从旧 `turn_id` 迁到 `attempt_id`；历史数据不改写 | **owner 需通知，未验证** |

**旧客户端错误与改法**：声明 `peri.agentEvent` / `peri.agentActivity` / `peri.userInputQueue` 但未带 `peri.eventSchema: 2` → `initialize` 返回 `-32602 unsupported_peri_event_schema`（`supported: [2]`），改为声明并校验 `2`；调用旧 `_peri/turn` → `-32601`，改用 `_peri/attempt`；发送旧 `turn_committed` / `turn_suspended` payload → 新解码拒绝，改消费 `step_committed` / `attempt_suspended`；`peri/agent_activity` 消费方按 schema 2 改 `kind="attempt"` 与 `correlated("attempt", attempt_id)`。只声明标准 ACP 的客户端不受影响。

**Langfuse 查询键迁移**：旧记录的 metadata 键 `turn_id` 值曾是 tracer 的 `trace_id`；新记录写 `attempt_id`，值为真实 AttemptId（仍保留自生成的 `trace_id` 供关联）。历史数据不会自动改写，不能用新键 `attempt_id` 回查旧 trace——旧 trace 需按 `trace_id` 关联，新记录按 `attempt_id` 过滤。同一窗口的查询/看板/告警需同时替换键名与值来源：

- 旧查询：`metadata.turn_id = "<trace_id>"`；新查询：`metadata.attempt_id = "<attempt_id>"`。
- 跨新旧窗口统计：分别按 `trace_id`（旧）与 `attempt_id`（新）取数，或统一按 `trace_id` 关联后再聚合；不要假设旧 `turn_id` 等于任何 AttemptId。

**回滚**：只支持整批回退到上一发行版本（Host/ACP/TUI/CLI/print/Swarm/`@peri-code/sdk` 同一旧版本），不能只回退单个组件，不提供灰度或混合版本兼容。D2/D3/D4 不新增 DB schema 或持久列，回滚无需 DDL；外部客户端与仓外服务需与批次同步回退或按各自 owner 方案处理。外部 e2e/replay、Hub/GUI、OpenAI 客户端与 Langfuse 看板均未在本仓验证，只登记待通知项，不表示已同步或已发布。

### 独立分发

- [Sandbox 0.2.1](https://github.com/KonghaYao/peri/releases/tag/peri-sandbox-v0.2.1)（2026-12-04，`12b31f0`）由[独立工作流](.github/workflows/peri-sandbox.yml)构建。安装 Agent 不会同时安装 `peri-sandbox`。后续主线的服务能力请与所用标签核对。
- [Agent 归档](.github/workflows/release-agent.yml)携带 [Workflow sidecar](.github/workflows/workflow-sidecar.yml)；runner 包与协议单独定版，见 [package.json](npm-packages/@peri-workflow/package.json)。[Mini 镜像](.github/workflows/release-mini-image.yml)与 [Cluster 镜像](.github/workflows/deploy-images.yml)走不同工作流，不是 Agent 压缩包内的程序。镜像构建记录不代表部署或验收。

文档和外置补丁不构成发布。查阅[设计](docs/design/README.md)、[功能与验收映射](docs/verification/feature-acceptance.md)时，请区分已实现、已验证和已发布。

以下保留早期 Perihelion Agent 的历史记录。

---

## v0.99.14 — 2026-06-02

### Performance

- 全局分配器从 mimalloc 切换到 jemalloc，碎片管理更优
- tokio worker_threads 限制为 4，18 核机器节省约 56 MB 栈空间
- list_threads 排除 cached_context 大字段，每线程内存从约 1 MB 降至约 1 KB
- LlmCallStart.messages 改为 Arc\<Vec\>，消除每次 LLM 调用的全量 clone
- history_for_cancel 用 Option\<MessageId\> 替代完整消息 clone

### Features

- **Rewind 对话回滚**：双击 ESC 弹窗选择回滚点，支持 /rewind 命令
- **/gc 命令**：手动内存回收 + RSS/jemalloc breakdown 诊断

### Bug Fixes

- PermissionRequest hook 在 Bypass/AutoMode 下不应触发
- 从 ~/.claude/settings.json 加载全局 hooks + TUI 退出时 fire SessionEnd
- /clear 时关闭旧 session 防内存泄漏
- 过滤 ACP 下发命令中与本地注册表重复的条目
- AgentResult invoke 消息优化，防止 LLM 轮询循环

### Refactoring

- CLAUDE.md 拆分为子模块文件
- 提取 ACP 共享逻辑，消除 TUI/Stdio 重复代码
- 移除 /split 命令
