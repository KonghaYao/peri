# Compact 的模型视图、驻留预算与归档

> 状态：现行设计。本文定义决策与可恢复性；真实模型的任务质量和长会话实测另在验收记录中确认。

Micro 在不调用摘要模型的情况下，压缩下一次模型请求使用的历史视图。Full 根据保留范围生成摘要。历史界面仍可读取 canonical 原文；模型视图、省略收据和存储记录有独立的含义。[压缩引擎](../../peri-agent/src/agent/compact_v2/) · [消息投影](../../peri-acp-types/src/projection.rs)

### Full Compact 提交后的冻结快照

手动 `/compact`、自动 token 阈值、驻留压力与异步摘要发布切换共用同一规则：历史事务确认提交成功后、`MessagesCompacted` / `CompactCompleted` 前尝试一次刷新。触发顺序固定为历史事务提交成功 → 有界刷新（失败只告警并保留旧快照）→ 事件发布；提交后取消也等待独立于当前 attempt 取消的有界刷新。后台只生成摘要、尚未发布、Micro、Smart、No-op、跳过/延后（Skipped/Deferred）、失败和未提交取消都不产生新代次，也不刷新。刷新仅适用于有宿主 `SessionState`、执行环境与已发布字节的主会话；子 Agent / Workflow 没有宿主会话状态，保留继承的快照、不自行刷新；冷恢复隐藏子线程虽进入 `SharedSessions`，由运行时 deny 键禁止刷新。

刷新绑定要求项目指令面（`AgentsMdMiddleware`）未关闭且不是上述冷恢复隐藏子线程；读取只接受 Unix 本地已连接的可信 builtin workspace，非 Unix、远端 Workspace 或不可用的 builtin workspace 都使整份刷新失败。项目指令经 `index`、`main`、`local` 无缓存读取并验证来源与摘要；启用的 MetaHarness 段落只按 `enabled_sections` 重读正文，技能目录重新发现。刷新当天、当前配置语言、当前 cwd 和本地探测结果用于重渲染 `system_prompt` 与环境块。内容域重建 `system_prompt`、`environment_prompt`、`claude_md`/`claude_local_md`、`skill_summary`、日期、语言、`runtime_env` 与已启用段落正文；策略域沿用 `external_instructions`、`disabled_middlewares`、`beta_flags`、`builtin_assembly_mode` 与 MetaHarness 行为开关/`enabled_sections`。确认删除或空项目文档清空对应贡献，缺失段落回落内置；读取、来源、摘要、覆盖准入、编解码任一失败均放弃整份候选，任何 `sanitize_section_overrides` 拒绝项也使整份刷新失败。

快照分三层：持久基线 `threads.frozen_context` 字节在准入时 write-once，只有已提交 Full 后的刷新按原字节 CAS 替换整份 V5 快照且不改 `updated_at`；宿主热态 `SessionState.frozen` 可叠加部署运行态收紧，不落盘；attempt 级 `LiveFrozenSnapshot` 只在进程内传播当前已发布结果，不持久化，也不被已有子线程继承。候选构建、校验或 CAS 冲突保留旧持久快照并仅告警，不撤销历史，也不发布局部结果；CAS 成功后若热态目标已关闭、正在关闭或代次变化而拒绝热替换，持久新值保留、不回滚并告警。自动 Compact、异步发布与 Reason 补检提交的 Full 在同一 attempt 的下一次模型请求通过 `LiveFrozenSnapshot` 生效，手动 `/compact` 在下一个 prompt attempt 生效；当前 attempt 的请求与估算读取同一份快照，不设项目指令 overlay。刷新形成新的提示词代次，可能使 provider 缓存前缀失效；token 估算 = messages + direct 工具 + 冻结 base system + env + external，项目指令与技能摘要等逐请求贡献在刷新前后都不计入。冷恢复和之后的 fork 取最新持久值。父会话刷新后新建的 child / workflow 取直接父线程最新已保存（本宿主 live 已发布）快照，workflow 每次 run 启动读取本宿主最新 live 已发布快照（冷恢复时读当前已保存字节）并在 run 内定格；已有子线程、运行中 Workflow、旧 fork 独立保留旧值，新 child 继承直接父线程已保存的字节并保持根归属校验；恢复时的运行态限制不写入 V5。V1–V4 可解码；成功刷新统一写出 V5，V4 只以已有 `section_overrides` 键作为兼容启用集合，不猜测新启用段落；V5 的 `enabled_sections` 保存准入时全部启用的 `SECTION_IDS`（含当时无文档的段落）。

## 1. 从压力到下一次请求

默认模式下 Compact 取得压力与当前运行证据，planner 对同一冻结请求生成完整候选。只有通过协议校验、确认原文已落盘并能按授权回查，才一次提交投影、目录与关联。Reason 从已提交指令渲染请求。最终请求成功且响应持久化后，运行时才能登记哪些原文已向模型暴露。冷启动缺少这项运行证据时多保留原文，旧已提交投影仍可恢复。

## 2. Token 与驻留字节分别判定

| 情形 | 默认模式的决策 |
| --- | --- |
| 手动 force | 执行 Full。关闭自动压缩仍保留手动入口与已有投影；shadow 只报告其模拟决策。 |
| 请求低于 Micro 阈值 | 跳过。自动 token 压力按完整 context window 计算，默认 75% 允许 Micro，95% 达到 Full 条件；零窗口不做比例提交。 |
| 达到 Micro，尚未达到 Full | 候选非空且净收益达到最小收益才提交，否则延后。最小收益为窗口除以配置分母后向上取整，默认 10%。 |
| 达到 Full | Micro 的净收益同时覆盖最小收益和必要回收量时才替代 Full，其余直接 Full。净收益已扣除最终渲染的收据与目录成本。 |
| 历史驻留超过独立上限 | 在物化模型视图前可直接 Full。默认 128 MiB，0 关闭，等于上限不触发。统计 transcript 自有与继承区的 reserved bytes，不能据此推断进程 RSS。 |

45% 的尽力目标用于决定是否继续尝试整组省略。保护内容过多时允许不达标。延后不会写入压缩记录或增加失败数，若已发出开始事件，应配对结束并说明原因。Micro 成功不重置 token 追踪以制造节省数字。[收益裁决](../../peri-agent/src/agent/compact_v2/decision.rs)

Full 后留下的继承内容、系统指令与受保护结果仍占内存。若残余已主导超限，同一有效快照上只有新增可回收自有字节严格超过完整上限且出现新工作时才再次 Full。上限改变、transcript 被替换、watermark 内容变化或被 rewind 都使该快照失效。Full 后仍超限会记录分项并继续，不能宣称总进程内存受此上限约束。Reason 在 hook 后可补做一次检查，不重复运行 hook。[驻留压力回归](../../peri-agent/src/agent/stages/resident_residual_test.rs)

## 3. 允许省略什么

| 内容 | 模型视图的处理 |
| --- | --- |
| 未暴露、未结调用，权限、有效用户要求和受保护结果 | 保留原样。真实结果进入最终请求的证据才可确认交付，收据不能替代。 |
| 未知工具、Bash、错误和任务报告 | 在具备暴露与回查证据后，可生成明确标为不完整的结果预览。Bash 保留首尾与原文引用，错误保留诊断；预览不能冒充完整结论。 |
| 已确认成功且允许整组省略的交换 | 作为闭合组处理所有调用、结果及 provider 依赖。多工具批次的收据放在对应调用与结果之后，混排用户内容保留原位。 |
| 工具参数、状态、媒体与 provider 原生块 | 可见调用参数逐值保持 canonical。无证明可安全替换的状态、独立用户媒体及未知原生块继续保留。可回查媒体来自已存历史字节。 |

默认 `ContextRetention` 为 `PreviewOnly`。归档读取的预览沿用原引用，避免生成递归引用。规划器保护最近完成的步骤、限制历史收据预算，超过预算时保留可分页入口。新投影必须保持 provider 调用与结果配对；发现无效变换应拒绝。

## 4. 归档如何存储

每个组的锚点保存来源、目录、成员身份、内容大小与摘要、依赖及事实收据，其他成员只引用该组。范围根保存首末锚点和固定尾界；收据预算随投影持久保存，冷渲染可产生一致结果。收据不能插在同批仍可见的调用与结果之间。提交失败时模型继续使用上次已发布视图。

## 5. 模型视图的内存生命周期

Compact 检查与下一次 Reason 在 transcript 实例、revision 和 provider 能力相同时可复用同一模型视图。正文变更或能力变化需要重建。准备 Full 的摘要请求前释放缓存的完整视图，以免同时驻留两份大正文；失败和取消也要释放本轮视图。[模型视图测试](../../peri-agent/src/agent/stages/model_view_test.rs)

## 6. ReadContextArchive

`ReadContextArchive` 经 MCP 提供只读回查。目录引用绑定来源、锚点和内容摘要，范围引用另绑定固定尾界。当前会话可读自身归档；子会话仅读冻结 inherited 中明确授权的根与范围。父会话后来新增的正文不自动授权。

服务按目录分页或按原文字节分块，对返回的元数据和游标也计入预算。默认 2048 tokens，可请求 256–4096。附件只返回历史中保存的内容，无法回查的外部 URL 不构成省略依据。缺失、无权、摘要不符、暂时不可读时明确出错，读取不会重新执行原工具。[归档协议](../../peri-acp-types/src/context_archive.rs) · [读取测试](../../peri-agent/src/context_archive_test.rs)

## 7. Full、继承、fork 与 rewind

Full 将旧投影与新摘要的替代关系及有效归档根一起提交。继承区只读；独立 fork 按冻结范围与固定尾界补齐成员并校验摘要，重映射消息、目录和依赖。仅供回查的副本保留 excluded / recovery_only，不能随后被 rewind 激活为可执行历史。目标会话获得自己的回查入口；原参数中已有的旧字面引用不被重写。rewind 移除必要成员或锚点时撤销受影响的省略组并使旧游标失效。[归档生命周期测试](../../peri-agent/src/agent/compact_v2/archive_lifecycle_test.rs)

Full 的软摘要描述待做决定、负责人、依赖与验收依据；硬记忆记录采样时的会话范围、任务 revision、活跃任务及目标。恢复后的首个 Reason 在工具目录固定后，按现有绑定重新生成可调用入口。已知活跃的子任务保留原负责人，核验或重派依赖其真实回执。旧观察缺结构化来源或超过版本时标出边界。外部系统句柄、授权、待重载的技能和最终可见工具须分别核对，历史摘要不授予执行权。[首个请求回归](../../peri-agent/src/agent/stages/recovery_request_test.rs)

恢复区可以同时记录技能、文件和决策。技能条目以 `SkillTool("名称")` 开头，支持编号、同行并列与明确的旧式激活标记。普通列表首词、正文举例和围栏内示例不会生成下一轮的重载指令。缺失的活跃项由 Full 补全。纯历史清单不能取消活跃项，具名的明确退出标记可以，后续重新激活仍有效。已经补写成标准调用的错误条目缺少来源，无法仅按拼写自动清除。[条目解析](../../peri-acp-types/src/compact_recovery_test.rs) · [连续交接](../../peri-agent/src/agent/compact_v2/summary_test.rs)

## 8. 实验性异步压缩

仅由 beta flag `async-compact-v1` 开启（`config.betas["async-compact-v1"]=true`，见 [Beta 开关](05-beta-flags.md)），默认关闭；不再存在独立的环境变量或 settings 配置项。开启后新会话的自动压缩跳过 Micro 和 Smart 的证据读取、候选规划、收益计算与提交。已提交的历史投影仍可读取。自动压缩总开关、shadow、手动 Full 和独立的驻留上限仍生效。

| 异步模式的压力 | 行为 |
| --- | --- |
| 低于异步软阈值（固定 60%，独立于默认 75% 的 `micro_compact_threshold`） | 不启动新任务，仍检查在途结果。 |
| 达到软阈值（60%）且低于 `auto_compact_threshold`（默认 95%） | 直接尝试启动一个后台摘要，前台继续推理。存储不支持原位提交、模型不可用、存在暂存消息、受保护结果、未配对工具调用或原生 provider 状态时保留历史。 |
| 达到硬阈值 | 优先复用有效的在途摘要。没有可用任务或后台生成失败时，同步 Full 兜底。硬阈值优先，零窗口不按比例触发。 |

当前仅本地 SQLite 支持原位提交。每个 turn 同时最多一个后台任务。后台失败不消耗前台 Full 的失败额度，本 turn 停止新预留。取消以及提交结果不确定时禁止重试。摘要未覆盖的新工作不会消耗同一工作单元的 Full 恢复次数。

1. 在已提交前缀末端分配摘要 ID，原子追加空 Human 消息并标记 `excluded` 和 `recovery_only`。占位不算 Full 成功。模型继续使用原历史，后续消息正常追加。后台任务只持有前缀快照和生成所需的模型与配置。
2. 每次 Compact 在压力样本去重前检查任务。达到 Full 阈值时等待已有任务，其他时候只消费已完成的结果。摘要生成上限为 180 秒。正常 turn 结束不取消任务；后续 turn 的 Compact 若仍匹配预约时的活跃前缀，会恢复内存占位并发布。显式取消、会话关闭（含冷重载）、回退、前缀修改、模型或配置变化会使结果失效。
3. 会话在提交前检查回放边界，按当前运行时状态生成恢复提示。SQLite 在同一事务内按会话、ID、空正文和占位标记原位写入摘要，排除快照历史并更新归档关系。新消息保留原顺序。提交确认后复用 Full 的冻结快照刷新和预算重置，下一次 Reason 读取新视图。
4. 显式取消、会话关闭或生成失败后，未激活占位仍计入原始历史行数，活跃视图和回退恢复均跳过它。若持久化结果不确定，必须重载会话。关闭 `async-compact-v1` 后创建的新会话停止新任务，已提交摘要按普通 Full 读取。

## 可验证的结果

同一组历史应同时验证 canonical 原文、最终 provider 请求与冷启动后的可回查字节。[请求配对测试](../../peri-agent/tests/micro_compact_wire_test.rs) 能检查协议与收据位置；真实 provider 的 token 成本和持续运行内存要独立测量。预算、含混的外部依赖、不可回查媒体或受保护输入都可能限制可回收量。

[返回 10 Agent 执行循环](10-agent-loop.md) · [设计目录](README.md)
