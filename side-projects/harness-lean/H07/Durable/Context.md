# H07.5.8　已提交且仍有效的上下文，恢复后保持什么

**结论。** 对同一份已提交快照，恢复到主执行器的有效历史时，继承区和自有区分别保留每条有效消息的顺序、ID、解码后的完整载荷与标记。任意有限次冷读和复用有效载荷都成立。若期间仅追加和修改标记，开始与结束时都有效的旧消息仍按原顺序出现，正文相同，标记取结束时的值。

保证止于恢复出的有效历史。子会话续跑可以删去最后一条带工具调用的 AI 消息。面向模型的请求还会过滤提醒、应用投影、补全或重排工具结果。若把“一致”扩展成这些阶段仍逐条等于有效历史，下面给出反例。

## 1　同一条历史的三个观测点

| 观测点 | 例子中依次出现的内容 |
|---|---|
| 已提交快照 | 继承消息 A，自有旧消息 X、仅诊断提醒 R、工具结果 Y。X 已排除，Y 带截断指令 |
| 有效历史 | 继承区 [A]，自有区 [R, Y]。Y 保留原载荷和截断指令 |
| 模型受众过滤后 | [A, Y]。这一步尚未执行指令、检查配对或构建完整请求 |

该例只展示恢复与过滤，不能据此推断孤立的工具结果一定能送入模型。例中 R 留在有效历史，说明读取历史和决定受众是两个步骤。

## 2　定义与前提

以一份已成功解码的快照 $S=(A,O,F_A,F_O)$ 为单位。$A$ 是已解析的继承序列，$O$ 是按历史插入序排列的自有序列。条目 $e$ 包含稳定身份 $k(e)$、消息种类与完整载荷。两个函数分别把 ID 映射到该区的标记，缺省值为未排除、未截断、无投影。记 $E_F(e)$ 为标记中的 excluded 位。定义保序筛选及标注

$$
L_F(X)=[e\mid e\in X,\ \neg E_F(e)],\qquad
C_F(X)=[(e,F(k(e)))\mid e\in L_F(X)].
$$

方括号沿输入位置遍历，保留重复次数。要恢复的规范值是有分区的二元组

$$
C(S)=\bigl(C_{F_A}(A),C_{F_O}(O)\bigr).
$$

令 $B=L_{F_O}(O)$。假定对每个 $e\in B$，$k(e)$ 不属于继承区的 ID，且 $F_A(k(e))$ 为缺省值。第二项防止遗留的继承标记污染自有消息。无需假设一个分区内的所有 ID 都不同才能证明序列等式，但同 ID 必须共用同一份标记。这里没有证明索引表能区分重复 ID。

还假设读取成功，载荷与 ID 一致，继承数据、正文和标记对应同一逻辑版本，装配从空的消息和标记容器开始。解码后的对象是模型输入，投影指令和载荷在证明中作为不透明值保存。解码保真、并发隔离及实际调用方是否始终满足这些假设，由实现和实验另行验证。

## 3　恢复证明

**分区。** 冷读给出平铺序列 $A\mathbin{+\!+}B$。执行器单独取得 $A$，再删去平铺序列中 ID 属于 $A$ 的条目以找回自有区。更一般地，对任意元素都来自 $A$ 的前段 $P$，有

$$
[e\mid e\in P\mathbin{+\!+}B,\ k(e)\notin k(A)]=B.
$$

筛选对拼接分配。前段全被剔除，自有段由 ID 分离条件全部保留。两段内部均无排序操作。

**标记。** 先加载继承标记，再用自有区内仍有效的非默认标记覆盖。对继承 ID，没有自有条目可以覆盖它。对自有有效 ID，非默认标记会被写回，默认标记虽不写回，原继承映射在该 ID 处恰好是默认值。故装配后的每个相关 ID 有正确标记。再按 excluded 过滤继承区得到 $C_{F_A}(A)$。自有区已经筛选，再筛一次不改变 $B$。由此得到 $C(S)$，包括两区顺序及所有保留的标记。

**任意重开。** 第一次冷读成立。假定上一次结果为 $C(S)$。再次冷读沿用上述证明。若复用上次的有效载荷，输入变为 $L_{F_A}(A)\mathbin{+\!+}B$，其前段仍满足分区引理。两种操作都得到 $C(S)$，对任意有限操作序列归纳即得。

**跨越提交。** 允许每步向自有历史末尾追加有限序列并更新自有标记，继承区固定。令 $T$ 为若干步后的快照，初末分别满足上述条件。归纳得到 $O_T=O_S\mathbin{+\!+}D$。令 $U=L_{F_{O,T}}(L_{F_{O,S}}(O_S))$。$U$ 显然是起点有效自有序列的保序子序列。又因筛选保持子序列关系，对 $L_{F_{O,S}}(O_S)$ 和 $O_T$ 同施终点筛选，得到 $U$ 也是终点有效自有序列的保序子序列。筛选只删位置，不改载荷。两端分别应用重开定理即可。期间可有排除、重新启用及摘要追加。原位填充摘要槽、回退或物理删除超出这一跨提交定理，各自的新快照仍可单独应用恢复定理。

## 4　四种更强说法及其反例

| 更强说法 | 可核对的反例 | 证明覆盖范围 |
|---|---|---|
| 子会话续跑也总保留全部有效自有历史 | 末尾为带工具调用的 AI 消息，续跑装配前弹出最后一项 | 单独这一步保持序列当且仅当末项没有工具调用。若弹出，长度严格减少 |
| 所有有效历史都通过模型受众过滤 | 唯一条目是一条仅诊断提醒，过滤后为空 | 此过滤保持序列当且仅当每项都获准向模型投递 |
| 分区不需要 ID 约束 | 继承消息和自有消息均为 ID 1，正文不同，按继承 ID 去除时误删自有消息 | 针对执行器的分区算法。另有路径直接拒绝重叠 |
| 可以混用不同版本的正文与标记 | 旧正文含 X，新版本已排除 X。新有效标记不返回 X，缺省值使旧正文再次可见 | 展示缺少版本一致性时的模型行为，未确认生产调度能造成该组合 |

前两项是对具体处理步骤的证明。四个见证均为抽象输入，未从真实用户操作重放到该位置。投影层还可能重排已错位的真实结果，或为缺少结果的普通调用补入“执行情况未知”的占位消息。带供应商回放状态而结果不全时会报错。占位消息不能证明工具执行成功、失败或从未执行。

## 5　Rust 对应与实证缺口

| 环节 | 可复核源码与限制 |
|---|---|
| 冷读与顺序 | SQLite [同一只读事务](../../../../peri-resources/src/sessions/sqlite_store/session_data/port.rs#L155-L202)、[自有载荷及 ID 校验](../../../../peri-resources/src/sessions/sqlite_store/context.rs#L135-L169)、[有效标记](../../../../peri-resources/src/sessions/sqlite_store/compaction.rs#L179-L193)。远端 [成对读取](../../../../peri-resources/src/sessions/remote/session_read.rs#L73-L94) 和 [按 rowid 取有效行](../../../../peri-resources/src/sessions/remote/session_sql/reads.rs#L136-L140) |
| 继承与复用 | [已存继承快照优先，缺失时解析祖先链](../../../../peri-resources/src/sessions/sqlite_store/context.rs#L226-L283)。[ACP 平铺载荷](../../../../peri-acp/src/dispatch/session_load.rs#L36-L59) 后，执行器会[另读继承和标记](../../../../peri-agent/src/session/exec/executor_helpers/v2_execute.rs#L184-L194)，再[按继承 ID 分区并加载标记](../../../../peri-agent/src/session/exec/executor_helpers/v2_execute.rs#L536-L564)。单次存储读取一致，仍需验证跨调用版本一致 |
| 有效历史 | [顺序装入消息和提醒](../../../../peri-agent/src/session/transcript/message_transcript.rs#L195-L230)、[仅载入非默认标记](../../../../peri-agent/src/session/transcript/message_transcript.rs#L599-L613)、[有效载荷导出](../../../../peri-agent/src/session/transcript/message_transcript.rs#L256-L274)。[命令恢复路径](../../../../peri-agent/src/session/exec/executor_helpers/intercept.rs#L424-L458) 拒绝分区重叠 |
| Compact | [Full 提交后释放部分自有条目](../../../../peri-agent/src/session/transcript/message_transcript.rs#L756-L803)，热容器可保留被排除的 System 条目。观测的是有效载荷。[原位更新槽位](../../../../peri-resources/src/sessions/sqlite_store/session_data/compact_slot.rs#L45-L72) 可能改变同 ID 下的正文 |
| 模型请求 | [受众过滤](../../../../peri-agent/src/session/transcript/message_transcript.rs#L311-L322)、[提醒编码](../../../../peri-agent/src/session/transcript/entry.rs#L49-L112)、[无效投影拒绝与工具配对](../../../../peri-agent/src/agent/compact_v2/projection/projection_plan.rs#L391-L412)、[工具重排与占位](../../../../peri-agent/src/messages/tool_pairing.rs#L193-L274)。[受保护结果](../../../../peri-agent/src/agent/compact_v2/projection/projection_plan.rs#L351-L388) 还可能移至末尾 |
| 续跑与冻结配置 | [子会话检查 ID、弹出尾项并重建身份](../../../../peri-agent/src/session/subagent/factory/resume.rs#L177-L277)。已绑定会话[缺少冻结快照时拒绝恢复](../../../../peri-acp/src/host/requests/session_restore/session_restore_dispatch.rs#L74-L95)，[复用持久字节并可收窄子会话能力](../../../../peri-acp/src/host/prepared_session_inputs.rs#L219-L258)。上下文等式未涵盖工具目录、权限、冻结字节或完整提示词 |

[进程实验](Experiments.md)核对了三次恢复的有效历史前缀、原始输入和已提交工具回执。两组无效收件地址的历史出现失败诊断，但在模型输入中未看到该诊断的特征文字。它们没有覆盖全部标记、投影和装配路径。

实证应对同一会话记录提交版本、两次读取的版本、继承边界、按序 ID 与载荷摘要、标记及恢复结果，并把请求渲染和子会话尾项处理另列。优先重放 Full 提交与重新装配交错、继承快照缺失、投影损坏及尾部工具调用。若在同版本且满足分区条件时，任一保留项的分区、顺序、正文或标记改变，就需要修正模型与实现的对应。若仅模型请求变化，应先定位受众过滤、工具修复及配置差异。

## 6　证明定位与复验

形式化文件为 [Context.lean](Context.lean)。在 `side-projects/harness-lean` 运行 `lake build H07.Durable.Context`。

| 结论 | 定理 |
|---|---|
| 分区、标记与装配 | `own_partition`、`inherited_flags`、`own_flags`、`region_congr`、`assembled` |
| 有效序列和任意重开 | `payload_order`、`cold_exact`、`reuse_exact`、`reopen_exact` |
| 追加和标记更新 | `own_grows`、`own_payloads`、`still_effective` |
| 精确条件与反例 | `child_exact_iff`、`audience_exact_iff`、`child_not_unconditional`、`audience_not_unconditional`、`overlap_loss`、`mixed_read_loss` |
| 具体实例 | `simple_separated`、`compact_example` |
