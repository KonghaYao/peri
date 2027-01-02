# Async Compact 的模型视图、驻留预算与归档

> 现行设计。压缩由 RCRA 的 Compact 阶段按请求预算调度。历史版本的投影和归档仍可读取。手动压缩、Full、Micro 和实验开关已退出执行路径。旧事件与遥测枚举（如 `CompactStrategy::{Full, Micro, Smart}`、`CompactOutcome` 旧变体、`FullEscalationReason`）及旧投影字段仅保留用于历史解码与读取，不构成执行路径。

## 从预算到一次异步任务

[入口](../../peri-agent/src/agent/stages/compact/compact_stage.rs) 先刷新当前模型视图和工作工具集的估算。最近一次有效 provider usage 与之后的正增长共同计入预算。请求可用量等于窗口扣除输出预留。Reason 固定工具目录后复检同一份历史。

| 情形 | 行为 |
| --- | --- |
| 已有任务 | 每会话至多一个内存槽位，复用同一会话的在途工作与 ready 结果；在途任务不打断已在执行的当前步。比例/驻留触发时当前 loop 继续运行，只有请求超窗时才进入 `CompactPending` 等待发布结果。 |
| 低于 Async Compact 阈值且驻留字节未超限 | 沿用当前视图。没有窗口时关闭比例触发。 |
| 达到 Async Compact 阈值、已超窗或驻留字节超限 | 对活跃自有历史做一次前缀替换：按协议安全边界选出保留尾部，前缀 `0..boundary` 替换为一条 compact 信息（摘要 user 消息），尾部保持原样。生成在后台独立运行，只读冻结前缀并写内存槽位（预留摘要 `MessageId`，`Running → Ready(Result<String, AgentError>)`），不写 transcript、不落持久化空行、不发完成事件；调度后当前 loop 立即继续（不背压），下一次进入 Compact（含 Reason 固定工具目录后的复检）消费 ready 槽位并原子提交排除关系与摘要消息。 |
| 已超窗 | 唯一等待边界 `CompactPending`：已有任务等待完成并在原请求仍有效时复核预算；无任务且自动压缩启用、未 settled 时启动一次并等待。发布后仍超窗且估测严格下降可再调度一次前缀压缩；无法安全缩减、摘要失败、自动压缩关闭或前缀只剩旧摘要/无新活跃内容时返回显式 `AgentError::CompactBudgetUnrecovered`（含 `input_tokens`、`context_window`、`full_attempts`），不转发 provider。 |
| 无可用压缩内容、摘要失败或重算后没有进展 | 保留原历史；摘要恢复预算耗尽的生成失败仍以 `CompactRecoveryExhausted` 显式结束本轮。失败快照可由后续显式触发重试，同一压力样本不立即重试；已发布压缩在同一压力样本下不再自动重调度。比例/驻留摘要后台失败、版本失配或丢弃只丢弃本次槽位结果并继续原请求，不永久阻塞；超窗下 stale 可按最新快照重新调度一次，第二次 stale 或不可重试时返回显式错误。 |

配置见 [CompactConfig](../../peri-acp-types/src/compact.rs)。开关 `async_compact_enabled` 默认开启，旧键 `auto_compact_enabled` 作为反序列化别名继续可读；Async Compact 触发阈值 `async_compact_threshold` 默认为窗口的 65%（200k 窗口为 130,000 tokens），硬顶 95%（超出按 95% clamp；显式配置如 0.90 仍按配置执行；请求准入硬顶为窗口扣除输出预留 `window/25`，约 96%），旧键 `auto_compact_threshold` 同样作为别名可读。已废弃的目标水位 `auto_compact_target` 不再有对应字段，旧键被 serde 忽略且不参与任何行为。非法阈值（负数或非有限数）回落默认 0.65，不再 clamp 成 0.0 的必触发值。驻留预算 `max_resident_history_bytes` 默认为 128 MiB，0 关闭。该值只统计**活跃自有区**（不含 inherited 与已排除原文）的 reserved bytes，不能推断进程 RSS；超限即触发，同一压力样本不重复调度，新的正增长或压力证据才会再次触发；活跃自有区口径避免继承区或易失原文造成空转。关闭 Async Compact 仍恢复已提交的摘要和旧投影。

`compact_user_message_max_tokens`（默认 20,000）控制压缩后保留尾部的 token 预算；实际预算同时不超过窗口的五分之一。固定前缀低于比例阈值时，尾部公式为 `min(compact_user_message_max_tokens, window/5, threshold - fixed_prefix - min(summary_target, threshold/2))`；固定请求前缀本身已越过阈值时（如 32k 窗口冻结 system 与工具定义约 22k，占 69%），阈值余量已不足以保留尾部，尾部公式改用硬顶余量 `min(compact_user_message_max_tokens, window/5, hard_cap - fixed_prefix - summary_target - window/16)`，其中 `hard_cap = window - window/25`、`window/16` 是确定性的工作余量；比例触发仍按估算达到阈值即执行，不因固定前缀越过阈值而暂停。两种情形再统一应用「压缩后至少能容纳一个满额单步工具批」不变式（与单步工具输出预算共用 `compact_v2/budget.rs` 的窗口 helper）：设 `cap` 为正常窗口的 65% 阈值或小窗口的 `hard_cap`，`single_step_cap = min(8_000, window/10)`，`available = cap - fixed_prefix - summary_target`，`single_step_budget = min(single_step_cap, available/2)`（尾部上限更小时同步收缩），`tail_budget = min(原有尾部公式, available - single_step_budget)`，始终满足 `tail_budget >= single_step_budget`；窗口极端不足时两者按同一上限一起收缩，两者之和不超过 `available`。64k 窗口固定前缀 21,967、摘要目标 6,400 时 `available = 13,233`、单步 6,400、尾部预算 6,833（原公式 12,800 被收紧），压缩后基础估算（固定前缀 + 摘要目标 + 尾部）≤35,200 = 41,600 − 6,400，距 41,600 的 65% 阈值至少保留一个单步批；固定前缀 22,000 时尾部 6,800。32k 小窗口硬顶 30,720、固定前缀 21,967、摘要目标 2,188 时 `available = 6,565`、单步 3,200、尾部预算 3,365（原公式 4,565 被收紧），基础估算 ≤27,520 = 30,720 − 3,200，距硬顶保留一个单步批；固定前缀 22,000 时目标 2,180、尾部 3,340。200k 窗口目标 16,000、尾部保持 20,000 的配置上限不变。摘要长度目标同样按窗口与硬顶余量自适应：目标取 `min(summary_max_tokens, 模型已解析单次输出上限, max(512, (硬顶 - 固定前缀)/4), window/10)`（无窗口信息时保持配置上限；正常窗口再不超过比例阈值的一半，避免低阈值配置吃光尾部），摘要请求的 `max_tokens` 取 `min(模型已解析单次输出上限, max(target * 2, 12288))`，其中 12,288 推理余量只在窗口收紧目标时生效且不超过窗口一半（未声明输出上限的 provider 仅在窗口收紧目标时写入该上界）。32k 窗口固定前缀 22k 时余量 8,720 → 目标 2,180、首轮目标 1,090、`max_tokens` 12,288（effort=max 约 8–12k 推理加 1–2k 摘要可单次闭合）；固定前缀 21,967 时目标 2,188、首轮 1,094、`max_tokens` 12,288。64k 窗口 `min(9,868, 6,400) = 6,400`、首轮 3,200、`max_tokens` 12,800；200k 窗口余量远大于 16k 目标，保持 16,000/8,000 与 32,000 不变。固定前缀的 `prompt_suffix_tokens` 保证首轮比例检查也使用完整 system 估算（不含未绑定时的纯估算）。尾部只保留最近的活跃自有条目，前缀中旧 assistant/tool 工作、旧摘要、提醒、受保护证据和用户消息一并进入摘要输入，不再按保留策略或保护边界筛选。外部 Codex 兼容层的后台预压缩与 post-turn 阈值（默认 0）以及 OpenAI 原生 compaction item / `compaction_trigger` 能力分支尚未启用，作为后续扩展点。

纯前缀替换不设保护规则、工具 retention/回执保护、旧摘要保护、最小收益门槛、排除区间或碎片多段迭代。边界只保证协议有效：若尾部预算边界会拆开 `tool_call` / `tool_use` 与 `tool_result` 配对，边界推进到该交换最后一条结果之后，使整个交换进入压缩前缀，尾部其余消息逐字节保持原样；不再向后收缩到调用消息，否则单个超出尾部预算的大并行工具批次会把前缀压到只剩旧摘要。若按预算选出的前缀只包含既有摘要，则把剩余活跃历史一并纳入前缀以取得进展；活跃历史只剩摘要时没有可压缩内容。继承的 ancestor 区只读，不参与自有区压缩。一次压缩后上下文只剩 compact 信息与保留尾部；摘要消息本身在后续压缩中不被特殊保护，可再次进入前缀被新摘要替换。同一压力样本只调度一次，压缩发布后需要新的正增长或压力证据才会再次触发主动阈值压缩。比例阈值按估算达到即触发，不因固定请求前缀越过阈值而暂停。压缩后估算仍高于阈值不暂停比例触发：真实估算（含摘要生成期增长）高于阈值时，新的正增长会再次按比例压缩，直到回落；估算回落至阈值以下则停止触发。

压缩前的活跃前缀条目全部标记 `excluded` 与 `superseded_by = 摘要 ID`；摘要携带 `compact_range`（`source` 指向前缀首尾，`after = None` 使摘要位于自有区最前，`prior_receipts` 保留仍存活跃来源的已提交回执），因此已发布摘要替换整个前缀而不只是某个连续工具交换。

## 单步工具输出预算与续接提示

同一 assistant step 的全部工具结果在写入 transcript 前共享单步合计预算 `min(8_000, window/10)` tokens（按字符 `chars/4` 估算；64k=6,400、32k=3,200、200k=8,000；主会话与子代理按各自窗口执行，位于 `peri-agent/src/agent/stages/tool_dispatch/tool_output_budget.rs`）。超出时按模型调用顺序截断正文并附加明确的已显示/总 token 标记：每个 `tool_call` 仍保留自己的 `tool_result` 消息与既有 ID/配对，不丢弃结果、不改变 MCP 工具名、不把原始完整输出回灌 `system_reminder`；小输出批次保持原样。Read 结果按完整行截断，标记给出已显示行数、建议下一 `offset`/`limit` 并提示可编辑已显示行；预算耗尽时保留尽量多的前缀或返回缩小范围/分步调用的短提示，只有预算真正耗尽时才允许空结果。截断后的内容进入 transcript 与 token 估算，显示事件仍可保留完整输出。后台子代理完成通知注入父会话时，成功报告正文同样限制在 4,000 tokens（保留头尾）并注明完整报告在子线程中可经 `resume` 取回，避免完成提醒绕开单步预算。

摘要与续接提示（`compact_v2/descriptions/summary_system_prompt.md`、`summary_user_prompt.md`、`peri-acp-types/src/compact.rs` 的 `CONTINUATION_HINT` 与主系统提示 `07_runtime.md`）明确摘要与保留尾是下一步工作的记忆：压缩后从摘要的当前任务与可执行下一步继续推进，不为了恢复已总结文件而批量/整文件重读；摘要必须携带跨多次压缩持续保留的**累计已修改文件清单**（所有成功 Edit/Write/Bash 写入的文件及一句话改动，不得丢弃历史修改，最终答复覆盖全部历史修改）与**待编辑 verbatim 片段**（每个下一/待执行 Edit/Write 的文件路径、最小唯一可逐字复制的 `old_string` 原文与目标替换/意图，声明这些片段已保存在摘要中、可直接用于 Edit 而无需重读整文件；仅保存立即待改片段，32k 目标约 2,188 tokens 时优先保留全部修改清单与最关键 1–2 个片段）。下一步必须是具体可执行动作（直接 Edit 或验证命令），不得把重读整文件列为步骤；确需原文时仅允许先 Grep 定位、再只读 10–40 行并立刻编辑。摘要输出需记录已读/已改文件状态与明确下一步，不得把“重读已总结文件”列为默认下一步；这些内部提示仅进入摘要生成与续接消息，不展示内部 prompt 列表到用户 UI。

[请求回执](../../peri-agent/src/session/transcript/coverage.rs) 由最终请求的来源 ID 和实际内容版本产生，随有效模型响应一起提交；版本哈希按已提交条目缓存，仅在内容替换或破坏性变更后失效，请求与核对路径都比较缓存值。

## 生成、发布与让出

1. [PendingCompact](../../peri-agent/src/agent/stages/compact/pending.rs) 固定会话、来源、待压缩前缀（`replaced_ids`）、内容版本和预留摘要 `MessageId`。每会话至多一个内存槽位，后台任务从 `Running` 写为 `Ready(Result<String, AgentError>)`；执行器仅收到被压缩前缀的模型可见消息副本与生成配置，不持有历史写入权。跳过和生成期间都不会在 transcript 预写占位行；TUI 的压缩中提示只是本地展示层状态，不进入历史。普通 turn Stop 不取消会话级后台任务；关闭、删除、回退或显式失效递增任务 epoch 并取消任务与丢弃结果。
2. [生成器](../../peri-agent/src/agent/compact_v2/generation.rs) 独立运行。摘要请求上限默认 3 次，整项工作超时 180 秒（超时、失败或取消均不会发布半截摘要）。截断时回填已得正文，无正文只允许一次缩短目标后的再生成。摘要预算按窗口硬顶余量与窗口比例收紧长度目标与请求 `max_tokens`（见上文公式；200k 保持 16,000/8,000/32,000，64k 为 6,400/3,200/12,800，32k 固定前缀 22k 时为 2,180/1,090/12,288，其中 12,288 为小目标请求保留的推理余量），保留现有恢复循环。摘要请求超过模型上下文窗口时从最旧的历史消息开始裁剪并重试同一逻辑请求；裁完仍超窗时把 provider 的超窗错误原样返回。模型视图在启动生成前释放，正文缓存按实例、修订和 provider 能力区分。[模型视图测试](../../peri-agent/src/agent/stages/model_view_test.rs)
3. 发布前重查归属、配置、前缀版本与工具配对。快照校验只覆盖 `replaced_ids`：当前活跃自有序列须以其开头且内容与 flags 指纹不变，允许任意新尾部追加并保留在压缩后尾部之后；提交前确认预留 `slot_id` 未被占用，否则拒绝发布且历史不变。摘要未净缩小、内容校验失败、版本不匹配或生成失败只丢弃本次摘要并保留原内容：比例/驻留触发下良性跳过并继续原请求；超窗触发下显式结束本轮（版本失配可基于最新快照重新调度一次，第二次失配仍显式错误）；摘要恢复预算耗尽仍以 `CompactRecoveryExhausted` 显式结束本轮。失败不永久拉黑同一快照，后续显式触发可重试（单次任务仍受 3 次逻辑请求与 180s 整项超时约束）。已发出的请求继续持有原快照。
4. [Transcript](../../peri-agent/src/session/transcript/message_transcript.rs) 消费 ready 槽位并等待已有写入后，以预留 `slot_id` 提交摘要消息和替换关系。确认提交后才更新热态、释放已归档的自有正文并重建索引。结果不确定时必须重载。内存槽位不持久化，进程重启丢弃未发布结果。易失会话仍保留被排除的原文。
5. [Runtime](../../peri-agent/src/agent/stages/compact/runtime.rs) 保留受阻请求的执行身份、Loop 入口已获准的输入 ID 和已耗迭代预算。停止当前请求撤销当前请求续跑，但不取消会话级后台摘要任务；回退、关闭、删除或显式失效递增 epoch 并取消任务。仅 `CompactPending`（超窗等待边界）在模型请求准入与发布复核后恢复请求：任务完成后取回 ready 结果并复核预算；若重算后的实际估计值严格下降且仍超窗，可再启动一次前缀压缩，请求装入窗口后不再为达到某个目标水位继续迭代。比例/驻留触发不进入 `CompactPending`，loop 继续运行，并在下一次进入 Compact/Reason 复检时消费已完成的摘要；后台摘要失败、版本失配或丢弃后继续原请求，不永久阻塞。普通摘要结果只在可发布的执行边界处理，不单独启动推理。会话结束当前轮时尚未完成的工作可在下一次进入同一会话时发布；收尾发布后若仍超窗，已启动的后续后台工作同样留待下一次进入时继续。

## 压缩中状态与可观察事件

- `PendingCompact` 成功调度新的后台摘要任务时发出 `CompactScheduled`（`peri/agent_event` 为 `compact_scheduled`）；复用已有在途任务、调度失败、取消或没有可用压缩内容时不重发。它与提交发布阶段才发出的 `CompactStarted` 区分：Langfuse compact span 仍以发布阶段为起点，`CompactScheduled` 只驱动客户端的压缩中状态。
- 提交成功发 `MessagesCompacted`（客户端 `compact_completed`，携带 `estimated_tokens_before`、`estimated_tokens_after` 与 `estimated_tokens_saved`）。事件在提交后先刷新模型视图再发出：`estimated_tokens_after` 是刷新后的真实压缩后估算（包含摘要生成期新增内容），`estimated_tokens_saved = estimated_tokens_before.saturating_sub(estimated_tokens_after)`，不再用发布时估算减冻结前缀本地节省量推断压缩后值；生成期增长导致仍高于阈值时如实展示。未提交结束（生成失败、版本失配丢弃、发布失败、取消或延后）发 `CompactEnded`（`compact_ended`，携带策略与 `outcome`；失败/丢弃为 `CompactOutcome::Failed`）。普通 turn Stop 不取消后台任务；回退、历史替换（`/clear`、`/rewind`）或会话失效使任务失效并通知取消。
- TUI 在消息流/当前回合的 SystemNote 区域显示一条本地压缩中行（`app-compact-compressing`，按稳定内容标记识别，不进入 transcript），压缩中行与完成提示作为独立可见行展示、不折进正文空档过程折叠组。`compact_completed` 清除该行并显示完成提示，`compact_ended`、回退、执行失败或会话重置清除该行。仅收到发布阶段 `CompactStarted`（旧端或调度事件缺失）时不注入该行，安全降级为只显示既有完成提示。完成时 TUI 用 `estimated_tokens_after` 立即刷新状态栏上下文占用（旧事件缺省时按 `estimated_tokens_saved` 扣减），后续 Act 的 `StateSnapshotMeta` 再以实际用量校正。
- 后台任务跨 turn 存活，其压缩中行随 turn 结束归档到已提交展示区并保持可见，直到上述终态事件到达。事件出口按 turn 订阅，不跨 turn 保留发送权：若任务在 turn 结束后失败/超时，其终态在下一次进入同一会话的 Compact 边界发布时以 `CompactEnded` 收敛；期间回退、`/clear` 或会话重置会直接清除该行。

## 存储、fork 与 rewind

SQLite 与远端 PostgreSQL 共用 [排序与引用规则](../../peri-acp-types/src/store/history.rs)。原文按原始顺序留在完整历史中，替换关系 `superseded_by` 指向同一事务追加的摘要。摘要持久化 `compact_range`，记录原前缀首尾、有效前驱和此前已提交的回执。有效快照在过滤已排除行后按前驱把摘要放回原位置。写入提交校验前驱缺失、相互成环或重复占用同一位置并拒绝；读取路径（加载、fork 发布、rewind 重建）遇同一坏元数据保留 canonical 顺序并告警，不因个别坏摘要令整段历史不可用。

独立 fork 重映射来源、前驱和回执中的消息身份。冻结继承区只携带已授权内容，不能通过摘要获取父会话其他正文；归档成员摘要与目录校验唯一在 fork 快照加载边界完成，后续 ID 重映射只做结构校验。rewind 撤销摘要时，事务同时解除失去替代依据的排除标记。热态从提交后的有效集合恢复，释放过的原文可以重新出现。

## 摘要发布后的冻结快照

历史事务确认后、发布 `MessagesCompacted` 前，宿主通过冻结快照端口尝试一次有界刷新。该端口不调用中间件 Hook。生成中、失败和撤销的任务均不刷新。只有具备宿主会话状态、执行环境和已发布快照的主会话参与，子 Agent 和 Workflow 沿用继承快照。

刷新绑定要求项目指令面（`AgentsMdMiddleware`）未关闭且不是上述冷恢复隐藏子线程；读取只接受 Unix 本地已连接的可信 builtin workspace，非 Unix、远端 Workspace 或不可用的 builtin workspace 都使整份刷新失败。项目指令经 `index`、`main`、`local` 无缓存读取并验证来源与摘要；启用的 MetaHarness 段落只按 `enabled_sections` 重读正文，技能目录重新发现。刷新当天、当前配置语言、当前 cwd 和本地探测结果用于重渲染 `system_prompt` 与环境块。内容域重建 `system_prompt`、`environment_prompt`、`claude_md`/`claude_local_md`、`skill_summary`、日期、语言、`runtime_env` 与已启用段落正文；策略域沿用 `external_instructions`、`disabled_middlewares`、`beta_flags`、`builtin_assembly_mode` 与 MetaHarness 行为开关/`enabled_sections`。确认删除或空项目文档清空对应贡献，缺失段落回落内置；读取、来源、摘要、结构校验、编解码任一失败均放弃整份候选并保留旧快照；被 `sanitize_section_overrides` 拒绝的覆盖项只移除自身、记录诊断并回落内置段。

快照分三层：持久基线 `threads.frozen_context` 字节在准入时 write-once，只有已发布摘要后的刷新按原字节 CAS 替换整份 V5 快照且不改 `updated_at`；宿主热态 `SessionState.frozen` 可叠加部署运行态收紧，不落盘；attempt 级 `LiveFrozenSnapshot` 只在进程内传播当前已发布结果，不持久化，也不被已有子线程继承。候选构建、校验或 CAS 冲突保留旧持久快照并仅告警，不撤销历史，也不发布局部结果；CAS 成功后若热态目标已关闭、正在关闭或代次变化而拒绝热替换，持久新值保留、不回滚并告警。新快照在同一 attempt 的下一次请求通过 `LiveFrozenSnapshot` 生效；当前 attempt 的请求与估算读取同一份快照，不设项目指令 overlay。刷新形成新的提示词代次；内容未变时重渲染得到的 system 前缀字节不变，不会更换 provider 缓存前缀，只有内容实际变化时才可能使 provider 缓存前缀失效。压缩预估只读取静态部分。Reason 构造请求时固定一次项目指令、技能摘要等动态内容，最终预算检查与发送使用同一份内容。已有用量基线时仅计入新的增长。冷恢复和之后的 fork 取最新持久值。父会话刷新后新建的 child / workflow 取直接父线程最新已保存（本宿主 live 已发布）快照，workflow 每次 run 启动读取本宿主最新 live 已发布快照（冷恢复时读当前已保存字节）并在 run 内定格；已有子线程、运行中 Workflow、旧 fork 独立保留旧值，新 child 继承直接父线程已保存的字节并保持根归属校验；恢复时的运行态限制不写入 V5。V1–V4 可解码；成功刷新统一写出 V5，V4 只以已有 `section_overrides` 键作为兼容启用集合，不猜测新启用段落；V5 的 `enabled_sections` 保存准入时全部启用的 `SECTION_IDS`（含当时无文档的段落）。

## 旧投影与归档兼容

已提交的投影仍由 [渲染器](../../peri-agent/src/agent/compact_v2/projection.rs) 恢复。早期版本使用预览、收据、整组省略和归档目录。恢复时检查版本、来源、分组和依赖。旧硬记忆按当前权限与工具目录修正恢复提示。新摘要不会增加旧归档的授权范围。

`ReadContextArchive` 经 MCP 提供只读回查。目录引用绑定来源、锚点和内容摘要，范围引用另绑定固定尾界。当前会话可读自身归档；子会话仅读冻结 inherited 中明确授权的根与范围。父会话后来新增的正文不自动授权。

服务按目录分页或按原文字节分块，对返回的元数据和游标也计入预算。默认 2048 tokens，可请求 256–4096。附件只返回历史中保存的内容，无法回查的外部 URL 不构成省略依据。缺失、无权、摘要不符、暂时不可读时明确出错，读取不会重新执行原工具。[归档协议](../../peri-acp-types/src/context_archive.rs) · [读取测试](../../peri-agent/src/context_archive_test.rs)

恢复区可以同时记录技能、文件和决策。技能条目以 `SkillTool("名称")` 开头，支持编号、同行并列与明确的旧式激活标记。普通列表首词、正文举例和围栏内示例不会生成下一轮的重载指令。生成器按选段内可验证的激活记录补齐缺失条目。纯历史清单不能取消活跃项，具名的明确退出标记可以，后续重新激活仍有效。已经补写成标准调用的错误条目缺少来源，无法仅按拼写自动清除。[条目解析](../../peri-acp-types/src/compact_recovery_test.rs) · [连续交接](../../peri-agent/src/agent/compact_v2/summary_test.rs)

## 验证

[阶段与 SQLite 回归](../../peri-agent/src/agent/stages/compact_retry_test.rs) 覆盖前缀整段替换、尾部保留、工具配对边界对齐、65% 阈值与 95% 硬顶、200k 下 65% 触发与压后回落、64k 摘要目标 6,400 / 尾部 6,833 保留 8 路并行 Read 截断批并满足 `after <= 41,600 - 6,400`、连续读—压缩—编辑收敛、后台摘要不阻塞 loop 与内存槽位跨轮写回/激活、比例/驻留失败与版本失配丢弃后恢复、超窗唯一等待边界与严格下降再压一次、预留 slot ID 冲突拒绝发布、超窗 stale 单次重试、32k 固定提示词（约占 69%）在比例阈值即触发压缩并由同一压力样本去重与硬顶控制不循环压缩、32k 硬顶余量尾部 3,365 保留 20 路并行 Read 批不留 `tail=0` 且 `after <= 30,720 - 3,200`、多轮读批次压缩收敛、32k 自适应摘要预算收敛与 3.5k 推理 token 下摘要闭合、32k MaxTokens 恢复、首轮固定前缀含 pin 补差、超窗前缀压缩、摘要请求超窗裁剪与 provider 错误返回、快照版本失配丢弃、生成期追加、事务成功后的热态与冷恢复、显式回退、失败与停止；摘要预算单测见 [generation_test.rs](../../peri-agent/src/agent/compact_v2/generation_test.rs) 与 [budget_test.rs](../../peri-agent/src/agent/compact_v2/budget_test.rs)，单步工具截断测试见 [tool_output_budget_test.rs](../../peri-agent/src/agent/stages/tool_dispatch/tool_output_budget_test.rs)。另见 [fork 与位置校验](../../peri-acp-types/src/store/history_test.rs)、[远端事务测试](../../peri-resources/src/sessions/remote/full_remote_test.rs)。远端实测需要独立的 PostgreSQL 测试环境。

[返回 10 Agent 执行循环](10-agent-loop.md) · [设计目录](README.md)
