# peri-controller 代码索引

Langfuse tracer 的墙钟时间由 [peri-time](peri-time.md) 读取；毫秒精度等遥测
字段格式由 `src/langfuse/tracer/event_builder.rs` 保留。

> 速查表：把「我想做什么」映射到文件。细节以代码为准。更新：2026-12-27。
> 依据：`docs/standards/architecture-contracts.md`、manifest、源码与契约测试；无 crate 级 CLAUDE.md。

## 架构速览

Langfuse 配置类型与规则已迁至 [`peri-config::observability`](peri-config.md)：
`resolve(settings, environment)` 是纯解析，默认值/clamp/非法值/batch 语义只保留
一份。Controller `langfuse/config.rs` re-export，session/tracer 消费 typed 配置；
ACP host 从同一配置 snapshot 取 observability，不由 bridge 重新读来源。

Controller 是控制面宿主：定位 Runtime / Resources、转发会话操作、发布协议化前事件。
取消策略与业务终态归 Agent，登记和销毁编排归 Runtime；Controller 不持有第二份 session 表。
Runtime、Resources 和装配端口只在消费 `self` 的 builder 中替换，发布后按只读字段使用。

事件出口只有订阅广播：`publish` / `publish_event` 补打身份后分发给全部订阅者；慢消费者经
`SubscriptionError::Lagged` 显式报告错过条数，无订阅者时不产生丢失告警。4.2.3 的
「控制面弹出队列事件未投递」告警源于一个生产代码从未排空的有界 mpsc 队列，已删除；
回归入口 `tests/it/controller_event_delivery.rs::publishing_beyond_capacity_without_pull_consumer_logs_no_drop`。

Langfuse 是同一事件分支上的旁路消费者。bridge 负责 v1/v2 转换、句柄配对与诊断计数，
`LangfuseTracer` 持有单轮观测状态，`SubagentRegistry` 是子 agent 归属与生命周期的唯一 owner。
子模块通过同一 owner 的借用实现注册、缓存和收尾，不另建注册表。

tracer 不再持有输入原文：`tracer/input_snapshot.rs` 把已存在的 `Arc` 借用成
`SnapshotSource`，`llm_events.rs::freeze_input` 经 `LangfuseSessionLike::try_freeze`
取得 `InputSource`（小输入内存字节、大输入暂存句柄），冻结计费与落盘由 langfuse-client
worker 完成，桥接入口不做 IO；冻结被拒时在 metadata 显式标记而不是回退旧输入。
借用适配器的 `write_json` 逐元素 `to_value` 后经 `langfuse_client::snapshot::write_stable_json`
写出，冻结字节的键序（对象键字典序）与构建 feature 无关。

依赖方向为 Controller → Runtime / Resources / peri-acp-types；manifest 中的 peri-agent、
peri-model 和 langfuse-client 是现行 Langfuse 适配依赖，不能由索引推断已经解耦。

## 速查表

Langfuse HTTP 重试与批次失败日志由 `langfuse-client/src/client/langfuse_client.rs` 和 `langfuse-client/src/batcher/worker/batch_worker.rs` 记录经过客户端归一化的错误原因（HTTP 状态、重试次数等），不输出认证头、事件内容或服务端响应体。当前缺少同时验证重试原因和敏感字段未出现在日志中的集成测试。

| 我想做什么 | 主文件 | 入口/关键函数 | 关键逻辑 |
| --- | --- | --- | --- |
| 转发取消三元组 | `peri-controller/src/controller.rs` | `Controller::cancel` | 原样交给 Runtime；未知 session 包装为 CancelFailed，策略和幂等判定归句柄实现（ARC-CANCEL-001） |
| 发布业务事件 | `peri-controller/src/controller.rs` | `publish_event`、`publish`、`publish_message` | Runtime 补打身份后广播到订阅者；无法补打时保留发射方身份（包括 message_id），不 panic |
| 订阅事件 | `peri-controller/src/controller.rs` | `subscribe`、`Subscription::recv`、`try_recv` | 慢消费者 Lagged 可恢复（错过条数显式）；无订阅者不告警；退订只 drop receiver，无额外簿记 |
| 注册与定位会话 | `peri-controller/src/controller.rs` | `register_session`、`run_session`、`session_ids`、`contains_session` | register_or_replace 归 Runtime；Controller 只转发，不解释执行结果 |
| 等待、销毁或注入会话 | `peri-controller/src/controller.rs` | `join_session`、`destroy_session`、`submit_input` | 捕获 Runtime Arc 后调用；销毁返回的已补打事件经 publish 按顺序投递到订阅分支 |
| 注入部署端口 | `peri-controller/src/controller.rs` | `Controller::new`、`with_runtime`、`with_mcp_pool`、`with_cron_scheduler`、`with_tool_search` | builder 消费 self 后赋值；对应 pick 方法克隆句柄/配置，不引入共享可写配置 |
| 调整启动参数 | `peri-controller/src/controller.rs` | `AgentRef`、`LiteParams` | 仅承载定义引用、cwd、初始消息和工具；消费与执行归 Agent |
| 配置与创建 Langfuse 批处理 | `peri-config/src/observability/langfuse_config.rs`；`peri-controller/src/langfuse/{config,session}.rs`；`langfuse-client/src/config.rs`、`langfuse-client/src/batcher/batcher.rs` | core `resolve` / `LangfuseConfig`；`LangfuseSession::new`；`Batcher::try_new` | settings/env/default/clamp 规则与 secret-redacted Debug 归 core（新键解析在 `observability_spool.rs`）；Controller 消费 projection，batcher 构造校验沿 Option 降级；客户端独占重试语义 |
| 借用输入快照来源 | `peri-controller/src/langfuse/tracer/input_snapshot.rs` | `llm_input_source`、`GenerationInput`、`GenerationInput::into_source`、`mark_rejected_input` | 只克隆已存在 `Arc<Vec<BaseMessage>>`/`Arc<Vec<ToolDefinition>>`，不构造 JSON 树、不触达文件路径；`retained_bytes` 零大分配遍历并给保守上界（业务侧显式 reserve 可能超出，见模块限度）；`write_json` 逐元素 `to_value` 后经 `langfuse_client::snapshot::write_stable_json` 输出，键序与构建 feature 无关 |
| 输入冻结与交付路径 | `peri-controller/src/langfuse/tracer/llm_events.rs` | `freeze_input`、`GenerationInput::into_source`；`tracer/event_builder.rs`：`try_add_prepared_or_warn_via_session` | 输入来源在请求期冻结一次并随事件交付（`try_add_prepared`）；被拒事实写 metadata、不伪造旧 fallback；准备失败不混淆为发送失败 |
| turn-facing 会话能力 | `peri-controller/src/langfuse/langfuse_session_like.rs` | `try_freeze`、`try_add_prepared`、`memory_budget`、`flush` | 只提供 flush（`Pin<Box<dyn Future … + Send>>`）与预算透传，无 shutdown 权限；预算身份不符由 `TelemetryEvent::try_new` 拒绝 |
| 装配 spool 能力 | `peri-controller/src/langfuse/session.rs` | `LangfuseSession::{new,new_owned}` 第 3 参 `Option<Arc<dyn SpoolStore>>`；`map_shutdown` | 只接受装配层注入的资源端口，controller 不打开文件系统；关闭结果显式映射 Pending/PersistedPending/DeliveryIncomplete |
| 关闭部署 Langfuse | `peri-controller/src/langfuse/session.rs` | `LangfuseSession::new_owned`；`LangfuseShutdownOwner::shutdown`；`LangfuseSession::shutdown` | fresh deployment 得到不可克隆的关闭权限；只转发唯一 Batcher join，报告包含已由 turn 观察的累计 HTTP 失败并区分 worker 失败；turn-facing SessionLike 仍只提供 flush（ARC-HOST-SHUTDOWN-001） |
| 修改 Langfuse 事件入口 | `peri-controller/src/langfuse/bridge/langfuse_bridge.rs` | `LangfuseBridge`、`process_event` | 保留统一事件分发与 tracer 锁，trait 入口先持有该 bridge 的 stage 表锁 |
| 修改 v1 事件转换 | `peri-controller/src/langfuse/bridge/v1_conversion.rs` | `UnifiedLangfuseEvent::from_executor_event` | 无映射事件返回 None；v1 LLM 使用 MAIN_AGENT_KEY，工具优先保留 source_agent_id |
| 修改 v2 事件转换 | `peri-controller/src/langfuse/bridge/v2_conversion.rs` | `from_render_event`、`from_observe_event` | 保留 agent identity、request_id、usage 和 compact 语义数据，不修改事件来源；`LlmCallEnd.usage` 原样透传 `Option<TokenUsage>`，缺失时不得构造 `Some(0,0)`（Langfuse 记录「未上报」，不伪造 0 计费），request_id 独立 |
| 维护 bridge stage/middleware 配对 | `peri-controller/src/langfuse/bridge/lifecycle.rs` | `start_stage`、`finish_stage`、`finish_middleware` | stage 按 agent 匹配，找不到时领取 tracer 重放句柄；保留 tracer 锁释放/重取边界 |
| 查看 bridge 收到的子 agent 事件 | `peri-controller/src/langfuse/bridge/lifecycle.rs` | `SubagentTelemetry::on_start`、`on_stop` | 单锁集合与计数只描述此 bridge 收到的事件，不决定观测 parent 或关闭 |
| 调整 turn 开始与终止 | `peri-controller/src/langfuse/tracer/turn.rs` | `on_turn_start`、`on_turn_end` | stage → generation → 主工具批次 → 子 agent → error → agent-run 同步入队，最后返回 spawn 的 flush 句柄；`on_turn_start` 首步登记 sid→本 turn trace 与父观测（不受采样影响），`on_turn_end` 首步 `clear_trace` 清理本 turn 主 sid 与前台子 agent 登记，后台子 agent 登记保留到自身 stop，供指标出口归属；跨 turn 后台子 agent 的 AGENT obs/stage/generation/invocation 不在父 turn 结束时关闭，保留到自身 SubagentStop（前台仍兜底关闭）；`on_turn_end` 接收 `AttemptTelemetryOutcome`；trace 级 metadata/tags 由 `LANGFUSE_METADATA`/`LANGFUSE_TAGS` 经 `trace_metadata`/`trace_tags` 写入，空配置不上报空对象/空数组；observation metadata 的 `attempt_id` 写真实 AttemptId（不是 `trace_id`），`trace_id` 仍自生成并用于采样/关联 |
| 改指标事件归属（metrics → Langfuse） | `peri-controller/src/langfuse/{langfuse_metrics_sink,turn_traces}.rs` | `LangfuseMetricsSink::record`；`TurnTraceRegistry::{register,register_outliving_turn,clear,clear_trace,resolve}`；`ActiveTurnTrace` | 指标按自带 `sid` 取该会话活跃 turn 归属（不再各开 root trace）：`register` 同时保存 trace 与父观测（采样 turn 为 trace id 映射的根 span，未采样为 None），指标挂到父观测下而非成为第二个 root observation；子 agent 的 thread id 在 `on_subagent_start` 登记、`on_subagent_stop` 清理，前台子 agent 随 turn 结束 `clear_trace` 清理，后台子 agent 用 `register_outliving_turn` 保留到自身 stop（活过父 turn 的工具失败指标仍归原 trace）；未采样 turn 仍登记（父观测为 None），其指标共享 trace 但无父观测；仅无活跃登记（未开始/已结束/无 sid）时回退独立 root trace，事件不丢；`clear`/`clear_trace` 都是 compare-and-remove，不误删后一 turn；出口由 ACP host 在 Langfuse 可用时安装（无 Langfuse 不落盘、不发电） |
| 修复遗留 stage/generation | `peri-controller/src/langfuse/tracer/turn_fallback.rs` | `close_stage_parents`、`close_abandoned_generations`、`GenerationFallbackStatus::for_outcome` | 先补 parent，再按终态或稳定失败分类补 child；保留未解析 owner 的诊断元数据 |
| 修改错误遥测 | `peri-controller/src/langfuse/tracer/turn_error.rs` | `emit_error_turn`、`failure_error_class`、`failure_output` | 未采样 fatal 先创建合成 parent，再发 ErrorTurn；只写稳定错误分类和允许的 HTTP 状态；合成 trace 合并 `LANGFUSE_METADATA`/`LANGFUSE_TAGS`，内部 `synthetic_error`/`error_class`/`error_schema_version` 优先、配置同键不覆盖；采样错误轮次复用 turn 开始时的 trace |
| 修改边界错误 | `peri-controller/src/error.rs` | `ControllerError`、`SubscriptionError` | Controller 错误保留 Runtime 来源；广播错误区分 Lagged 和 Closed |

## 子 agent 注册与生命周期

| 功能 | 文件 | 入口/关键点 |
| --- | --- | --- |
| 唯一状态 owner | `peri-controller/src/langfuse/tracer/registry/subagent_registry.rs` | `SubagentRegistry`、`ActiveSubagent`；持有 by_agent_id、invocations、pending_starts、gate_cache |
| 内容归属 | `peri-controller/src/langfuse/tracer/registry/subagent_registry.rs` | `ownership`、`observation_id_of`、`is_main_agent`；事件侧 agent_id 查表，未注入主身份才启用既有 fallback |
| 内部数据与诊断 | `peri-controller/src/langfuse/tracer/registry/types.rs` | `SubagentStatus`、`IncompleteReason`、`GateEvent`、`SubagentStartOutcome`、`ClosedSubagent`；registry 根 re-export 内部路径 |
| 有界乱序缓存 | `peri-controller/src/langfuse/tracer/registry/gate.rs` | `try_gate`、`take_gated_events`；容量 64，满时逐出旧事件并拒绝新事件，重放保留原次序 |
| 父调用与子 Start 关联 | `peri-controller/src/langfuse/tracer/registry/registration.rs` | `register_invocation`、`on_subagent_start`、`try_join`；按同 parent 的未绑定 invocation FIFO join，冻结 parent 后取出重放事件 |
| Stop/ToolEnded 回收 | `peri-controller/src/langfuse/tracer/registry/closure.rs` | `on_invocation_tool_end`、`on_subagent_stop`、`close_subagent`；双信号齐备才回收，保留各路径的 flush/remove 顺序 |
| turn 结束兜底 | `peri-controller/src/langfuse/tracer/registry/closure.rs` | `cleanup_turn_end`、`runs_past_turn`、`outlives_turn`、`finish_observation`；统一投影 close 并设置 private observation_closed，已有 Incomplete 诊断也必须收尾，已 closed 不再关闭；仅未收 Stop 的 Active/PendingInvocation 后台分支跨 turn 保留，已收 Stop 的 PendingInvocation 在 turn 结束按 ParentLost 收尾并释放 pending_start；父链遍历以访问集判环并告警，不设固定层数截断 |
| tracer 创建/重放/关闭 | `peri-controller/src/langfuse/tracer/subagent_events.rs` | `handle_join_outcome`、`emit_subagent_obs_start`、`emit_subagent_close`；先开 parent 再重放，关闭时先补 stage 再 flush batch |

## 其他观测子系统

| 功能 | 文件 | 入口/关键点 |
| --- | --- | --- |
| Tracer 状态与构造 | `peri-controller/src/langfuse/tracer/langfuse_tracer.rs` | `LangfuseTracer`、`new`、`new_with_attempt_id` |
| LLM Generation | `peri-controller/src/langfuse/tracer/llm_events.rs`、`peri-controller/src/langfuse/tracer/generation.rs` | `on_llm_start`、`on_llm_end`、`on_llm_retrying`、`GenerationTracker` |
| 工具事件与批次 | `peri-controller/src/langfuse/tracer/tool_events.rs`、`peri-controller/src/langfuse/tracer/tool_batch.rs` | `on_tool_start`、`on_tool_end`、`emit_tools_flush`、`ToolBatch` |
| Stage/Workflow/Compact/Middleware | `peri-controller/src/langfuse/tracer/span_events.rs` | `on_stage_start`、`on_stage_end`、`on_compact_end`、`on_workflow_end`、`on_middleware_end` |
| Stage 身份与父链 | `peri-controller/src/langfuse/tracer/stages.rs` | `StageHandle`、`StageSpans`、`MAIN_AGENT_KEY` |
| 中间件 Span 与 Compact Span | `peri-controller/src/langfuse/tracer/middleware.rs`、`peri-controller/src/langfuse/tracer/compact.rs` | `MiddlewareTracer`、`CompactSpan`、`CompactEndInfo` |
| 采样与基础设施 | `peri-controller/src/langfuse/tracer/sampling_decider.rs`、`peri-controller/src/langfuse/tracer/event_builder.rs`、`peri-controller/src/langfuse/tracer/usage.rs` | `SamplingDecider`、`try_add_or_warn_via_session`、`build_usage_details` |
| 背压丢弃遥测 | `peri-controller/src/langfuse/drop_telemetry.rs` | `LangfuseDropRegistry::record`、`snapshot` |
| session 抽象和配置 | `peri-controller/src/langfuse/{session,langfuse_session_like,config}.rs`；配置事实源 `peri-config/src/observability/langfuse_config.rs` | `LangfuseSession`、`LangfuseSessionLike`、core `LangfuseConfig` re-export |

## 回归与跨模块契约

- ARC-CANCEL-001：Controller → Runtime → SessionHandle 原样定位转发；见 [`architecture-contracts.md`](../standards/architecture-contracts.md) 和 [`peri-runtime` 索引](peri-runtime.md)。
- ARC-EVENT-001：`publish_event` / `publish` 是协议化前广播出口；Langfuse 旁路不参与业务执行，不建立第二条事件投递链。
- 控制面测试：`peri-controller/src/controller_test.rs` 覆盖取消、事件广播、会话销毁与端口注入。
- 异常关闭回归：`peri-controller/src/langfuse/tracer/registry_lifecycle_test.rs` 的重复 Start/Stop、已 Closed 后重复 Stop、已收 Stop 的 PendingInvocation 跨 turn 释放、超过 32 层父链与成环终止；子 agent 终态与 Workflow 在内存闭合后发送一次完整 Create，不重发同 ID 更新。
- 观测顺序回归：`peri-controller/src/langfuse/bridge_test.rs` 的双 producer/乱序矩阵，以及 `tracer/tracer_test.rs` 的缺少 LlmCallEnd、未采样错误 parent-first 和错误内容保真。
- trace 级 metadata/tags 回归：`peri-controller/src/langfuse/tracer/trace_metadata_test.rs` 覆盖正常轮次、空配置、未采样错误合成 trace（内部字段优先）、采样错误轮次复用单 trace，以及本地 OTLP 捕获端点上的 `langfuse.trace.metadata.<key>`/`langfuse.trace.tags` 属性。
- bridge 原有内联测试入口迁到 `peri-controller/src/langfuse/bridge/lifecycle_test.rs`，保留 `bridge::tests` 模块路径。
- 验证：`cargo test -p peri-controller`、`cargo test -p peri-controller --doc`、`cargo clippy -p peri-controller --all-targets -- -D warnings`；集成测试使用 `FakeLangfuseSession`，不向真实服务发请求。
