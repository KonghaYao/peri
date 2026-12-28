# RCRA 的消息、执行与历史边界

> 状态：现行设计。消息接纳、运行期激活与进入会话后重建工作分别遵循本文、[Thread MQ](14-thread-mq.md) 与 [会话持久性](17-session-durability.md)。

## 正常一轮如何推进

| 阶段 | 输入与责任 |
| --- | --- |
| Receive | 等待已开始的入队，按接纳顺序取当前会话的可消费消息，将待发记录与 canonical Transcript 原子移交。队列正常耗尽在这里决定结束。 |
| Compact | 检查上下文压力和驻留预算，按策略保留、投影或摘要历史。[Compact](18-context-compaction.md) |
| Reason | 根据已提交历史形成模型视图，收集并固定本次可见工具。向所选 provider 发请求，区分正常结果、部分结果和错误。 |
| Act | 仅按已完成调用和本次固定绑定执行，结果带收件会话与调用关联；循环继续接收后续输入。[工具系统](20-tool-system.md) |

取消、中断或阶段错误都可提前结束。持久接纳一条消息表示它尚待移交；历史已有工具调用则仅表示曾记录该调用。两者都不足以确认外部副作用已完成。主、子、workflow 会话按明确收件人路由，结果不能默认投递到根会话。

本文的“本次运行 / 当前执行”指一次 Attempt：由宿主发起的 prompt 派发及 ReAct 执行（Turn : Attempt = 1 : 0..n，无 Turn 的独立 Attempt 也合法）。Attempt 内一次语义迭代是 Step：Receive →（有压力时）Compact → 一次成功 Reason → 一轮 Act；每次 Step 结束提交 `StepCommitted`（每 Act 提交的唯一现行名，见 [ARC-EVENT-001](../standards/architecture-contracts.md#arc-event-001)），它不是 Turn 或 Attempt 的终态。Reason 向 provider 发出的一次逻辑推理请求是 Model request（含传输重试）；deferred steer、idle 等待、挂起/唤醒与 provider 传输重试不推进 Step，截断/流中断的续跑在同一 Attempt 进入下一 Step，受迭代预算约束；标题、预测、compact 摘要等辅助模型调用不在 Turn 用量内。Swarm 准入层可把一个 Turn 归为多个 Attempt，包括后台结果、pending result 与崩溃恢复带来的自动续跑 Attempt；等待期间的 Turn 保持 `waiting`，不产生新的 Turn 级终态（见 [ARC-TURN-001](../standards/architecture-contracts.md#arc-turn-001)）。

## 新输入何时有资格激活

当前执行的状态、收件人、消息种类和模型受众共同决定激活。普通失败只封锁尝试开始前已接纳输入的自动重试；后来入队、模型可见且要求处理的消息仍可推动新运行。显式 Stop、关闭或过期执行身份继续生效。被动提醒不会自行开始推理。

迭代预算耗尽时，Receive 保留循环启动后新到且符合条件的 Required / EnsureProcessing 原始输入，包括其 delivery ID、接纳序号与顺序；本次运行返回 `MaxIterationsExceeded`。首批零预算输入先入历史再报超限，零预算空队列正常结束。该保留规则不赋予工具结果或当前 run 绑定输入跨 run 重试资格，也不重置子 Agent 的累计预算。同批含 HookStopIntent 时优先消费整批并停止。[Receive](../../peri-agent/src/agent/stages/receive.rs) · [预算边界测试](../../peri-agent/src/agent/stages/loop_iteration_budget_cases_test.rs)

## 浏览历史、进入会话与恢复

只读历史、窗口浏览和元数据查询只返回持久事实。可执行的冷进入验证保存的环境、冻结输入与继承上下文，并创建新的 live runtime。若工作的粗粒度意图仍为 `working`，宿主可以在这个入口按持久事实重建工作。进程内 ticket、模型请求、工具执行、审批和回调随原进程结束。任何旧的 started 记录都不提供重跑或补记完成的依据。[Session 异步任务](16-session-async-tasks.md)

模型请求必须满足工具调用与结果的协议顺序。可唯一定位的错位独立结果在派生视图内归位；缺失的独立结果可用明确的“历史结果缺失，状态及副作用未知”补位，原始历史保留。完整内嵌结果保留用户同条消息的其他内容。重复身份、孤立或先于调用的结果、残缺或错位的内嵌结果不能安全修补，构建请求时显式拒绝。[消息历史](13-message-transcript.md)

持久失败向上报告，进程内协调只承担本进程的并发、关闭与取消。跨实例执行归属由部署层负责。独立核对同一场景时，可分别观察待发 MQ、canonical 历史和当前运行终态，避免把读到历史当作已重新执行。

## 本章专题

- [11 会话身份](11-session-identity.md)
- [12 工作区与存储](12-session-storage.md)
- [13 消息历史](13-message-transcript.md)
- [14 持久收件箱](14-thread-mq.md)
- [15 用户待发输入](15-user-input-queue.md)
- [16 异步任务](16-session-async-tasks.md)
- [17 中断恢复](17-session-durability.md)
- [18 上下文压缩](18-context-compaction.md)
- [19 内存与回收](19-resource-lifetimes.md)

[返回设计目录](README.md)
