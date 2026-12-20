# Coordinator 与 Board 的用户路径验收

依据 [Coordinator 与内嵌 Board](../design/35-coordinator-board.md) 核对 F-CTRL-007、F-EXT-017。这里列出可复现步骤与观察标准，未附执行证据的项目均待复验。

## 用户路径

使用实际交付的 `peri` 和 [README](../../README.md)。基线记录源版本、补丁或二进制摘要、系统、终端尺寸、模型服务种类和权限模式。区分真实模型、使用确定性服务重放的产品链路与组件测试。只保留脱敏截图、事件与产物。第一轮和修复后的复验各使用新工作区和独立会话。

1. 新建本地项目，在 `.claude/skills/` 放两份内容不同的技能定义。例如 `extract/SKILL.md` 要求从发票抽字段，`reconcile/SKILL.md` 要求按发票号去重并校验金额。保留原文供独立复核。
2. 打开 Peri，通过 `/config` 启用 `coordinator-v1`。原会话应维持原模式。新会话状态栏应显示 Coordinator，输入框上方应有内嵌 Board。
3. 发送下方用户需求。逐次记录授权请求、任务归属和状态。拒绝一次派工时不应发生文件写入，重新明确授权后才继续。
4. 完工后直接打开 README，对照两份技能定义复核顺序、字段、重复处理和金额要求。检查只有指定文件发生变化。按任务追溯实施证据与不同执行者的验收结论，最终答复只交付一次。
5. 在输出对应的任务讨论中发送「@alice 为什么需要先抽取再去重？」。检查答复指向原任务，历史外包不重新执行，原文件与任务终态不变。重启回到项目，确认成员与讨论可读。

> 请让长期员工 alice 负责写 .claude/README.md，安排两名临时执行者分别只读核对两个技能，再由 alice 根据结果说明两个技能如何配合、何时停止，最后由其他人独立只读验收。只允许修改 README，给我证据和未验证项。

## 界面核对

- [ ] 依次点击标题左侧、文字、空白列和右侧开关。每次只切换一次。收起不占用任务列表高度，展开不覆盖输入框或抢走草稿。收起栏显示非零的阻塞与进行中计数，窄宽下仍可见，归零后隐藏。构造多个失败、阻塞、进行中任务后，核对收起栏按失败→阻塞→进行中顺序最多显示 6 行，行内图标、状态名与任务标题配色和展开视图一致，标题计数配色也同源；点击任一行直接定位该任务且不触发选中或依赖交互；待发送队列位于 Board 上方（为空时隐藏）；40×8 时 Board 高度为 0、不显示标题行（让位给 composer 与 transcript 最低预算），40×12 等有剩余预算的较矮终端收起时只保留标题行并显示计数；空、全完成及其他状态不产生空行。
- [ ] 依次点击任务、成员、收件箱，点击状态与编号列头切换排序。在任务间快速切换，查看分页和滚轮响应。长任务说明、原因与结果以单行截断摘要显示，活动日志标题与任务列表之间留有空行。浏览不代替员工读信。
- [ ] 先向上滚动主对话，再滚动 Board。保留对话锚点。测试常用尺寸、宽屏和 40×8 的中英文混排。缩放后首击命中当前行，切换工作区后无上一个项目的迟到数据。
- [ ] 断开并恢复连接。检查加载、空、不可用和报错彼此可区分。关闭开关后新建会话应保留普通 Agent 与 Workflow。详见 [P1-27](tui-integration-cases/13-panel-display.md)。

## 定向故障与规模核对

| 场景 | 观察标准 |
| --- | --- |
| 误用身份 | 外部同名工具、猜测内部工具名、伪造调用元数据、普通子会话、独立 Workflow 均不能接管任务。关闭依赖后发现与执行同时拒绝。 |
| 单机多工作区 | 同一用户启动两个项目，复用会话、请求号、任务 ID 和认领键。分别认领 16 项、续租和结算。关闭后只新增一个 `~/.peri/board.sqlite`，重开核对任务、原文和成员不串项目，原有分库目录未改动。 |
| 多进程直连 | 同一用户的不同 Peri 进程直接共享 `~/.peri/board.sqlite`，可同时连接同一项目并分别规划、认领、续租与结算；进程 A 认领后异常退出（不调用 `BoardClose` 也不释放），进程 B 仍能观察并续租该持久认领、完成其它任务，进程 C 凭持久认领凭证结算原任务，新进程无需等待项目租约即可规划与认领新任务。崩溃退出的未结算尝试仍留在 `peri_attempt`，受租约与 reconcile 约束。映射：`server::process_tests::multi_process_direct_board_acceptance`（`server_process_test.rs`，未 ignored）。 |
| 多进程竞争与旧 epoch | 两个 OS 进程经文件栅栏同时认领同一任务，只有一个获得 `epoch=1`（唯一 live attempt），另一个收到 `claim_lost` 而不是第二个租约；过期租约由轮询对账记为 `canceled` 并阻塞任务，旧 epoch/proof 的 `BoardRenew` 与 `BoardResult` 均被拒绝且不写回线程，显式 `BoardControl unblock` 后新进程以 `epoch=2` 认领并完成。映射：`server::process_tests::multi_process_direct_board_acceptance`（race 阶段，未 ignored）与 `server::process_tests::multi_process_lease_expiry_requires_reconciliation`（`#[ignore = "waits for the shortest real rs-board lease (30 seconds)"]`，需 `--ignored` 单独运行）。 |
| 跨进程通知与 RESCAN | 一个进程提交后，另一进程的 `PRAGMA data_version` 短轮询唤醒本地 `updates`/`board://changes`，消费者重查 `BoardPoll`、认领新任务并发送 `board/changed`；无新提交时不会产生重复本地广播。没有 `board://changes` 信号时，5 秒 RESCAN 兜底重新轮询并认领外部提交。映射：`server::process_tests::multi_process_direct_board_acceptance`（watch 阶段）；`storage::tests::data_version_detects_only_other_connection_commits`；`input::tests::another_project_connection_commit_wakes_local_updates_without_duplicates`；`host::board_consumer::tests::{remote_change_notification_repolls_claims_and_notifies_ui, change_signal_during_inflight_stale_poll_is_not_lost, rescan_tests::periodic_rescan_claims_without_a_change_signal}`（`peri-acp/src/host/board_consumer/rescan_test.rs`，未 ignored）。 |
| schema v1→v2 迁移 | 打开 WAL 或 DELETE 日志模式的 v1 `board.sqlite` 时，先校验精确旧形状并生成私有可恢复备份 `board.sqlite.v1.bak`（`user_version=1`、DELETE 日志模式），在单个 IMMEDIATE 事务内重建 `boards` 为 `(board_id TEXT PRIMARY KEY) STRICT`；迁移后 `user_version=2`、9 表行数与数据不变、无 owner 列或过渡对象、WAL 与 `foreign_keys=ON` 生效，`integrity_check` 与外键检查通过，备份可独立恢复为 v1 并再次迁移。迁移失败回滚并保留 v1 与有效备份且无临时文件；备份失败时原库逐字节不变；多余列、缺表、非部分索引、额外对象、伪 v2、未来版本与他应用库均不写入或迁移并报 `incomplete Peri Board database schema` / `unsupported Peri Board database format`；旧二进制检测对 v2 返回不支持；4 线程并发 opener 只迁移一次且全部观察到 v2，最终目录仅 `board.sqlite` 与 `board.sqlite.v1.bak`。映射：`storage::database::tests::{migrates_v1_preserves_rows_and_writes_restorable_private_backup, migrates_v1_from_delete_journal_mode, failed_v1_migration_rolls_back_and_keeps_the_v1_backup, backup_failure_leaves_v1_database_byte_for_byte_untouched, rejects_shape_or_format_mismatches_without_migration_writes, concurrent_openers_migrate_v1_once_and_all_observe_v2}`；`storage::tests::{concurrent_first_bind_initializes_one_database_and_preserves_host_only_writes, project_connections_share_one_board_without_owner_leases, busy_lock_retries_are_bounded_and_run_the_callback_once, exhausted_busy_lock_returns_a_distinct_error_without_running_the_callback}`（以上均未 ignored）。 |
| 超长结果 | 从 BoardSubmit 和最终文本回填两条路径覆盖 1000、1001 个 UTF-16 单位与含 emoji 的 60 万字节原文，确认任务结果与线程证据保存全文且无截断标记。通过 `BoardStatus` 的 `result` 页拼接原文与原文一致，验证跨会话、跨 epoch 游标和人类视图访问被拒绝。超过 64 KiB 的结果结算后，投递提醒通过 SystemReminder 校验并只含 `BoardStatus view=result` 指针，短结果保持原提醒文本；TUI 单行摘要省略号仅为显示折叠。旧版带 `[truncated: ...]` 标记的记录与对应 `peri_result` 原文仍可直接读取和分页，不删除旧数据。提交失败后重开，证据与结果都不应残留，原请求重试一次后只有一份。人类经 ACP `board/reply` 发送超过 16 KiB 且超过 10k UTF-16 的正文也完整保存并在线程可读，空白与 NUL 被拒绝。 |
| 双消费者 | 同一项目两个会话同时认领同一任务，只有一个有效租约。跨项目不可见，另一会话不能代替所属会话结算。 |
| 失租和中断 | 在写入后中断或取消，旧 epoch 不得提交。先核实实际副作用，再显式解阻或重开。重复提交同一结果不能重复派工。 |
| 验收驳回 | 交付物刻意漏掉金额校验。验收阻塞并指出出处，汇总不提前执行。补派修复并保留所有原依赖，重验合格才继续。 |
| 断流和重复事件 | 关闭订阅、重复发送提及、在结果提交后丢失响应。恢复时对账，核对投递 ID 与答复次数。仅观察通知不足以判定完成。 |
| 批量发布 | 生成 5 组各 20 对实施与验收任务、5 个组内汇总和 1 个总验收。按 100、100、6 写入，在第 3 批中断。整份计划应回滚，前两批不可见。用同一请求重试后应为 206 个唯一任务，所有跨批依赖可追溯，同号不同内容应失败。 |
| 资源与限制 | 一次 `BoardPlan` 发布的多个无依赖任务（含多个 `implementation`）可在同一轮扫描中并行认领运行，各自独立租约；同员工一次一项，非空同名 `resource` 仍互斥，项目 16 外包与宿主 16 运行上限生效。只读 `kind` 仍只得到只读工具面，不得写入。实现任务可继承完整 subagent 工具集（含 Bash）并运行测试与提交；缺少输入或权限时须报告缺口。 |
| 历史与回退 | 现存旧协作文件保持原样。旧协议会话无法恢复执行，原有对话历史可供核查。没有自动导入或重新派工。 |

## 仓库回归入口

```sh
scripts/cargo-rmcp-patched.sh test --locked -p peri-mcp-board
# 30 秒真实租约的多进程对账用例（ignored）
scripts/cargo-rmcp-patched.sh test --locked -p peri-mcp-board --lib server::process_tests::multi_process_lease_expiry_requires_reconciliation -- --ignored --exact
scripts/cargo-rmcp-patched.sh test --locked -p peri-acp-types -p peri-agent -p peri-middlewares -p peri-acp -p peri-tui --lib -- board coordinator
scripts/cargo-rmcp-patched.sh test --locked -p peri-mcp-workspace --lib lead_inherits
bash scripts/check-mcp-data-boundary.sh
python3 scripts/check-feature-catalog.py --scan-links
```

产品验收另外记录每轮的输入、响应、耗时、阻塞点、版本和结果。测试工具发现、首个模型请求与权限拒绝时保留真实调用记录。只通过组件测试的项目不能计作交付物盲测通过。
