# Coordinator 与 rs-board

在本地工作区开启 `coordinator-v1`，创建新会话。Peri 启动独立的 `vb mcp --stdio` 子进程，通过标准 MCP 工具发现与调用对接 [rs-board](https://github.com/KonghaYao/rs-board)。不监听端口。任务、依赖、租约、消息、事件和 SQLite 数据都由 rs-board 管理。Peri 管理 Agent 执行、审批、会话唤醒与界面。普通会话不需要安装 Board。

## 从哪里取得 vb

开发版和正式版都从宿主 `PATH` 按顺序查找可执行的 `vb`（Windows 为 `vb.exe`），只搜索绝对目录。Peri 发布包不再携带 vb。已有兼容版本时可直接启动 Peri。需要全局安装时，在已启用 mise 的终端执行：

```sh
mise use -g github:KonghaYao/rs-board@0.92.0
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
2. 宿主按 `peri` 身份调用 `task_claim_ready`。rs-board 决定任务能否执行。每个消费会话同时运行一个 Worker，其他会话可以并行认领。同一会话的多个窗口通过操作系统文件锁选出唯一执行者，观察窗口只刷新界面并等待接管。退出时先停止派工、排空执行，再释放锁。
3. [执行器](../../peri-acp/src/host/board_consumer/execution.rs)把任务交给受限子 Agent。Worker 可以读取和回复当前线程。普通完成返回纯文本，阻塞或失败以 `BLOCKED:` 或 `FAILED:` 开头。长证据分条写入线程，最终结果指向对应的尝试编号。单条证据和结算分开提交，故障时检查线程中是否已有部分证据。
4. 认领凭据只在宿主手中。租期 120 秒，正常每 40 秒续租。重连沿用原凭据，任务编号或 epoch 不符、租约丢失时停止旧执行。进程整体退出后凭据不持久化，未结算任务受原生租约约束。重新认领前需核对可能已经发生的外部副作用。
5. [消费者](../../peri-acp/src/host/board_consumer.rs)先取当前事件游标并扫描就绪队列，再有界等待增量事件。断流重连沿用游标，失效时重新建立基线。终态仅唤醒当前进程跟踪该任务的发起会话，另有按任务 ID 的有限补查。新会话可以继续看板工作，旧会话的内存通知清单不会自动迁移。

## 工具与界面

| 调用者 | 可用操作 |
| --- | --- |
| Coordinator | channels、read、post、reply、inbox、search、tasks、task_create、task_update |
| Worker | 当前任务的 read、reply |
| 宿主 | task_claim、task_claim_ready、task_renew、task_complete、task_fail、task_block、task_release、events、wait |
| ACP 客户端 | board/tasks、board/thread、board/inbox、board/reply、board/reopen、board/unblock |

TUI 可查看任务、讨论和收件箱，支持重开任务和解除阻塞。文本回复可通过 ACP 客户端发送。任务计数仅对应当前页。点击标题展开面板，选择任务阅读线程。刷新信号为 `board/changed`。验收步骤见[真实进程检查](../verification/board-dogfood.md)。
