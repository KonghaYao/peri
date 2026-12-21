# H07.5.4　停止生效后，旧续跑能否把线程重新唤醒

**结论。** 从同一条活动线程的 `stopped` 已成功提交开始，到下一次获得独立授权的工作为止，任意多个旧的自动续跑写入、进程退出和重新进入，都不能使该行重新成为 `working`，也不能通过新的恢复资格读取。需要在写入时原子检查当前行。对同宿主内原本有权主动启动工作的旧请求，还要把本次令牌的取消检查与写入放在同一把局部锁内，并用这把锁提交 Stop。

[模型及证明](Stop.lean)对应[持久会话设计](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/docs/design/17-session-durability.md)。以下推导独立于 Lean。所说的 Stop 指数据库确认的停止事实，按键、发出取消请求和内存令牌被取消均可能更早发生。

## 1　为什么只在恢复入口检查不够

固定一个线程 ID 和一份一致存储。记 $w$ 为已提交的工作意图，取值为 idle、working 或 stopped。记 $n$ 为已获准但尚未提交工作意图的自动操作数。允许任意延迟。把进程退出后的状态取为最后一次已提交的事实。

| 时间顺序 | 旧规则下的 $w$ | 修正规则下的 $w$ | 两者的区别 |
|---|---|---|---|
| 主动新工作已提交，进程中断 | working | working | 工作仍需继续 |
| 冷恢复通过检查，令牌已发布，暂停在写意图前 | working | working | 此时 $n=1$ |
| 用户 Stop 已取消该令牌，并提交停止意图 | stopped | stopped | 已通过的检查无法撤销 |
| 旧续跑尝试写 working | **working** | **stopped** | 旧规则覆盖，修正规则拒绝 |
| 在取消收尾前中断，再次进入 | 仍可通过工作意图检查 | 无法通过 | 收尾补写可能根本没有机会发生 |

旧规则见[修复前的准入和写入](https://github.com/KonghaYao/peri/blob/4ebcfae18805b038c3d3b42535648bf8c94fae4a/peri-acp/src/host/prompt_dispatch.rs#L433-L618)。[真实调度与强杀实验](Fixes.md)在旧实现和修复版固定相同的交错。冷启动分别获准 1 次和 0 次。

## 2　被动续跑的充要条件

定义一类写入规则。仅当有待提交的操作且在存储提交点对当前意图的判断 $P(w)$ 为真，才把工作意图置为 working。判断失败时保留原值。两种结果都结清本次尝试。按原子顺序，其他活动如下。

| 操作 | 状态变化 |
|---|---|
| 恢复资格读取 | 当前为 working 才能通过。通过时 $n$ 加一。其他资格检查固定为成功 |
| 迟到的其他被动资格 | 允许 $n$ 无条件加一，使旧快照或其他的自动入口也接受检验 |
| Stop 提交 | 写 stopped，保留尚未完成的操作 |
| 被动要求处理的消息 | 仅提升 idle 为 working |
| 自然收尾 | 无待处理要求时仅将 working 降为 idle |
| 失败、等待或中断 | 失败可撤销一次尚未提交的操作，等待不变。进程中断可清空全部未提交操作，均保留已提交的 $w$ |
| 独立再授权 | 写入 working，结束本次保证区间 |

记 $R(x)$ 为事件段 $x$ 中新通过的恢复读取次数。对这一类规则有

$$
\left[\text{任意 Stop 提交后、无再授权的任意有限前缀 } x,\ R(x)=0\right]
\quad\Longleftrightarrow\quad P(\mathrm{stopped})=\mathrm{false}.
$$

**必要性。** 若 $P(\mathrm{stopped})$ 为真，第一节的具体轨迹能从 idle 到达 $(\mathrm{stopped},1)$。旧操作随后写入 working，崩溃只清空 $n$，下一次资格读取成功，与 $R=0$ 矛盾。

**充分性。** Stop 提交后 $w=\mathrm{stopped}$。逐项检查上表，资格读取不能通过，迟到的资格可以增加 $n$ 但不能改变 $w$。任意 $n>0$ 时执行自动写入都会失败。被动消息与收尾的条件都不满足。其余操作仍保留 stopped。故每一步都保持 $w=\mathrm{stopped}$，且没有通过的恢复读取或成功的自动写入。归纳对任意长前缀成立。取消收尾是否及时不影响证明。

取 $P(w)=[w\ne\mathrm{stopped}]$，与旧规则的单次写入行为有差异**当且仅当** $n>0$ 且 $w=\mathrm{stopped}$。idle 和 working 上的原有写入仍会成功。已停止后提交一条真正的新用户请求、再中断、重开，仍然可以恢复。

## 3　主动请求已经拿到旧令牌怎么办

可以主动解除停止的请求有额外权限。对一个已发布且本次 Stop 实际会取消的令牌，考虑四个事件。$V$ 为验证该令牌未取消，$W$ 为该请求提交工作意图，$C$ 为取消此令牌，$S$ 为同一次 Stop 落库。总有 $C<S$。如果验证与写入分离，以下顺序仍会留下 working。

$$
V<C<S<W<\mathrm{crash}.
$$

让 $V$ 至 $W$ 共用一个临界区，$S$ 必须取得同一把锁。$C$ 可以在任何时刻发生，即使写入尚未结束。对已提交的 $S$ 分情况。

- 若 $C$ 早于验证，旧令牌无法再通过验证。
- 若 $V$ 已通过且尚未释放锁，$S$ 必须等当前写入结束。若该写入成功，必有 $W<S$。写入已结束才收到取消时也有 $W<S$。

因此 $S$ 之后，该旧令牌不能再提交一次独立授权。即使其余被动迟写与任意次重开交错出现，也可应用第二节的充分性证明。这一结论要求临界区覆盖真实存储操作完成时刻。若写入任务提前释放锁但存储仍能在稍后提交，就不能直接套用。

## 4　#826 的实现边界和复验

[自动写入条件](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-resources/src/sessions/canonical.rs)还要求线程处于 active。定理固定活动线程，终态过滤由实现和回归测试另行覆盖。[主动写入](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/work_state.rs)和 Stop 写入共用短临界区。

- [恢复资格](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/recovery/coordinator/host_session_recovery.rs)、[令牌与调度](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/prompt_dispatch.rs)、[取消与停止提交](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/notify.rs)是不同观测点。被动来源是否应获准进入执行器，还依赖原有运行时检查。这里不证明已在途的模型请求或外部工具可以被撤销。
- [SQLite 被动提升与收尾](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-resources/src/sessions/sqlite_store/session_data/mq.rs)和[远端对应操作](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-resources/src/sessions/remote/session_mq.rs)按同一线程行的提交次序解释。检查和更新若分成两条无事务保护的读写语句，不满足第二节前提。
- 新用户输入以及按取消策略另获一次合法授权的独立子任务结果，会结束证明区间。普通恢复提醒、定时回调和被动投递本身不授予解除停止的权限。这里没有证明独立授权的来源分类，也不覆盖其他宿主主动发起新工作、线程 ID 复用、终态变更或 Stop 提交失败。
- [进程回归](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/recovery_durability_test.rs)在准入后暂停，先验证 Stop 已提交，再放行至工作意图判定后。父进程在取消收尾前终止子进程，重开同一库读取持久状态和恢复报告。恢复通过数不等于发出的模型请求数。

| 结论 | 机器核验入口 |
|---|---|
| 旧路径、同一轨迹的修复结果 | `reach_stop`、`old_trace`、`fixed_trace`、`old_fails` |
| 存储保护、任意前缀、非空性 | `difference_iff`、`stop_suffix`、`protection_iff`、`fixed`、`active_restart` |
| 主动旧令牌及两层组合 | `split_check_fails`、`both_orders`、`lock_serializes`、`cancelled_no_publish`、`serialized_stop` |

在本目录用 Lean 4.19.0 执行 `lean -DwarningAsError=true Stop.lean`。模型仅依赖 Init。

[修复与运行证据](Fixes.md) · [八项结论与待验证问题](report.md)
