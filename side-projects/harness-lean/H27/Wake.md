# H27.1、.3、.5、.6　唤醒、失败水位与重复调度

[证明源码](Wake.lean) · [课题报告](report.md)

**在单会话、固定代际、允许自动续跑且服务公平的模型里，持续合格的新工作最终获得一次调度机会。** 重复通知不能凭空增加尝试。结论止于激活，实际 Receive、模型成功、外部副作用与调用费用需另证。

| 编号 | 模型结果 | 可反驳边界 |
| --- | --- | --- |
| H27.1 | 入队与收尾两种顺序得到相同空闲状态。任意有限时刻的工作最终被一次开始快照覆盖。 | 去掉收尾复核可永久搁置。没有公平调度时，提示一直在也可能没有执行。 |
| H27.3 | 普通失败记录开始快照的最大值，保持旧栅栏，允许严格更新的合格工作。 | 改取结束快照会屏蔽中途入队。按提交时间晚到不能推出排序键更大。 |
| H27.5 | 无新工作且无积压的任意区间内，开始次数不变。 | 未证明监听查询数、退避唤醒数或 CPU 开销有界。 |
| H27.6 | 任意长的同一批次中至多新开始一次，执行中不重入。 | 未对待锁任务数、通道容量或中断后的重试作上界。 |

## 模型与实现的对应

对一个持续合格的来源独立建模。用 $L$ 表示已到达的新工作数，$A$ 表示最近一次开始时已见的最大序号，$C$ 表示开始次数，$B$ 表示在飞，$H$ 表示需要复核。初始全为零。整数序号只编码递增的合格事实，省略不影响选择的排序间隙。每个来源有自己的顺序，MQ 与 Ready 代数不能混用。

| 事件 | 状态变化 | Rust 对照 |
| --- | --- | --- |
| arrive / notify | 新工作令 $L$ 加一。两类通知都令 $H=\neg B$。 | `peri-acp/src/host/activation.rs` 的监听器查询持久事实。`host/continuation.rs` 的 `take_continuation_for_request` 在飞时不另起执行，MQ 可保留 pending 位，Ready 依赖收尾复查。 |
| poll | 仅 $\neg B\land H\land A<L$ 时令 $A=L$、$C=C+1$、$B=1$。无论是否启动均清提示。 | `host/prompt_dispatch.rs` 持 prompt lock 后调用 `continuation_dispatchable`，检查代际与对应来源的合格事实。 |
| finish | 若在飞，清 $B$，令 $H=[A<L]$。空闲时无效。 | `host/prompt_dispatch.rs` 清在飞标记后调用 `pending_request`。有工作则重发，请求查询失败则 `request_recheck`。 |
| wait | 保持状态。 | 调度等待、暂时失败后仍承担复核责任。 |

$H$ 是复核责任的抽象，不能读取为真实 pending 位或通道长度。在飞时即使丢掉所有提示，收尾仍从事实重新计算。模型把清在飞与复查合成一步，二者之间入队的情形要求能按复查前或复查后解释。把选择与开始也合成一步，要求同一 prompt lock 下的实际分段操作符合该抽象。尚未证明 Rust 的每条异步轨迹都满足这两点。

`insert_then_replay` 使用公共模型的 `AgentKernel.MQ.step` 与 `MQ.existing`。同一 ID、同一内容的合格消息写入空消息槽后立即重投，任意重投时间戳都只产生一个新序号，仍允许重复提示。模型将 `enqueue` 的输入限制在合格消息。实际的过滤还取决于消息策略、选择状态和持久水位。

## 证明

### H27.1　退出竞态和公平性

对每个可达状态有不变式

$$
C\le A\le L,\qquad (\neg B\land A<L)\Rightarrow H.
$$

初态成立。新工作在空闲时留下提示，在飞时由本轮收尾兜底。收尾重算提示。一次检查若未开始且清除了提示，先前不变式与启动条件保证此时不可能空闲又有积压。若开始，则 $C+1\le A+1\le L$，新快照等于 $L$。这个归纳不依赖公平性（`safe_step`、`safe`、`budget`）。

从在飞状态出发，先到达再退出与先退出再到达都得到 $L+1$、空闲、提示有效，其他分量相同（`exit_race`）。假定任意时刻之后都有一次收尾机会和一次成功检查机会。机会可以在无事可做时为空操作。它要求在飞尝试最终释放，且需要检查时不会被永久饿死。模型回答可以失败，会话也可以无限运行。

$$
\forall n,\quad \exists m\ge n,\quad A_m\ge L_n.
$$

固定 $n$，选取其后的收尾机会，再选取严格更晚的检查机会。收尾后空闲。若期间开始过，由 $L$ 单调可知快照已覆盖 $L_n$，此后 $A$ 不回退。否则一直空闲。若仍未覆盖，则不变式给出提示，检查必启动（`monotone`、`idle_or_offered`、`progress`）。即使不断有新工作也成立。这里的持续合格要求既有工作已处理或被普通失败水位挡住，新增工作持续可见直至下一次机会；不覆盖重复选择同一旧工作的执行。

### H27.3　失败栅栏

普通失败的旧水位为 $F$，开始快照为 $S$。写入 $F'=\max(F,S)$。若 $F<x$ 且 $S<x$，则 $F\le F'$、$S\le F'$ 且 $F'<x$（`old_failure`）。特别地，当 $F\le A=S$ 且尝试期间又入队，$F'=A<L+1$，收尾留下提示（`failure_race`）。

`peri-acp/src/host/prompt/prompt_outcome.rs` 在尝试前读两类水位，普通失败时写回。`peri-acp/src/session/session_activation.rs` 分别以比较更新和 `fetch_max` 保存。MQ 当前最大键可能还包括不合格行，前述严格比较须相对于**完整快照**成立。这里只覆盖快照读取成功、无重置的同一代际。冷恢复早失败会暂停、另记当前水位并等待显式进入，适用不同策略。

### H27.5 与 H27.6　安静区间和合并

若 $n\le m$ 且 $L_m=L_n$，则任意中间时刻的 $L$ 相同。按区间长度归纳，或者 $C,A$ 均不变，或者 $C_m=C_n+1$、$A_m=L_n$ 且 $A_n<L_n$。第一次启动后 $A=L$，任何重复提示和收尾都无法再次满足严格不等式。由此 $C_m-C_n\le1$，若 $A_n=L_n$ 则差为零（`one_batch`、`quiet`）。在飞任一步不能再开始（`no_overlap`），相邻重复提示幂等（`notify_idempotent`）。

## 反例与实证缺口

| 机器检查的见证 | 最小关键情形 | 需要的实证 |
| --- | --- | --- |
| `lost_without_recheck` | 工作 1 开始 → 工作 2 到达 → 去掉收尾复核。此时 $A=1,L=2$，空闲无提示。重复检查与收尾都是不动点。 | 在清在飞、读 MQ、发续跑请求前后注入入队，记录提交键、锁、代际和下一次启动。 |
| `no_service` | 到达一次后永远等待，提示保持，快照永不推进。 | 锁争用、通道关闭和持续查询失败下的调度轨迹，确认服务假设适用范围。 |
| `wrong_snapshot` | 开始时 1，结束时 2。改用结束值会把 2 也挡住。 | 对照普通失败、快照读错与冷恢复早失败三条路径。 |
| `reversed_tie` | 同一时间键 7，下次提交的 ID 排名 1 小于原排名 2，因此严格 after 为假。 | SQLite、远端存储上记录真实提交顺序和排序键，强制同刻逆序与时钟回退。 |

`peri-acp-types/src/session/mq.rs` 按时间串和 UUID 比较。`message_queue/message_queue.rs` 的 `has_ensure_processing_after` 在水位之后筛选。`peri-resources/src/sessions/mq_rows.rs` 以 UTC 时间生成六位小数的时间串。即使 UUID 反映创建顺序，也还需建立创建、写入与提交次序之间的关系。上表是模型反例，未宣称在线上观察到同刻倒序。

现有 `peri-acp/src/session/activation_test.rs` 的 `required_arrival_during_failed_attempt_remains_eligible`、`async_result_failed_attempt_cannot_self_activate` 及 `peri-acp/src/host/continuation_test.rs` 的 `test_mq_steering_during_in_flight_sets_pending` 可作为实证起点。本文件仅核对源码和模型，未执行这些 Rust 用例。
