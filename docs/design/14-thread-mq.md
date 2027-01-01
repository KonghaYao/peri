# Thread MQ 与消息移交

状态：现行设计。每个 thread 有自己的持久收件箱。消息入队、成为历史和被模型处理，是三个独立的确认点。

## 1. 收件人与责任

调用方持有绑定到目标 thread 的 `MessageQueue`。用户输入投给所在会话，后台完成通知沿创建或恢复委派时确认的结果路由投递。嵌套委派沿实际收件人交付；路由失效时保留失败和原身份供重试。父链只用于查归属，根会话没有兜底收件权。

## 2. 从入队到历史

1. 生产者给出稳定消息 ID、来源、策略和正文。存储确认接纳后，内存信号提示执行器重查。
2. Receive 按运行资格、绑定和发送选择，挑出本次可消费项。被动提醒可供投影，旧执行的控制消息会被抑制。
3. 存储一次提交所选消息的写入与删除。执行器按提交结果更新 Transcript，再发交付事件。已进入历史的异步结果仍可有待处理责任，见[会话异步任务](16-session-async-tasks.md)。

## 3. 队列中的数据

### 3.1 持久字段

`thread_mq` 与 `messages` 同属一个 Session Store。待发记录保存所属 thread、稳定消息 ID、服务端入队时间、kind、source、typed policy、payload 及可选原稿。用户选择的插件随输入固化；附件保留在载荷中。历史不保留 MQ 行的状态副本。

### 3.2 排序与选择

顺序键是 `(enqueued_at, id)`。同 ID 同内容重试复用原接纳时间。指定发送 B 可以越过未选中的 A；同一批实际移交的行按原队列顺序消费。判断存在性、策略与水位时读取无正文的 header，读取用户草稿时才取正文。消息类型用于分类，模型可见性和唤醒资格由策略另行判定。

## 4. 操作入口

### 4.1 生产与消费

生产代码用 `MessageQueue::bind` 绑定资源门面与 thread。队列通过 `ThreadMqStore` 使用 `SessionResources` 的 MQ 操作。内存实现供测试和无持久化嵌入使用。同步 hook 分离执行的入队要登记在途写入；关闭先关闸，再等已接纳写入结束，最后结算留下的行。有 Tokio 运行时时，`enqueue` / `enqueue_batch` 把在途凭证与存储提交放在同一 owned 任务里：调用方在 await 中被取消不会先归零计数，撤回可先 `await_pending_enqueues` 再按稳定 ID 幂等取消（[#512](https://github.com/KonghaYao/peri/issues/512)）。[队列门面](../../peri-acp-types/src/session/message_queue/message_queue.rs) · [存储契约](../../peri-acp-types/src/session/mq.rs)

### 4.2 回执与失败

入队返回新接纳、已存在或已移交。取消与 Receive 竞争时，取消成功返回原行；已进历史则报告已移交；两处都没有则报告未找到。显式发送可先返回已接纳选择，随后才有历史确认。结果未知时以原 ID 核对，保持原错误，不能据超时推断消息尚未到达。

## 5. 存储提交边界

### 5.1 入队

草稿先进入待发区。Prompt 申请运行，普通 Steer 只在另有推理机会时随同选取。Force Steer 复用所选消息 ID，可以令尚未纳入它的旧请求失效。工具回执仍按整批提交，Stop 也不清空收件箱。

首次接纳符合资格的输入时，存储在同一事务内更新活动线程的工作意图。新结果 B 即使在旧 Loop 的 Stop 之后到达也可以启动下一轮。重投按来源区分严格性：只有 prompt+user_input 的稳定身份（ACP v2 幂等键）要求同 ID 正文与插件选择一致，不一致报告冲突；系统提醒、后台结果等来源复用旧 ID 时沿用已移交/既有忽略，不丢投递。相同投递不再授予资格。入队时间仅参与排序。

### 5.2 任务完成

本地 child 终态、接收方 MQ 结果及适用工作意图共用一次事务。外围任务由原服务提供状态，投递失败保留原结果供重试。跨进程结算见[按需恢复](17-session-durability.md)。

### 5.3 显式发送

发送操作固定用户选中的 ID 集合，保存在当前生命周期；发布选择本身不创建历史。Stop 只收回停止时已存在且尚未移交的选择，不影响之后的新选择。显式取回才删除待发行。[用户待发送队列](15-user-input-queue.md)

### 5.4 Receive 与关闭

Receive 在读取前固定已选用户输入 ID。SQLite 和 PostgreSQL 先按这些 ID 排除未选草稿正文，保留其他来源。查询返回后再核对发送资格，防止并发撤销的旧选择被领取。Receive 在同一候选快照上分页。后续页还有本轮有效的 `HookStopIntent` 或待核对的 `mcp_dispatch_guard` 时，按顺序继续移交，先处理停止或核对派发结果，再决定是否进入 Reason。取消、预算保留与子 Agent 结算仍在每页生效。[Receive](../../peri-agent/src/agent/stages/receive.rs)

Stop 可打断移交前的查询和空闲复查。已经进入原子移交的操作按存储结果结清，提交成功的输入只确认一次。存储按 thread、ID 和入队时间复核所选行。新记录写历史和删 MQ 同时生效；相同历史已存在只清 MQ，严格来源（prompt+user_input）正文/选择不一致才是身份冲突并删待发行不写历史，其它来源按已移交忽略。过期控制消息仅移出 MQ，身份冲突独立报告，不能当成成功消费。关闭停驻 child 时，非模型结算保留终态和未处理输入的处置记录。后端缺少原子端口时返回 `Unsupported`。[SQLite 实现](../../peri-resources/src/sessions/sqlite_store/session_data/mq.rs) · [PostgreSQL 实现](../../peri-resources/src/sessions/remote/session_mq.rs)

## 6. 展示和唤醒

待发区展示本 thread 的用户输入，聊天区消费已交付的内容，任务区查询任务目录，模型读取有效历史。任一界面的显示或消失都不会自动取得执行许可。[会话监听器](../../peri-acp/src/host/activation.rs)在 Loop 返回后继续接收唤醒。退出前等待已登记的入队提交，宿主在清理当前执行占位后复查。若查询失败，监听器按退避时间重查。下一轮获得会话锁后重新核对代次与 MQ 身份，因此多个提示可以指向同一次接纳。详见 [RCRA](10-agent-loop.md)。

## 7. 中断后的核对

入队确认后、Receive 提交前退出，重开时消息仍待发。Receive 提交后、事件发布前退出，重开时以已提交历史为准，相同 ID 不再驱动第二次投递。取消提交但响应丢失，重新查询只能报告当前事实。旧进程的发送选择、唤醒版本和运行票据不参与恢复。[资源层 MQ 契约测试](../../peri-resources/src/sessions/resources_mq_test.rs)

[返回 10 Agent 执行循环](10-agent-loop.md) · [设计目录](README.md)
