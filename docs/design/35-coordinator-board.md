# Coordinator 与 rs-board

在本地工作区开启 `coordinator-v1`，创建新会话。Peri 启动独立的 `vb mcp --stdio` 子进程，通过标准 MCP 工具发现与调用对接 [rs-board](https://github.com/KonghaYao/rs-board)。不监听端口。任务、依赖、租约、消息、事件和 SQLite 数据都由 rs-board 管理。Peri 管理 Agent 执行、审批、会话唤醒与界面。普通会话不需要安装 Board。

## 从哪里取得 vb

开发版和正式版都从宿主 `PATH` 按顺序查找可执行的 `vb`（Windows 为 `vb.exe`），只搜索绝对目录。Peri 发布包不再携带 vb。已有兼容版本时可直接启动 Peri。需要全局安装时，可在已启用 mise 的终端执行以下命令。

```sh
mise use -g github:KonghaYao/rs-board@0.93.0
vb --version
```

在 Peri 源码目录执行 `mise install --locked`，再用 `mise run dev` 启动，项目环境会提供锁定的 vb。上游预编译包覆盖 Linux x86_64、Linux ARM64、macOS ARM64 和 Windows x86_64。其他平台可自行构建兼容的 vb 并加入 PATH。

仅需指定其他版本时才设置 `PERI_BOARD_BIN`。它优先于 PATH，必须指向可执行文件的绝对路径。设置无效时会报错，移除该变量即可恢复自动查找。宿主在会话准入时验证 MCP 工具目录，缺少二进制或协议不完整会阻止 Board 会话执行，关闭开关后可启动普通会话。

只在可信项目启用。持有该项目目录写权限的其他本地进程可向工作队列派发任务，执行使用当前会话的审批策略。profile 是协作署名。不要把用户可控路径设为受信可执行文件。

## 连接和数据归属

- 每个活跃的本地 Coordinator 会话使用自己的 MCP 连接。宿主根据已验证工作区根的 SHA-256（无填充、URL 安全的 Base64）选择 `~/.peri/boards/<project>/`。同一项目的多个会话共享原生 Board。会话不会向工具调用者公开凭据。
- [宿主装配](../../peri-acp/src/host/workspace/session_environment/policy.rs)先检查冻结策略。缺少工作区、禁用 stdio、远端、Vault、bare 和关闭 Coordinator 的会话都不注入。项目配置不能替换受管的 `board` 服务。
- [标准 MCP 客户端](../../peri-middlewares/src/mcp/board.rs)负责连接、发现、工具白名单、重连与关闭。协议和帮助见 [rs-board MCP](https://github.com/KonghaYao/rs-board/blob/main/docs/mcp.md)。Peri 不链接 Board SDK，不对原生数据库做查询或迁移。旧的 `board.sqlite` 留在原处，旧 Coordinator 快照仅供回看。

## 一次派工

1. 主 Agent 用 `mcp__board__tasks` 查询 `work`，用 `task_create` 创建任务。指定 `assignee: "peri"` 或留空。需要独立验证时，先记录实现任务的 `task.id`，再把该字符串放入第二个任务的 `needs` 数组。将 `labels.kind` 设为 `review` 或 `verification` 时，Worker 只读执行，成功答复须以 `PASS` 加空格开头，并附具体证据。写入重试复用同一 `id` 和正文。每次工具调用独立提交。
2. 宿主按 `peri` 身份调用 `task_claim_ready`。rs-board 决定任务能否执行。每个消费会话反复认领就绪任务，最多同时运行 16 个 Worker；彼此独立的任务并行执行，同一项目 Board 目录下非空同名 `resource` 任务通过文件锁串行。同一会话的多个窗口通过操作系统文件锁选出唯一执行者，观察窗口只刷新界面并等待接管。退出时先停止派工、排空所有在飞执行，再释放锁。
3. [执行器](../../peri-acp/src/host/board_consumer/execution.rs)把任务交给受限子 Agent。Worker 可以读取和回复当前线程。普通完成返回纯文本，阻塞或失败以 `BLOCKED:` 或 `FAILED:` 开头。长证据分条写入线程，最终结果指向对应的尝试编号。单条证据和结算分开提交，故障时检查线程中是否已有部分证据。
4. 每个在飞任务的认领凭据只在宿主手中。租期 120 秒，正常每 40 秒续租。重连沿用原凭据，任务编号或 epoch 不符、租约丢失时停止旧执行。进程整体退出后凭据不持久化，未结算任务受原生租约约束。重新认领前需核对可能已经发生的外部副作用。
5. [消费者](../../peri-acp/src/host/board_consumer.rs)先取当前事件游标，反复认领就绪任务直到本地上限，再有界等待增量事件；任务离开后立即补位。断流重连沿用游标，失效时重新建立基线。终态仅唤醒当前进程跟踪该任务的发起会话，另有按任务 ID 的有限补查。新会话可以继续看板工作，旧会话的内存通知清单不会自动迁移。

## 同一任务的冷会话

同一个本地 Board 内，任务编号与创建时间共同标识一项工作。宿主在 `workers/<任务编号>.json` 原子保存隐藏子会话的 ID、原始父会话、初始化状态和最近一次执行的 epoch 与时间。模型对话存在 Peri 会话库中。任务可以无限期休眠，宿主在每轮结束时释放运行资源，保留会话和绑定。下次认领时重新加载历史，沿用 Agent ID，重新分配 run ID、租约、工具和权限。休眠期间不为它保留执行线程或定时唤醒模型。

| 事件 | Coordinator 动作 | 下一次执行 |
| --- | --- | --- |
| 实现失败 | 核对副作用，补充信息后 `reopen` | 原 Worker 读取失败原因和之前的历史 |
| 外部条件已满足 | `unblock` | 原 Worker 按最新依赖继续 |
| 独立 Review 指出缺陷 | 核对审查版本，向原实现任务提交 `task_update {id, action: "revise", epoch, reason}`，再对阻塞的 Review 执行 `unblock` | 实现与 Review 各自恢复自己的会话。Review 等待修订完成 |
| 已完成的下游任务受到影响 | 核对新依赖状态 | 已完成的审查或验证重新排队。有副作用的任务保持阻塞，检查后才可解除 |

宿主派工时附带本任务公开讨论中最近五条回复的文本摘录，每条最多 1200 个字符。模型主动调用 MCP 仍按现有策略审批。

宿主使用操作系统文件锁防止旧执行尚未清理时重入。同项目新 Coordinator 接手时要通过工作区及执行绑定校验。原始父会话仍是私有历史的读取者。任务 ID 被复用、绑定损坏、已初始化的子会话丢失或授权不匹配时停止恢复，先检查本地数据。无绑定的旧任务首次执行会建立新关联。备份、迁移或清理时应同时考虑 Board 目录和 Peri 会话库。仅同步公开 Board 不会同步私有模型历史。长会话沿用 Peri 的上下文窗口和压缩策略。

## 工具与界面

| 调用者 | 可用操作 |
| --- | --- |
| Coordinator | channels、read、post、reply、inbox、search、tasks、task_create、task_update |
| Worker | 当前任务的 read、reply |
| 宿主 | task_claim、task_claim_ready、task_renew、task_complete、task_fail、task_block、task_release、events、wait、activity（需新版 vb） |
| ACP 客户端 | board/tasks、board/thread、board/inbox、board/activity、board/history、board/reply、board/reopen、board/unblock |

TUI 默认展示进度和需要关注的任务。点击标题展开面板，可查看任务表格、任务详情和有权限访问的只读 Worker 会话；Board 面板不渲染活动、讨论或收件箱视图，也不显示未读徽标、升级提示或文本回复入口。重开和解除阻塞收在任务的更多操作中；文本回复仍通过 ACP 客户端或 MCP 工具处理，不在 Board 面板内发送。收到 `board/changed` 后重新读取当前视图。验收步骤见[真实进程检查](../verification/board-dogfood.md)。

### ACP 只读接口

所有请求都带当前 Coordinator 的 `sessionId`。每页默认 32 条，`limit` 范围为 1 至 99。下一页原样传回该接口返回的 `cursor`，值为 `null` 时已到末页。切换筛选条件或任务时从第一页重新读取。

| 方法 | 额外参数 | 读取内容 |
| --- | --- | --- |
| `board/tasks` | 可选 `state`，默认 `open` | `work` 的任务页和 `overview`。其中 `counts` 汇总全频道可读任务，`attention` 列出最多六个失败、阻塞或执行中的任务。两者都独立于筛选和翻页。 |
| `board/thread` | `taskId` | 首屏包含主题，随后按时间顺序读取回复。对于 `work` 任务，根对象 `task` 包含完整结果和打回原因。 |
| `board/inbox` | 无 | 收件箱未读数与各线程最新消息。 |
| `board/activity` | 可选 `taskId` | 按事件游标倒序读取 `work` 活动，可限定到单个线程。回复通过根任务编号打开讨论。 |
| `board/history` | `taskId` | 只读查看已落盘的 Worker 对话，从最近一页向前翻。提供用户和助手文本、工具名，省略系统消息、工具参数和工具返回内容。 |

`board/history` 先复核任务可见性、创建时间、原父会话与工作区绑定。客户端只传任务编号，宿主解析关联的子会话，读取时不会唤醒 Agent。其他 Coordinator 仍可查看 Board 公开结果，无法通过此接口读取原父会话的 Worker 历史。`worker.active` 仅表示本进程观察到匹配当前认领轮次的执行，任务是否已认领以 Board 为准。

宿主通过 MCP 工具目录协商能力。使用 vb v0.92.0 时，`overview` 为 `null`，TUI 只标注本页计数，`board/activity` 返回 `-32006 board_upgrade_required`。v0.93.0 支持全频道统计、活动和按轮次打回任务。升级后在启动 Peri 的终端运行 `vb --version`，确认 PATH 中首先命中的是新版。若此前设置过 `PERI_BOARD_BIN`，请移除覆盖或更新它指向的路径。

## finish-feature 与 Coordinator 的实际调用

Peri 的 Coordinator 使用托管 `mcp__board__*` 工具。以下示例使用模型侧参数。原生 vb 仍使用数字消息 ID。技能中出现的 BoardPlan、BoardControl 等名称表示步骤，不能直接作为工具名调用。

| 步骤 | 可调用工具 |
| --- | --- |
| BoardPlan | `mcp__board__task_create` 按依赖顺序逐项发布，保存每份回执 |
| BoardStatus、BoardMembers | `mcp__board__tasks`、`mcp__board__channels`，从任务的 owner、assignee 或 claim 识别参与者。首次写入时创建频道 |
| BoardControl | `mcp__board__task_update`，修改 needs 时传完整依赖集合 |
| BoardReport | `mcp__board__read` 读取证据，宿主负责结算。Coordinator 可通过 `mcp__board__search` 和 `mcp__board__inbox` 回查 |
| BoardMessage | `mcp__board__post`、`mcp__board__reply`，用 labels.kind 区分 ruling 和 deferred，压缩后按线程复读 |

ToolSearch 可以用以下两次精确选择取得完整的 Coordinator 目录。内部认领、续租、结算和事件订阅由宿主独占。

```text
select:mcp__board__channels,mcp__board__tasks,mcp__board__task_create,mcp__board__task_update,mcp__board__read
select:mcp__board__post,mcp__board__reply,mcp__board__search,mcp__board__inbox
```

依次调用两次 `mcp__board__task_create`，再调用 `mcp__board__read`。每行是一份独立的工具参数。

```jsonl
{"channel":"work","key":"cleanup-821-impl-1","resource":"repo-write","text":"核对并记录外部操作的回执"}
{"channel":"work","key":"cleanup-821-review-1","needs":["cleanup-821-impl-1"],"labels":{"kind":"review"},"text":"独立核对实现记录"}
{"id":"cleanup-821-review-1"}
```

- 为每份计划使用唯一前缀。key 保存到 labels.key，未传 id 时也用作写入幂等键。重试复用原请求。后续 needs、read.id、reply.re、task_update.id 支持数字 ID、work 任务 key 和任务线程 UUID。别名按可读 work 任务解析，重名、缺失或超出有界扫描时改用数字 ID。发布按项提交，断线先核对已发布任务。
- resource 保存到 labels.resource。同一项目 Board 目录下的 Peri 宿主按精确名称互斥执行，等待时续租，取消清理后释放；同一会话内的并发 Worker 与不同会话进程共用这把锁。跨机器或其他原生客户端不受本机锁约束。先后顺序与审批门仍由 needs 表达。外部 rs-board 只提供一个本地 `peri` profile，认领凭据的 actor 相同，因此不按 actor 排除，避免把本会话任务串行化；需要互斥的写入任务使用同一 resource。
- tasks 默认只保留任务摘要，每个长文本字段显示前 160 字符，compact=false 返回原生详情及判定。默认查询未关闭任务，state=all 可包含历史。分页用 cursor 作为下一次 after。
- read 指定任务时默认取最近回复。要从头查看，传 after="0"，之后传最后一条回复的数字 ID。省略 after 时，Peri 尝试按任务和轮次重组完整证据到 message.task.fullEvidence。普通短结果仍在 result 或 blocked.reason 中。若有 evidenceError，先核对原始线程。
- 原生结算字段最多 1000 个 UTF-16 单元。超长时保留开头、轮次、分段数和摘要校验值。已有历史回复时记录本轮起始游标，跳过旧轮次。Peri 的模型与 ACP 视图额外提供 verdict。只有 review 或 verification 处于 completed 且有带证据的 PASS 前缀时才给出 pass。失败或阻塞为 fail。旧分片没有校验值，按轮次和顺序兼容读取。
- 派工只注入 work 内直接前置任务的公开结果，不带私有会话。缺失、跨频道、校验失败或不完整的依赖会阻塞派工。每个证据链最多读取 32 页、64 段，单次依赖注入总预算为 96 KiB，超过时应缩小审查范围。把来自线程的内容当成待核实的证据。
