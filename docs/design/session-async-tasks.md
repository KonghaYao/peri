# Session 异步任务

- 状态：**现行设计。执行恢复已剥离，当前任务生命周期保留；结果处理责任由会话级 mailbox 持有。**
- 消息与运行生命周期服从 [RCRA 权威](rcra-message-activation.md)。

## 只读调查的派工

主 Agent 将独立的源码调查、网页查证、两者对照交给目录中的 `explorer`，已知位置的一次查找可直接完成。调查由读取一个对象扩展为追踪陌生行为时，重新划分剩余任务。explorer 继承会话准入的工具，角色约定使用只读工具、在消息里交回结论和文件位置或来源链接；当会话缺 Web 工具时仅报告能够核实的部分。V5 由 workspace 提供角色目录，由 web 提供 `WebSearch` 和 `WebFetch`。

## 1. 归属与当前运行

每个会话拥有当前进程的任务目录、队列和取消关系。共享 MCP 连接不共享含混的收件人回调；结果投递给直接发起会话，父子关系仅表达委托与显式取消策略。

### Agent 委派模式（v5 常态）

`Agent` 工具调用恒为后台委派：schema 不提供执行模式参数，非 active resume 同样后台启动。旧客户端传入的 `run_in_background` 只被兼容忽略，不参与路由（[Issue #450](https://github.com/KonghaYao/peri/issues/450)）。同步 runner（`SubagentRunMode::Sync` / `run_sync.rs` / 同步 fork）已随 [Issue #450](https://github.com/KonghaYao/peri/issues/450) 移除，也不存在被唤醒的同步路径。

- MCP Agent 没有同步激活例外：定义准入（内容绑定审批门）在后台启动之前完成，后台 loader 不得成为绕过审批的入口。
- 无任务管理器时显式报错，不静默落回同步。
- `Bash` 不提供缺省后台：async bash 未实现、不预留；只有显式 `run_in_background: true` 才转后台。前台调用超时且后台注册成功时仍按既有语义 promote 为后台任务，该路径不依赖 flag。
- 新建后台委派使用 `Independent` 取消策略；恢复沿用线程记录与任务目录的取消关系。取消经任务目录执行，不能依赖同步返回值。

### 1.1 并发后台任务（P0）

并发后台任务是多数场景，父子 Agent 并发后台任务是 P0，不是边缘路径。父会话与多个子会话共享同一 workspace 时，后台 Bash 任务按直接发起会话归属：父会话结束、取消或排空不得误清理仍存活的子会话任务，子会话也不得观察或取消父会话任务。

会话开始/结束只是 per-session 生命周期事件，不能使用全局 open/close 作用域。任务归属仅存在于当前进程；不随会话恢复重建，也不持久化 owner declaration、恢复 locator 或 terminal delivery ACK。

### 1.2 Workspace task owner 契约

Workspace MCP 默认是通用 MCP 服务：不发送任何 `peri/*` 元数据的客户端走 generic 模式，基础文件与终端工具照常可用，后台任务不参与 session 隔离。Peri 宿主只为 builtin workspace 与 `WorkspaceRemote` 注入 `_meta["peri/taskOwner"] = 直接发起会话的 session id`；其他 MCP server 不接收该字段。

owner 是纯身份，不是秘密或 capability：不存在 per-session token、签发/解析表或调用一致性校验，远程部署的信任来自连接级认证（loopback 或部署认证）。服务端每次请求从 `_meta` 读取可选 owner；后台 Bash、`tasks/get|update|cancel` 与 `subscriptions/listen` 的任务事件在 owner 存在时按 owner 过滤，owner A 不能读取、更新或取消 owner B 的任务。模型不能通过工具参数伪造 owner，宿主在工具桥接层注入。

任务事件订阅使用 MCP 2026-07-28 标准 `subscriptions/listen` 的 `taskIds` 过滤器，每个被观察任务单独一条流：服务端在 ack 前逐个鉴权 id，共享一条流时任一过期 id 会让整条 listen 失败。`notifications/tasks` 只是加速信号，`tasks/get` 始终是状态的权威来源：非终态通知（含 `input_required`）触发一次即时 `tasks/get`；终态通知在非 monitor 任务上携带完整 `DetailedTask`，可直接投递，monitor 终态仍需一次 `tasks/get` 以合取 `_meta` 中的告警计数。`tasks/get` 处于失败退避期间，非终态通知不再抢占退避期限（终态快照仍直接结算）。建流超时或传输失败按可重试的不可用处理，服务端显式拒绝（不支持 `subscriptions/listen` 或未授权该 id）才降级纯轮询；流多次结束同样降级，重连后重建；`resourceSubscriptions` 的资源订阅不受影响，未知 task id 的通知被忽略。

轮询按 `tasks/get` 返回的 `pollIntervalMs` 调度（上下限 250ms–30s，缺省 2s），连续失败按指数退避；非 monitor 任务在同一 owner 连续不可观察满 10 分钟墙钟后才按未结清结算，取代固定尝试次数。monitor 的 transport 关闭或 `tasks/get` 返回 unknown task 是确定性丢失，立即按未结清结算，不等预算。Workspace 与 Monitor 声明 `pollIntervalMs=1000`，因此实际轮询节奏由历史的固定 2s 变为 1s，这是尊重服务端建议值的直接结果。`input_required` 复用既有 elicitation 交互面，通过 `tasks/update` 回填答案，不新增第二套交互通道；任务提问经 `request_task` 携带创建时的 session 与任务身份：创建轮次结束后，仅当该 session 恰有一个在线 endpoint 时投递，零/多 endpoint 或身份不符仍按未投递处理（不伪造答案）。作答不阻塞观察：一个任务同时只有一个进行中的 prompt，观察循环继续轮询并接收通知，终态快照到达时经 broker 的取消路径撤回 prompt 并直接结算，不等待用户作答；sampling/roots 没有可作答方时只告警一次，不伪造答案。

不存在 `workspace/taskOpen|taskClose|taskSnapshot|taskChanges` 自定义生命周期，也没有 epoch、close barrier 或连接重建后的 owner 恢复；旧客户端调用这些方法得到标准 method-not-found。`workspace/rewindFiles` 保留非标准能力：客户端计算变更集，服务端校验并应用；Write 只能用 Workspace 在成功调用时记录的 pre-image 反向恢复，缺失或调用后内容已变化时拒绝，owner 可选。

模型 tool-call ID 用于工具卡及子 Agent 展示归属；当前 invocation/task ID 用于当前调用关联。当前运行可保留可信绑定和去重，但不持久化 task binding、owner declaration、恢复 locator 或 terminal delivery ACK 账本。

## 2. 操作与结果

保留当前任务的启动、查询、等待、进度、结果和取消。TaskManager、MCP task subscription 与当前队列是运行期实现，不提供跨进程恢复保证。

当前任务注册返回 `TaskRegistrationTicket`，结果生产者保留原票据完成回调、重试和真实资源停止确认；公开 task ID 只用于查询/取消，不能重建旧注册资格。外部真实新来源分配新公开 ID，回调刷新复用原票据并校验来源与 initiator。已接纳的幂等证据由 producer receipt 持有，MCP 订阅结束或 Workflow 来源 ACK 后随句柄释放，不在全局保留无限终态 ID 集合。Workflow 未 ACK 的结果及原 TaskRecord 在来源 outbox 同时保留，来源终态/ACK 后不得由迟到 Running 展示行重新注册。

`snapshot` 是完整的活动/未结清任务目录，加有数量与字节预算的近期已结清展示窗口；预算唯一实现见 `agent/async_tasks/projection.rs`。它不再承诺整个会话的任务历史，canonical 消息不受该展示淘汰影响。未接纳结果保留原正文和冻结路由，取消后的协作结果及未确认资源清理保留必要控制责任，不能按 UI 预算释放；内存随实际活动及未结清规模增长，不宣称全进程常量上限。业务执行尚未开始且有原票据证明时可撤销注册；`mark_execution_started` 之后的取消或 abort 必须走原结果/清理边界，不能使用该撤销路径。

完成结果按可信来源进入当前会话队列或既有 canonical reminder 路径，保留消息持久化与工具/任务错误可见性。展示成功不代表工具成功，取消请求已发出不代表外部资源已停止。Workspace 结果文件和产物引用保持原有访问和有界投影语义。

当前会话宿主持续监听队列激活信号；主 run 自然结束（包括有界等待到期）不撤销该监听。结果晚于 run 退出到达时，仍经原 continuation scheduler、prompt lock 和代际校验启动新 run。监听在订阅后复查队列，run 结束也复查队列，覆盖退出与投递竞态；活跃 run 自己消费结果，不额外并发启动。Info 或已消费的消息不产生空跑，失败不自动反复重试同一输入。

执行失败仅阻止同一输入集合自动重试，不永久关闭会话的后台激活权限。以尝试开始时的队列接纳序号为边界：边界后到达的 Required / EnsureProcessing、模型可见消息可重新激活，包括尝试执行期间或失败之后到达的任务错误结果。Passive、Info 默认策略或仅 UI 可见消息不解禁旧输入；Error 严重度本身不授予调度权。显式 Stop 与会话关闭仍优先，不因新错误结果重新放行。

本地队列接纳与 TaskManager 终态结算同一回调完成，不把投递放进无人等待的 detached task。显式取消普通 prompt 保留原有一次独立子任务结果续跑；取消正在执行的 continuation 不再次自动续跑，剩余结果留给后续用户输入。会话关闭撤销监听并排空任务，不允许迟到结果重启关闭的会话。此机制仅属于当前进程，不恢复旧执行或持久化唤醒义务。

同步接纳拒绝或 panic 时，owner 保留原结果、冻结路由和 delivery ID，由同一 ExecutionScope 的单一 worker 自动退避重试，不要求新用户输入。重试只重新接纳结果，不重新执行工具或模型；同一 ID 的相同载荷不重复入队或唤醒，冲突载荷明确拒绝。worker 使用弱 owner 引用，关闭 scope 撤销它；永久拒绝保留 pending，关闭排空如实报告未结清，不伪装成功。

用户输入、已批准的定时执行和后台结果续跑具有显式且不同的宿主准入来源；定时任务的审批许可不依赖后台结果的自动续跑开关，也不重新放行已被停止的被动续跑。运行请求的 MQ 消费语义不从可变 pending 标记推断。

MQ pending 标记是后续处理提示，不作为排队请求的准入锁。重复通知经 prompt lock、代际和队列复核收敛；队列已被消费的排队请求直接空跑返回，不调用模型，也不能阻断之后到达的新结果。续跑派发与宿主任务准入失败须记录会话身份及错误原因。

续跑在 prompt lock 内持有同一个 sessions 临界区，复核 epoch、closing、runtime、队列和 activation 后，同时提交 in-flight 与取消令牌。先到的用户输入使旧代际请求失效；已准入的续跑令牌可立即被 Stop 取消，不能在实际执行时换成新令牌。尚无执行令牌的 Stop 仍撤销排队代际并抑制激活。

## 3. 结果处理责任：入队、历史提交与请求覆盖

后台终态结果的处理责任由会话级 `AsyncResultMailbox` 持有；执行状态仍归 TaskManager。三种边界必须分开，不能用「队列已空」「摘要已生成」「底栏已隐藏」互相代替：

1. **入队**：投递方在 push 队列前 `accept(delivery_id, reminder)`。同一 ID 相同指纹幂等，不同内容明确冲突。此时状态为 Queued，不算模型可见历史，也不进入 Full 保护集合。
2. **历史提交**：Receive 成功写入或确认 canonical reminder 后 `mark_canonical_ready`。Ready 表示事实已在 transcript 中，但仍未被主模型响应覆盖。
3. **请求覆盖**：Reason 按最终请求实际投影的 ID 生成不可变 receipt；Act 只在响应有效写入且既有持久化 barrier 成功后 `cover_after_commit`。摘要、分类器等辅助模型调用不产生 receipt，也不确认消费。空响应、截断、断流、持久化失败均不覆盖。

未覆盖的 Ready／InFlight／Blocked／Suspended 结果受 Full Compact 保护：`flag_updates` 排除这些 ID，摘要请求不包含它们，最终模型视图在压缩后的历史／摘要之后按接收顺序重新投影一次，不改写 canonical ID、不重复落库。只剩 System 与受保护结果时返回明确 no-op；Covered 之后恢复普通历史压缩资格，不存在永久 pin。自动 Full、强制 Full、Smart 升级 Full 与手动 `/compact` 使用同一保护规则。

阶段失败把未覆盖结果转为 Blocked，并记录有界诊断（失败阶段 + 摘要，不随重试堆叠全文）；用户 Stop 转为 Suspended。两者都不进入自动续跑候选：失败记录不能自我激活，Stop 之后的新完成通知也不能绕过暂停。只有显式继续（用户新 prompt，或宿主允许的显式激活）才恢复 Ready。

该 mailbox 只存在于当前会话进程，不提供跨进程恢复保证：进程重启后不重建 mailbox、不扫描旧提醒，也不接管旧执行；当前进程内的处理责任跨 prompt 保留。

## 4. 旧执行与任务目录不恢复

不在 session/load/resume、新输入或进程重启时扫描旧 task owner、重建旧 invocation、接管旧 owner 或仅凭旧任务记录自动续跑 child。进入会话后按持久 `work_state` 新建运行的契约只由 [Session Durability](session-durability.md) 维护；这不恢复旧 TaskManager 或调用身份。缺少旧 callback/任务身份不写 Work quarantine，不阻塞新的普通执行。

历史状态可显示，但不是当前 running。重启后不保证外部后台结果再次送达；外部任务可能继续存在，显式工具查询或人工处理不等于恢复旧 Agent 执行。通用 MCP 任务的原始 task id 与 `taskIds` 通知订阅不持久化：重启后不重建 `subscriptions/listen`，也不知道旧 id 列表，`tasks/get` 只能由人工提供 id 显式调用。Workspace Shell 是例外：`client/workspace_watch.rs` 按 owner（直接发起会话 id）调用 `shell_task_list` 查询该会话仍存活的 Shell 任务并为它们新开 `tasks/get` 订阅观察，但它不重建旧连接、不补播停机期间的事件，也不恢复旧 Agent 执行。这是已文档化的跨进程缺口，不是待实现的恢复路径。

## 5. 取消与关闭

当前进程保留 Cascade/Independent 策略、取消 token、MCP owner 关闭顺序和有界排空。清理未结清明确报错，不假称已停止。会话释放只取消该会话 TaskManager 已登记的 external task 并等待 settled；不扫描未登记任务、不做 snapshot/close barrier，也不把「未发现任务」当作恢复证据。

取消本地后台 Agent 后，owner 的协作退出仍须交付原 task ID 的一次结果；这不是第二次 registry 终态，也不绕过父会话 Stop 或关闭。强制 abort 没有结果时不得伪造已完成清理。后台 resume 先完成资源认领移交再放行执行；放行前失败由资源认领 handle 恢复原记录，已运行后台的终态不能被前台终止声明覆盖。正常结束与 panic 均先收尾事件、hook 和会话状态，再交付 owner 终态；状态落库失败是可见失败。

显式会话关闭意图可以独立保存；它不保存旧 Agent 阶段或恢复任务目录。关闭历史会话不自动发现/接管其旧外部资源。

## 6. 当前进程执行链

当前实现由 child runner、宿主 execution 通知及 TUI lifecycle 共同履行以下契约。

- Child 的 bounded idle 只结束一次计算推进，不等于委派成果终态；存在未结任务时，当前进程必须仍有可响应取消和结果唤醒的执行责任方。结果留在直接发起 child 的队列，不转投根会话，也不建立持久恢复机制。
- Child 的事件转发失败是可见失败，不能让已退出的 worker 留在 Running；保留原失败原因，可靠接受一次终态后结算并释放当前运行登记。
- 内部 continuation 和定时审批具有明确的宿主交互身份；开始通知必须先于反向交互，结束通知只关闭相同身份的交互许可。用户输入身份不能隐式充当所有执行身份。
- Suspend 与恢复后的输出具有可判序的生命周期关系；陈旧终态和迟到提交失败不能清除其他会话或新执行的 loading、消息缓冲或交互许可。
- 输入回滚文本绑定其提交请求，不绑定当前显示的 execution；审批或内部续跑的终态不能删除或恢复另一个待执行请求的输入。只有 managed 输入的 Stop 携带 mailbox 票据身份，external execution 仍走宿主普通取消入口。
- 验证从完整行为出发：嵌套 child 晚到结果、forwarder 失败、内部续跑首步 HITL、空闲定时审批、suspend/wake 事件交错和跨会话迟到提交错误。

120 秒仍是一轮 RCRA 的 idle bound，不是 Task 工具的整任务 wall-clock timeout；child 另有 §7 的单次执行收尾窗口。当前进程的 child owner 保留结果消费责任，取消、关闭与累计语义迭代预算仍约束该执行。

## 7. Child 有界收尾

同一次 child 执行在首次 RCRA 推进结束且仍有任务或消息处理义务（active task、pending delivery、未消费 Required 结果）时启动唯一窗口，`D = t0 + HANDOFF_MAX_WAIT`（120 秒）。activity、结果到达、短暂空闲、任务新增和 loop 重入均不重置 D；同一 `ChildSettlementWindow` 由 loop、runner 与 sync wrapper 共用。显式新 run（resume）创建新窗口。

loop 在 cancel 检查后、Receive 前检查 D；Receive 之后、新语义迭代准入前再次检查，覆盖持久化等待跨过 D 的情况。Receive 无条件返回本轮已 canonical 提交、且本应驱动语义迭代的 Process 消息身份；loop 在判定 `SettlementDue` 或 HookStop 时统一登记为未推理义务，避免 Receive 内部到期检查与登记之间的 check-then-check 竞态。`SettlementDue` 同时携带已准入 Act 产生、尚未被 Reason 读取的 tool call 身份；这些结果只在 transcript，不在 MQ，runner 不能因任务/消息为空而判 Settled。D 前已准入的 Compact→Reason→Act 完整结算，不丢弃 tool-call/result 配对；D 后不再准入新迭代。settlement `select!` 使用 `sleep_until(D)`，不依赖 activity 恰好到来。到期以 `LoopResult::SettlementDue` 返回，不调用 turn cancel token，也不取消 Shell。

全部任务、投递与消息义务结清才是 `ChildRunOutcome::Settled`；否则返回带 child/execution、资源 owner、任务与消息引用、未推理 tool call 身份、canonical 消息 ID 的 `HandedOff`。`Failed` 保留原错误；若仍有资源义务则附残留 receipt。执行错误后交接写入失败返回 `HandoffFailed`：原错误与结构化 `handoff_persistence_failed`/`handoff_capability_unavailable`、冻结 receipt、history flush 附加失败同时保留。child 元数据写 Error（`child_tasks_handed_off`），父结果 success=false、timed_out=false，保留本轮已产生文本，不把未完成显示为成功或 Running。

轻量资源 owner 由父 `TaskManager` 持有，保留原 manager/MQ、会话级结果责任 mailbox、canonical 写入端口、冻结交接快照及执行准入；不保留计算 session、模型、StageContext 或旧事件总线。同进程显式 resume 复用 mailbox，新执行准入后恢复 Blocked/Suspended 责任；进程重启只加载历史，不重建旧 mailbox。handoff/resume/close 共用执行许可：`prepare_resume` 阻止并发 resume，`bind` 阻止 close 与 handoff 竞争，permit 在状态提交和旧 Stop/事件排空后释放。交接在 flush 后按稳定 ID 幂等 append，提交成功后才登记 receipt；失败显式报告并保留 pending 身份供重试。`has_unsettled_obligations` 计入 failure 与 pending receipt；未确认交接拒绝 acquire。close 先关闭真实资源；若存在未确认交接/执行失败，则保留 owner/binding、跳过消息结算并返回 Incomplete。取消认领在资源关闭后仍需写入 Cancelled，避免线程永久 Active；真实资源关闭失败则保留 Active。close 的 history flush 区分 writer 正常关闭与真实持久化失败：后者返回 Incomplete 并保留 owner/binding，不静默释放。
优雅退出（transport EOF）逐会话复用同一关闭结算：先关闭本会话派生的 dormant child 资源（`close_child_resources`），再关闭会话自身资源。child 的 MQ 行沿 `settle_retained_mq` 按原 delivery/未处理输入规则写入历史，不直接清空；Optional/Passive Info 不因 `has_required=false` 阻塞关闭。child 结算失败保留诊断并使退出报告 `Incomplete`，会话记录保留供重试，不把失败当作已关闭。
终态停驻的 child 注销 MCP 订阅广播的收件人，只翻注册位；binding、owner、queue 与停驻前已积压的 MQ 行保留，订阅广播（含 `git_watch` 等 passive 通知）不再投递，resume 装配重新注册后按正常 Receive 消费。`HandedOff` 仍可能由交接 wrapper 消费，不注销。

sync wrapper 只在收到已提交 receipt 后 detach；无父投递宿主时等待 typed outcome 并同步返回未完成，不制造幽灵任务。父结果投递失败由 registry `pending_deliveries` 的单一 retry worker 接管，wrapper 释放完整 child session，不再自建轮询；重试成功回执清除此前的 delivery 失败记录。background 与 sync 一致：事件排空失败进入执行 permit，阻止新 run 准入，而不只是改写结果文本。执行/交接已失败后的 history flush 失败不得把 `HandoffFailed` 替换成无 receipt 的 `Failed`；保留原错误、结构化提交失败与冻结身份，并把 flush 失败附加到结构化失败供父级诊断。

截止后的结果仍投直接 child 的 MQ；不隐式复活旧执行。新的模型分析需要显式 `Agent(resume_thread_id, prompt)`，这是长任务超过窗口的已接受代价。旧执行的 ContinueCurrentRun 控制消息在新 run 中被抑制；旧 Stop 绑定产生它的执行身份，在新执行中同样按过期控制消息抑制，不终止新 run。同一执行内的 Stop 仍经 Receive 唯一退出口生效；主会话映射为正常结束，子 Agent 由 runner 完成未推理义务交接。没有执行事实的 legacy/测试适配器由 `enqueue_stop_intent` 回退 `passive()`（保持旧语义）；生产 v2 适配器恒有执行绑定。

不 resume 而关闭时，owner 先阻断 resume，取消/结清真实资源，再由非模型路径将停驻 MQ 中的终态按原 delivery ID 写入 child canonical；其他未处理输入记录为 `child_retained_input_unprocessed`，不静默清空。失败保留可查询 owner 并返回 Incomplete，不释放 binding，不宣称 Closed。

不新增 DB 表、持久状态枚举或 ACK 账本；不扩张 late result 即时落库保证。进程重启仅加载已保存历史，不恢复旧执行或尚未持久化的内存结果。

## 8. 验收

覆盖当前任务结果/进度/取消、父子消息路由与展示身份、连接关闭失败和新输入处理。覆盖历史加载不触发任务发现或旧副作用；本任务目录不验收旧执行恢复、永久 terminal ACK 和跨进程处理义务；按工作意图建立新运行的验收归 Session Durability。

Child 收尾回归使用 paused-time：永久 Working 无通知、activity/任务新增不重置 D、D 前/后/同刻完成、task 终态但结果未消费、Receive 跨 D、已准入 Act 完成、预算/HookStop、cancel 与 D 同刻、sync/bg × 新建/resume、父注册竞争、交接/状态写失败、late result 后 resume、close 消息结算、A→B→C 归属。真实进程组（父 `sh` + 子 `sleep`）与输出管道清理的回归见 `real_blocking_shell_tree_survives_deadline_then_cancel_cleans_tree`；TUI 手测与真实 MCP wire 按仓库 testing 规范验收。

TUI 后台验收使用隔离 HOME、真实二进制与本地模型重放：只提交一次用户输入，核对当前 canonical reminder、直接父会话后续模型请求及回答、child 终态和重复投递。验收只读取当前 threads/messages，不依赖持久执行账本。
