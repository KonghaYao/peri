# peri-swarm 代码索引

更新：2026-12-27

`peri-swarm` 是 HTTP 网关 + 进程内 ACP 宿主。会话与事件路由依赖 `SwarmService` 端口，
替换执行实现不改变这些路径的 HTTP 契约；注册表路由（保存 Agent、模板、自动化）还依赖
`SwarmStore`，注册表未接线时返回 `503 registry_unavailable`
（`peri-swarm/src/http/agents.rs` 的 `state.registry()`、`peri-swarm/src/http/mod.rs` 的
`AppState::registry`）。本页只做定位：字段与错误码以源码和契约测试为准，行为契约见
[Swarm 托管宿主](../design/60-swarm-host.md)、[Mini 与 Cluster 的调度边界](../design/65-swarm-session-scheduling.md)、[托管会话与事件](../design/61-swarm-managed-api.md)、
[环境与 MCP](../design/63-swarm-environments.md)、[注册表与自动化](../design/62-swarm-registry.md)。

[本机启动与恢复](../reference/swarm-mini.md)由 `mise.toml` 中的 `mini` 任务、`mise.mini.toml`、`scripts/mini.py`、`scripts/mini_pg.py` 管理。真实服务验证见 `scripts/verification/swarm_mini.py`。

## 导出入口与实现定位

| 导出入口 | 实现文件 |
| --- | --- |
| `peri-swarm/src/main.rs`（进程入口；统一 telemetry init、`check-config` 分发、`--mini`、`vault-rekey`、`vault-drain`） | [`peri-swarm/src/bootstrap.rs`](../../peri-swarm/src/bootstrap.rs)、[`peri-swarm/src/bootstrap/cli.rs`](../../peri-swarm/src/bootstrap/cli.rs) |
| `bootstrap::BootstrapConfig`、`run`、`run_mini` 与共享启动、双库及模式装配 | [`peri-swarm/src/bootstrap/launch.rs`](../../peri-swarm/src/bootstrap/launch.rs)、[`peri-swarm/src/bootstrap/stores.rs`](../../peri-swarm/src/bootstrap/stores.rs)、[`peri-swarm/src/bootstrap/modes.rs`](../../peri-swarm/src/bootstrap/modes.rs)、[`peri-swarm/src/bootstrap/mini.rs`](../../peri-swarm/src/bootstrap/mini.rs) |
| 网关、Engine、必要任务监督、进程锁监控、信号与排空 | [`peri-swarm/src/bootstrap/ingress.rs`](../../peri-swarm/src/bootstrap/ingress.rs)、[`peri-swarm/src/bootstrap/engine.rs`](../../peri-swarm/src/bootstrap/engine.rs)、[`peri-swarm/src/bootstrap/supervise.rs`](../../peri-swarm/src/bootstrap/supervise.rs)、[`peri-swarm/src/bootstrap/tasks.rs`](../../peri-swarm/src/bootstrap/tasks.rs)、[`peri-swarm/src/bootstrap/signal.rs`](../../peri-swarm/src/bootstrap/signal.rs) |
| `peri-swarm/src/config_check/`（只读预检：`CheckReport` 稳定 schema、文本/JSON、baseline 对比、`--probe` 只读探测；解析失败输出最小 `config.parse` 报告） | [`peri-swarm/src/config_check/mod.rs`](../../peri-swarm/src/config_check/mod.rs)、[`peri-swarm/src/config_check/report.rs`](../../peri-swarm/src/config_check/report.rs)、[`peri-swarm/src/config_check/probe.rs`](../../peri-swarm/src/config_check/probe.rs) |
| `peri-swarm/src/config.rs`（`SwarmConfig::from_env`、bind/鉴权/SSE 心跳/沙箱开关；Mini 空闲秒数 `PERI_SWARM_SESSION_IDLE_SECS`，默认 300，`0` 关闭） | [`peri-swarm/src/config.rs`](../../peri-swarm/src/config.rs)、[`peri-swarm/src/config_vaults.rs`](../../peri-swarm/src/config_vaults.rs)、[`peri-swarm/src/config_automations.rs`](../../peri-swarm/src/config_automations.rs) |
| `peri-swarm/src/config_artifacts.rs`（artifacts 后端配置：`PERI_SWARM_ARTIFACT_*`、`fs`/`s3` 解析、凭据变量间接读取；未设置 `BACKEND` 时 artifacts 关闭） | [`peri-swarm/src/config_artifacts.rs`](../../peri-swarm/src/config_artifacts.rs) |
| `peri-swarm/src/bootstrap_vaults.rs`（Vault 维护子命令与网关 TLS 包装） | [`peri-swarm/src/bootstrap_vaults/tls.rs`](../../peri-swarm/src/bootstrap_vaults/tls.rs) |
| `peri-swarm/src/lib.rs`（公共重导出与 feature 边界） | [`peri-swarm/src/lib.rs`](../../peri-swarm/src/lib.rs) |

## Feature 组合

`full = ["rivet", "telemetry"]` 是默认值。`rivet` 控制 Cluster 调度器与 Engine 装配并启用
`artifacts-s3`（S3 兼容 blob 后端），`telemetry` 只控制 OTLP。四种组合都由 [`scripts/check-swarm-features.sh`](../../scripts/check-swarm-features.sh)
编译 `--all-targets` 并断言正常依赖图。

| 组合 | 默认模式 | Cluster 调度 | OTLP |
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
`CONTRACT_VERSION` 当前为 `"2"`；`x-peri-swarm-expect` 只接受 `2`，不匹配返回 `409 unsupported_contract`
（普通路由 `details` 为 `{received, supported}`、`supported:"2"`；`/v1/vaults*` 用 Vault 错误信封，
`details` 为 `{}` 且不回显收到的头值）。

| 入口 | 实现文件 |
| --- | --- |
| `peri-swarm/src/http/mod.rs`（`build_router`、`CONTRACT_VERSION`、`CONTRACT_HEADER`、`EXPECT_HEADER`、`MAX_BODY_BYTES`） | [`peri-swarm/src/http/mod.rs`](../../peri-swarm/src/http/mod.rs) |
| `http::auth::guard`（Bearer、`x-peri-swarm-expect`、Beta、Vault 请求目标门禁） | [`peri-swarm/src/http/auth.rs`](../../peri-swarm/src/http/auth.rs) |
| `http::error`（错误信封、`status_for`、Vault 信封投影、axum rejection 映射） | [`peri-swarm/src/http/error.rs`](../../peri-swarm/src/http/error.rs) |
| turn 与子线程历史的查询、转交、读取、投影 | [HTTP](../../peri-swarm/src/http/history.rs) · [查询类型](../../peri-swarm/src/domain/history.rs) · [读取](../../peri-swarm/src/actor/runtime/subagents/history.rs) · [投影](../../peri-swarm/src/service/subagents/history.rs) |
| 会话、事件、items、turns、subagents、metrics、environments handlers | [`peri-swarm/src/http/handlers.rs`](../../peri-swarm/src/http/handlers.rs) |
| SSE 编码（`create_response`、`event_response`、`event_stream`、heartbeat/gap） | [`peri-swarm/src/http/sse.rs`](../../peri-swarm/src/http/sse.rs) |
| 请求解析入口（create/update body、`resolve_logical_id`、`resolve_create_agent`） | [`peri-swarm/src/http/request.rs`](../../peri-swarm/src/http/request.rs) |
| `POST /events` 与官方事件信封（message / cancel / approval result / elicitation result） | [`peri-swarm/src/http/request/events.rs`](../../peri-swarm/src/http/request/events.rs) |
| MCP 工具声明规范化、transport、`require_approval`、`allowed_tools`、`defer_loading` | [`peri-swarm/src/http/request/mcp.rs`](../../peri-swarm/src/http/request/mcp.rs) |
| 列表窗口、游标、`Idempotency-Key`、`Last-Event-ID` | [`peri-swarm/src/http/request/pages.rs`](../../peri-swarm/src/http/request/pages.rs) |
| `metadata` / `prompt_cache_options` 解析 | [`peri-swarm/src/http/request/metadata.rs`](../../peri-swarm/src/http/request/metadata.rs) |
| environments / files / workspace 路径解析 | [`peri-swarm/src/http/request/environments.rs`](../../peri-swarm/src/http/request/environments.rs) |
| 会话 artifacts REST 路由（`list_artifacts` / `get_artifact` / `delete_artifact` / `get_artifact_content`；无 upload 路由） | [`peri-swarm/src/http/artifacts.rs`](../../peri-swarm/src/http/artifacts.rs) |
| 内部 artifacts MCP 端点（`POST /v1/internal/artifacts/mcp`、按会话 token 门禁、`upload_artifact` 参数校验与错误输出） | [`peri-swarm/src/http/internal_artifacts.rs`](../../peri-swarm/src/http/internal_artifacts.rs) |
| 会话的 Vault 挂载意图与网络限制 | [`peri-swarm/src/http/session_vaults.rs`](../../peri-swarm/src/http/session_vaults.rs) |
| 保存的 Agent 路由与 `method_not_allowed` | [`peri-swarm/src/http/agents.rs`](../../peri-swarm/src/http/agents.rs)、[`peri-swarm/src/http/agent_request.rs`](../../peri-swarm/src/http/agent_request.rs) |
| 环境模板路由与严格解析 | [`peri-swarm/src/http/templates.rs`](../../peri-swarm/src/http/templates.rs)、[`peri-swarm/src/http/template_request.rs`](../../peri-swarm/src/http/template_request.rs) |
| 自动化路由、暂停/恢复、invocation | [`peri-swarm/src/http/automations.rs`](../../peri-swarm/src/http/automations.rs)、[`peri-swarm/src/http/automation_request.rs`](../../peri-swarm/src/http/automation_request.rs) |
| Vault REST 路由与手工字段校验 | [`peri-swarm/src/http/vaults.rs`](../../peri-swarm/src/http/vaults.rs)、[`peri-swarm/src/http/vault_request.rs`](../../peri-swarm/src/http/vault_request.rs) |
| OpenAI 直通（`/v1/chat/completions`、`/v1/models`，opt-in） | [`peri-swarm/src/http/openai.rs`](../../peri-swarm/src/http/openai.rs)；槽位投影 [`peri-swarm/src/config/profile_slots.rs`](../../peri-swarm/src/config/profile_slots.rs) |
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
| `domain::artifact`（`OfficialArtifact`、`ArtifactRow`、`ArtifactsWindow`；上传名称/来源/元数据与幂等键边界） | [`peri-swarm/src/domain/artifact.rs`](../../peri-swarm/src/domain/artifact.rs) |
| `domain::agents` / `environment_template` / `automation`（注册表资源） | [`peri-swarm/src/domain/agents.rs`](../../peri-swarm/src/domain/agents.rs)、[`peri-swarm/src/domain/environment_template.rs`](../../peri-swarm/src/domain/environment_template.rs)、[`peri-swarm/src/domain/automation.rs`](../../peri-swarm/src/domain/automation.rs) |
| 通用分页、资源 id、workspace 路径、patch 三态 | [`peri-swarm/src/domain/page.rs`](../../peri-swarm/src/domain/page.rs)、[`peri-swarm/src/domain/resource_id.rs`](../../peri-swarm/src/domain/resource_id.rs)、[`peri-swarm/src/domain/workspace.rs`](../../peri-swarm/src/domain/workspace.rs)、[`peri-swarm/src/domain/patch.rs`](../../peri-swarm/src/domain/patch.rs) |
| `domain::event` / `session_resource`（流事件与官方资源壳） | [`peri-swarm/src/domain/event.rs`](../../peri-swarm/src/domain/event.rs)、[`peri-swarm/src/domain/session_resource.rs`](../../peri-swarm/src/domain/session_resource.rs) |

## 会话调度（dispatch）

按会话 ID 转交的操作都经 `dispatch::SessionCommands`，跨会话逻辑由生产服务处理。
`service::SessionCommands` 与 `actor::service::LocalSessionDirectory` 保持兼容导出。
启用 `rivet` 后，`gateway` 和 `actor::swarm` 分别重导出 Cluster 模块和其中的 actor。
Automation 的定时触发与投递租约由 `scheduler/` 独立负责。

| 入口 | 实现文件 |
| --- | --- |
| `SessionCommands`、`SessionOverlay` 与可失败的 `open_stream` 预订阅 | [`peri-swarm/src/dispatch/mod.rs`](../../peri-swarm/src/dispatch/mod.rs)、[`peri-swarm/src/dispatch/port.rs`](../../peri-swarm/src/dispatch/port.rs) |
| Mini 的 `LocalSessionDirectory`、`LocalOptions`、`LocalStats`。短锁查找与发布，按代次移除，关闭时停止准入并核对未完成项 | [`peri-swarm/src/dispatch/local/mod.rs`](../../peri-swarm/src/dispatch/local/mod.rs)、[`peri-swarm/src/dispatch/local/directory.rs`](../../peri-swarm/src/dispatch/local/directory.rs) |
| Mini 按键的命令租约、关闭权和重新寻址。冷键 FIFO 按不同键计数，同键合并等待，取消或超时归还名额 | [`peri-swarm/src/dispatch/local/entry.rs`](../../peri-swarm/src/dispatch/local/entry.rs)、[`peri-swarm/src/dispatch/local/admission.rs`](../../peri-swarm/src/dispatch/local/admission.rs) |
| Mini 单调时间期限，每键一条，续期替换，删除撤销，到期后有界并发复核 | [`peri-swarm/src/dispatch/local/idle.rs`](../../peri-swarm/src/dispatch/local/idle.rs) |
| Cluster 的 `RivetDispatch` 负责定位、action 编解码和内层 SSE 转发。列表只探测已有 actor。`RivetSwarmService` 是 `ProductionSwarmService<Arc<RivetDispatch>>` 的别名 | [`peri-swarm/src/dispatch/cluster/mod.rs`](../../peri-swarm/src/dispatch/cluster/mod.rs)、[`peri-swarm/src/dispatch/cluster/client.rs`](../../peri-swarm/src/dispatch/cluster/client.rs) |
| Cluster 的 `SwarmActor` 按 `["agent", logicalId]` 核对路由。同步首轮在 action 中等待，异步 turn 先保活再移交 `wait_until`。`on_sleep` 和 `on_destroy` 转发给共享退役逻辑 | [`peri-swarm/src/dispatch/cluster/actor.rs`](../../peri-swarm/src/dispatch/cluster/actor.rs)、[`peri-swarm/src/dispatch/cluster/actor/session_actions.rs`](../../peri-swarm/src/dispatch/cluster/actor/session_actions.rs) |
| Cluster 的 `/events` 内层帧读写、游标与 gap。异常 EOF 或传输失败由客户端以 `gap(transport)` 结束 | [`peri-swarm/src/dispatch/wire.rs`](../../peri-swarm/src/dispatch/wire.rs)、[`peri-swarm/src/dispatch/cluster/client.rs`](../../peri-swarm/src/dispatch/cluster/client.rs) |

## 执行运行时（actor）

- `actor/runtime/tasks.rs` 读取宿主的未结项数量及 `retained` 标志。`actor/service/retirement.rs` 在空闲回收前复查；成功确认空闲后短期租约复用结果，探测失败不合成 `pendingBackground=1`，在重试预算内独立阻断并指数退避，连续失败达上限后升级关闭/刷新宿主。任务数为零时，仍需保留存在在线收件责任或无法确认可关闭的实例。
- `actor/reader/frames.rs` 把本轮完成文本交给 `actor/reader/append.rs`。存储暂时不可用时按会话和原序号读回，逐行核对相同输出。确认未写入才按原身份补投一次。读取失败、内容冲突或无法证实成功时保留明确错误。回归用例见 `actor/reader_broadcast_test.rs`。

- `bootstrap/modes.rs` 显式选择 `actor/runtime/capabilities.rs` 中的部署策略。启动和重附着共用 `actor/runtime/host_open.rs`。Cron 活动查询参与 `actor/service/retirement.rs` 的 Mini 空闲退役检查。
- `actor/runtime/incoming.rs` 接收宿主请求，`domain/elicitation.rs` 约束 AskUserQuestion 表单与回复。标准 `session/update` 的 running / idle 由 `actor/projection.rs` 匹配根会话、执行身份和回合。

`actor` 装配 `peri-acp` 运行时（`actor/runtime/` 打开进程内 ACP 宿主并做
`session/resume` 重附着）；`projection` 是纯 JSON 映射，`reader` 负责追加持久化与广播。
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
| 受理与移交：`PreparedInput` 的可撤销准备、收据 insert 提交点、用户条目与 turn 预留、`handoff.run/hand_off`；`TurnJob` 的 claim → slot → `_peri/attempt` → terminal；等待期释放 slot 但保留 Turn；Mini `LocalHandoff` 与测试 `ManualHandoff` | [`peri-swarm/src/actor/service/commit.rs`](../../peri-swarm/src/actor/service/commit.rs)、[`peri-swarm/src/actor/service/handoff.rs`](../../peri-swarm/src/actor/service/handoff.rs)、[`peri-swarm/src/actor/service/turn_job.rs`](../../peri-swarm/src/actor/service/turn_job.rs) |
| 控制归属：`TurnGate` 的准入/steer 锁、运行 slot、取消目标绑定与未启动 turn 的取消；等待期 cancel 在准入锁内立即关闭原 Turn 并持有 steer/准入锁直到 `session/cancel` 入队；等待期 steer 以 open Turn 为判据；旧目标的控制命令不命中新 turn | [`peri-swarm/src/actor/service/control.rs`](../../peri-swarm/src/actor/service/control.rs)、[`peri-swarm/src/actor/service/turns.rs`](../../peri-swarm/src/actor/service/turns.rs) |
| 每会话 SSE 订阅：通道代次与结束信号（删除/宿主替换/休眠明确 `gap` + EOF）、每会话活动订阅预算（默认 32，超限 503 `subscription_budget_exhausted`）、可失败预订阅与游标回放 | [`peri-swarm/src/actor/service/subscription.rs`](../../peri-swarm/src/actor/service/subscription.rs) |
| 传输无关的事件拼接：backlog/live 按持久 `seq` 去重、单次 `gap`、heartbeat 只报告 tail；actor 内层与公开 SSE 共用 | [`peri-swarm/src/stream.rs`](../../peri-swarm/src/stream.rs) |
| 共享 `SessionFactory` 决定进程与单次激活的资源范围。`Activation` 核对恢复事实，`InitGate` 合并初始化并分别限制每个调用者的等待时间，`HostAdmission` 注入冷键准入策略 | [`peri-swarm/src/actor/service/factory.rs`](../../peri-swarm/src/actor/service/factory.rs)、[`peri-swarm/src/actor/service/activation.rs`](../../peri-swarm/src/actor/service/activation.rs)、[`peri-swarm/src/actor/service/init.rs`](../../peri-swarm/src/actor/service/init.rs) |
| 共享退役规则：`RetirementBlockers` 的阻断矩阵、`RetirementOutcome`（`Retired`/`Blocked`/`StopUnconfirmed`）、四种关闭原因、停止证明完整性；空闲关闭前经 `session/bg-tasks` 向宿主核对后台任务（跨 crate 契约见下节）；Mini 空闲/删除/进程退出与 Cluster `on_sleep`/`on_destroy` 共用 | [`peri-swarm/src/actor/service/retirement.rs`](../../peri-swarm/src/actor/service/retirement.rs)、[`peri-swarm/src/actor/runtime/tasks.rs`](../../peri-swarm/src/actor/runtime/tasks.rs) |
| 活动凭证：commit/turn/approval/stop-write/subscription 分类计数、释放通知与空闲续期 hook | [`peri-swarm/src/actor/service/activity.rs`](../../peri-swarm/src/actor/service/activity.rs) |
| Vault 会话装配与会话 owner 对账 | [`peri-swarm/src/actor/service/vault_sessions.rs`](../../peri-swarm/src/actor/service/vault_sessions.rs)、[`peri-swarm/src/actor/vault_host.rs`](../../peri-swarm/src/actor/vault_host.rs) |
| 进程内 ACP 宿主生命周期、`session/new` 参数与 MCP 注入 | [`peri-swarm/src/actor/runtime.rs`](../../peri-swarm/src/actor/runtime.rs)、[`peri-swarm/src/actor/runtime/session_open.rs`](../../peri-swarm/src/actor/runtime/session_open.rs)、[`peri-swarm/src/actor/runtime/host_open.rs`](../../peri-swarm/src/actor/runtime/host_open.rs) |
| 历史恢复、子线程读取、spawn guard | [`peri-swarm/src/actor/runtime/history.rs`](../../peri-swarm/src/actor/runtime/history.rs)、[`peri-swarm/src/actor/runtime/subagents.rs`](../../peri-swarm/src/actor/runtime/subagents.rs)、[`peri-swarm/src/actor/runtime/spawn_guard.rs`](../../peri-swarm/src/actor/runtime/spawn_guard.rs) |
| item 日志：追加、审批结算、帧、ingest、steer、turn 投影、Attempt 采纳/结束/等待/恢复 | [`peri-swarm/src/actor/reader.rs`](../../peri-swarm/src/actor/reader.rs)、[`peri-swarm/src/actor/reader/append.rs`](../../peri-swarm/src/actor/reader/append.rs)、[`peri-swarm/src/actor/reader/approvals.rs`](../../peri-swarm/src/actor/reader/approvals.rs)、[`peri-swarm/src/actor/reader/frames.rs`](../../peri-swarm/src/actor/reader/frames.rs)、[`peri-swarm/src/actor/reader/ingest.rs`](../../peri-swarm/src/actor/reader/ingest.rs)、[`peri-swarm/src/actor/reader/steer.rs`](../../peri-swarm/src/actor/reader/steer.rs)、[`peri-swarm/src/actor/reader/turns.rs`](../../peri-swarm/src/actor/reader/turns.rs)、[`peri-swarm/src/actor/reader/attempts.rs`](../../peri-swarm/src/actor/reader/attempts.rs) |
| ACP 通知 → Swarm item 的纯投影（`RunKind::{Execution,Queued,Continuation}`、`pendingContinuation` 缺失按 `false` 并告警） | [`peri-swarm/src/actor/projection.rs`](../../peri-swarm/src/actor/projection.rs) |
| actor 作用域资源（store、sandbox、session store pool） | [`peri-swarm/src/actor/deployment.rs`](../../peri-swarm/src/actor/deployment.rs) |
| 会话 Vault 装配（preflight / create / start / update / bridge） | [`peri-swarm/src/actor/vault_mount.rs`](../../peri-swarm/src/actor/vault_mount.rs)、[`peri-swarm/src/actor/vault_mount/preflight.rs`](../../peri-swarm/src/actor/vault_mount/preflight.rs)、[`peri-swarm/src/actor/vault_mount/create.rs`](../../peri-swarm/src/actor/vault_mount/create.rs)、[`peri-swarm/src/actor/vault_mount/start.rs`](../../peri-swarm/src/actor/vault_mount/start.rs)、[`peri-swarm/src/actor/vault_mount/update.rs`](../../peri-swarm/src/actor/vault_mount/update.rs)、[`peri-swarm/src/actor/vault_mount/bridge.rs`](../../peri-swarm/src/actor/vault_mount/bridge.rs)、[`peri-swarm/src/actor/vault_mount/config.rs`](../../peri-swarm/src/actor/vault_mount/config.rs) |
| 离线排空屏障（`vault-drain`） | [`peri-swarm/src/actor/vault_drain.rs`](../../peri-swarm/src/actor/vault_drain.rs) |
| turn 的 `queued` 预留、开始前失败、终态重试、D4 等待/续跑/结算分流：`adopt_attempt` / `finish_attempt` / `cancel_waiting_turn` / `rehydrate_open_turn`；`settle_lost_turn_rows` 只把 `queued` 置 `failed`，`in_progress`→`waiting`，`waiting` 保持；恢复分类 `classify_recovery` / `fail_waiting_recovery`；等待期不产生新的官方 Turn 事件，终态延后；Mini 启动与关闭按同一分流结算 | [`peri-swarm/src/actor/reader/attempts.rs`](../../peri-swarm/src/actor/reader/attempts.rs)、[`peri-swarm/src/actor/reader/turns.rs`](../../peri-swarm/src/actor/reader/turns.rs)、[`peri-swarm/src/service/settlement.rs`](../../peri-swarm/src/service/settlement.rs)、[`peri-swarm/src/actor/runtime/recovery_result.rs`](../../peri-swarm/src/actor/runtime/recovery_result.rs)、[`peri-swarm/src/actor/service/turns.rs`](../../peri-swarm/src/actor/service/turns.rs)、[`peri-swarm/src/actor/service/lifecycle.rs`](../../peri-swarm/src/actor/service/lifecycle.rs)、[`peri-swarm/src/service/mod.rs`](../../peri-swarm/src/service/mod.rs) |

## 服务端口与实现

| 入口 | 实现文件 |
| --- | --- |
| `service::SwarmService`（HTTP 会话/事件路径的端口；`CreateSessionResult`、`EventSubscription`；`accept_input` 只返回收据，`submit_input` 在 Mini 等终态、在 Cluster 返回已移交） | [`peri-swarm/src/service/mod.rs`](../../peri-swarm/src/service/mod.rs) |
| `service::ProductionSwarmService` 共享列表叠加、metrics、environments 与 retrieve 实时沙箱。单会话操作委派给调度端口 | [`peri-swarm/src/service/production.rs`](../../peri-swarm/src/service/production.rs)、[`peri-swarm/src/dispatch/port.rs`](../../peri-swarm/src/dispatch/port.rs) |
| 内存 fake（协议与顺序契约） | [`peri-swarm/src/service/in_memory.rs`](../../peri-swarm/src/service/in_memory.rs)、[`peri-swarm/src/service/in_memory_service_ops.rs`](../../peri-swarm/src/service/in_memory_service_ops.rs) |
| 回放、游标解析、孤儿审批结算 | [`peri-swarm/src/service/replay.rs`](../../peri-swarm/src/service/replay.rs) |
| 官方 item 投影与官方翻页语义 | [`peri-swarm/src/service/official_items.rs`](../../peri-swarm/src/service/official_items.rs) |
| 用量聚合（会话 retrieve / metrics 窗口） | [`peri-swarm/src/service/usage.rs`](../../peri-swarm/src/service/usage.rs) |
| 保存 Agent 的解析、校验、冻结快照 | [`peri-swarm/src/service/agents.rs`](../../peri-swarm/src/service/agents.rs)、[`peri-swarm/src/service/session_agent.rs`](../../peri-swarm/src/service/session_agent.rs) |
| environments / files / templates / automations / subagents | [`peri-swarm/src/service/environments.rs`](../../peri-swarm/src/service/environments.rs)、[`peri-swarm/src/service/templates.rs`](../../peri-swarm/src/service/templates.rs)、[`peri-swarm/src/service/automations.rs`](../../peri-swarm/src/service/automations.rs)、[`peri-swarm/src/service/automation_agent.rs`](../../peri-swarm/src/service/automation_agent.rs)、[`peri-swarm/src/service/subagents.rs`](../../peri-swarm/src/service/subagents.rs) |
| 会话 Vault 绑定 | [`peri-swarm/src/service/session_vaults.rs`](../../peri-swarm/src/service/session_vaults.rs) |

## 会话 artifacts

显式上传由内部 MCP 工具 `upload_artifact`（`POST /v1/internal/artifacts/mcp`）完成；公开 REST
只有列表、读取、删除与内容读取四条路由，`POST .../artifacts` 返回 `405`。状态库存九列元数据
（`swarm_artifacts`），字节流存 OpenDAL（`fs` 或 `s3` 内容寻址 CAS）。

| 入口 | 实现文件 |
| --- | --- |
| `artifacts::ArtifactService`（`upload` / `list` / `get` / `delete` / `content_head` / `open_content`；SHA-256 CAS、幂等重放与冲突、实时 size stat） | [`peri-swarm/src/artifacts/mod.rs`](../../peri-swarm/src/artifacts/mod.rs) |
| `artifacts::blob`（`ArtifactBlobStore`、`OpenDalBlobs`、`cas_key`、`parse_range`；`s3` 适配受 `artifacts-s3` feature 控制） | [`peri-swarm/src/artifacts/blob/mod.rs`](../../peri-swarm/src/artifacts/blob/mod.rs)、[`peri-swarm/src/artifacts/blob/opendal.rs`](../../peri-swarm/src/artifacts/blob/opendal.rs) |
| `artifacts::mcp`（`TOOL_NAME`、`ROUTE_PATH`、`ArtifactMcpKey` / `ArtifactMcpToken` 按会话 HMAC token） | [`peri-swarm/src/artifacts/mcp.rs`](../../peri-swarm/src/artifacts/mcp.rs) |
| 文件流读取入口（`upload_artifact` 的 hosted 来源）：`SandboxClient::open_file` / `open_file_in_sandbox`、`download_file` 与桥错误映射 | [`peri-swarm/src/sandbox/client.rs`](../../peri-swarm/src/sandbox/client.rs)、[`peri-swarm/src/service/environments.rs`](../../peri-swarm/src/service/environments.rs) |
| `ArtifactStore` 端口与内存/PostgreSQL 实现（幂等键查询、列表排序与删除） | [`peri-swarm/src/store/artifacts.rs`](../../peri-swarm/src/store/artifacts.rs)、[`peri-swarm/src/store/memory_artifacts.rs`](../../peri-swarm/src/store/memory_artifacts.rs)、[`peri-swarm/src/store/postgres/artifacts.rs`](../../peri-swarm/src/store/postgres/artifacts.rs) |

## 持久化（store）

| 入口 | 实现文件 |
| --- | --- |
| `store::SwarmStore` / `SwarmStateStore` 端口、页与错误映射 | [`peri-swarm/src/store/mod.rs`](../../peri-swarm/src/store/mod.rs) |
| 记忆整理和召回 | [配置和任务](../../peri-swarm/src/memory/mod.rs) · [来源](../../peri-swarm/src/memory/sources.rs) · [合并发布](../../peri-swarm/src/memory/dreaming.rs) · [HTTP](../../peri-swarm/src/http/stores/dreams.rs) |
| 历史与记忆库 | [HTTP](../../peri-swarm/src/http/stores.rs) · [端口](../../peri-swarm/src/store/catalog.rs) · [SQL](../../peri-swarm/src/store/postgres/catalog.rs) · [迁移](../../peri-swarm/src/store/postgres/swarm_v6_schema.sql) · [契约测试](../../peri-swarm/tests/it/agent_stores_test.rs) |
| PostgreSQL 状态库（schema v6、迁移、advisory lock） | [`peri-swarm/src/store/postgres/mod.rs`](../../peri-swarm/src/store/postgres/mod.rs)、[`peri-swarm/src/store/postgres/schema.rs`](../../peri-swarm/src/store/postgres/schema.rs)、[`peri-swarm/src/store/postgres/swarm_v5_schema.rs`](../../peri-swarm/src/store/postgres/swarm_v5_schema.rs) |
| Mini 进程锁（专用连接、`pg_try_advisory_lock`、失联退出） | [`peri-swarm/src/store/postgres/process_lock.rs`](../../peri-swarm/src/store/postgres/process_lock.rs) |
| 会话行、turn、item 读写；`TurnTransition::{Wait,Resume,FailQueued}` 与 `swarm_transition_turns` 条件转换（memory/postgres 双实现，不改 schema；`SWARM_STATE_CONTRACT` 仍 `peri.swarm.postgres/v1`） | [`peri-swarm/src/store/mod.rs`](../../peri-swarm/src/store/mod.rs)、[`peri-swarm/src/store/postgres/session.rs`](../../peri-swarm/src/store/postgres/session.rs)、[`peri-swarm/src/store/postgres/turn.rs`](../../peri-swarm/src/store/postgres/turn.rs)、[`peri-swarm/src/store/postgres/item.rs`](../../peri-swarm/src/store/postgres/item.rs)、[`peri-swarm/src/store/postgres/sql.rs`](../../peri-swarm/src/store/postgres/sql.rs) |
| 注册表（Agent / 模板 / 自动化） | [`peri-swarm/src/store/postgres/agents.rs`](../../peri-swarm/src/store/postgres/agents.rs)、[`peri-swarm/src/store/postgres/templates.rs`](../../peri-swarm/src/store/postgres/templates.rs)、[`peri-swarm/src/store/postgres/automations.rs`](../../peri-swarm/src/store/postgres/automations.rs) |
| Vault 存储、挂载、换钥 | [`peri-swarm/src/store/postgres/vaults.rs`](../../peri-swarm/src/store/postgres/vaults.rs)、[`peri-swarm/src/store/postgres/vault_mounts.rs`](../../peri-swarm/src/store/postgres/vault_mounts.rs)、[`peri-swarm/src/store/postgres/vault_rekey.rs`](../../peri-swarm/src/store/postgres/vault_rekey.rs) |
| 编解码与 SQL 常量 | [`peri-swarm/src/store/postgres/codec.rs`](../../peri-swarm/src/store/postgres/codec.rs)、[`peri-swarm/src/store/postgres/sql.rs`](../../peri-swarm/src/store/postgres/sql.rs) |
| Loom 离线导入。SQLite 快照校验与修复、PostgreSQL v1 空库导入、SQL 和快照双侧对账 | [CLI](../../peri-swarm/scripts/import_loom_state.py)、[列映射](../../peri-swarm/scripts/loom_import/schema.py)、[快照读取](../../peri-swarm/scripts/loom_import/snapshot.py)、[DDL 与数据](../../peri-swarm/scripts/loom_import/postgres.py)、[对账规则](../../peri-swarm/scripts/loom_import/reconciliation.py) |
| 内存 store（含 v3 注册表子状态） | [`peri-swarm/src/store/memory.rs`](../../peri-swarm/src/store/memory.rs)、[`peri-swarm/src/store/memory_v3.rs`](../../peri-swarm/src/store/memory_v3.rs) |
| Vault 服务与加密（路由背后的领域实现） | [`peri-swarm/src/vaults/service.rs`](../../peri-swarm/src/vaults/service.rs)、[`peri-swarm/src/vaults/session.rs`](../../peri-swarm/src/vaults/session.rs)、[`peri-swarm/src/vaults/crypto.rs`](../../peri-swarm/src/vaults/crypto.rs)、[`peri-swarm/src/vaults/validation.rs`](../../peri-swarm/src/vaults/validation.rs)、[`peri-swarm/src/vaults/snapshot.rs`](../../peri-swarm/src/vaults/snapshot.rs)、[`peri-swarm/src/vaults/limits.rs`](../../peri-swarm/src/vaults/limits.rs) |

**Mini 进程锁**在绑定监听地址后、打开双库前取得。专用连接在状态库执行
`pg_try_advisory_lock(8099005302130044214)`。该键与 schema 迁移锁分属不同的键空间。
另一个 Mini 使用相同状态库时返回 `BootstrapError::DuplicateInstance`，日志只保留脱敏目标。
Cluster 允许多副本，跳过这把独占锁。

启动时先等待 5 秒接管宽限，复查持锁状态，打开双库后再次复查。监控任务每秒查询
`pg_locks`，要求当前后端仍持有对应锁，单次检查预算 2 秒。失锁或监控任务退出会中断
启动结算或触发停止准入与排空。启动时的 `settle_ownerless_sessions` 失败会关闭双库并返回
`BootstrapError::StaleTurnSettlement`。正常退出先排空必要任务，停止会话宿主并结算，
核对停止报告与剩余代次，记录最终快照，再停锁监控、维护任务，最后关闭双库。

专用连接必须保持同一条 PostgreSQL 服务端会话，部署使用直连或会话池。事务池模式无此保证。
宽限和进程锁只能减少误启风险，无法证明旧宿主外部工具已经退出。模式切换仍须停旧宿主并核对停止证明。

## 关键跨 crate 落点

| 契约 | 实现文件 |
| --- | --- |
| ACP `session/new` 的 MCP `_meta` 消费：`peri.openai.defer_loading`、`peri.openai.allowed_tools`（`ToolAllowlist::parse`）、`workspace` 固定名 | [`peri-acp/src/host/requests/session_mcp_setup.rs`](../../peri-acp/src/host/requests/session_mcp_setup.rs) |
| 工具桥准入：`allowed_tools` 在 bridge 构造前排除工具并留同义复核；`defer_loading:false` 的 declared-direct；`mcp.tool_policy` 日志含 `session_id`、server label、`declared` 形状、`discovered`/`admitted` 计数、被排除的原始工具名（最多 32 个）与未命中的声明名，不含 headers/凭据 | [`peri-middlewares/src/mcp/tool_bridge.rs`](../../peri-middlewares/src/mcp/tool_bridge.rs) |
| 池侧读取 per-server 策略（`configs` 是唯一合并事实） | [`peri-middlewares/src/mcp/client/queries.rs`](../../peri-middlewares/src/mcp/client/queries.rs) |
| `allowed_tools` 形状与语义的**唯一**解析权威（含 `read_only_unavailable`） | [`peri-acp-types/src/mcp_tool_policy.rs`](../../peri-acp-types/src/mcp_tool_policy.rs) |
| 能力协商名：`peri.tokenStats`、`peri.usageCoverage`、`peri.eventSchema: 2` 与 `tokensReported` 消费规则 | [`peri-acp-types/src/peri_caps.rs`](../../peri-acp-types/src/peri_caps.rs) |
| ACP `session/bg-tasks` → Swarm 空闲退役。在线宿主即使上轮 `pendingTasks` 为零也要复查。ACP 用 `unsettled` 报告活动任务数，`retained` 还覆盖任务树取消清理、在途投递和在线收件。探测失败保留宿主，旧探测不得覆盖更新的 turn 快照（ARC-HOST-SHUTDOWN-001） | [`peri-acp/src/host/requests/session_tasks.rs`](../../peri-acp/src/host/requests/session_tasks.rs)、[`peri-swarm/src/actor/service/retirement.rs`](../../peri-swarm/src/actor/service/retirement.rs) |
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
| [分布式测试说明](../../peri-swarm/scripts/distributed/README.md)、[场景](../../peri-swarm/scripts/distributed/run.mjs)、[对照](../../peri-swarm/scripts/distributed/compare.mjs)、[压力](../../peri-swarm/scripts/distributed/stress.mjs) | Mini 与双副本的同键竞争、命令幂等、跨入口续读、进程中断与恢复。模型为本地可控替身 |
| [离线导入测试](../../peri-swarm/scripts/test-import-loom-state.py) | 只读 SQLite、WAL 和文件变化检测、修复与严格拒绝、SQL 生成、DDL 一致性与对账 |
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
| `actor_runtime_test.rs`（+ `creation.rs`、`delivery.rs`、`messaging.rs`、`interrupted.rs`、`lifecycle.rs`、`settlement.rs`、`swarm_p3_acceptance_test.rs`、`swarm_p3_host_replacement_test.rs`、`swarm_p4_idle_test.rs`） | 进程内 ACP 端到端：首轮、追问、steer、取消隔离、重连与分页；`interrupted.rs` 覆盖丢失宿主的同键 tombstone、新键恢复（恢复续跑归原 Turn 的下一 Attempt，无恢复根工作才 failed；原 Turn 终态后新 turn 执行）、关联 id 与 list/retrieve 活 turn 差异；`lifecycle.rs` 覆盖 202 的 `queued` 预留、单行复用与宿主丢失后的可见性；`settlement.rs` 覆盖 Mini 启动按分流结算上一宿主遗留的 `running`/open turn（queued→failed、in_progress→waiting、waiting 保持）与 `session.error` 投影；P3 子模块覆盖受理提交点、故障矩阵、未启动 turn 的取消与宿主替换时的订阅连续；`swarm_p4_idle_test.rs` 覆盖 Mini 空闲退役与再附着 |
| `swarm_p3_subscription_test.rs`、`swarm_p3_event_contract_test.rs` | 预订阅失败/预算/慢读者/删除与重连；回放+实时拼接、游标固定、gap 原因、未知内层帧透传 |
| `swarm_p4_idle_test.rs` | Mini 真实 ACP 宿主上的空闲退役：到期后 `entries/live==0`、同一身份重新附着且不重放工具、关闭中订阅以 `gap(host_gone)` 结束；休眠后首轮只新增一次模型调用 |
| `swarm_background_idle_test.rs` | Mini 真实 ACP 宿主与后台 fork 子任务：父 turn 取消后独立子任务继续运行，子任务完成且无新输入时，空闲到期经宿主核对后台任务后退役 |
| lib `dispatch/local/*_test.rs` | 同键合并与异键解阻、FIFO 取消与超时、拒绝后无空目录项、删除断线与停机竞争、单键期限替换、慢探测隔离和旧代次复核 |
| lib `actor/{reader_waiting,service_waiting,service_cancel,service_reconcile,service_settlement}_test.rs`、`service/mod_test.rs` | D4 waiting 状态机：采纳下一 Attempt、usage/outputIndex 连续、等待期不产生新官方 Turn 事件、取消/steer 锁到入队、无主结算分流、租约释放；`turns_public_fields_whitelist_unchanged` 锁定公开字段集合 |
| lib `actor/service/{init,retirement,activity}_test.rs` | 初始化结果共享与发布者异常、活动凭证释放、停止证明和宿主丢失。引擎回调在未确认时保留阻断 |
| `rivet_actor_test.rs`（`rivet` feature；+ `rivet_actor_p3_test.rs`、`rivet_actor_replica_test.rs`、`rivet_actor_idle_turn_test.rs`） | 真实 Rivet engine：actor 路由、副本组 attach、空闲回收；P3 子模块逐一验证 `submit_input` 已移交、预建订阅可读首轮、旧取消不命中新 turn、32 活动订阅后第 33 个被拒 |
| `openai_compat_test.rs` | Chat Completions 直通：别名、鉴权改写、SSE 字节转发、开关 |
| `telemetry_test.rs`（`telemetry` feature） | OTLP/HTTP 导出到本地 stub collector；死接收端不阻塞请求与关闭、503 每批只尝试一次、小队列不影响请求、指标标签不含会话/请求 id |
| `sandbox_stub.rs` | 沙箱服务替身（非测试套件） |
| `internal_artifacts_mcp_test.rs`（+ `internal_artifacts_mcp_test/upload.rs`、`internal_artifacts_mcp_test/hosted.rs`） | 内部 artifacts MCP 发现/鉴权/body 上限；`upload_artifact` 工作区上传、参数边界、幂等重放与冲突、hosted 沙箱流与错误映射 |
| `session_resources_test/artifacts.rs` | artifacts 四条 REST 路由（`POST` 405、未配置 503、列表分页与过滤、内容 Range/ETag/条件读取） |
| lib `artifacts/service_test.rs`、`artifacts/service_upload_test.rs`、`artifacts/service_failure_test.rs`、`artifacts/mcp_test.rs`、`config_artifacts_test.rs`、`http/internal_artifacts_test.rs`、`actor/service/artifacts_mcp_test.rs` | artifacts 服务上传/分页/删除/失败映射、上传参数边界与幂等、内部 MCP token 与配置脱敏、`PERI_SWARM_ARTIFACT_*` 解析与 feature 门禁、MCP 注入条件与 token 绑定 |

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
