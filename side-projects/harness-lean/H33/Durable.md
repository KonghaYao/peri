# H33 · H07.5 恢复复核

基于 `8dc93c5`。[H07.5](../H07/Durable/report.md) 的八项结论按同一个观测点复核。**发现一处冷恢复中间表示差异。原条件下，子任务选出的回复仍相同。** 另有一项旧准入公式只能用于其原有检查阶段。以下证据取自本次源码、模型和片段差分。发行版进程实验在[总表](report.md)单列，不能替代本提交的端到端验证。

| 子题及原模型 | 与本次 Rust 对照 | 证据和边界 |
|---|---|---|
| .1 [Admission](../H07/Durable/Admission.lean) | [工作意图复核](../../../peri-acp/src/host/recovery/coordinator/host_session_recovery.rs#L101-L107)将终态统一投影为 idle。旧 `first_prepare_iff` 未单列[本机准备锁和锁内重读](../../../peri-acp/src/host/recovery/coordinator/admission.rs#L62-L95) | 3 种意图 × 4 种运行状态，12/12 一致。若外层读到 working、等待期间已经收尾，锁内重读 idle 就跳过。套用旧公式必须把锁和最新复核通过计入前提 |
| .2 [Host](../H07/Durable/Host.lean) 与 [Remote](../H07/Durable/Remote.lean) | 本机[文件锁](../../../peri-acp/src/host/dispatch_lock.rs#L23-L34)及[派发复核](../../../peri-acp/src/host/prompt_dispatch.rs#L198-L224)独立于准备。远端走[归属及绑定检查](../../../peri-resources/src/sessions/resources/admission.rs#L12-L52) | 读码。Host 将最新资格当输入。Remote 只在已知且固定的机器归属下排除异机。片段差分不验证操作系统锁或双机接管 |
| .3 [Work](../H07/Durable/Work.lean) | [SQLite 被动提升和收尾](../../../peri-resources/src/sessions/sqlite_store/session_data/mq.rs#L143-L205)在本模型中固定 active 线程，收尾先判断无待处理工作 | 对 active 线程固定分支输入，用 [Stop.step](../H07/Durable/Stop.lean) 对照两条 SQL，6/6 一致。收尾的 UPDATE 本身只检查 working。未验证内存责任跨崩溃保留 |
| .4 [Stop](../H07/Durable/Stop.lean) | [条件写](../../../peri-resources/src/sessions/canonical.rs#L488-L490)拒绝 stopped，主动写另走[令牌校验](../../../peri-acp/src/host/work_state.rs#L19-L46)与 [Stop 同一把进程内锁](../../../peri-acp/src/host/notify.rs#L285-L293) | 自动写的命中位与终值 3/3 一致。限定同一 active 线程、Stop 已提交且无新授权。未证明已发出的请求可撤销 |
| .5 [Effects](../H07/Durable/Effects.lean) | [MCP 发送与回执等待](../../../peri-middlewares/src/mcp/tool_request.rs#L213-L247)在[本地交换提交](../../../peri-agent/src/agent/stages/tool_dispatch/tool_dispatcher.rs#L219-L253)之前 | 读码。模型中的远端提交是隐藏事件。无回执不能推出未生效，服务内部不在复核范围 |
| .6 [Routing](../H07/Durable/Routing.lean)、[Family](../H07/Durable/Family.lean)、[FamilyResult](../H07/Durable/FamilyResult.lean)、[FamilyRepair](../H07/Durable/FamilyRepair.lean)、[FamilyRetry](../H07/Durable/FamilyRetry.lean)、[FamilyWake](../H07/Durable/FamilyWake.lean) | 见下文。另读[收件人校验](../../../peri-acp/src/host/recovery/coordinator/host_session_recovery.rs#L193-L214)、[等待](../../../peri-acp/src/host/recovery/runtime_binding.rs#L25-L65)、[结算和唤醒](../../../peri-acp/src/host/recovery/parent_notice.rs#L136-L203) | 正文选择 512/512 一致。同 ID 首次落库与换 ID 的边界保留。[SQLite](../../../peri-resources/src/sessions/sqlite_store/session_data/mq.rs#L630-L682) 对未命中行的终态重放可成功，[远端](../../../peri-resources/src/sessions/remote/session_mq.rs#L353-L370)可报冲突。片段只测正文，未执行跨重启结算 |
| .7 [Work](../H07/Durable/Work.lean) | [提醒查询](../../../peri-acp/src/host/recovery/reminder.rs#L139-L178)识别待发 entry，[复用](../../../peri-acp/src/host/recovery/coordinator/admission.rs#L147-L165)与[请求开始](../../../peri-agent/src/agent/stages/reason.rs#L239-L258)是不同事件 | 读码。纯恢复、串行协调器下的上界仅计每段首请求，不计一次执行内的所有调用 |
| .8 [Context](../H07/Durable/Context.lean) | [恢复时按继承 ID 分区再加载标记](../../../peri-agent/src/session/exec/executor_helpers/v2_execute.rs#L536-L564)，[子会话可删尾项](../../../peri-agent/src/session/subagent/factory/resume.rs#L211-L224) | 读码。`coldInput` 已保留整段继承区，和下文 .6 的差异定位一致。跨读取版本相同、标记隔离仍为前提 |

## 冷恢复跳过了哪些旧 AI 消息

[冷装配](../../../peri-acp/src/host/requests/session_restore/session_restore_dispatch.rs#L41-L50)走立即加载。[入口](../../../peri-acp/src/dispatch/session_load.rs#L47-L59)拼接完整继承区与有效自有区。[调用前](../../../peri-acp/src/host/prompt/prompt_turn.rs#L469-L473)直接从这份载荷取旧 ID。[执行后](../../../peri-agent/src/session/exec/executor_helpers/v2_execute.rs#L759-L775)才导出按标记过滤的有效集合。两者之间存在一次投影变化。

令 $P$ 为调用前的 AI 消息，$A$ 表示未排除，$I$ 表示继承。原 `seen` 取 $S=ID(P∩A)$，[Rust 捕获](../../../peri-agent/src/session/subagent/util.rs#L45-L78)取 $R=ID(P∩(I∪A))$。故 $R$ 只可能额外包含被排除的继承 ID。给定被排除的继承 AI 1、被排除的自有 AI 2、有效的自有 AI 3，原模型给出 $\{3\}$，Rust 给出 $\{1,3\}$。另一组让 1 保持有效，二者相同。

**证明。** 若旧排除 ID 在执行后的有效消息中不复活，则每个候选 ID 属于 $R$ 当且仅当属于 $S$。两边以相同顺序检查相同候选，最后一条新 AI 正文必然相同。结合旧 `Stable` 条件下的暖冷等价定理得到暖路径也选中同一条。[新证明](Durable.lean)的 `captured_extra` 与 `nonempty` 给出实际有差异和能选出正文的见证，`selection_preserved` 和 `also_warm` 适用于任意消息列表。`output_preserved` 对任意共同的结束和编码检查证明正文输出保持不变。若人为重新放出已排除祖先 1，`revived_ancestor` 证明原选择器会选旧文，修订选择器跳过它。此例违反冻结和不复活前提，未确认为真实会话可达。

## 复验

在研究工程根执行 `lake build H07`，再执行 `python3 -B scripts/h33_durable.py`。[脚本](../scripts/h33_durable.py)原样抽取上面的 Rust 拼接、AI 选择、[结束判定](../../../peri-acp/src/host/prompt/prompt_outcome.rs#L34-L49)、终态及意图函数，校验片段摘要。适配器提供已解码的消息、前后快照及结束标志，固定编码可通过。仅用已知空白和文本，Lean 接收去除首尾空白后的值。可含被排除继承消息的输入形状另见[既有夹具](../../../peri-agent/src/session/exec/compact_pipeline_test.rs#L82-L106)，本次未执行该测试。SQL 使用提取的 SQLite 线程表及简化工作区依赖，分别固定一笔自动准入、要求处理的被动输入、无待处理行的收尾。没有执行整套 ACP、历史加载、通知编码或远端事务。

- 2 份前快照，旧 ID 集 1/2 相同，新投影 2/2 相同。8 份满足前提的前后快照组合分别枚举 64 种结束标志，含未绑定、失败及持久化不一致等人工组合。512 项全部相同，另核对非空草稿与中文结果。
- 对违反前提的祖先复活快照另跑 64 种标志。仅结束条件全部通过时选文分歧，另 63 项均无正文。修订投影合计 576/576 与 Rust 片段一致，包含这 64 项。标志组合不代表发生率。
- 反转旧 ID 排除、错误状态、终态检查，另让 SQL 开放 stopped。四项变异均编译或执行成功，并在指定见证上被检出。脚本要求原差异也精确复现，返回成功表示符合以上预期。
