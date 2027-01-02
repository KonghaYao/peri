# Swarm Mini、GUI 与插件体系边界研究

> 参考资料，不构成仓库设计或工程规则；发生冲突时，服从代码、[docs/standards](../standards/index.md) 与 [docs/design](../design/README.md)。
> 本文以仓库基线 `ffe6ff582` 的源码、测试与权威设计为证据，盘点 peri-swarm Mini 的现状与既有分离面，并分析 GUI、插件体系的候选边界、风险与未决问题。
> 证据标记：**已核实观察**指可直接在源码、测试或权威设计中定位的事实；**推断**指基于这些事实对边界或后果的分析；**未验证缺口**指当前仓库没有充分实现或运行证据的部分。候选方向均不是已批准设计。

## 结论摘要

| 主题 | 已核实结论 | 对边界设计的含义 |
| --- | --- | --- |
| Mini 的调度模型 | Mini 使用 `LocalSessionDirectory` 在**单进程内**按 `logicalId` 调度 `AcpSwarmService`；不安装或启动 Rivet，不创建 `swarm-session` actor。`swarm-session` 与 key `["agent", logicalId]` 属于 Cluster 的 Rivet 适配器。两者共用同一套执行者与 ACP Host 工厂。 | 不能把 Cluster 的 actor 寻址、保活、`on_sleep`、`on_destroy` 或跨副本语义当作 Mini 的前提；GUI/插件应依赖 Mini 的 HTTP 契约，而不是内部执行对象。 |
| Mini 的网络面 | Mini 对外是 `peri-swarm` 的 OpenAI Managed Agents 兼容 HTTP/SSE 子集；ACP 是宿主内协议，TUI 用进程内 mpsc、外部编辑器可用 `peri acp` stdio，但 Mini 本身不暴露 ACP 网络端点。 | GUI 若以 Mini 为基础，合理候选是 Managed HTTP/SSE 客户端（可配 BFF），而不是把 raw ACP 隧道塞进网关；ACP 是本地 Peri 宿主的能力面，和 Mini 是两条产品路径。 |
| 既有插件机制 | 当前“插件”是宿主侧**声明式包**：`~/.peri/plugins` 下的 manifest 提供 commands、agents、skills、MCP servers；`PluginMiddleware` 控制来源准入。没有外部插件 runtime、用户回调或外部 hook；插件命令目前还是 route 占位透传。插件管理只在 CLI/ACP/TUI，Mini HTTP 没有插件列表或安装接口。 | 现有 MCP 准入、ToolSearch、审批、会话冻结与插件包清单可作为基础；但不能把“插件”理解为已经存在的可执行扩展规范，更不能默认它能挂进网关 actor。 |
| GUI 的候选边界 | GUI 应拥有视图、输入与本地交互状态；Mini 拥有会话执行、持久 turn/item/input/approval/artifact；Peri Agent 拥有 RCRA 循环与工具调用。Mini 当前没有 CORS/TLS/用户鉴权/多租户，部署钥匙即全部权限；浏览器不能直接持有部署 Bearer。 | 推荐先按“GUI/BFF 客户端 → Mini HTTP/SSE”验证，不新增 agent loop，不写 Swarm 状态库；MCP Apps、专用 UI 扩展与附件能力是明确的契约缺口，需单独裁决。 |
| 插件体系的候选边界 | MCP 是当前唯一成熟的“外部能力进入 Agent”的协议边界；Swarm registry（Agent 定义、模板、Automation）、MCP Registry（外部 MCP 目录）、插件 marketplace、MetaHarness/Middleware、Vault、memory plugin 各有不同职责，不能合并成一个“插件系统”。 | 若插件需要可执行 runtime、生命周期、独立存储或 UI，应作为独立服务/宿主经 MCP（及明确的 UI 协议）接入；不应把插件运行时、插件数据库或 UI 状态塞进 Swarm 网关与状态库。 |
| 已发现的文档/代码不一致 | 代码当前状态库 schema 为 `SWARM_STATE_SCHEMA_VERSION = 6`，但 `docs/reference/swarm-mini.md`、`deploy/peri-swarm-mini/README.md` 与 `docs/reference/swarm-agent-integration.md` 仍写 v5；多处文档写 Mini 允许 “settings hooks”，当前源码没有对应 loader/capability，且测试明确插件 hook 数据被忽略。 | 后续设计前先按 `STD-INDEX-002` 分类并同步文档；插件体系如果要做 hooks，必须视为新能力与新的信任边界，而不是既有功能。 |

## 1. peri-swarm Mini 的现状

### 1.1 定位、入口与进程构成

**已核实观察：定位与模式**

- `peri-swarm` 的入口支持 `--mini`；精简构建（未启用 `rivet` feature）默认 Mini，完整构建默认 Cluster，`--mini` 在任意构建中选择 Mini 且不解析/探测 Rivet Engine。见 `peri-swarm/src/bootstrap.rs`、`peri-swarm/src/bootstrap/cli.rs`、`peri-swarm/src/bootstrap/launch.rs` 的 `LaunchMode`、`peri-swarm/src/bootstrap/mini.rs::run_mini`。
- Mini 的装配由 `peri-swarm/src/bootstrap/modes.rs::assemble_mini` 完成：选择 `DeploymentCapabilityProfile::MiniFull`，用 `LocalSessionDirectory` + `SessionFactory::shared_process_counted` 构造共享执行设施，并把 `ProductionSwarmService::with_commands` 交给 HTTP 与 Automation 共用。
- Mini 不安装或启动 Rivet、不派生 Swarm worker、不提供多进程模式、负载均衡或选主；完整构建的 `--mini` 也不连接 Engine。见 `docs/design/65-swarm-session-scheduling.md` 与 `peri-swarm/src/bootstrap/launch.rs`。
- Mini 需要两个 PostgreSQL 协议数据库：Peri 会话库与 Swarm 状态库；`Stores::open` 在打开连接前调用 `distinct_databases`，DSN 指向同一数据库时拒绝启动。见 `peri-swarm/src/bootstrap/stores.rs::Stores::open`、`peri-swarm/src/store/postgres/process_lock.rs::distinct_databases`、`docs/design/60-swarm-host.md`。
- 本机启动器 `scripts/mini.py`（以及 `scripts/mini_pg.py`）负责以 PGX / PGBoxDB 0.2.0 启动数据库、创建 `peri_session` 与 `peri_swarm_state`、启动可选的 `peri-sandbox serve`，最后以 `peri-swarm --mini` 启动网关；PGBoxDB 使用 `full` 持久化模式，默认监听回环地址。数据目录默认 `~/.local/state/peri-mini`，凭据文件 `env` 为 0600；`scripts/mini.py` 默认注入 `PERI_SWARM_ARTIFACT_BACKEND=fs`、artifacts 根目录与 staging 目录。
- 默认网关监听 `127.0.0.1:8080`（`peri-swarm/src/bootstrap.rs` 的 `DEFAULT_BOOTSTRAP_BIND`）；非回环绑定必须显式开启 `PERI_SWARM_BIND_ALLOW_NON_LOOPBACK`，否则配置校验拒绝。库级 `SwarmConfig::from_env` 的默认端口 `127.0.0.1:8787` 与二进制启动入口的 8080 是两套入口默认值，客户端应以实际启动入口为准。
- Mini 进程拥有：HTTP 路由、进程内 ACP 宿主、自动化调度、可选会话 Vault 处理、可选 artifacts 内部 MCP 路由、观测与维护任务、单实例进程锁。PostgreSQL、`peri-sandbox` 与工具子进程仍是独立进程/服务。

**已核实观察：进程内的数据流**

```mermaid
flowchart LR
    C["外部客户端 / GUI BFF"] -->|"Managed Agents HTTP + SSE"| G["peri-swarm --mini"]
    G --> S["ProductionSwarmService"]
    S --> D["LocalSessionDirectory (按 logicalId)"]
    D --> E["AcpSwarmService (单键执行者)"]
    E --> H["进程内 ACP Host (mpsc)"]
    H --> A["Peri Agent RCRA / 工具 / MCP"]
    E --> SDB[("Swarm 状态库")]
    H --> PDB[("Peri 会话库")]
```

- HTTP 请求先进入 `ProductionSwarmService`；跨会话查询、列表、指标、环境资源与 live overlay 由共享服务处理，按会话的操作经 `SessionCommands` 交给 Mini 的 `LocalSessionDirectory`。见 `peri-swarm/src/service/production.rs`、`peri-swarm/src/dispatch/port.rs`。
- `LocalSessionDirectory` 按 `logicalId` 查找活动代次，用短锁保护目录状态，不做网络或存储 `await`；每个键通过命令租约与准入控制进入对应的 `AcpSwarmService`。见 `peri-swarm/src/dispatch/local/directory.rs`、`entry.rs`、`admission.rs`。
- `AcpSwarmService` 通过 `AcpChild` 使用 `mpsc_transport_pair` 启动进程内 ACP Host（`spawn_acp_server`），ACP Host 再装配 Peri Agent 的工具、MCP、技能、上下文和模型；`AcpChild::build` 传入 `HostAssemblyInput { bare: false, ... }` 与部署能力配置。见 `peri-swarm/src/actor/runtime/host_open.rs`、`peri-swarm/src/actor/runtime.rs`。
- ACP Host 的通知与请求由 `peri-swarm/src/actor/runtime/incoming.rs::read_loop` 消费：根会话的 `elicitation/create`（仅原生 AskUser 表单）和 `session/request_permission` 被记录为待办；其他宿主反向请求直接返回 `-32601`。事件被归并进 `ItemLog`，再写入 Swarm 状态库并投影到 SSE；`item` 的持久 `seq` 是客户端恢复游标，实时 `delta` 不落库。见 `peri-swarm/src/domain/event.rs`、`peri-swarm/src/http/sse.rs`。
- `AcpSwarmService` 通过 `LocalHandoff` 把 turn 交给受管任务，先取得活动凭证再 `tokio::spawn`；HTTP 的 `POST /events` 在持久提交后返回，不等待模型终态。`submit_input` 便利入口在 Mini 本地等待终态，但 HTTP 路由不走该入口。见 `peri-swarm/src/actor/service/handoff.rs`、`api.rs`。

### 1.2 调度模型与 Mini / Cluster 的关键区别

**已核实观察：`swarm-session` 不是 Mini 的运行时对象**

- Cluster 的 Rivet 适配器把 actor 名称固定为 `swarm-session`，key 为 `["agent", logicalId]`；`ActorKey` 定义见 `peri-swarm/src/domain/identity.rs`，actor 侧校验键与负载见 `peri-swarm/src/dispatch/cluster/actor.rs`、`dispatch/cluster/client.rs`。
- Mini 没有 Rivet actor；`LocalSessionDirectory` 用进程内 `HashMap` 保存活动键与单调代次，`KeyEntry` 持有命令租约、关闭代次与活动凭证；同一 `logicalId` 在一个进程内只有一个当前代次。见 `peri-swarm/src/dispatch/local/directory.rs`、`entry.rs`。
- 两种模式共用的不是 actor，而是 `SessionFactory` / `AcpSwarmService`（单键执行者）、`SessionCommands` 端口、双库存储、HTTP/SSE 投影与 ACP Host 装配。`swarm_sessions.actor_key` 仍保存稳定的 `agent/<logicalId>` 文本（`ActorKey::storage_key`），这只是持久身份字段，不代表 Mini 运行了 actor。
- Mini 的空闲退役由进程内 `IdleScheduler` 驱动，默认 300 秒（`PERI_SWARM_SESSION_IDLE_SECS`，`0` 关闭）；当存在 open turn、活动凭证、订阅、待答审批、宿主后台任务、启用且仍有下次触发的会话 Cron、Vault 宿主等情况时阻止退役。退役只关闭当前代次的 ACP 宿主，不删除会话行、历史或冻结快照；下一次输入按原身份重新附着。见 `peri-swarm/src/dispatch/local/idle.rs`、`peri-swarm/src/actor/service/retirement.rs`、`peri-swarm/src/config.rs`。
- Mini 启动时执行 `settle_ownerless_sessions`，扫描上一宿主遗留的 open turn；`MiniSessionHost::stop_all` 在退出时先关闭宿主并在有限宽限内结算，数据库关闭在宿主停止之后。见 `peri-swarm/src/bootstrap/modes.rs`、`peri-swarm/src/actor/service/lifecycle.rs`。
- Cluster 使用 Rivet 的 300 秒休眠与 `keep_awake`，不是 Mini 的第二套退役器；两种调度器互斥，一个部署的活动会话集合只交给一种调度器。见 `docs/design/65-swarm-session-scheduling.md`。

**推断**：任何复用 Mini 的 GUI 或插件设计，都不能假设“发一个消息就会唤回 Rivet actor”或“跨副本接管在途 turn”；Mini 的恢复语义是“持久视图可读、下一次用户输入重新附着、无法确认的在途 turn 进入 `waiting` 或按规则结算”，不是跨机续跑。

### 1.3 会话、turn 与 live host 缺失时的行为

**已核实观察：创建与身份**

- 公开会话身份是 `logicalId`（`^[A-Za-z0-9_-]{1,128}$`）；物理根身份 `rootSessionId` 是服务端预留的 UUIDv7；创建先持久化 `logicalId → rootSessionId` 与 `creating`，再调用 ACP `session/new`，成功后写 `idle`。创建失败时保留 `creating` 行，使用同一 `logicalId` 的合规重试核对身份，不会凭空产生第二个根身份。见 `peri-swarm/src/domain/identity.rs`、`peri-swarm/src/actor/service/create.rs`、`docs/design/60-swarm-host.md`。
- `type=none` 的工作目录由 `resolve_cwd` 决定：显式 `cwd` 必须是已存在、规范化后的绝对目录；省略时为 `<workspace_root>/<logicalId>`（按需创建）。`openai_hosted` 会话绑定 Sandbox 工作区，不把宿主路径当作远端工作区路径。见 `peri-swarm/src/domain/workspace.rs`、`docs/design/63-swarm-environments.md`。

**已核实观察：turn 状态与公开投影**

- 普通输入先写入不可撤销的幂等收据、用户 item 与 `queued` turn 预留，再调度执行；同一会话同时只准入一个普通 turn，存在 open turn 时新普通输入返回 `409 turn_in_progress`。取消 `queued` / `waiting` 可直接结算，取消 `in_progress` 要等待宿主结算当前 Attempt。见 `docs/design/61-swarm-managed-api.md`、`peri-swarm/src/actor/service/turns.rs`。
- Turn 对外状态是 `queued / in_progress / waiting / completed / failed / cancelled`；`waiting` 表示当前没有 live Attempt、但原 Turn 仍预期自动续跑、恢复或显式 steer，仍占用唯一 open Turn 名额。等待期不产生新的官方 Turn 事件，终态延后；`turns.*` 字段集合不暴露 Attempt 列表、等待原因或 pending 数。见 `peri-swarm/src/domain/official.rs`、`docs/design/61-swarm-managed-api.md`。
- 宿主自动续跑、恢复续跑（`runKind="continuation"`）归原 Turn 的下一 Attempt；只有最终 Attempt 结算且没有 pending continuation/steer 才写终态。普通新输入不会以重复 create 追加到已有首轮；追问必须使用新的输入键。见 `docs/design/61-swarm-managed-api.md`、`docs/reference/swarm-agent-integration.md`。

**已核实观察：无 live host 的读、写与控制**

- 无 live host 时，`sessions.retrieve/list`、`items`、`turns` 等只读投影仍从持久视图回答；新的用户输入会触发 host 附着。`sessions.retrieve` 的 `turn: {requestId, startedAt}` 是公开 API 中“本进程存在活执行槽”的信号，不是通用存活探针；重启后或首个模型调用完成前它也可能为空。见 `peri-swarm/src/service/production.rs`、`docs/reference/swarm-agent-integration.md`。
- 当存在持久 open Turn 且当前进程没有 runtime 能证明它无主时，`update` / `delete` / `cancel` 返回 `502 upstream_unavailable`，`details.operation = session_resume_required`；有 live host 且原 Turn 仍 open 时，阻塞普通新输入的是 `409 turn_in_progress`。这是两个不同的门，不应混用。见 `peri-swarm/src/actor/service/api.rs` 的 `update_session`、`delete_session`、`accept_input_with`，`peri-swarm/src/service/mod.rs::persisted_turn_resume_required`。
- 恢复由新输入触发：`ensure_live` 在无 host 时选择 `SessionEntry::Interrupted`，先结算 Peri 侧工作状态与遗留 open Turn，再以 `session/resume` 附着原 root；旧输入同键重试不会补执行，失败收据/可重放收据的规则见 `docs/reference/swarm-agent-integration.md`。已经落库的 item 保留，未 flush 的流式文本丢失；外部工具的写副作用不会被自动重放。
- 停止未确认时，Mini 保留该代次的阻断依据，后续命令返回 `502 upstream_unavailable`（`local_stop_unconfirmed`）；不能换键另起第二个执行者。见 `peri-swarm/src/actor/service/retirement.rs`、`docs/reference/swarm-agent-integration.md` §10.2。

### 1.4 存储隔离与 schema

**已核实观察：双库职责**

- Peri 会话库保存 thread、消息、执行绑定、冻结上下文与持久 MQ；Swarm 状态库保存 `swarm_sessions`、`swarm_items`、`swarm_inputs`、`swarm_turns`、`swarm_bindings`、`swarm_agents`、`swarm_environment_templates`、`swarm_automations` / `swarm_automation_invocations`、`swarm_artifacts`、`swarm_stores` / `swarm_history_sessions` / `swarm_memory_notes`、Vault 相关表及 `swarm_meta`。见 `peri-swarm/src/store/postgres/schema.rs`、`swarm_v3_schema.sql` 至 `swarm_v6_schema.sql`、`vault_schema.sql`。
- 状态库不是 SQLite，也不是会话库的 schema 前缀；`swarm_meta` 记录 `engine = postgres` 与契约 `peri.swarm.postgres/v1`，未知 schema 或非空无身份库拒绝启动；迁移在事务级 advisory lock 下完成。见 `peri-swarm/src/store/postgres/schema.rs`、`docs/design/60-swarm-host.md`。
- Mini 额外持有专用 PostgreSQL 连接上的 advisory lock，防止同一状态库被第二个 Mini 进程同时启动；该锁只防误启，不构成外部工具已停止或跨机接管证明（`docs/design/65-swarm-session-scheduling.md`）。
- 当前源码的 schema 版本是 `SWARM_STATE_SCHEMA_VERSION = 6`（v6 新增历史库与记忆笔记表）；v5 的 `swarm_artifacts` 仍属于现行 schema 的一部分。见 `peri-swarm/src/store/postgres/schema.rs`、`swarm_v5_schema.sql`、`swarm_v6_schema.sql`。

**已核实观察：文档与代码不一致**

- `docs/design/60-swarm-host.md` 与 `peri-swarm/README.md` 已写明 v6（后者列出 v1–v6 可识别），但 `docs/reference/swarm-mini.md` 仍写“当前 Swarm 状态库版本为 v5”；`deploy/peri-swarm-mini/README.md` 仍要求核对 “schema v5”；`docs/reference/swarm-agent-integration.md` §10 仍写 `SWARM_STATE_SCHEMA_VERSION=5` 与 v1–v4 → v5 的迁移。以源码 `schema.rs` 为准，这些是待修订的参考文档。
- Swarm 状态库没有任何 UI 面板状态表，也没有插件包/插件运行时表；现有 schema 只承载会话、输入/turn、注册表、制品元数据、历史/记忆库与 Vault。若后续设计要新增表或字段，须按项目规则先由用户明确批准，不能从本文直接推导。

### 1.5 协议、鉴权与信任边界

**已核实观察：公开 HTTP 契约**

- Mini 网关的路由由 `peri-swarm/src/http/mod.rs::{build_router, gateway_router, artifact_router}` 定义；数据路由统一经过 `auth::guard`，检查契约、Bearer、可选 Agents beta 与 Vault 目标。`GET /healthz` 是唯一不经过部署 Bearer/契约门禁的公开路由，返回常量 `{"status":"ok"}`；内部 artifacts MCP 路由另由 `internal_artifacts::guard` 使用按会话 token 保护，不经过部署 Bearer。契约响应头当前为 `x-peri-swarm-contract: 2`，请求可用 `x-peri-swarm-expect: 2` 做版本门禁。见 `peri-swarm/src/http/auth.rs`、`peri-swarm/src/http/internal_artifacts.rs`、`peri-swarm/src/http/mod.rs`、`docs/reference/swarm-agent-integration.md` §1。
- 鉴权是部署级单一 Bearer（`DeploymentApiKey`，至少 16 个可见 ASCII 字节且不含空格）；没有用户体系、租户隔离、速率限制或访问计划；`logicalId` 是路由身份，不是安全凭证。见 `peri-swarm/src/config.rs`、`docs/reference/swarm-agent-integration.md` §11。
- 网关没有 CORS 层，也不终止 TLS；Compose 的 nginx 只做 HTTP 转发与 SSE 透传，TLS 与更外层统一鉴权由部署入口负责。浏览器跨域直连不可用。见 `peri-swarm/src/http/mod.rs`、`deploy/config/nginx/default.conf`、`docs/reference/swarm-agent-integration.md` §11。
- 数据路由包含 Managed Agents 会话/事件/items/turns/subagents/artifacts、环境与文件、保存 Agent、环境模板、Automation/Invocation、历史/记忆库、Vault；另有可选 `POST /v1/chat/completions` 与 `GET /v1/models` 直通。`POST /v1/agents/sessions/{id}/outcomes/...` 与 `/traces` 等官方资源仍返回 `unsupported_contract`。见 `peri-swarm/src/http/mod.rs`、`docs/reference/swarm-agent-integration.md` §2。
- SSE 订阅可以带 `after` / `afterSeq` / `Last-Event-ID`；只有持久 `item` 携带 `seq`，实时 `delta`、`turn`、官方帧、`gap` 不推进游标；慢读者或宿主/代次丢失会以 `gap` 结束流，客户端须用最后处理的持久 item `seq` 重连。见 `peri-swarm/src/http/sse.rs`、`peri-swarm/src/domain/event.rs`、`docs/design/61-swarm-managed-api.md`。
- 公开官方事件是 `OfficialEvent` 的子集：源码注释明确不发送 reasoning/environment 等帧，`requires_action` 只针对当前待处理的已声明 MCP 审批；官方事件与网关自定义 `item`/`turn` 帧并存。参考文档记录官方事件已声明 17/43，缺口包括环境、评价、预算、过期、子代理、推理摘要等。见 `peri-swarm/src/domain/official.rs`、`docs/reference/swarm-agent-integration.md` §11。
- 输入通过 `POST .../events` 提交：官方信封支持单条 `agent.session.input.message` / `agent.session.input.cancel` / `mcp_approval_request_result` / `peri_elicitation_request_result`；原生字段支持 `inputId`/`text`/`attachments`/`pluginSelections`/`originalDraft` 等。`ContentBlock` 当前只有 `Text` 一种，官方 `input` 只接受 `input_text`，因此 Managed API 尚不接受图片或文件输入。见 `peri-swarm/src/http/request/events.rs`、`peri-swarm/src/domain/input.rs`。
- 审批答复必须绑定当前 pending 的 `request_id`；过旧、已结算、已过期或属于别的会话的审批分别返回 `404 unknown_required_action`、`409 required_action_settled`；审批送达失败与结算写入失败也分别建模。见 `peri-swarm/src/domain/approval.rs`、`docs/reference/swarm-agent-integration.md` §5.3。
- 根会话的原生 `AskUserQuestion` 通过 `required_actions` 的 `peri_elicitation_request` 暴露，表单限定 1–4 道题，答案通过 `agent.session.input.peri_elicitation_request_result` 回传；外部 MCP 表单、URL 模式和未知题型在 Swarm 宿主读循环中被拒绝。见 `peri-swarm/src/domain/elicitation.rs`、`incoming.rs`、`docs/reference/swarm-agent-integration.md` §5.4。

**已核实观察：部署能力与权限**

- `DeploymentCapabilityProfile::MiniFull` 打开 `builtin_mcp`、`stdio_mcp`、`cron`、`plugins`；`ClusterClosed` 关闭这些本地来源，会话冻结策略只能继续收窄，不能扩大。见 `peri-swarm/src/actor/runtime/capabilities.rs`、`peri-acp/src/host/assemble/host_capabilities.rs`、`docs/design/60-swarm-host.md`。
- Swarm 会话的宿主权限模式固定为 `PermissionMode::Bypass`；只有调用方声明的 MCP 绑定的 `require_approval` 会把对应 server 加入审批通道。也就是说，Mini 下本地工具、宿主插件 MCP 与未声明的工具不会统一弹出逐工具确认；这是单操作者信任模型的一部分（见 `peri-swarm/src/actor/runtime/host_open.rs`、`docs/design/60-swarm-host.md`）。**推断**：GUI 或插件若需要逐工具授权，不能假设 Mini 已经提供，必须在工具准入或新部署配置中另行设计。
- Mini 的部署密钥持有者可以在 `type=none` 会话内读写该会话 cwd、运行本机命令、触发宿主插件、stdio MCP 与本地配置；同一系统账号下的多个 cwd 共享权限。官方文档要求保持回环监听、使用专用普通账号、只加载可信配置（`docs/reference/swarm-mini.md`、`deploy/peri-swarm-mini/README.md`、`docs/design/60-swarm-host.md`）。
- Mini 没有 `/readyz`、`/livez` 或能力端点；健康检查只证明监听进程存在，模型可达性、数据库 schema、沙箱就绪与真实推理都不由 `/healthz` 证明。`check-config --probe` 是部署前只读探测，不是在线存活端点。见 `peri-swarm/src/http/handlers.rs`、`docs/reference/swarm-agent-integration.md` §10。

**文档与代码不一致：settings hooks**

- `docs/design/60-swarm-host.md`、`docs/design/65-swarm-session-scheduling.md`、`docs/reference/swarm-mini.md`、`peri-swarm/README.md`、`deploy/peri-swarm-mini/README.md` 与 `docs/reference/swarm-agent-integration.md` 多处写 Mini 允许 “settings hooks”（且 Cluster 关闭该来源）。
- 当前源码中：`DeploymentCapabilityProfile::host_capabilities` 与 `HostCapabilities` 没有独立 hook 字段或开关；`PluginManifest` 只消费 commands/agents/skills/MCP servers；`peri-middlewares/tests/hook_output_diagnostic_contract.rs` 明确断言已退役的 hook 数据即使非法也不影响加载；`docs/design/04-middleware-system.md` 明确“宿主不加载用户、项目或插件提供的回调”。**结论**：要么“settings hooks”是过时表述，要么对应实现不在当前源码中；在插件体系设计中不能把“Mini 已允许可执行 hooks”当作事实，需先由用户/维护者裁决并统一文档。`CHANGELOG.md` 仅保留旧版本曾从 `~/.claude/settings.json` 加载 hooks 的历史记录，不能作为现行实现依据。

### 1.6 Mini 明确没有提供的能力

**已核实观察：边界清单**

- 没有 `swarm-session` Rivet actor、没有多副本/跨机在途接管、没有多租户/用户权限、没有速率限制/配额；Mini 是单操作者本机运行与验证形态，不是生产多租户形态。见 `docs/design/60-swarm-host.md`、`docs/design/65-swarm-session-scheduling.md`、`docs/reference/swarm-agent-integration.md` §11。
- 没有 ACP over HTTP/网络入口；`peri acp` 是独立 CLI 的 stdio 宿主，TUI 的 ACP Host 是进程内 mpsc，Swarm Mini 的 ACP Host 只由网关进程内部驱动。
- 没有插件列表、插件安装/启停/升级、插件选择目录等 HTTP API；没有把 `environment.plugins` 实例化到会话的能力（非空 `plugins` 在环境创建/模板/自动化目标处返回 `422`，见 `peri-swarm/src/http/request/environments.rs`、`template_request.rs`、`http_templates_test.rs`）。
- 没有把插件字段写入 Swarm 注册表的模型：`AgentDefinition` 没有 plugins 字段；环境模板明确拒绝非空 `plugins`；Automation 的 `plugins` 投影恒为 `null`。见 `peri-swarm/src/domain/agents.rs`、`domain/environment_template.rs`、`domain/automation.rs`。
- 没有 MCP Apps 的 Swarm HTTP 路由，也没有内置 MCP Apps UI 宿主；流式输入限制为文本块；官方事件只实现子集；没有 JSON-RPC ACP 的 `session/set_config_option`、插件管理或历史窗口方法。上述差异在后续 GUI/插件边界中需要逐项裁决。

## 2. 既有客户端与协议面

### 2.1 各入口对照

| 客户端/入口 | 协议与传输 | 执行与事实归属 | 视图/交互方式 | 已核实边界 |
| --- | --- | --- | --- | --- |
| TUI（`peri` 默认入口） | 进程内 ACP v2，`mpsc_transport_pair` | 同一个 Peri ACP Host、Agent 与 Session Store；TUI 不直接驱动 Agent 运行时 | `AcpTuiClient` → notifier 解码 → bridge 归约 → 本地 `VIEW_MODELS`；面板与 GenUI 都在 TUI 进程 | `peri-tui/src/launch.rs::attach_acp_with_transport_route`、`acp_client/acp_deployment.rs`；ACP 用户交互主路径约束见 `ARC-BOUNDARY-001`；TUI 不消费 MCP Apps。 |
| `peri acp`（外部编辑器/IDE） | ACP v2 over stdio | stdio 宿主打开 Session Store、装配同一宿主核心；没有 Swarm 的持久 Turn 账本 | 客户端发 JSON-RPC，接收 `session/update` 与文件历史等；支持权限、表单、MCP 控制、插件管理、配置项等 ACP 方法 | `peri-acp/src/host/stdio/mod.rs::run_acp_stdio`；`stdio` 不暴露 `session/fork`、进程内 `_peri/attempt` 等；见 `docs/design/41-acp-stdio.md`。 |
| `@peri-code/sdk`（宿主 SDK + 浏览器视图） | 宿主注入 ACP transport；浏览器经应用提供的通道收 Yjs 同步帧 | `ChatManager`/`ChatService` 管 Chat 绑定、动作与事实日志；每个 Chat 激活一个 `PeriInstance`，通过 ACP 驱动 Peri；Store/SessionDB 与 ownership 由宿主提供 | `ChatView` 把事实投影到只读 Y.Doc；`ChatReplica` 在浏览器只读消费；九类 `ChatUserAction` 在服务端执行，支持队列、交互、配置项、历史等 | 不是 Swarm HTTP 客户端；SDK 不再发布 npm 新版本（`docs/design/44-sdk-chat.md`、SDK README）；`ChatView` 不执行动作、不决定权限；见 `npm-packages/@peri-sdk/src/chat/service.ts`、`view/chat-view.ts`、`view/chat-replica.ts`。 |
| Managed Agents HTTP/SSE（openai SDK、NSH 等） | HTTP JSON + SSE | 请求进入 Swarm 网关，由 Mini 本地目录或 Cluster actor 路由到进程内 ACP Host；Swarm 状态库持久 turn/item/input；Peri 会话库存历史/MQ | 客户端读 `sessions` / `items` / `turns` / `subagents` / `artifacts` 与 SSE，按 `seq` 恢复；审批与表单经 `events` 回传；视图由客户端自建 | 路由见 `peri-swarm/src/http/mod.rs`；NSH 通过外部本地启动器复用 Mini，见 `docs/design/README.md` 与 `docs/reference/swarm-agent-integration.md`；仓内未实现 NSH 本体。 |
| MCP over ACP 的反向桥 | ACP 会话内声明 `type:"acp"` MCP server，宿主反向 `mcp/message` | 应用进程内的 MCP server 作为外部能力来源，调用仍走 Peri MCP 池与权限 | SDK 的 `AcpMcpServer`/`mcpServers` 支持 `http`、`stdio`、`acp`；`acp` 由 SDK 桥接到官方 MCP server | `npm-packages/@peri-sdk/src/contracts/acp.ts`、`agent/acp-mcp-bridge.ts`；属于 ACP/SDK 集成面，不是 Mini HTTP 能力。 |
| 内部 MCP（builtin） | MCP 协议，默认 wire server `peri`；单出口承载多能力 | Peri Middleware/MCP pool 提供 workspace、web、artifact、cron、monitor、workflow 等能力 | 经 MCP tools/resources 投影到 ACP/TUI/SDK/Swarm；不得通过共享内存或旁路读取 | `docs/design/23-mcp-builtin-routing.md`、`ARC-MCP-DATA-001`；属于内部依赖，不是外部插件入口。 |

**已核实观察：事实源分层**

- 模型执行与 canonical 对话历史归 Peri 的 Session Store 与 Agent；Swarm 状态库保存 Swarm 的会话映射、可重放 items、输入收据、turn、环境绑定、审批事实与 artifacts 元数据；ACP Host 的 live runtime 与 `ItemLog` 是进程内的衔接层；TUI/SDK/GUI 只持有本地投影与临时 UI 状态。见 `docs/design/01-architecture.md`、`docs/design/50-tui-data-flow.md`、`peri-swarm/src/actor/reader/`、`peri-swarm/src/store/postgres/schema.rs`。
- 同一 Session 的目标、消息与工具语义由 Peri 负责；Swarm 不另做一份“Swarm Agent 循环”。Swarm 只是准入、持久 Turn、环境、事件投影与对外身份层（`docs/design/60-swarm-host.md`、`docs/design/65-swarm-session-scheduling.md`）。
- TUI 与 SDK 的“轮次/视图”属于客户端展示概念，不等于 Swarm 的持久 Turn；SDK 的 `TurnDone` / `TurnInterrupted` 等是视图名（`docs/design/44-sdk-chat.md`、`docs/design/50-tui-data-flow.md`）。

### 2.2 ACP 与 Managed API 的能力不对称

**已核实观察：ACP 独有或更丰富的能力**

- ACP Host 分发包含 `session/set_config_option`、`session/update_config`、`session/fork`、历史窗口 `_peri/history`、`session/input/*`（输入队列）、`plugin/*`、`marketplace/*`、`mcp/control`、`cron/*`、`session/rewind*` 等；Mini 的 HTTP 路由没有对应的公开入口。见 `peri-acp/src/host/requests/request_dispatch.rs`、`peri-swarm/src/http/mod.rs`。
- ACP 支持原生权限请求、AskUser 表单、MCP 表单/URL 交互（取决于客户端能力）、MCP Apps facade（取决于部署 profile 与授权端口）；Swarm 宿主读循环只接受根会话原生 AskUser 表单和权限请求，拒绝其他反向请求。见 `peri-swarm/src/actor/runtime/incoming.rs`、`peri-acp/src/host/stdio/v2/capabilities.rs`。
- ACP 的 stdio 端点不是网络服务，也没有 Swarm 的 Bearer/用户授权模型；能否使用某能力由进程启动环境、连接协商与部署授权决定。`docs/design/25-mcp-app-relay.md` 明确：`PERI_MCP_APPS` 开启 MCP 协议 profile 后，受控 Apps 操作仍需要注入 `SessionAuthorizationPort`，否则返回 `entitlement_denied`；当前 stdio 生产装配没有注入该端口。`side-projects/mcp-apps/check-peri.ts` 也将“stock stdio 未授权时拒绝 attach”作为断言。

**推断**：如果 GUI 需要完整的 ACP 交互能力（配置项、输入队列、命令、MCP Apps、插件管理），直接选 ACP/SDK 路径会比 Managed API 更完整；但那是“本地 Peri 宿主”的 GUI 集成，不是“以 Swarm Mini 为后端”的 GUI 集成。若同时占据同一条 Session，会形成两个协议面竞争同一执行身份，必须先解决唯一所有权，不能靠两个客户端各自重试来掩盖。

### 2.3 外部 MCP 与插件配置的入口差异

**已核实观察**

- 宿主本机 MCP 配置来自全局 `.mcp.json`、工作区 `.mcp.json` 与插件声明的 MCP servers，按 `global < plugin < project` 合并；工作区覆盖全局；旧 `~/.peri/settings.json` 中的 `mcpServers`/`mcpCache` 不再读取。见 `docs/design/02-configuration-authority.md`、`peri-middlewares/src/mcp/config.rs`。
- Swarm 调用方只能通过 HTTP 声明 MCP server；`stdio` 与未知 transport 在 HTTP 解析层返回 `422 unsupported_tool`，不能通过 `POST /events` 或 create 请求凭空添加本机 stdio 命令。见 `peri-swarm/src/http/request/mcp.rs`、`docs/reference/swarm-agent-integration.md` §8。
- 调用方声明的 MCP 绑定支持 `require_approval`、`allowed_tools`（只收窄工具面）与 `defer_loading`，并在会话冻结；保留名 `workspace`、`peri`、`swarm_artifacts` 不能由调用方声明。见 `docs/design/63-swarm-environments.md`、`peri-swarm/src/actor/runtime.rs`。
- 插件 MCP 配置由宿主插件目录加载，插件可提供 `${PERI_PLUGIN_ROOT}` / `${PERI_PLUGIN_DATA}` 与自身 MCP server 配置；现有 `peri-acp` 插件安装/卸载只会刷新插件命令路由，MCP pool 仍是装配期快照，不会自动接入新装插件的 server（`peri-acp/src/host/requests/plugin.rs::refresh_plugin_command_entries` 注释明确记录这一遗留）。见 `peri-middlewares/src/plugin/loader.rs`、`mcp/config.rs`。

## 3. 插件/扩展机制现状

### 3.1 机制盘点

| 机制 | 真实职责 | 现状入口与证据 | 是否可作为插件体系基础 |
| --- | --- | --- | --- |
| 工具系统 / ToolSearch / ToolInvoke | 模型每轮看到固定工具视图；direct 直接调用，deferred 先发现再调用；审批、取消、结果按目标工具归属 | `docs/design/20-tool-system.md`、`peri-middlewares/src/tool_search/`、`peri-agent/src/session/tool_catalog.rs` | 是。插件暴露的能力必须落到这套工具准入与执行边界内。 |
| 外部 MCP（stdio / HTTP） | 外部能力提供方的标准连接、发现、调用、资源与订阅；会话池、`system_mcp` 启动闸门、动态 Loader、缓存与 OAuth | `peri-middlewares/src/mcp/config.rs`、`client/`、`admission.rs`、`discover_tool.rs`、`docs/design/22-mcp-admission.md` | 是，且目前是最成熟的边界。插件 runtime 不应绕过 MCP 直连 Agent。 |
| 原生插件包（`~/.peri/plugins`） | 声明式包：manifest 提供 `commands`、`agents`、`skills`、`mcpServers`；安装记录、scope、启用设置、命令/技能/agent/MCP 来源聚合 | `peri-acp-types/src/plugin.rs`、`peri-middlewares/src/plugin/types.rs`、`loader.rs`、`config.rs`、`peri-acp/src/host/requests/plugin.rs` | 可作为**分发/能力声明**基础；当前不是可执行插件规范。 |
| 插件选择（plugin selection） | 客户端提交插件 ID；宿主在当前会话存在匹配 Loader 时生成 model-only 指引；选择本身不连接、不授权 | `docs/design/21-plugin-selection.md`、`peri-agent/src/session/exec/executor/plugin_guidance.rs`、`peri-swarm/src/http/request/events.rs` | 是“用户意图”入口，不是权限或运行时。 |
| Marketplace / 插件安装 | 显式添加/刷新 marketplace；安装插件到 `~/.peri/plugins`；更新/卸载/启停；插件来源与安装记录 | `peri-middlewares/src/plugin/marketplace/`、`installer/`、`host_ports.rs`、`peri-tui/src/cli_plugin.rs` | 是分发面候选；需要补齐信任/签名/沙箱后才能承载不受信插件。 |
| MCP Registry 客户端 | 浏览官方 Registry，把 npm stdio 或 Streamable HTTP server 安装到全局 `.mcp.json`；`x-registry` 只做来源管理；更新必须用户触发 | `docs/design/32-mcp-registry-client.md`、`peri-mcp-core/src/registry/`、`peri-middlewares/src/mcp/registry/`、`peri-config/src/mcp_global_write.rs` | 是外部 MCP 安装入口；不是插件 registry，也不是 Swarm 状态库注册表。 |
| MetaHarness / Middleware | 编译期 Rust 能力装配与冻结：能力来源、工具提供者、提示词段落、关闭集合、内部六类 hook | `docs/design/03-meta-harness.md`、`docs/design/04-middleware-system.md`、`peri-acp-types/src/meta_harness.rs`、`peri-middlewares/src/assembly/` | 是能力和冻结策略的基础；**不是**外部插件回调接口，宿主不加载用户/项目/插件回调。 |
| Skills / Agents / Commands | 工作区或插件提供的资源根；技能经 workspace resources 发现和冻结；agent 定义目录；命令路由 | `mcp-packages/workspace/`、`peri-middlewares/src/plugin/{loader,config}.rs`、`docs/design/27-command-system.md` | 可作为插件声明的资源类型；命令执行语义目前不完整。 |
| `@peri/memory-plugin` | 独立 npm 进程，通过 stdio 或 HTTP MCP 提供 Hindsight 记忆工具与资源；有自己的状态目录与导入 CLI | `docs/design/70-memory-plugin.md`、`npm-packages/memory-plugin/package.json`、`src/index.ts` | 是“外部插件作为独立 MCP 进程”的现成范例；不是 Swarm 内置记忆系统。 |
| Swarm 历史库 / 记忆库 / Dreaming | Swarm 状态库中的历史成员关系、可编辑笔记、Mini-only 规则整理与召回；不调用外部模型、不隐式写 prompt | `docs/design/72-swarm-agent-stores.md`、`docs/design/73-swarm-dreaming.md`、`peri-swarm/src/memory/` | 是 Swarm 自有数据产品；与 `@peri/memory-plugin` 无隐式同步，不应混为插件。 |
| Swarm 注册表 | 保存 Agent 定义、环境模板、Automation、Invocation；定义在会话创建时冻结为快照；环境模板拒绝非空 plugins/files/inline skills | `docs/design/62-swarm-registry.md`、`peri-swarm/src/domain/{agents,environment_template,automation}.rs` | 是 Swarm 的受管资源配置，不是插件包 registry；当前没有插件定义/分配模型。 |
| Vault | Swarm 沙箱出站环境变量凭据的加密存储、挂载与运行时注入；默认关闭，主要面向 Linux cgroup v2 | `docs/design/63-swarm-environments.md`、`docs/design/68-sandbox-vault-runtime.md`、`peri-swarm/src/vaults/` | 不是通用插件 secret store；如插件需要独立凭据，不应直接假设可复用 Vault。 |
| Artifacts | 模型经内部 `upload_artifact` 工具显式上传文件；状态库 `swarm_artifacts` + 内容寻址 blob；四条 REST 只读/删除/内容读取路由，无 REST 上传、无 TTL/GC | `peri-swarm/src/artifacts/`、`http/artifacts.rs`、`http/internal_artifacts.rs`、`docs/reference/swarm-agent-integration.md` §2.7 | 是 GUI 展示产物的既有投影；不是插件存储或插件市场。 |

### 3.2 原生插件包实际做什么

**已核实观察：清单与加载结果**

- 插件目录为 `~/.peri/plugins/`；安装记录在 `installed_plugins.json` 的 `plugins` 数组，插件清单在安装目录 `.peri-plugin/plugin.json`。用户/项目/本地启用状态分别在 `~/.peri/plugin-settings.json`、`<project>/.peri/plugin-settings.json`、`<project>/.peri/plugin-settings.local.json`。见 `docs/design/21-plugin-selection.md`、`peri-middlewares/src/plugin/config.rs`、`loader.rs`。
- `PluginManifest`（`peri-acp-types/src/plugin.rs`）字段包括 `commands`、`agents`、`skills`、`mcpServers`、`outputStyles`、`options`、`settings` 与 flatten 的未知字段；实际装配结果为 `LoadedPlugin` 的 commands、skills roots、agents dirs、MCP servers、data path 与 scope。能力贡献只消费 commands/agents/skills/MCP servers；`outputStyles`/`options`/`settings` 等未发现运行路径消费者（名称/版本/描述/作者等元数据用于快照和展示）。
- `PluginSourceAdmission` 是插件来源闭合的唯一入口：当冻结策略中的 `PluginMiddleware` 为 false 时，在读取插件目录之前直接返回 Closed，不加载 skills/agents/commands/MCP。见 `peri-middlewares/src/plugin/admission/plugin_source_admission.rs`、`production_chain_assembler.rs::plugin_face_closed`。
- 插件命令由 `.md` 文件生成 `plugin:<plugin>:<cmd>` 路由；当前 `PluginCommandHandler::execute` 只返回 `CommandOutcome::Inject(ctx.raw_text)`，源码注释明确“命令正文的完整执行语义（插件 IPC / prompt 模板展开）留待后续版本”。因此当前插件命令是**已登记但未完整执行**的扩展面。
- 插件 MCP server 的配置可来自 manifest 内联、引用 `.mcp.json` 或插件根 `.mcp.json` 回退；插件环境变量由宿主展开 `${PERI_PLUGIN_ROOT}`、`${PERI_PLUGIN_DATA}`。见 `peri-middlewares/src/plugin/loader.rs::extract_mcp_servers`、`mcp/config.rs::collect_plugin_mcp_servers`。
- 插件没有外部 hook 执行器：清单里的 hooks 字段不会被加载为回调；`hook_output_diagnostic_contract.rs` 专门验证退役 hook 数据不会增加命令或影响加载。插件也看不到宿主内部 Middleware 的 Rust trait 回调。
- 安装/市场管理路径存在，但没有发现生产路径自动调用 `MarketplaceManager::init` 做后台刷新；显式 `plugin/*` / `marketplace/*` RPC 与 `peri plugin` CLI 才会修改本地安装状态。安装代码没有发现签名或内容摘要校验；`MarketplacePlugin.sha` 被用作版本标签或 git 检出 revision，而不是可信摘要验证。见 `peri-middlewares/src/plugin/installer/install.rs`、`host_ports.rs`、`marketplace/`。
- 插件变化的影响范围：安装/卸载会刷新插件命令路由；插件 MCP pool 是装配期快照，已有会话不会自动获得新插件 MCP；`DiscoverMCP update` 只允许 Global/Project 来源，不允许 Plugin 来源。见 `peri-acp/src/host/requests/plugin.rs`、`docs/design/22-mcp-admission.md`。

### 3.3 插件选择、Swarm 输入与官方信封

**已核实观察**

- TUI 插件面板把插件 ID 加入待发输入，随同一个 input 身份进入会话；宿主合并显式选择、已移交输入的选择与 slash 插件来源，按 plugin ID 去重。只有同时匹配已安装插件与本会话可见的 dynamic Loader 时才生成给模型的指引；选择本身不触发连接、不改变审批/授权。见 `docs/design/21-plugin-selection.md`、`peri-agent/src/session/exec/executor/plugin_guidance.rs`。
- Swarm 的 `InputSubmission` 带有 `plugin_selections: Vec<String>`，原生 `POST /events` 可以接受 `pluginSelections`，并把它纳入输入指纹与幂等语义；输入指纹因此能区分不同插件选择。见 `peri-swarm/src/domain/input.rs`、`peri-swarm/src/http/request/events.rs`。
- 官方 `events` 信封不接受 `pluginSelections`：`resolve_official_envelope` 强制 `plugin_selections = Vec::new()`，且 `native_field` 检测到 `pluginSelections` 时拒绝与 `events` 混用。因此通过官方 OpenAI SDK 无法提交插件选择，必须走 Peri 原生提交形状。
- Mini 没有插件列表/目录 HTTP API；外部客户端无法从 Managed API 查询哪些插件 ID 可用、是否已安装或是否有可见 Loader。插件指引也不进入公开 API 事件，仅作为模型侧 system reminder 注入。

### 3.4 哪些是/不是插件体系基础

**已核实观察 + 推断**

- **可作为基础**：MCP 连接、准入、动态 Loader、工具目录、审批与冻结策略；插件包清单和安装记录；按会话冻结的能力策略；MCP 工具的资源/订阅/生命周期模型；外部 MCP 进程（如 memory plugin）的独立进程范式；MCP Apps 的协议级 UI 描述与 host 侧隔离范式（但其 facade/宿主尚不在 Mini 内）。
- **不是现成基础**：`swarm_stores`（历史/记忆数据）、Swarm 注册表（保存的 Agent/模板/Automation）、MCP Registry（外部 MCP 目录安装）、Vault（沙箱出站凭据）、Middleware（Rust 内部扩展点）、Dreaming（内置规则整理）、插件命令（占位执行）、插件 manifest 的未消费字段、任何“settings hooks”表述（源码未发现加载器）。
- **关键推断**：现有“插件”更像**可安装的能力包**，而不是可托管生命周期的插件进程。若目标需要插件提供后台任务、自定义 UI、事件钩子、独立存储或多租户隔离，就需要一个新的插件宿主/服务边界；不能靠继续堆叠 `PluginManifest` 字段和网关进程内加载来假装已经拥有。

### 3.5 安全风险观测：stdio MCP 子进程环境

**已核实观察 + 未验证风险**

- `peri-middlewares/src/mcp/client/process.rs::McpClientPool::spawn_stdio_transport` 构造 `tokio::process::Command` 后调用 `cmd.envs(env)`，源码中没有 `env_clear`；`peri-process/src/process_tree.rs` 只处理进程组/会话/清理，不清理环境变量。
- `scripts/mini.py::Supervisor` 给网关进程注入 `PERI_SWARM_API_KEY` 与两个带密码的 PostgreSQL DSN（由 `scripts/mini_pg.py::provision` 生成）；`peri-swarm/src/main.rs` 只移除 Vault 主密钥变量名，没有移除 API key/DSN；`PERI_SWARM_SETTINGS_PATH` 还指向模型配置文件。
- 因此，**静态推断**：宿主通过 `.mcp.json` 或插件启动的 stdio MCP 子进程会继承网关进程环境，理论上可以读取部署 API key、数据库 DSN 等敏感变量；这不是仅在“不受信远程调用方”才存在的问题，任何以同一用户运行的第三方 stdio MCP/插件都可获得。本文未执行运行时复现，列为**待验证安全缺口**；在插件体系落地前应明确子进程环境白名单/清理策略并补回归测试，而不是只依赖“只装可信插件”的部署约定。

## 4. GUI 的候选分离边界

### 4.1 候选方案对照

| 方案 | 接入方式 | 可获得 | 主要问题 | 判断 |
| --- | --- | --- | --- | --- |
| **A. GUI/BFF 作为 Mini 的 Managed API 客户端** | 浏览器/桌面 GUI → 自有 BFF → Mini HTTP/SSE；BFF 持部署 Bearer | 会话创建/追问/取消、turn/items/SSE、审批、原生 AskUser、subagents、artifacts、用量、环境；断线按 `seq` 续读；Mini 负责执行与持久 | 浏览器不能直连（无 CORS/TLS）；必须自带用户鉴权；功能面比 ACP 窄（文本输入、无配置项/队列/命令/计划投影、无 MCP Apps、无插件管理）；单操作者信任模型 | **推荐作为 Mini 路径的候选**（待用户确认目标与范围）；不改变 Mini 执行所有权。 |
| **B. GUI 作为 ACP 客户端 / 复用 `@peri-code/sdk`** | GUI 宿主本地运行 `peri acp` 或进程内 ACP Host；SDK 的 `ChatManager` + `ChatView`/`ChatReplica` 提供浏览器视图 | 最完整的本地交互面：权限/表单、配置项、输入队列、历史窗口、命令、插件管理；进程内/宿主路径可提供更多 ACP 方法（stdio 不暴露 `session/fork`）；MCP Apps 需客户端与部署实现并注入授权，SDK 当前未消费；浏览器只读视图与受控动作 | 是本地宿主协议，不是 Mini 的公网/多用户接口；没有 Swarm 的持久 Turn、Bearer/用户隔离和 Mini 调度；SDK 未发布新 npm 版本且需要宿主提供 transport/store/ownership；与 Mini 并行会形成第二执行面 | 仅适合“本地 Peri 宿主 GUI”产品线，或明确改建 ACP 桥；**不应当当作 Mini 后端客户端**。 |
| **C. GUI 服务独立持会话/执行循环** | GUI 直接调用 Peri Agent、另建数据库或另建 ACP Host | 理论上任意 UI/交互定制 | 第二套 agent loop、第二套会话所有权、状态分裂、工具/审批语义漂移；与 Mini/Peri 事实源冲突 | **拒绝**。独立层只能是视图/BFF，不得拥有执行。 |
| **D. 把 GUI 组件或 UI 状态塞入 Mini 网关/状态库** | 在网关中增加页面路由、把草稿/面板状态存进 Swarm 表 | 部署简单 | UI 生命周期和 Agent 生命周期耦合；重启/多会话/多客户端冲突；污染 Swarm 持久语义；变更表结构须用户批准 | **拒绝**。UI 可以消费 API，但不应成为 Swarm 执行层的一部分。 |

### 4.2 推荐候选：GUI/BFF 客户端（未批准）

**推断（候选方向，不是已批准设计）**

- 把 GUI 视为一个独立前端 + 可选 BFF：前端只渲染视图、收集输入、显示审批和 artifacts；BFF 负责用户登录、会话授权、CSRF/CORS、把用户动作映射为 Mini API 调用，并在服务端安全保存部署 Bearer。这样可避开 Mini 没有 CORS/TLS/多用户鉴权的现状，同时保持 Mini 作为唯一执行宿主。
- BFF 不得直接访问 Swarm 状态库或 Peri 会话库；所有会话读取与写入走公开 HTTP/SSE，从而保留 `logicalId`、幂等键、审批修订、游标与 502/409 语义。若确实需要跨设备 UI 偏好或草稿，另行设计 UI 自己的存储，不放进 Swarm 状态库。
- 前端把“事实”与“视图状态”分开：会话/项目/审批来自 API 和 SSE；选中的标签页、折叠状态、滚动位置、草稿、本地表单、GenUI 的 `$state` 属于客户端。BFF 可以缓存投影，但缓存必须可丢弃，不能成为第二事实源。
- 如果未来要求多用户/多租户或公网部署，当前 Mini 不是承载它们的安全边界：应升级到具备独立鉴权/配额/隔离的部署形态（或引入独立认证与租户层），而不是把 Mini 的部署 Bearer 分发给浏览器用户。

### 4.3 GUI 可依赖的投影与交互契约

| 需要 | 现有公开契约 | GUI 必须遵守的边界 |
| --- | --- | --- |
| 会话列表/详情 | `GET /v1/agents/sessions`、`GET /v1/agents/sessions/{logical_id}`；列表的分页、`agent_id`、`metadata` 过滤；`retrieve` 的 live overlay、沙箱状态与 usage 聚合 | 列表不是实时执行信号；`requires_action` 优先级高于 `in_progress`；不要用列表的 `usage:null` 推断没有用量。 |
| 实时输出 | `GET .../events` SSE；持久 `item` 带 `seq`；实时 `delta` 无 `seq`；`turn` / 官方帧事件；`gap` 结束流 | 先订阅再发输入可避免丢首轮；仅用持久 `item` 的 `seq` 作为恢复游标；用最后渲染的持久 `seq` 重连；心跳的 `lastItemSeq` 不是流进度，死会话也有心跳。 |
| 历史与 turn | `items`、`turns`、`turns/{id}/items`；`turns.*` 的公开字段；`items` 的官方投影与原始行 | 不要把 UI 轮次当作权威 Turn；不要把 `202` 当作执行完成；终态用 `turns` 复核，因为收尾帧可能不补发。 |
| 子 Agent | `GET .../subagents`、子 Agent 的 items/turns 只读接口 | Mini 不提供外部 `multi_agent` 编排，子线程不占独立 actor；GUI 只做观察，不能据此创建/接管子 Agent。 |
| 审批 | `sessions.retrieve` 的 `required_actions` 与 SSE `agent.session.requires_action`；`POST .../events` 回 `mcp_approval_request_result` | 必须绑定当前 `request_id`；旧 turn 的答复不能重定向到新 turn；重连先结算过期项再合并快照；审批送达失败与结算失败不同，不能一律当作用户拒绝。 |
| AskUser 表单 | 根会话 `required_actions` 的 `peri_elicitation_request`；`POST .../events` 回 `peri_elicitation_request_result` | 只支持原生 AskUser 表单（1–4 题、受控 choice/string/array 形状）；外部 MCP form/URL 不开放；声明缺失或生命周期取消不得伪造回答。 |
| 产物 | `GET .../artifacts`、单项、`DELETE`、`GET .../content`；内容读取支持单区间 Range、ETag、If-None-Match | 没有 REST 上传，上传只经模型工具 `upload_artifact`；未配置后端时四条路由 `503 storage_unavailable`；无 TTL/GC，删除只删元数据；`type=none` 只读 cwd 普通文件并拒绝 symlink。 |
| 输入 | `POST .../events` 的官方 message / 原生 text/attachments；`inputId` / `Idempotency-Key` | 原生要求显式输入键；官方信封无键时每次生成一次性 ID，重试会重复执行；当前只接受文本输入，图片/文件附件是契约缺口；同会话普通 turn 互斥返回 409。 |
| 恢复/控制 | `POST .../events` 的 cancel；`turns` 复核；无 live host 的 502 与 live open turn 的 409 | `202` 只是受理/投递；取消不保证停止，终态看 `turns`；`502 session_resume_required` 不是永久失败，需按恢复流程用新键输入；`local_stop_unconfirmed` 不得换键另起执行者。 |

### 4.4 视图状态、审批与产物的归属

**已核实观察 + 推断**

- **视图状态**：会话视图是客户端对 `items`/`turns`/SSE 的归约；Mini 不持久化 GUI 的面板、选中项、滚动位置、草稿、本地表单或 OpenUI/GenUI 状态。TUI 将这些放在 `App`/`VIEW_MODELS`/GenUI view state，SDK 放在 Yjs 文档与 `ChatReplica` 的只读视图；这些都不能被当作 Swarm 事实。
- **审批状态**：Swarm 状态库持久的是审批事实与快照（item、`required_actions`、结算原因）；客户端 UI 的“弹窗已打开”只是展示状态。GUI 应以服务端待办为准，展示动作前不得自行推断工具只读或批准结果。
- **产物**：`swarm_artifacts` 是 Swarm 拥有的元数据，blob 由部署的 OpenDAL 后端保存；GUI 只读列表/内容/按契约删除。插件自己的文件或运行日志不应写入 `swarm_artifacts` 表，除非先定义并批准相应的上传/归属契约。
- **自定义 UI 状态**：GenUI 的 `@Set` 只应在客户端本地状态中执行；`@ToAssistant` 应转成正常的输入提交；`@OpenUrl` 需客户端校验 URL  scheme，并由 UI 决定是否打开；不得让模型文本直接触发后端工具/命令或绕过审批。TUI 当前明确不支持 `@Run`、`@OpenUrl`；SDK 的 OpenUI 由宿主决定 action 路由（`peri-tui/src/kit/message_area/genui_action.rs::dispatch_action`、`npm-packages/@peri-sdk/README.md` 的 OpenUI 段落）。

### 4.5 自定义 UI / GUI 的三条现有路线

**已核实观察**

1. **文本中的生成式 UI（GenUI / OpenUI）**：模型在 assistant 文本中输出围栏程序，客户端解析并渲染；这是“客户端渲染能力”，不是插件。Rust 侧 `peri-genui` + `peri-tui-components::genui` 识别 `gen-ui` 围栏，组件库固定在 Rust；TUI 的 `TUI_SESSION_INSTRUCTIONS`（`peri-tui/prompts/tui.md`）把它注入会话指令，按钮支持本地 `@Set/@Reset` 与 `@ToAssistant`，`@Run`/`@OpenUrl` 明确不支持。SDK 侧 `@peri-code/sdk/openui` 识别 `openui` 围栏，使用固定 32 组件库和 `@openuidev/react-lang`，由宿主提供 action 处理；两者围栏名、组件库、提示词和渲染器独立维护。**这意味着 GUI 需要先选定一套生成式 UI 契约（或明确兼容两套），并把它作为客户端行为，而非 Mini 功能。**
2. **MCP Apps（`ui://` 资源 + 沙箱 iframe）**：协议级外部 UI 扩展。Peri 已有 ACP facade（`peri/mcp/apps/*`、`SessionAppsFacade`、`InteractionRouter`、`RequestLedger`），但：`PERI_MCP_APPS` 只启用协议/连接 profile；受控六种 Apps 方法需要 `SessionAuthorizationPort`，而当前 stdio 生产装配不注入该端口，因此默认 `entitlement_denied`；仓库不实现 iframe/CSP/Permissions Policy/`postMessage` 的 Web Host；Swarm HTTP 没有 Apps 路由；TUI、SDK 也不消费 Apps 能力。见 `docs/design/25-mcp-app-relay.md`、`peri-acp/src/host/apps_facade.rs`、`session_entitlement_gate.rs`、`side-projects/mcp-apps/check-peri.ts`、`docs/reference/mcp-ecosystem.md` §6。
3. **静态宿主 UI（TUI 面板、SDK 组件、未来 GUI 页面）**：插件面板、MCP 面板、审批弹窗等属于宿主自己编译/发布的功能，不是外部插件注入的代码。当前没有“插件安装一个页面/导航入口”的通用契约。

**推断**：如果目标 GUI 需要“插件自带界面”，最小可行路线通常是先支持 GenUI/OpenUI（模型生成，受固定组件库约束），而不是执行插件 HTML/JS；若必须支持第三方 UI，采用 MCP Apps 风格的 iframe + host bridge，并把 iframe/CSP/权限/entitlement 放在 GUI 宿主层，而不是 Mini 网关。若要把 MCP Apps 暴露给 Mini 的 HTTP 客户端，需要新增公开 HTTP 投影和授权契约；这属于新设计，不能假定现有 ACP facade 自动可用。

### 4.6 GUI 当前的能力缺口与产品含义

**已核实观察：必须在 GUI 设计中显式声明的限制**

- **输入**：Managed API 只支持文本输入（`ContentBlock::Text` / `input_text`），没有图片/文件附件；如果 GUI 要支持附件或富媒体，需要先扩 Managed API 与 Swarm 存储/MCP 桥接契约，不能靠 UI 端伪造。
- **交互面**：Managed API 没有 ACP 的 `session/set_config_option`、`session/update_config`、输入队列 `session/input/*`、命令/技能命令目录、`session/fork`、rewind、历史窗口、插件管理、`mcp/list`/`mcp/control` 等公开端点。模型可以在创建/更新接口中声明，但 `AgentDefinition` 的多个属性只接受官方默认值（如非默认 `reasoning`、`text`、`service_tier`、`multi_agent.enabled` 等返回 422），也没有 ACP 的配置项协商机制；GUI MVP 不能默认具备 TUI 的完整配置/命令 UI。
- **展示面**：Swarm 的 `ItemKind` 为 message/thought/tool_call/tool_update/tool_result/receipt/approval，官方事件是子集；没有独立 plan/todo、reasoning 摘要、命令增量、环境/预算事件；子 Agent 靠只读 REST 查询。若 GUI 需要计划面板、任务队列或实时工具细节，需评估现有 raw item payload 是否足够，或提出新的公开投影契约。
- **插件**：没有插件列表/选择/安装 API；`pluginSelections` 只能通过原生 `POST /events` 提交，且没有目录查询；插件产生的引导只给模型，不向 GUI 显示。GUI 若要做插件选择器，需要新增插件目录契约或由 BFF 从插件控制面读取，不能读取网关进程的 `~/.peri` 目录来冒充 API。
- **安全**：没有 CORS/TLS/用户登录/租户隔离；部署 Bearer 可执行本机命令。浏览器直连不可行；把 Bearer 放进前端 Bundle/localStorage 会放大泄露面；BFF 必须做真正的用户认证和会话级访问控制，且不要把 Mini 当作多租户授权服务。
- **可用性语义**：`202` 不是完成；`sessions.retrieve` 的 `turn` 为空不能单独判死；心跳不是流进度；实时 delta 不落库、重放只给合并行；收尾事件可能不补发；这些必须在 GUI 的重连与终态 UI 中正确呈现（参考 `docs/reference/swarm-agent-integration.md` §5–§7）。

### 4.7 GUI 不应进入 Swarm Mini 的部分

**推断（与现有架构边界一致）**

- 不应把 GUI 的组件、页面、CSS/JS 资源、iframe host、会话视图缓存或交互弹窗状态放进 `peri-swarm` 网关进程或 `swarm_*` 状态表。
- 不应为 GUI 在网关内新增第二个 Agent 循环、第二个 ACP Host 调度器、第二套审批判定或直接调用 `peri-agent`/`peri-middlewares` 的运行路径；GUI 只通过公开契约发起用户动作。
- 不应让 GUI 读取/写入 Swarm 的 PostgreSQL 表、Peri 的会话库、sandbox 工作区或内部 artifacts MCP 端点（内部端点只服务宿主注入的 MCP，且 nginx 拒绝 `/v1/internal/`）。
- 不应把部署 Bearer 当作终端用户身份；若 GUI 需要用户账户、分享、多租户或公网访问，应作为独立接入层/部署能力设计，不假设 Mini 已提供。
- 不应在未获批准时增加表、列、索引或改变 `SWARM_STATE_CONTRACT`；如果 GUI 需要持久化跨设备偏好，先决定归属（GUI 服务自有存储 vs 新的已批准接口）。

## 5. 插件体系的候选分离边界

### 5.1 先把四类“插件相关物”拆开

**推断（术语拆分，不是新规范）**

1. **能力包（package）**：manifest、版本、技能/代理/命令声明、允许的能力与依赖。它回答“装了什么、来自哪里、是否有更新”。
2. **能力运行时（runtime）**：真正执行工具、后台任务、事件或 UI 的进程/服务。当前只存在 MCP server（stdio/HTTP）与外部 memory plugin 的进程级范式；原生插件包本身不提供 runtime。
3. **能力接入（capability boundary）**：Agent 如何发现与调用能力——当前是 MCP 工具/资源/订阅、ToolSearch/ToolInvoke、MCP 准入与审批、会话冻结。
4. **管理与分发（control plane）**：安装、启停、版本/来源、信任、权限、配置、按用户/会话分配、审计。当前分散在 CLI/ACP/TUI 的插件管理和 MCP Registry 客户端中，Mini HTTP 没有这些能力。

如果不先拆开这四类，就会把“插件市场”“MCP server 安装”“Swarm 保存的 Agent”“宿主内部 Middleware”误当成同一个可扩展点。

### 5.2 候选方案对照

| 方案 | 边界 | 优点 | 风险/缺口 | 判断 |
| --- | --- | --- | --- | --- |
| **A. MCP-first 外部能力** | 插件包只声明 skills/agents/MCP 配置；可执行部分以独立 MCP server/进程提供；Peri Host 仍作为 MCP client 与工具准入点 | 复用现有 MCP 连接、ToolSearch、审批、资源/订阅、子会话继承与冻结；无需改变 Agent 循环；memory plugin 已有先例 | 不是完整的插件生命周期/UI/hook 体系；插件 UI 仍需额外协议；当前 Mini 对外只能声明 HTTP MCP，宿主本机 stdio 插件加载在网关进程内；需要解决环境继承、签名、权限与安装管理 | **最接近现有架构的候选方向**（待裁决）；适合先做外部能力与工具型插件。 |
| **B. 独立插件服务/宿主 + MCP/UI 协议** | 独立控制面管理包、版本、信任、权限、存储与分配；独立执行宿主运行 MCP server（或受控进程/容器）；通过 MCP 向 Peri 发布能力，通过明确的 UI 协议向 GUI 发布界面/交互 | 隔离不受信代码；插件拥有自己的生命周期、数据、凭据与升级回滚；可支持多用户/租户；不污染 Swarm 状态库；GUI 可独立消费插件目录与 UI 描述 | 新服务/新进程/新协议/新存储；需要认证、租户/权限、网络、观测、配额与运维；UI 协议（GenUI 组件规范或 MCP Apps）必须另定；实现量最大 | **若插件需要可执行后台、UI、独立存储或多租户，这是清晰分离的候选**；须先由用户批准边界与存储模型。 |
| **C. 扩展 Swarm 注册表承载插件定义** | 在 `swarm_agents` / 环境模板或新表里保存插件 manifest、绑定与版本，由 Swarm 网关加载 | 对外 API 看似统一；可复用注册表分页/冻结 | 把插件分发/运行时塞进 Swarm 状态库；当前模板/Agent 明确拒绝 plugins；需要新表/字段（须批准）；网关进程仍不是隔离的插件宿主；与 Cluster/多租户语义冲突 | **不建议作为默认方案**；除非用户明确要“Swarm 托管的插件资源”且接受新 schema 与信任模型。 |
| **D. 网关进程内加载可执行插件/回调** | 在 `peri-swarm`/ACP Host 进程加载插件代码、hook、UI 或调度器 | 开发快；可直接用宿主内部状态 | 与“Mini 单进程、Bypass、系统账号”叠加，第三方代码获得网关权限与（当前静态可见的）环境秘密；违反“宿主不加载外部回调”的现行设计；难以做崩溃隔离/升级/多租户；容易形成第二执行循环 | **拒绝**；与现有架构原则和信任边界冲突。 |

### 5.3 推荐候选的分层职责（待用户确认）

**推断：以下为候选分工，不是已批准设计。**

| 层 | 应拥有 | 不应拥有 |
| --- | --- | --- |
| Peri Agent | RCRA 循环、模型请求、工具调用、取消、审批/交互裁决、会话内 MQ/子 Agent、最终回答 | 插件安装/市场、GUI 视图状态、Swarm 持久 Turn 账本、插件自己的数据库 |
| ACP Host / Middleware 装配 | 会话能力冻结、工具目录、MCP client、工具权限与审批、MCP 资源/订阅、技能/agent 目录、历史与配置 | 插件包分发/更新、插件运行时进程托管、GUI 渲染、跨会话租户调度 |
| Swarm Mini | 公开会话身份、Managed API、持久 turn/item/input/approval、环境绑定、注册表资源、artifacts 元数据、双库隔离与恢复 | 插件运行时、插件市场/签名/生命周期、UI 组件/状态、通用 secret store、用户体系 |
| 插件控制面/服务（若需要） | 插件包与版本、来源/完整性、安装/启停/升级回滚、权限声明、绑定/分配、插件数据与凭据引用、审计 | 不直接写 Swarm/Peri 数据库；不代替 Agent 执行循环；不持有会话执行所有权 |
| 插件运行宿主（可使用独立进程/容器） | 执行第三方 MCP server/工具逻辑、插件自己的后台任务与状态、插件 UI 资源/后端；按自身协议暴露能力 | 不直接访问 Swarm 状态库/Peri 会话库；不读取网关 Bearer；不把自己的任务混入 Swarm 的 Turn/审批账本 |
| GUI/BFF | 用户认证（如需要）、视图投影、输入/审批交互、客户端本地状态、插件管理页面的前端展示（调用控制面 API） | 不执行 Agent 循环；不直接落库；不把插件 HTML/JS 放进主应用上下文而不隔离 |

### 5.4 插件契约应覆盖的要素

**推断（供后续设计/评审清单，不是既定规范）**

- **身份与声明**：插件 ID、版本、来源、作者/签名、依赖、支持的能力类型；与 MCP server 名、工具名、技能名、agent 名的命名空间和冲突规则。要区分“插件包 ID”与“MCP server 名”“工具名”；当前已有 `plugin:{plugin}:{server}` 与保留名冲突规则可参考，但不要把内部命名泄漏给外部客户端。
- **准入与选择**：安装不等于准入；选择不等于授权。需定义用户/会话能看见哪些插件、哪些 MCP server 被装配、工具可见性与执行权限分别如何判定；保持 `allowed_tools` 只收窄、`require_approval` 与选择正交的原则（`docs/design/63-swarm-environments.md`、`docs/design/21-plugin-selection.md`）。
- **生命周期与冻结**：安装/启用/升级/回滚在何时影响已有会话？现行原则是会话创建时冻结能力/策略，运行中的 Reason/Act 视图不因磁盘变化漂移；新能力只能在下一次 Reason（MCP 目录刷新）或新会话/新宿主装配生效。插件更新不能偷偷改变正在执行的 turn 或其工具/审批边界。
- **运行时隔离**：第三方代码不应在网关或 Host 进程内运行；独立进程/容器/沙箱，明确文件系统、网络、环境、CPU/内存与退出清理；stdio MCP 子进程必须使用最小环境，不能继承网关部署密钥与数据库 DSN。当前 `spawn_stdio_transport` 的继承问题应优先验证。
- **存储归属**：插件数据、索引、缓存、日志归插件宿主或独立 store；Swarm 状态库只保存 Swarm 事实；Peri 会话库只保存会话事实。禁止跨库直接写入、共享可变文件或拿 `metadata` 当插件数据库。任何新表/列/索引需用户批准。
- **凭据**：插件自己的 secret 由控制面/secret manager/插件运行时管理；不要复用网关 Bearer、不要塞进前端、不要默认使用 Vault（当前 Vault 是 Sandbox 出站环境变量凭据，不是通用插件密钥库）。工具调用中的 headers/credentials 由宿主装配，不进入模型可见投影。
- **UI 扩展**：先决定是固定的 GenUI/OpenUI 组件渲染，还是 MCP Apps 类 iframe；不论哪种，插件 UI 不得在主 GUI 上下文直接执行任意 JS，必须可沙箱化、可撤销、有 CSP/权限/大小预算；按钮动作映射为正常用户输入/受控 API，而不是绕过 Agent/审批的后门。
- **生命周期/观测**：插件安装、启停、调用、错误与版本变化要能定位，但不复制执行账本；调用身份沿用 MCP/会话/工具调用身份；日志不得泄露插件秘密、模型凭据或网关 DSN。
- **失败语义**：插件不可用、版本不兼容、连接失败、需要授权、关闭未完成时，应显式失败并保持旧状态；不得自动回滚成“无插件”而悄悄扩大/缩小权限，也不得自动重试有副作用的工具。

### 5.5 现有实现与候选边界的张力

**已核实观察**

- 当前 `MiniFull` 在进程内启用插件来源，`peri-acp` 装配器在宿主机上读取 `~/.peri/plugins` 与项目插件设置，并把插件 skills/agents/commands/MCP 注入会话；`PluginSourceAdmission` 位于 `peri-middlewares`，由 `HostCapabilities.plugins` 控制。这意味着“插件加载”已经与 ACP Host/Mini 进程装配耦合，而不是独立插件服务。**推断**：若要把插件体系从 Mini 中清晰分离，需要决定：
  1. Mini 是否继续作为“受信本机插件宿主”（保留 `MiniFull` 的本地加载，仅把外部不受信插件交给独立服务）；还是
  2. Mini 只消费插件服务发布的 MCP 能力/配置，不再读宿主插件目录。
  两种选择都涉及部署、信任与配置权威，不能靠文档措辞解决。
- 当前没有插件控制面的 HTTP API、没有按会话/用户的插件分配模型、没有插件字段进入 Swarm 注册表；`environment.plugins` 非空直接 422。若 GUI 需要插件管理或选择器，需要新建控制面或 API 契约；不能擅自把插件 ID 塞进 Swarm `metadata` 或增加表。
- 当前插件命令执行是占位、插件 manifest 有未消费字段、插件 MCP 变更不热更新、插件来源没有签名校验；这些是“现有插件包还不等于插件平台”的直接证据。
- 当前 stdio MCP 子进程环境继承是静态可见的隔离缺口；在把第三方 runtime 接入前应修复或验证。
- 当前 MCP Apps 有 ACP facade 与协议实现，但没有 GUI 宿主、没有 Mini HTTP 投影、stock stdio 默认拒绝受控操作；因此它只能作为**候选协议基础**，不能声称“已有可用的插件 UI 平台”。

## 6. 反模式与风险清单

| 反模式 / 风险 | 为什么应避免 | 依据 |
| --- | --- | --- |
| GUI/插件服务另起 Agent 循环或直接持有 Session 执行权 | 形成第二执行者、双重写历史、工具/审批/取消语义漂移；与单执行者与唯一事实源冲突 | `docs/design/01-architecture.md`、`docs/design/40-acp-protocol.md`、`docs/design/45-sdk-ownership.md`、`docs/design/65-swarm-session-scheduling.md` |
| GUI/插件直接读写 Swarm 或 Peri PostgreSQL | 绕过事务、幂等、turn 状态机、恢复证明与权限边界；会破坏双库隔离 | `peri-swarm/src/bootstrap/stores.rs`、`docs/design/60-swarm-host.md` |
| 把 UI 状态、插件数据库或插件调度写进 `swarm_*` 表 | 混淆会话事实与展示/插件生命周期；需要 schema 变更且未经批准；重启/多客户端会失真 | `peri-swarm/src/store/postgres/schema.rs`、`CLAUDE.md` 工程原则 |
| 在网关/ACP Host 进程里加载第三方插件代码或外部 hooks | 获得网关进程系统权限与可能的环境秘密；违反当前“不加载用户/项目/插件回调”的设计；难以隔离崩溃与升级 | `docs/design/04-middleware-system.md`、`docs/design/60-swarm-host.md`、`peri-middlewares/tests/hook_output_diagnostic_contract.rs` |
| 把插件选择当作授权，或把 `allowed_tools` 当扩大权限 | 选择只产生模型指引；工具可见性、审批与执行权限分别校验；权限只能收窄 | `docs/design/21-plugin-selection.md`、`docs/design/63-swarm-environments.md` |
| 浏览器直接持有 Mini 部署 Bearer 或直连网关 | Mini 无 CORS/TLS/用户授权；部署 Bearer 可执行本机命令；跨域浏览器直连不可用 | `peri-swarm/src/http/auth.rs`、`docs/reference/swarm-agent-integration.md` §11 |
| 把 `logicalId`、`request_id` 或会话 URL 当作认证凭证 | `logicalId` 是路由身份；审批身份是不透明 ID 但必须按当前会话/宿主绑定校验 | `peri-swarm/src/domain/identity.rs`、`peri-swarm/src/domain/approval.rs` |
| 依赖 `202` 或 SSE 心跳判断执行完成/存活 | `202` 只表示受理；心跳只证明连接，死会话也发心跳；终态需读 `turns` | `docs/reference/swarm-agent-integration.md` §7.2、`peri-swarm/src/http/sse.rs` |
| 用同键重试恢复旧执行，或用正文去重 | 同键只重放收据，不会补执行；正文相同的新键会重复调用模型；恢复需新键并理解旧 Turn 结算 | `docs/reference/swarm-agent-integration.md` §5.1、§7.3 |
| 把 MCP Registry、插件 marketplace、Swarm 注册表、Vault 混为一个“插件注册表” | 它们的持久位置、权威与生命周期完全不同；混用会导致错误的数据归属与权限判断 | `docs/design/32-mcp-registry-client.md`、`docs/design/62-swarm-registry.md`、`docs/design/63-swarm-environments.md`、`docs/design/21-plugin-selection.md` |
| 插件 stdio 子进程继承网关全部环境 | 可能暴露部署 API key、数据库 DSN 或模型配置路径；违反最小权限 | 见 §3.5 的静态证据；**未验证**，需运行时确认 |
| 把 MCP Apps 直接嵌入网关或主 GUI 上下文 | 仓库不实现 iframe/CSP/host；stock stdio 缺少授权端口默认拒绝；跨域/脚本隔离责任必须由 Host 承担 | `docs/design/25-mcp-app-relay.md`、`peri-acp/src/host/apps_facade/session_entitlement_gate.rs` |
| 未批准就新增插件/UI 表或迁移 | 项目规则要求数据库表结构由用户明确批准；当前 schema 已有双库契约与严格初始化/迁移校验 | `CLAUDE.md`、`peri-swarm/src/store/postgres/schema.rs` |
| 跨层模型泄漏：把 Swarm 投影、ACP DTO、Peri 会话模型和 GUI view model 混用 | 各层身份、字段与生命周期不同；直接透传会泄露内部 id、MCP headers/凭据、沙箱路径或 artifact token，也会让 GUI 依赖内部结构而非公开契约 | `docs/design/01-architecture.md`、`peri-swarm/src/domain/session_agent.rs`、`domain/environment.rs`、`http/internal_artifacts.rs`、`docs/design/50-tui-data-flow.md` |

## 7. 未决问题：需要用户裁决或设计确认

1. **GUI 产品位置与信任模型**：GUI 是单用户本机桌面应用，还是浏览器/多用户服务？它是否必须只通过 Swarm Mini（HTTP/SSE）连接，还是允许“本地 Peri + ACP/SDK”的另一条产品线？如果是多用户/公网，需要明确独立认证、租户隔离与部署形态，不能沿用 Mini 单操作者假设。
2. **GUI 的 MVP 契约范围**：是否接受 Managed API 当前限制（文本输入、官方事件子集、无计划/配置项/命令/输入队列控制、无 MCP Apps、无插件管理）？需要哪些必须新增的公开接口（例如附件输入、配置项投影、MCP Apps、插件目录/选择）？新增接口应属于 `docs/design/61` 的扩展，还是独立的 GUI 适配层？
3. **GUI 的认证/部署边界**：是否采用 BFF 持有部署 Bearer？BFF 的用户认证、会话授权、CSRF/CORS、TLS、日志与密钥管理由谁负责？是否仍保持回环监听？这些不应靠“浏览器本地存储”绕过。
4. **插件定义**：目标插件只是现有声明式包（skills/agents/commands/MCP），还是需要第三方可执行 runtime、后台任务、事件、独立 UI？插件是否允许 hook？若需要 hook，必须明确它与现有“不加载外部回调”和 Mini `Bypass` 的安全冲突。
5. **插件控制面与存储归属**：插件目录、安装记录、版本/来源、签名与信任由谁管理？如果引入独立插件服务，其数据库/对象存储/凭据 store 是否独立？是否允许在 Swarm 状态库新增表/列（须用户批准，当前不应假设）？谁来审批新 schema？
6. **插件按谁分配、何时生效**：插件是全局/项目/用户/会话级？更新是否只影响新会话，已有会话是否必须重启 Host？需要跨设备同步的 UI 偏好/草稿是否属于插件服务或 GUI 服务，而不是 Swarm 状态库？
7. **插件运行时与宿主边界**：stdio MCP/插件进程是否继续由 Peri Host/Mini 进程拉起？是否要求独立 OS 账号/容器/沙箱？网关环境是否清除 API key、DSN、模型凭据后才允许子进程？这些需要形成可测试的安全契约。
8. **UI 扩展协议选择**：GUI 只做固定 GenUI/OpenUI 渲染，还是要支持 MCP Apps 类第三方 UI？如果支持，谁实现 iframe/CSP/postMessage host、谁注入 `SessionAuthorizationPort`、如何把 Apps 暴露给 Mini HTTP 客户端（或 GUI 改为 ACP 路径）？
9. **文档不一致的裁决**：schema v5/v6 的参考文档更新、`settings hooks` 的能力声明、插件命令占位与 `pluginSelections` 仅原生支持、MCP Apps 的 stock stdio 默认拒绝等，应按 `STD-INDEX-002` 分类并同步到权威文档/测试；不能把旧表述当作新设计依据。
10. **插件签名与升级策略**：是否接受仅“可信操作者手工安装”的模型，还是需要 marketplace/registry 的签名、版本 pin、自动更新策略？当前安装没有发现签名验证，自动更新也不是默认行为。

## 8. 设计缺口与可验证的下一步

### 8.1 文档核对与收敛（后续集成任务处理，不在本文改已有文件）

- 核对并统一状态库版本：以 `SWARM_STATE_SCHEMA_VERSION = 6` 为准，修正 `docs/reference/swarm-mini.md`、`deploy/peri-swarm-mini/README.md`、`docs/reference/swarm-agent-integration.md` 中的 v5 表述；同时保持 `docs/design/60-swarm-host.md` 与源码一致。
- 明确 “settings hooks” 的现状：要么删除/改写能力声明，要么指出具体实现/部署开关；在未找到实现前，不应在插件设计中把它列为已有能力。
- 在参考文档中补上 `pluginSelections` 仅原生提交、官方 `events` 信封不支持的事实；说明插件命令当前仅为路由占位；说明 MCP Apps 的 stock stdio entitlement 边界与 Mini 无 Apps HTTP 路由。
- 记录/验证 stdio MCP 子进程环境继承问题；若确认为风险，形成安全修复任务与回归测试，不把“只装可信插件”当作唯一缓解。

### 8.2 可先做且不触碰 schema 的原型/契约测试

1. **GUI BFF 最小客户端原型（只使用公开 API）**
   - 用 `openai`/HTTP 客户端驱动 Mini：创建会话、流式首轮、追问、取消、审批、原生 AskUser、artifacts 列表/读取、子 Agent 查询。
   - 验收条件：不直接访问数据库；SSE 断线能以最后持久 `seq` 续读；`gap` 后重连；`202` 不显示为完成；`409 turn_in_progress`、`502 session_resume_required` 有独立 UI 状态；审批/表单回答绑定当前 `request_id`；错误不泄露密钥；浏览器端不含部署 Bearer。
   - 记录哪些界面需求无法由现有 API 满足（附件、配置项、计划、插件选择、MCP Apps），作为是否需要新契约的证据。
2. **GenUI/OpenUI 客户端渲染契约测试**
   - 选定一种围栏/组件规范（或明确双支持）；验证流式未闭合回退、链接校验、按钮只产生用户输入/受控前端动作、不在主上下文执行任意脚本；测试忙/流式期间禁用动作。
3. **外部 MCP 插件边界原型（不改 Mini、不改 schema）**
   - 以一个独立 HTTP MCP server 模拟插件能力，通过会话声明的 HTTP MCP 接入，验证工具发现、ToolSearch/ToolInvoke、`allowed_tools` 收窄、`require_approval`、重连/关闭与故障；验证插件生命周期不依赖 Swarm 表。
   - 用独立进程验证 stdio MCP 的环境清理（修复或测试 `spawn_stdio_transport` 的前置条件），确认子进程拿不到 `PERI_SWARM_API_KEY` / DSN 等敏感变量。
4. **插件控制面最小契约（仅在用户同意新增边界后）**
   - 先定义只读目录/版本/来源/可分配范围与显式安装/启停的 HTTP 或本地控制面契约；明确幂等、权限、审计与失败语义；不先写表，不把插件定义塞进 `swarm_agents`/`environment_template`。
   - 若需要会话级插件绑定，先写清楚它与现有 `pluginSelections`、MCP 声明、冻结策略、环境模板的关系，再决定是否需要 Swarm API/schema 变更；schema 变更单独提交用户批准。
5. **MCP Apps 可行性验证（如果 UI 需要第三方界面）**
   - 明确目标：GUI 走 ACP 还是 Mini HTTP？若走 ACP，验证 GUI 是否实现 Host 的 iframe/CSP/entitlement；若走 Mini HTTP，先写新的公开投影与授权设计，不在网关内直接塞 Apps facade。
   - 先在独立 GUI 宿主中验证沙箱、能力/授权拒绝、资源/工具回调与审批路径，再讨论与 Mini 的集成。

### 8.3 建议的验收信号

**推断**

- GUI 侧：重启 Mini 后历史仍可读；断线续读不重复/不丢持久 item；审批过期/已结算/送达失败有不同 UI；取消后以 `turns` 为准；无 live host 时提示恢复而不是报“会话不存在”；API key 不出现在前端 Bundle、日志或插件进程。
- 插件侧：卸载/升级不影响正在运行的 turn；新会话或下一次显式刷新才看到新工具；未授权插件不能通过选择获得工具；插件故障可定位且不扩大权限；插件进程不能读取网关秘密或直接访问 Swarm/Peri 数据库。
- 文档侧：所有关键陈述能指向源码/测试；候选方案与新 schema 均标注“待批准”；`docs/reference/README.md` 的索引更新由后续集成任务完成。

## 9. 证据清单与未验证项

### 9.1 权威设计与标准

- [总体架构](../design/01-architecture.md)
- [配置来源与权威](../design/02-configuration-authority.md)
- [MetaHarness](../design/03-meta-harness.md) · [Middleware](../design/04-middleware-system.md)
- [工具系统](../design/20-tool-system.md) · [插件选择](../design/21-plugin-selection.md) · [MCP 准入](../design/22-mcp-admission.md) · [内置路由](../design/23-mcp-builtin-routing.md) · [MCP Registry 客户端](../design/32-mcp-registry-client.md)
- [ACP 协议](../design/40-acp-protocol.md) · [ACP stdio](../design/41-acp-stdio.md) · [ACP MCP 控制](../design/42-acp-mcp-control.md) · [MCP Apps](../design/25-mcp-app-relay.md) · [交互 broker](../design/43-interaction-brokers.md)
- [宿主 SDK Chat](../design/44-sdk-chat.md) · [SDK 执行归属](../design/45-sdk-ownership.md) · [TUI 数据流](../design/50-tui-data-flow.md)
- [Swarm 宿主](../design/60-swarm-host.md) · [Managed API](../design/61-swarm-managed-api.md) · [Swarm 注册表](../design/62-swarm-registry.md) · [环境/MCP/Vault](../design/63-swarm-environments.md) · [会话调度](../design/65-swarm-session-scheduling.md) · [Sandbox 实例](../design/67-sandbox-instance.md) · [Vault 运行时](../design/68-sandbox-vault-runtime.md)
- [Memory plugin](../design/70-memory-plugin.md) · [Swarm 历史/记忆库](../design/72-swarm-agent-stores.md) · [Swarm Dreaming](../design/73-swarm-dreaming.md)
- [跨模块架构契约](../standards/architecture-contracts.md) · [标准索引](../standards/index.md) · [环境变量](../standards/environment-variables.md)
- 参考：[Swarm Mini 本机运行](swarm-mini.md) · [外部 Agent 接入](swarm-agent-integration.md) · [MCP 生态](../reference/mcp-ecosystem.md) · [WASM 历史研究](wasm-host-ecosystem.md)

### 9.2 关键源码入口（路径 + 符号）

- **Mini 装配/生命周期**：`peri-swarm/src/bootstrap/mini.rs::run_mini`；`bootstrap/modes.rs::{assemble_mini, MiniSessionHost}`；`bootstrap/launch.rs::run_until`；`bootstrap/stores.rs::Stores::open`；`bootstrap.rs::{BootstrapConfig, from_env_for_mode}`；`config.rs::{DeploymentApiKey, parse_bind, parse_session_idle}`；`store/postgres/process_lock.rs::{distinct_databases, try_process_lock}`。
- **调度/执行**：`peri-swarm/src/service/production.rs::ProductionSwarmService`；`dispatch/port.rs::SessionCommands`；`dispatch/local/{directory,entry,idle,admission}.rs::{LocalSessionDirectory, KeyEntry, IdleScheduler, LocalAdmission}`；`dispatch/cluster/{actor,client}.rs::{SwarmActor, RivetDispatch, ACTOR_NAME}`；`actor/service/factory.rs::SessionFactory`；`actor/service/{api,control,turns,handoff,retirement,lifecycle}.rs::{AcpSwarmService, TurnGate, LocalHandoff}`；`actor/runtime/{host_open,incoming}.rs::{AcpChild::build, read_loop}`；`domain/identity.rs::{LogicalId, ActorKey}`；`domain/workspace.rs::resolve_cwd`。
- **存储/schema**：`peri-swarm/src/store/postgres/schema.rs::{SWARM_STATE_SCHEMA_VERSION, SWARM_STATE_CONTRACT}`；`swarm_v3_schema.sql`、`swarm_v4_schema.sql`、`swarm_v5_schema.sql`、`swarm_v6_schema.sql`、`vault_schema.sql`。
- **HTTP/投影/交互**：`peri-swarm/src/http/mod.rs::{build_router, gateway_router, artifact_router}`；`http/auth.rs::{guard, authorized}`；`http/sse.rs::{create_response, event_response}`；`http/request/events.rs::{resolve_event, resolve_submission, resolve_official_envelope}`；`domain/{input,event,official,official_item,item,approval,elicitation}.rs`；`actor/reader/`、`actor/service/turns.rs`。
- **能力/制品/Vault**：`peri-swarm/src/actor/runtime/capabilities.rs::DeploymentCapabilityProfile`；`artifacts/{mod,mcp}.rs::{ArtifactMcpKey, ...}`；`http/{artifacts,internal_artifacts}.rs`；`config_artifacts.rs`；`vaults/`、`config_vaults.rs`；`http/{request/environments,template_request,request/mcp}.rs`。
- **ACP/TUI/SDK**：`peri-acp/src/host/stdio/mod.rs::run_acp_stdio`；`peri-acp/src/host/assemble/host_capabilities.rs::{assemble_server_config_with_capabilities, assemble_server_config_with_mcp_apps, HostCapabilities}`；`peri-acp/src/host/requests/request_dispatch.rs`；`peri-acp/src/host/requests/plugin.rs`；`peri-acp/src/host/apps_facade/session_entitlement_gate.rs::SessionEntitlementGate`；`peri-tui/src/launch.rs::attach_acp_with_transport_route`；`peri-tui/src/acp_client/acp_deployment.rs::AcpDeployment`；`peri-tui/src/kit/message_area/genui_action.rs::dispatch_action`；`npm-packages/@peri-sdk/src/chat/{manager,service,action}.ts`；`view/{chat-view,chat-replica}.ts`；`openui/{fence,prompt,library}.tsx`。
- **插件/MCP/记忆**：`peri-acp-types/src/plugin.rs::{PluginManifest, LoadedPlugin, PluginManagerPort}`；`peri-middlewares/src/plugin/{types,loader,config,admission/plugin_source_admission}.rs`；`plugin/marketplace/`、`plugin/installer/`；`peri-middlewares/src/host_ports.rs::PluginManager`；`peri-middlewares/src/mcp/{config,admission,discover_tool}.rs`、`mcp/client/{process,mcp_client_pool}.rs`、`peri-middlewares/src/mcp/registry/`；`peri-mcp-core/src/registry/`；`peri-config/src/mcp_{registries,global_write}.rs`；`peri-middlewares/src/mcp/apps*.rs`；`peri-swarm/src/memory/{mod,dreaming,sources}.rs`；`npm-packages/memory-plugin/{package.json,README.md}`。
- **测试入口**：`peri-swarm/src/actor/runtime/capabilities.rs`（Mini/Cluster 能力测试）；`peri-swarm/tests/it/http_contract/`（events/sdk_boundary/mcp/official_cancel）；`peri-swarm/tests/it/{openai_environments_test,http_templates_test,internal_artifacts_mcp_test,subagents_test,streaming_test}.rs`；`peri-swarm/src/store/postgres/{schema_test_v4,schema_test_v6}.rs`；`peri-middlewares/tests/hook_output_diagnostic_contract.rs`；`peri-acp/src/host/prepared_deployment_test.rs`；`peri-tui/src/kit/panels/plugin/`；`npm-packages/@peri-sdk/tests/{chat-view,session-view,interaction-projection,history-pagination}.test.ts`、`test/openui/`。

### 9.3 未验证或缺证据项

- **未运行运行时验证**：本文是静态源码/设计核对，没有启动 Mini、Mock 模型、真实 PostgreSQL/Rivet 或测试套件；因此“行为性结论”均以源码合同与既有测试入口为依据，不等于本机通过。
- **NSH 与外部 GUI 客户端**：仓库只有文档链接与 `examples/swarm-mini-ops`（官方 `openai` SDK 的恢复/观察示例），没有 NSH 本体或真实 GUI 的运行证据。
- **MCP Apps**：有 ACP facade 与协议测试/实验脚本，但 stock stdio 受控操作默认 `entitlement_denied`；没有仓库内的 Web Host/iframe 实现，没有 Mini HTTP 投影，TUI/SDK 未接入。
- **stdio MCP 环境继承**：静态阅读显示 `spawn_stdio_transport` 未清理环境、Mini 网关环境含 API key/DSN；尚未在真实 Mini 上验证子进程可见内容。
- **插件签名/供应链接管/自动更新**：当前源码未发现签名校验与生产后台 marketplace 刷新；不同部署/手工配置下的实际行为未验证。
- **插件命令与命令正文执行语义**：加载器与 `PluginCommandHandler` 当前仅占位透传；后续命令 IPC/prompt 展开是否有独立设计未核实。
- **“settings hooks”**：当前源码没有对应能力 loader；文档与代码的差异需要在权威文档/测试中收敛，本文不选择其中一方。
- **schema v5/v6 文档修订**：已定位差异，但按任务约束未修改 `docs/reference/README.md` 或其他现有文档；后续集成任务需同步。
- **多用户、多租户、公网部署、CORS/TLS、真实推理吞吐**：Mini 与现有文档均未提供这些验收；任何 GUI/插件平台方案不能把 Mini 的本地验证结果外推为生产能力。
- **GUI 具体技术栈与视觉/交互规范**：本文只讨论职责与协议边界，不预设 Web/桌面框架、组件库或渲染实现。
