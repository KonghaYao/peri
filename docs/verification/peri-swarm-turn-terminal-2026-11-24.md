# Peri Swarm turn 终止与批量落库验收

> 历史记录。文中的事件名和测试名以当时基线为准。当前回合开始与完成统一使用 [ACP v2 状态通知](../design/40-acp-protocol.md)。

代码基线 `cca9a2be6`（`origin/main`）。端到端观察在同一补丁的工作副本上完成（副本
基于 `fe665e60e`，与本 PR 的源码差异只有 `origin/main` 上的两个 `peri-acp` 宿主关闭
提交，未触及本次修改的文件）。端到端证据早于 PR 评审回合的补充修正，后者只收紧
失败路径与并发顺序（见文末「评审回合补充」），未改变被观测的 turn 终止与批量落库
路径。

环境：macOS 单机；`peri-swarm` 网关监听 `127.0.0.1:8080`；持久化使用单个 Peri Loom
v1.1.24 容器（hrana over HTTP，project 配额 `max_sessions=16`、
`max_sql_bytes=65536`）；模型 `deepseek-v4-flash`；工具面是一个 MCP 服务器
（`127.0.0.1:8093/mcp`）。客户端是官方 OpenAI Cookbook
`examples/agents_api/apps/data_analyst`，只把 function tools 换成该 MCP 工具。

## 修复前（同一环境，2026-11-24 09:37–10:10 UTC）

| 观察 | 事实 |
|---|---|
| turn 终止 | `session/prompt` 回包即写终态；真实 `peri/agent_event_done` 在队列中未被消费 |
| 时间尺度 | 模型调用约 23 秒（按 item `MessageId` 的 UUIDv7 时间戳），`session/update` 落库持续约 251 秒 |
| 会话状态 | 最后一条落库 item 把会话写回 `running`，`finish_turn` 已因 `active` 为空返回；会话永久停在 `in_progress` |
| 终态帧 | 仍在队列中的流被按 `complete:true` 冲刷，app 只拿到首条消息 |
| 后端 | 逐条 append 三次往返/item，吞吐约 10 item/s；超限写入得到 HTTP 413 |
| 后端配额 | Loom 审计 `open/quota_exceeded` 991 次、`open/ok` 17 次；project 转为 `quota_exceeded`，无流量时 3 分钟仍不恢复，两个部署（demo3、demo4）因此报废 |

## 修复后（2026-11-24 10:23 UTC）

| 观察 | 事实 |
|---|---|
| 会话 | `agent-01a20d14-c5ec-7d20-ab0e-62535861c3ff` |
| item | 4425 条（message 1183 类、thought 若干、tool_call 24、tool_result 16） |
| turn | `completed`；`completed_at` 与最后一条 item 的差为 **−0.8 秒** |
| 会话状态 | `idle` |
| 官方帧 | root assistant 消息全部 `complete`；恰好 1 条 `final_answer` |
| 答案 | 22.99% → 11.00%（绝对 −11.99 个百分点，相对 −52.15%），附 9 条 SQL |
| 后端错误 | 整轮 **0 次 413、0 次 429** |
| 多消息 turn | 另一次运行（`agent-01a20d13-99b0-79a3-99cf-f2e5eb5107eb`）产生 2 条 commentary + 1 条 final_answer，6 条 root assistant 消息全部 `complete` |

## 仓内回归

```
bash scripts/check-changed.sh                     → exit 0（-p peri-acp -p peri-swarm -p peri-tui -p peri-wasm）
./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm → exit 0
  lib 298 passed / 0 failed；actor_runtime 17、http_contract 25、items_pagination 13、
  mcp_injection 4、openai_hosted 7、session_resources 17、streaming 15，均 0 failed
  ignored 6 项为基线既有（需运行中的 Loom / Rivet / 本地 ACP 测量）
cargo fmt -p peri-swarm -p peri-acp -- --check     → exit 0
git diff --check                                   → exit 0
```

`-p peri-acp` 全量 lib 套件 1532 passed / 1 failed：失败项
`host::mcp_v4_wire_fixture::wire_fixture_script_logs_wire_and_answers_tools_call`
（`channel is empty and sending half is closed`）与本次改动无调用关系，单跑通过，
已在 `docs/verification/peri-swarm-requires-action-2026-11-21.md` 第 13 条记录为既有
负载 flake；本 PR 未修改该夹具。

## 边界与未覆盖

- 单机、单 Loom 实例、单一模型后端、单一 MCP 服务器；未做并发或吞吐验收，1000 Agent
  目标不在本轮证据范围内。
- 批量落库预算 8 KiB 是经验值：低于 Loom 声明的 64 KiB `max_sql_bytes`，并预留 SQL
  文本与转义膨胀。它不是从后端协商出的上限；触发 413 的批次是上一版 24 KiB 预算。
- Loom 的会话计数与会话不回收来自其审计日志与实测（无流量仍 `quota_exceeded`），
  服务端实现不在本仓库；「非 2xx 使 hrana stream 作废」依据 vendored 客户端
  `session.rs` 的注释与实现，服务端行为未独立验证。
- 修复前数值来自一次运行；demo3、demo4 的 project 配额耗尽后无法再查询，因此
  「修复前」状态不可重复观测。
- 官方示例 + 本地网关 + Loom 的端到端驱动未提交到仓库；复验需自行装配该环境，仓内
  可复现的是上面的 Rust 套件与 `scripts/check-changed.sh`。

## 评审回合补充（2026-11-24 12:00 UTC 前后）

CodeRabbit 对 PR head 的评审提出 6 条意见，其中 5 条成立并已修正（均为失败路径或
并发顺序，不改变端到端观测路径）：

| 位置 | 修正 |
|---|---|
| `reader.rs::append_group` | `seq_lock` 覆盖下一次 `MAX(seq)` 缓存写入，避免并发 append 读到陈旧缓存后二次冲突 |
| `reader.rs::append_items` | 按组分批时记录已提交组的 seq；后续组失败不再丢弃前序组的 `first_seq` |
| `reader.rs::set_session_state` | 终态写与进度写共用 `seq_lock`，开放中的进度写不能在 `idle` 之后落库 |
| `service.rs::run_turn` | steer 续跑超时且无 `stop_reason` 时按失败关闭 turn，避免 `turn_in_progress` 永久拒绝后续输入 |
| `store/memory.rs::swarm_append_items` | 单锁内完成校验与写入，满足 trait 的全有或全无语义 |
| `tests/loom_store_test.rs` | 先等 reader 终态（覆盖合并窗口）再兜底 `finish_turn` |

`store/turso.rs` 提出的「progress session 缺失时在事务内回滚」需要触发器或外键等
schema 变更，不属于本次缺陷修复范围，已在 PR 对应 thread 回复说明并列为遗留项。
新增回归：`append_items_rejects_a_run_that_conflicts_without_writing_any_row`、
`append_items_with_a_missing_progress_session_writes_nothing`。

第二轮评审（head `9a9bd6fad`）又提出 2 条，均成立并已修正：

| 位置 | 修正 |
|---|---|
| `reader.rs::append_items_tracked` | 单个分组失败后继续尝试后续分组，最后上报首个错误；已提交分组按 item 下标记录 seq，超尺寸行不再连带丢弃整批 |
| `reader.rs` steer 交接 / `abandon_steer` | steer 期间被抑制的 prompt attempt 终态会保留；交接失败回滚到无 steer 状态时用它关闭 turn，不再等 1800 s 超时后被判失败 |

新增回归：`a_failed_group_does_not_discard_the_rest_of_the_run`、
`a_failed_steer_handoff_closes_the_turn_with_the_prompt_terminal`；lib 298 passed。

## 评审回合补充（2026-11-24，第 4 轮）

基线 `f5a69b1da`；以下是在该 worktree 运行的 Rust 回归，不是端到端复验。

| 位置 | 行为 |
|---|---|
| `reader.rs::finish_turn_observed` | 两处守卫均只在当前 `steer_epoch` 严格大于观察值（终态判定值或 `settle` 前快照）时拒绝关闭，因为有新 steer 接管。epoch 相等或因回滚而更低时，原关闭者继续。拒绝时不冲刷 streams 或发布完成帧；`suppressed_terminal` 仍用 `get_or_insert` 保留请求 ID 和完整 `TurnOutcome`，不覆盖已有终态。 |
| `reader.rs::dispatch_event` / `abandon_steer` | `dispatch_event` 将判定终态时的 epoch 传入 `finish_turn_observed`；交接失败回滚到无 steer 时，以 `Some(0)` 重放保留的终态。 |
| `reader.rs::close_lost_turn` | 先调用 `finish_turn`；同一 turn 若仍打开，最多等待 `within`，超时后用原 `TurnOutcome` 重试。等待中观察到 turn 关闭即返回。上限约束的是每轮等待，不是累计时长或尝试次数。 |
| `service.rs::run_turn` | steer 续跑超时、非 steer 终态超时、prompt 返回错误三个兜底关闭点先内联 `await finish_turn`；同一 turn 仍打开才由 `arm_deferred_close` 用 `tokio::spawn` 启动独立的 `close_lost_turn`。原 outcome、分支条件、日志和返回值不变；每轮等待仍为 `STEER_CONTINUATION_TIMEOUT`（300 秒）。 |

重放 `Failed` 时沿用既有契约：持久化 `TurnStatus::Failed`、将会话置为 `SessionState::Failed` 并发布 `session.failed`。
独立任务持有 runtime 和请求 ID，不依赖 `run_turn` future 的生命周期；启动后，调用返回或被取消都不会丢掉该关闭者。首次内联 `finish_turn` 的 `settle` 仍在交接之前，不受此保护。

### 定向回归

| 测试 | 命令 | 结果 |
|---|---|---|
| `a_steer_admitted_while_settling_keeps_the_turn_open` | `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib a_steer_admitted_while_settling` | exit 0，1 passed，0 failed |
| `a_terminal_kept_by_a_steer_guard_closes_the_turn_when_the_handoff_fails` | `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib a_terminal_kept_by_a_steer_guard` | exit 0，1 passed，0 failed |
| `a_failed_timeout_close_kept_by_a_steer_guard_closes_when_the_handoff_fails` | `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib a_failed_timeout_close_kept_by_a_steer_guard` | exit 0，1 passed，0 failed |
| `a_terminal_decided_on_an_older_epoch_is_not_used_to_close` | `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib a_terminal_decided_on_an_older_epoch` | exit 0，1 passed，0 failed |
| `a_steer_rolled_back_while_settling_lets_the_timeout_close_the_turn` | `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib a_steer_rolled_back_while_settling` | exit 0，1 passed，0 failed |
| `a_stale_decision_epoch_after_rollback_still_closes_the_turn` | `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib a_stale_decision_epoch_after_rollback` | exit 0，1 passed，0 failed |
| `a_deferred_lost_terminal_close_is_retried` | `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib a_deferred_lost_terminal_close_is_retried` | exit 0，1 passed，0 failed |
| `a_retry_does_not_close_after_the_continuation_terminal` | `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib a_retry_does_not_close_after_the_continuation_terminal` | exit 0，1 passed，0 failed |

剥离重试并加入测试 8 后，上表八条命令各跑一次，各命中一项测试，均为 `0 ignored; 305 filtered out`。测试 5、6 先断言回滚到 epoch `0` 后 turn 仍打开，再验证关闭者：测试 5 断言超时兜底关闭 turn、发出 `Failed`（错误码 `-32603`，消息 `agent turn reported no terminal`）并将会话置为 `Failed`；测试 6 断言用判定 epoch `1` 关闭 turn、发出 `Completed`（`end_turn`）并将会话置为 `Idle`。

测试 7 暂停 Tokio 时钟，在首次 `settle` 内注入一个 steer（epoch `1`），不回滚，也不输入 continuation 终态。等待 5 秒重试窗口加 1 秒余量并 `join` 后，断言 turn 已关闭、发出带原错误码 `-32603` 和消息 `agent turn reported no terminal` 的 `TurnEvent::Failed`，且持久化会话状态为 `SessionState::Failed`。

测试 8 暂停 Tokio 时钟，启动兜底任务后等 1 毫秒接纳 steer，再等 20 毫秒，确认 turn 仍打开、兜底任务尚未结束。用 `finish_turn` 模拟续跑合法终态并 `join` 后，断言 turn 已关闭，恰好发出一个终端 `TurnEvent`（`Completed`，`stop_reason = "end_turn"`），没有 `Failed`，持久化会话状态为 `SessionState::Idle`。

### 反向验证

以下是剥离独立任务前的记录，本次未重跑反向验证。测试 5、6 的反向验证及恢复重跑均使用上表对应命令；反向验证时仅将对应比较改回 `!=`，另一处仍为 `>`。

测试 5：仅回退 `settle` 后的比较，exit 101。实际失败输出节选：

```text
test actor::reader::tests::a_steer_rolled_back_while_settling_lets_the_timeout_close_the_turn ... FAILED
thread 'actor::reader::tests::a_steer_rolled_back_while_settling_lets_the_timeout_close_the_turn' (38942864) panicked at peri-swarm/src/actor/reader_test.rs:1323:5:
回滚后超时兜底应当关闭 turn
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 303 filtered out; finished in 0.01s
```

测试 6：仅回退首次加锁的 `expected_epoch` 比较，exit 101。实际失败输出节选：

```text
test actor::reader::tests::a_stale_decision_epoch_after_rollback_still_closes_the_turn ... FAILED
thread 'actor::reader::tests::a_stale_decision_epoch_after_rollback_still_closes_the_turn' (38945779) panicked at peri-swarm/src/actor/reader_test.rs:1358:5:
回滚后先前判定的终态应当关闭 turn
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 303 filtered out; finished in 0.01s
```

每次立即恢复为 `>` 后，重跑各为 exit 0，实际结果均为：

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 303 filtered out; finished in 0.01s
```

两次恢复后 `reader.rs` 的 SHA-256 均与本次反向验证前一致：`b6e254d04effbb054337bf377fb96d2efa27b628357aa7b978a484d88c41c4dd`。

较早的第 4 轮反向验证（新增测试 5、6 前）：

- 测试 3：临时将 `finish_turn_observed` 两处保留逻辑限定为 `Completed` 后，exit 101、`0 passed; 1 failed`；`abandon_steer` 后触发「交接失败后 turn 应当关闭」断言，turn 仍打开。立即恢复后重跑，exit 0、`1 passed; 0 failed`。
- 测试 4：临时将 `abandon_steer` 重放传入的 `Some(0)` 换成 `None` 后，仍 exit 0、`1 passed; 0 failed`，未观察到 turn 提前关闭。立即恢复后重跑，exit 0、`1 passed; 0 failed`。该测试直接向 `finish_turn_observed` 传旧 epoch，未覆盖回滚完成与重放之间有新 steer 的时序，不能证明 `abandon_steer` 的参数变更会被它检测到。
- 两次临时修改前后，`git diff --no-ext-diff --no-color -- peri-swarm/src/actor/reader.rs` 的 SHA-256 一致：`9635b3fa9b2916cb37d11263a27aa6d92ba32d350be0cb60bf0fabdb1369a61f`。

测试 7：仅将 `close_lost_turn` 改为单次 `finish_turn`，用上表命令运行，exit 101。实际失败输出节选：

```text
test actor::reader::tests::a_deferred_lost_terminal_close_is_retried ... FAILED
thread 'actor::reader::tests::a_deferred_lost_terminal_close_is_retried' (39031692) panicked at peri-swarm/src/actor/reader_test.rs:1422:5:
重试应当关闭没有收到续跑终态的 turn
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 304 filtered out; finished in 0.00s
```

恢复重试后，`reader.rs` 的 SHA-256 与临时修改前一致（`095a972bac86a1d976c2852edfbd40a74eaee81345561b146cc96ed9aa9c48fd`），同一测试命令 exit 0：

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 304 filtered out; finished in 0.00s
```

### 全量门禁

`./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm` → exit 0；合计 404 passed、0 failed、6 ignored。忽略项为本地 ACP 测量 1 项、Loom 3 项、Rivet 2 项。macOS 链接器报告 `__eh_frame` 超出 compact unwind 编码上限的警告，命令仍成功。剥离重试并加入测试 8 后，各目标实际输出的 `test result` 行：

```text
lib:
test result: ok. 306 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.26s
main:
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
actor_runtime:
test result: ok. 17 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 6.22s
http_contract:
test result: ok. 25 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s
items_pagination:
test result: ok. 13 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s
loom_store:
test result: ok. 0 passed; 0 failed; 3 ignored; 0 measured; 0 filtered out; finished in 0.00s
mcp_injection:
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.61s
openai_hosted:
test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.39s
rivet_actor:
test result: ok. 0 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out; finished in 0.00s
session_resources:
test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s
streaming:
test result: ok. 15 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.06s
Doc-tests:
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

- `./scripts/cargo-rmcp-patched.sh clippy --locked --workspace --all-targets -- -D warnings` → exit 0。
- `./scripts/cargo-rmcp-patched.sh fmt -p peri-swarm -- --check` → exit 0。
- `git -C /Users/mino/code/peri/.worktrees/swarm-turn-append-budget diff --check` → exit 0。
- `bash scripts/check-changed.sh` → exit 0，检查 `-p peri-swarm`；脚本内部的 metadata 调用也转发至 `./scripts/cargo-rmcp-patched.sh`，未修改仓库脚本。

本次未覆盖的交错：

- 两个 steer 并发派发失败且乱序回滚，未验证 epoch 是否会残留或是否仍有关闭者。
- `abandon_steer` 回滚取出保留终态后、重放前又接纳 steer，未验证真实时序；回滚与再次接纳复用同一个 epoch 数字的情形也未覆盖。
- 旧 turn 的迟到回滚撞上新 turn，未验证是否会影响新 turn 的同值 epoch。
- 每轮 `settle` 都有后续 steer 接管，未验证最终能否关闭；每轮等待有上限不是总体截止时间。

测试 7、8 只覆盖 `ItemLog` 的单 steer 静默或正常结束；未在服务层直接取消 `run_turn`，未用真实宿主和 300 秒计时分别复现三个服务分支，也未做端到端复验。

按源码，若取消发生在首次内联 `finish_turn` 的 `settle` 内，独立任务尚未启动，`TurnLease::drop` 只清理 service 槽；若没有其他关闭者，`ItemLog.active` 仍可能保留。该窗口在剥离重试前已存在，本次未扩展或消除它。

## 评审回合补充（2026-11-24，第 5 轮）

基线 `767d012c4`；以下是在该 worktree 运行的 Rust 回归，不是端到端复验。第 5 轮评审提出
3 条意见，均成立并已修正，只涉及 steer 身份与关闭顺序，不改变端到端观测路径。

| 位置 | 修正 |
|---|---|
| `reader.rs::LogState` / `note_steer` / `abandon_steer` | steer 身份由可复用的 `steer_epoch` 改为单调递增、永不回退的 `steer_generation`，并新增 `steer_pending` 表示「有 steer 待接管 / 已接管」。`note_steer` 只递增 generation 并置 pending，无 active turn（`active.is_none()`）时返回 `0`；`abandon_steer` 回滚不递减 generation：没有已接管的 run 时只清 `steer_pending`，并用回滚后的当前 generation 重放 `suppressed_terminal`（不再传 `Some(0)`）；已有更早被接管的 run 时把该 run 重新绑定到当前 generation，让它继续拥有 turn。`begin_turn` 与关闭 turn 同时重置 generation 与 pending。 |
| `reader.rs::dispatch_event` | queued run 的接管条件、以及 prompt attempt 终态是否属于本 turn，改看 `steer_pending`；continuation 终态仍要求 `run.generation == 当前 generation`。 |
| `reader.rs::finish_turn_observed` | 两处守卫改为「快照 generation 与当前 generation 不相等即让位」的等值语义。settle 期间发生「回滚 + 新 steer」（例如 1 → 2）时，关闭者同样保留终态并返回，不再被复用后的相等值绕过。 |
| `reader.rs::close_lost_turn_after_grace` | 新增安全网入口：先用 `wait_turn_closed` 等待至多 `within`（`STEER_CONTINUATION_TIMEOUT`），turn 已被 continuation 关闭即返回；只有等待超时才执行强关，并保留 `close_lost_turn` 的重试循环作为兜底。 |
| `service.rs::arm_deferred_close` / `run_turn` | detached 任务改为调用 `close_lost_turn_after_grace`；`active_turn()` 早退检查保留。三处丢失终态路径把 `arm_deferred_close` 移到 `finish_turn(..).await` 之前，inline 关闭成功时 detached 任务经 `wait_turn_closed` 立即返回、不做多余强关。`steered` 判断改为 `steer_pending()`，失败回滚后不再误判为已 steer。 |

第 4 轮记录的取消窗口（首次内联 `finish_turn` 在 `settle` 内被取消时安全网尚未启动）只在
`finish_turn().await` 这一层关闭：`arm_deferred_close` 现在先于该调用执行，所以 `settle` 被取消时
已有关闭者。

**更正（第 6 轮）**：它并不先于 `run_turn` 的第一个可取消 await。两个 `wait_turn_closed`
（steer 续跑 300 秒、attempt 回包 1800 秒）都在挂安全网之前；请求 future 在这两个长等待中被取消
时，该 turn 仍没有 closer。这是既有窗口，本轮既未扩大也未消除。

### 定向回归

命令均为 `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib <过滤词>`。

| 测试 | 过滤词 | 结果 |
|---|---|---|
| `a_steer_admitted_while_settling_keeps_the_turn_open` | `a_steer_admitted_while_settling` | exit 0，1 passed，0 failed，308 filtered out |
| `a_terminal_kept_by_a_steer_guard_closes_the_turn_when_the_handoff_fails` | `a_terminal_kept_by_a_steer_guard` | exit 0，1 passed，0 failed，308 filtered out |
| `a_failed_timeout_close_kept_by_a_steer_guard_closes_when_the_handoff_fails` | `a_failed_timeout_close_kept_by_a_steer_guard` | exit 0，1 passed，0 failed，308 filtered out |
| `a_terminal_decided_on_an_older_epoch_is_not_used_to_close` | `a_terminal_decided_on_an_older_epoch` | exit 0，1 passed，0 failed，308 filtered out |
| `a_steer_rolled_back_while_settling_lets_the_timeout_close_the_turn` | `a_steer_rolled_back_while_settling` | exit 0，1 passed，0 failed，308 filtered out |
| `a_stale_decision_epoch_after_rollback_still_closes_the_turn` | `a_stale_decision_epoch_after_rollback` | exit 0，1 passed，0 failed，308 filtered out |
| `a_deferred_lost_terminal_close_is_retried` | `a_deferred_lost_terminal_close_is_retried` | exit 0，1 passed，0 failed，308 filtered out |
| `a_retry_does_not_close_after_the_continuation_terminal` | `a_retry_does_not_close_after_the_continuation_terminal` | exit 0，1 passed，0 failed，308 filtered out |
| `a_rollback_does_not_reuse_the_generation_a_later_steer_advances`（新增） | `a_rollback_does_not_reuse` | exit 0，1 passed，0 failed，308 filtered out |
| `a_grace_close_waits_for_the_continuation_terminal`（新增） | `a_grace_close` | exit 0，2 passed，0 failed，307 filtered out |
| `a_grace_close_forces_the_turn_after_the_grace_without_terminal`（新增） | `a_grace_close` | exit 0，2 passed，0 failed，307 filtered out |

新增测试说明：

- `a_rollback_does_not_reuse_the_generation_a_later_steer_advances`：暂停时钟，关闭者在 handoff 终态判定
  generation `1` 后进入 `settle`；期间先 `abandon_steer(1)` 再 `note_steer()`，断言 generation 为
  `2`、pending 为真，并由 `user_input_run_started` 接管。关闭者返回后断言 turn 仍打开、没有终态帧；
  随后 `peri/agent_event_done`（`req-2`）由 continuation 关闭 turn，唯一终态是 `Completed`
  （`end_turn`），会话为 `Idle`。
- `a_grace_close_waits_for_the_continuation_terminal`：steer 被 queued run 接管后调用
  `close_lost_turn_after_grace(.., 5s)`；1 秒时断言 turn 仍打开且安全网任务未结束，随后 continuation
  终态关闭 turn，唯一终态为 continuation 的 `Completed`（`end_turn`），会话为 `Idle`。
- `a_grace_close_forces_the_turn_after_the_grace_without_terminal`：同样的接管场景，但 grace 内没有
  终态；等待 6 秒后断言 turn 已关闭，唯一终态保留原 `Failed`（错误码 `-32603`、消息
  `agent turn reported no terminal`），会话为 `Failed`。

原 8 条测试的断言改为 pending / generation 语义：仍打开时断言 `steer_generation()` 与
`steer_pending()`；回滚后断言 generation 保持 `1`、pending 为假，再验证保留终态或超时兜底关闭 turn。

### 反向验证

第 5 轮新增的两条测试各做一次临时破坏，运行同一命令后立即恢复。

测试 9：把 `abandon_steer` 的回滚改回递减 generation（`steer_generation = generation - 1`）后，
exit 101。先命中断言：

```text
test actor::reader::tests::a_rollback_does_not_reuse_the_generation_a_later_steer_advances ... FAILED
thread 'actor::reader::tests::a_rollback_does_not_reuse_the_generation_a_later_steer_advances' (39247257) panicked at peri-swarm/src/actor/reader_test.rs:1424:5:
assertion `left == right` failed
  left: 1
 right: 2
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 308 filtered out; finished in 0.01s
```

再临时放宽该数值断言（仅测试文件，随后恢复），同一次破坏在行为断言处失败：

```text
test actor::reader::tests::a_rollback_does_not_reuse_the_generation_a_later_steer_advances ... FAILED
thread 'actor::reader::tests::a_rollback_does_not_reuse_the_generation_a_later_steer_advances' (39248496) panicked at peri-swarm/src/actor/reader_test.rs:1439:5:
assertion `left == right` failed: the stale closer must not close a turn the second steer took over
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 308 filtered out; finished in 0.01s
```

测试 10：去掉 `close_lost_turn_after_grace` 的等待、直接调用 `close_lost_turn` 后，exit 101：

```text
test actor::reader::tests::a_grace_close_waits_for_the_continuation_terminal ... FAILED
thread 'actor::reader::tests::a_grace_close_waits_for_the_continuation_terminal' (39249710) panicked at peri-swarm/src/actor/reader_test.rs:1630:5:
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 308 filtered out; finished in 0.01s
```

第 1630 行是「grace 期间 turn 仍打开」的断言：立即强关会先发出 `Failed` 并关闭 turn。测试 9、10
恢复后重跑均 exit 0。

**更正（第 6 轮）**：第 5 轮回填时记录的 `426c55bb…` 与工作树不符，已撤回该证据；第 6 轮对当前代码
重新做了破坏性验证，重新记录 `ecab2f28…`，真实哈希与失败输出见下文第 6 轮「反向验证」。

### 全量门禁

- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib` → exit 0：

  ```text
  test result: ok. 309 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.24s
  ```

- `./scripts/cargo-rmcp-patched.sh clippy --locked -p peri-swarm --all-targets -- -D warnings` → exit 0，
  末行 `Finished \`dev\` profile [unoptimized + debuginfo] target(s) in 1.95s`（最后一次增量检查；
  全量检查同轮为 `50.76s`）。
- `./scripts/cargo-rmcp-patched.sh fmt -p peri-swarm -- --check` → exit 0。
- `git diff --check` → exit 0。
- `bash scripts/check-changed.sh` → exit 0，输出 `[check-changed] cargo check --locked -p peri-swarm`。

### 本次未覆盖

- 第 3 条（安全网先于首个可取消 await 挂上）没有服务层取消测试：现有夹具无法在 `run_turn` 的
  `settle` 内直接 drop 请求 future。实现上保证 `arm_deferred_close` 在 `finish_turn(..).await` 之前
  执行，且 inline 关闭成功时 detached 任务经 `wait_turn_closed` 立即返回；该顺序由源码审查确认，
  无运行时测试。
- 回滚发生在「某个关闭者已经取完快照、但保留终态尚未写回」的精确交错：`abandon_steer` 的重放
  可能取不到该终态，turn 由 `close_lost_turn_after_grace` 的 grace 超时关闭。未构造该时序测试。
- 旧 turn 的迟到回滚撞上新 turn：`finish_turn_observed` 的 `active` 检查会拒绝，但 generation 在
  `begin_turn` 时归零，新 turn 可能再次使用相同数值；本次未覆盖该交错。
- 测试 9、10 只覆盖 `ItemLog`；未用真实宿主与 300 秒计时复现服务分支，本次没有端到端复验。

## 评审回合补充（2026-11-24，第 6 轮）

基线 `767d012c4` 加第 5 轮未提交改动；以下是在该 worktree 运行的 Rust 回归，不是端到端复验。
独立 verification 推导并复现出第 5 轮引入的两项回归（P0 阻塞、P2 行为差异）；本轮修正它们，
并补上跨 turn 的 generation 身份。代码只改 `reader.rs`、`service.rs`（一处注释）、
`reader_test.rs`，另加本记录与 issue 的对应小节。

> 第 7 轮修订：本节的守卫 token（「generation 变化且 `steer_owns_turn()`」）与 `abandon_steer`
> 的 re-pin 分支已被替换，见[第 7 轮](#评审回合补充2026-11-24第-7-轮)；本节其余结论未变。

### 回归与修复

| 问题 | 触发 | 第 5 轮行为 | 本轮修复 |
|---|---|---|---|
| P0：`bool` 丢失「未撤销 steer 数量」 | steer A 派发成功，prompt attempt 的 `cancelled` 终态进入 `suppressed_terminal`；A 的 `user_input_run_started` 尚未被 reader 处理时，steer B 派发失败 | `abandon_steer(2)` 把 `steer_pending` 置 false 并重放 A 的终态，turn 提前关闭；A 的 run_started 不再被接管、其终态被丢弃，host 仍在跑 A 而 session 已 `idle` | `LogState::outstanding_steers: BTreeSet<u64>` 取代 `steer_pending: bool`；`abandon_steer` 只移除自己的 generation，集合非空时不重放 |
| P2：仅回滚被当成让位 | closer 在 `settle` 前快照 generation `0`；`settle` 期间 `note_steer()`（→1）后立即 `abandon_steer(1)` | 等值守卫 `1 != 0` 让位并保留终态，turn 只能等 300 秒 / 1800 秒兜底 | 两处守卫改为「generation 变化**且**仍有 steer 占有 turn 才让位」；仅回滚时 closer 正常关闭 |
| 跨 turn ABA | 已关闭 turn 的迟到 `abandon_steer(g)` 与新 turn 的第一个 steer 同值 | `begin_turn` 把 generation 归零，迟到回滚会清掉新 turn 的 steer | `steer_generation` 跨 turn 全局单调；`begin_turn` 与关闭 turn 都不再归零；`outstanding_steers`、`continuation`、`suppressed_terminal` 仍在两处清空 |

新语义（`peri-swarm/src/actor/reader.rs`）：

- `LogState::steer_owns_turn()`：`!outstanding_steers.is_empty() || continuation.is_some()`，即
  「有 steer 占有 turn」。`steer_pending()`、`dispatch_event` 的接管/终态归属、两处守卫统一用它。
- `note_steer`：无 active turn（`active.is_none()`）返回 `0`（`service::steer` 的「按普通 turn 运行」回退语义不变），
  否则递增 generation 并插入集合。
- `abandon_steer(g)`：`remove(&g)` 失败说明已回滚或来自已关闭的 turn，直接返回，不影响其它 steer；
  否则按序判断——已接管的 run 且 `run.generation >= g`：run 拥有 turn，不重放；更早的 continuation：
  把该 run 重绑到当前 generation（不清集合）；无 continuation：只有集合已空才取出
  `suppressed_terminal` 重放。重放仍走 `finish_turn_observed(.., Some(g))`；重放前来了新 steer 时，
  守卫按新语义让位并保留终态。
- 关闭 turn 与 `begin_turn` 不再重置 `steer_generation`；因此 `service::steer` 的 `epoch == 0`
  仍只表示「没有 active turn」。

### 定向回归

命令均为 `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib -- <过滤词>`。

| 测试 | 过滤词 | 结果 |
|---|---|---|
| `a_failed_steer_handoff_closes_the_turn_with_the_prompt_terminal` | `a_failed_steer_handoff_closes_the_turn_with_the_prompt_terminal` | exit 0，1 passed，0 failed，312 filtered out |
| `a_steer_admitted_while_settling_keeps_the_turn_open` | `a_steer_admitted_while_settling` | exit 0，1 passed，0 failed，312 filtered out |
| `a_terminal_kept_by_a_steer_guard_closes_the_turn_when_the_handoff_fails` | `a_terminal_kept_by_a_steer_guard` | exit 0，1 passed，0 failed，312 filtered out |
| `a_failed_timeout_close_kept_by_a_steer_guard_closes_when_the_handoff_fails` | `a_failed_timeout_close_kept_by_a_steer_guard` | exit 0，1 passed，0 failed，312 filtered out |
| `a_terminal_decided_on_an_older_epoch_is_not_used_to_close` | `a_terminal_decided_on_an_older_epoch` | exit 0，1 passed，0 failed，312 filtered out |
| `a_steer_rolled_back_while_settling_lets_the_timeout_close_the_turn` | `a_steer_rolled_back_while_settling` | exit 0，1 passed，0 failed，312 filtered out |
| `a_stale_decision_epoch_after_rollback_still_closes_the_turn` | `a_stale_decision_epoch_after_rollback` | exit 0，1 passed，0 failed，312 filtered out |
| `a_deferred_lost_terminal_close_is_retried` | `a_deferred_lost_terminal_close_is_retried` | exit 0，1 passed，0 failed，312 filtered out |
| `a_retry_does_not_close_after_the_continuation_terminal` | `a_retry_does_not_close_after_the_continuation_terminal` | exit 0，1 passed，0 failed，312 filtered out |
| `a_rollback_does_not_reuse_the_generation_a_later_steer_advances` | `a_rollback_does_not_reuse` | exit 0，1 passed，0 failed，312 filtered out |
| `a_grace_close_waits_for_the_continuation_terminal` / `a_grace_close_forces_the_turn_after_the_grace_without_terminal` | `a_grace_close` | exit 0，2 passed，0 failed，311 filtered out |
| `a_failed_steer_does_not_release_an_earlier_steers_turn`（新增） | `a_failed_steer_does_not_release_an_earlier_steers_turn` | exit 0，1 passed，0 failed，312 filtered out |
| `out_of_order_steer_rollbacks_release_the_turn_only_at_the_last_one`（新增） | `out_of_order_steer_rollbacks_release_the_turn_only_at_the_last_one` | exit 0，1 passed，0 failed，312 filtered out |
| `a_rollback_during_settle_does_not_defer_the_close`（新增） | `a_rollback_during_settle_does_not_defer_the_close` | exit 0，1 passed，0 failed，312 filtered out |
| `a_stale_generation_without_an_owner_does_not_defer_the_close`（新增，收尾） | `a_stale_generation_without_an_owner_does_not_defer_the_close` | exit 0，1 passed，0 failed，0 ignored，313 filtered out |
| `a_late_rollback_does_not_release_the_next_turns_steer`（新增） | `a_late_rollback_does_not_release_the_next_turns_steer` | exit 0，1 passed，0 failed，312 filtered out |

新增测试说明：

- `a_failed_steer_does_not_release_an_earlier_steers_turn`（P0 回归）：steer A 成功后其 prompt
  attempt 的 `cancelled` 终态进入 `suppressed_terminal`、turn 仍打开；A 的 `user_input_run_started`
  尚未处理时 `note_steer()` 得到 `2` 并 `abandon_steer(2)`。断言 `steer_pending()` 仍为真、turn 仍
  打开、没有终态帧；随后 A 的 run 被接管，其 `agent_event_done` 关闭 turn，唯一终态是
  `Completed`（`end_turn`），会话为 `Idle`。
- `out_of_order_steer_rollbacks_release_the_turn_only_at_the_last_one`：两个 steer 都失败，先
  `abandon_steer(2)`，断言 turn 仍打开、没有终态帧；再 `abandon_steer(1)`，集合为空后才重放保留的
  `cancelled` 终态并关闭 turn。
- `a_rollback_during_settle_does_not_defer_the_close`（P2 回归）：closer 以
  `finish_turn_observed(.., Some(0))` 进入 `settle` 后，`note_steer()` 与 `abandon_steer(1)` 均在
  `settle` 内完成。closer 返回后断言 turn 已关闭、发出 `Completed`（`end_turn`）、会话为 `Idle`，
  而不是保留终态等兜底。
- `a_stale_generation_without_an_owner_does_not_defer_the_close`（pre-settle 分支）：`begin_turn` 后
  `note_steer()` 得到 `1` 并立即 `abandon_steer(1)`，此时无 outstanding steer、无 continuation、无
  `suppressed_terminal`；随后直接以过期的期望值 `Some(0)` 调用 `finish_turn_observed`。断言 turn 已关闭
  （`active_turn().is_none()`）、恰好一个终态 `Completed`（`end_turn`）、会话为 `Idle`。与
  `a_rollback_during_settle_does_not_defer_the_close`（post-settle）互补：本用例在进入 `settle` 前就让
  generation 变化且无 owner。断言的是关闭结果、终态帧与会话状态，不是内部 generation 字段。本轮不改
  实现代码，未对它做反向破坏验证。
- `a_late_rollback_does_not_release_the_next_turns_steer`：turn 1 `note_steer() == 1` 后关闭；新 turn
  `begin_turn` 后 `note_steer()` 大于 1，`abandon_steer(1)` 不得清掉新 turn 的 steer，turn 仍打开、
  会话为 `Running`。

### 反向验证（第 6 轮，真实执行）

先记录 `shasum -a 256 peri-swarm/src/actor/reader.rs`：

```text
ecab2f281e4b9e417a86206ffc5da091fe7a6a8f6a212fb6eabf385c605d9b18  peri-swarm/src/actor/reader.rs
```

三次破坏均在 `reader.rs` 内做最小改动，跑完对应测试后立即恢复，再校验哈希一致。

破坏 1：把 `abandon_steer` 的 `let unowned = state.outstanding_steers.is_empty();` 改成
`let unowned = true;`（等同第 5 轮的 bool 语义）。两条 P0 测试均 exit 101：

```text
test actor::reader::tests::a_failed_steer_does_not_release_an_earlier_steers_turn ... FAILED
thread 'actor::reader::tests::a_failed_steer_does_not_release_an_earlier_steers_turn' (39338539) panicked at peri-swarm/src/actor/reader_test.rs:1508:5:
steer A still owns the turn
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 312 filtered out; finished in 0.01s
```

```text
test actor::reader::tests::out_of_order_steer_rollbacks_release_the_turn_only_at_the_last_one ... FAILED
thread 'actor::reader::tests::out_of_order_steer_rollbacks_release_the_turn_only_at_the_last_one' (39339145) panicked at peri-swarm/src/actor/reader_test.rs:1581:5:
steer 1 is still outstanding
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 312 filtered out; finished in 0.02s
```

破坏 2：去掉 `settle` 后守卫的 `&& state.steer_owns_turn()`（等同第 5 轮的等值语义），exit 101：

```text
test actor::reader::tests::a_rollback_during_settle_does_not_defer_the_close ... FAILED
thread 'actor::reader::tests::a_rollback_during_settle_does_not_defer_the_close' (39340264) panicked at peri-swarm/src/actor/reader_test.rs:1638:5:
a rolled-back steer must not defer the close
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 312 filtered out; finished in 0.01s
```

破坏 3：在 `begin_turn` 恢复 `state.steer_generation = 0;`（等同第 5 轮的跨 turn 归零），exit 101：

```text
test actor::reader::tests::a_late_rollback_does_not_release_the_next_turns_steer ... FAILED
thread 'actor::reader::tests::a_late_rollback_does_not_release_the_next_turns_steer' (39341381) panicked at peri-swarm/src/actor/reader_test.rs:1677:5:
the generation must not be reused across turns: 1
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 312 filtered out; finished in 0.02s
```

恢复后 `shasum -a 256 peri-swarm/src/actor/reader.rs` 仍为
`ecab2f281e4b9e417a86206ffc5da091fe7a6a8f6a212fb6eabf385c605d9b18`，与破坏前一致；四条新增测试
重跑均 exit 0。

### 全量门禁

- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib` → exit 0：

  ```text
  test result: ok. 313 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.24s
  ```

- `./scripts/cargo-rmcp-patched.sh clippy --locked -p peri-swarm --all-targets -- -D warnings` →
  exit 0，末行 `Finished \`dev\` profile [unoptimized + debuginfo] target(s) in 1.86s`（最后一次增量检查）。
- `./scripts/cargo-rmcp-patched.sh fmt -p peri-swarm -- --check` → exit 0。
- `git diff --check` → exit 0。
- `bash scripts/check-changed.sh` → exit 0，输出 `[check-changed] cargo check --locked -p peri-swarm`。

收尾补充：新增 pre-settle 用例后重跑 `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib`
→ exit 0，`test result: ok. 314 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.24s`；
上面 313 的计数是加入该用例前的真实输出（既有行的 `filtered out` 计数同理，加入该用例后会多 1）。同轮 `fmt -p peri-swarm -- --check`、`git diff --check`、
`bash scripts/check-changed.sh` 均 exit 0。

### 本次未覆盖

- 持续 steer 流（每次 `settle` 都有新 steer 接管）：turn 会一直保留终态，直到某个 closer 观察到
  无 owner 或安全网强关；每轮等待有上限，不构成总体截止时间。未构造该压力测试。
- 两个并发 steer 的「一成功一失败」乱序组合只覆盖了「都失败且逆序回滚」与「A 成功后 B 回滚且 A
  的 run_started 尚未到达」两种顺序；更细的交错（B 回滚与 A 的 run_started 同时进行）由 `Mutex`
  串行化，但未设计确定性测试。
- `abandon_steer` 的 re-pin 分支（更早 continuation 存在时把 run 重绑到当前 generation）没有测试：
  现有用例的回滚都发生在尚未接管时，没有一条在 continuation 已存在后回滚另一个 steer。该行为从
  第 5 轮保留，只经源码审查确认，未做运行时验证。
- `run_turn` 在两个长等待（300 秒 / 1800 秒）中被取消时仍没有 closer；这是既有窗口，见上文更正。
- 仍只覆盖 `ItemLog`；未直接取消服务层 `run_turn`，未用真实宿主计时复现服务分支，没有端到端复验。

## 评审回合补充（2026-11-24，第 7 轮）

> 第 8 轮修订：本轮的 `max_outstanding()`、接管记「当前 `steer_generation`」、continuation 终态
> 「不通过即丢弃」、`suppress_terminal` 的 `get_or_insert` 与「集合非空即不重放」均已被替换，见
> [第 8 轮](#评审回合补充2026-11-24第-8-轮)；本节其余结论与真实输出未变，保留作历史记录。

基线 `10b77bd99` 加本轮未提交改动；以下是在该 worktree 运行的 Rust 回归，不是端到端复验。
CodeRabbit 提出两条 Major，先用源码推演确认成立，再重构 steer 归属判定。代码只改
`peri-swarm/src/actor/reader.rs`、`peri-swarm/src/actor/reader_test.rs`，另加本记录与 issue 的对应
小节；`service.rs`（`steer_pending()` 调用不变）、store、schema、`Cargo.toml` 未改，未提交。

### 两条 Major

| 问题 | 触发序列 | 第 6 轮行为 | 本轮修复 |
|---|---|---|---|
| A：回滚后的 continuation 终态被滞留 | continuation 终态以期望值 `1` 通过过滤进入 `settle`；`settle` 期间 `note_steer()`（→2）后 `abandon_steer(2)` | `abandon_steer` 命中 `Some(run) if run.generation >= generation` 直接返回；post-settle 守卫见 `steer_generation` 变化且 `steer_owns_turn()`（continuation 仍在）→ 保留终态并返回。此后没有路径重放，turn 滞留到服务层 300 秒 / 1800 秒兜底 | 让位判据改为「`max_outstanding() > 快照`」：note 后立即回滚把最大值带回快照值，closer 继续正常关闭，终态得以发布 |
| B：失败 steer 把新 steer 的 ownership 转给旧 run | A 的 run 在 gen 1 被接管；B、C 分别 note 到 2、3；B 失败触发 `abandon_steer(2)` | re-pin 分支把 A 的 generation 改成当时的 `steer_generation`（3，属 C）；A 的终态通过 `run.generation == steer_generation` 检查并关闭 turn，清掉 C 的保留 | 删除 re-pin；continuation 终态过滤改为 `run.generation >= max_outstanding()`。A（1）不满足 3 → 丢弃、turn 保持打开；C 的 run 接替后才关闭 |

### 归属判定（`peri-swarm/src/actor/reader.rs`）

- owner token：`LogState::max_outstanding()` 返回 `outstanding_steers` 的最大值（空集合为 `0`），
  取代「`steer_generation` 是否变化」作为让位判据。`steer_generation` 仍是全局单调的分配器，只用于
  接管时给 run 记录 generation；关闭 turn 与 `begin_turn` 都不重置它，只清空集合、`continuation`、
  `suppressed_terminal`。
- `finish_turn_observed(request_id, outcome, expected_max_outstanding, source)`：
  - pre-settle：`Some(expected)` 且 `max_outstanding() > expected` → 保留终态并返回；
  - 快照 `max_outstanding()`，`settle` 后：`active` 不再匹配 → 返回；`max_outstanding() > 快照`
    → 保留终态并返回；否则关闭。
  - 即只有「`settle` 期间出现且仍未被回滚的新 steer」才让位；note 后立即回滚不再让位，判据不再是
    generation 是否变化。
- `dispatch_event`：
  - queued `TurnStarted` 的接管条件为 `queued && active.is_some() && !outstanding_steers.is_empty()`，
    `run.generation` 记接管时的 `steer_generation`；已接管的 run 单独存在时不接管第二个。
  - prompt attempt 终态：`steer_owns_turn()` 为真 → 以 `source: None` 存入 suppressed；否则以
    `Some(0)` 关闭（此时最大未撤销值为 `0`）。
  - continuation 终态：`run.request_id == running && run.generation >= max_outstanding()`，通过时以
    `Some(max_outstanding())` 关闭并传 `source: Some(running)`；不通过时丢弃（不抑制）。
  - legacy `None` request id 分支保持原样。
- `SuppressedTerminal { request_id, outcome, source }`：`abandon_steer` 只在集合清空后尝试重放；
  `source: None` 要求没有 continuation，`source: Some(id)` 要求当前 continuation 正是该 run。重放走
  `finish_turn_observed(.., Some(0), source)`，`source` 原样带回，重放期间再来新 steer 时按同一来源
  重新保留。re-pin 分支已删除，adopted run 不再被改写 generation。
- `service.rs` 未改逻辑：`steer_pending()` 仍是 `steer_owns_turn()` 的别名（集合非空或 continuation
  存在），语义仍是「仍有 steer / continuation 占有 turn」。

### 定向回归

命令均为 `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib -- <过滤词>`。
旧 17 + 新 4 共 21 条逐条运行，各 exit 0，各为
`1 passed; 0 failed; 0 ignored; 0 measured; 317 filtered out`。

| 测试 | 过滤词 | 结果 |
|---|---|---|
| `a_failed_steer_handoff_closes_the_turn_with_the_prompt_terminal` | 同名 | exit 0，1 passed |
| `a_steer_admitted_while_settling_keeps_the_turn_open` | 同名 | exit 0，1 passed |
| `a_terminal_kept_by_a_steer_guard_closes_the_turn_when_the_handoff_fails` | 同名 | exit 0，1 passed |
| `a_failed_timeout_close_kept_by_a_steer_guard_closes_when_the_handoff_fails` | 同名 | exit 0，1 passed |
| `a_terminal_decided_on_an_older_epoch_is_not_used_to_close` | 同名 | exit 0，1 passed |
| `a_steer_rolled_back_while_settling_lets_the_timeout_close_the_turn` | 同名 | exit 0，1 passed |
| `a_stale_decision_epoch_after_rollback_still_closes_the_turn` | 同名 | exit 0，1 passed |
| `a_deferred_lost_terminal_close_is_retried` | 同名 | exit 0，1 passed |
| `a_retry_does_not_close_after_the_continuation_terminal` | 同名 | exit 0，1 passed |
| `a_rollback_does_not_reuse_the_generation_a_later_steer_advances` | 同名 | exit 0，1 passed |
| `a_grace_close_waits_for_the_continuation_terminal` | 同名 | exit 0，1 passed |
| `a_grace_close_forces_the_turn_after_the_grace_without_terminal` | 同名 | exit 0，1 passed |
| `a_failed_steer_does_not_release_an_earlier_steers_turn` | 同名 | exit 0，1 passed |
| `out_of_order_steer_rollbacks_release_the_turn_only_at_the_last_one` | 同名 | exit 0，1 passed |
| `a_rollback_during_settle_does_not_defer_the_close` | 同名 | exit 0，1 passed |
| `a_stale_generation_without_an_owner_does_not_defer_the_close` | 同名 | exit 0，1 passed |
| `a_late_rollback_does_not_release_the_next_turns_steer` | 同名 | exit 0，1 passed |
| `a_rolled_back_steer_does_not_strand_the_continuation_terminal`（新增，Finding A） | 同名 | exit 0，1 passed |
| `a_failed_newer_steer_does_not_hand_the_turn_to_the_older_run`（新增，Finding B） | 同名 | exit 0，1 passed |
| `a_rolled_back_steer_still_lets_the_adopted_run_close_the_turn`（新增，B 的另一半） | 同名 | exit 0，1 passed |
| `a_rolled_back_steer_does_not_replay_the_prompts_terminal_for_a_live_run`（新增，prompt 终态） | 同名 | exit 0，1 passed |

旧用例中直接调用 `finish_turn_observed` 的 5 处补上 `source = None`（4 参数签名），断言未改。
新增测试说明：

- `a_rolled_back_steer_does_not_strand_the_continuation_terminal`（Finding A）：steer 1 的 queued run
  `req-2` 被接管后，其 `agent_event_done` 在暂停时钟下进入 `settle`；期间 `note_steer()`（→2）并
  `abandon_steer(2)`。断言 turn 已关闭、恰好一个 `Completed`（`end_turn`）终态、会话 `Idle`。
- `a_failed_newer_steer_does_not_hand_the_turn_to_the_older_run`（Finding B）：A 的 run `req-2` 在 gen 1
  接管；`note_steer()`→2、→3；`abandon_steer(2)`；A 的 `agent_event_done` 到达后断言 turn 仍打开、
  没有终态帧（C 仍 outstanding）；随后 `req-3` 的 `user_input_run_started` 被接管，`req-3` 的终态关闭
  turn，唯一终态为 `Completed`（`end_turn`），会话 `Idle`。
- `a_rolled_back_steer_still_lets_the_adopted_run_close_the_turn`（B 的另一半）：A 接管后
  `note_steer()`→2 并立即 `abandon_steer(2)`（无 C），A 的终态必须关闭 turn，唯一终态
  `Completed`（`end_turn`），会话 `Idle`。
- `a_rolled_back_steer_does_not_replay_the_prompts_terminal_for_a_live_run`：steer 1 的 prompt attempt
  `cancelled` 终态被保留、`req-2` 接管后，再 note→2 并回滚 2 和 1（集合清空）。断言 turn 仍打开、
  没有 `cancelled` 终态；`req-2` 的 `end_turn` 是唯一发布终态，会话 `Idle`。

### 反向验证（第 7 轮，真实执行）

先记录 `shasum -a 256 peri-swarm/src/actor/reader.rs`：

```text
fc6d38aeab183bb2070f705117c577311630ca3babb2c0e3e40f4f83a1b22af0  peri-swarm/src/actor/reader.rs
```

两次破坏都在 `reader.rs` 内做最小改动，跑完对应测试后立即恢复，再校验哈希一致。

破坏 1：把 post-settle 守卫改回第 6 轮形式
`if state.steer_generation != snapshot && state.steer_owns_turn()`（即恢复 Finding A），exit 101：

```text
test actor::reader::tests::a_rolled_back_steer_does_not_strand_the_continuation_terminal ... FAILED
thread 'actor::reader::tests::a_rolled_back_steer_does_not_strand_the_continuation_terminal' (39458506) panicked at peri-swarm/src/actor/reader_test.rs:1793:5:
assertion `left == right` failed: the continuation terminal must close the turn instead of waiting for the safety net
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 317 filtered out; finished in 0.01s
```

破坏 2：在 `abandon_steer` 恢复 re-pin（集合非空时把更早的 continuation 改绑到当前 generation，即恢复
Finding B），exit 101：

```text
test actor::reader::tests::a_failed_newer_steer_does_not_hand_the_turn_to_the_older_run ... FAILED
thread 'actor::reader::tests::a_failed_newer_steer_does_not_hand_the_turn_to_the_older_run' (39459720) panicked at peri-swarm/src/actor/reader_test.rs:1853:5:
assertion `left == right` failed: steer C still owns the turn
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 317 filtered out; finished in 0.03s
```

恢复后 `shasum -a 256 peri-swarm/src/actor/reader.rs` 仍为
`fc6d38aeab183bb2070f705117c577311630ca3babb2c0e3e40f4f83a1b22af0`。两处 panic 行号是当时（`cargo fmt`
重排测试调用点之前）的真实输出；当前文件对应断言在 `reader_test.rs:1825`、`:1885`（多行 `assert_eq!` 的
panic 位置即宏起始行，与断言同号）。

### 全量门禁

- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib` → exit 0：

  ```text
  test result: ok. 318 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.25s
  ```

- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm` → exit 0，合计 416 passed、0 failed、
  6 ignored：lib 318、main 0、`actor_runtime` 17（1 ignored）、`http_contract` 25、`items_pagination` 13、
  `loom_store` 0（3 ignored）、`mcp_injection` 4、`openai_hosted` 7、`rivet_actor` 0（2 ignored）、
  `session_resources` 17、`streaming` 15、Doc-tests 0。
- `./scripts/cargo-rmcp-patched.sh clippy --locked -p peri-swarm --all-targets -- -D warnings` → exit 0，
  末行 `Finished \`dev\` profile [unoptimized + debuginfo] target(s) in 9.77s`。
- `./scripts/cargo-rmcp-patched.sh fmt -p peri-swarm -- --check` → exit 0（先对 `reader_test.rs` 的调用点
  执行过一次 `fmt -p peri-swarm`，未改动 `reader.rs`，其 SHA-256 保持 `fc6d38ae…`）。
- `git diff --check` → exit 0。
- `bash scripts/check-changed.sh` → exit 0，输出 `[check-changed] cargo check --locked -p peri-swarm`。

### 本次未覆盖与残留窗口

- 首次保留的终态不可替换：prompt attempt 的 `cancelled` 先占用 `suppressed_terminal`，之后
  continuation 自己的终态被 `get_or_insert` 忽略。若随后该 steer 回滚，保留项是 prompt 终态而
  continuation 仍存在 → 不重放，turn 仍需兜底关闭。本轮按设计保留「首次保留」，未替换为更权威的
  来源。
- Finding B 中被丢弃的旧 run 终态不会重新尝试：A 的终态（gen 1 < C 的 3）直接丢弃；若 C 的 run
  在 host 侧从未启动，turn 只能由 300 秒 / 1800 秒兜底关闭。丢弃是刻意的：无法证明 A 的终态属于
  C 之后的 turn。
- 迟到 queued run 在另一个 steer outstanding 时仍会被接管：接管只检查集合非空，不校验该 run 对应
  哪个 steer，因此一个迟到（甚至已回滚）的 run 可以替换 `continuation`，旧 run 的终态随后被丢弃。
  第 6 轮的 `a_rollback_does_not_reuse_the_generation_a_later_steer_advances` 正依赖这种接管。
- 持续 steer 流（每轮 `settle` 都有新 steer 接管）没有全局截止时间：closer 每轮让位，仍只有服务层
  300 秒 / 1800 秒兜底。未构造压力测试。
- 服务层取消 `run_turn`（300 秒 / 1800 秒等待期间）仍没有 closer；既有窗口，未新增测试。
- 只覆盖 `ItemLog`；未直接取消服务层 `run_turn`，未用真实宿主计时复现服务分支，没有端到端复验。

## 评审回合补充（2026-11-24，第 8 轮）

基线 `10b77bd99` 加第 7 轮与本轮未提交改动；以下是在该 worktree 运行的 Rust 回归，不是端到端复验。
独立 verification 在第 7 轮代码上确认两条阻塞项，本轮修正并补齐守卫。代码改动同样只落在
`peri-swarm/src/actor/reader.rs`、`peri-swarm/src/actor/reader_test.rs`，另加本记录与 issue；
`service.rs`、store、schema、`Cargo.toml` 未改，未提交。

> 第 9 轮修订：本轮把认领顺序归因于 transport 对同一 session 的 FIFO 帧序，该理由不充分——run_started
> 到达顺序不能保证等于 reservation 顺序。第 9 轮由服务层 per-session 锁串行化 reservation 与
> enqueue/dispatch，并改正注释。本轮残留的「两个有来源终态之间首次保留」也已在第 9 轮修复。
> 本节其余真实输出与结论保留作历史记录。

### 两条阻塞项

| 问题 | 触发序列 | 第 7 轮行为 | 本轮修复 |
|---|---|---|---|
| 1：迟到接管继承当前 generation | A `note_steer()`→1 并派发；其 `user_input_run_started` 仍在 transport 的 60ms 合并窗口内时 C `note_steer()`→2；reader 才 ingest A 的 run_started | 接管把 `generation` 记为当前计数器 2；host 为 C 取消 req-2，req-2 的终态 `2 >= max(2)` 通过并关闭 C 仍拥有的 turn，C 的 run 与终态全部被忽略，session 变 `Idle` 而 host 仍在执行 | 接管认领**最老的未解决 generation**（`outstanding_steers.first()`）并从集合移除；本轮把顺序归因于 transport 的 FIFO 帧序，第 9 轮改为服务层串行化（见下） |
| 2a：continuation 终态进入 `settle` 后被保留却无人重放 | continuation 终态通过过滤进入 `settle`；期间 `note_steer()`→2，post-check 保留（`source=req-2`）；随后 `abandon_steer(2)` | 第 7 轮「集合非空即返回」；即使不返回，continuation 自己的 gen 1 仍在集合里，保留终态没有重放路径 | `abandon_steer` 删除「集合非空即返回」，改按保留终态的来源是否仍是当前 owner 判定；`source: Some(run)` 要求当前 continuation 正是该 run 且 `run.generation >= max_unresolved()` |
| 2b：continuation 终态在新 steer 之后到达被丢弃 | 先 `note_steer()`→2，再交付 continuation（gen 1）终态 | continuation 终态过滤 `run.generation >= max_outstanding()` 不通过 → 直接丢弃，`abandon_steer(2)` 后无从重放 | `run.request_id == running` 且 `run.generation < max_unresolved()` 时以 `source: Some(run)` 保留终态；`>=` 时才关闭 |

### 归属判定（`peri-swarm/src/actor/reader.rs`）

- `outstanding_steers` 语义改为「已派发、尚未被 queued run 认领、也未被回滚的 steer」；
  `max_outstanding()` 改名 `max_unresolved()`，返回该集合最大值（空集为 `0`）。
- queued `TurnStarted`：`queued && active.is_some()` 时认领 `outstanding_steers.first()`（最小
  generation）并从集合 `remove`，`ContinuationRun { request_id, generation: 认领值 }`；集合为空则
  不接管（迟到 run 在回滚后仍不被接管）。本轮注释写明 FIFO 假设；第 9 轮已改为服务层串行化的
  正确表述。
- continuation 终态：`run.request_id == running` 且 `run.generation < max_unresolved()` →
  `suppress_terminal(turn_request_id, outcome, Some(run))` 保留；`>=` → 以
  `Some(max_unresolved())` 关闭。不是当前 continuation 的 run 终态仍被丢弃（无法证明属于当前 turn）。
- `finish_turn_observed(request_id, outcome, expected_max_unresolved, source)`：快照改为
  `(max_unresolved(), continuation.request_id)`；pre-settle 仍是 `max > expected` 让位；post-settle
  改为 `max > 快照 max || continuation.request_id != 快照 continuation` 让位。接管会把认领的
  generation 移出集合，`max` 可能回到快照值，因此必须同时比较 continuation 身份。
- `suppress_terminal`：不再用 `get_or_insert`。已有 `source: None` 且新终态 `source: Some(_)` 时替换；
  其余保持首次保留。有来源的 continuation 终态优先于无来源的 prompt 终态。
- `abandon_steer(g)`：`remove(&g)` 失败即返回（已回滚、已被认领、或来自已关闭 turn）；删除
  「集合非空即返回」；仅当保留终态来源仍是当前 owner 时重放：
  - `source == None`：要求 `continuation.is_none()` **且**没有更老的未解决 steer（否则该 steer 的
    handoff 仍可能产生终态，prompt 终态尚不属于 turn）；
  - `source == Some(run_id)`：要求当前 `continuation.request_id == run_id` 且
    `run.generation >= max_unresolved()`。
  重放走 `finish_turn_observed(.., Some(0), 原 source)`；重放 `settle` 期间出现新 steer 时守卫会
  再次保留。
- 关闭 turn 与 `begin_turn` 仍清空集合 / `continuation` / `suppressed_terminal`，不重置
  `steer_generation`；`steer_owns_turn()` 仍为「集合非空 || continuation 存在」，`steer_pending()`
  语义不变；`note_steer`、legacy `None` request-id 帧行为不变；prompt attempt 终态的门禁
  （`steer_owns_turn()` 时抑制）不变，但存储规则由「无条件覆盖」改为「首次保留，且有来源终态替换
  无来源终态」。

### 定向回归

命令均为 `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib -- <过滤词>`。
旧 21 + 新 5 共 26 条逐条运行，各 exit 0，各为
`1 passed; 0 failed; 0 ignored; 0 measured; 322 filtered out`。

| 测试 | 结果 |
|---|---|
| `a_failed_steer_handoff_closes_the_turn_with_the_prompt_terminal` | exit 0，1 passed |
| `a_steer_admitted_while_settling_keeps_the_turn_open` | exit 0，1 passed |
| `a_terminal_kept_by_a_steer_guard_closes_the_turn_when_the_handoff_fails` | exit 0，1 passed |
| `a_failed_timeout_close_kept_by_a_steer_guard_closes_when_the_handoff_fails` | exit 0，1 passed |
| `a_terminal_decided_on_an_older_epoch_is_not_used_to_close` | exit 0，1 passed |
| `a_steer_rolled_back_while_settling_lets_the_timeout_close_the_turn` | exit 0，1 passed |
| `a_stale_decision_epoch_after_rollback_still_closes_the_turn` | exit 0，1 passed |
| `a_deferred_lost_terminal_close_is_retried` | exit 0，1 passed |
| `a_retry_does_not_close_after_the_continuation_terminal` | exit 0，1 passed |
| `a_rollback_does_not_reuse_the_generation_a_later_steer_advances` | exit 0，1 passed |
| `a_grace_close_waits_for_the_continuation_terminal` | exit 0，1 passed |
| `a_grace_close_forces_the_turn_after_the_grace_without_terminal` | exit 0，1 passed |
| `a_failed_steer_does_not_release_an_earlier_steers_turn` | exit 0，1 passed |
| `out_of_order_steer_rollbacks_release_the_turn_only_at_the_last_one` | exit 0，1 passed |
| `a_rollback_during_settle_does_not_defer_the_close` | exit 0，1 passed |
| `a_stale_generation_without_an_owner_does_not_defer_the_close` | exit 0，1 passed |
| `a_late_rollback_does_not_release_the_next_turns_steer` | exit 0，1 passed |
| `a_rolled_back_steer_does_not_strand_the_continuation_terminal` | exit 0，1 passed |
| `a_failed_newer_steer_does_not_hand_the_turn_to_the_older_run` | exit 0，1 passed |
| `a_rolled_back_steer_still_lets_the_adopted_run_close_the_turn` | exit 0，1 passed |
| `a_rolled_back_steer_does_not_replay_the_prompts_terminal_for_a_live_run` | exit 0，1 passed |
| `a_late_run_started_claims_the_oldest_steer_not_the_current_counter`（新增） | exit 0，1 passed |
| `a_retained_continuation_terminal_closes_the_turn_after_the_rollback`（新增） | exit 0，1 passed |
| `a_superseded_continuation_terminal_is_replayed_after_the_rollback`（新增） | exit 0，1 passed |
| `each_queued_run_claims_the_oldest_unclaimed_steer`（新增） | exit 0，1 passed |
| `a_continuation_terminal_replaces_the_retained_prompt_terminal`（新增） | exit 0，1 passed |

新增测试说明（paused clock 用于 2a）：

- `a_late_run_started_claims_the_oldest_steer_not_the_current_counter`（阻塞 1）：`note_steer()`→1、
  →2 后才 ingest A 的 `user_input_run_started`（`req-2`）；`req-2` 的 `cancelled` 终态到达后断言
  turn 仍打开且没有终态帧；`req-3` 的 run_started 认领 2，其 `end_turn` 关闭 turn，唯一终态为
  `Completed`（`end_turn`），会话 `Idle`。
- `a_retained_continuation_terminal_closes_the_turn_after_the_rollback`（阻塞 2a）：
  `req-2` 接管后其终态在暂停时钟下进入 `settle`；期间 `note_steer()`→2，closer 保留终态；断言 turn
  仍打开、无终态；`abandon_steer(2)` 后由保留的 continuation 终态关闭 turn（唯一 `end_turn` 终态、
  会话 `Idle`），不依赖 300 秒兜底。
- `a_superseded_continuation_terminal_is_replayed_after_the_rollback`（阻塞 2b）：`req-2` 接管后先
  `note_steer()`→2，再交付 `req-2` 的 `end_turn` 终态（被保留而非丢弃）；`abandon_steer(2)` 后由该
  终态关闭 turn。
- `each_queued_run_claims_the_oldest_unclaimed_steer`（认领顺序）：`note_steer()`→1、→2；
  `req-2`、`req-3` 依次 run_started；`req-2` 的终态在 C 已被 `req-3` 认领后不关闭 turn，只有 `req-3`
  的终态关闭。
- `a_continuation_terminal_replaces_the_retained_prompt_terminal`（来源优先）：prompt attempt 的
  `cancelled` 先占位；`req-2` 接管并 `note_steer()`→2 后，`req-2` 的 `end_turn` 终态替换占位项；
  `abandon_steer(2)` 后 turn 以 `end_turn` 关闭，`cancelled` 没有关闭过 live run。

### 全量门禁

- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib` → exit 0：

  ```text
  test result: ok. 323 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.25s
  ```

- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm` → exit 0，合计 421 passed、0 failed、
  6 ignored：lib 323、main 0、`actor_runtime` 17（1 ignored）、`http_contract` 25、`items_pagination` 13、
  `loom_store` 0（3 ignored）、`mcp_injection` 4、`openai_hosted` 7、`rivet_actor` 0（2 ignored）、
  `session_resources` 17、`streaming` 15、Doc-tests 0。
- `./scripts/cargo-rmcp-patched.sh clippy --locked -p peri-swarm --all-targets -- -D warnings` → exit 0，
  末行 `Finished \`dev\` profile [unoptimized + debuginfo] target(s) in 1.96s`。
- `./scripts/cargo-rmcp-patched.sh fmt -p peri-swarm -- --check` → exit 0。
- `git diff --check` → exit 0。
- `bash scripts/check-changed.sh` → exit 0，输出 `[check-changed] cargo check --locked -p peri-swarm`。

### 本次未覆盖与残留窗口

- 持续 steer 流（每轮 `settle` 都有新 steer 接管）仍没有全局截止时间：closer 每轮让位，只有服务层
  300 秒 / 1800 秒兜底。未构造压力测试。
- 服务层取消 `run_turn`（两个长等待期间）仍没有 closer；既有窗口，未新增测试。
- 只覆盖 `ItemLog`；没有端到端复验，未用真实宿主计时复现 60ms 合并窗口。
- 认领依赖「同一 session 的 `user_input_run_started` 帧按派发顺序到达」这一 FIFO 假设（transport
  串行转发）；若未来出现重放或并发注入同一 session 的 run_started，认领顺序需要重新论证。
  **第 9 轮已修正**：transport 帧序本身不能保证认领顺序；改为服务层 per-session 锁把每个 steer 的
  `note_steer` 与 enqueue/dispatch 串行化，宿主按 enqueue 顺序启动 run，因此 run_started 顺序等于
  认领顺序。见[第 9 轮](#评审回合补充2026-11-24第-9-轮)。
- `suppress_terminal` 的首次保留语义仍有残留：两个**有来源**终态之间首个保留，若其后 continuation 被
  更晚的 run 替换，较早保留的终态不会重放（其来源已不是 owner）。第 7 轮的「prompt 终态先占位导致
  continuation 终态被忽略」不再可达：有来源终态会替换无来源终态。
  **第 9 轮已修复**：新终态来源等于当前 `continuation.request_id` 时替换较早的、来源不同的保留项；
  同一来源的第二个终态仍保留首个 outcome。
- 已被替换的 continuation run 的终态仍直接丢弃（`request_id` 不是当前 continuation）：若新 steer 的
  handoff 随后失败，turn 只能由兜底关闭。这是第 7 轮 Finding B 的既有取舍，本轮未改。
- 乱序回滚只移除自身；迟到旧 turn 的回滚不影响新 turn（第 6/7 轮契约保持），本轮未新增该场景测试。
- 矛盾状态：`dispatch_steer` 报错但宿主已启动该 run 时，`abandon_steer` 回滚的是未被认领的 generation；
  迟到的 `user_input_run_started` 会认领**另一个**等待中 steer 的 generation，该 run 的终态随后关闭那个
  steer 的 turn。仅在 `ItemLog` 级 probe 确认，未做服务层复现，本轮不修。

## 评审回合补充（2026-11-24，第 9 轮）

基线 `01f2fe089`；以下是在该 worktree 运行的 Rust 回归，不是端到端复验。CodeRabbit 在该 head 上提出
3 条 Major，均确认成立并修正。代码改动只落在 `peri-swarm/src/actor/reader.rs`、
`peri-swarm/src/actor/reader_test.rs`、`peri-swarm/src/actor/service.rs`、
`peri-swarm/src/actor/service_test.rs`，另加本记录与 issue；store、schema、`Cargo.toml` 未改，未提交。

### 三条 findings

| 问题 | 可达交错 | 修复 |
|---|---|---|
| 1：`suppress_terminal` 永久保留过时 continuation 的终态 | A(gen1) 被接管 → A 终态到达时 B(gen2) 已 note → 保留 `source=A` → B 的 run_started 接管 gen2 → C(gen3) note → B 终态到达（`gen2 < 3`）因已有 `source=A` 被丢弃 → C 派发失败 `abandon_steer(3)` → 保留项 `source=A` 不是当前 continuation(B)，不能重放；B 的终态已被消费 → turn 等 300 秒兜底 | `suppress_terminal` 增加替换规则：保留项与新 `source` 都是 `Some` 且不同，**且**新 `source` 等于当前 `continuation.request_id` → 替换；同 source 与其余情况保留首个 outcome，不破坏 `Failed`/`Completed` 双终态语义 |
| 2：认领顺序可与 reservation 顺序相反 | `note_steer()` 与 `dispatch_steer()`（snapshot → enqueue → dispatch）之间没有 per-session 锁；两个并发 steer 可能后 reservation 先 enqueue/dispatch，reader 把最老 generation 认领给先启动的 run；较早的 dispatch 失败后它的 generation 已被认领无法回滚，较晚的 generation 永远 unresolved，turn 卡住 | `SessionRuntime` 新增 `steer: AsyncMutex<()>`，`steer()` 内串行化 `note_steer` → enqueue/dispatch → 失败回滚；`epoch == 0` 先释放锁再 `run_turn`（锁不覆盖整轮 turn），`last_seq` 在锁外 |
| 3：`finish_turn_observed` 关闭前未确认终态仍属于当前 owner | 调用方在锁内算出 `expected_max_unresolved`，释放锁后 `finish_turn_observed` 再取快照；两次 `parking_lot::Mutex` 获取之间（线程窗口，不是 await 窗口）新 run 接管使 `max_unresolved` 回落，入口 `snapshot.0 > expected` 放行，退出比较也因快照已含新 continuation 而不拦，结果用被超越的终态关闭了新 run 拥有的 turn | 在真正清空 turn 之前（退出块）做**单点** owner 校验，仅当 `expected_max_unresolved.is_some()`：`source: Some(run)` 要求 `continuation.request_id == run`；`source: None` 要求 `continuation.is_none()`；不匹配走 `suppress_terminal(...)` 并 return。入口块不重复校验：有入口校验时退出校验与既有 `continuation != snapshot.1` 严格等价，属同一规则的两份维护点；决策值与入口快照来自两个更早的临界区，关闭前是唯一仍有效的判定位置。`expected = None` 的无条件 closer（超时 / 丢失终态兜底）行为不变 |

### 实现要点（`peri-swarm/src/actor/reader.rs`、`peri-swarm/src/actor/service.rs`）

- `reader.rs:391` `suppress_terminal`：替换条件改为「无保留项 / 无来源被有来源替换 / 两个不同来源且新来源
  是当前 continuation」；同一来源的第二个终态不覆盖首个 outcome。
- `reader.rs:421` 新增 `LogState::terminal_owner_matches(source)`：`Some(run)` 要求当前
  `continuation.request_id == run`，`None` 要求 `continuation.is_none()`。
- `reader.rs:1038` 退出块注释与 `reader.rs:1053` 的 `superseded`：owner 校验只在这里，紧邻清空 turn
  之前（仍只在 `expected_max_unresolved.is_some()` 时生效）；其余两条比较（`max_unresolved` 回落、
  continuation 身份）不变，`expected = None` 不校验，无条件关闭语义保持。
- 收尾收敛（第 9 轮验证后）：入口块不再重复 owner 校验。有入口校验时退出校验与既有
  `continuation != snapshot.1` 严格等价，属同一规则的两份维护点；决策值与入口快照来自两个更早的
  临界区，因此只在真正关闭前统一复核一次。入口原有的 `snapshot.0 > expected` 判断保留。
- 五个终态分支 / 三个调用点逐一确认：prompt attempt 终态（`reader.rs:689` 判定、`:758` 调用，
  `source: None`）、continuation 终态（`:721` 判定、`:758` 调用，`Some(run)`）、legacy 无 request-id
  （`:748` 判定、`:758` 调用，`None`）、`abandon_steer` 重放（`:1414`，`Some(0)` + 原 source）、
  `finish_turn` 无条件关闭（`:961`，`None`）。前四个的 source 与当前 owner 一致时行为不变；
  `expected = None` 完全不变。
- `service.rs:151` `SessionRuntime::steer`（`AsyncMutex<()>`，与 `admission` 并列）：只串行化
  reserve → enqueue → dispatch → rollback，不覆盖模型 turn，且在 `admission` 释放后获取，不与其形成反向
  嵌套。`service.rs:761` 的 `steer()` 在锁内 `note_steer` 与 `dispatch_steer`，失败时锁内
  `abandon_steer(epoch)`；`epoch == 0` 先离开锁再 `run_turn`。
- `reader.rs:338`（`outstanding_steers` 文档）与 `reader.rs:650`（queued `TurnStarted` 注释）改正 FIFO
  表述：正确的不变量是「服务层串行化 reservation 与 enqueue/dispatch，宿主按 enqueue 顺序启动 run，
  因此 run_started 顺序 == 认领顺序」，不再声称 transport 天然按 dispatch 顺序转发。

### 定向回归

命令均为 `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib -- --exact
<模块路径>::<测试名>`（reader 测试在 `actor::reader::tests`，service 测试在
`actor::service::service_test`；只写测试名会 0 matched），6 条新增测试各 exit 0，各为
`1 passed; 0 failed; 0 ignored; 0 measured; 328 filtered out`。

| 测试 | 覆盖 | 结果 |
|---|---|---|
| `a_newer_continuation_terminal_replaces_the_superseded_one`（`reader_test.rs:2675`） | 修复 1：A 终态保留 → B 接管 → C note → B 终态替换 → `abandon_steer(3)` 后以 B 的 `end_turn` 关闭，会话 `Idle`；同 source 第二个终态不覆盖首个 outcome | exit 0，1 passed |
| `a_terminal_from_a_run_the_turn_no_longer_continues_does_not_close`（`reader_test.rs:2769`） | 修复 3：`continuation=req-9` 时直接调 `finish_turn_observed("req-1", Completed, Some(0), Some("req-3"))` → turn 仍打开、无终态帧、保留项仍在；随后 req-9 终态正常关闭 | exit 0，1 passed |
| `a_prompt_terminal_does_not_close_a_turn_a_continuation_owns`（`reader_test.rs:2838`） | 修复 3：`source: None` + `continuation=Some(req-9)` + `Some(0)` → 不关闭；随后 req-9 终态正常关闭 | exit 0，1 passed |
| `a_prompt_terminal_in_settle_yields_to_a_run_adopted_meanwhile`（`reader_test.rs:2908`） | 修复 3 的生产派发路径：`ingest` 投递 prompt 终态（`cancelled`）进入 `settle`；期间 note gen1 + 回滚、note gen2 并由 req-2 认领（`max_unresolved()` 回到 0）；关闭者让位并保留 prompt 终态（`source: None`），req-2 的 `end_turn` 才关闭 turn 并置 `Idle` | exit 0，1 passed |
| `concurrent_steers_dispatch_in_reservation_order`（`service_test.rs:432`） | 修复 2：`AcpChild::for_test` + `mpsc_transport_pair`，第一个 snapshot 延迟 150ms 后并发两个 steer，断言 dispatch 的 `inputIds[0]` 顺序为 `["u1","u2"]`；首个 snapshot 信号等待加 5s 超时，回归时失败而不是悬挂 | exit 0，1 passed |
| `a_failed_dispatch_rolls_back_the_steer_and_the_next_one_advances`（`service_test.rs:570`） | 修复 2：u1 的 dispatch 回 RPC 错误 → `steer` 返回 `Err(QueueUnavailable)`、`steer_pending() == false`、`steer_generation() == 1`；随后 steer 推进到 generation 2 | exit 0，1 passed |

新增测试说明：

- 修复 1 的测试全部为 `ItemLog` 级 `ingest`：A 的终态用 `cancelled`、B 的用 `end_turn`；同一 source
  的第二条终态用 `end_turn`，断言保留项仍是首个 `cancelled`。
- 修复 3 的两条直接调用私有 `finish_turn_observed`，第一条先断言 turn 仍打开、无 `TurnEvent::Completed`
  / `Failed`、`LogState::suppressed_terminal` 仍在，再交付 req-9 的 `end_turn`，断言唯一终态并置 `Idle`。
- 修复 3 的第三条走生产派发路径：`log.ingest("peri/agent_event_done", run_terminal("req-1", "cancelled"))`
  经 `dispatch_event` 判定为 prompt attempt 终态（`expected = Some(0)`、`source = None`）后进入 `settle`；
  paused clock 下主任务睡 1ms 后依次 `note_steer()`→1、`abandon_steer(1)`、`note_steer()`→2、`ingest`
  req-2 的 `user_input_run_started` 认领 gen2（`max_unresolved()` 回到 0）。断言 turn 仍打开、无终态帧、
  保留项为 `req-1`/`source: None`/`cancelled`；随后 req-2 的 `end_turn` 关闭 turn 并置 `Idle`。它与
  `reader_test.rs:1410` 的 `a_rollback_does_not_reuse_the_generation_a_later_steer_advances` 分工：后者
  直接调用 `finish_turn_observed(.., Some(1), None)`，固定「决策令牌 stale、回滚不复用 gen1」的白盒路径；
  前者固定「生产 `ingest` 判定 + `settle` 期间接管」的完整轨迹。
- 修复 2 的服务级测试不依赖随机 sleep：responder 收到 u1 的 snapshot 后才放行 u2 的 spawn；u1 的 snapshot
  回复单独延迟 150ms，其它 RPC 立即回复。去掉锁时 u2 的 enqueue/dispatch 必然先完成，顺序断言反转。
  测试结束 drop service/runtime 关闭 client，responder 的 `recv()` 返回 `None` 后 join，无悬挂任务。

### 反向验证（第 9 轮，真实执行，`/tmp/peri-rev9` 与收尾收敛 `/tmp/peri-converge-check` 副本）

- 去掉修复 1 的替换分支（恢复「首个有来源终态保留」）：
  `a_newer_continuation_terminal_replaces_the_superseded_one` FAILED，exit 101，
  `panicked at peri-swarm/src/actor/reader_test.rs:2722`，`left: Some("run-a") right: Some("run-b")`，
  `0 passed; 1 failed; 0 ignored; 0 measured; 327 filtered out`。
- 去掉修复 3 的 owner 校验（收敛前为入口与退出两处，同时删除）：两条新测试均 FAILED，exit 101，
  `reader_test.rs:2791`（`left: None right: Some("req-1")`，`a superseded run's terminal must not close the adopted run's turn`）
  与 `reader_test.rs:2858`（同一断言），各 `0 passed; 1 failed`。
- 收尾收敛后重跑（`/tmp/peri-converge-check` 完整副本）：代码只保留退出块一处校验，只删除这一处即
  同两条测试 FAILED，exit 101，位置与断言同上（`reader_test.rs:2791`、`:2858`）。两处并存时单删任一条
  都不失败（收尾评审结论），因此收敛后这一条删除实验同时证明单点校验仍被两条测试覆盖。
- 新增生产路径测试的变异验证（真实执行，`/tmp/peri-mutation-r10` 完整副本，副本已删除）：
  - 删除 `finish_turn_observed` 退出块整个 `superseded` 校验后，
    `a_prompt_terminal_in_settle_yields_to_a_run_adopted_meanwhile` FAILED，exit 101，
    `panicked at peri-swarm/src/actor/reader_test.rs:2941`，
    `assertion left == right failed: the prompt terminal must not close the turn the adopted run owns`，
    `left: None right: Some("req-1")`，`0 passed; 1 failed; 0 ignored; 0 measured; 328 filtered out`。
  - 只删除 owner 项（`expected_max_unresolved.is_some() && !state.terminal_owner_matches(source)`）时，
    新测试仍通过：该交错发生在 `settle` 期间，入口快照的 continuation 为 `None`，退出比较
    `continuation != snapshot.1` 已经拦住；在单线程测试模型里 `source: None` 的 owner 项与这条快照比较
    等价，只有「决策锁与入口快照之间的跨线程窗口」才单独需要 owner 项。同一变异下两条白盒测试
    `a_terminal_from_a_run_the_turn_no_longer_continues_does_not_close`（`reader_test.rs:2791`）与
    `a_prompt_terminal_does_not_close_a_turn_a_continuation_owns`（`reader_test.rs:2858`）FAILED，
    `0 passed; 2 failed`，exit 101——单点 owner 项的独立覆盖仍由这两条直接调用测试承担。
  - 恢复 `reader.rs` 后新测试再次通过（exit 0，`1 passed`）；副本 `reader.rs` SHA-256 与工作树一致
    （`770c80a6a301ce9cc6460cbdf308f99799ad83c3ccbd8c7b6d171625f0154b1b`）。
- 去掉修复 2 的锁（保留 note → dispatch → 回滚序列）：
  `concurrent_steers_dispatch_in_reservation_order` FAILED，exit 101，
  `panicked at peri-swarm/src/actor/service_test.rs:550`，`left: ["u2", "u1"] right: ["u1", "u2"]`，
  `0 passed; 1 failed`。同一次运行中 `a_failed_dispatch_rolls_back_the_steer_and_the_next_one_advances`
  仍通过——它校验回滚语义，不单独覆盖并发顺序；顺序覆盖由前一条测试承担。
- 上述临时修改均在 `/tmp` 副本内完成（`/tmp/peri-rev9`、`/tmp/peri-converge-check`、
  `/tmp/peri-mutation-r10`），未改动 worktree；副本随后删除。

### 全量门禁

- `./scripts/cargo-rmcp-patched.sh fmt -p peri-swarm -- --check` → exit 0。
- `./scripts/cargo-rmcp-patched.sh clippy --locked -p peri-swarm --all-targets -- -D warnings` → exit 0，
  末行 `Finished \`dev\` profile [unoptimized + debuginfo] target(s) in 2.34s`。
- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib` → exit 0：

  ```text
  test result: ok. 329 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.28s
  ```

- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm` → exit 0，合计 427 passed、0 failed、
  6 ignored：lib 329、main 0、`actor_runtime` 17（1 ignored）、`http_contract` 25、`items_pagination` 13、
  `loom_store` 0（3 ignored）、`mcp_injection` 4、`openai_hosted` 7、`rivet_actor` 0（2 ignored）、
  `session_resources` 17、`streaming` 15、Doc-tests 0。
- `git diff --check` → exit 0。
- `bash scripts/check-changed.sh` → exit 0。

### 本次未覆盖与残留窗口

- 修复 2 的测试只覆盖两个并发 steer、以及单个 steer 的 dispatch 失败回滚；未覆盖三个以上并发、以及
  `epoch == 0` 路径在释放锁后的 `run_turn` 与后续 steer 的并发（既有语义），没有真实 host / Rivet actor
  并发 RPC 的端到端复验。
- 新残留：串行化点使宿主 RPC 无总超时时，后续 steer 会排队等待（锁被 snapshot / enqueue / dispatch /
  回滚的 RPC 持有）；宿主没有总超时，等待没有截止时间。
- 既有残留：steer future 在 `note_steer` 之后、`abandon_steer` 之前被取消时，已 noted generation 没有
  drop 清理；`outstanding_steers` 会一直保留该 generation。
- 残留不变：「enqueue 成功但 dispatch 失败、宿主之后仍启动该 input」的矛盾状态仍未复现与修复；迟到
  `user_input_run_started` 会认领另一个等待中 steer 的 generation。
- 已被替换的 continuation run 终态仍直接丢弃（`request_id` 不是当前 continuation）；若新 steer 的
  handoff 随后失败，turn 只能由兜底关闭（第 7 轮 Finding B 取舍）。
- 持续 steer 流仍没有全局截止时间；服务层取消 `run_turn` 的时序仍无测试；没有端到端复验。
- 认领顺序的测试缺口：并发服务测试只断言 dispatch RPC 顺序（`inputIds[0]`），未验证 `run_started`
  到达 reader 的顺序；「宿主按 enqueue 顺序启动 run」与「每个 dispatched input 恰好一个 `run_started`」
  仍是假设（代码依据是服务层 per-session 锁 + 宿主队列语义，但没有测试）。
- `abandon_steer` 在 steer 锁内可能 await：重放路径调用 `finish_turn_observed`，其中有 `settle()` 与
  approval 结算的 store I/O，因此后续 steer 的排队时间不只是宿主 RPC 往返。
- **第 10 轮已修复**：本轮锁把 reservation 与 enqueue/dispatch 串行化后，等待该锁期间 turn 仍可换代
  （`mode=Turn` 输入走 `run_pending_turn`/`begin_turn`，不取 steer 锁）。旧 `note_steer()` 只检查
  `state.active.is_some()`，等待者拿到锁后会把为旧 turn 接纳的输入派发进新 turn。第 10 轮以
  `note_steer_for(admitted_turn)` 在同一次 `state.lock()` 内绑定准入 turn，换代时拒绝而不派发；
  见[第 10-11 轮](#评审回合补充2026-11-24第-10-11-轮)。
- 验证记录：owner 校验收敛为单点后由两条直接调用 `finish_turn_observed` 的白盒测试（`reader_test.rs:2769`、
  `reader_test.rs:2838`）与一条生产 `ingest` 路径的 paused-clock 测试（`reader_test.rs:2908`）覆盖。新增了
  paused-clock 下的生产路径复现（`settle` 期间接管且 continuation 身份变化）；仍无随机/压力交错——多线程
  决策锁与入口快照之间的窗口、多个并发 steer 与接管同时发生都没有复现。

## 评审回合补充（2026-11-24，第 10-11 轮）

基线 `f8873881d`；以下是在该 worktree 运行的 Rust 回归，不是端到端复验。CodeRabbit 在该 head 上提出
1 条 Major 与 1 条 Minor，均确认成立并修正。代码改动只落在 `peri-swarm/src/actor/reader.rs`、
`peri-swarm/src/actor/service.rs`、`peri-swarm/src/actor/service_test.rs`（`reader_test.rs` 零改动，测试助手
`note_steer()` 保持原语义），另加本记录与 issue；store、schema、`Cargo.toml` 未改，未提交。

第 11 轮是同一未提交改动集的返工：修正本改动集三处表述与重试语义——正例注释与验收记录中被证伪的
“`accept_input` 层无法确定性构造负例”、验收记录中官方帧“已经发布”的无条件断言、issue 中的同一断言；
重试语义按 `existing_input`（`service.rs:403`-`427`）复查后维持第 10 轮结论（同一 `input_id` 返回
`Disposition::Existing` 且不执行，新 `input_id` 才重新准入）；两处残留窗口照旧登记；并把 `accept_input`
接线测试从 1 条补到 2 条（正例抓变异、负例证日志层换代交错在公共入口被拒）。因此全量门禁数字以第 11 轮返工后
为准（lib 332、整 crate 430）；此前的 331/429（第 11 轮首次补测后）与更早的 330/428（第 10 轮）是返工
前实测值，予以保留。

### 两条 findings

| 问题 | 可达交错 | 修复 |
|---|---|---|
| Major：steer 未绑定准入 turn | `accept_input` 在 `admission` 锁内记录 `running` 与准入时的 `target`（旧 turn），记录 user item 后释放锁；`steer` 等待 `runtime.steer` 期间旧 turn 关闭、另一个 `mode=Turn` 输入经 `run_pending_turn`/`begin_turn` 启动新 turn（不取 steer 锁）；等待者拿到锁后旧 `note_steer()` 只检查 `active.is_some()`，为旧 turn 接纳的输入分配 generation 并 dispatch 进新 turn，新 turn 的 run 认领该 generation 并以其终态关闭它——输入归属错误 | `ItemLog` 新增 `note_steer_for(admitted_turn) -> SteerReservation`（`Reserved(u64)` / `NoTurn` / `OtherTurn`），判定与插入在同一次 `state.lock()`；`steer` 增加 `admitted_turn` 参数，锁内 match：`Reserved` 锁内派发、失败锁内 `abandon_steer(epoch)` 并返回原错误；`NoTurn` 释放锁后走 `run_turn` 兜底；`OtherTurn` 释放锁后返回 `turn_in_progress()`，不派发 |
| Minor：顺序测试依赖 150ms 定时 | `concurrent_steers_dispatch_in_reservation_order` 对第一个 snapshot 回复固定 `sleep(150ms)`；去掉锁时若 u2 任务在 150ms 内没有被调度，dispatch 顺序仍可能是 `["u1","u2"]`，测试误通过 | 回复改为显式同步：responder 收到第一个 snapshot 后先发信号，再等 release 信号才回复，同时继续服务后续 RPC；测试在 spawn u2 后有界等待（1s）“responder 看到第二个 snapshot”，随后放行。无锁时信号立即到达 → 立即放行 → dispatch 顺序为 `["u2","u1"]`，断言失败；有锁时超时后放行 → `["u1","u2"]`。唯一时间量是这个 1s 上界，只影响有锁路径的测试时长 |

### 实现要点（`peri-swarm/src/actor/reader.rs`、`peri-swarm/src/actor/service.rs`）

- `reader.rs:354` 新增 `pub(crate) enum SteerReservation`：`Reserved(u64)`（`reader.rs:356`）、
  `NoTurn`（`:358`）、`OtherTurn`（`:361`）。
- `reader.rs:384` `LogState::reserve_steer(admitted: Option<&str>)` 是**唯一**的 generation 分配位置：
  `active` 为 `None` → `NoTurn`；`admitted` 与 `active` 不符 → `OtherTurn`；相符（或 `admitted = None`）→
  递增 `steer_generation`、插入 `outstanding_steers` 并返回 `Reserved`。判定与插入都在调用方已持有的
  `state.lock()` 内，不存在“先检查后插入”的窗口。
- `reader.rs:1411` `note_steer_for(admitted_turn)` 是生产入口；`reader.rs:1387` `note_steer()` 改为
  `#[cfg(test)]` 测试助手：语义仍是“任意 active turn 都分配、无 active 返回 0”，内部调用
  `reserve_steer(None)` 并复用同一判定，不复制逻辑；`reader_test.rs` 因此零改动。
- `service.rs:761` `steer(..., turn_id, admitted_turn)`；`service.rs:776` 在 `runtime.steer` 锁内调用
  `note_steer_for` 并按三态 match：`Reserved`（`:777`）锁内 `dispatch_steer`，失败锁内
  `abandon_steer(epoch)` 后返回原错误；`NoTurn`（`:788`）置 `run_as_turn = true`，锁外（`:798`-`:799`）走
  `run_turn`；`OtherTurn`（`:795`）返回 `SwarmError::turn_in_progress()`（`Conflict` /
  `turn_in_progress`，details `{"suggest":"steer"}`）。锁仍覆盖 reserve + dispatch + 回滚，
  `run_turn` 与 `last_seq` 在锁外。
- `service.rs:1856`-`1864` `accept_input` 在 `admission` 锁内**只读一次** turn slot：
  `let admitted_slot = runtime.turn.borrow().clone()`，`running = admitted_slot.is_some()`（与
  `is_running()` 的 `turn.borrow().is_some()` 等价）。turn 的关闭不经过 `admission`；若在 receipt 写入与
  `record_user_input` 的 await 之后二次读取，窗口内关闭会让 `running` 仍为真而二次读取得到 `None`，
  `.expect()` 随之 panic。slot 只会在 `run_turn` 内、持有 `admission` 时写入（`service.rs:576`-`583`），
  而 `accept_input` 全程持有 `admission`，因此窗口内 slot 只可能 Some→None，不会换成另一个 turn。后续统一
  使用该快照：控制输入分支借用（`service.rs:1925` `admitted_slot.as_ref()`），running 分支以
  `admitted_slot.request_id` 作为 `admitted_turn`（`service.rs:1943`-`1945`），`expect` 由同一快照保证。
  `has_open_turn()` 判定与 receipt 写入顺序不变；控制分支的判定条件与写入顺序也不变，但取消目标改由准入
  快照决定（`service.rs:1925`-`1927` 的 `cancel_turn(logical_id, Some(&admitted.request_id))`）：旧实现
  在 await 之后重新读取 turn，取到的是当时的 turn；现在 `expected` 是准入时的 request id，窗口内换代时
  它与当前 slot 不符，`cancel_turn` 直接返回而不取消替换后的 turn（`service.rs:950`-`952`）；取消目标
  （准入时的 turn）与当前 turn 在窗口内可能不一致，这是该分支相对旧实现唯一可观察的差异。
- `service.rs:140` 的 `SessionRuntime::steer` 注释补充：该锁同时串行化“准入 turn 是否仍是当前 turn”的
  判定；`NoTurn` 兜底改称，不再使用 `epoch == 0` 表述。

### 定向回归

命令为 `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib -- --exact
actor::service::service_test::<测试名>`；返工后 `a_steer_admitted_for_a_closed_turn_is_rejected_instead_of_dispatched`、
`concurrent_steers_dispatch_in_reservation_order`、`an_accepted_steer_is_dispatched_with_the_admission_turn` 与新增
负例四条各跑 1 次，均 exit 0，各为 `1 passed; 0 failed; 0 ignored; 0 measured; 331 filtered out`（补负例后 lib
共 332 条）。`a_failed_dispatch_rolls_back_the_steer_and_the_next_one_advances` 的结果是第 10 轮实测，返工后
由 lib 全量覆盖，未单跑。

| 测试 | 覆盖 | 结果 |
|---|---|---|
| `a_steer_admitted_for_a_closed_turn_is_rejected_instead_of_dispatched`（`service_test.rs:670`，新增） | Major：`begin_turn("req-2","turn_2")` + turn slot `req-2`，以准入 turn `req-1` 调 `service.steer`；先断言 responder 未收到任何 `session/input/dispatch`（`service_test.rs:731`，失败时打印实际 input id），再断言错误为 `TurnInProgress`/`Conflict`、`steer_generation() == 0`、`steer_pending() == false`、active 仍为 `req-2` | exit 0，1 passed |
| `concurrent_steers_dispatch_in_reservation_order`（`service_test.rs:440`，重写放行逻辑） | Minor：第一个 snapshot 回复等 release 信号；第二个 snapshot 信号有 1s 上界；断言 dispatch 顺序 `["u1","u2"]`（`service_test.rs:568`）。有锁路径每次约 1.01s | exit 0，1 passed |
| `a_failed_dispatch_rolls_back_the_steer_and_the_next_one_advances`（`service_test.rs:587`，调用点补 `admitted_turn`） | 既有覆盖不变：u1 dispatch 回 RPC 错误 → `QueueUnavailable`、`steer_pending() == false`、generation 1；下一次 steer 推进到 2 并持有 turn | exit 0，1 passed |
| `an_accepted_steer_is_dispatched_with_the_admission_turn`（`service_test.rs:771`，第 11 轮新增） | 接线：`accept_input` 把 `admission` 快照里的准入 turn（`req-1`）传给 `steer`。断言 outcome 为 `Inserted`、`pending_turn` 为空、responder 收到的 dispatch 恰为 `["u1"]`（5s 有界等待，无固定 sleep）、`steer_generation() == 1`、`steer_pending() == true`、active 仍为 `req-1` | exit 0，1 passed |
| `a_steer_accepted_into_a_turn_that_is_replaced_while_waiting_is_rejected`（`service_test.rs:872`，第 11 轮返工新增） | 日志层直接构造的换代交错（`finish_turn` + `begin_turn`，不经过 `run_pending_turn`）：先持有 `runtime.steer`；`accept_input` 写入 receipt（准入快照已为 `req-1`）后，关闭 `req-1`、`begin_turn("req-2","turn_2")`，并在 `admission` 内把 slot 改写为 `req-2`，再放锁。断言结果为 `Err` 且 code `TurnInProgress` / kind `Conflict`、responder 未收到 dispatch（`try_recv().is_err()`）、`steer_generation() == 0`、`steer_pending() == false`、active 为 `req-2`。不抓常量实参变异（见下文分工） | exit 0，1 passed |

顺序测试第 10 轮重复运行 5 次，全部 exit 0，输出均为
`test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 329 filtered out; finished in 1.00s`–`1.01s`
（即那 1s 上界，有锁路径不会提前放行）；第 11 轮单跑 1 次，`1 passed ... 330 filtered out; finished in
1.01s`，本次未重复 5 次。

新增测试说明：

- 两条新测试的断言顺序各自服务于自己的反向验证。第 10 轮的
  `a_steer_admitted_for_a_closed_turn_is_rejected_instead_of_dispatched` 先断言 dispatch
  （`service_test.rs:731`）、后 `expect_err`（`service_test.rs:735`），反向验证时失败信息直接是实际派发的
  input id；第 11 轮负例 `a_steer_accepted_into_a_turn_that_is_replaced_while_waiting_is_rejected` 相反，先
  `expect_err`（`service_test.rs:970`）、后断言 dispatch（`service_test.rs:973`），回退修复时的失败信息是
  `Ok(AcceptedInput { … disposition: Inserted, mode: Steer … })`，而不是 input id。
- 拒绝路径在 `note_steer_for` 内就返回，`dispatch_steer` 完全未调用，因此 snapshot/enqueue 也不会发生；
  测试只断言 dispatch，因为那才是会把输入归属到 `req-2` 的帧。
- 第 11 轮的两条接线测试分工明确。**正例**（`an_accepted_steer_is_dispatched_with_the_admission_turn`，
  通过 `accept_input` 的成功派发）抓变异：第 10 轮两条服务测试都直接调用私有 `steer` 并自带 `"req-1"` 实参，
  `accept_input` 这段接线零覆盖；把实参换成常量 `"mutation-admitted"` 时，`note_steer_for` 对 active `req-1`
  返回 `OtherTurn`，`accept_input` 返回 `TurnInProgress` 且不 dispatch，断言必然失败（见下节“变异 3”复跑）。
- **负例**（`a_steer_accepted_into_a_turn_that_is_replaced_while_waiting_is_rejected`）构造的是日志层
  直接发起的换代交错（`finish_turn` + `begin_turn`，不经过 `run_pending_turn`），证明它在公共入口被拒绝，
  不抓变异：`service_test` 是 `service` 的子模块，可直接持有 `runtime.steer`，在准入快照之后、
  handoff 之前关闭 `req-1`、打开 `req-2`（`begin_turn` 的 `open =>` 臂的 `None` 子分支：此时 `open` 为
  `None`，`finish_turn` 已 `take()` `turn_id`，`reader.rs:1174`）并在 `admission` 内改写 turn slot，
  因此拒绝路径**可以**确定性构造，不需要插桩生产代码。但常量假值在负例下与正确实现同样返回
  `turn_in_progress`，可观察结果一致，抓不住。两条测试合起来才同时覆盖“接线正确”与“日志层换代交错被拒”。

### 反向验证（第 10-11 轮，真实执行）

- 变异 1-2 在 `/tmp/peri-r10-mutation`、变异 3 在 `/tmp/peri-r11-mutation`、返工复跑在
  `/tmp/peri-r11b-mutation` 的完整副本中执行；副本均由 `rsync -a --exclude target --exclude .git` 生成，
  `target/peri-rmcp-patches` 以符号链接复用工作树缓存；cargo 按副本路径生成独立构建目录，首次构建约
  1m 22s–1m 23s，后续均增量。
- 变异 1（Major 的反向验证）：把 `service.rs` 的 `OtherTurn => return Err(turn_in_progress())` 改回
  “当作 `Reserved` 派发”（调用测试助手 `note_steer()` 取 generation 后 `dispatch_steer`，失败回滚）：
  `a_steer_admitted_for_a_closed_turn_is_rejected_instead_of_dispatched` FAILED，exit 101，
  `panicked at peri-swarm/src/actor/service_test.rs:731`，
  `the stale input must not be dispatched into the other turn: Some("u1")`，
  `0 passed; 1 failed; 0 ignored; 0 measured; 329 filtered out`。
- 变异 2（额外，证明重写后的顺序测试仍能抓住第 9 轮的锁缺失，不属于本轮要求）：删除 `steer()` 内的
  `runtime.steer.lock().await`（保留 reserve → dispatch → 回滚序列）：
  `concurrent_steers_dispatch_in_reservation_order` FAILED，exit 101，
  `panicked at peri-swarm/src/actor/service_test.rs:568`，
  `left: ["u2", "u1"] right: ["u1", "u2"]`，`dispatch order must follow reservation order`，
  `finished in 0.01s`——不再依赖 150ms，第二个 handoff 一到达就放行并立刻暴露顺序反转。
- 两次恢复后副本的 `service.rs`、`service_test.rs` 与工作树 `diff -q` 一致；三条定向测试重跑均 exit 0；
  副本与其 cargo 构建目录随后删除，工作树未被改动。
- 变异 3（第 11 轮首次补测，`/tmp/peri-r11-mutation` 完整副本，随后删除）：把 `accept_input` 传给 `steer` 的
  `admitted_turn` 实参换成常量 `"mutation-admitted"`（其余代码不变），只跑正例 →
  `an_accepted_steer_is_dispatched_with_the_admission_turn` FAILED，exit 101，
  `panicked at peri-swarm/src/actor/service_test.rs:815`，
  `an input admitted into the open turn is accepted: SwarmError { kind: Conflict, code: TurnInProgress,
  message: "a turn is already running; retry with mode=steer", details: Object {"suggest":
  String("steer")} }`，
  `0 passed; 1 failed; 0 ignored; 0 measured; 330 filtered out; finished in 0.01s`（新测试补上“恰好一次
  dispatch”断言后复跑一次，panic 位置与断言消息不变）；编译期另有
  `unused variable: admitted_turn` 警告（快照不再被使用）。其余 steer 测试直接调用 `steer(..., "req-1")`，
  不经过该实参，因而不受影响（按调用点核对，未在变异下重跑）。
- 变异 3 复跑（第 11 轮返工，`/tmp/peri-r11b-mutation` 完整副本，随后删除）：同一常量变异下同时跑正例与
  负例。正例 `an_accepted_steer_is_dispatched_with_the_admission_turn` FAILED，exit 101，
  `panicked at peri-swarm/src/actor/service_test.rs:815`，
  `an input admitted into the open turn is accepted: SwarmError { kind: Conflict, code: TurnInProgress,
  message: "a turn is already running; retry with mode=steer", details: Object {"suggest":
  String("steer")} }`，`0 passed; 1 failed; 0 ignored; 0 measured; 331 filtered out; finished in 0.01s`；
  负例 `a_steer_accepted_into_a_turn_that_is_replaced_while_waiting_is_rejected` **通过**，exit 0，
  `1 passed; 0 failed; 0 ignored; 0 measured; 331 filtered out; finished in 0.03s`。负例在常量变异下与正确
  实现返回同一个 `turn_in_progress`，这正是它抓不住变异、必须保留正例的原因。恢复后副本的 `service.rs`、
  `service_test.rs` 与工作树 `diff -q` 一致，副本删除；工作树 `git diff --stat` 保持 `reader.rs +75`、
  `service.rs +85`，仍只有 5 个已修改文件。

### 全量门禁

- `./scripts/cargo-rmcp-patched.sh fmt -p peri-swarm -- --check` → exit 0。
- `./scripts/cargo-rmcp-patched.sh clippy --locked -p peri-swarm --all-targets -- -D warnings` → exit 0，
  末行 `Finished \`dev\` profile [unoptimized + debuginfo] target(s) in 2.20s`。
- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib` → exit 0（第 11 轮返工后）：

  ```text
  test result: ok. 332 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.06s
  ```

- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm` → exit 0，合计 430 passed、0 failed、
  6 ignored：lib 332、main 0、`actor_runtime` 17（1 ignored）、`http_contract` 25、`items_pagination` 13、
  `loom_store` 0（3 ignored）、`mcp_injection` 4、`openai_hosted` 7、`rivet_actor` 0（2 ignored）、
  `session_resources` 17、`streaming` 15、Doc-tests 0（整 crate 运行时 lib 项为 `finished in 1.10s`）。
- `git diff --check` → exit 0。
- 返工前（第 11 轮首次补测后）同一门禁为 lib 331 / 整 crate 429，第 10 轮为 lib 330 / 428；两组都是
  返工前实测值，予以保留。返工后四条定向测试（正例、负例与第 10 轮两条服务测试）各跑 1 次均 exit 0
  （`finished in 0.00s`、`0.03s`、`0.00s`、`1.01s`）；负例另重复 5 次全部通过，每次 `finished in 0.03s`。
  本次未重复顺序测试的 5 轮。
- `bash scripts/check-changed.sh` → exit 0，检查 `-p peri-swarm`（本轮只改该 crate 与文档）。
- `git status --short` 只有 5 个已修改文件（`reader.rs`、`service.rs`、`service_test.rs`、本记录、issue），
  无未跟踪文件。

### 本次未覆盖与残留窗口

- 新残留（需产品确认的语义）：`OtherTurn` 拒绝时，input receipt 已写为 `Accepted`、user item 已记录，
  但输入不会执行。这是“绝不把输入派发进另一轮”的代价。调用方必须用**新的 `input_id`** 重试：同一
  `input_id` 重试会命中 `existing_input`（`service.rs:403`-`427`），fingerprint 相同时返回
  `Disposition::Existing` 且**不执行**，不同时返回 `input_conflict`。以 `mode=steer`、新 `input_id` 重试
  时，输入按重试时刻的当前 turn 重新准入并派发进那一轮（原 turn 已不能再接收）。当前复用
  `SwarmError::turn_in_progress()`（`409`，message “a turn is already running; retry with mode=steer”，
  details `{"suggest":"steer"}`），与该语义并不精确；是否需要独立的 “admitted turn closed” 错误码/`409`
  语义仍待决策。
- 同一条残留的帧后果（本轮只登记，不改代码）：`OtherTurn` 拒绝发生在 `record_user_input` 之后，该 user
  item 的官方帧取决于 `record_user_input` 返回时的交错。`reader.rs:2566`-`2587`：root user message 读取
  `state.turn_id`，`Some(turn_id)` 直接产出 `turn_item_added`，`None` 进入 `pending_user_item` 且不产出；
  turn 关闭时 `state.turn_id.take()`（`reader.rs:1171`-`1178`，`take()` 在 `:1174`）使 `None` 可达；
  `begin_turn` 的 `open =>` 臂的 `None` 子分支（`reader.rs:856`-`868`；此时 `open` 为 `None`：`finish_turn`
  已 `take()` `turn_id`，`reader.rs:1174`）改写 `state.turn_id` 并清空 `pending_user_item`。
  三种交错：
  1. 帧读取时 `state.turn_id` 仍是准入 turn → 以已关闭（或即将关闭）的旧 turn 名下发。
  2. `begin_turn` 已先改写 → 以替换 turn 名下发，替换 turn 的流里出现一个并非由它准入的 user item。
  3. 旧 turn 关闭已取走 `turn_id`、替换 turn 尚未打开 → item 进入 `pending_user_item`，随后被 `open =>`
     臂清空，官方帧丢失。
  三种只影响这条不会被执行的 item 的帧归属或可见性；这属于“Accepted 但不执行”的一部分，不是独立缺陷。
- 第 9 轮残留不变：「enqueue 成功但 dispatch 失败、宿主之后仍启动该 input」的矛盾状态仍未复现与修复；
  「每个 dispatched input 恰好一个 `run_started`」仍是假设，测试只断言 dispatch RPC 顺序。
- 既有残留不变：steer future 在 `note_steer_for` 之后、`abandon_steer` 之前被取消时 generation 无 drop
  清理；per-session 锁等待没有总超时；持续 steer 流无全局截止；服务层取消 `run_turn` 无测试。
- 第 9 轮引入的锁 + 第 10 轮准入绑定只由单测覆盖：没有真实 host / Rivet actor 并发 RPC 的端到端复验，
  也没有随机/压力交错；`NoTurn` 兜底与另一轮 `mode=Turn` 启动同时发生的时序未单独复现。
- 接线覆盖（第 11 轮已补上）：第 10 轮两条服务测试都直接调用私有 `steer` 并自带 `"req-1"` 实参，
  `accept_input` 把准入快照传给 `steer` 这条线零覆盖（补测前把实参换成常量假值仍 330/330 通过）；第 11 轮
  返工后由 `an_accepted_steer_is_dispatched_with_the_admission_turn`（成功派发，抓变异）与
  `a_steer_accepted_into_a_turn_that_is_replaced_while_waiting_is_rejected`（日志层换代交错被拒，不抓变异）
  两条覆盖（见上节“变异 3 复跑”）。
- `NoTurn`（准入 turn 在 handoff 前结束、且没有新 turn 接管）仍走 `steer` 释放锁后的 `run_turn`
  普通 turn 兜底（`service.rs:788` 置 `run_as_turn`，`:798`-`:800` 执行）：这是既有契约（输入不丢进
  队列），本轮未给该分支增加服务级测试。该兜底有失败边界：`run_turn` 在 `is_running()` 为真时返回
  `turn_in_progress()`（`service.rs:576`-`578`），若旧 `TurnLease` 仍持有 slot，结果是 receipt 已
  `Accepted`、user item 已记录、输入没有执行也没有执行者。
- 已修复项（第 10 轮）：等待 per-session 锁期间 turn 换代导致的输入归属错误；顺序测试对固定 150ms 的依赖。

## 评审回合补充（2026-11-24，第 12 轮）

基线 `5918c7702`；以下是该 worktree 运行的 Rust 回归，不是端到端复验。CodeRabbit 在该 head 上提出
2 条 Major 与 1 条 Minor（Minor 编号 4688328773），均确认成立并修正。代码改动只落在
`peri-swarm/src/actor/service.rs`、`peri-swarm/src/actor/service_test.rs`、
`peri-swarm/src/domain/error.rs`，另加本记录与 issue；`reader.rs`、store trait/schema、`Cargo.toml`、
`InputState` 与 [旧版 Swarm 托管宿主](https://github.com/KonghaYao/peri/blob/6f80973b09c82ad1a149f1d8bec2e1b25d4f2092/docs/design/peri-swarm.md#L437) 零改动。设计文档 §4.4 只承诺「同键同内容重放返回
`existing`」与「受理回执前 receipt、user item 与 turn 预留都已持久化」，两条的前提都是输入已被受理；
C3 的拒绝返回 409 且不写 receipt，不在该承诺范围内。设计文档没有陈述旧的写入顺序，故不改。
本记录与代码随本轮改动同一提交，head 见 PR #578。

第 12 轮是第 10-11 轮改动集的返工：沿用 `note_steer_for(admitted_turn)` 的准入绑定，改的是**谁在什么
时候持有 steer 锁**、**拒绝时写不写**，以及**调用方被取消后的归属**。

### 两条 Major 与一条 Minor

| # | 问题 | 可达交错 | 定案 |
|---|---|---|---|
| Major（交接后继续执行，B1） | 预留、enqueue、dispatch 全在 `accept_input` 的 future 里执行。HTTP 层在 `202` 后 spawn 该 future，客户端断开或任务被 abort 会让它停在预留之后：`abandon_steer` 不执行，generation 悬空到兜底 closer；若停在 dispatch 失败与回滚之间，service 也不再回滚 | `accept_input` 被 abort：已 `note_steer_for` 并写 receipt+item，却没派发也没回滚；turn 只能等 300 秒兜底关闭 | `lock_owned()` 仍在**调用方**排队（顺序即调用顺序），guard 移入 `tokio::spawn` 的 handoff 任务；调用方只 await 结果。调用方被 abort 时任务继续到派发或回滚结束（guard 随任务保留）。`JoinError` 映射为 `Unavailable` + `AgentError`，不新增 `ErrorCode` |
| Major（拒绝不留痕，C3） | `OtherTurn`（准入 turn 已结束、由另一 turn 接管）原实现先写 receipt 与 user item 再判定 turn。拒绝时留下 `Accepted` 但永不执行的收据，同一 `inputId` 重试命中 `existing_input` 返回 `Disposition::Existing` 而不执行——重试被"毒化" | steer 等待锁期间 `req-1` 关闭、`req-2` 打开；拒绝后调用方按契约重试同一 `inputId`，得到 `existing` 且输入永不执行 | task 内顺序固定为「同 id 预检查 → `note_steer_for(admitted_turn)` → `Reserved` 才写 receipt → user item → dispatch」；`OtherTurn` 零写入、零 host RPC，返回新的 `SwarmError::turn_superseded()`（`Conflict` + `TurnInProgress`，message 指向「admitted turn 已结束，可用同一 inputId 重试」，不带 `suggest=steer`） |
| Minor（4688328773） | 顺序测试的反向验证不能把 timeout 当成"已观察"：若不在调用方取锁，必须先真的收到第二个输入的 dispatch，才能放行第一个 handoff 的 executor，否则"等不到就放行"会掩盖顺序反转 | 变异验证里 `bounded(...)` 超时被当成通过 | `concurrent_steers_dispatch_in_call_order` 先以 `runtime.steer.try_lock()` 判断锁是否由调用方持有；不在调用方持有时，先 `session/input/dispatch` 收到 `u2`（`assert_eq!(dispatched, "u2")`）并回包，之后才驱动第一个 handoff 的 executor；enqueue 与 dispatch 顺序都断言为 `["u1","u2"]` |

### 用户决策

- 交接（handoff）后继续执行：调用方被取消不撤销已预留的 steer；guard 由独立任务持有到派发或回滚结束。
- 拒绝不留痕：`OtherTurn` 不写 receipt、不写 user item、不发 host RPC；同一 `inputId` 可重试。
- 不兼容历史收据：旧实现留下的 `Accepted`-但未执行的收据不迁移、不特殊识别，重放仍按
  `Disposition::Existing` 返回（登记为残留风险）。
- `JoinError` 复用 `ErrorCode::AgentError`（`Kind::Unavailable`，`details.operation=steer_handoff`），
  不新增错误码。

### 设计（B1 + C3）

1. `accept_input` 在调用方取锁：顺序是「释放 `admission` → `steer_waiting`（仅测试）→
   `Arc::clone(&runtime.steer).lock_owned().await`（`service.rs:1916`）→ `tokio::spawn`（`service.rs:1924`），
   guard 移入任务（`service.rs:1926`）。调用方被 abort 不会重排取锁顺序，也不会撤销 handoff。
2. task 内顺序：同 id 预检查（`service.rs:818`-`819`）→ `note_steer_for(admitted_turn)`（`service.rs:825`）→
   `Reserved` 才 `put_input`（`service.rs:847`）→ `record_user_input`（`service.rs:854`）→
   `input_outcome`（`service.rs:857`）→ `dispatch_steer`（`service.rs:858`）。任何错误或结果为
   `Existing` 都在 guard 内 `abandon_steer(epoch)`（`service.rs:833`-`835`）。`OtherTurn`（`service.rs:828`）与
   `NoTurn`（`service.rs:827`）在写入之前返回。
3. task 内不取 `admission`；`NoTurn` 回退在 `handle.await` 返回、guard 释放后重新取 `admission`
   （`service.rs:1949`），`require_current_runtime` 后按 `is_running() || has_open_turn()`（`service.rs:1951`）
   决定：先按 `existing_input` 返回 `Existing`，否则 `turn_in_progress`，两条都不写；无 turn 时才写
   receipt + user item 并返回 `pending_turn: Some(..)`（`service.rs:1963`-），不在 `accept_input` 内联跑模型 turn。
4. `steer_waiting`（`service.rs:159`）是 `#[cfg(test)]` 的 `Notify`，只用于测试观察"准入快照已读、
   调用方已停在锁上"；生产构建里不存在该字段，不改变生产时序。
5. `turn_superseded()`（`domain/error.rs:261`）新增；`turn_in_progress()` 与既有 409 语义不变。
6. 幂等重放仍早于 `ensure_live`（`service.rs:1879`-`1880`）：接管中断会话会失败丢失的 turn，重复受理因此
   不能有持久化副作用。本轮曾试删该早返回，`actor_runtime_test` 的两条
   `interrupted::*` 在 `interrupted.rs:114` 失败（持久 turn 被改成 `failed`），故保留，并把原因写进注释。

### 定向回归

命令为 `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib -- --exact
actor::service::service_test::<测试名>`。

| 测试 | 覆盖 | 结果 |
|---|---|---|
| `concurrent_steers_dispatch_in_call_order`（`service_test.rs:583`，普通 `#[test]`，双 runtime + gated） | B1：调用顺序 = enqueue/dispatch 顺序；`try_lock` 证明 handoff 期间锁被持有（`service_test.rs:611`、`:631`）；无锁时先等 u2 的真实 dispatch（`service_test.rs:617`-`620`）。抓 M1 | 10/10 exit 0 |
| `a_failed_dispatch_rolls_back_the_steer_and_the_next_one_advances`（`:671`） | dispatch 回 RPC 错误 → `QueueUnavailable`、`steer_pending() == false`、generation 1；下一次 steer 推进到 2 | 10/10 exit 0 |
| `aborting_after_handoff_still_rolls_back_a_dispatch_error`（`:715`） | B1：调用方被 abort 后，detached handoff 仍会在 dispatch 失败时回滚；`steer.lock()` 只能在处理完之后取得 | 10/10 exit 0 |
| `aborting_before_steer_handoff_leaves_no_trace_and_can_retry`（`:748`） | 取消发生在取锁前：零写入、generation 0、无 host RPC，同一 `inputId` 重试 `Inserted` | 10/10 exit 0 |
| `aborting_after_steer_handoff_still_dispatches_and_continues_the_turn`（`:785`） | B1：调用方被 abort 后 handoff 继续到 dispatch，receipt 保留，generation 1，后续 run 的终态正常关闭 turn | 10/10 exit 0 |
| `an_accepted_steer_is_dispatched_with_the_admission_turn`（`:819`） | 正例（接线）：`accept_input` 把准入快照的 turn 传给 handoff；`Inserted`、`pending_turn` 空、generation 1、`steer_pending()` 真、active 仍 `req-live`。抓 M5（admitted turn 常量） | 10/10 exit 0 |
| `a_steer_accepted_into_a_turn_that_is_replaced_while_waiting_is_rejected`（`:859`，重写） | C3 负例：停在锁上 → 关闭 `req-1`、打开并发布 `req-2` → 拒绝为 `TurnInProgress`/`Conflict`（无 `suggest`）、`assert_unwritten`、无 host RPC、generation 0、active 仍 `req-2`；随后同一 `inputId`/fingerprint 在 `req-2` 上重试并真正派发（`Inserted`、receipt 写入、generation 1）。抓 M4 | 10/10 exit 0 |
| `concurrent_duplicates_of_one_input_dispatch_once`（`:944`，新增） | 同 id 并发对：恰好一个 `Inserted`、一个 `Existing`；一条 receipt、一条 user item、一次 enqueue/dispatch；`steer_generation() == 1`。抓 M3 | 10/10 exit 0 |
| `a_steer_whose_turn_ends_before_the_handoff_becomes_a_pending_turn`（`:998`，新增） | `NoTurn` 回退：返回 `pending_turn: Some(..)`、receipt+item 写入、generation 0、无 host RPC、不内联执行 | 10/10 exit 0 |
| `a_steer_whose_turn_ends_while_a_replacement_starts_is_rejected_without_writing`（`:1041`，新增） | 回退与后继 turn 竞争：测试持 `admission`，期间 `begin_turn("req-2")` 并发布 slot → `turn_in_progress`（`details.suggest=steer`）、零写入、无 host RPC、generation 0、active 仍 `req-2` | 10/10 exit 0 |

10 条各连跑 10 次（共 100 次）全部 `1 passed; 0 failed`，无 flake；`concurrent_steers_dispatch_in_call_order`
每次 `finished in 0.00s`（有锁路径不依赖 sleep 或超时；M1 还原后的单跑为 `0.01s`）。`a_steer_whose_turn_ends_while_a_replacement_starts_...`
用「持有 `admission` + 取到 `steer` 锁」证明 handoff 已结束，没有固定 sleep。

新增测试说明：

- 重写后的负例不再等待"锁之前写 receipt"（C3 之后 receipt 只在 handoff 拿到锁后写）。握手改为
  `steer_waiting` 通知 + `runtime.admission.try_lock().is_ok()`：通知发生在释放 `admission` 之后、
  `lock_owned()` 之前，测试持有 `runtime.steer`，因此通知到达即证明调用方已读完准入快照并停在锁上。
- `NoTurn` 回退竞争用例的顺序是「先持 `admission` → 放 `steer` → 取 `steer` 锁证明 handoff 结束 →
  `begin_turn("req-2")` → 放 `admission`」。tokio `Mutex` 是 FIFO，调用方先排队，取锁权先给调用方；
  测试随后取到锁即证明 handoff 已返回，此时才启动后继 turn，因此没有"谁先跑"的竞态。
- 同 id 并发对只断言"恰好一次 dispatch"与"恰好一个 generation"，不断言哪个请求赢：`put_input` 的
  `Inserted`/`Existing` 由锁内顺序决定，两个结果都合法。重复受理不产生第二次 dispatch/item 是因为
  `put_input` 本身幂等；task 内预检查的作用是**不预留多余 generation**（M3 的实际失败点）。

### 反向验证（第 12 轮，真实执行）

每个变异都用 `cp` 备份 `service.rs`、临时修改、跑指定测试、`cp` 还原，并核对 SHA-256
（变异前/还原后均 `3f27ebf9d6d9a5b9a60b42fd48c8cee7551976c58d8f680ea4d86c13494e3276`）；还原后
`service_test.rs` 的 SHA-256 仍为 `0cebaaa4c5564f57bd991f8f3f37d81569c6734f5a75fbbd1aa0befdf4491d28`。
变异都在本 worktree 内进行，未新建副本。

| 变异 | 改动 | 期望失败测试 | 实际失败位置与断言 |
|---|---|---|---|
| M1 | `lock_owned()` 搬进 spawned task（调用方不再排队取锁） | `concurrent_steers_dispatch_in_call_order` | FAILED，exit 101，`panicked at peri-swarm/src/actor/service_test.rs:656`，`left: ["u2", "u1"] right: ["u1", "u2"]`，`dispatch order must follow call order`。失败前已在该测试的 `!caller_locked_first` 分支真实收到 u2 的 `session/input/dispatch`（`dispatched == "u2"` 断言通过）并回包，未用 timeout 代替观察 |
| M2 | 删除 `handoff_steer` 中 dispatch 失败后的 `abandon_steer`（`service.rs:833` 的 `if !matches!` 体，`abandon_steer` 在 `:835`） | `a_failed_dispatch_rolls_back_the_steer_and_the_next_one_advances` | FAILED，exit 101，`panicked at peri-swarm/src/actor/service_test.rs:689`，`assertion failed: !runtime.log.steer_pending()` |
| M3 | 跳过 task 内的同 id 预检查（`service.rs:818`-`819`） | `concurrent_duplicates_of_one_input_dispatch_once` | FAILED，exit 101，`panicked at peri-swarm/src/actor/service_test.rs:985`，`left: 2 right: 1`，`a same-id replay must not reserve a second generation`。**与预期不同**：没有出现第二次 dispatch/item——`put_input` 本身幂等，重复受理在锁内必然看到 `Existing`；预检查的可观察差异是多余的 generation 预留 |
| M4 | 把 receipt/item 写到 `note_steer_for` 之前（旧顺序，`NoTurn` 也返回已写结果） | `a_steer_accepted_into_a_turn_that_is_replaced_while_waiting_is_rejected` | FAILED，exit 101，`panicked at peri-swarm/src/actor/service_test.rs:519`，`the input must not leave an accepted receipt`（`assert_unwritten`） |
| M5 | `admitted_turn` 换成常量 `"mutation-admitted"` | `an_accepted_steer_is_dispatched_with_the_admission_turn` | FAILED，exit 101，`panicked at peri-swarm/src/actor/service_test.rs:837`，`an input admitted into the open turn is accepted: SwarmError { kind: Conflict, code: TurnInProgress, message: "the admitted turn has ended; retry with the same inputId", details: Null }` |

M1-M5 全部被杀死。还原后：M1 与 M5 各自单跑对应测试通过（M1 `1 passed; 0 failed; 0 ignored; 0 measured;
336 filtered out; finished in 0.01s`）；M2/M3/M4 还原后先由全量 `--lib` 回到 `337 passed; 0 failed`，
再定向复跑 5 条受影响用例，全部 `1 passed; 0 failed; ... 336 filtered out`（M2 `0.02s`、M3 `0.00s`、
M4 `0.02s`、顺序测试 `0.00s`、正例 `0.00s`）。

### 全量门禁

- `./scripts/cargo-rmcp-patched.sh fmt -p peri-swarm -- --check` → exit 0。
- `./scripts/cargo-rmcp-patched.sh clippy --locked -p peri-swarm --all-targets -- -D warnings` → exit 0，
  末行 `Finished \`dev\` profile [unoptimized + debuginfo] target(s) in 10.87s`。
- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib` → exit 0：

  ```text
  test result: ok. 337 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.26s
  ```

- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm` → exit 0，合计 435 passed、0 failed、
  6 ignored：lib 337、main 0、`actor_runtime` 17（1 ignored）、`http_contract` 25、`items_pagination` 13、
  `loom_store` 0（3 ignored）、`mcp_injection` 4、`openai_hosted` 7、`rivet_actor` 0（2 ignored）、
  `session_resources` 17、`streaming` 15、Doc-tests 0。
- `git diff --check` → exit 0。`bash scripts/check-changed.sh` → exit 0（检查 `-p peri-swarm`，只改该 crate
  与文档）。
- `git status --short` 只有 3 个已修改文件（`service.rs`、`service_test.rs`、`domain/error.rs`）加本轮两条
  文档，无未跟踪文件。`service_test.rs` 的测试数相对 HEAD 由 11 条变为 16 条（净增 5 条）：删除 1 条
  closed-turn 白盒用例 `a_steer_admitted_for_a_closed_turn_is_rejected_instead_of_dispatched`（`service.steer`
  直调入口本轮并入 handoff；同一 `OtherTurn` 拒绝场景由重写后的负例在公共入口覆盖，`NoTurn` 回退由
  本轮两条新用例覆盖）；新增 6 条（3 条 abort/取消、1 条同 id 并发对、2 条 `NoTurn`）；其余 4 条保留或
  重写：`concurrent_steers_dispatch_in_reservation_order` 改名重写为
  `concurrent_steers_dispatch_in_call_order`，`a_failed_dispatch_rolls_back_the_steer_and_the_next_one_advances`
  与 `a_steer_accepted_into_a_turn_that_is_replaced_while_waiting_is_rejected` 重写，
  `an_accepted_steer_is_dispatched_with_the_admission_turn` 保留。

### 本次未覆盖与残留窗口

- **`Accepted` 但未执行**：receipt 写入之后、user item 写入或 host dispatch 失败时，输入留下
  `InputState::Accepted` 收据但不会执行。这不是本轮新引入：HEAD 的顺序也是 receipt → item → dispatch，
  dispatch 失败同样留下收据；本轮的新语义只有 C3 的 `OtherTurn` 零写入。本轮另外把 `last_seq` 读取
  前移到 dispatch 之前（`persist_and_dispatch_steer` 里 `input_outcome` 在 `dispatch_steer` 之前调用，
  `service.rs:857`-`858`），因此该步失败也会留下 `Accepted` 收据。store 没有更新/删除 input 收据的
  API（本轮未改 trait），因此这只能靠同一 `inputId` 的重放语义体现为 `Existing`；登记而非修复。
- **reserve 之后 panic（新）**：handoff 任务在 `note_steer_for` 之后、`abandon_steer` 之前 panic 时，
  generation 留在 `outstanding_steers` 里，由 300 秒兜底 closer 关闭；服务层没有 `Drop` 清理。
- **handoff 持锁等待无总超时的 host RPC（新）**：handoff 任务在持有 `steer` 锁时等待 host 的
  `session/input/*` RPC（snapshot / enqueue / dispatch），这些 RPC 没有总超时；若宿主挂起，调用方
  abort 也不会释放锁，该会话后续 steer 会一直排队（HEAD 中调用方 abort 会释放锁）。这是 B1（交接后
  继续执行）的 liveness 取舍，暂未加总超时；加超时也无法安全撤回已 enqueue 的 input。
- **`NoTurn` 回退的 202 语义（新）**：回退写 receipt + user item 并返回 `pending_turn`，模型 turn 由
  调用方在 `202` 之后执行；调用方消失（进程退出）时该输入不会执行。这与普通 `mode=Turn` 的受理相同，
  但 steer 输入现在也走这条路径（旧实现会在 `accept_input` 内联跑 turn）。
- 不兼容历史收据（决策）：旧实现留下的 `Accepted`-未执行收据仍按 `Existing` 返回，重试不会执行；
  本轮没有迁移脚本。
- 第 10-11 轮残留不变：`OtherTurn` 判定的帧后果由 C3 消除（不再写 item），但「enqueue 成功、dispatch
  失败、宿主之后仍启动该 input」的矛盾状态仍未复现与修复；「每个 dispatched input 恰好一个
  `run_started`」仍是假设（测试只断言 dispatch RPC 顺序）。
- 没有真实 host / Rivet actor 并发 RPC 的端到端复验，也没有随机/压力交错；10 次连跑是确定性时序下的
  重复，不构成并发压力证明。
- `NoTurn` 回退分支没有验证"回退写完后调用方真的执行 `run_pending_turn`"；本轮只断言
  `pending_turn.is_some()` 与 receipt/item 存在，`actor_runtime_test` 的 `interrupted::*` 覆盖了普通受理的
  执行路径，但未覆盖 steer 回退的这一次。
