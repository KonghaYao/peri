# H07.5.6　子任务冷恢复后，结果发给谁

**在一次冷恢复中，只要结算取到本次登记的投递记录，提交请求的地址就等于这次恢复核验过的 `completion_target`。** 即使另一个会话创建了子任务，也以这次保存的收件地址为准。该结论约束地址。准入、提交成功、新增消息、收件人消费是不同的事件。

例子中，根会话 $R$ 创建 $M$ 和 $C$，后来 $C$ 的结果改交 $M$。恢复后，$C$ 的完成通知送给 $M$，$M$ 自己结束时才产生另一条给 $R$ 的通知。$R$ 的任务列表里只列 $M$。若 $M$ 和 $C$ 是历史上的兄弟，$M$ 可以在 $C$ 完成前启动。若 $M$ 是 $C$ 的历史父级，两者均按原地址冷恢复，$M$ 的自动续跑会等 $C$。

## 1　地址的充要条件

以一次准备为单位。$r$ 是按历史父链求出的根，$W$ 是该根下的工作候选序列，$T$ 是随后读取的整树 ID 集合，$B$ 是由 Board 管理的子任务集合。$W$ 和 $T$ 来自两次读取，允许成员不同。假定整树 ID 唯一，配置解码和运行实例的线程身份可靠。把配置里非字符串、解析失败或缺失的字段映为 $\bot$，空串另行拒绝，空白字符保留。

记 $q_0(c)$ 为整树读取的配置字段，$D(t)$ 为接收方 $t$ 的直接候选列表。对任意 $c,t$，有

$$
\begin{aligned}
 c\in D(t)\iff A(c,t)\iff{}&
 c\in W \land c\ne r \land c\notin B \\
 &{}\land c,t\in T\land q_0(c)=t\land t\ne\varepsilon .
\end{aligned}
$$

**证明。** 先去掉根和 Board 候选。对剩余候选，在整树找到本人，读出非空目标，并验证该目标也在整树。任一步失败都得不到地址。按接收方筛选后正好留下满足上式的项。反向逐项代入，每一步都通过。同一配置字段只能取一个值，因此 $c\in D(t)\cap D(u)$ 必有 $t=u$。这是收件人唯一性，尚未约束通知条数。收件人可以空闲，也可以不在工作候选中。

记 $q_1,q_2$ 为装配前后的两次读取。读取失败、终态或非工作状态都视为本次无可用字段。$G$ 表示没有复用已有执行、装配后会话可用、准入走到登记点、此时运行实例存在、旧投递上没有未结任务绑定。$F$ 记录收尾分支。$S$ 只观察本次投递记录产生的结算调用及返回值，$a$ 可为报告新插入、其他成功或错误。

$$
 S=(t,a)\iff A(c,t)\land q_1=q_2=t\land G\land F=\mathrm{submit}(a).
$$

**证明。** 两次校验分别将读到的有效地址与第一步所得的同一地址比较。任何一次成功都迫使当前地址等于预期地址，两次都成功便得到三次取值相同。登记时写入第二次校验的返回值和本线程的直接候选列表。收尾取出同一份记录，按其中的地址调用存储端口。逆向代入上式右端，每道检查均成功，调用及回复正是左端。证明不需要假定存储端一定答复成功。

| 分支 | 本次观察到的后果 |
|---|---|
| 整树中缺少子任务或目标，配置无效，装配前后观察到不同地址 | 不为这次恢复登记地址，不猜历史父级 |
| 复用运行中实例、装配后仍无会话、登记时实例已消失、旧投递已有任务 | 没有本次新投递记录。其他执行可能仍有旧记录 |
| 启动早失败、通知构造被拒 | 没有本次结算调用。已执行的轮次若以错误或取消结束，仍可能提交终态通知 |
| 返回错误 | 调用地址依然确定，无法仅凭错误判定落库情况 |
| 返回其他成功 | 已有记录、已移交、终态已由其他操作写入等情形均可能没有新增行 |
| 返回 `Inserted` | 若存储遵守端口语义，新增行归该目标。消费还需后续移交 |

## 2　嵌套、等待与反例

若同一准备中 $C$ 向 $M$、$M$ 向 $R$ 的两次结算均报告新插入，且 $M\ne R$，则

$$
 C\in D(M),\qquad C\notin D(R),\qquad M\in D(R).
$$

**证明。** 对两次调用分别使用上一节的必要条件，第一、三项成立。若 $C$ 也在 $D(R)$ 中，收件人唯一性将推出 $M=R$。登记 $M$ 时保存的正是 $D(M)$，因此其记录中包含 $C$。这里区分两条不同通知，不预设两次调用一定发生或必然按此顺序发生。

对中间层 $p$ 的自动续跑，先取投递记录内的列表。没有记录或列表为空时不等待。对列表内每个 $c$，若元数据读取失败则保守等待。若能读取，记 $h(c)$ 为历史父级，$q(c)$ 为当前解析的有效目标，解析失败时记作 $\bot$。该项阻塞当且仅当

$$
 h(c)=p\land\neg\mathrm{terminal}(c)
 \land(\mathrm{working}(c)\lor\mathrm{running}(c))
 \land q(c)\in\{p,\bot\}.
$$

**证明。** 逐项检查。非历史直属、已终态或既无工作意图又无执行实例的项都跳过。剩余项中只有可确认改投其他地址时才跳过。列表中存在一个阻塞项就等待。若每条等待边都能读到元数据，且这些读数共同服从历史树的深度函数 $d$，则每条边 $p\to c$ 都满足 $d(p)<d(c)$。对任意非空路径按边数归纳，用严格不等式的传递性得到末端更深，故不可能形成环。无环仍允许某个下属永远没有完成结果。

| 被推翻的强断言 | 模型见证 |
|---|---|
| 正确登记就必有一条新结果 | 有效地址、登记成功，端口答复其他成功，例如晚到的终态结算没有写新行 |
| 直接收件人必等所有向它报告的活跃任务 | $R$ 的两个子任务中，$C$ 改向 $M$ 报告。$C$ 在 $M$ 的列表里，但历史父级为 $R$，因此不阻塞 $M$ |
| 读失败仍可保证无等待环 | $C,M$ 在同一树内相互指定为目标，双方读取对方都失败。保守等待先于父链检查，两条边都成立。此为人工状态，未证明生产中可达 |

配置变化也有时间边界。装配后复核发现变化，本次登记失败。若在登记完成后才改投，中间层重读可以解除等待，旧槽的提交地址仍由登记值决定。三次同址不能排除观测间先改后还原。槽被覆盖、换代、整树并发迁移以及提交时配置是否仍相同，需要另证。

## 3　真实进程实验

在 Linux 上用 Peri 5.9.1、独立的临时 HOME 和 SQLite 数据库、回环模型运行五组。每组都通过实际 `Agent(fork=true)` 工具创建子任务。父子模型请求均未返回且线程均为 `active/working` 时关闭 PTY 主端，验证进程因 SIGHUP 退出。新进程以同一个根 ID 和数据库执行 `--resume`。只有第一组完整保留退出时的持久状态。其余四组在两次启动之间为最后一个子任务构造边界条件。二进制 SHA-256 为 `3131878752f3332569f9920a132fe66c5ebf1b6659f679cfa7ed5b108f629239`。

| 场景 | 停机时构造的输入 | 恢复后的观测 | 历史结果数 | 移交前后核对的 ID 数 |
|---|---|---|---:|---:|
| 普通父子 | 无修改 | $C$ 的结果进入 $R$ | 1 | 1 |
| 兄弟改投 | 仅将 $C$ 的目标改成 $M$，历史父仍为 $R$ | $M$ 在 $C$ 结束前已有请求，随后 $C$ 报给 $M$，$M$ 报给 $R$ | 2 | 2 |
| 人工嵌套 | 将 $C$ 的历史父和目标都改成 $M$，保留原有 fork 历史 | $C$ 完成前没有观察到 $M$ 的请求，$M$ 首次请求带 $C$ 的结果，再向 $R$ 报告 | 2 | 1 |
| 无地址 | 将目标设为 JSON 空值 | 根收到一条目标失败诊断，子仍为 `active/working` | 0 | 0 |
| 未知地址 | 将目标设为树中不存在的 ID | 同样收到失败诊断，未回退给根 | 0 | 0 |

每组检查各线程恢复提醒列出的候选、结果历史的实际所有者、通知元数据中的发送与接收 ID，以及收件人的模型请求。对于四个已有未决模型请求的收件时刻，还能先读到 MQ 行，随后核对同一 ID 对应的历史。人工嵌套中 $M$ 被结果唤醒，未固定到这一跳尚在队列内的时刻。负例观察到根空闲后再等待一秒。实验使用本地合成的模型回复，检验消息进入输入，不能说明模型理解了结果。

## 4　源码与复验

以下定位对应工作树基线 `9e5ee24`。实验使用发行二进制，两者未做逐字节对应证明。

| 要核对的问题 | 代码位置 |
|---|---|
| 如何确定恢复范围 | [严格求根与根下查询](../../../../peri-resources/src/sessions/sqlite_store/session_data_helpers.rs#L72-L117)和[父链缺失或成环时返回错误](../../../../peri-resources/src/sessions/sqlite_store/session_data/port.rs#L502-L537) |
| 地址从何而来 | [显式续跑保存目标](../../../../peri-agent/src/session/subagent/factory/resume.rs#L161-L176)、[自定义回调识别与配置持久化](../../../../peri-agent/src/session/subagent/factory/subagent_factory.rs#L12-L48)、[解析非空字符串](../../../../peri-acp-types/src/thread/completion_target.rs#L19-L50) |
| 谁是直接候选 | [过滤 Board 并按树内地址改写候选的临时父字段](../../../../peri-acp/src/host/recovery/coordinator/host_session_recovery.rs#L181-L214)、[按接收方筛选](../../../../peri-acp/src/host/recovery/recovery_partition.rs#L18-L26) |
| 如何保存地址 | [校验目标](../../../../peri-acp/src/host/recovery/coordinator/host_session_recovery.rs#L109-L131)、[装配前后复核](../../../../peri-acp/src/host/recovery/coordinator/host_session_recovery.rs#L327-L452)、[登记调用点](../../../../peri-acp/src/host/recovery/coordinator/admission.rs#L197-L219)、[旧投递保护与写入](../../../../peri-acp/src/session/session_manager.rs#L207-L232) |
| 什么时候等待 | [自动续跑入口](../../../../peri-acp/src/host/continuation.rs#L429-L445)和[读取失败、历史父级和当前改投判断](../../../../peri-acp/src/host/recovery/runtime_binding.rs#L23-L66) |
| 最终按哪个地址调用 | [取出投递和早失败分支](../../../../peri-acp/src/host/prompt_dispatch.rs#L788-L809)、[取 delivery.parent 并结算](../../../../peri-acp/src/host/recovery/parent_notice.rs#L77-L152)。文件注释称直接历史父级，实际参数来自上面的投递记录。另见[同根改投测试](../../../../peri-acp/src/host/recovery_parent_binding_test.rs#L520-L580) |
| 是否新增行 | [SQLite 目标绑定与终态分支](../../../../peri-resources/src/sessions/sqlite_store/session_data/mq.rs#L614-L682)、[未新增也返回 Existing 的构造](../../../../peri-resources/src/sessions/sqlite_store/session_data/mq.rs#L884-L899)、[远端目标绑定](../../../../peri-resources/src/sessions/remote/session_mq.rs#L253-L320) |

在 `side-projects/harness-lean` 执行以下命令。实证脚本需要 Linux、Python 3.10 以上、支持 JSON 函数的 SQLite 以及本地发行二进制，复用 [durable_pty.py](../../scripts/durable_pty.py) 的 PTY 与回环模型。

```sh
lake build H07.Durable.Routing
python3 scripts/durable_child.py /absolute/path/to/peri
```

[机器证明](Routing.lean)中，`direct_iff`、`direct_unique`、`choose_iff`、`settle_iff` 对应第一节，`nested`、`blocks_iff`、`waiting_iff`、`chain_increases`、`no_wait_cycle` 对应第二节。非空与反例见 `nested_witness`、`change_window`、`not_every_recipient_waits`、`not_guaranteed`、`not_cycle_free_without_reads`。[进程实验](../../scripts/durable_child.py) 没有直接读取 Rust 内部槽、三次配置快照和端口回复，故不能代替从生产执行到模型的证明。

**尚缺的证据。** 需要用同一会话代次、投递种子和结果 ID 关联三次读数、登记与取出、存储写入和消费。重点补测登记后改投、并发替换、真实跨根目标、旧提醒复用、读取失败及远端不确定提交。如果同一投递记录未被覆盖，最终调用地址却与登记地址不同，便直接推翻这里的实现对应关系。若调用正确而行写到了另一线程，应先核查存储实现。
