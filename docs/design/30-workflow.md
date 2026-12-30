# Workflow 编排与执行

状态：现行设计。

Workflow 让一段 JavaScript 描述任务之间的依赖、并发与结果汇总。引擎执行脚本并发布任务，当前会话的宿主运行 Agent 或工具，Rust 内核持有 run、任务表、取消句柄和 journal。主会话可以在后台运行期间继续处理用户输入。[协议与回填](31-workflow-mcp.md)

## 启动与运行

1. 模型经 `ToolSearch` / `ToolInvoke` 使用 deferred 的 `Workflow`；ACP 也可显式恢复 run。调用传入脚本或工作区内的 `scriptPath`，恢复可用 `resumeFromRunId`。运行时检查关闭门、消费者就绪、并发槽、预算与后台执行归属后启动。短暂快速窗口可直接反映即时失败或终态，长任务返回 run ID。
2. 脚本是 async 函数体。引擎注入 `agent`、`tool`、`parallel`、`pipeline`、`phase` 等原语。用 `parallel([() => agent(…), …])` 调度可并行工作，`phase(name)` 只标记阶段。脚本返回值由顶层 `return` 提交。JS 引擎与 Rust 经 stdio 消息交换任务和结果。
3. Workflow Agent 复用 ReAct 执行器与会话冻结数据，用专门的 middleware 链和受过滤的工具视图。每次 run 启动时读取本宿主当前会话最新 live 已发布快照（含最近一次摘要发布后刷新得到的值，包括当前 attempt 内刷新所得；冷恢复时读当前已保存字节），并定格为本次 run 的完整渲染快照；同一 run 内所有 agent 执行共用该启动视图，已有运行不随父会话后续刷新变化，Workflow 不自行刷新或写回冻结快照。脚本给出的 `allowedTools` 只能收缩。它的链没有主 Agent 的 ToolSearch/deferred 面；脚本级 `tool(name, args)` 另经宿主规范调用面。用户在主会话发起的异步 SubAgent 与 Workflow 发布的任务各循自己的归属路径。
4. 完成结果先结算到运行内核，宿主随后按稳定身份投递到发起会话并确认。TUI 的 `/workflows` 面板按选中的稳定 run ID 结束整次运行。单 Agent 取消另由 `WorkflowKill` 或 ACP 的 `workflow/kill_agent` 提供，显式恢复用 `workflow/resume`。面板只投影状态。[面板操作](../../peri-tui/src/kit/panels/workflow/workflow_panel.rs)
5. 后台 run 与后台 Agent 一样计入程序忙闲：主 turn 结束后，终端 OSC 7501 / TUI 程序状态保持 working，直到最后一个后台 Agent 或 Workflow 结束；in-app spinner 仍按既有规则随 turn 挂起停止，不因后台进度事件拉回 loading。[忙闲判定](../../peri-tui/src/kit/acp_events/system/bg_task.rs)

## 启动参数和恢复输入

`maxConcurrency` 默认 3、范围 1–16；`maxAgents`、`maxToolCalls` 与 `budgetTotal` 分别限制本次运行的实际 Agent 尝试、运行中 Agent 回填的工具调用计数和 token 预算。重复回填不重复计数；使用 `maxElapsedMs` 可另设总时长。`scriptPath` 优先于 inline `script`，文件必须在工作目录内。无法静态验证 JavaScript 调用图，传 `strictPreflight: true` 会显式失败。

只传 `resumeFromRunId` 时，按保存的 state.json 还原 args、并发、预算、limits 与 writeIntent，同时指定新启动参数会被拒绝。要改输入，应同时提交完整脚本或 scriptPath，按下述 journal 匹配规则创建新 run。仅取消调用方对快速结果的等待不会终止已获准的 run。

## 完成的含义

| 维度 | 谁作判定 |
| --- | --- |
| execution | 内核报告进程、任务是否 completed / failed / killed。 |
| acceptance | 交付方依据已约定的验收证据判定；引擎投影为 unknown。 |
| post-processing | 宿主根据 `writeIntent`、Git 前后基线与状态持久化给出结论。已有修改、ignored 文件和不可归因的变化有各自的观测边界。 |
| delivery | 引擎可投影 blocked 或 unknown；`outcome=completed` 或完整返回值都不构成业务验收。 |

正式 assignment 报告用一条完整的 `<workflow-result>…</workflow-result>` 发布，读取当前 Agent 自身 transcript 中最后一份有效报告。后续清理文字或 compact 不覆盖该报告，无正式报告时退回最近可见的 assistant 内容。scope 未排空时作失败结算并封住受影响 run，迟到的任务不能再次被领取。交付预览按字节限长，并带 `complete` 标记；截断时读保存的产物。

## 取消、恢复与保留

- 整个 run 或单个 Agent 可取消。关闭先封住新准入，再撤销排队/运行任务并等待收尾，最后释放进程及资源订阅。无法证明子作用域排空时向上报告失败，原始失败理由保留。
- `.claude/workflow-runs/<run-id>/` 保存脚本、Agent journal、脚本工具日志和 `state.json`。恢复创建**新 run**；根据调用参数和连续成功前缀复用已完成结果。损坏、重复或缺失的 Agent 序列拒绝无声重启。宿主在工具发布前持久化调用标识，落盘失败会阻断正常结算，恢复时拒绝缺失结果的已发布调用。工具回放另按工具序号、名称、参数与 Agent 前缀匹配，首次不匹配后执行实时调用。
- 运行中的任务表与事件窗口属于进程；磁盘 journal 只支持上述显式恢复。缓存命中不会重复计入本次 Agent 执行预算。短期终态及事件有界回收，磁盘审计与热内存分别管理。
- Rust 选取经过包身份、路径、SHA-256 校验的本机 JS 引擎：依次尝试显式目录、本机已校验缓存和随包 sidecar。全部失败才拒绝启动，不在运行时从 npm 下载引擎。`peri workflow` 的白名单子命令也使用同一 artifact。

[参数与限制](../../peri-workflow/src/runtime/params.rs) · [Workflow Agent 装配](../../peri-middlewares/src/assembly/workflow/workflow_agent_middleware_factory.rs) · [报告提取](../../peri-agent/src/agent/workflow/agent/report.rs) · [引擎脚本协议](../../npm-packages/@peri-workflow/README.md)

## 本章专题

- [31 任务投递与回填](31-workflow-mcp.md)
- [33 Workflow 集成协议](33-workflow-integration.md)

[返回设计目录](README.md)
