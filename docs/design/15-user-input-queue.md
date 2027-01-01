# 用户待发送队列

状态：现行设计。用户可在 Agent 工作时继续输入，查看待发项、立即发送选中的内容，或取回原稿。进入聊天气泡的确认点是消息已写入本次会话的历史。

## 谁保存什么

持久存储在所属 thread 的 MQ 中保存输入 ID、内容、附件、原稿和该输入的插件选择。会话级 `UserInputMailbox` 管理跨 turn 的发送选择、运行 ticket、命令回执和待发区的内存投影；TUI 只管理本地编辑、未确认命令及展示。`snapshot()` 是纯读取；显式 `refresh_from_store()` 在 revision 未变化时才合并查询结果。查询失败不能把现有草稿清空。重建时没有发送选择的待发项保持被动。发送其中一项不会连带激活其余项。[Mailbox 实现](../../peri-agent/src/session/user_input_mailbox.rs) · [快照对账](../../peri-agent/src/session/user_input_mailbox/snapshot.rs)

## Enter、立即发送与停止

| 用户操作或发生的阶段 | 可观察行为 |
| --- | --- |
| 空闲时提交，队列此前为空 | 首次请求确认入队且仍是唯一待发项时，TUI 以同一 input ID 追加发送选择。Stop、核对未知回执或 TUI 已观察到后台执行时不追加选择。已从存储恢复的待发项仍可手动发送或取回 |
| 工作中按 Enter，或已有其他项待发 | 输入按稳定 ID 保存。支持工具边界的入口将运行中的普通 Steer 留待下一次已有的推理机会。错过最后一次推理仍留在队列，不自动变成 Prompt。空闲时只有会抢占执行的待发项（Prompt、未确认准入或在途派发）会阻止新的工具边界 Enter 主动启动；旧 Draft 与被动 Steer 不阻塞。普通主动输入由 Runtime 依接纳结果调度。 |
| 对选中项立即发送 | Force Steer 复用选中项的 ID。尚未摄取且 Reason 在途时令该请求失效。模型已经返回时，仍在交给 Act 前复查已接纳的强制选择。若新选择未被这次请求覆盖，丢弃旧决定。在 Receive 或 Compact 期间接纳时，发送前回到 Receive 补取。执行工具期间只记下选择，等整批完成后再摄取。 |
| 单发、全发、取回 | 单发 B 可越过尚未选中的 A。显式重发已停止的 Prompt、stdio 按原身份重试恢复的待发项时，也只发送选中的 ID。全发用点击时的 ID 集合，含折叠项。取回只允许仍为 Queued 的项，返回完整原稿，保留正在编辑的新草稿。 |
| Stop | 取消匹配的当前执行，同步收回未摄取的选择并保留 MQ 正文。旧查询晚到或重试原发送命令都不能恢复发送资格。当前邮箱再次确认行仍在 MQ 后转为待发。用户可用新命令重新选择发送，旧执行随后失败或提前退出也保留新选择。普通 Prompt 还可通过显式“继续”按顺序恢复一条。独立 Task 不能携带已撤销的输入，未选中的 Steer 和后到的 Prompt 仍按各自规则处理。 |

工具完成与下一次模型请求之间存在竞态。若新选择已被接纳而将发出的请求快照尚未包含输入，执行器回到 Receive，沿同一 attempt 重新准备；已被摄取的输入不会再通过取消重复运行。未协商工具边界的客户端仍按自身能力执行。[TUI 选择逻辑](../../peri-tui/src/kit/steer_state.rs) · [控制与竞态测试](../../peri-agent/src/session/user_input_mailbox_control_test.rs)

Swarm 对外的 `mode=steer` 表示显式发送选中项，对应 Force Steer。仅入队的普通 Steer 仍是被动输入。没有可附着的 Turn 时，Swarm 按新 Turn 重新申请准入。

Swarm 等待期（Turn `waiting`，当前无 Attempt 在跑）允许显式 steer，作为原 Turn 的下一 Attempt（经既有 `session/input/enqueue` + `dispatch` 队列路径，宿主 `runKind="queued"`，不新建 Turn）；有 live host 且存在 open Turn 时，普通新 Turn 仍返回 `409 turn_in_progress`。等待期取消立即关闭原 Turn，保留 `created_at` / `started_at` / `usage`，并在 `session/cancel` 入队前持有 steer 与准入锁，避免旧取消命中随后准入的新 Turn；取消后迟到的后台结果按无 Turn 的独立 Attempt 处理，不重开原 Turn。无 live host 时 update/delete/cancel 返回 `502 session_resume_required`（只读 `turns.retrieve` 返回 `waiting`），这是恢复门，不是 live open Turn 阻塞新输入的 `409`。直接 ACP / stdio 的队列输入属于一次 Attempt，不存在权威 Turn。

## 协议与不确定结果

取回命令在等待存储确认前保存原稿、附件和插件选择。同一输入的取回按顺序处理。删除前等待 MQ 已接纳的写入完成，避免旧写入在取回之后又把原稿放回队列。若回执丢失，原命令重试时会重新核对 MQ 和历史。两处均无记录、且同一会话代次内没有其他命令先取得撤回回执时，即使快照已清理待发项，也能找回原稿。首次查询就不存在、已经交付或被另一命令取回的输入不会重复恢复。[取回重试测试](../../peri-agent/src/session/user_input_mailbox_withdraw_retry_test.rs)

[恢复受阻的会话](17-session-durability.md)仍可查看队列、取回草稿和核对已有命令回执。新的入队、发送选择和标准 stdio `session/prompt` 在写入 MQ 或发布选择前返回 `-32017` 与 `data.reason = "recovery_execution_blocked"`。宿主在实际调度执行时再次核对恢复状态。

发送选择只在当前邮箱代次有效。重建后仅凭 MQ 旧行不能判断用户是否撤销过选择，因此恢复为待发草稿，保留原身份、附件和插件选择，等待显式重选。新任务唤醒不会顺带发送这些草稿。同代次的普通 Steer 继续被动加入已有的推理机会。已绑定收件人的冷恢复子会话还可在当前执行中接收唯一未读取的直传委托。只匹配无编辑器原稿、无插件选择、正文非空的纯文本 Prompt，多个候选或已有显式选择时不推断。Stop 在会话锁内立即撤销资格，锁外核对存储。

邮箱在提交存储操作前绑定 command ID 和请求内容。相同命令的并发请求先核对首份回执。即使调用方取消等待或回执丢失，重试也不能改用其他输入。入队命令保留首次接纳时的输入类型和所属执行。同一代次的快照先读到未确认写入时，原命令确认前不把这条输入交给其他任务。运行中提交的 Steer 在执行结束后重试仍留在待发区，Stop 之前的 Prompt 即使迟到也不会自行启动。发送命令在查询 MQ 前固定选择序号，重试只核对该序号下仍有效的选择。邮箱在同一代次内有界保留幂等账本：最近 4096 条终态身份、256 条命令回执，以及最近 16 条撤回回执的完整草稿正文；更早回执释放正文与身份条目，命令保持单处权威校验。终态身份指纹以邮箱账本为内存权威，持久 MQ/历史的同 ID 正文与插件选择一致性由存储裁决。入队或取回的写入结果无法确认、发送选择的存储查询失败时，队列 RPC 返回 `-32603` 和 `rejected = false`。客户端保留原命令和输入 ID 对账。身份冲突等确认未受理的错误仍返回 `-32602` 和 `rejected = true`。[错误映射](../../peri-acp/src/host/requests/user_input.rs) · [并发与存储测试](../../peri-agent/src/session/user_input_mailbox_store_test.rs)

ACP 协商 `peri.userInputQueue` 后，使用 `session/input/enqueue`、`session/input/dispatch`、`session/input/takeback` 和 `session/input/snapshot`。变更绑定会话、generation、command ID 和输入身份；回复和事件按 revision 合并。低于当前 revision 的旧快照不能覆盖新状态，同版本须与已知投影一致。会话准备失败且请求确定未发出时恢复原稿；已经发出但缺回执时保留原内容与 input ID 并对账。容量满时拒绝新输入并保留当前草稿。会话关闭时 enqueue、dispatch、takeback 以 `-32010` 和 `data.reason = "session_input_closing"` 明确拒绝，客户端按确定未受理处理：复述原因、恢复原稿一次并停止自动重试；`session/input/snapshot` 仍可读取。未携带该标记的 `-32010`（如重载、过载）仍按未知回执保留与对账。[请求与状态类型](../../peri-acp-types/src/session/user_input.rs)

Queued 表示已持久接纳。选择提交后可进入 Dispatching，Receive 领取后进入 Claimed，写入历史后才发布 Delivered。取回与 Receive 的竞争只有一种终态。客户端依照稳定 input ID 去重，由可靠的交付事件生成气泡；终态快照只清理提交反馈。事件重试按至少一次投递处理，重试耗尽报告执行失败，不能以普通完成掩盖缺失。重启后从 MQ 恢复的待发项仍可随之后独立启动的执行摄取。旧选择与运行票据留在原进程。已有执行失败时，保留该执行开始后另行选中的标准 stdio Prompt。[Thread MQ](14-thread-mq.md) · [幂等性测试](../../peri-agent/src/session/user_input_mailbox_idempotency_test.rs)

[返回 10 Agent 执行循环](10-agent-loop.md) · [设计目录](README.md)
