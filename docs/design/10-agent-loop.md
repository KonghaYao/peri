# RCRA 的消息、执行与历史边界

> 状态：现行设计。消息接纳、运行期激活与进入会话后重建工作分别遵循本文、[Thread MQ](14-thread-mq.md) 与 [会话持久性](17-session-durability.md)。

## 正常一轮如何推进

| 阶段 | 输入与责任 |
| --- | --- |
| Receive | 按本次执行资格和已接受的选择摄取零到多条消息。移交、处理确认和激活分别判定。 |
| Compact | 根据预算启动或复用 [Async Compact](18-context-compaction.md)。只有超窗时才把受阻的请求交给 Runtime。 |
| Reason | 固定请求、工具目录和实际进入模型视图的来源版本，识别完成、截断和断流。 |
| Act | 同批获准的工具并发执行，回答或完整工具交换提交后才能确认所用输入。[工具系统](20-tool-system.md) |

取消、中断或阶段错误都可提前结束。持久接纳一条消息表示它尚待移交；历史已有工具调用则仅表示曾记录该调用。两者都不足以确认外部副作用已完成。主、子、workflow 会话按明确收件人路由，结果不能默认投递到根会话。

一次获准执行用 Attempt 标识。一个 Swarm Turn 可含多次 Attempt，普通会话无需 Turn。RCRA 每个 Step 最多消耗一次逻辑推理的迭代预算。工具调用直接从 Reason 交给 Act，直接回执随完整交换写入历史。只用一条 Prompt 连续完成三轮工具调用和最终回答时，后面三步可从 MQ 摄取零条。[四步验收](../../peri-agent/src/agent/stages/loop_iteration_test.rs)

模型返回过滤、未知终止原因，或要求使用工具却没有完整调用时，本次推理失败。失败后不得执行工具、确认输入或宣告完成。正常结束必须有可见回答或完整的工具调用。图片和文档是有效回答，空白、内部推理和回放状态不能单独充当回答。协议适配层将可识别的正常停止与可续推状态分别归类。

发送前补取已选输入和超窗后重试原请求共享同一 Step。输出截断或流中断后的续推另计预算。Act 的 `StepCommitted` 只表示该步已提交。执行结束、用户交付和资源回收分别由 Runtime、请求接收方和实际资源所有者判断。

没有可推进的工作时，Loop 等已开始的入队完成，按当前身份复查 MQ 后退出。独立 Task 存活不会维持空转。退出后由 Runtime 接管首次接纳的合格消息，查询失败向上报告。Stop 只撤销目标执行，不补跑、不撤销写入、不取消已交接的 Task。后续新结果依自己的身份准入。

## 新输入何时有资格激活

当前执行的状态、收件人、消息种类和模型受众共同决定激活。普通失败只封锁尝试开始前已接纳输入的自动重试；后来入队、模型可见且要求处理的消息仍可推动新运行。显式 Stop、关闭或过期执行身份继续生效。被动提醒不会自行开始推理。

Loop 入口按消息 ID 记录当时已获准处理的 Required / EnsureProcessing 输入。迭代预算耗尽时，Receive 将后来才获准的输入留在 MQ，保留原 ID 和顺序，本次运行返回 `MaxIterationsExceeded`。[最后一批工具运行时才选中的旧草稿](../../peri-agent/src/agent/stages/loop_lifecycle_test.rs)也按此处理。首批零预算输入先入历史再报超限，零预算空队列正常结束。该保留规则不赋予工具结果或当前 run 绑定输入跨 run 重试资格，也不重置子 Agent 的累计预算。同批含 HookStopIntent 时优先消费整批并停止。[Receive](../../peri-agent/src/agent/stages/receive.rs) · [预算边界测试](../../peri-agent/src/agent/stages/loop_iteration_budget_cases_test.rs)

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
