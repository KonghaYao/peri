# Coordinator 与内嵌 Board

> 状态为本地工作区的现行设计。验收范围见[验证记录](../verification/board-dogfood.md)。

主 Agent 负责理解要求、派工、处理分歧和最终交付。Board 保存项目成员、工作、依赖与讨论。ACP 宿主负责在可用的执行环境里启动 Agent、续租和回传结果。三者沿同一条 builtin MCP 链路协作。

## 从一次用户请求开始

例如用户要求根据现有技能编写 `.claude/README.md`，并独立核对每条说明。

1. Coordinator 确认交付物、允许写入的路径和验收标准。可以直接答复的问题无需派工。需要调查时先看 `BoardStatus`，避免重复派发已有工作。
2. 需要长期负责人时用 `BoardMembers` 注册员工。提交带稳定 `requestId` 的 `BoardPlan`，将调查、写入、只读验收分别列为有依赖的任务。发布回执中的 ID 可供追问和调整。
3. 包内先检查完整依赖图，再发布计划。宿主消费已发布的就绪任务，取得租约后才启动执行。Coordinator 可以结束本轮推理，宿主按事件推进。等待中的 Board 工作会抑制 Goal 的自动续跑。
4. 执行者回报证据。独立验收的输入必须是待交付的实际版本。若有误，保持验收阻塞，新增修复任务，更新验收的**完整**前置集合，再解阻重验。下游集成依赖验收任务。
5. 阻塞、失败、取消或计划全部完成时，宿主向负责会话投递摘要。Coordinator 根据最新用户要求复查产物、证据和未覆盖项，再交付或补派任务。缺少直接验收的产物会出现在汇总中。

### 计划示例

先向 `BoardMembers` 发送 `{"action":"add","profile":"alice"}`。以下是一次 `BoardPlan` 的参数，工具发现使用 `mcp__peri__BoardPlan`。

```json
{
  "channel": "work/skills",
  "requestId": "skills-readme-v1",
  "tasks": [
    {
      "key": "inventory",
      "text": "只读盘点 .claude/skills/ 的有效技能和触发条件。回报目录与原文引用。",
      "labels": {"kind": "research"}
    },
    {
      "key": "write",
      "for": "alice",
      "needs": [{"key": "inventory"}],
      "text": "只改 .claude/README.md。逐项说明职责和协作顺序，附变更依据。"
    },
    {
      "key": "check",
      "needs": [{"key": "write"}],
      "text": "独立逐项比对 README 和技能定义。全部准确才通过，否则指明错漏及出处。",
      "labels": {"kind": "review"}
    }
  ]
}
```

`{"key":"write"}` 引用本次计划的局部键。字符串依赖引用已发布任务的真实 ID。每项最多 20 个直接依赖。相同会话下重试使用相同请求号、频道与任务内容，更改内容须换请求号。

## 边界与准入

`coordinator-v1` 默认关闭。通过 `/config` 开启后新建本地会话。装配按[冻结策略](05-beta-flags.md)选择 Coordinator 并停用 TodoWrite。普通会话保留独立 Agent、Workflow 与原有工具策略。Goal 记录会话继续意图，后台任务记录执行，Board 管理项目工作。

| 层 | 职责和约束 |
| --- | --- |
| [中间件](../../peri-middlewares/src/coordinator/mod.rs) | 在最终工具面、发现索引和调用目标使用同一过滤规则。主 Agent 保留澄清、上下文、技能与工具代理，只能通过本地 Goal 和受信 Board 进行目标管理与派工。禁止直接委派 Agent、Workflow、监控和同名外部 MCP。 |
| [声明与路由](23-mcp-builtin-routing.md) | builtin `peri` 的 `board` 依赖 `workspace`。Child 和 Workflow 均不继承。服务端核对发起会话，人类请求和消费者各由宿主绑定独立的元数据，工具参数无权选择身份。 |
| [Board 包](../../mcp-packages/board/src) | `peri-mcp-board` 通过 Cargo Git tag [rs-board v0.91.0](https://github.com/KonghaYao/rs-board/tree/v0.91.0) 的 `local` 功能内嵌运行，并用[固定补丁](../../patches/README.md)解除结果、原因与线程回复的长度限制（不改表结构或 wire 格式，任务说明仍限 10k UTF-16 单位、取消原因仍限 1000）。宿主给出已确认的本地根和会话，对人类经 ACP `board/reply` 提交的回复正文不另设长度上限，只校验非空与无 NUL。同一台机器上同一系统用户的所有工作区共用 `~/.peri/board.sqlite`，由宿主按规范化根路径绑定逻辑 Board。执行按计划所属会话投递。包内 `window.rs` 提供同机窗口诊断槽位与 `(board, session)` 唤醒文件锁原语。 |
| [ACP 消费者](../../peri-acp/src/host/board_consumer.rs) | 同会话窗口按唤醒所有权分为 Owner、Observer 或显式降级 `LegacyWakeAll`：Owner 订阅 `board://changes` 并读取初始快照，直接以基线快照扫描认领；Observer 只订阅并刷新 `board/changed`，不轮询、认领、投递、续租或启动模型执行，收到失效信号与 5 秒 RESCAN 时重试接管。没有本地 readiness、`BoardConsumerReady` 握手或就绪门，已连接视图即可规划与认领（服务端保留会话数据作用域）。`board://changes` 是失效信号（本进程写入与其它进程提交都触发），每次收到即重查 `BoardPoll`；5 秒 RESCAN 兜底漏信号，断流重连重建基线且不重启在飞认领。Board contractor 作为父会话后台子运行（`SubagentStarted`/`SubagentStopped` 与 child origin）出现在主 Agent 任务面板。 |
| [TUI](../../peri-tui/src/kit/board) | 只消费 ACP 视图和受限操作。数据和密钥留在包与宿主边界内。 |

项目协作能力延续 F-EXT-017，原来的双层卡片文件、快照端点与独立面板退役。已有文件保留在原处，系统不导入、改写或继续调度这些记录。旧协调模式快照缺少匹配的协议绑定，恢复时只查看历史，执行需新建会话。无冻结快照的旧会话按普通会话恢复，不因当前 `coordinator-v1` 开关启用 Coordinator/Board；新会话仍按当前配置。启用新模式前请核实旧任务的实际执行和交付情况。

## 单机存储与并发

[存储适配器](../../mcp-packages/board/src/storage.rs) 实现 rs-board 的 `Backend` 和 `BoardTx`，将快照、事件、计划、认领凭证、成员、订阅游标、投递回执与长结果保存在一个 SQLite 主文件。库格式为 v2：`application_id = 0x5045_5242`（`PERB`）、`user_version = 2`，`boards` 精确为 `boards(board_id TEXT PRIMARY KEY) STRICT`，无 owner 列或过渡对象；其余 8 张表与既有索引形状不变（含 `peri_live_attempt` 唯一部分索引）。运行时 SQLite 管理 `-wal`、`-shm` 辅助文件；数据库要求私有常规文件、`synchronous=FULL`、`foreign_keys=ON` 与 WAL。打开 v1 文件时先校验精确旧形状，再用 SQLite Backup API 生成私有可恢复备份 `board.sqlite.v1.bak`（切到 DELETE 日志模式），在单个 IMMEDIATE 写事务中以 `foreign_keys=OFF` 重建 `boards`，校验 v2 形状、9 表行数、事件一致性、外键与 `integrity_check` 后写入 `user_version=2` 提交；失败回滚并保留 v1 与备份（备份失败不写原库），并发打开者只触发一次迁移。旧二进制只识别 `(PERB, 1)`，对 v2 明确报 `unsupported Peri Board database format`。旧的分项目目录不扫描、不导入、不删除；无法识别或形状不完整的库拒绝打开。

工作区根路径规范化后取 SHA-256 作为 `board_id`。该值由宿主确定，所有持久化主键和外键都包含项目范围。同一台机器上的每个 Peri 进程直接共享 `~/.peri/board.sqlite`；进程内同一数据库路径与项目共用一个工作实例，没有项目级 owner 租约、独占调度进程或本地 readiness 门，多个进程和会话可以同时连接同一项目。不同项目可以并行执行，SQLite 写事务串行，模型和外部工具在事务外运行。

任务认领租期为 120 秒，宿主按租期的 1/3 续租。每次认领写入 `peri_attempt`，`peri_live_attempt` 唯一部分索引保证同一 `(board_id, task_id)` 至多存在一个未结束尝试；并发竞争只有一个 epoch 获胜，失败方按 `claim_lost` 退出且不产生第二个 live attempt。续租回复须显式 `active=true` 且 taskId、epoch 与本次认领一致；`active=false`、缺失或类型不符、字段不匹配都按续租未确认停止执行，未结算的尝试回填阻塞。`claim_lost` 或租约从快照消失即围栏本次尝试，不再结算结果。过期租约由轮询对账把匹配的未结算尝试记为 `canceled` 并阻塞任务，须核实已发生的副作用并显式解阻后，才能以新 epoch 认领。会话执行权与任务的 epoch 分开校验。进程正常关闭只关闭自身视图，异常退出不留下项目租约；未结算的任务租约仍受续租、快照与 reconcile 约束，新进程可直接规划或认领其它任务，但不能绕过既有尝试的租约或阻塞状态。

命令通过 `EmbeddedBoard::transact` 与项目私表共用事务。写事务只在获取 `BEGIN IMMEDIATE` 阶段对 `SQLITE_BUSY`/`SQLITE_LOCKED` 做有界退避重试（最多 3 次），耗尽返回独立 `board_busy` 错误；回调一旦开始以及提交失败都不盲目重放，调用方须按原请求、认领或投递 ID 重试。认领与凭证一起写入。结算时，完整结果、线程证据、任务状态、获准的后续调研和回执一起提交。提交失败不发布缓存或成功通知。丢失响应时，按原请求与认领标识重试，相同输入返回原回执，冲突输入拒绝。订阅匹配先与游标和待投递引用一起保存，再向 SDK 确认。员工的原生答复与投递确认一起提交。

外部投递是至少一次（at-least-once）：确认丢失会以同一投递 ID 重投，投递表以 `(board_id, session_id, delivery_id)` 去重，员工答复使用固定消息 ID `answer:<delivery_id>`，非所属会话的确认被拒绝，已确认投递不会重放答复。多个进程共享数据库时，同一任务或投递可能被多个进程重复观察与轮询；任务执行唯一性只由任务认领租约、epoch 与 `peri_live_attempt` 裁决，投递答复以持久回执与固定消息 ID 保持幂等。`board://changes` 与进程内 `board_pending`/答复预留、`board/changed` 都是本进程或会话的失效与外层提示，不跨进程共享、不构成排他消费；跨进程提交由各进程自身 `PRAGMA data_version` 短轮询发现并转为本地更新信号，`data_version` 仅作失效信号，不替代 revision/CAS、租约或游标。

### 同机多窗口与唤醒所有权

同一会话可能在同机多个窗口或进程中打开。每个宿主窗口持有一个运行期窗口身份（UUIDv7 `WindowIdentity`），按 `(data dir, board_id)` 获取诊断槽位 `1..=64` 的非阻塞文件锁 `<data>/board-windows/<safe board_id>/slot-<n>.lock`；锁元数据（`kind`、`instanceId`、`slot`、`pid`、`startedAt`）只作诊断，不作为所有权依据。槽位获取失败或耗尽时显式告警并退回槽位 0，不阻塞会话准入。

同一 `(data dir, board_id, session)` 的唤醒归属由独立非阻塞独占 OS 文件锁 `<data>/board-wake/<safe board_id>/<safe session>.lock` 裁决：首次锁定成功为唯一 Owner；锁被占用（`WouldBlock`）为 Observer。锁文件保留不删，不按文件是否存在判断归属；进程正常退出或崩溃后由内核释放锁。不同会话互不影响。宿主正常停止时先取消并等待 consumer 排空（含在飞任务与交付确认），再释放唤醒锁；consumer 启动失败也释放锁。

Observer 只建立 `board://changes` 订阅并刷新界面 `board/changed`：不发起 `BoardPoll`、`BoardClaim`、`BoardDeliveryAck`、`BoardRenew`、`BoardResult` 或 `BoardRelease`，不启动模型轮次。每次界面失效信号与 5 秒 RESCAN tick 都会重试唤醒锁；取得 Owner 后立即执行一次完整基线 `BoardPoll` 与扫描，接管上界为 RESCAN 加调度余量。断流重连保持 `Reconnect::Keep`：Owner 重建基线且不重启在飞认领，Observer 只重新订阅。既有持久投递仍按至少一次语义，以投递 ID 去重与固定消息 ID `answer:<delivery_id>` 保持幂等。

锁目录、权限或 I/O 失败时显式告警并进入 `LegacyWakeAll`（保留旧版每窗口完整轮询与认领行为），状态可由 `BoardWake::role()` 与 `is_degraded()` 观测，不阻塞准入。旧版本窗口不参与该文件锁；与新窗口并行时仍按旧语义各自轮询，任务执行唯一性继续由既有任务租约、epoch 与投递幂等约束。该机制依赖同机本地文件系统的 OS 文件锁，不提供跨机器或网络文件系统协调；数据库 schema v2、`BoardPoll`/`BoardClaim`/`BoardDeliveryAck`/`BoardRenew`/`board://changes` wire 字段与 TUI 展示不变。路径中的 `board_id` 与 `session` 经安全组件编码（仅保留 ASCII 字母数字、`-`、`_`，其余百分号编码，空值 `%00`，超长截断加 SHA-256 后缀），私有锁目录拒绝符号链接。

## 主 Agent 的六个工具

用 `ToolSearch` 检索 `mcp__peri__` 前缀的名称，按返回的 schema 经 `ToolInvoke` 调用。只读查看走 `BoardStatus`。其余五个工具按默认敏感操作规则走权限检查。

| Wire 名 | 操作 |
| --- | --- |
| `BoardPlan` | 发布任务、依赖、分配对象和标签。计划回执只确认发布。 |
| `BoardStatus` | 读取 `summary`、`tasks`、`thread`、`members`、`inbox`、`result`。`summary` 返回各状态完整计数与最多 6 条活动异常任务（按 failed、blocked、claimed 排序），完整列表使用 `tasks`。任务结果与线程证据按自由长度完整保存，不截断。`tasks` 的 `planId` 筛选限定在当前会话。讨论需要 `taskId`。仅所属 Coordinator 可凭 `taskId` 和 `epoch` 分页读取已结算尝试的存储原文；分页只是传输与读取方式。 |
| `BoardControl` | `assign`、`block`、`unblock`、`reopen`、`cancel`、`needs` 调整任务。`pause` 和 `resume` 控制所属计划的新派工；暂停只阻止新派工，异常与完成通知仍会投递。`cancelPlan` 取消所属计划的未完成任务，保留已完成项并停止后续派工。 |
| `BoardMembers` | `add`、`remove`、`list` 管理持久员工。移除前移交未完工作和问题。 |
| `BoardMessage` | 向指定任务回复，可提及登记员工。重试沿用 requestId。回复正文按自由长度保存，仅拒绝空白与 NUL。 |
| `BoardReport` | 在指定任务留下证据。追加证据不改变租约结算。 |

## 同一执行器的两种协作方式

**Swarm** 按任务并行处理可独立交付的工作。未指派的任务默认使用外包，身份绑定任务与本次尝试。外包没有下一单入口。重新执行须由宿主取得新的授权。**Factory** 保留员工和项目讨论。员工可被指定，也可从标注 `employment=employee` 的工作中选取。空闲员工无需常驻推理。人类或 Coordinator 在任务讨论中显式提及员工，可以在完工后触发答复。引用证据、机器回报不会递归唤醒团队。

当前跨任务连续性依靠员工身份、讨论与交付记录。宿主为执行创建独立上下文，追问携带任务、结果与相关历史。会话历史不能作为启动旧外包的凭据。子执行不持有 Board 管理工具；宿主为每个 worker run 动态注入 BoardSubmit 协议工具，只用于提交本次结果。主 Agent 可在非验收员工任务中显式设置 `labels.delegate=research`。员工结算完成时可经 BoardSubmit（或兼容的 JSON 最终消息）附加 `"followUps":[{"target":"self","text":"核对引用"},{"target":"contractor","text":"核对版本"}]`。宿主与 Board 对目标、数量和权限分别复核，最多 4 项，每项限 500 个字符。原任务完成后，包按原计划、原频道和同一尝试的幂等标识批量创建只读任务。指定本人时保留指派关系，仍需通过正常容量检查与认领。调研任务不继承再次派工权。其他工作经主 Agent 决策。

员工在 `BoardMembers` 注册后，可通过 `{"action":"watch","profile":"alice","channel":"work/skills"}` 订阅一个精确频道的非定向讨论，`unwatch` 取消。事件游标、成员收件箱和主体 Watcher 分别补读，同一条消息按目标去重。接纳持久化后才确认匹配。主 Agent 可用 `BoardMessage` 向指定任务中的现有员工发送一次定时提及，`delaySeconds` 在 1 到 604800 之间。项目需有活动的本地会话才能处理到期事件。历史答疑占用对应员工的执行名额，不阻断其他员工的并行工作。

派工使用 rs-board 的指派、任务池、标签、依赖、事件与按 ID 认领。包在认领时复核发布状态、所属会话、成员、资源和租约。优先已指派工作，未指派工作按策略选取成员。`kind` 只决定执行类型与工具面，不参与读写并发判定：`investigation`、`research`、`review`、`verification` 使用只读工具面，`implementation` 及其他未识别的 `kind` 使用完整工具集。语言等说明标签供计划使用。一次 `BoardPlan` 发布的无依赖任务由宿主在同一轮扫描中依次认领并并发执行；同一员工一次处理一项领取工作，非空同名 `resource` 互斥，项目最多 16 个外包，宿主本地上限 16 个运行中任务。

## 结算、恢复与规模

- **批量发布**。按依赖拓扑排序，每批最多 100 项。100 个模块分 5 组，每组有 20 项实施、20 项独立验证和 1 项组内汇总。最后的总验收依赖 5 个汇总，共 206 项，实际写为 100、100、6 三批。每批有幂等标识，跨批改用真实 ID。所有批次和计划回执同事务提交。任一批次失败则整份回滚，中断后可以原请求重试。
- **执行与权限**。宿主独占认领、续租、释放和结果回填，绑定 taskId、claimId 与 epoch。只读 `kind`（`investigation`、`research`、`review`、`verification`）使用 Read、Glob、Grep，不再作为读者参与并发调度。实现任务（`implementation` 及未识别的 `kind`）继承普通 subagent 的完整工具集（含 Edit、Write 与 Bash），可按会话权限与 MetaHarness 运行测试和提交，不再额外收窄工具白名单。子执行仍不持有 Board 管理工具或二次委派能力；宿主为每次 worker run 注入的 BoardSubmit 是执行协议工具，不属于 Board 管理工具，在只读 `kind` 下同样可用。
- **结果**。宿主为每个 worker run 注入 BoardSubmit 协议工具。模型调用时只提供 `status`、`result` 与可选 `followUps`，宿主以当前认领回填 taskId、epoch、claimId 与 runId 调用 BoardResult；Board 校验租约、epoch 与幂等后结算并返回确认，确认后宿主结束本次 worker run。状态为 `completed`、`blocked` 或 `failed`。独立验收通过需回报 `PASS ` 加具体证据。不再仅因最终输出缺少结构化结果判阻塞：宿主兼容 JSON 最终消息，否则把最终文本作为 `completed` 证据（空文本按 `failed` 处理）。结果按自由长度保存，不截断，也不生成摘要标记。任务结果和线程证据记录去除首尾空白（`trim`）后的完整文本；原文超过 1000 个 UTF-16 单位时，另将未裁剪的原始 UTF-8 字节写入 `peri_result`，供长结果分页读取。若写入失败，本次结算整体回滚。所属 Coordinator 使用 `BoardStatus(view="result", taskId, epoch)` 读取首段，后续沿用相同参数并传回 `cursor`。每页重新验证会话与结算状态，按 UTF-8 字符边界返回最多 8192 字节的 `result`，空游标表示结束；分页只用于传输与读取，任务结果与线程证据始终保存完整文本。BoardSubmit 提交与最终文本回退都经 BoardResult 走同一规则。宿主投递提醒受 SystemReminder 消息体上限约束：结果或原因无法完整嵌入提醒时，提醒正文改用完整文本指针（失败为 `BoardStatus view=result taskId=... epoch=...`，其他状态为 `BoardStatus view=thread taskId=...`），不嵌入截断后的结果正文；短结果保持原提醒格式。负责实施的员工不能直接验收同一前置任务。
- **不确定状态**。丢失租约的旧执行无权结算。认领过期、执行中断或写入结果未知时先核查已有副作用，必要时阻塞工作，再显式解阻。仅失败任务可重开。保留原始失败、修复任务与复验记录，避免直接重做有副作用的工作。
- **投递**。外部投递为至少一次（at-least-once），宿主按投递 ID 确认并按 ID 去重，断流时依靠持久游标和回执对账；跨进程重复轮询或丢失确认不会重复派工，已确认投递不会重放答复。投递正文超过提醒消息体上限时，Board 与宿主只发送完整文本指针并在投递提醒中保持校验通过，不因超长正文反复重试；投递 ID 仍按完整内容计算。浏览收件箱不替员工读信。停止消费者时取消子执行并关闭该会话的绑定。事件重放和程序崩溃需分别验证。

## 界面

主对话、待发送队列、Board、输入框和状态栏依次排列（待发送队列为空时隐藏）。点击标题任意位置展开或收起，收起只请求摘要。标题行显示任务总数与非零状态计数，收起时优先保留阻塞与进行中；宽度不足时这两项改用与任务行一致的图标、数字和配色，不被其他计数挤掉；标题计数配色由任务状态映射同源派生。收起且终端高度足够（不少于 14 行）时，在标题下最多显示 6 条活动异常任务行，顺序同展开列表的状态排序（失败、阻塞、进行中）；可领取、等待、已完成与已取消只保留在计数中。收起行与展开任务行共用状态图标、状态名和语义配色，任务标题使用同源配色，点击任一行只定位该任务，不触发选中或依赖交互；高度由 `board::height` 单点计算并被布局与 BoardPanel 共用；输入区预算先扣除状态栏、底部区域与 transcript 最低 3 行，Board 预算再扣除 composer 最低 3 行，空间不足时 Board 高度为 0 并让位（如 40×8 不渲染标题行），仍有剩余预算的较矮终端（如 40×12）按可用高度截断，收起态只保留标题行与计数、展开态只显示标题与预算内内容行；空、全完成或请求失败时也不生成空行。展开后按需查看任务、成员与收件箱；任务列表点击列头切换按状态或编号排序，任务详情只展示活动日志，不展示讨论；活动日志中的任务说明、原因与结果压成单行摘要（超宽截断加省略号），标题与任务列表之间保留一行间隔，折叠时不占额外行；省略号只是界面宽度折叠，不改变已保存的完整文本。无独立命令或快捷键。界面通过 ACP 的 `board/summary`、`board/tasks`、`board/members`、`board/inbox` 提供查询，`board/changed` 提示刷新。界面人类操作限 `board/unblock`、`board/reopen`。切换会话或缩放后应使用新的数据与鼠标命中范围。

[验收清单](../verification/board-dogfood.md) · [架构](01-architecture.md) · [设计目录](README.md)
