# Peri 的循环和压缩

2026-12-20 核对 [Peri e3ad0c1](https://github.com/KonghaYao/peri/commit/e3ad0c1869553b64342917103bb35f4c76087ee1) 的[设计](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/docs/design/18-context-compaction.md#L13-L79)与实现。对比实验取 [CompactConfig 默认值](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-acp-types/src/compact.rs#L656-L682)，另列仅开启 `PERI_ASYNC_COMPACT=1` 的分支。

## 哪一步检查预算

[Receive](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/react_loop.rs#L411-L430) 接收输入。上一批有工具调用时，即使队列为空也要让模型读取工具结果。没有唤醒输入、预算延后项、上轮工具调用和就绪后台结果时才进入空闲或退出检查。[语义迭代计数](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/react_loop.rs#L656-L676)跳过单纯的 Receive、等待和已推迟的输入重试。常规迭代执行 [Compact → Reason → Act](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/react_loop.rs#L747-L836)，随后[回到 Receive](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/react_loop.rs#L859-L899)。一次用户请求可以包含多次推理，单次推理可以发起一批工具调用。

[Reason 发出请求前](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/reason.rs#L68-L123)还能补检一次。准备阶段估计输入增长且达到 Full 门槛，或历史修订变化且驻留门控触发时，复用 Compact 核心，跳过重复的 hooks。[常规检查](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/compact/compact_stage.rs#L64-L178)先看自动开关和驻留压力，再计算 token 压力，轮询后台任务，最后才跳过已消费的压力样本。

## 默认同步模式

令 `W` 为完整窗口，`A` 为[压力计数](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/token.rs#L106-L146)。无有效 usage 时取[当前请求估计](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/context_pressure.rs#L6-L33)，否则取最近有效输入 usage 加上「视图累计正增长」和「已提交工具输出估计」两者的较大值。Micro 的估算缩减无法直接冲抵此前的 usage。以下用 `∸` 表示减到零为止。

- [最低净收益](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/compact_v2/decision.rs#L11-L20)为 `M = ⌈W / max(1, N)⌉`，[默认分母](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-acp-types/src/compact.rs#L41-L42)为 10。
- [目标上限与必要回收量](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/compact_v2/planner/compact_planner.rs#L28-L46)为 `T = W ∸ (输出预留 + 工具增长预测 + 安全余量)`、`R = max(A ∸ T, ⌊2W/100⌋)`。[自动阶段](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/compact/compact_stage.rs#L107-L131)将预测设为 0、安全余量设为 5,000。
- [规划器](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/compact_v2/planner/planning.rs#L173-L212)尽量将视图降到 `min(⌊45W/100⌋, T)`。[最终重渲染](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/compact_v2/planner/planning.rs#L790-L821)后取 `G = 压缩前估计 ∸ 压缩后估计`。这个尽力目标与收益门槛各自独立。

下表对照[同步裁决](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/compact_v2/decision.rs#L39-L83)与[异步调度](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/compact_v2/compact_engine.rs#L104-L127)。假定自动压缩开启、无驻留超限、无在途任务、压力样本可用，且采用[默认阈值](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-acp-types/src/compact.rs#L469-L474)。

| 压力 | 同步 | 实验异步 |
| --- | --- | --- |
| `W = 0` 或 `A/W < 75%` | 跳过比例触发 | 不启动 |
| `75% ≤ A/W < 95%` | 有合法候选且 `G ≥ M` 时提交 Micro，否则延后 | 尝试后台 Full，前台继续 |
| `A/W ≥ 95%` | 有合法候选且 `G ≥ max(M,R)` 时仍用 Micro，否则直接 Full | 前台 Full |

Micro 提交投影及关联的归档信息，无摘要模型调用。选中 Full 时跳过本次 Micro 提交。可选的[缓存门控与 shadow](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/compact_v2/compact_engine.rs#L369-L448)会影响同步分支，缓存命中率大于 70%、剩余空间大于 20% 且未到 Full 门槛时可提前跳过，shadow 只报告。手动强制和[驻留 Full](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/compact_v2/compact_engine.rs#L287-L326)单独判定。驻留统计取[自有区加继承区的预留容量](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/compact_v2/planner/compact_planner.rs#L49-L85)，默认上限 128 MiB，零值关闭。需严格超限并有新工作，[上次 Full 后仍超限且快照有效时](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/compact_progress.rs#L98-L162)还要求自有区可回收容量增长超过整个上限。

## Full 调用与异步提交

[快照](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/compact_v2/full/full_compact.rs#L161-L266)从已提交视图移除受保护结果与旧硬记忆，归档范围仅含自有区中当前有效、非 System、未受保护的消息。摘要输入和归档范围可能不同。只有可替换历史且视图包含非 System 消息时才需要生成，不能按 Full 事件数推算模型调用数。

[摘要预算](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/compact_v2/full/full_compact.rs#L526-L586)以 `max(1, ⌊min(配置目标, 已解析输出上限)/2⌋)` 为首轮提示目标，缺少已解析上限时只用配置目标计算。它不覆盖模型输出上限。[默认配置](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-acp-types/src/compact.rs#L482-L504)目标为 16,000，单次 Full 最多 3 次逻辑生成，包含首轮、空白重生成与续写。[恢复循环](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/compact_v2/full/full_compact.rs#L629-L752)每次都带上冻结前缀。前缀长度为 `P`、进行 `k` 次生成时，前缀贡献 `k × P` 的累计输入，还要另计各轮提示和已生成片段。同一工作单元连续两次 Full 后若[后续请求的有效 usage](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/compact_progress.rs#L274-L317)仍达硬阈值，则报告预算未恢复。

1. 异步模式绕过 Micro。[启动检查](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/compact/pending.rs#L138-L219)要求有可用模型、可压缩历史、原位写入能力、闭合工具交换，且无原生 provider 状态、暂存消息和受保护结果。当前仅本地 SQLite 支持。每个 turn 同时至多一个任务，预留隐藏空行后后台生成，超时 180 秒。
2. [轮询](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/compact/pending.rs#L82-L135)在低于软阈值时也可消费已完成的任务。只有达到硬阈值才等未完成任务。驻留门控触发或前缀、模型、能力、配置变化会丢弃任务。[硬阈值下](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/compact/compact_stage.rs#L345-L391)等待结果失败且未取消时可回退同步 Full，原位发布失败不能这样重试。
3. [原位发布](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/compact_v2/full/full_compact.rs#L372-L433)由前台验证回放边界并采样硬记忆。[SQLite 事务](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-resources/src/sessions/sqlite_store/session_data/compact_slot.rs#L40-L73)按会话、ID、空正文和占位标记填入摘要。有效顺序为保留前缀、摘要、后台期间追加的尾部、可选硬记忆。未激活的空行在历史中仍占一行。[退出 turn](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/compact/pending.rs#L46-L59) 会取消在途任务。

成功发布后本次裁决结束，[重置 token 追踪并执行 Full 后置处理](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/compact/compact_stage.rs#L552-L569)。[必要的 Full 失败](https://github.com/KonghaYao/peri/blob/e3ad0c1869553b64342917103bb35f4c76087ee1/peri-agent/src/agent/stages/compact/compact_stage.rs#L614-L624)会阻止本步继续 Reason。后台工作可能节省前台等待，未采用的生成仍有成本。

## 与 Lean 的关系

[Policy.lean](../Peri/Comparison/Policy.lean) 的 `periAction` 对应上表，使用自然数交叉相乘近似实现中的浮点比较，把合格的净收益作为输入。比较只计成功的一次摘要生成，假定没有受保护结果、硬记忆与继承正文，忽略压力样本去重、准备补检、驻留与恢复。示例的预留总量和摘要长度是实验参数。

[Thresholds.lean](../Peri/Comparison/Thresholds.lean) 的 `peri_edges` 取窗口 128,000、总预留 16,000、净收益 12,800。在 121,600 处，必要回收量 9,600，默认模式可用 Micro，异步模式若无在途任务则 Full。在 124,801 处，必要回收量 12,801，默认模式也要 Full。

[Context.lean](../Peri/Harness/Context.lean) 与 [AsyncCompact.lean](../Peri/Harness/AsyncCompact.lean) 分别验证已准入的历史变更与单次异步提交顺序。证明范围见[证明范围](../Proofs.md)。
