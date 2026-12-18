# Workflow 的 MCP 工具、资源与任务回填

状态：现行设计。

Workflow 内核持有编排状态，MCP handler 把它映射为工具、资源与订阅，宿主订阅任务并使用当前会话的执行依赖。宿主和 TUI 通过数据面投影状态；内部任务表、runtime 指针与业务广播都不作为跨 MCP 读写接口。[运行与恢复](30-workflow.md)

## 从哪个入口读取或操作

| 面向对象 | 接口 | 用途 |
| --- | --- | --- |
| 模型 | `Workflow`、`WorkflowStatus`、`WorkflowKill` | 新建/恢复、查状态、取消整个 run 或单 Agent。默认作为 `mcp__peri__…` deferred 工具暴露。 |
| 宿主消费者 | `WorkflowConsumerReady`、`WorkflowAgentClaim`、`WorkflowAgentResult`、`WorkflowToolResult` | 完成订阅和基线读取后声明 ready，凭消费者令牌认领，按任务类型回填。 |
| 宿主投影与关闭 | `WorkflowTaskObserved`、`WorkflowCompletionAck`、`WorkflowClose` | 记录发现、确认已投递的完成结果、封住准入并排空。 |
| 资源读者 | `workflow://runs`、`workflow://runs/{id}`、该 run 的 `/events` 与 `/tasks` | 读取快照或分页事件；同一 run 回收后其相关资源一起返回未找到。 |
| 会话级消费者 | `workflow://tasks`、`workflow://background-tasks` | 前者订阅并补读活跃任务；后者投影后台登记与尚待确认的完成结果。 |

宿主专用工具从模型视图排除，服务端另做令牌与状态校验。会话关闭 workflow 时，应一并撤下工具、资源、订阅、子 Agent 继承面及宿主消费者。

## 一次任务如何完成

1. Node 引擎通过 `agent/task` 或 `tool/task` 发布任务。运行内核先在 `(runId, taskId)` 下记录 published 并更新事件流，再发通知。通知仅作唤醒，消费者在建立订阅后先读基线。
2. 消费者重读资源，对待处理项使用稳定 `claimId`。实例在同一临界区检查容量、归属与任务状态，将唯一认领推进到 executing。脚本工具与 Agent 任务同表，Agent 并发槽只计 Agent。
3. Agent 任务交给会话的 Workflow Agent 执行器；脚本工具任务用有效名和对象参数进入规范执行管线。结果先提交任务表，随后经 `agent/result` 或 `tool/result` 让 Node 的对应 promise 结算。瞬时通道或超时失败重投同一份结果，避免再次执行业务；参数非法、冲突终态、权限或关闭等稳定拒绝记录后停止重试，并释放本地任务登记。
4. kill 与回填竞争时，以首先提交的终态为准。`WorkflowKill` 返回结构化结算回执（`KillSettlement`：`accepted` / `alreadyTerminal` / `notFound` / `cancelledTaskIds` / `registrySignaled` / `unknownSideEffects` / `message`）。`accepted` 表示命中了运行中的 run 或取消了未终态任务，不等于副作用已全部排空。ACP `workflow/kill_run` / `kill_agent` 映射 `killed` ← `accepted`，并附带 `settlement`。关机先拒绝新增 run，取消或排空已登记工作，保留回填通道直至结算。运行内核、任务账本与客户端进程的生命期分别处理，协议不承诺跨进程的恰好一次执行。

## 补读与交付

事件分页带单调序号及保留边界；连接重建、游标早于窗口或通知丢失时重新订阅并建立基线。事件正文作为宿主投影数据处理。后台完成结果先交付会话，成功后再发 `WorkflowCompletionAck`；断线或拒收时保留待确认结果。终态回收依靠独立清扫，run 退役且生产者结束后才能移除其取消栅栏。

[资源形状与分页](../../mcp-packages/workflow/src/resources.rs) · [宿主消费者](../../peri-acp/src/host/workflow_consumer.rs) · [Node 消息类型](../../peri-workflow/src/protocol.rs) · [MCP 数据边界守卫](../../scripts/check-mcp-data-boundary.sh)

[返回 30 Workflow 编排](30-workflow.md) · [设计目录](README.md)
