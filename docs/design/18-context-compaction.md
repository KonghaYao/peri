# Async Compact 的模型视图、驻留预算与归档

> 现行设计。压缩由 RCRA 的 Compact 阶段按请求预算调度。历史版本的投影和归档仍可读取。手动压缩、Full、Micro 和实验开关已退出执行路径。旧事件与遥测枚举（如 `CompactStrategy::{Full, Micro, Smart}`、`CompactOutcome` 旧变体、`FullEscalationReason`）及旧投影字段仅保留用于历史解码与读取，不构成执行路径。

## 从预算到一次异步任务

[入口](../../peri-agent/src/agent/stages/compact/compact_stage.rs) 先刷新当前模型视图和工作工具集的估算。最近一次有效 provider usage 与之后的正增长共同计入预算。请求可用量等于窗口扣除输出预留。Reason 固定工具目录后复检同一份历史。

| 情形 | 行为 |
| --- | --- |
| 已有任务 | 复用同一会话的在途工作。完成后优先验证结果。 |
| 低于自动阈值且驻留字节未超限 | 沿用当前视图。没有窗口时关闭比例触发。 |
| 达到自动阈值或驻留字节超限 | 尝试选取一段历史并启动后台摘要。只要请求能装入窗口，Reason 继续使用原视图。发布后同一压缩工作可继续迭代其他安全选段，直到估测用量不高于目标水位或没有满足进展门槛的选段。 |
| 已超窗且有安全选段 | Loop 让出。Runtime 仅在任务完成且原请求仍有效时复核预算并恢复。 |
| 无可用选段、受保护内容过大或重算后没有进展 | 保留原文，返回输入量、可用量和阻塞原因。生成失败后，后续请求跳过原版本的失败区间，仍可选择其他安全区间。失败区间的长度不计入可节省的预算。 |

配置见 [CompactConfig](../../peri-acp-types/src/compact.rs)。自动阈值 `auto_compact_threshold` 默认为窗口的 95%，目标水位 `auto_compact_target` 默认为窗口的 60%。驻留预算 `max_resident_history_bytes` 默认为 128 MiB，0 关闭。该值统计 transcript 自有与继承区的 reserved bytes，不能推断进程 RSS。关闭自动触发仍恢复已提交的摘要和旧投影。

一次由自动阈值、超窗或驻留预算触发的压缩工作按序发布多个安全选段，每段仍独立生成、校验与发布摘要。只要请求能装入窗口，主动阈值触发的首段不打断当前请求；后续选段在发布边界继续推进，使估测用量不高于窗口的 `min(auto_compact_target, auto_compact_threshold)`（默认 60%）。发布后估计值必须严格下降才能继续选段；若没有满足进展门槛的安全选段，请求已装入窗口时保留现状并允许继续推理，仍超窗时保持阻塞。已发布的摘要自身受保护并固定其前驱，仍只选择其他安全区间。

尚未超窗且由自动 token 阈值触发的主动摘要要求**整份可安全回收历史**在扣除最小摘要行后至少达到完整窗口的十分之一；不再要求单个连续区间独自达到该值，避免保护边界把可回收历史切碎后无法启动工作。已超窗，或仅由驻留字节预算触发的压缩不受该门槛约束：前者仍需能关闭超窗缺口或取得可继续迭代的进展，后者只需存在能净缩小视图的安全选段。目标水位推进期间，后续选段须在扣除最小摘要行后净回收至少 `min(距目标缺口, 完整窗口的二十分之一)`，以有界段数逼近目标并避免为极碎历史反复调用摘要模型。

## 选区、首次处理与工具配对

[选段器](../../peri-agent/src/agent/compact_v2/selection.rs) 读取当前会话已提交且有效的自有历史。继承区只读。仍生效的要求、用户原话、提醒、未确认输入、错误、不可替代的证据和跨消息依赖形成边界。含未知工具、无执行证据或未终态的副作用结果、重复调用身份、不完整调用或原生回放状态的交换留在原处。可复算工具的一批调用必须和所有成功结果一并入选；成功的副作用收据在携带 typed 终态（`Completed`、`Failed`、`Cancelled`、`TimedOut`）时也可入选，运行中、状态未知或缺少执行证据的结果不得入选。显式排除工具或更严的保留策略优先。

`folder_operations` 支持创建目录。审批可以改写参数，仅凭历史中的原始请求无法证明执行时只读，因此完整保留该工具的回执。内置 `monitor_read` 成功读取后会推进恢复游标，事件可能过期，已读页面按任务状态保留。

一次只选择一个连续区间。开头的约束可跳过，段内遇到保护边界即分开计算。例如只读要求后有两批可复算交换，第二批还没被主模型处理，随后有新补充。此时只能替换第一批。摘要期间收到的后续输入按原顺序留在第二批和补充之后。

相邻的两批交换都可替换、但摘要模型一次只能容纳一批时，先处理能节省空间的前一批。否则后一批的摘要会把前一批的末条回执固定为位置依据，后续无法再压缩这批交换。不同保护边界之间仍分别比较可节省的空间；净收益相同的候选优先更靠后的区间，使选段之前的历史保持原字节，尽量保留 provider 前缀缓存。

[请求回执](../../peri-agent/src/session/transcript/coverage.rs) 由最终请求的来源 ID 和实际内容版本产生，随有效模型响应一起提交。替换一条回复时，原先已经确认的段外输入回执随摘要保存。摘要本身不签发新的确认。回退和恢复重新核对版本；内容版本按已提交条目缓存，仅在内容替换或破坏性变更后失效，请求与核对路径都比较缓存值。

## 生成、发布与让出

1. [PendingCompact](../../peri-agent/src/agent/stages/compact/pending.rs) 固定会话、来源、版本、相邻边界和有效前缀。执行器仅收到选段副本与生成配置，不持有历史写入权。跳过和生成期间都不会在 transcript 预写占位行；TUI 的压缩中提示只是本地展示层状态，不进入历史。
2. [生成器](../../peri-agent/src/agent/compact_v2/generation.rs) 独立运行。摘要请求上限默认 3 次，整项工作超时 180 秒。截断时回填已得正文，无正文只允许一次缩短目标后的再生成。模型视图在启动生成前释放，正文缓存按实例、修订和 provider 能力区分。[模型视图测试](../../peri-agent/src/agent/stages/model_view_test.rs)
3. 发布前重查归属、配置、区间、边界、保护和工具配对。允许无关的尾部追加。内容改变、任务失效、回退、空摘要或加入续接提示后没有净节省，均保留原内容。已发出的请求继续持有原快照。
4. [Transcript](../../peri-agent/src/session/transcript/message_transcript.rs) 等待已有写入后提交摘要消息和替换关系。确认提交后才更新热态、释放已归档的自有正文并重建索引。结果不确定时必须重载。易失会话仍保留被排除的原文。
5. [Runtime](../../peri-agent/src/agent/stages/compact/runtime.rs) 保留受阻请求的执行身份、Loop 入口已获准的输入 ID 和已耗迭代预算。停止当前请求撤销续跑，回退和关闭使任务失效。若重算后的实际估计值严格下降，无论仍超窗还是仍高于目标水位，都可继续选择另一段历史，已经发布的摘要不会被再次选取。普通摘要结果只在可发布的执行边界处理，不单独启动推理。会话结束当前轮时尚未完成的工作可在下一次进入同一会话时发布；收尾发布后若仍高于目标水位，已启动的后续后台工作同样留待下一次进入时继续。

## 压缩中状态与可观察事件

- `PendingCompact` 成功调度新的后台摘要任务时发出 `CompactScheduled`（`peri/agent_event` 为 `compact_scheduled`）；复用已有在途任务、调度失败、取消或没有安全选段时不重发。它与提交发布阶段才发出的 `CompactStarted` 区分：Langfuse compact span 仍以发布阶段为起点，`CompactScheduled` 只驱动客户端的压缩中状态。
- 提交成功发 `MessagesCompacted`（客户端 `compact_completed`）；未提交结束（发布失败、取消、延后）发 `CompactEnded`（`compact_ended`，携带策略与 `outcome`）。普通 turn Stop 不取消后台任务；回退、历史替换（`/clear`、`/rewind`）或会话失效使任务失效并通知取消。
- TUI 在消息流/当前回合的 SystemNote 区域显示一条本地压缩中行（`app-compact-compressing`，按稳定内容标记识别，不进入 transcript）。`compact_completed` 清除该行并显示完成提示，`compact_ended`、回退、执行失败或会话重置清除该行。仅收到发布阶段 `CompactStarted`（旧端或调度事件缺失）时不注入该行，安全降级为只显示既有完成提示。
- 后台任务跨 turn 存活，其压缩中行随 turn 结束归档到已提交展示区并保持可见，直到上述终态事件到达。事件出口按 turn 订阅，不跨 turn 保留发送权：若任务在 turn 结束后失败/超时，其终态在下一次进入同一会话的 Compact 边界发布时以 `CompactEnded` 收敛；期间回退、`/clear` 或会话重置会直接清除该行。

## 存储、fork 与 rewind

SQLite 与远端 PostgreSQL 共用 [排序与引用规则](../../peri-acp-types/src/store/history.rs)。原文按原始顺序留在完整历史中，替换关系 `superseded_by` 指向同一事务追加的摘要。摘要持久化 `compact_range`，记录原区间首尾、有效前驱和此前已提交的回执。有效快照在过滤已排除行后按前驱把摘要放回选段原处。写入提交校验前驱缺失、相互成环或重复占用同一位置并拒绝；读取路径（加载、fork 发布、rewind 重建）遇同一坏元数据保留 canonical 顺序并告警，不因个别坏摘要令整段历史不可用。

独立 fork 重映射来源、前驱和回执中的消息身份。冻结继承区只携带已授权内容，不能通过摘要获取父会话其他正文；归档成员摘要与目录校验唯一在 fork 快照加载边界完成，后续 ID 重映射只做结构校验。rewind 撤销摘要时，事务同时解除失去替代依据的排除标记。热态从提交后的有效集合恢复，释放过的原文可以重新出现。

## 摘要发布后的冻结快照

历史事务确认后、发布 `MessagesCompacted` 前，宿主通过冻结快照端口尝试一次有界刷新。该端口不调用中间件 Hook。生成中、失败和撤销的任务均不刷新。只有具备宿主会话状态、执行环境和已发布快照的主会话参与，子 Agent 和 Workflow 沿用继承快照。

刷新绑定要求项目指令面（`AgentsMdMiddleware`）未关闭且不是上述冷恢复隐藏子线程；读取只接受 Unix 本地已连接的可信 builtin workspace，非 Unix、远端 Workspace 或不可用的 builtin workspace 都使整份刷新失败。项目指令经 `index`、`main`、`local` 无缓存读取并验证来源与摘要；启用的 MetaHarness 段落只按 `enabled_sections` 重读正文，技能目录重新发现。刷新当天、当前配置语言、当前 cwd 和本地探测结果用于重渲染 `system_prompt` 与环境块。内容域重建 `system_prompt`、`environment_prompt`、`claude_md`/`claude_local_md`、`skill_summary`、日期、语言、`runtime_env` 与已启用段落正文；策略域沿用 `external_instructions`、`disabled_middlewares`、`beta_flags`、`builtin_assembly_mode` 与 MetaHarness 行为开关/`enabled_sections`。确认删除或空项目文档清空对应贡献，缺失段落回落内置；读取、来源、摘要、覆盖准入、编解码任一失败均放弃整份候选，任何 `sanitize_section_overrides` 拒绝项也使整份刷新失败。

快照分三层：持久基线 `threads.frozen_context` 字节在准入时 write-once，只有已发布摘要后的刷新按原字节 CAS 替换整份 V5 快照且不改 `updated_at`；宿主热态 `SessionState.frozen` 可叠加部署运行态收紧，不落盘；attempt 级 `LiveFrozenSnapshot` 只在进程内传播当前已发布结果，不持久化，也不被已有子线程继承。候选构建、校验或 CAS 冲突保留旧持久快照并仅告警，不撤销历史，也不发布局部结果；CAS 成功后若热态目标已关闭、正在关闭或代次变化而拒绝热替换，持久新值保留、不回滚并告警。新快照在同一 attempt 的下一次请求通过 `LiveFrozenSnapshot` 生效；当前 attempt 的请求与估算读取同一份快照，不设项目指令 overlay。刷新形成新的提示词代次；内容未变时重渲染得到的 system 前缀字节不变，不会更换 provider 缓存前缀，只有内容实际变化时才可能使 provider 缓存前缀失效。压缩预估只读取静态部分。Reason 构造请求时固定一次项目指令、技能摘要等动态内容，最终预算检查与发送使用同一份内容。已有用量基线时仅计入新的增长。冷恢复和之后的 fork 取最新持久值。父会话刷新后新建的 child / workflow 取直接父线程最新已保存（本宿主 live 已发布）快照，workflow 每次 run 启动读取本宿主最新 live 已发布快照（冷恢复时读当前已保存字节）并在 run 内定格；已有子线程、运行中 Workflow、旧 fork 独立保留旧值，新 child 继承直接父线程已保存的字节并保持根归属校验；恢复时的运行态限制不写入 V5。V1–V4 可解码；成功刷新统一写出 V5，V4 只以已有 `section_overrides` 键作为兼容启用集合，不猜测新启用段落；V5 的 `enabled_sections` 保存准入时全部启用的 `SECTION_IDS`（含当时无文档的段落）。

## 旧投影与归档兼容

已提交的投影仍由 [渲染器](../../peri-agent/src/agent/compact_v2/projection.rs) 恢复。早期版本使用预览、收据、整组省略和归档目录。恢复时检查版本、来源、分组和依赖。旧硬记忆按当前权限与工具目录修正恢复提示。新摘要不会增加旧归档的授权范围。

`ReadContextArchive` 经 MCP 提供只读回查。目录引用绑定来源、锚点和内容摘要，范围引用另绑定固定尾界。当前会话可读自身归档；子会话仅读冻结 inherited 中明确授权的根与范围。父会话后来新增的正文不自动授权。

服务按目录分页或按原文字节分块，对返回的元数据和游标也计入预算。默认 2048 tokens，可请求 256–4096。附件只返回历史中保存的内容，无法回查的外部 URL 不构成省略依据。缺失、无权、摘要不符、暂时不可读时明确出错，读取不会重新执行原工具。[归档协议](../../peri-acp-types/src/context_archive.rs) · [读取测试](../../peri-agent/src/context_archive_test.rs)

恢复区可以同时记录技能、文件和决策。技能条目以 `SkillTool("名称")` 开头，支持编号、同行并列与明确的旧式激活标记。普通列表首词、正文举例和围栏内示例不会生成下一轮的重载指令。生成器按选段内可验证的激活记录补齐缺失条目。纯历史清单不能取消活跃项，具名的明确退出标记可以，后续重新激活仍有效。已经补写成标准调用的错误条目缺少来源，无法仅按拼写自动清除。[条目解析](../../peri-acp-types/src/compact_recovery_test.rs) · [连续交接](../../peri-agent/src/agent/compact_v2/summary_test.rs)

## 验证

[阶段与 SQLite 回归](../../peri-agent/src/agent/stages/compact_retry_test.rs) 覆盖生成期追加、事务成功后的热态与冷恢复、显式回退、失败、超窗重入和停止。另见 [fork 与位置校验](../../peri-acp-types/src/store/history_test.rs)、[远端事务测试](../../peri-resources/src/sessions/remote/full_remote_test.rs)。远端实测需要独立的 PostgreSQL 测试环境。

[返回 10 Agent 执行循环](10-agent-loop.md) · [设计目录](README.md)
