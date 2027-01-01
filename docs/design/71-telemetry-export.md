# Langfuse 遥测导出与交付确认

状态：现行设计。Peri 在观测结束时生成完整事件，交给部署持有的 batcher 异步发送。调用方据入队、flush 和 shutdown 各自的回执判定进度；这些回执的范围不同。

## 观测与传输

每个可导出的观测以完整 Create 编码为 OTLP span，发送到 `/api/public/otel/v1/traces`，使用项目公钥与私钥组成的 Basic 认证，并设置 `x-langfuse-ingestion-version: 4`。同一 ID 的 span 重发不能充当更新。Update 与 Score 在该入口显式拒绝，Session 和 SDK record 不生成 span。[OTLP 契约测试](../../langfuse-client/tests/it/otel_contract.rs)

队列槽位、待发 JSON 字节、单事件、批次、编码字节与发送并发分别受限。宿主可注入暂存端口；启用后，较大正文与可交接的待发记录按暂存策略处理。生产者和单次执行（Attempt）不持有发送任务的关闭权。`Batcher::stats` 暴露累计计数，统计不含原始正文；上述预算衡量导出器管辖的对象，不能推导整个进程的 RSS。[实现入口](../code-index/langfuse-client.md) · [跨层暂存与关闭契约](../standards/architecture-contracts.md#arc-telemetry-spool-001)

**现行**（D3，与 D2 同一次破坏性发布）：`EventEnvelope.attempt_id`（及 `UnstampedEvent.attempt_id`）值为该事件源的真实 AttemptId（与 `_meta.peri.requestId` 不相等；无 Attempt 的早失败保留空串），事件身份字段统一为 `attempt_id`；去重键为 `(session_id, attempt_id, session_seq)`。Langfuse metadata 使用 `attempt_id`，值为真实 AttemptId（不再是 tracer 的 `trace_id`）；`trace_id` 仍由 tracer 自生成，采样与关联不变。旧记录不改写；外部查询/看板/告警需同窗口迁移（旧值曾是 `trace_id`，新键是真实 AttemptId，需用 `trace_id` 回查旧 trace；查询键迁移示例见 CHANGELOG）。

## 整轮输入输出与分批关联

采样轮次先登记 trace、session 和用户等筛选属性。根 span 与 `agent-run` 在轮次结束时各入队一次，时间覆盖本轮，随后补齐未结束的阶段、工具和错误事件。此前已完成的子观测可先到，关联依赖稳定的 ID。根 span 同时写入 `langfuse.observation.input/output` 和兼容的 `langfuse.trace.input/output`。另以 `turn-result` 事件记录结束时刻和终态，通过显式 trace 输入输出覆盖接收端可能从先到阶段继承的队列统计。结果事件具有独立 ID，不改变根的开始时间，不携带重复的 observation 正文。若事件桥在轮次正常收尾前释放，保留父节点并在主 agent 上标记 `lifecycle_incomplete`。

主事件桥仅采集相同 Attempt 的主 agent。实际交付的用户文本按 generation 与 input ID 去重，首次交付替换启动参数。成功回复取自当前轮次已提交的最终 AI 消息，仅保留可见文本。工具参数、推理片段、子任务输出及历史回复不作为本轮最终答案。中止没有成功输出，失败沿用终态诊断。未采样错误仅使用原有合成观测路径，未采样普通轮次不收集用户正文。

正文按单事件字节上限限制，输入去重键另有 256 KiB 上限。超限字段整项省略并记录无正文诊断。若原文合计、JSON 转义或双写后的 OTLP 单条请求仍超限，保留无正文的父节点，结果事件用 JSON null 清空可能继承的阶段数据，继续遵循队列和请求预算。Generation 的完整请求快照策略保持不变。

同一 trace 的事件在入队前共享只读的名称、用户、会话、标签和元数据。内存按部署预算预留，编码字节按实际传输逐条计算。即使每批只发送一个 span，或后台任务跨轮完成，事件仍可按相同属性筛选。属性预留失败会告警，事件可沿原路径入队。

## 用量和可筛选属性

正常结束与归属待确认的 Generation 共用同一份 [用量转换](../../peri-controller/src/langfuse/tracer/usage.rs)。`langfuse.observation.usage_details` 的 `input` 扣除读取和写入缓存的 token，`total` 仍等于模型归一化的输入与输出之和。缺失的用量或缓存分项留空，显式零值保留。缓存分项大于输入总数时，只上报总输入、输出及合计，避免推算不存在的分项。未报告缓存读取时不触发低命中告警。兼容接口只在缺少 `usageDetails` 时读取旧 `usage`。

`langfuse.trace.tags` 以 OTLP 字符串数组编码。逐项保留观测等级、状态消息和 Generation 的提示词版本，只有错误映射到 OTLP ERROR。参见 [Langfuse 属性约定](https://langfuse.com/integrations/native/opentelemetry) 和 [用量分项约定](https://langfuse.com/docs/observability/features/token-and-cost-tracking#usage-details-contract)。

## 并行与跨轮观测

同一批 Act 可以并发启动多个子任务。子任务用父 agent 和 `parent_tool_call_id` 匹配工具调用，启动顺序不决定归属。只有旧事件缺少调用 ID 时才按同一父 agent 的调用顺序匹配。流式预告的空参数不能代替正式派发的输入。已结束的子任务用新的调用 ID 恢复时生成新的观测，重复的启动事件不会复用旧调用。

父轮结束时，仍在运行的后台任务保留自己的阶段、模型请求快照、工具批次和调用关系。子任务停止后按原 trace 导出，最后一个追踪器释放时才兜底关闭仍缺终态的后台观测。收尾只尝试同步入队，部署仍持有排空和关闭权限。

阶段即使不足一毫秒也能成为有效父节点。没有实际压缩工作且未报错的 Compact 阶段仍省略。压缩起止按 agent 匹配并沿用开始时的父节点。`Failed` 为错误，主动延后或取消不计作失败。Micro 或 Smart 已提交而后续 Full 失败时，保留收益并标记为 WARNING。

## 如何判定交付

| 观察点 | 可得结论与处理 |
| --- | --- |
| 入队成功 | 导出器已接纳事件，仍需准备、编码和提交 HTTP。 |
| HTTP 200 | 限量读取并解析 OTLP JSON 响应。若 `rejectedSpans` 非零，返回 `PartialSuccess` 并累计受影响的批次与 span 数；已部分接纳的整批不能重发。收到 200 响应头后，正文超时、过大、截断、格式错误或发送任务收尾失败均按终态失败报告，不重发整批。 |
| 临时不可用 | 对 429、502、503、504 和可恢复的传输错误按预算退避重试，同时考虑 Retry-After 和累计期限。若本轮剩余时间不足，后续发送周期仍遵守服务端指定的最短等待。永久错误直接报告。 |
| flush | 按 FIFO 边界等待先前已接纳的事件和准备工作。报告该前缀的交付与失败，不等待以后才入队的事件。 |
| shutdown | 部署 owner 关闭准入并排空、等待 worker。报告累计失败；超时、暂存待交付或清理未完成时保留原所有者，以便后续再次等待或继续收尾。 |

收到服务端的成功应答是客户端能观察到的终点。要证明远端已可查询某条观测，需要独立核对；服务端持久化和生产负载能力不能仅由导出器回执证明。[响应判定](../../langfuse-client/src/client_response.rs) · [关闭与重入](../../langfuse-client/src/batcher/shutdown.rs) · [暂存恢复测试](../../langfuse-client/tests/it/spool_recovery.rs)

[返回 01 总体架构](01-architecture.md) · [设计目录](README.md)
