# 长会话的内存与资源生命周期

> 状态：现行设计；跨模块长时负载的验收目标单列于文末。

用户可以恢复一个很长的会话，读到先前的消息，然后继续工作。这里涉及三种不同的保留期：数据库按会话保留历史，Agent 在执行时持有有效上下文，TUI 在浏览时持有当前窗口。翻过一页可以释放显示对象；完成 Async Compact 可以缩减执行上下文；两者都保留可从历史浏览的持久消息。[会话持久化](17-session-durability.md) · [消息记录](13-message-transcript.md) · [Compact](18-context-compaction.md)

## 已有实现

| 生命周期 | 何时保留，何时释放 |
| --- | --- |
| 执行中的会话 | 普通历史页只读取显示范围。恢复后的首次实际执行仍需装载有效上下文，子会话还需读取冻结继承区。Async Compact 提交后，transcript 释放被排除的自有正文并重建索引；冻结继承区继续保留。[对象级回归](../../peri-agent/src/session/transcript_memory_probe_test.rs) |
| 历史显示窗口 | TUI 的窗口按正文、在途页、详情与待释放字节分别记账。尚无可核实持久位置的实时条目受保护；空间不足时可以拒绝新页。渲染侧仍持有正文时，待释放字节继续占用额度。用户翻回已淘汰的范围，凭持久位置补页。[窗口预算](../../peri-tui/src/kit/history_window/budget.rs) · [恢复与回翻记录](../verification/history-restore-scroll.md) |
| 后台任务 | Agent 的任务注册表对已完成任务的展示记录设条数和字节预算。执行清理尚未确认或结果仍待交付时，注册表保留责任。已接受的生产者票据在展示记录淘汰后仍有身份，旧票据不能结束复用同一 ID 的新任务。[注册表回归](../../peri-agent/src/agent/async_tasks/projection_retention_test.rs) · [异步任务](16-session-async-tasks.md) |
| MCP 连接和输出 | 同一动态来源的在途加载由连接池收口。停止或卸载后，迟到的连接不能重新发布；清理失败的进程仍有负责人。Monitor 单独管理输出环形缓冲；终态超过保留期后主动清理缓冲，并从注册表移除任务。[动态连接回归](../../peri-middlewares/src/mcp/dynamic_cleanup_test.rs) · [Monitor 的到期清理](../../mcp-packages/monitor/src/retention.rs) |

会话切换时，TUI 清除当前浏览与在途页接纳状态。候选会话可能打开失败，旧历史窗口的服务端票据保留到切换成功，以便回到原会话继续分页。部署退出时，由宿主持有的任务作用域排空资源。清理未完成返回 `Incomplete` 并保留重试所需的上下文，单纯断线也不能作为远端任务已取消的凭据。[切换边界](../../peri-tui/src/kit/session_boundary.rs) · [宿主关闭契约](../standards/architecture-contracts.md#arc-host-shutdown-001)

## Loop 返回后的资源交接

支持 V2 事件的宿主在当前执行完成持久化、交还正文之后，可以在会话执行锁内[卸载长历史](../../peri-acp/src/host/prompt/effective_context.rs)。当前阈值是至少 128 条有效记录，或正文保留量达到 256 KiB。交接前检查代次、所有权、回退与关闭状态。释放的仅是可从有效快照重建的正文。收件路径、在线发送选择、独立压缩快照和交互端点由原实例继续持有。

下次执行按原线程读取有效快照。重载时复核会话代次、结构版本、所有权和本次取消令牌。过期读取不能覆盖回退或换代后的状态。单独卸载与重载都不申请模型执行。[卸载与入队交错测试](../../peri-acp/src/host/activation_test_part2_test.rs)

Swarm 的 Turn 与宿主有不同的结束条件。已识别的长期 Monitor 不阻塞其他任务的结果报告。Turn 结束后，独立续跑、监控、MCP 回问、结果重试、在途入队、发送选择和运行中的压缩仍能阻止整个宿主退出。[空闲回收](../../peri-swarm/src/actor/service/retirement.rs)重新查询在线宿主的责任。即使中间层尚未上线，根会话也会检查同一棵树内冷恢复实例的执行与结果提交，只计入仍匹配的实例代次。旧轮报告零任务不构成关闭依据，查询失败时保留接收者。

## 长时验收目标

V5 已批准的目标是逐项说明长寿命资源由谁持有、按什么预算接纳、达到上限后如何处理，以及何时能确认释放。各模块继续维护自身限值。仓库已有执行体与窗口的对象级回归，也有带平台、数据规模和基线提交的真实恢复记录；固定负载下跨模块持续运行与回收的证据仍待补齐。测量口径与最小复现剧本见 [447 长会话内存测量剧本](../verification/447-long-session-memory-playbook.md)。[V5 内存治理 #447](https://github.com/KonghaYao/peri/issues/447)

复验应区分三个时点：仅恢复浏览、开始执行、取消或关闭并等待清理。使用同一会话重复双向深翻和子任务启停，同时记录历史是否可回读、结果是否交付、驻留字节、活动任务数和进程 RSS。对象计数反映特定持有者的变化；RSS 还受分配器高水位影响。保存数据集、平台、版本、采样点及判定阈值，才能比较两次运行。用户路径留在 E2E，缓存记账和代次边界留在模块回归。[对象字节口径](../../peri-agent/src/session/memory_probe.rs) · [功能证据标准](../standards/features.md#feature-evidence-001)

[返回 10 Agent 执行循环](10-agent-loop.md) · [设计目录](README.md)
