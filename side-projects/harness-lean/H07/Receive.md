# H07.1　预算用尽时，Receive 可以移交队首的哪些消息

**结论。** 先在本次选中的整页消息里找有效的停止意图。只要找到一个，整页都交给存储处理。否则，有可用水位时，从第一条严格越过水位且要求处理的消息开始，保留整个后缀。预算推迟数只统计后缀中要求处理的消息。

例如，当前水位在第 1 条消息处，页面依次为「要求处理、要求处理、被动通知」。本次只移交第 1 条，保留 2 条，推迟数为 1。若最后一条换成当前执行的停止意图，就移交全部 3 条。若换成上次执行的停止意图，仍仅移交第 1 条。

## 1　定义与源码对应

设选中页为有限序列 $X=(x_0,\ldots,x_{n-1})$。顺序以输入为准。每条消息有顺序键 $K(x)$，先比较入队时间字符串，再按 UUID 比较消息 ID。模型用保序的自然数表示各分量的秩，保留等号。记水位为 $w$，用 $\bot$ 表示未提供水位。

| 量 | 判定方式 | Rust 依据 |
|---|---|---|
| $E(x)$ | 要求为 Required、模型可见且激活方式为 EnsureProcessing | [message_policy.rs 第 120 行](../../../peri-acp-types/src/session/message_policy.rs#L120-L124) |
| $S(x)$ | 来源为 HookStopIntent，且相对于当前执行的处置不为 Suppressed。当前执行绑定的可选停止消息即使为 ProjectOnly 也生效 | [receive.rs 第 72 行](../../../peri-agent/src/agent/stages/receive.rs#L72-L75) 和 [message_policy.rs 第 99 行](../../../peri-acp-types/src/session/message_policy.rs#L99-L117) |
| $K(x)$ | 入队时间与消息 ID 组成的字典序键 | [mq.rs 第 63 行](../../../peri-acp-types/src/session/mq.rs#L63-L68) 和 [第 153 行](../../../peri-acp-types/src/session/mq.rs#L153-L166) |
| $w$ | 在没有待继续的 steer 且语义迭代已达上限时，传入循环开始时读到的水位。读取失败时禁用此保护 | [react_loop.rs 第 319 行](../../../peri-agent/src/agent/stages/react_loop.rs#L319-L325) 和 [第 355 行](../../../peri-agent/src/agent/stages/react_loop.rs#L355-L362) |

令 $s=\bigvee_{x\in X}S(x)$。**固定整页的 $s$**，定义切分条件和切点

$$
P(x)=\neg s\land w\ne\bot\land E(x)\land K(x)>w,
\qquad j=\min\bigl(\{i<n:P(x_i)\}\cup\{n\}\bigr).
$$

无水位时约定 $P(x)$ 恒假。取 $C=X[0:j]$ 为待移交前缀，$D=X[j:n]$ 为保留后缀。对任意序列 $Y$ 记 $N(Y)=\sum_{x\in Y}\mathbf{1}[E(x)]$，按出现次数求和。预算推迟数是 $N(D)$。

## 2　证明

**切点存在的充要条件。** $D$ 非空当且仅当整页无有效停止、有水位，且页内存在一条要求处理、严格越过水位的消息。若 $D$ 非空，按最小值定义，其首项满足 $P$。反过来，满足条件的位置是小于 $n$ 的候选值，故 $j<n$。特别地，键恰好等于水位的消息不会触发切分。整页出现有效停止或没有水位时，候选只剩 $n$，于是 $C=X$、$D=()$。

**顺序与最大性。** 按位置拼接，$C\mathbin{+\!+}D=X$，每个位置恰好保留一次。所有 $i<j$ 都不满足 $P$，否则与最小性矛盾。若另一个不含触发项的前缀比 $C$ 长，它必包含位置 $j$，矛盾。因此任何满足条件的前缀都是 $C$ 的前缀。这也解释了为什么不能跳过首个触发项，再单独取走后面的被动通知。

**计数。** 将原序列求和拆成两个不相交的位置区间，得 $N(C)+N(D)=N(X)$。若 $D$ 非空，其首项对和式贡献 1，故 $N(D)>0$。反之空序列的和是 0。被动通知可以在 $D$ 内，但不增加计数。

| 结论 | [Receive.lean](../AgentKernel/Receive.lean) |
|---|---|
| 停止优先、缺失水位、切点充要条件与首项 | `stop_iff`、`no_cut`、`cut_iff`、`deferred_head` |
| 拼接完整、前缀无触发且最长 | `rejoin`、`consumed_clear`、`maximal` |
| 计数守恒、严格为正的条件 | `count_partition`、`count_positive` |
| 当前与过期停止意图 | `late_stop`、`stale_stop` |

## 3　选中与移交

本节只证明本次选中页如何切分。交给 [owner.receive](../../../peri-agent/src/agent/stages/receive.rs#L115-L118) 后，所选行可能已被取消、抑制、移交或发生身份冲突。跨页查询、选中位置和显示结果都不能直接充当确认。存储如何复核水位、落入历史，以及哪些事件能建立处理责任，见 [MQ 与确认](MQ.md)。
