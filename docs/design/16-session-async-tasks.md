# 会话异步任务与子 Agent

状态：现行设计。Subagent 是 Agent 内部的委派机制。调用 `Agent` 新建、fork 或恢复非活动的 child 时，执行在后台开始，调用方收到回执后可以继续本轮。已活动的 child 接收追加输入，不另起竞争执行。

周期计划由调度器在内存中持有。获准的 ACP 触发可向所属会话提交输入，随后产生的实际后台任务遵循本章。调度、移交和展示的边界见[会话 Cron 与后台任务](34-session-cron.md)。

## 1. 委派与归属

工具 schema 不提供同步/异步开关；旧输入中的 `run_in_background` 兼容忽略。缺少任务管理器或必要授权时返回错误。发起后由所属会话的 TaskManager 管理任务、取消和资源，模型 tool-call ID 关联展示，不能代替任务注册票据。主会话可委派只读调查给 explorer；角色与工具随该会话的实际能力装配。[工具实现](../../peri-middlewares/src/subagent/tool/define/sub_agent_tool.rs)

每个 child 拥有自己的 thread、MQ 和任务作用域。相同 workspace 或 MCP 连接上的父、子及并行 child 可各自持有 Bash 任务。内置或受信远端 Workspace 接收由宿主注入的 `_meta["peri/taskOwner"]`，按直接发起会话过滤任务查询、取消和订阅；身份来自宿主，连接的认证由部署负责。通用 MCP 客户端仍可按该服务自己的任务语义使用。[任务归属元数据](../../peri-middlewares/src/mcp/client/task_owner_metadata.rs) · [Workspace 归属测试](../../mcp-packages/workspace/src/workspace_tasks_wire_test/task_owner_listing.rs)

## 2. 观察和交付

MCP 任务按真实 task ID 查询状态；`subscriptions/listen` 通知加速发现变化，缺少订阅支持时回退到轮询。创建轮次结束后，任务需要用户输入仍经[交互 broker](43-interaction-brokers.md)路由。Workspace 的存活 Shell 可按直接 owner 被重新发现；通用 MCP 的旧任务 ID 和订阅没有逐任务持久恢复账本。

任务结束后沿登记的结果路由交付，失败时保留原结果、稳定 delivery ID 与收件人供重试，不能改投根会话。任务目录保留所有活动及未结清项；近期已结清的展示投影按条数和字节预算保留。查询界面里一行消失不会删除 canonical 历史，也不能证明外部资源已释放。[任务目录](../../peri-agent/src/agent/async_tasks/registry.rs) · [工作区再发现](../../peri-middlewares/src/mcp/client/workspace_watch.rs)

## 3. 结果处理责任

| 边界 | 业务含义 |
| --- | --- |
| 结果接纳 | 会话 `AsyncResultMailbox` 登记为 Queued，相同 ID 的内容必须一致 |
| Receive 确认历史 | 状态为 Ready；结果进入未处理保护集合，Compact 应保留其后续可见性 |
| 模型请求包含该结果 | InFlight 的请求回执固定本次实际带入的消息 ID |
| 有效模型响应提交 | 转 Covered，释放对应处理责任与正文引用；执行失败或 Stop 分别保留 Blocked / Suspended |

活跃执行自行消费新结果，空闲会话按消息策略和运行资格继续。停止和关闭优先；旧执行的唤醒不能绕过新代次的准入。[结果 mailbox](../../peri-agent/src/session/async_result_mailbox.rs) · [投递事务](14-thread-mq.md)

## 4. 中断后的工作

进程重启会失去原运行栈、任务票据、订阅和结果 mailbox。重新进入时，可从持久工作意图、历史与 MQ 在相同 thread 建立新运行；不能从丢失的票据重放曾发起的外部操作。[按需恢复](17-session-durability.md)

## 5. 取消与关闭

顶层新建后台委派采用 Independent 取消策略。lead 新建的直属 worker 采用 Cascade，取消 lead 时同步取消它们。恢复沿用已有关系。Stop、显式取消任务和关闭会话的作用域不同。关闭先阻止新工作，再协调实际资源退出或结算；未确认停止、交付或写入的义务保留为未完成，不能用 UI 终态代替清理证据。

## 6. 主会话如何续跑

会话持续监听队列，当前运行中优先由原执行摄取；自然退出时再检查是否有符合策略的新结果。调度器在 prompt lock 内复核代次、关闭状态和激活许可，避免同一结果启动并行运行。取消、失败后的同一批输入不会无限重试；可继续处理的新结果仍应按实际策略判定。[执行激活](10-agent-loop.md)

**现行**（D4）：没有用户新输入时，为处理后台结果、pending result 或崩溃恢复而自动发起的执行派发，每次创建新的 Attempt，并归属开启相关工作的原 Turn，不新建 Turn。宿主通过 Attempt 结束 idle 的 `_meta.peri.pendingContinuation: bool` 与 `_meta.peri.runKind="continuation"` 报告；不向宿主传 TurnId（D7）。Swarm 把恢复 continuation 采纳为原 Turn 的下一 Attempt，等待期不产生新的官方 Turn 事件，终态只在最后一次 Attempt 结算且无后续自动续跑时写入；等待期取消保留已累计 `started_at` / `usage`。原 Turn 已终态（尤其用户取消）后到达的后台结果不重开原 Turn、不新建 Turn、不计原 Turn 用量，按无 Turn 的独立 Attempt 处理。直接 ACP / stdio（无 Turn）、cron / scheduled 等非 Turn 来源、子 Agent / Workflow 内部执行不在该归属内。

## 7. Child 有界收尾

普通 child 首次推进结束且仍有清理工作时启动一次有界收尾窗口。已经启动的窗口不会因为后续进度或新任务而重置。

lead 等待存活的直属 worker 与处理到达的回报都属于任务执行。每个 worker 的结果按登记的收件人分别投递，先到的结果可以唤醒 lead 继续工作。直到所有执行都已结算，且本轮必处理消息已消费，lead 才能按正常完成向上回报。

worker 已进入完成投递、并行后台命令仍未结束时，两类等待分别受 120 秒限制。投递结清后，这次等待的截止点不约束下一批正常执行的 worker。最后一次投递结束会再次唤醒等待者。定时器到期时重新检查任务和队列。已结清时返回 Settled；到期仍有任务、未交付结果或未推理的消息时，交给轻量资源 owner 并保存交接身份。交接失败保留原执行错误、写入错误及诊断，避免把未完成的委派显示为成功。

轻量 owner 持有必要的队列、任务与写入端口，让重入、取消、关闭可以结算，不保留模型或完整计算会话。显式 resume 在同进程复用已有结果责任；关闭时将迟到结果和未处理输入按原身份结算。停驻 child 的结果不能暗中启动旧执行。[收尾窗口](../../peri-agent/src/agent/async_tasks/handoff.rs) · [资源所有者](../../peri-agent/src/session/subagent/resource_owner.rs) · [截止点竞态测试](../../peri-agent/src/session/subagent/child_runner_deadline_test.rs)

[返回 10 Agent 执行循环](10-agent-loop.md) · [设计目录](README.md)
