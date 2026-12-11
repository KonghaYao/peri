# peri-swarm 代码索引

更新：2026-12-08

`peri-swarm` 是 HTTP 网关 + 进程内 ACP 宿主。会话与事件路由依赖 `SwarmService` 端口，
替换执行实现不改变这些路径的 HTTP 契约；注册表路由（保存 Agent、模板、自动化）还依赖
`SwarmStore`，注册表未接线时返回 `503 registry_unavailable`
（`peri-swarm/src/http/agents.rs` 的 `state.registry()`、`peri-swarm/src/http/mod.rs` 的
`AppState::registry`）。本页只做定位：字段与错误码以源码和契约测试为准，行为契约见
[Swarm 托管宿主](../design/60-swarm-host.md)、[Mini 与 Cluster 的目标边界](../design/65-swarm-session-scheduling.md)、[托管会话与事件](../design/61-swarm-managed-api.md)、
[环境与 MCP](../design/63-swarm-environments.md)、[注册表与自动化](../design/62-swarm-registry.md)。

## 导出入口与实现定位

| 导出入口 | 实现文件 |
| --- | --- |
| `peri-swarm/src/main.rs`（进程入口；统一 telemetry init、`check-config` 分发、`--mini`、`vault-rekey`、`vault-drain`） | [`peri-swarm/src/bootstrap.rs`](../../peri-swarm/src/bootstrap.rs)、[`peri-swarm/src/bootstrap/cli.rs`](../../peri-swarm/src/bootstrap/cli.rs) |
| `peri-swarm/src/bootstrap.rs`（`BootstrapConfig::from_env`、`run`、`run_mini`、共享进程生命周期、必要任务监督、Mini 进程锁与 profile 槽投影；`PERI_SWARM_STATS_INTERVAL_SECS` 快照间隔） | [`peri-swarm/src/bootstrap/launch.rs`](../../peri-swarm/src/bootstrap/launch.rs)、[`peri-swarm/src/bootstrap/maintenance.rs`](../../peri-swarm/src/bootstrap/maintenance.rs)、[`peri-swarm/src/bootstrap/supervise.rs`](../../peri-swarm/src/bootstrap/supervise.rs)、[`peri-swarm/src/bootstrap/tasks.rs`](../../peri-swarm/src/bootstrap/tasks.rs)、[`peri-swarm/src/bootstrap/modes.rs`](../../peri-swarm/src/bootstrap/modes.rs)、[`peri-swarm/src/bootstrap/stores.rs`](../../peri-swarm/src/bootstrap/stores.rs)、[`peri-swarm/src/bootstrap/mini.rs`](../../peri-swarm/src/bootstrap/mini.rs)、[`peri-swarm/src/bootstrap/profile_slots.rs`](../../peri-swarm/src/bootstrap/profile_slots.rs) |
| `peri-swarm/src/config_check/`（只读预检：`CheckReport` 稳定 schema、文本/JSON、baseline 对比、`--probe` 只读探测；解析失败输出最小 `config.parse` 报告） | [`peri-swarm/src/config_check/mod.rs`](../../peri-swarm/src/config_check/mod.rs)、[`peri-swarm/src/config_check/report.rs`](../../peri-swarm/src/config_check/report.rs)、[`peri-swarm/src/config_check/probe.rs`](../../peri-swarm/src/config_check/probe.rs) |
| `peri-swarm/src/config.rs`（`SwarmConfig::from_env`、bind/鉴权/SSE 心跳/沙箱开关；Mini 空闲秒数 `PERI_SWARM_SESSION_IDLE_SECS`，默认 300，`0` 关闭） | [`peri-swarm/src/config.rs`](../../peri-swarm/src/config.rs)、[`peri-swarm/src/config_vaults.rs`](../../peri-swarm/src/config_vaults.rs)、[`peri-swarm/src/config_automations.rs`](../../peri-swarm/src/config_automations.rs) |
| `peri-swarm/src/bootstrap_vaults.rs`（Vault 维护子命令与网关 TLS 包装） | [`peri-swarm/src/bootstrap_vaults/tls.rs`](../../peri-swarm/src/bootstrap_vaults/tls.rs) |
| `peri-swarm/src/lib.rs`（公共重导出与 feature 边界） | [`peri-swarm/src/lib.rs`](../../peri-swarm/src/lib.rs) |

## Feature 组合

`full = ["rivet", "telemetry"]` 是默认值；`rivet` 只控制 Cluster 的 actor/gateway，
`telemetry` 只控制 OTLP。四种组合都由 [`scripts/check-swarm-features.sh`](../../scripts/check-swarm-features.sh)
编译 `--all-targets` 并断言正常依赖图。

| 组合 | 默认模式 | actor/gateway | OTLP |
| --- | --- | --- | --- |
| none | Mini | 不编译 | 不编译 |
| `telemetry` | Mini | 不编译 | 编译 |
| `rivet` | Cluster | 编译 | 不编译 |
| `full` | Cluster | 编译 | 编译 |

`main` 先由 `telemetry::validate_from_env()` 校验显式 OTLP 配置（错误只含变量名与固定
reason），再初始化一次遥测：`telemetry::init(TelemetryMode)` 返回 `ProcessTelemetry`，
Mini 与 Cluster 分别交给 `run_mini_with_process_telemetry` / `run_with_process_telemetry`；
guard 在两个库关闭之后 drop，flush 与 drop 都有 5s 上界；`ExportHealth` 按信号记录导出
attempts/success/partial/failure，只在后台计数、不改变请求结果。`--mini` 在任何构建中都选
Mini 且不探测 Engine。无 `telemetry` 构建由
[`peri-swarm/src/telemetry_env.rs`](../../peri-swarm/src/telemetry_env.rs)
在启动前检查 endpoint 变量，显式请求 OTLP 时 fail fast，错误只列变量名。

## 运行时观测与维护

`observability/` 只做进程内观测，不参与准入、退役或 turn 结果；计数器饱和减并把无匹配的释放
记为 `anomalies`。快照 schema（`report_version: 1`）字段顺序固定，模式不适用的字段写 `null`
而非 `0`。维护任务只读计数、目录 gauge 与状态库连接池，不写库；关闭顺序是 `host_stop` 后写一次
最终快照，然后 `drain_all` 结束维护任务，最后关闭两个库。

| 入口 | 实现文件 |
| --- | --- |
| `observability::LifecycleCounters`（host/turn/init/managed/subscription/gap/lag/stop 原子计数、`StatsSource`、`DirectorySnapshot`） | [`peri-swarm/src/observability/mod.rs`](../../peri-swarm/src/observability/mod.rs) |
| `observability::RuntimeSnapshot`（稳定 JSON schema、Mini/Cluster 的 `null` 规则、`LimitsSnapshot`） | [`peri-swarm/src/observability/snapshot.rs`](../../peri-swarm/src/observability/snapshot.rs) |
| 进程 footprint（Linux `/proc/self`，macOS `getrusage` + `proc_pidinfo`，其他 `None`） | [`peri-swarm/src/observability/footprint.rs`](../../peri-swarm/src/observability/footprint.rs) |
| 600s allocator trim + 周期快照 + 取消即停；`PERI_SWARM_STATS_INTERVAL_SECS`（默认 60，`0` 关闭周期日志） | [`peri-swarm/src/bootstrap/maintenance.rs`](../../peri-swarm/src/bootstrap/maintenance.rs) |
| 模式统计源（`MiniStatsSource` 目录 gauge、`ClusterStatsSource` 目录 `null`）与 `Assembly` | [`peri-swarm/src/bootstrap/modes.rs`](../../peri-swarm/src/bootstrap/modes.rs) |
| 状态库连接池读数 `SwarmStateStore::pool_stats()`（`size`/`num_idle`/`max`） | [`peri-swarm/src/store/postgres/mod.rs`](../../peri-swarm/src/store/postgres/mod.rs) |
| OTLP `peri_swarm.runtime.*` gauges（仅 `telemetry` feature 且 exporter 存在；标签只有 `reason`/`outcome`） | [`peri-swarm/src/telemetry/runtime.rs`](../../peri-swarm/src/telemetry/runtime.rs) |

## HTTP 层

`http/mod.rs` 拥有路由、契约常量、`AppState` 与体积上限；`http/auth.rs` 是门禁；`http/error.rs`
是错误信封；`http/sse.rs` 是事件流编码。业务 handler 只做解析 → `SwarmService` → 投影。

| 入口 | 实现文件 |
| --- | --- |
| `peri-swarm/src/http/mod.rs`（`build_router`、`CONTRACT_HEADER`、`EXPECT_HEADER`、`MAX_BODY_BYTES`） | [`peri-swarm/src/http/mod.rs`](../../peri-swarm/src/http/mod.rs) |
| `http::auth::guard`（Bearer、`x-peri-swarm-expect`、Beta、Vault 请求目标门禁） | [`peri-swarm/src/http/auth.rs`](../../peri-swarm/src/http/auth.rs) |
| `http::error`（错误信封、`status_for`、Vault 信封投影、axum rejection 映射） | [`peri-swarm/src/http/error.rs`](../../peri-swarm/src/http/error.rs) |
| 会话、事件、items、turns、subagents、metrics、environments handlers | [`peri-swarm/src/http/handlers.rs`](../../peri-swarm/src/http/handlers.rs) |
| SSE 编码（`create_response`、`event_response`、`event_stream`、heartbeat/gap） | [`peri-swarm/src/http/sse.rs`](../../peri-swarm/src/http/sse.rs) |
| 请求解析入口（create/update body、`resolve_logical_id`、`resolve_create_agent`） | [`peri-swarm/src/http/request.rs`](../../peri-swarm/src/http/request.rs) |
| `POST /events` 与官方事件信封（message / cancel / approval result） | [`peri-swarm/src/http/request/events.rs`](../../peri-swarm/src/http/request/events.rs) |
| MCP 工具声明规范化、transport、`require_approval`、`allowed_tools`、`defer_loading` | [`peri-swarm/src/http/request/mcp.rs`](../../peri-swarm/src/http/request/mcp.rs) |
| 列表窗口、游标、`Idempotency-Key`、`Last-Event-ID` | [`peri-swarm/src/http/request/pages.rs`](../../peri-swarm/src/http/request/pages.rs) |
| `metadata` / `prompt_cache_options` 解析 | [`peri-swarm/src/http/request/metadata.rs`](../../peri-swarm/src/http/request/metadata.rs) |
| environments / files / workspace 路径解析 | [`peri-swarm/src/http/request/environments.rs`](../../peri-swarm/src/http/request/environments.rs) |
| 会话的 Vault 挂载意图与网络限制 | [`peri-swarm/src/http/session_vaults.rs`](../../peri-swarm/src/http/session_vaults.rs) |
| 保存的 Agent 路由与 `method_not_allowed` | [`peri-swarm/src/http/agents.rs`](../../peri-swarm/src/http/agents.rs)、[`peri-swarm/src/http/agent_request.rs`](../../peri-swarm/src/http/agent_request.rs) |
| 环境模板路由与严格解析 | [`peri-swarm/src/http/templates.rs`](../../peri-swarm/src/http/templates.rs)、[`peri-swarm/src/http/template_request.rs`](../../peri-swarm/src/http/template_request.rs) |
| 自动化路由、暂停/恢复、invocation | [`peri-swarm/src/http/automations.rs`](../../peri-swarm/src/http/automations.rs)、[`peri-swarm/src/http/automation_request.rs`](../../peri-swarm/src/http/automation_request.rs) |
| Vault REST 路由与手工字段校验 | [`peri-swarm/src/http/vaults.rs`](../../peri-swarm/src/http/vaults.rs)、[`peri-swarm/src/http/vault_request.rs`](../../peri-swarm/src/http/vault_request.rs) |
| OpenAI 直通（`/v1/chat/completions`、`/v1/models`，opt-in） | [`peri-swarm/src/http/openai.rs`](../../peri-swarm/src/http/openai.rs)；槽位投影 [`peri-swarm/src/bootstrap/profile_slots.rs`](../../peri-swarm/src/bootstrap/profile_slots.rs) |
| HTTP 遥测中间件（`telemetry` feature） | [`peri-swarm/src/http/telemetry.rs`](../../peri-swarm/src/http/telemetry.rs) |

## 领域类型

| 入口 | 实现文件 |
| --- | --- |
| `domain::session`（`SessionView`、`SessionStatus::project`、`SessionState`） | [`peri-swarm/src/domain/session.rs`](../../peri-swarm/src/domain/session.rs) |
| `domain::input`（`InputSubmission`、`InputOutcome`、`Disposition`、fingerprint） | [`peri-swarm/src/domain/input.rs`](../../peri-swarm/src/domain/input.rs) |
| `domain::item`（原始 item、`ItemsWindow`、`nextCursor`） | [`peri-swarm/src/domain/item.rs`](../../peri-swarm/src/domain/item.rs) |
| `domain::official`（`OfficialTurn`、`TurnStatus`、官方事件枚举、官方面具） | [`peri-swarm/src/domain/official.rs`](../../peri-swarm/src/domain/official.rs) |
| `domain::usage`（`TurnUsage`、`UsageTotals`、`coverage`、`AgentMetrics`） | [`peri-swarm/src/domain/usage.rs`](../../peri-swarm/src/domain/usage.rs) |
| `domain::mcp`（`McpToolSpec` canonical JSON） | [`peri-swarm/src/domain/mcp.rs`](../../peri-swarm/src/domain/mcp.rs) |
| `domain::approval`（`ApprovalPolicy`、`required_actions` 投影） | [`peri-swarm/src/domain/approval.rs`](../../peri-swarm/src/domain/approval.rs) |
| `domain::error`（`SwarmError`、`ErrorCode`、HTTP 状态映射来源） | [`peri-swarm/src/domain/error.rs`](../../peri-swarm/src/domain/error.rs) |
| `domain::cursor`（`afterSeq` / `after` / `Last-Event-ID` 对账） | [`peri-swarm/src/domain/cursor.rs`](../../peri-swarm/src/domain/cursor.rs) |
| `domain::identity`（`LogicalId`、`Idempotency-Key` 派生） | [`peri-swarm/src/domain/identity.rs`](../../peri-swarm/src/domain/identity.rs) |
| `domain::session_agent`（保存 Agent 快照与公开投影） | [`peri-swarm/src/domain/session_agent.rs`](../../peri-swarm/src/domain/session_agent.rs) |
| `domain::subagent`（子线程投影与分页） | [`peri-swarm/src/domain/subagent.rs`](../../peri-swarm/src/domain/subagent.rs) |
| `domain::environment`（环境/文件资源与窗口） | [`peri-swarm/src/domain/environment.rs`](../../peri-swarm/src/domain/environment.rs) |
| `domain::agents` / `environment_template` / `automation`（注册表资源） | [`peri-swarm/src/domain/agents.rs`](../../peri-swarm/src/domain/agents.rs)、[`peri-swarm/src/domain/environment_template.rs`](../../peri-swarm/src/domain/environment_template.rs)、[`peri-swarm/src/domain/automation.rs`](../../peri-swarm/src/domain/automation.rs) |
| 通用分页、资源 id、workspace 路径、patch 三态 | [`peri-swarm/src/domain/page.rs`](../../peri-swarm/src/domain/page.rs)、[`peri-swarm/src/domain/resource_id.rs`](../../peri-swarm/src/domain/resource_id.rs)、[`peri-swarm/src/domain/workspace.rs`](../../peri-swarm/src/domain/workspace.rs)、[`peri-swarm/src/domain/patch.rs`](../../peri-swarm/src/domain/patch.rs) |
| `domain::event` / `session_resource`（流事件与官方资源壳） | [`peri-swarm/src/domain/event.rs`](../../peri-swarm/src/domain/event.rs)、[`peri-swarm/src/domain/session_resource.rs`](../../peri-swarm/src/domain/session_resource.rs) |

## 执行运行时（actor）

`actor` 是 `peri-acp` 运行时装配的主要模块（`actor/runtime/` 打开 ACP 子进程并做
`session/load` 重附着）；`projection` 是纯 JSON 映射，`reader` 负责追加持久化与广播。
这两组 crate 还有多处直接消费（示例），不是只有 `actor` 导入：

- `http/request/mcp.rs` 复用 `peri-acp-types` 的 `mcp_tool_policy::ToolAllowlist::parse` 做
  `allowed_tools` 校验；
- `bootstrap/stores.rs` 用 `peri-acp-types::session_resources` 与 `peri-resources`
  （`Resources`、`RemoteWorkspaceEnvironment`、会话存储口岸）装配进程级存储；
- `bootstrap.rs` 用 `peri_resources::RemoteWorkspaceEnvironment::virtual_workspace` 校验
  workspace 根，相对路径与未归一化的根在任何存储 I/O 之前被拒绝。

| 入口 | 实现文件 |
| --- | --- |
| `actor::service::AcpSwarmService`（单键执行者：一个 `logicalId` 一个实例，持至多一个 runtime、通道与准入；create 路径在 `create.rs`） | [`peri-swarm/src/actor/service.rs`](../../peri-swarm/src/actor/service.rs)、[`peri-swarm/src/actor/service/api.rs`](../../peri-swarm/src/actor/service/api.rs)、[`peri-swarm/src/actor/service/create.rs`](../../peri-swarm/src/actor/service/create.rs)、[`peri-swarm/src/actor/service/turns.rs`](../../peri-swarm/src/actor/service/turns.rs)、[`peri-swarm/src/actor/service/host.rs`](../../peri-swarm/src/actor/service/host.rs) |
| 受理与移交：`PreparedInput` 的可撤销准备、收据 insert 提交点、用户条目与 turn 预留、`handoff.run/hand_off`；`TurnJob` 的 claim → slot → prompt → terminal；Mini `LocalHandoff` 与测试 `ManualHandoff` | [`peri-swarm/src/actor/service/commit.rs`](../../peri-swarm/src/actor/service/commit.rs)、[`peri-swarm/src/actor/service/handoff.rs`](../../peri-swarm/src/actor/service/handoff.rs)、[`peri-swarm/src/actor/service/turn_job.rs`](../../peri-swarm/src/actor/service/turn_job.rs) |
| 控制归属：`TurnGate` 的准入/steer 锁、运行 slot、取消目标绑定与未启动 turn 的取消；旧目标的控制命令不命中新 turn | [`peri-swarm/src/actor/service/control.rs`](../../peri-swarm/src/actor/service/control.rs) |
| 每会话 SSE 订阅：通道代次与结束信号（删除/宿主替换/休眠明确 `gap` + EOF）、每会话活动订阅预算（默认 32，超限 503 `subscription_budget_exhausted`）、可失败预订阅与游标回放 | [`peri-swarm/src/actor/service/subscription.rs`](../../peri-swarm/src/actor/service/subscription.rs) |
| 传输无关的事件拼接：backlog/live 按持久 `seq` 去重、单次 `gap`、heartbeat 只报告 tail；actor 内层与公开 SSE 共用 | [`peri-swarm/src/stream.rs`](../../peri-swarm/src/stream.rs) |
| Mini 按键目录与执行者工厂（`LocalSessionDirectory` 短锁查找/发布，`SessionFactory` 决定共享范围；`with_idle` 装配空闲调度器，`stats` 暴露 live/retiring/stop_unconfirmed/armed_deadlines） | [`peri-swarm/src/actor/service/directory.rs`](../../peri-swarm/src/actor/service/directory.rs)、[`peri-swarm/src/actor/service/factory.rs`](../../peri-swarm/src/actor/service/factory.rs) |
| Mini 本机调度状态（`local/`）：按键代次与命令租约、单飞初始化（共享成功/失败/panic/超时，名额随初始化任务存活）、FIFO 有界准入、单调时间有界期限（每键一条，续期替换）与旧代复核 | [`peri-swarm/src/actor/service/local/mod.rs`](../../peri-swarm/src/actor/service/local/mod.rs)、[`peri-swarm/src/actor/service/local/entry.rs`](../../peri-swarm/src/actor/service/local/entry.rs)、[`peri-swarm/src/actor/service/local/init.rs`](../../peri-swarm/src/actor/service/local/init.rs)、[`peri-swarm/src/actor/service/local/idle.rs`](../../peri-swarm/src/actor/service/local/idle.rs)、[`peri-swarm/src/actor/service/local/admission.rs`](../../peri-swarm/src/actor/service/local/admission.rs) |
| 共享退役规则：`RetirementBlockers` 的阻断矩阵、`RetirementOutcome`（`Retired`/`Blocked`/`StopUnconfirmed`）、四种关闭原因、停止证明完整性；空闲关闭前经 `session/bg-tasks` 向宿主核对后台任务（跨 crate 契约见下节）；Mini 空闲/删除/进程退出与 Cluster `on_sleep`/`on_destroy` 共用 | [`peri-swarm/src/actor/service/retirement.rs`](../../peri-swarm/src/actor/service/retirement.rs)、[`peri-swarm/src/actor/runtime/tasks.rs`](../../peri-swarm/src/actor/runtime/tasks.rs) |
| 活动凭证：commit/turn/approval/stop-write/subscription 分类计数、释放通知与空闲续期 hook | [`peri-swarm/src/actor/service/activity.rs`](../../peri-swarm/src/actor/service/activity.rs) |
| Vault 会话装配与会话 owner 对账 | [`peri-swarm/src/actor/service/vault_sessions.rs`](../../peri-swarm/src/actor/service/vault_sessions.rs)、[`peri-swarm/src/actor/vault_host.rs`](../../peri-swarm/src/actor/vault_host.rs) |
| `actor::swarm`（Rivet actor：`ACTOR_NAME`、key `["agent", logicalId]`；`Submit`/`Create` 只返回受理回执，`RivetHandoff` 在 action reply 后用 `wait_until` 执行 turn；`/events` 由 `ActiveSubscription` 编码内层 SSE；`on_sleep`/`on_destroy` 只转发共享退役规则，未确认的停止不报告为成功） | [`peri-swarm/src/actor/swarm.rs`](../../peri-swarm/src/actor/swarm.rs)、[`peri-swarm/src/actor/swarm/session_actions.rs`](../../peri-swarm/src/actor/swarm/session_actions.rs) |
| ACP 子进程生命周期、`session/new` 参数与 MCP 注入 | [`peri-swarm/src/actor/runtime.rs`](../../peri-swarm/src/actor/runtime.rs)、[`peri-swarm/src/actor/runtime/session_open.rs`](../../peri-swarm/src/actor/runtime/session_open.rs)、[`peri-swarm/src/actor/runtime/host_open.rs`](../../peri-swarm/src/actor/runtime/host_open.rs) |
| 历史恢复、子线程读取、spawn guard | [`peri-swarm/src/actor/runtime/history.rs`](../../peri-swarm/src/actor/runtime/history.rs)、[`peri-swarm/src/actor/runtime/subagents.rs`](../../peri-swarm/src/actor/runtime/subagents.rs)、[`peri-swarm/src/actor/runtime/spawn_guard.rs`](../../peri-swarm/src/actor/runtime/spawn_guard.rs) |
| item 日志：追加、审批结算、帧、ingest、steer、turn 投影 | [`peri-swarm/src/actor/reader.rs`](../../peri-swarm/src/actor/reader.rs)、[`peri-swarm/src/actor/reader/append.rs`](../../peri-swarm/src/actor/reader/append.rs)、[`peri-swarm/src/actor/reader/approvals.rs`](../../peri-swarm/src/actor/reader/approvals.rs)、[`peri-swarm/src/actor/reader/frames.rs`](../../peri-swarm/src/actor/reader/frames.rs)、[`peri-swarm/src/actor/reader/ingest.rs`](../../peri-swarm/src/actor/reader/ingest.rs)、[`peri-swarm/src/actor/reader/steer.rs`](../../peri-swarm/src/actor/reader/steer.rs)、[`peri-swarm/src/actor/reader/turns.rs`](../../peri-swarm/src/actor/reader/turns.rs) |
| ACP 通知 → Swarm item 的纯投影 | [`peri-swarm/src/actor/projection.rs`](../../peri-swarm/src/actor/projection.rs) |
| actor 作用域资源（store、sandbox、session store pool） | [`peri-swarm/src/actor/deployment.rs`](../../peri-swarm/src/actor/deployment.rs) |
| 会话 Vault 装配（preflight / create / start / update / bridge） | [`peri-swarm/src/actor/vault_mount.rs`](../../peri-swarm/src/actor/vault_mount.rs)、[`peri-swarm/src/actor/vault_mount/preflight.rs`](../../peri-swarm/src/actor/vault_mount/preflight.rs)、[`peri-swarm/src/actor/vault_mount/create.rs`](../../peri-swarm/src/actor/vault_mount/create.rs)、[`peri-swarm/src/actor/vault_mount/start.rs`](../../peri-swarm/src/actor/vault_mount/start.rs)、[`peri-swarm/src/actor/vault_mount/update.rs`](../../peri-swarm/src/actor/vault_mount/update.rs)、[`peri-swarm/src/actor/vault_mount/bridge.rs`](../../peri-swarm/src/actor/vault_mount/bridge.rs)、[`peri-swarm/src/actor/vault_mount/config.rs`](../../peri-swarm/src/actor/vault_mount/config.rs) |
| 离线排空屏障（`vault-drain`） | [`peri-swarm/src/actor/vault_drain.rs`](../../peri-swarm/src/actor/vault_drain.rs) |
| Rivet 网关适配器（`rivet` feature；`RivetDispatch` 只做定位、action 编解码与流转发；`submit_input` 返回“已移交”而非终态；actor 流 EOF/读错误补 `gap(transport)`；`RivetSwarmService` 是 `ProductionSwarmService<Arc<RivetDispatch>>` 别名） | [`peri-swarm/src/gateway/rivet_service.rs`](../../peri-swarm/src/gateway/rivet_service.rs)、[`peri-swarm/src/gateway/mod.rs`](../../peri-swarm/src/gateway/mod.rs) |
| turn 生命周期结算：202 前的 `queued` 预留（`reserve_turn`）、开始前失败、终态有界重试与待写终态（`retry_pending_terminal_locked`）、读侧所有权对账（`reconcile_ownerless_turns`）、Mini 启动/退出结算（自由函数 `settle_ownerless_sessions`、目录的 `shutdown_all_and_settle`）；共享规则在 `service::settle_ownerless_turns` | [`peri-swarm/src/actor/service/turns.rs`](../../peri-swarm/src/actor/service/turns.rs)、[`peri-swarm/src/actor/service/host.rs`](../../peri-swarm/src/actor/service/host.rs)、[`peri-swarm/src/actor/service/lifecycle.rs`](../../peri-swarm/src/actor/service/lifecycle.rs)、[`peri-swarm/src/actor/service/directory.rs`](../../peri-swarm/src/actor/service/directory.rs)、[`peri-swarm/src/actor/reader/turns.rs`](../../peri-swarm/src/actor/reader/turns.rs)、[`peri-swarm/src/service/mod.rs`](../../peri-swarm/src/service/mod.rs)、[`peri-swarm/src/bootstrap/modes.rs`](../../peri-swarm/src/bootstrap/modes.rs)、[`peri-swarm/src/bootstrap/launch.rs`](../../peri-swarm/src/bootstrap/launch.rs) |

## 服务端口与实现

| 入口 | 实现文件 |
| --- | --- |
| `service::SwarmService`（HTTP 会话/事件路径的端口；`CreateSessionResult`、`EventSubscription`；`accept_input` 只返回收据，`submit_input` 在 Mini 等终态、在 Cluster 返回已移交） | [`peri-swarm/src/service/mod.rs`](../../peri-swarm/src/service/mod.rs) |
| `service::ProductionSwarmService`（唯一跨会话生产实现：list 叠加、metrics、environments、retrieve 实时沙箱）与 `service::SessionCommands`（按 ID 的会话命令端口、`SessionOverlay`；`open_stream` 可失败） | [`peri-swarm/src/service/production.rs`](../../peri-swarm/src/service/production.rs)、[`peri-swarm/src/service/session_port.rs`](../../peri-swarm/src/service/session_port.rs) |
| 内存 fake（协议与顺序契约） | [`peri-swarm/src/service/in_memory.rs`](../../peri-swarm/src/service/in_memory.rs)、[`peri-swarm/src/service/in_memory_service_ops.rs`](../../peri-swarm/src/service/in_memory_service_ops.rs) |
| 回放、游标解析、孤儿审批结算 | [`peri-swarm/src/service/replay.rs`](../../peri-swarm/src/service/replay.rs) |
| 官方 item 投影与官方翻页语义 | [`peri-swarm/src/service/official_items.rs`](../../peri-swarm/src/service/official_items.rs) |
| 用量聚合（会话 retrieve / metrics 窗口） | [`peri-swarm/src/service/usage.rs`](../../peri-swarm/src/service/usage.rs) |
| 保存 Agent 的解析、校验、冻结快照 | [`peri-swarm/src/service/agents.rs`](../../peri-swarm/src/service/agents.rs)、[`peri-swarm/src/service/session_agent.rs`](../../peri-swarm/src/service/session_agent.rs) |
| environments / files / templates / automations / subagents | [`peri-swarm/src/service/environments.rs`](../../peri-swarm/src/service/environments.rs)、[`peri-swarm/src/service/templates.rs`](../../peri-swarm/src/service/templates.rs)、[`peri-swarm/src/service/automations.rs`](../../peri-swarm/src/service/automations.rs)、[`peri-swarm/src/service/automation_agent.rs`](../../peri-swarm/src/service/automation_agent.rs)、[`peri-swarm/src/service/subagents.rs`](../../peri-swarm/src/service/subagents.rs) |
| 会话 Vault 绑定 | [`peri-swarm/src/service/session_vaults.rs`](../../peri-swarm/src/service/session_vaults.rs) |

## 持久化（store）

| 入口 | 实现文件 |
| --- | --- |
| `store::SwarmStore` / `SwarmStateStore` 端口、页与错误映射 | [`peri-swarm/src/store/mod.rs`](../../peri-swarm/src/store/mod.rs) |
| PostgreSQL 状态库（schema v4、迁移、advisory lock） | [`peri-swarm/src/store/postgres/mod.rs`](../../peri-swarm/src/store/postgres/mod.rs)、[`peri-swarm/src/store/postgres/schema.rs`](../../peri-swarm/src/store/postgres/schema.rs) |
| Mini 进程锁（专用连接、`pg_try_advisory_lock`、失联退出） | [`peri-swarm/src/store/postgres/process_lock.rs`](../../peri-swarm/src/store/postgres/process_lock.rs) |
| 会话行、turn、item 读写 | [`peri-swarm/src/store/postgres/session.rs`](../../peri-swarm/src/store/postgres/session.rs)、[`peri-swarm/src/store/postgres/turn.rs`](../../peri-swarm/src/store/postgres/turn.rs)、[`peri-swarm/src/store/postgres/item.rs`](../../peri-swarm/src/store/postgres/item.rs) |
| 注册表（Agent / 模板 / 自动化） | [`peri-swarm/src/store/postgres/agents.rs`](../../peri-swarm/src/store/postgres/agents.rs)、[`peri-swarm/src/store/postgres/templates.rs`](../../peri-swarm/src/store/postgres/templates.rs)、[`peri-swarm/src/store/postgres/automations.rs`](../../peri-swarm/src/store/postgres/automations.rs) |
| Vault 存储、挂载、换钥 | [`peri-swarm/src/store/postgres/vaults.rs`](../../peri-swarm/src/store/postgres/vaults.rs)、[`peri-swarm/src/store/postgres/vault_mounts.rs`](../../peri-swarm/src/store/postgres/vault_mounts.rs)、[`peri-swarm/src/store/postgres/vault_rekey.rs`](../../peri-swarm/src/store/postgres/vault_rekey.rs) |
| 编解码与 SQL 常量 | [`peri-swarm/src/store/postgres/codec.rs`](../../peri-swarm/src/store/postgres/codec.rs)、[`peri-swarm/src/store/postgres/sql.rs`](../../peri-swarm/src/store/postgres/sql.rs) |
| 内存 store（含 v3 注册表子状态） | [`peri-swarm/src/store/memory.rs`](../../peri-swarm/src/store/memory.rs)、[`peri-swarm/src/store/memory_v3.rs`](../../peri-swarm/src/store/memory_v3.rs) |
| Vault 服务与加密（路由背后的领域实现） | [`peri-swarm/src/vaults/service.rs`](../../peri-swarm/src/vaults/service.rs)、[`peri-swarm/src/vaults/session.rs`](../../peri-swarm/src/vaults/session.rs)、[`peri-swarm/src/vaults/crypto.rs`](../../peri-swarm/src/vaults/crypto.rs)、[`peri-swarm/src/vaults/validation.rs`](../../peri-swarm/src/vaults/validation.rs)、[`peri-swarm/src/vaults/snapshot.rs`](../../peri-swarm/src/vaults/snapshot.rs)、[`peri-swarm/src/vaults/limits.rs`](../../peri-swarm/src/vaults/limits.rs) |

**Mini 进程锁**：Mini 在 bind 之后、`Stores::open` 之前，用一条**专用**（非 pool）连接在
状态库上执行 `pg_try_advisory_lock(8099005302130044214)`（ASCII `periswm6` 按大端折叠为 i64；
单键 advisory lock 与 schema 的双 int 键空间不重叠）。第二个进程返回
`BootstrapError::DuplicateInstance`，其中的 target 是脱敏的 `postgres://host:port/db`。
锁是会话级：关闭连接即释放，不建表、不改 schema。启动顺序是「取得锁 → 5s 接管宽限 →
打开双库 → `settle_ownerless_sessions` 结算上一宿主 → 开始服务」：拿不到锁不结算，
settle 失败以 `BootstrapError::StaleTurnSettlement` 关闭 stores 退出。宽限后与开库后各检查一次
锁会话；启动结算与锁失联竞速，失锁即中止结算并关库退出。宽限用于覆盖上一宿主的
失联排空窗口，是有界缓解，不是 fencing lease。正常退出时 runner 先 cancel gateway/scheduler
并 drain，再 `host_stop`（`shutdown_all_and_settle` 有界结算），最后才 cancel monitor 释放锁，
随后 `Stores::close`。monitor 每 1s 执行 `SELECT 1`（10s 预算，检测上限约 11s）；失联即退出
必要任务，由 `TaskSet` 监督转为进程失败并排空。Cluster 允许多副本，不加此锁。

advisory lock 是会话状态：事务池（PgBouncer `pool_mode=transaction`）不保证同一条服务端会话
跨语句保持，该部署方式**未验证**，需要直连或 session 模式连接。锁只防误启，不证明旧宿主的
外部工具已经退出；切换模式仍须停旧宿主并核对停止证明。

## 关键跨 crate 落点

| 契约 | 实现文件 |
| --- | --- |
| ACP `session/new` 的 MCP `_meta` 消费：`peri.openai.defer_loading`、`peri.openai.allowed_tools`（`ToolAllowlist::parse`）、`workspace` 固定名 | [`peri-acp/src/host/requests/session_mcp_setup.rs`](../../peri-acp/src/host/requests/session_mcp_setup.rs) |
| 工具桥准入：`allowed_tools` 在 bridge 构造前排除工具并留同义复核；`defer_loading:false` 的 declared-direct；`mcp.tool_policy` 日志含 `session_id`、server label、`declared` 形状、`discovered`/`admitted` 计数、被排除的原始工具名（最多 32 个）与未命中的声明名，不含 headers/凭据 | [`peri-middlewares/src/mcp/tool_bridge.rs`](../../peri-middlewares/src/mcp/tool_bridge.rs) |
| 池侧读取 per-server 策略（`configs` 是唯一合并事实） | [`peri-middlewares/src/mcp/client/queries.rs`](../../peri-middlewares/src/mcp/client/queries.rs) |
| `allowed_tools` 形状与语义的**唯一**解析权威（含 `read_only_unavailable`） | [`peri-acp-types/src/mcp_tool_policy.rs`](../../peri-acp-types/src/mcp_tool_policy.rs) |
| 能力协商名：`peri.tokenStats`、`peri.usageCoverage` 与 `tokensReported` 消费规则 | [`peri-acp-types/src/peri_caps.rs`](../../peri-acp-types/src/peri_caps.rs) |
| ACP `session/bg-tasks` → Swarm 空闲退役：ACP 返回宿主未结算任务，Swarm 只在缓存的 `pendingTasks` 非零时探测；探测结果不得覆盖更新的 turn 快照，停止未确认不得报告为成功（ARC-HOST-SHUTDOWN-001） | [`peri-acp/src/host/requests/session_lifecycle.rs`](../../peri-acp/src/host/requests/session_lifecycle.rs)、[`peri-swarm/src/actor/service/retirement.rs`](../../peri-swarm/src/actor/service/retirement.rs) |
| `usage_update._meta` 数值样本与 `tokensReported=false` 收据的发送点 | [`peri-acp/src/event/mapper.rs`](../../peri-acp/src/event/mapper.rs) |
| 会话库 facade / 关闭权（`SessionResources`） | [`peri-acp-types/src/session_resources/session_resources.rs`](../../peri-acp-types/src/session_resources/session_resources.rs) |

## 接入文档与示例

| 入口 | 位置 |
| --- | --- |
| 外部 Agent 接入参考（状态派生、恢复、关联字段、多会话观察） | [`docs/reference/swarm-agent-integration.md`](../reference/swarm-agent-integration.md) |
| 官方 TypeScript SDK 的恢复与跨会话观察示例 | [`examples/swarm-mini-ops`](../../examples/swarm-mini-ops/README.md) |

## 测试地图

`peri-swarm/tests/it/main.rs` 是集成测试 crate 根；多数套件走真实 axum router + 内存
service/store；`state_store_*`、`rivet_actor_*` 的部分用例与真实 provider 链路需要外部依赖。

| 套件 | 覆盖 |
| --- | --- |
| `http_contract_test.rs`（+ `http_contract/idempotency_keys.rs`、`official_cancel.rs`） | Bearer/契约/Beta 门禁、错误信封、输入幂等与冲突、取消 |
| `streaming_test.rs` | SSE 帧（`item`/`turn`/`gap`/`heartbeat`）、三种游标对账、`Last-Event-ID`、`gap` 终止 |
| `session_resources_test.rs`（+ `flow.rs`、`update.rs`、`usage.rs`） | sessions list/update/delete、turns list/retrieve、未映射资源 404、turn 错误与用量 |
| `session_agent_projection_test.rs` | 同一 `SessionAgentResource` 在 create/retrieve/list/update 的投影 |
| `items_pagination_test.rs`、`items_official_pagination_test.rs` | 原始 item 分页、官方 `CursorPage` 翻页、`nextCursor` 边界 |
| `subagents_test.rs` | 子线程 list/retrieve（真实 Peri SQLite 会话树） |
| `mcp_injection_test.rs` | `agent.tools` → ACP `session/new.mcpServers` 的真实握手、headers 与发现 |
| `openai_hosted_test.rs`、`openai_hosted_lifecycle_test.rs` | hosted 环境绑定、`workspace` 注入、重附着不重启沙箱 |
| `openai_environments_test.rs`、`openai_environments_read_test.rs`、`openai_environments_files_test.rs`、`openai_environments_delete_test.rs` | environments create/list/retrieve/files/DELETE 与错误映射 |
| `session_vaults.rs`（+ `agent_guard.rs`、`bridge.rs`、`recovery.rs`） | 会话 Vault 装配、审批/恢复边界 |
| `http_vaults_test.rs`、`state_store_vaults_test.rs` | Vault 公开投影、门禁、分页、写只读秘密不入响应 |
| `http_agents_test.rs`（+ `session_agent.rs`、`no_agents.rs`）、`http_templates_test.rs`、`http_automations_test.rs`（+ `saved_agent.rs`）、`http_route_precedence_test.rs` | 保存 Agent / 模板 / 自动化契约、静态段优先级、405 信封 |
| `state_store_test.rs`、`state_store_agent_sessions_test.rs`、`state_store_failure_test.rs`、`state_store_none_delete_test.rs` | 双 PostgreSQL 库、保存 Agent 快照跨库重开、失败路径（`#[ignore]`，需 DSN） |
| `actor_runtime_test.rs`（+ `creation.rs`、`delivery.rs`、`messaging.rs`、`interrupted.rs`、`lifecycle.rs`、`settlement.rs`、`swarm_p3_acceptance_test.rs`、`swarm_p3_host_replacement_test.rs`、`swarm_p4_idle_test.rs`） | 进程内 ACP 端到端：首轮、追问、steer、取消隔离、重连与分页；`interrupted.rs` 覆盖丢失宿主的同键 tombstone、新键恢复（旧 turn failed、新 turn 执行）、关联 id 与 list/retrieve 活 turn 差异；`lifecycle.rs` 覆盖 202 的 `queued` 预留、单行复用与宿主丢失后的可见性；`settlement.rs` 覆盖 Mini 启动结算上一宿主遗留的 `running`/open turn，以及 `session.error` 对最近一次 failed turn 的投影；P3 子模块覆盖受理提交点、故障矩阵、未启动 turn 的取消与宿主替换时的订阅连续；`swarm_p4_idle_test.rs` 覆盖 Mini 空闲退役与再附着 |
| `swarm_p3_subscription_test.rs`、`swarm_p3_event_contract_test.rs` | 预订阅失败/预算/慢读者/删除与重连；回放+实时拼接、游标固定、gap 原因、未知内层帧透传 |
| `swarm_p4_idle_test.rs` | Mini 真实 ACP 宿主上的空闲退役：到期后 `entries/live==0`、同一身份重新附着且不重放工具、关闭中订阅以 `gap(host_gone)` 结束；休眠后首轮只新增一次模型调用 |
| `swarm_background_idle_test.rs` | Mini 真实 ACP 宿主与后台 fork 子任务：父 turn 取消后独立子任务继续运行，子任务完成且无新输入时，空闲到期经宿主核对后台任务后退役 |
| lib `actor/service/local/*_test.rs`、`retirement_test.rs`、`activity_test.rs` | 受控时间下的代次/租约、单飞初始化、FIFO 准入、空闲期限与旧代复核；阻断矩阵、四种关闭原因与停止证明；engine 两种回调的结局投影（未确认睡眠返回错误、销毁保留 `StopUnconfirmed`）；活动凭证分类计数与释放通知 |
| `rivet_actor_test.rs`（`rivet` feature；+ `rivet_actor_p3_test.rs`、`rivet_actor_replica_test.rs`、`rivet_actor_idle_turn_test.rs`） | 真实 Rivet engine：actor 路由、副本组 attach、空闲回收；P3 子模块逐一验证 `submit_input` 已移交、预建订阅可读首轮、旧取消不命中新 turn、32 活动订阅后第 33 个被拒 |
| `openai_compat_test.rs` | Chat Completions 直通：别名、鉴权改写、SSE 字节转发、开关 |
| `telemetry_test.rs`（`telemetry` feature） | OTLP/HTTP 导出到本地 stub collector；死接收端不阻塞请求与关闭、503 每批只尝试一次、小队列不影响请求、指标标签不含会话/请求 id |
| `sandbox_stub.rs` | 沙箱服务替身（非测试套件） |

外部依赖缺失时相关用例 `#[ignore]` 或显式失败。`PERI_TEST_POSTGRES_URL` 在 peri-swarm 内
只用于每个用例独立 schema 的 store（`store/postgres`）契约测试；`state_store_*` 两库部署
套件需要 `PERI_SWARM_SESSION_STORE` 与 `PERI_SWARM_STATE_STORE`。其中
`state_store_agent_sessions_test` 调用 `required_env_strict()`，变量缺失时**即使走
`--ignored` 也会 panic**；其余用例调用 `required_env()`，打印跳过行后返回。不能把绿色结果
当作数据库覆盖。`store::postgres::process_lock_tests` 的独占用例同样使用
`PERI_TEST_POSTGRES_URL`；双进程入口由同一测试二进制派生 `process_lock_holder_helper`，
命令与断言见 [P1b4 验证](../verification/swarm-65-p0-baseline.md) §13。运行命令与范围见
[testing 标准](../standards/testing.md)。P3 的 engine 逐条结果与未运行项见
[P3 验收记录](../verification/swarm-65-p3-acceptance-events.md)。P4 的 lib/it 计数、空闲与退役
用例及 engine 结果见 [P4 验收记录](../verification/swarm-65-p4-local-scheduling.md)。
