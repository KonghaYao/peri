# peri-acp-types 代码索引

更新：2026-12-27

模型认证账号引用的纯校验入口为 `model.rs::valid_account_reference`：原样接受 1–128 个 ASCII 字母、数字、下划线或连字符；`peri-config`、TUI Login 与 credentials Store 共用，Store 保留最终校验。

> 速查表：把「我想做什么」映射到文件。细节以代码为准。历史迁移批次与旧机制取代过程由 Git 历史保留，本文件只描述现行实现。
> 依据：peri-acp-types/src/lib.rs、docs/standards/architecture-contracts.md、源码（本 crate 无 CLAUDE.md）

## 架构速览

配置输入通道契约在 `src/configuration.rs`：`ConfigurationRequest::ReadEnvironment`
按名称读取配置 provider 环境，`ConfigurationValue::Environment` 保留缺省状态；
`WriteTextIfUnchanged { expected, content }` 描述目标文件字节 CAS，`Bool(false)`
表示冲突，expected 的 None 与空正文不同。该契约只描述来源 I/O，不定义有效配置；
typed schema、默认值、领域合并、scope/revision/explain/update 归
[`peri-config`](peri-config.md)，本 crate 不反向依赖 core 或业务消费者。

- 定位：契约类型层（type contract layer between layers）——被 peri-agent、peri-acp、peri-middlewares、peri-runtime、peri-tui、peri-workflow、peri-controller、peri-resources 共同依赖（各 Cargo.toml 均声明 `peri-acp-types`）；定义共享类型/枚举/trait；session 契约还包含共享队列、inbox 唤醒、cron task owner 与 cancel 判定，执行编排由 Agent 层负责
- 事实源矩阵（本层定义、他层 re-export 或消费）：`identity`（AgentId/EventEnvelope/CancelRequest）、`event_v2`（三层事件 + `*_event_to_executor`）、`compact`（CompactConfig/CompactOutcome）、`history_window`（open/page/seek 请求、双向游标、读取票据、body 分块与错误码）、`tools`（BaseTool）、`session`（TurnId/MessageQueue/AgentRuntime）、`messages`（BaseMessage/MessageContent）
- 后台任务 kind 映射：`tasks.rs` 的 `BgTaskKind::{as_str,task_agent_name,reminder_source,completion_source,rank,cancel_channel}` 是唯一映射点；`MessageSource::is_background_completion` 供 Receive 判定后台终态，两者集合由 `tasks_test.rs` 交叉锁定（含 wire 字面量与全变体覆盖）
- 消费方式：peri-agent 大量 re-export（`src/agent/events_v2.rs`、`src/tools/mod.rs`、`src/agent/compact_v2/config.rs`、`peri-agent/src/session/attempt_context.rs`、`src/messages/mod.rs`、`src/error.rs`）；peri-acp 消费事件映射与 cancel（`src/event/mod.rs`、`src/host/prompt_handle.rs`）；controller/runtime 直连 identity（`peri-controller/src/controller.rs`、`peri-runtime/src/runtime.rs`）
- 稳定不变量：身份三元组 + epoch/attempt 不可复用（防迟到消息命中新实例）；`SessionSeq` 单调且**不实现 Default**（缺失必须显式 `Option`）；v2 事件强制携带 `attempt_id` + `agent_id`；v1 `ExecutorEvent` 仅作协议序列化面载体，发射统一 v2（ARC-EVENT-001）

## 速查表

| 我想做什么 | 主文件 | 入口/关键函数 | 关键逻辑 |
| --- | --- | --- | --- |
| 改项目、工作区与执行绑定协议 | `src/workspace.rs` + `src/store/mod.rs` + `src/session_resources.rs` + `src/peri_caps.rs` | `ProjectId`、`WorkspaceId`、`SessionBinding`、`ResolvedWorkspace`、`ThreadScope`、`ScopedThreadQuery`、`WorkspaceErrorData`、`ThreadStore::{validate_session_binding,reassert_session_binding}`、移除的 execution-recovery capability | 身份独立于路径；存储接口封装发现、binding 校验与 SQL scope，不提供会话执行租约或只读 ownership 准入；无绑定历史会话无法本机核实时按 `WorkspaceError::UnverifiedLegacyOwner` 给出可完成的下一步（不冒充「绑定数据不支持」），无绑定的子会话在父会话未被本机接纳时按 `WorkspaceError::UnverifiedParentBinding` 给出「先加载父会话」的下一步。`validate_session_binding` 与 `reassert_session_binding` 现在执行同一套检查（归属关系与 cwd 可用性，均不启动 Git 发现）；文件对象身份与发现快照不参与准入。扩展经 sessionWorkspaceV1 协商，错误不得当空列表或 legacy 绑定。历史分页能力 `peri.historyPagination` 也走同一 `PeriCaps`（缺省 false，只有客户端显式声明才为 true）；历史窗口 `peri.historyWindowV1` 同样只接受显式 true，默认 false，准入按当前连接。`peri.sessionRecoveryV1` 保留 caps/wire 键但置 false，已无 dirty reset RPC。 |
| 改会话 MCP 工具白名单 `allowed_tools` | `src/mcp_tool_policy.rs`（新）+ `src/plugin.rs`（`McpServerConfig.allowed_tools`） | `ToolAllowlist::{parse,denies_all,admits,declared_names}`、`ToolAllowlistError`、`MAX_TOOL_NAME_BYTES`/`MAX_ALLOWED_TOOL_NAMES` | 唯一解析权威：`null`/`{}`/`{read_only:false}`/`{tool_names:null}` 不收窄；`[]` = 拒绝全部；字符串数组与 `{tool_names}` = 原始名集合（字节相等、区分大小写）；`{read_only:true}` → `read_only_unavailable`（注解不得作为授权依据）；未知键/非字符串/空串/超长/超量 → 稳定 reason。字段 `#[serde(skip)]` + 手写 `Deserialize` 恒 `None`：配置 wire 不提供该能力。回归 `mcp_tool_policy_test.rs` |
| 改历史窗口协议类型 | `src/history_window.rs` + `src/history_window/request.rs` + `src/history_page.rs` + `src/session_resources/history_window.rs` + `src/peri_caps.rs` | `HistoryWindowRequest::{Open,Page,Seek}`；`HistoryWindowAnchor`/`HistoryWindowCursor`/`HistoryWindowMetadata`/`HistoryReadTicketBinding`；`HistoryBodyDescriptor`/`HistoryBodyChunk`；`HistoryCommittedTail`/`HistoryInheritedSnapshot`；`HistoryWindowError::{code,reason}` | `history` 与旧顶层字段互斥，未知字段/kind fail-closed；source wire 为 `"own"` 或 `{"inherited":{"frozenSnapshotId","ancestorThreadId"}}`；response 无顶层 `bodyDescriptors`，oversize descriptor 只在 `items[].body`；错误码稳定映射；`HistoryBodyChunk` 校验 offset/大小/nextOffset/complete；旧 `HistoryCursor` 语义不变 |
| 改有效集与继承存储契约 | `src/session_resources.rs` + `src/store/mod.rs` | `load_active_snapshot`；`load_message_flags`；`InheritedContext`；`store_inherited_context`；`SessionHistoryWindowBounds`；窗口端口默认 `Unsupported` | 有效集在存储侧按 `excluded=0` 过滤；窗口端口未实现必须失败而非空页；inherited payload/flags 一次性冻结，父会话变化不改写；`ThreadStore` 是迁移桥，消费方以 `SessionResources` 为准 |
| 改独立 fork 来源读取契约 | `src/session_resources.rs` + `src/store/history.rs` | `SessionResources::load_fork_snapshot`；`remap_fork_history` | 显式 fork 读取合并冻结 inherited 与 own 历史，仅物化冻结 roots 授权范围内的归档；补入正文标记 recovery_only，保持 excluded 且 rewind 不激活；固定来源尾界并验证目录/成员身份；归档成员字节与摘要校验唯一在加载边界完成，纯规则重映射目标来源、消息与依赖 ID 只做结构校验；`restore_compact_order` 写入强校验，`restore_compact_order_read` 遇坏元数据保留 canonical 顺序并告警；未实现端口返回 Unsupported |
| 改模型历史回查契约 | `src/context_archive.rs` + `src/session_resources.rs` | `ArchiveCatalog` / `ArchiveMember` / `ArchiveRoot`；`ArchiveReference`；`ArchiveReadRequest` / `ArchiveReadResponse`；`ContextArchiveReadPort`；`read_archive_metadata` / `read_archive_chunk(s)` / `ArchiveChunkBatch` / `inherited_archive_root` | digest-bound 引用不授予权限；固定尾界、目录和 canonical 分块有界；模型请求不接受 session ID；未支持端口返回 Unsupported，不加载全史兜底 |
| 存储 v2 的 Machine / Workspace 归属类型 | `src/workspace.rs` | `MachineId`、`MachineInfo`、`MachineIdentityKind`、`WorkspaceInfo`、`WorkspacePathSource` | 纯契约类型；schema、迁移与资源接口实现见 [Resources 索引](peri-resources.md)，类型本身不构成存储隔离 |
| 导出会话树契约 | `src/session_export.rs` + `src/session_resources/session_resources.rs` | `SessionResources::export_session`、`ExportEvent` | 有界通道传输树、节点、消息和字段片段，生产者成功返回后才允许发布 |
| 改历史分页读取契约 | `src/history_page.rs` + `src/session_resources.rs` + `src/store/mod.rs` | `HistoryCursor`（`encode`/`decode`，身份 = thread + 锚点 MessageId + 浏览范围起点）、`HistoryCursorEnvelope`（结构版本 + 浏览/投影身份 + 内层游标；`verify_structure_version`）、`HistoryPage` / `HistoryPageItem`（含不透明 `position` = 存储序键）、`HistoryPagePlan`（`plan` 按长度定页 / `body_ids` 阶段二只取本页 / `materialize` 装配）/ `HistoryPageCandidate`（身份 + 存储序键 + 编码长度，不含正文）/ `HistoryPageRow`、`HistoryPageBounds`（浏览范围边界：最旧一条 + 范围身份）、`HistoryForwardCursor`（向前方向游标：`after`/`tail` = 存储序键文本，`encode`/`decode`/`rowid_bounds`）、`HistorySegment` / `HistorySegmentPlan`（`plan` / `body_ids` / `materialize`）、`HistoryCursorError`（Malformed/CrossSession/Expired）、`SessionResources::load_history_page` / `history_page_bounds` / `load_history_segment`、`resolve_browsing_range`、`PersistedPayload::displayable_to_client` | 游标不依赖新增存储列：起点即快照 token，锚点或起点消失（rewind/删除）即 `Expired` 失败关闭，绝不回退到最新一页；**破坏历史范围的提交（rewind / 精确删除）推进结构版本**，旧游标在进入存储之前就按版本失效（同 `Expired` 分类），而后续追加或新的异步压缩不使游标失效（在途浏览不被打断）。一页分两阶段（同一快照）：阶段一只读「id + 存储序键 + 正文长度」最多 `limit + 1` 行，阶段二只取本页那些行的正文——多读的那一条候选行正文**永不进内存**（REQ-H03）。页内正序，`next_cursor = None` 才是到头（空页 ≠ 到头）；System 与仅模型受众 reminder 推进位置但不入页；单条超预算独占一页且游标仍推进。`position` 是 `rowid` 原样给出的不透明整数，只在同一 `snapshotToken` 内可比（合并契约见模块文档）。`history_page_bounds` 与页读取同一条边界查询（有界单行，不扫线程）：`range_head = None` 就是「没有更早历史」（初始 load 据此给 `nextCursor = null`），`range_token` 取持久化 id **原文**（分页比较的就是这一列，两侧不各转一次）；默认实现 `Unsupported` 失败关闭。**向前方向**（canonical 完整回放，REQ §5.3）：`HistoryForwardCursor` 固定本次回放的区间（首段读那一刻的最大 `rowid`），判据是 `rowid <= tail` 的**数值**上界、不要求 `tail` 那一行还在；`HistorySegmentPlan` 与分页同构但方向相反（候选行升序、`limit` + 字节预算定段、第一条超预算独占一段、`limit = 0` 且有剩余行是 `InvalidInput` 而不是空段），段内**不过滤** excluded/System/仅模型受众 reminder（可展示性是出口投影的事），继承区只在首段；`next_cursor = None` 只表示没有更多自有行，`load_history_segment` 默认实现 `Unsupported` 失败关闭 |
| 改会话关闭读回契约 | `src/session_resources.rs` | `SessionResources::{finish_close,close_settlement}`、`CloseSettlement` | `Finished` / `Pending` / `Unknown` 表达关闭持久化事实，不携带或比较执行 owner token；执行唯一性与接管由 `peri-sdk` 负责，types 不再提供 `ExecutionOwnerToken`、`SessionExecutionLease` 或 `ReadOnlyAdmission`。 |
| 改会话进入时的恢复契约 | `src/recovery.rs` + `src/session_resources.rs` + `src/session/mq.rs`, `src/session/in_memory_mq_store.rs`, `src/session/message_queue.rs` | `SessionRecovery::enter`；`RecoveryReport`/`RecoveryScope`/`RecoveryError`；`RecoveryView`/`RecoveryViewStatus`/`RecoveryFailureView`；`RecoveryErrorKind::blocks_execution`；`SessionResources::{load_recovery_scope,load_interrupted_threads,settle_work_state_after_turn}`（默认 `Unsupported`/`Unsupported`/无条件 idle）；`InterruptedThread`；`MessageSource::SessionRecovery`；`MqFilter.kinds` | 恢复入口是业务上的会话激活动作，历史展示不调用；报告是调用结果不落表；失败保留 `SessionResourceError` 原始分类不提前字符串化。`RecoveryView` 是 `_meta.peri.recovery` 的 wire 投影（camelCase）：`ok`/`partial`/`failed`，`Corrupt`/`ReadOnly`/`NotFound` 标 `executionBlocked`，`Unavailable`/`Superseded`/`Unsupported` 不阻断。跳过原因含 `Idle`/`Stopped`/`AssemblyFailed`/`Superseded`/`AlreadyRunning`（后者表示本进程已准备/启动或 MQ 仍有一条未消费 entry；`ParentNotLive` 仅留作 agent 侧取值，Host 不再产生）。`MqFilter.kinds` 为空不过滤；内存与 SQLite/remote 投影共用同一份 Rust 过滤，无 schema 变更。`settle_work_state_after_turn` 是收尾专用的条件收敛：具备事务能力的后端在存储内确认没有待处理 `EnsureProcessing` 才写 `idle`，不覆盖 `stopped`；无事务能力的默认实现退回无条件 `idle`。`load_interrupted_threads` 只返回根子树中非根、`active`、`work_state ∈ {idle, stopped}` 的候选（`InterruptedThread`）；本进程活实例与 close 未结清由 Host 过滤，旧代际库无工作意图列时返回零候选。默认实现 `Unsupported` 是显式失败，不能当成「没有要收敛的 child」。 |
| 改后台任务与外部执行排空契约 | `src/tasks.rs` | `TaskManager::{spawn_owned,register_live_agent,begin_external_execution,execution_cancel_token,shutdown,settle_completed,retry_pending_deliveries}`、`OnBgCompleteFn`、`ExternalExecutionGuard`、`TaskShutdownReport`、`TaskRecord` | 请求取消与实际停止分开；owned 完成先确认交付再发布终态，失败保留结果供重试；UI活跃数不是执行证据；pending/in-flight 不可假装排空，默认 external settlement 不绕过交付；`TaskRecord` 可选增量字段（`initiator_session_id`、`child_thread_id`）用 `#[serde(default, skip_serializing_if)]` 保持旧快照 JSON 可读、`None` 不落键；`child_thread_id` 是后台 Agent 任务真实线程身份，与 `task_id` 不得由 `bg-` 前缀推导；恢复 child 的父任务投影经 `register_live_agent` 建立 live inbox 与取消令牌，`child_thread_id` 填写原 child thread（见 `session-durability.md` §5.3） |
| 改无结果终态写入契约 | `src/session_resources.rs` + `src/session_resources/terminal_settlement_outcome.rs` | `SessionResources::{finalize_child_terminal,settle_terminal_without_result,settle_retained_mq}`；`TerminalSettlementOutcome::{Settled,AlreadyTerminal}` | 只允许 `active → 终态` 一次写入：已终态返回 `AlreadyTerminal` 且不改写任何列，child 不存在为 `NotFound`。默认实现统一返回 `Unsupported`，不写任何部分事实；具备单事务/单批能力的 adapter 必须覆写三条结算（本机 SQLite 单事务；远端 `commit_effects` 托管批，含关闭结算的提醒、MQ 水位删除与计数更新）。`finalize_child_terminal` 与 `settle_retained_mq` 的成功是原子提交证据：前者按结果稳定 ID、后者按提醒稳定 ID 与 MQ 水位幂等；已终态 child 的重复或变化结算（含 panic 兜底）返回既有成功 no-op（不改写终态、不追加结果，跨 thread ID 仍冲突）；无结果终态按既有终态幂等。 |
| 改后台 Shell 输出引用/报告通知 | `src/event.rs` + `src/tasks.rs` | `BackgroundTaskResult::shell_output`、`ShellOutput`、`TaskManager::finalize_bg_shell`、`BackgroundTaskResult::to_notification` | 可选 DTO 保持旧数据可读；stdout/stderr 路径、完整性、落盘错误与已知退出码由采集端提供；通知不携带 shell 输出正文，DTO 不执行文件 I/O；非 shell 成功子代理报告正文在 `to_notification` 限制 4,000 tokens（保留头尾并注明完整报告在子线程可经 `resume` 取回），避免完成提醒绕过父会话单步工具预算 |
| 改用户待发送 wire 契约 | `src/session/user_input.rs` + `src/session/message_queue.rs` + `src/event_v2/{types,executor_mapping}.rs` + `src/peri_caps.rs` | `EnqueueUserInputRequest` / `DispatchUserInputsRequest` / `TakeBackUserInputRequest` / `UserInputQueueSnapshotRequest`；`UserInputQueueSnapshot` / `UserInputQueueReceipt`；`SESSION_INPUT_CLOSING_REASON`；`withdraw_user_inputs` | generation/revision、稳定输入及命令身份、实际运行 request ID；dispatch 的 `inputIds` 固定发送集合，重试不得从队列重新全选；回执不代表模型已消费。steering 时序由 Agent mailbox 裁决，不是独立 wire 请求；只精确撤出 UserInput，不影响后台消息；三个 canonical 事件经既有 ACP 链路投影，能力为 `peri.userInputQueue`（ARC-EVENT-001）；`pluginSelections` 由独立子能力 `peri.userInputQueue.pluginSelections` 门控（定义见 `src/peri_caps.rs`），Host 可以只支持队列而不支持选择；选择随 `input_id` 冻结，撤回恢复与快照/receipt 一并往返，未协商该子能力时客户端保留草稿与选择；`SESSION_INPUT_CLOSING_REASON` 是会话关闭时输入变更拒绝的 `data.reason` 稳定 wire 标记 |
| 改旧 Compact 上下文的传输兼容 | `src/compact_reminder.rs` + `src/system_reminder.rs` | `legacy_compact_reminders`；`encode_legacy_system_reminder` | 精确识别 plain-text Human 的文件/Skill 回注及摘要格式，仅在模型投影和 ACP replay 出口生成 Legacy reminder；保留数据库原文，分块并转义正文，不提升可信来源；kind 区分 `compact_file` / `compact_skill` / `compact_summary`，供客户端显示简短类型标题 |
| 改 compact 继承与失败契约 | `src/store/mod.rs` + `src/session/execution.rs` + `src/error.rs` | `InheritedContext`；`ThreadStore::{store_inherited_context,load_inherited_context}`；`PromptResult::default`；`AgentError::CompactPending` | 版本化 payload/flags 快照校验版本与 ID 完整性；缺失 PromptResult 默认不可恢复热历史；请求超窗时让出执行等待后台摘要发布；无法安全缩减、摘要失败或自动压缩关闭时返回显式 `AgentError::CompactBudgetUnrecovered`，不再转发 provider；比例/驻留触发后台调度不阻塞 loop，仅超窗为等待边界；ARC-COMPACT-001 |
| 改旧投影兼容与历史变换 | `src/projection.rs` + `src/store/{history,history_projection}.rs` | `MessageProjectionDirective`；`ArchiveGroupLink`；`remap_fork_history`；`rewind_projection_updates` | format 1 / policy 3，目录与动作分离；fork 目标来源/ID/依赖与内容摘要一起重建；rewind 原子撤销残缺组与失效入口；回归 `store/history_archive_test.rs` |
| 改 CompactConfig 阈值 | `src/compact.rs`、`peri-agent/src/agent/stages/compact/compact_stage.rs` | `CompactConfig`、`apply_env_overrides` | Async Compact 阈值默认 0.65、硬顶 0.95；旧 `auto_compact_enabled`/`auto_compact_threshold` 为反序列化别名，已废弃的 `auto_compact_target` 被忽略；`compact_user_message_max_tokens` 默认 20,000（并受窗口/5 与阈值扣除固定请求前缀余量限制）；独立驻留预算默认 128 MiB。压缩按纯前缀替换，前缀替换为 compact 信息、尾部原样保留，最终请求超窗且无法继续缩减时返回显式 `AgentError::CompactBudgetUnrecovered`，不再由 provider 返回超窗错误；后台摘要写内存槽位不阻塞 loop，仅超窗为等待边界 |
| 改 System Reminder 契约/codec/筛选 | `src/system_reminder.rs` + `src/session/message_queue.rs`, `src/session/inbox.rs` + `src/store/mod.rs` + `src/event.rs` | `SystemReminder` / `TrustedSystemReminderFactory`；`encode_system_reminder` / legacy parser；`QueuedPayload::SystemReminder`、`InboxHandle::push_system_reminder`；`PersistedPayload::SystemReminder`；`ExecutorEvent::SystemReminder { reminder, source_agent_id }`；`EventSink::push_system_reminder` | producer 只构造 trusted canonical DTO；`MessagePolicy` 与模型受众决定 wake，kind/severity 不授予调度权；模型 wire 编码仅在 transcript 投影边界；持久化与 ACP event 保留结构化字段，未知/损坏版本 fail closed；`source_agent_id` 是子 Agent 经父会话转发的展示归属，只影响客户端标注，不参与受众/投递/消费判定，也不持久化 |
| 改 reminder 出口投递判定 | `src/system_reminder.rs` | `ReminderFilter::allows_dto`（与 `allows` 同一优先级）；`reminder_delivered_to`；`reminder_egress_allowed` | 出口（模型投影 / ACP live / replay / stdio）必须先按目标 audience 判定：受众 → 版本校验 → `Required`（仅声明受众内不可屏蔽）→ `DiagnosticOnly` → kind/source/category/severity → 默认；出口唯一额外放行引擎就地投影的 Legacy 显示通知（`allow_legacy_projection`，恒 Configurable、生产者构造期禁止），未声明受众仍然拒绝 |
| 改 cron 触发预算/身份/载荷 | `src/cron.rs` | `MAX_CRON_PROMPT_BYTES`；`validate_cron_prompt`；`cron_trigger_body` / `cron_trigger_prompt`（唯一编解码权威）；`cron_trigger_reminder`；`cron_firing_delivery_id` | 创建端与消费端共用同一预算；metadata 只放 task/firing 身份与 `prompt_bytes`，正文承载原始指令，超预算显式拒绝；delivery_id 由 task+firing 派生（重试复用、新触发新身份） |
| 改 BaseTool trait / is_direct 默认值 | `src/tools.rs`（trait 事实源；`peri-agent/src/tools/mod.rs` re-export；实现方在 peri-middlewares 各工具） | `BaseTool`；`is_direct`（默认 **false** = deferred）；`context_retention`（受信任 builtin 声明或 `PreviewOnly`）；`timeout`（默认 120s）；`definition`（组合 name/desc/params）；`derive_title_from_name`；`ToolContext`（含 `invocation_id` / `origin` / `tool_call_id` / `session_id` / `attribution`） | 默认值即行为契约：新工具不覆写 `is_direct` 即为 deferred（经 ToolSearch 发现）；`context_retention` 默认 PreviewOnly = 仅允许有暴露/回查保证的结果预览，禁止未知交换整组退场；`ToolContext` 只读借用 state，工具不可绕过 dispatch 统一写入；`attribution` 由 canonical dispatch 绑定（模型批次从真实 `AttemptContext` 投影 `ModelTurn`；App/Host 入口从 typed 来源派生 `AppAttachment` / `HostRequest`），是工具侧交互归属的唯一来源，工具不得自行拼装归属或生成 turn 身份 |
| 改交互归属与 session entitlement | `src/interaction.rs` + `src/session_authorization.rs` | `InteractionAttribution`（归属**事实**：`ModelTurn{session_id,binding}` / `AppAttachment{app_id,attachment_id,connection_epoch}` / `HostRequest{namespace,seq}`；`from_invocation_origin` 从 typed 来源派生、`owner()` 是归属→owner 的唯一映射）；`TrustedInteractionOwner`（`Model{session_id,turn_id,attempt_id}` / `App{app_id,attachment_id,connection_epoch}` / `Host{namespace,seq}`；`model` / `app` / `host` 构造 + `session_id` / `kind` / `model_turn`）；`UserInteractionBroker::request(owner, ctx)`；`AttachmentId` / `ConnectionEpoch`；`SessionAuthorizationPort::grant` / `SessionGrant::covers` / `SessionEntitlementRequest` / `SessionCapability` | 归属是**路由输入**且只能由持有真实事实的调用方铸造（middleware 从 `BeforeToolState`，工具从 `ToolContext`，Host 从入口）；拿不到事实必须显式拒绝（`UnansweredCause` 中与事实相符的变体），不得伪造归属或降级为自动批准。`SessionAuthorizationPort` 是**授权消费**端口（默认实现恒 `None` = fail-closed），与只服务运行时数据访问的 `SessionAccessPort` 是两件事，不得互相替代（设计 §4.3）；消费方 = ACP facade 的 entitlement 门 |
| 改 CancelRequest 三元组 | `src/identity.rs`（`CancelRequest` 事实源；`CancelPolicy` 事实源 `src/thread/types.rs`） | `CancelRequest::new(identity, policy)`（clear_queue 默认 **false**）；`with_clear_queue`；`AttemptIdentity`（四元组） | 定位四元组 (session_id, session_epoch, turn_id, attempt_id)，**幂等判定取三元组** (session_id, turn_id, attempt_id)；epoch 不可复用（`SessionEpoch::next` 只增）；cancel ≠ 清除待办；消费方仅传递不解释语义：controller `cancel`（controller.rs）、runtime `cancel`（runtime.rs）、`RuntimePort::cancel`（`src/runtime.rs`）、prompt_handle（peri-acp / peri-agent） |
| 改 v2 事件枚举与身份提取 | `src/event_v2/types.rs`（`src/event_v2.rs` 保留公共 re-export） | `RenderEvent` / `StateEvent` / `ObserveEvent` / `Event` / `AttemptErrorReason`；`attempt_id` / `agent_id` | 三层事件强制携带 `attempt_id` + `agent_id`；`StepCommitted` 与 `AttemptSuspended` 保持 Render FIFO，`ObserveEvent::AttemptError` 携带 `AttemptErrorReason`，ProtocolEvent 保留系统提醒的协议载荷；类型定义不持发送端或执行状态 |
| 改事件通道与容量 | `src/event_v2/bus.rs` | `EventBus::new` / `emit_render` / `emit_state` / `emit_observe`；`EventHandles` | render/state 是有界 mpsc，try_send 满时立即丢弃；observe 是有界 broadcast，慢消费者 lag；drop_timeout 兼容保留但不参与重试 |
| 改 v2 → Executor 协议转换 | `src/event_v2/executor_mapping.rs` | `render_event_to_executor` / `state_event_to_executor` / `observe_event_to_executor` | 穷尽匹配，None 分支有明确过滤理由；`ObserveEvent::LlmCallEnd.usage` 是 `Option<peri_model::TokenUsage>`，映射原样透传（`None` 不得折叠成 `Some(0,0)`；v1 类型本就是可选，无 u64→u32 截断）；`request_id` 与 usage 独立；chunk 透传消息级 message_id，工具的 `message_id` 仍由 `attempt_id` 派生（v1 兼容）；`ExecutorEvent::ToolStart.origin_message_id` 是**独立可选字段**，原样透传（缺省 None），不得用 `attempt_id` 或 `message_id` 替代（前者是执行身份纽带，后者是 v1 兼容语义）；`origin_readable: Option<bool>` 同样原样透传（`Some(true)` 可回读、`Some(false)` 嵌套/不可回读、None 旧载荷未知）；共享转换的 source_agent_id 为 None，子 Agent 转发器注入 child 来源；SubagentStart/Stop 透传 child_agent_id；SubagentStart 另透传 parent_tool_call_id（父 Agent 工具调用身份，TUI 配对依据，None = 无工具上下文） |
| 改 MessageContent 判空（is_empty） | `src/messages/content.rs`（`MessageContent`；`peri-agent/src/messages/mod.rs` re-export） | `is_empty`；`text_content`；`content_blocks`；`has_tool_use`；`strip_system_reminders` | 判空按变体：`Text(s) => s.is_empty()`（**不 trim**——纯空白字符串不算空）、`Blocks/Raw` 判 vec 空；消费方（如 peri-agent `is_keepgoing`）须用本函数判空，禁止 trim 替代 |
| 改 AgentId/TurnId 身份类型 | `src/identity.rs` + `src/session.rs` | `AgentId`（identity.rs，UUID v7：`new`、`from_uuid`、`TryFrom<String>`）；`TurnId`（session.rs，`new`、`as_uuid`）；`SessionEpoch`（initial=1）；`AttemptId`；`SessionSeq`；`EventEnvelope` | 全部基于 uuid v7（时间有序）；身份构造必须经显式构造器（`SessionSeq` 不实现 `Default`，缺失用 `Option`）；`EventEnvelope` 身份字段（`attempt_id` / `agent_id`）由事件源填充、session_id 由 Runtime 聚合补打（模块注释），mapper 不得临时补齐；`UnstampedEvent.attempt_id` 同值语义 |
| 改事件 schema 握手能力 | `src/peri_caps.rs` | `PERI_EVENT_SCHEMA_KEY` / `PERI_EVENT_SCHEMA`；`PeriCaps.event_schema` / `consumes_peri_events` / `uses_event_schema_two` / `from_client_meta` / `to_agent_meta` / `all_enabled` | 声明 `peri.agentEvent` / `peri.agentActivity` / `peri.userInputQueue` 任一事件能力时必须声明整数 `peri.eventSchema: 2`；该字段出现但非整数/非 2 同样拒绝；成功仅在事件能力下回显 `2`；`all_enabled()` 含 `eventSchema: 2` |
| 加 v2 事件变体（全链路） | `src/event_v2/{types,executor_mapping}.rs` → Agent emit → `peri-acp/src/event/forwarder.rs` → TUI | 枚举变体、身份提取与 `*_event_to_executor` 分支；`event_v2/{types,bus,executor_mapping}_test.rs` | 新变体显式映射或说明过滤原因，并覆盖 ACP 转发及客户端消费；Agent 公共路径保留同一类型 identity（ARC-EVENT-001） |
| 改 cancel 判定 / AgentRuntime 注册表 | `src/session/agent_runtime.rs`（`src/session.rs` 保留 public re-export） | `AgentRuntime`；`cancel_cascade_agents`；`cancel_all_agents`；`cancel_cascade_in`/`cancel_all_in` | 注册条目持有 thread_id/token/policy/status；Independent 子 agent 不随父取消，仅随 session 根取消；无新增注册表或 token owner |
| 改消息队列 / inbox 语义 | `src/session/message_queue.rs`, `src/session/message_policy.rs`, `src/session/inbox.rs`, `src/session/mq.rs`, `src/session/in_memory_mq_store.rs`（根 session 保留 public re-export） | `MessagePolicy` / `ExecutionBinding`；`ThreadMqStore` 与 `Mq{Input,Entry,Filter,EnqueueOutcome,ReceiveOutcome}`；`MessageQueue::{enqueue,query,cancel_user_input,discard_system_injected_for_attempt,send_inputs,receive,begin_receive,await_wake,close_admission,is_admission_closed}`；`SessionInbox::await_wake` | 策略分离 required/optional、激活和模型可见性；kind/source/severity 不能授予调度权。队列事实在 `thread_mq`，`enqueue` 持久提交成功才算接纳；有 runtime 时 `enqueue`/`enqueue_batch` 的在途凭证与写提交同属 owned 任务（#512 取消安全）；`receive` 由持有 permit 的 Loop 在同一事务写入 `messages` 并删除 MQ 行，`enqueued_at, id` 是唯一消费顺序；同一 ID 已入历史返回已移交事实而不重复写入。内存只保留唤醒信号与运行期发送选择；过期 run-bound 指导 Suppressed，Passive 不独自 Reason。用户取消只接受 `UserInput`；失败 attempt 的内部清理只经 `discard_system_injected_for_attempt` 以 `Suppress` 删除尚未被 Receive 选中的 `SystemInjected` 行，不写历史、不放宽用户取消契约；`MessagePolicy::execution_scoped` 声明非唤醒的分执行绑定：同一执行正常提交，其他执行 Suppress。关闭结算在读取 MQ 前关闸并等待在途写入；闸门是门面状态（`QueueClosed`），同一 thread 的新 bind 重开。回归 `queue_mq_test.rs`、`queue_{wake,policy}_test.rs` 与 `session/mq_test.rs`，设计见 [Thread MQ](../../docs/design/14-thread-mq.md) |
| 改执行失败 / PromptResult 契约 | `src/session/execution.rs`（根 session 保留 public re-export） | `ExecutionFailure` / `ExecutionFailureKind`；`bounded_error_message`；`PromptResult`；`AttemptTelemetryOutcome::from_result` | fatal 失败 DTO 不派生 serde；公开错误保留原脱敏、限长与 fallback 路径；cancel/max iterations 与 fatal 结果区分，测试在 `src/session_test.rs` |
| 改跨 Agent 安全失败投影 | `src/error.rs` + `src/messages/base_message.rs` + `src/event.rs` + `src/tools.rs` | `SafeModelErrorDiagnostic`；`SafeSubagentFailure`；`BaseMessage::tool_result_with_execution_and_failure`；`BackgroundTaskResult::subagent_failure`；`EffectiveToolError::with_subagent_failure` | child identity 与受控 ModelError facts 可进入 canonical tool/background 结果；自定义 serde ingress 重新校验 provider/request-id/child identity；ACP/模型投影只读 allowlist，禁止 raw cause/body/headers/prompt/token |
| 改工具拒绝原因契约 | `src/error.rs` + `src/tools.rs` | `ToolRejectionCause`（`UserRejected` / `ApprovalUnavailable(UnansweredCause)` / `PolicyDenied`）；`AgentError::ToolRejected { tool, reason, cause }`；`EffectiveToolError::unanswered_cause` / `with_unanswered_cause` | 拒绝原因**必填**、无 `Default`、无 `Option::None` 兜底（两类事实不得再共享同一构造形状）；「没人可以决定」与「用户拒绝」在 typed 层可区分；`unanswered_cause` 只在 `ApprovalUnavailable` 时存在（`EffectiveToolError` 不派生 serde ⇒ wire 面不变） |
| 改 slash 命令契约 | `src/command.rs` + `src/command_handler.rs` | `PromptStopReason`（command.rs）；`CommandContext`；`CommandResult`；`CommandHandler`（command_handler.rs，`CommandOutcome`） | 命令契约与 handler trait 分离：注册表 `command_registry` 经 lib.rs 顶层 re-export（挂载本体在 command.rs 子模块区，避免双份模块实例） |

## 子系统

### 执行与存储契约

`session_resources.rs` 保留普通会话/历史/关闭/环境接口；持久 work/control 与 execution_admission 模块移除。`tools.rs::ToolContext` 持有当前 session_id、invocation_id 和可选 tool_call_id，不承载持久 intent/work target。

### compact（src/compact.rs）

| 功能 | 入口/关键点 |
| --- | --- |
| 配置契约 | `CompactConfig`；`deserialize_threshold_range`；`apply_env_overrides`；工具语义由 `BaseTool::context_retention`/builtin 声明提供，配置不提升未知副作用的可删除权限 |
| 执行结果契约 | `CompactOutcome::{Applied,Failed}`。旧策略与 `FullEscalationReason` 仅作兼容 |
| 续接标记 | `CONTINUATION_HINT`（单行完整首行）+ `is_continuation_hint` 兼容旧标记；要求从累计修改清单与下一步继续、用摘要 pending-edit verbatim 片段直接编辑、最小片段读取后立即编辑，最终答复覆盖全部历史修改 |
| 提取函数 | `extract_file_info`（解析 `[最近读取的文件: ...]` 前缀）；`extract_skill_names`（解析 `[激活的 Skill 指令: ...]` 前缀） |

### tools（src/tools.rs）

执行身份/来源与 raw 结果的权威定义分别迁到 `tool_invocation.rs` / `tool_outcome.rs`，本文件经 re-export 保留 `tools::InvocationId` 等路径。

| 功能 | 入口/关键点 |
| --- | --- |
| 工具 trait | `BaseTool::invoke_output`（默认委托 `invoke`：raw 缺失、`ToolOutcome::Unreported`；MCP adapter 必须覆写以保留 raw 与真实 `isError`）；`BaseTool::invoke`（本地/legacy 落点，只出文本投影）；`ToolOutput::projected_text` / `bounded_text`（live/transcript 共用有界投影）；`ToolOutput`（text + execution + outcome）；`ToolExecutionEvidence` / `ToolExecutionStatus`；`is_direct`（默认 false）；`context_retention`（受信任 builtin 声明或 PreviewOnly）；`timeout`（默认 120s）；`aliases`；`output_char_limit`；`prefers_persist`；`title`/`namespace`；`tool_description` 组装 |
| 结果事实 | `ToolOutcome`（`Unreported` = legacy 未报告，不得推断成功/失败；`Reported{is_error, raw}` = 工具自报）；`ToolOutput::{from_raw_result, with_outcome, is_error, raw}`；`EffectiveToolError::remote_error`（`RemoteToolError`：JSON-RPC error / 带内 `isError` 载荷）；`EffectiveToolError::unanswered_cause`（`UnansweredCause`，仅「无人可答」时存在，R9） |
| 描述契约 | `ToolDefinition`（线上 LLM 投影）；`ToolDescription`（title/namespace 仅进程内与提示词层）；`derive_title_from_name`（CamelCase/snake_case 拆词） |
| 压缩保留策略 | `ContextRetention`：PreviewOnly（未知语义默认）、ArchiveRead（复用原引用）、Report、Preserve、StateBearing、SideEffectReceipt、Recomputable；`BaseTool::context_retention` 从受信任 builtin 身份查声明，不仅匹配工具裸名 |
| 只读上下文 | `ToolContext`（messages + cwd 只读借用；`invocation_id: Option<InvocationId>` + `origin: Option<InvocationOrigin>` 绑定 canonical dispatch，`tool_call_id: Option<ToolCallId>` 只做模型消息配对；构造用 `with_invocation`；`context_usage` = dispatch 时刻会话上下文用量快照 `ContextUsage{used_tokens, context_window}`，窗口为 0 时 `percent()` 无定义）；`EffectiveToolDispatcher::dispatch`（唯一入口，返回 `ToolOutput`，另有 `admitted_mcp_tool_name` 准入）；Todo 契约 `TodoStatus`/`TodoItem`（与 event.rs 同构但独立定义） |

### tool_invocation（src/tool_invocation.rs）

| 功能 | 入口/关键点 |
| --- | --- |
| 身份分离 | `InvocationId`（一次 canonical 执行；`generate()` = UUID v7；线上形状 `_meta["peri.invocation"].invocationId`）与 `ToolCallId`（模型 tool-call ID，只做消息/卡片配对）是两个类型，禁止互替 |
| 来源 | `InvocationOrigin`：`Model{tool_call_id}` / `Nested{parent_invocation_id}` / `App{app_id, attachment, epoch}` / `Host{namespace, seq}`；替代 `starts_with("mcp-app:")` 前缀判定与 `"{parent}/{invocation}"` 拼接 |
| 调用描述 | `EffectiveToolCall{invocation_id, tool_name, input, origin}`（camelCase wire；原 `parent_invocation_id` 由 `InvocationOrigin::Nested` 表达） |

### tool_outcome（src/tool_outcome.rs）

| 功能 | 入口/关键点 |
| --- | --- |
| raw 结果权威定义 | `RawToolResult`（`Value` 保真承载 + `is_error`/`content`/`structured_content`/`meta` accessors；字段缺失不补全、未知字段不丢弃；不引入 rmcp engine 依赖）；`crate::mcp_apps::RawCallToolResult` 为其 re-export（不留第二份定义） |
| 远端错误 | `JsonRpcError`（code/message/data；`mcp_apps::JsonRpcError` 同源 re-export）；`RemoteToolError{jsonrpc, in_band}` |

### mcp_apps_facade（src/mcp_apps_facade.rs）

`peri/mcp/apps/*` facade 契约（与 `mcp_apps.rs` 并列，不合并）。

| 功能 | 入口/关键点 |
| --- | --- |
| 请求域身份 | `RequestNamespaceId`（UUID v7，**只定位不是凭证**，销毁后不得同 ID 重建）/ `RequestSeq`（推进权威在 ledger）/ `ClientViewId` |
| App 事实 | `AppDescriptor`（轻量、**不含 raw 结果**）/ `AppExecutionState`（Live / GenerationUnavailable{bound,observed}，observed=0 表示无可观察句柄）/ `AppQualification`（Interactive 有界白名单 / DisplayOnly 零 callback 资格） |
| attach 快照 | `AppAttachSnapshot`（完整 raw + effective 输入 + UI 引用 + features/limits）；`AttachmentBinding.next_seq` 由 ledger 当前值给出（附着快照不是第二权威） |
| 判决 | `RequestVerdict` = 设计 §8 六种情况的**唯一权威**（含 `UnknownNamespace`）；`error_kind()` 是投影而非第二权威；入参/版本/连接合法性才走 `AcpError` |
| 能力与预算 | `McpAppsFeatures::implemented()`（未实现能力为**私有字段**，无法被任何构造点置真）/ `McpAppsLimits::conservative()` = §4.3 常量（**数值权威只在此处**；是契约事实而非测量结果，改值须先补测量并同步边界用例）/ `McpAppsCapability::backend(mime_types)`。`max_apps_per_session` 的强制点 = 记录注册表签发准入（超限拒绝且不淘汰存活记录，`IssueRejection::SessionCapacityExceeded`）；`app_retention_ms` 的强制点 = `McpAppRecord::expires_at`；`MAX_APP_RECORDS`（注册表级、不广告）与 `MAX_ATTACHMENTS_PER_APP` × `MAX_ATTACHMENTS_PER_SESSION` 的作用域差别见常量块注释 |

### session（src/session.rs + 私有 session/ 子模块）

所有既有类型与函数仍经 `peri_acp_types::session::*` 导出；Agent 的 re-export 使用同一类型 identity。

| 功能 | 入口/关键点 |
| --- | --- |
| 身份 / 会话访问端口 | `session.rs`：`TurnId`；`SessionAccessPort`（executor 对 ACP SessionManager 的依赖反转端口） |
| 执行结果与公开错误 | `session/execution.rs`：`ExecutionFailureKind`；`ExecutionFailure`；`bounded_error_message`；`PromptResult`；`AttemptTelemetryOutcome` |
| 消息与共享队列 | `src/session/message_queue.rs`：`MessageKind`/`MessageSource`/`QueuedPayload`/`QueuedMessage`；`MessageQueue` 是持久 MQ 门面，只持有唤醒信号、运行期发送选择与通知版本，内容一律查 `thread_mq` |
| MQ 契约与内存实现 | `session/mq.rs`：`ThreadMqStore`/`MqInput`/`MqEntry`/`MqWatermark`/`MqReceiveStatus`/`ReceivePermit`；`src/session/in_memory_mq_store.rs`：测试与嵌入用的内存实现。服务端 `enqueued_at` 稳定生成，冲突身份显式报错 |
| inbox 唤醒与投递句柄 | `session/inbox.rs`：`SessionInbox` / `InboxHandle` 只持有共享 queue；await_wake 委托 MessageQueue，不再另有 wake 身份；push 为 async 持久入队 |
| 失败输入的激活边界 | `src/session/message_queue.rs`：`MessageQueue::{admission_watermark,has_ensure_processing_after}`；水位是有序 MQ 行的 `(enqueued_at, id)` 引用，按水位与消息策略查询新处理义务。重排不改写 `enqueued_at`，不把旧输入伪装为新通知；失败尝试的封锁本身仍是运行期状态 |
| 子 agent 注册表条目与取消 | `src/session/agent_runtime.rs`：`AgentRuntime`；`cancel_cascade_agents`/`cancel_all_agents`/`cancel_cascade_in`/`cancel_all_in` |
| cron 归属 | `session/cron_owner.rs`：`CronOwner`；`start`/`shutdown`/`Drop` 同模块，保留 task 与 cancel token 所有权、取消优先级 |

### identity（src/identity.rs，§9 身份标识契约）

| 功能 | 入口/关键点 |
| --- | --- |
| 身份类型 | `AgentId`（UUID v7）；`SessionEpoch`（initial=1 / next 只增）；`AttemptId`；`TurnIdentity`；`AttemptIdentity`（四元组） |
| 事件身份 | `SessionSeq`（单调、不实现 Default）；`EventDeliveryClass`；`EventEnvelope`（canonical 事件身份） |
| cancel 契约 | `CancelRequest`（identity + clear_queue + policy） |

### event_v2（src/event_v2.rs 公共入口 + 私有 event_v2/）

| 功能 | 入口/关键点 |
| --- | --- |
| 载荷与身份 | `types.rs`：RenderEvent（含 `StepCommitted`、`AttemptSuspended`）、StateEvent、ObserveEvent（含 `AttemptError` / `AttemptErrorReason`）、Event；身份提取保持穷尽匹配；`ToolStart.origin_message_id` 与 `message_id` 并存但语义独立（真实 assistant 消息 vs `attempt_id` 派生的 v1 兼容值），serde 缺省为 None；`origin_readable` 三态（可回读/嵌套不可回读/旧载荷未知），serde 缺省为 None |
| 通道 owner | `bus.rs`：EventBus / EventBusConfig / EventHandles；有界 mpsc 与 broadcast 保持原容量、丢弃和 lagging 行为，不新增状态 owner。`emit_render` 在通道满时降级丢弃；`emit_render_reliable` 与它共用同一条 render FIFO，满时等待容量、不丢弃（用于用户输入交付） |
| 协议兼容面 | `executor_mapping.rs`：三个 `*_event_to_executor`；只做纯转换，不复制 envelope、取消或消费者生命周期 |
| 契约测试 | `types_test.rs` / `bus_test.rs` / `executor_mapping_test.rs`：身份、serde、FIFO、饱和和映射；Agent 的 `events_v2_test.rs` 只保护公共路径与 prelude 类型 identity，无双套测试 |

### event（src/event.rs，v1 载体）

| 功能 | 入口/关键点 |
| --- | --- |
| v1 协议化载体 | `ExecutorEvent`（仅 ACP 协议序列化面使用，Agent 层禁止构造）；`EventMessage`（envelope + event 包装）；`FnEventHandler` |
| 事件发布端口 | `EventPublisher`：仅 `publish_event`；发布成功返回分配到的 `SessionSeq`，未登记或失败返回 `None`。交付序号不再预留，由 forwarder 按 render FIFO 发布时补打并回填交付日志 |
| 载荷 DTO | `CompactFileInfo`、`TodoEntry`、`WorkflowProgressPayload`、`CompactTrigger`、`CompactThreshold`等 |

### messages（src/messages/）

| 功能 | 入口/关键点 |
| --- | --- |
| 内容契约 | `MessageContent`（content.rs，Text/Blocks/Raw 三变体；`is_empty`、`text_content`、`content_blocks`、`has_tool_use`）；`ContentBlock`（content.rs）；`strip_system_reminders`（content.rs） |
| 消息契约 | `BaseMessage`（src/messages/base_message.rs）；`MessageId`；`ToolCallRequest`；re-export 在 messages/mod.rs |

### command（src/command*.rs）

| 功能 | 入口/关键点 |
| --- | --- |
| 命令契约 | `PromptStopReason`（command.rs）、`CommandContext`、`CommandFeedback`、`CommandResult` |
| handler 契约 | `CommandHandler`（command_handler.rs）、`CommandOutcome`；注册表 `command_registry` 顶层 re-export（lib.rs） |
| 注册表测试 | `command_registry_test.rs` 覆盖路由、冲突与并发索引；`command_registry_change_test.rs` 覆盖注销和变更投影；`command_registry_source_test.rs` 覆盖发现、重连与旧 handle 拒绝；统一过滤 `command_registry::` |

### history_v2（src/history_v2.rs + 私有 history_v2/）

统一历史加载 V2 的**纯契约**：不接运行路径、不读数据库、不修改 V1 类型。大整数统一 `DecimalU64`（规范十进制字符串），所有请求/响应/子结构 `deny_unknown_fields`；枚举以 `kind`/`action` tag 判别。

| 功能 | 入口/关键点 |
| --- | --- |
| 顶层常量与导出 | `history_v2.rs`：`HISTORY_V2_VERSION=2`、`HISTORY_V2_PROJECTION_VERSION`、`HISTORY_META_KEY="peri.history"`、`HISTORY_METHOD="_peri/history"`、`HISTORY_CHANGED_NOTIFICATION`、`HISTORY_PROFILE_WINDOWED`、`HISTORY_DOMAIN`；预算上限 `HISTORY_MAX_ITEMS` / `HISTORY_MIN_TARGET_PAGE_BYTES` / `HISTORY_MAX_TARGET_PAGE_BYTES` / `HISTORY_MAX_BODY_CHUNK_BYTES` / `HISTORY_IDENTITY_MAX_BYTES` / `HISTORY_TOKEN_MAX_BYTES` |
| 协商 | `negotiation.rs`：`HistoryClientCapability::{parse_from_meta,select}`、`HistoryServerCapability::{to_meta,parse_from_meta}`、`HistoryLimits`；默认 `maxWindowsPerConnection=8`、items/target/响应/正文块默认值。客户端必须显式请求 `windowed`；服务端只回显自己兑现的能力 |
| initial | `initial.rs`：`HistoryInitialRequest`（`action=initial`、`requestKey`、`limit`、`targetBytes`）、`HistoryInitialResult`（`deliveryId`、`liveBoundary{streamId,afterSeq}`、`executionReady`、`runtimeGeneration`、`page`）；`liveBoundary.afterSeq` 之前的实时事件属于首屏覆盖范围 |
| 只读 RPC | `request.rs`：`HistoryRequest::{Open,Page,Seek,Body,Close}` 严格解码；page 的 `cursor` 缺省走窗口 home，`direction` 与 cursor 必须同向；seek 只接受 entry 锚点；body 的 `offset/maxBytes` 先做范围/溢出校验 |
| 页面与条目 | `page.rs`：`HistoryWindowPage`（`windowId`/`snapshotToken`/`readTicket`/`historyRevision`/`committedTail`/`projectionVersion`/`beforeCursor`/`afterCursor`/`items`/`coverage`/`progress`）；`HistoryEntry`（稳定 `entryId`、`source`、`contentVersion`、`durability`、`order`、`subItems`）；`HistorySubItem` 变体 `text/reasoning/toolCall/toolResult/reminder/summary/attachment/opaque`。`HistorySubItem::Opaque` 只带身份与 `HistoryBodyDescriptor`，不承载内联正文 |
| 正文 | `body.rs`：`HistoryBodyDescriptor`（`bodyRef`/`representation`/`mediaType`/`totalBytes`/`chunkBytes`）与 `HistoryBodyChunk`（`data` 为 base64、`nextOffset`/`complete`、`contentVersion`）。`representation` 序列化为 kebab-case（`display-text`/`display-binary`/`display-json`）。page descriptor 的 `totalBytes` 是 canonical payload 预估；body 响应的 `totalBytes` 才是投影展示长度的权威 |
| 后端 port | `backend.rs`：`HistoryV2Backend::{open,page,seek,body}`、`HistoryOpenedSnapshot`、`HistorySnapshotRef`、`HistoryPageData`、`HistoryBodySlice`、`HistoryBackendError`（reason/recovery/message 映射为领域错误）；adapter 合同由每个后端分别兑现 |
| 后端能力判定 | `session_resources/session_resources.rs`：`SessionResources::supports_history_v2` 默认 `false`，本地 SQLite 覆写 `true`；`peri-acp` 的 `initialize` 只有在该判据为真时才回显 `peri.history`，未实现的后端 fail-closed |
| 错误 | `error.rs`：`HistoryErrorData`、`HistoryErrorReason`（`invalid_cursor`/`cross_window_cursor`/`snapshot_invalidated`/`window_closed`/`ticket_invalid`/`permission_denied`/`not_found`/`index_not_ready`/`source_unavailable`/`capacity_exceeded`/`budget_exceeded`/`operation_in_progress`/`delivery_expired`/`busy` 等）、`HistoryEffect`/`ExecutionEffect`/`HistoryRecovery`；JSON-RPC code 由 `peri-acp` 的 session caps/错误映射决定 |
| 回归 | `src/history_v2_test.rs`（`history_v2::tests`：解码、预算、page/subItem 形状、协商）与其中的 `body_and_opaque_tests`（`src/history_v2_body_test.rs`：body 形状与 `totalBytes`）；宿主层回归见 `peri-acp` 的 `history_service/*_test`、`history_v2_adapter*_test`、`history_v2_load_test`、`history_v2_end_to_end_test` |


`session_resources.rs` 的 `SessionAvailability` 只提供存储访问、持久化与执行环境事实，不提供 unreleased owner。`session/resume` 不返回 ownership 只读准入；执行唯一性与接管由 `peri-sdk` 负责。

| 功能 | 入口/关键点 |
| --- | --- |
| 插件来源作用域契约（M6） | `plugin_scope.rs` 的 `PluginScope`（`plugin.rs` re-export）（`plugin_id` / `origin` / `install_scope` / `project_path`，`source_identity()` 归一化来源身份）——身份取自安装记录，不按插件名或路径推断；`LoadedPlugin::scope` 每插件一份，`PluginLoadResult::scope` 是 `plugins` 的同序投影；消费方是插件来源闭合（`peri-middlewares/src/plugin/admission/plugin_source_admission.rs::PluginSourceAdmission`）与 hook 来源身份分组（`RegisteredHook::plugin_source`，按完整来源与根目录匹配）；回归 `cargo test -p peri-middlewares --lib -- plugin::` |
| MCP server 配置契约 | `plugin.rs`（`McpServerConfig`，`system_mcp` / `system_mcp_tools` / `system_mcp_timeout` 三字段与 camelCase 别名；`validate`（含 M7 的 `disabled && system_mcp` 组合规则，wire 期只走 `validate_wire`）；`McpServerConfigValidationError`；`DEFAULT_SYSTEM_MCP_TIMEOUT_MS` / `MIN` / `MAX`）——`Deserialize` 为手写实现（`McpServerConfigWire`），解析期即拒绝非法组合（含 M7 的 `disabled + system_mcp`）与显式 `null`；消费方（`peri-middlewares/src/mcp/config.rs` 的 direct/global/merged 入口、`plugin/loader.rs` 的 MCP 严格路径、`mcp/transport.rs`）各自复检 `validate`；`None` 与 `Some([])` 必须可区分并无损写回 |
| ACP MCP 控制与目录契约 | `mcp_control.rs`：严格 `McpControlRequest`、注册配置、响应/错误、`McpServerControl`、`SessionMcpCatalogSnapshot`/`SessionMcpCatalogPort`、`SessionToolCatalogPreparationPort`（下一轮目录只读准备，不发布）；`ports.rs`：pool 运行控制与目录来源端口；`peri_caps.rs`：`peri.mcpControlV1` |
| 线程/存储 | `thread/types.rs`（`CancelPolicy`、`AgentStatus`、`ThreadMeta`）；`store/mod.rs`（ThreadStore/CompactionChange/MessageFlags（`superseded_by()` 访问器读 `projection` 载荷里的取代关系））；`store/history.rs` 与 `store/history_projection.rs`（纯历史变换：fork 重映射（含 `superseded_by`、归档目录/成员/来源/范围与摘要）、投影 flag、flags 批次、追加 ID 冲突检测、rewind 边界与 rewind 后要清零 `excluded` 的 id（`rewind_clear_excluded_ids`：按每条排除的取代关系精确判定——取代它的摘要仍在保留前缀则排除依旧有依据；无记录的历史行回退到 旧版 Full 的排除前缀不变量判定；不识别摘要文本）、compaction 变更应用，不生成 UUID/不读时钟/不碰数据库） |
| 会话资源门面 | `session_resources.rs`（`SessionResources` 门面：行为均为必需方法、无 no-op 默认；含稳定 ID 的 `append_reminder_if_absent` 与显式关闭事实 `mark_session_closing` / `is_session_closing`；`replace_frozen_if_equal` 为异步摘要发布后受控 CAS 替换，默认 `Unsupported`；`AccessMode` / `DataCapabilities` / `ExecutionAvailability` / `SessionAvailability` 三事实互不推导；`NewSession` / `ForkSnapshot` / `ChildSnapshot` / `SessionSnapshot` / `BindingState` / `FrozenState` / `SessionMetaPatch` / `RewindBoundary` / `RewindOutcome`（`rewind_history` 的「是否生效」：`Applied` / `BoundaryMissing`——后者表示存储一行未动，调用方不得据此发布热态）/ `FrozenSnapshotBytes`；`SessionResourceError`（原因 `SessionResourceErrorKind` + 效果 `MutationOutcome`，`Unknown` 只来自未决持久化，`SavedButNotAdmitted` 已生效）；`ChildResumeClaim`、`PersistenceRecovery`；业务门面**不含关闭整个存储**——关闭整个存储由 `SessionStoreShutdownPort::shutdown` 单独承载（部署生命周期端口，non-Clone，由 TUI/print/stdio 宿主在任务排空后消费）；关闭不可逆地停止新写入，但只有真实检查（在途写入、未决持久化）全部结清后才确认关闭：未确认的重复调用必须重新检查，未确认期间恢复/排空仍可用）；`SessionResourceError::{kind, effect, is_persistence_uncertain, workspace_error}`（不再提供 ownership 只读准入转换））——生产实现 `SessionResourcesImpl` 已落（见 peri-resources 索引），消费侧迁移见 E |
| 会话存储部署关闭权 | `src/session_resources/session_store_shutdown_port.rs`（父模块重导出 `SessionStoreShutdownPort`） | 与可克隆的 `SessionResources` 业务门面隔离；关闭只在部署排空后由 owner 消费。 |
| 冻结数据 | `frozen.rs`（`FrozenData`、`ThreadPersistence`、`FrozenRuntimeEnv`）——准入时冻结；仅主会话异步摘要发布后按 CAS 整份替换（ARC-FROZEN-001），SubAgent/fork 继承已保存快照 |
| 运行端口 | `runtime.rs`（`RuntimePort`，`cancel`）；`ports.rs`（McpPoolPort（含 builtin 实例 `call_instance_tool`/`read_instance_resource`/`subscribe_instance_resource` 消费面、`read_compact_inputs`（摘要发布后的刷新同批读取指令与启用 meta 段落，不发布内存 overlay）与只读 `workspace_live_tasks`（`PeripheralTasks::{Known,Unknown}`/`LiveTask`）；默认实现是 `Unknown`，不是空列表）/ToolSearchPort/**`AgentCatalogPort`**/AcpMcpServerPort/AcpMcpGatewayPort）——`AgentCatalogPort` 只消费 agent 目录（技能面已改走 MCP registry）（`AgentCatalogProvider` 在 `peri-middlewares/src/host_ports.rs` 绑定同一 `McpAgentRegistry`，经 `Any` supertrait + `Arc::downcast` 按对象自身 `TypeId` 安全取实现，无 `as_any`、无 unsafe） |
| Workspace 资源面契约 | `workspace_resources.rs`（W1 冻结，跨层单一事实源）——URI scheme/authority 与 scope prefix：`skill://{scope\|plugin}/...`、`agent://{scope}/.../agent.md`、`peri-instruction://workspace/{main\|local\|index}`、`peri-meta://workspace/{section_id}`（`meta_uri` / `parse_meta_uri`）；`_meta` 私有字段名（`io.peri/scope`、`io.peri/plugin`、`io.peri/digest`、`io.peri/frontmatter`、`io.peri/verifyProjectInstructions`、`io.peri/sectionAbsent`）；skills DTO（`SkillEntry` / `SkillsListResponse` / `SkillGetResponse`）与 `digest_bytes`；URI 语法校验（不含 percent-decoding，拒绝 `%`/`?`/`#`/`\`/NUL/控制字符）。**不新增工具/方法声明（J3）**：`skills/list\|get` 是 MCP 类型化请求（rmcp 3.9.0 `list_skills` / `get_skill`；结果经 `skill_result_payload` 归一化，兼容旧服务端的 `CustomResult`，其余变体报非预期响应类型），agents 只走标准 resources（无 `agents/list\|get`）；X3 冻结技能标识 = frontmatter `name` 逐字、公开面禁 symlink；X5 受限 profile 不声明 `directoryRead`、不消费编排字段；回归 `cargo test -p peri-acp-types --lib -- workspace_resources` |
| MCP over ACP 契约 | `acp_mcp.rs`（`AcpMcpRegistry`（连接级 serverId 归属，跨会话冲突以 CODE_UNAVAILABLE 拒绝）、`AcpMcpServerSpec`、`AcpMcpInbound`（`server_id` + `request_id` + `method` + `params`）、`AcpMcpError`：`CODE_NOT_FOUND` / `CODE_UNAVAILABLE`）；`ports.rs`（`AcpMcpGatewayPort` 可取消出站请求切片、`AcpMcpServerPort`：`attach` / `notify` / `owns_server` / `close_session`）——只描述协议载荷与运行时标识，不依赖 rmcp 或具体 transport；实现在 `peri-middlewares/src/mcp/acp/`，host 接线在 `peri-acp/src/host/requests/acp_mcp.rs`（契约 ARC-MCP-ACP-001） |
| MCP 技能发现状态 | `src/mcp_skill_registry.rs` + `src/mcp_skills_failure_test.rs` | `ServerDiscoveryState::{Started,Failed,Discovered}`；`mark_discovery_failed` / `discovery_failed` | 失败与合法空目录显式区分；Started 仅对同一 handle 去重，新 handle 独立启动；完成及失败回写只接纳当前 Started handle，旧连接不得覆盖新代；同连接失败不无限重扫，重连重新发现；成功发现（Discovered 回写）覆盖该来源旧 Failed，全局失败提示仅在无可用技能时消费 |
| 人机交互契约 | `interaction.rs` | `InteractionContext`（Approval/Questions）、`InteractionResponse`（Decisions/Answers/Rejected/Unanswered/Failed）；`InteractionAttribution`（归属事实，`owner()` 唯一映射）/ `TrustedInteractionOwner`（路由身份：Model/App/Host）、`AttachmentId` / `ConnectionEpoch`；`UnansweredCause`（客户端声明 `NonInteractiveClient` / `Unknown`；本端铸造 `NoOnlineEndpoint` / `OwnerUnmatched`（有在线 endpoint 但无一符合本次归属）/ `AttachmentDetached`（本次 View 附件已 detach），三者互不重叠、不得互相挪用事实）+ `ELICITATION_UNANSWERED_META_KEY`；`InteractionFailure`（`MethodUnsupported` / `Timeout` / `Transport{detail}`，陈述提问通道失败而非用户决定） | 归属随请求进 `UserInteractionBroker::request(owner, ctx)`；`NoOnlineEndpoint` 与客户端声明同枚举（单一权威），语义都是「没有得到用户答复」，审批侧须按未获批准处理；`Failed` 与 `Unanswered`/`Rejected`/真实空 `Answers` 互斥，消费方须显式失败 |
| session entitlement 消费端口 | `session_authorization.rs` | `SessionAuthorizationPort::grant`（默认实现恒 `None` = fail-closed）、`SessionEntitlementRequest`、`SessionGrant::covers`、`SessionCapability`（AttachApps / AppOperations / ControlApps）、`TrustedCallerId` | 由 SDK / 部署的可信身份层提供 grant；只回答「这个调用者是否有这个 session 的这项授权」，不提供运行时对象句柄。与 `session.rs` 的 `SessionAccessPort`（运行时数据访问，`session_id` 即足以命中）**不得互相替代**；未注入端口同样按拒绝处理。消费者 = ACP facade 的 entitlement 门（`src/host/apps_facade/session_entitlement_gate.rs`，按 `SessionCapability` 映射六个受控方法，`grant` + `covers` 两步全部成立才放行；本仓 stdio 装配不注入 ⇒ `apps/*` 默认拒绝）。Model turn 审批路径仍不消费本端口 |
| 其他 | `goal.rs`、`tasks.rs`、`cron.rs`、`monitor.rs`、`workflow.rs`、`hooks.rs`、`plugin.rs`、`skills.rs`、`mcp.rs`/`src/mcp_skill_registry.rs`、`meta_harness.rs`/`beta_flags.rs`、`peri_caps.rs`（`PeriCaps` re-export lib.rs）、`projection.rs`、`permission.rs`、`agents.rs`（`AgentCatalogEntry` 携带单行有界 description 检索元数据）、`error.rs`（`AgentError`，含 `ToolRejected { tool, reason, cause: ToolRejectionCause }`（R9，拒绝原因必填）与 `NotAvailableWithoutTurn { entry, session_id }`：无活跃 turn 的准入规则**不可用 ⇒ 未执行**，typed 分类 `not_available_without_turn`，不得退化成 `Other` 或伪造 turn 事实）、`summary.rs`/`event_data.rs`（TUI 消费 DTO） |

### builtin MCP 与 MetaHarness 两张名单（src/builtin_mcp.rs + src/meta_harness.rs）

MCP 通知逐条调度扩展见 `src/mcp.rs`：`MCP_MESSAGE_KIND_META_KEY` 与
`McpNotificationMessageKind` 是 server、消费侧共用的 `_meta` 字段契约，
其值 `info` / `defer` 独立于 `ReminderSeverity`。

channel 已退役：`SECTION_IDS` 不再包含 `15_channel`，`interaction.rs` 不再提供 channel
消息/权限通知及共享状态；`plugin.rs` 不再声明 `PluginChannel` 或 `PluginManifest.channels`。
普通用户交互、MCP 资源与实例策略键保留。

| 功能 | 入口/关键点 |
| --- | --- |
| builtin 能力声明表（**唯一手写源**） | `builtin_mcp/v5.rs::BUILTIN_V5_CAPABILITIES`：六个能力 `workspace` / `web` / `artifact` / `cron` / `monitor` / `workflow`；`CapabilityTool`（`original_name` / `model_name` / `legacy_name` / `direct` / `model_visible` / `advertised` / `prompt_declaration` / `context_retention` / `completes_on_response`）、`BuiltinCapability`（`name` / `legacy_instance` / `dependencies` / `tools` / `resources` / `host_injection` / `execution` / `state` / `inheritance`）；`CapabilityInheritance{subagent,workflow}` 声明继承面，`closed_capability_names` 计算依赖传递闭包。`builtin_mcp/v5/tools.rs` 用宏从同一组字面量派生 `mcp__peri__*` 与迁移期 `mcp__<legacy>__*` 名字；`host_only!` 声明仅宿主可执行、不进入 wire 目录的工具（`shell_task_list`）。父模块 `builtin_mcp.rs` 只保留派生视图：`BUILTIN_MCP_INSTANCES` / `BUILTIN_RESERVED_INSTANCE_NAMES`（`LazyLock`，兼容期专用，M4 删除）、`find`、`is_builtin_server_name`、`is_reserved_instance_name`、`capability_of_original_tool`、`capability_tool`、`BUILTIN_V5_CAPABILITIES_ENV`（宿主注入 `peri` 条目的运行时能力标记） |
| v5 单出口开关 / 路由 API（默认装配已切换） | `BUILTIN_V5_SERVER_NAME`（`peri`）、`BUILTIN_V5_DEFERRED_TOOL_PREFIX`、`BUILTIN_V5_RESERVED_SERVER_NAMES`、`capability`（**唯一能力开关**）、`capability_tool`、`capability_of_legacy_instance`、`capability_of_resource_uri`、`resolve_model_tool`（唯一执行路由入口；旧 `mcp__<legacy>__*` 显式拒绝）、`resolve_display_tool_name` / `normalize_legacy_tool_name` / `map_legacy_tool`（只做展示与迁移归一；实现见 `v5/naming.rs`）、`validate_registry` / `validate_capabilities` / `validate_user_server_name`（重复、保留名、资源前缀归属、资源模板与默认订阅、依赖环、旧名唯一性规则都由契约测试报 typed error；生产装配当前不重复调用；实现见 `v5/validation.rs`） |
| monitor alert 契约 | `monitor.rs`：`MonitorAlertMeta`（camelCase：`alertMatched` / `lastAlertSeq` / `label`）、`MONITOR_META_KEY`、`monitor_alert_delivery_id`、`monitor_alert_reminder` | `_meta` 只含累计命中数、最近命中 seq 与 label，不含事件正文；delivery id 由 `(raw_monitor_id, alert_matched)` 派生；提醒正文是 `(id, label, alert_matched, last_alert_seq)` 的纯函数，无时间 / delta / 终态标记；label 做 JSON 转义与长度上限，事件始终由 `monitor_read` 以 untrusted 数据补读 |
| 旧名非执行归一 helper（IF-D15） | `builtin_mcp.rs::original_tool_name_of_effective`——按能力表精确匹配 v5 模型面名（direct 原名 / `mcp__peri__*`）、迁移期旧名与历史 `mcp__<instance>__<original>` 拼接；命中返回原始名，未命中（未知 / 外部 `mcp__*`）返回 `None`。只用于历史展示与过滤匹配，**不是执行别名**；执行路由必须走 `v5::resolve_model_tool` 或 `capability_tool`。消费点见 `peri-middlewares` 的 `permission`、`subagent/mod.rs`、`hooks/matcher.rs`，`peri-agent` 的 `tools/invocation.rs`、`session/tool_catalog.rs`，`peri-acp` 的 `event/tool_projection.rs`、`session/command/rewind.rs`，`peri-tui` 的 `kit/tool_display.rs`、`kit/acp_types/{tool_card,current_turn}.rs`、`kit/message_area/render/tool_card.rs`、`truncate.rs` |
| 模型面名字正查 helper（引名约定唯一入口） | `builtin_mcp.rs::model_tool_name_of`——`(能力名, 原始名)` → v5 模型面名（direct 原名 / `mcp__peri__*`），未命中返回 `None`。**约定**：面向模型/用户的指引文案指代 builtin 工具时使用模型面名字；v4 兼容期需要显示旧名时用 `legacy_display_name_of`（只读展示）。消费点：`event.rs`（后台完成通知）、`workflow.rs`（结果落盘提示）、`mcp-packages/common/src/shell.rs` 与 `mcp-packages/workspace/src/{terminal/bash_tool.rs,filesystem/read/read_file_tool.rs}`。静态 prompt/md 文本无法查表，逐字写模型面名字，由 `peri-middlewares/src/prompt_tool_name_lock_test.rs` 锁定与注册表一致 |
| 生效名规则与字面量分工 | 名字**计算**（sanitize + 模板）只在 `peri-middlewares/src/mcp/builtin/builtin_registry.rs::effective_tool_name` 与 `mcp/tool_bridge.rs::effective_mcp_tool_name`；本 crate 的 `legacy_name` 字面量由 `v5::tools` 宏派生、由 `validate_capabilities` 与 `mcp::builtin::tests` 逐字对齐（漂移即红） |
| Beta flag 注册表与冻结值 | `beta_flags.rs`：`BetaFlag`（id + canonical 描述 + `BetaFlagLifecycle`）、`BETA_FLAGS`（顺序与 TUI 区块一致）、`RETIRED_BETA_FLAGS` / `is_retired`（已退役历史 id，旧配置静默剔除不告警）、`find`、`BetaFlags`/`BetaFlagValue`/`BetaFlagOrigin`（有效值投影：未覆盖与未知 id 恒 false；随 `FrozenContext::beta_flags` 冻结并传播给 SubAgent）；存在性的唯一权威是本表；`BetaFlagLifecycle` 保留 `NewSession`/`Restart` 约定（`Restart` 为启动读取、需重启的 flag 预留），ConfigPanel 按注册表渲染并按 lifecycle 标注；`full-async-tools` 已转正为 Agent 常态语义并删除条目，旧 blob 残留键按退役 id 忽略；`peri-config` 负责 settings 校验与投影，执行路径不解析 flag 语义；回归 `cargo test -p peri-acp-types --lib -- beta_flags` |
| MetaHarness 名单 | `meta_harness/owners.rs` 生成：`MIDDLEWARE_NAMES`（只含链槽位名）、`MIDDLEWARE_TOOL_NAMES`（已不含已迁移到 builtin 能力的裸名）；builtin 旧 `*Middleware` 键保留为确定性映射 adapter（M4 删除）。「已知键」集合 = `SECTION_IDS ∪ MIDDLEWARE_NAMES ∪ BUILTIN_INSTANCE_POLICY_KEYS ∪ 能力名 ∪ BUILT_IN_SUBAGENTS_KEY ∪ SESSION_TITLE_KEY ∪ PREDICTION_KEY`，消费点 `peri-config/src/app.rs` 的 `AppConfig::validate_meta_harness`（未知键 warn 后丢弃，不是拒收；ARC-CAPABILITY-CLOSURE-001）；`MetaHarnessState.enabled_sections` 记录准入时启用的段落键（V5 持久化，`build_meta_harness_state` 在无文档时也保留键） |

## 跨模块契约（指向 architecture-contracts.md，不复制正文）

- ARC-COMPACT-001：继承快照、失败恢复与预算错误契约
- ARC-TOOLS-001：`BaseTool::is_direct()` 自声明可见性；true 才直接进 LLM tools，false 仅经 ToolSearch 发现、ToolInvoke 执行；包装层须透传
- ARC-CANCEL-001：cancel 按 (session_id, turn_id, attempt_id) 三元组定位（`CancelRequest` 事实源 identity.rs）；幂等判定与终态归 Agent 层；`clear_queue` 默认 false
- ARC-EVENT-001：事件链路单事实源（Agent emit v2 → `*_event_to_executor` 协议序列化面 → ACP 映射 → TUI）；穷尽匹配、禁止 wildcard 兜底、禁止恢复 v2_tx 双轨直连
- ARC-FROZEN-001：准入冻结，仅主会话异步摘要发布后按持久旧字节 `SessionResources::replace_frozen_if_equal` 更新；子 Agent / Workflow 保留继承快照；V5 `enabled_sections` 保留已启用但尚无正文的段落键且必须是 `SECTION_IDS` 子集（未知键 fail closed），V1–V4 只从覆盖键回退。
- ARC-CAPABILITY-CLOSURE-001：本 crate 提供关闭判定的事实源（能力表的 `name`）；关闭必须在同一 frozen policy 下同时关闭四个工具面，且「键仍在、语义已死」的中间态判失败（旧键经 `capability_of_switch` 确定性映射，能力名是开关身份）

子 Agent 启动事件的 `parent_tool_call_id` 来源为父执行 `InvocationIntent.tool_call_id`，与 `ToolContext.invocation_id` 的执行身份不同；映射仅透传，转换由 Agent 子会话工厂完成（`ARC-SUBAGENT-IDENTITY-001`）。

会话资源元数据类型集中于 `src/session_resources/metadata.rs`，原 `session_resources::*` 公开路径保持不变。原子终态／关闭结算的默认实现返回 Unsupported。`src/thread/completion_target.rs` 提供既有 config 的收件配置读写与类型化错误；`tasks::LiveAgentRegistration` 在恢复时同时接入 child thread、队列和取消令牌。

## 实现导航（2026-11-15）

`src/session/message_queue.rs` 保留原导出与测试模块；队列持久操作位于 `src/session/message_queue/message_queue.rs`，消息载荷位于 `src/session/message_queue/queued_message.rs`，生产者与生命周期能力视图位于 `src/session/message_queue/producer_queue.rs`，既有同步测试适配位于 `src/session/message_queue/test_support.rs`。

`src/session_resources.rs` 保留契约导出；会话行为端口位于 `src/session_resources/session_resources.rs`，trait 共享默认实现位于 `src/session_resources/defaults.rs`，未发布创建与 child resume 认领分别位于 `src/session_resources/session_initialization.rs` 与 `src/session_resources/child_resume_claim.rs`。
