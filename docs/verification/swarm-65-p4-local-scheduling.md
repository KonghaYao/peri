# Swarm 65 P4：本机调度、空闲退役与共享休眠验收

- 基线：`feat/swarm-65-p4` @ `20f40e185`（P4 A–D 已落地）；本片完成 C2（Cluster 回调）
  与 E（文档/清理）。
- 计划：`.peri/plans/swarm-65-p4-local-scheduling.md` §2–§5。
- 环境：macOS；本地 `Rivet 3.1.1`（`http://127.0.0.1:6420`）；ACP 为进程内宿主，模型为
  OpenAI-compatible stub。真实 provider、真实 PostgreSQL 全量矩阵与跨实例接管不在本片。
- engine 用例逐条 `--exact --ignored` 在独立测试进程中执行；Mini 用例走真实 axum router、
  真实 ACP 宿主与短墙钟空闲周期。

## 1. 验收命令与结果

| 命令 | 结果 |
| --- | --- |
| `ulimit -n 4096 && ... test --locked -p peri-swarm --lib` | 905 passed；0 failed；51 ignored |
| `... test --locked -p peri-swarm --test it` | 335 passed；0 failed；16 ignored |
| `... test --locked -p peri-swarm --test it -- swarm_p4_idle` | 5 passed；0 failed；1 ignored（真实 300 秒） |
| `... check --locked -p peri-swarm --no-default-features --lib` | 通过 |
| `... clippy --locked -p peri-swarm --all-targets -- -D warnings` | 通过 |
| `cargo fmt -p peri-swarm -- --check` | 通过 |
| `python scripts/test-feature-catalog.py && python scripts/check-feature-catalog.py` | 28 tests OK；documentation PASS |
| `bash scripts/check-file-size.sh` | 报告 60 个既有超限（源码 28 / 测试 32）；本片未新增超限：`actor/swarm.rs` 941、`retirement.rs` 557、`retirement_test.rs` 390；`actor/service.rs` 为 head 既有 1033，本片未增长 |
| `bash scripts/check-layer-imports.sh` | 依赖门 22 条规则，违规边 0 |
| `bash scripts/check-changed.sh` | `cargo check -p peri-swarm` 通过 |

lib 从 head 的 901 增至 905（新增 4 条 engine 回调退役单测）；it 保持 335/16，未回归。
`--lib -- actor::service::local` 34 passed、`-- actor::service::retirement` 14 passed、
`-- actor::service::activity` 5 passed。

## 2. Cluster engine 用例（逐条 `--exact --ignored`）

| 用例 | 结果 |
| --- | --- |
| `rivet_actor_test::actor_hosts_sessions_streams_events_and_recovers_max_seq` | ok |
| `rivet_actor_test::p3_tests::submit_input_hands_off_before_the_terminal` | ok |
| `rivet_actor_test::p3_tests::a_pre_create_subscription_delivers_the_first_turn` | ok |
| `rivet_actor_test::p3_tests::a_cancel_bound_to_an_old_turn_does_not_stop_the_next_turn` | ok |
| `rivet_actor_test::p3_tests::the_per_session_budget_rejects_the_thirty_third_live_stream` | ok |
| `rivet_actor_test::idle_turn_tests::submitted_turn_completes_after_the_actor_idle_timeout` | ok |
| `rivet_actor_test::replica_tests::an_attaching_registry_recovers_actors_started_by_the_spawning_registry` | ok |

7/7 `test result: ok. 1 passed; 0 failed`。命令模板：

```sh
ulimit -n 4096
./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- \
  --ignored --exact rivet_actor_test::actor_hosts_sessions_streams_events_and_recovers_max_seq
```

## 3. C2 设计结论

1. **回调只转发**：`on_sleep`/`on_destroy` 保留 `drain_stopping_turn`、共享关闭与
   `end_hub(host_gone)`，不新增计时器、保活点或第二套淘汰路径。
2. **睡眠**：`retire_for_engine_sleep` 先关闭 Vault 准入，再按 `Idle` 规则关闭静默代次。
   仍有持有者（含 Mini 空闲规则刻意保留的 Vault 宿主）时，引擎已决定挂起 actor，改按
   `HostLost` 强制收尾，避免留下活着的子宿主；阻断判定本身读库失败时同样强制收尾。这条
   路径按 loss 记录，不报告为 idle 成功。只有 `Retired` 返回 `Ok`；`StopUnconfirmed` 与
   防御性的 `Blocked` 返回 502 `upstream_unavailable`
   （`details.operation=local_stop_unconfirmed`）。
3. **销毁**：`retire_for_engine_destroy` 使用 `HostLost`。回调无法返回错误，未确认结局
   保留为 `StopUnconfirmed`，以 error 级记录 `logicalId`、`report` 与 `blockers` 计数；
   不会写成成功，也不会在回调路径发布第二个执行者。
4. **Vault 语义不变**：两种原因都先 `retire_vault_hosts`；Vault 宿主仍走
   `shutdown_vault_hosts` 的专用停止证明，普通 `Idle` 仍不关闭 Vault。
5. **单一退役规则**：`close_generation` 的调用点只来自共享规则（Mini 目录、删除、
   进程退出、actor 两种回调）；actor 文件不再直接调用 `shutdown_all`。
6. **偏差**：Cluster 没有进程内代次号，日志以 `logicalId` + `reason` + `report` +
   `blockers` 定位，未记录计划中的 `generation` 字段；跨 activation 的旧宿主存活风险
   留给 P6/P7 的真实 engine 验收。

## 4. 新增与关键用例

| 用例 | 断言 |
| --- | --- |
| `retirement_test::an_unconfirmed_engine_sleep_stop_is_an_error` | 未确认停止 → 502 `local_stop_unconfirmed`；`is_live=false` |
| `retirement_test::a_confirmed_engine_sleep_stop_closes_the_host` | 确认停止 → `Ok`；宿主不在 slot |
| `retirement_test::a_vault_engine_sleep_falls_back_to_host_loss` | Vault 宿主阻断 `Idle` 后被 `HostLost` 关闭，回调成功 |
| `retirement_test::an_unconfirmed_engine_destroy_keeps_the_unconfirmed_outcome` | 销毁保留 `StopUnconfirmed` 与 `report=incomplete` |
| `swarm_p4_idle::an_idle_session_is_retired_and_the_first_input_restores_its_identity` | 到期后 `entries/live=0`；再附着同 root/cwd；工具不重放 |
| `swarm_p4_idle::a_running_turn_wins_over_the_due_deadline` | 运行中 turn 阻断到期，宿主不关 |
| `swarm_p4_idle::a_subscription_blocks_idle_until_it_ends` | 订阅阻断；释放后可退役 |
| `swarm_p4_idle::delete_then_recreate_uses_a_new_generation` | 删除后重建使用新代次，旧宿主不在 |
| `swarm_p4_idle::a_delete_during_a_subscription_ends_with_gap_and_eof` | 关闭中订阅以 `gap(host_gone)` + EOF 结束 |
| `local::idle_test` / `entry_test` / `init_test` / `admission_test` | 受控时钟下的期限、旧代迟到、阻断重排、单飞与准入 |
| `activity_test` | 分类凭证计数、释放通知与续期 hook |

## 5. 清理

- `rg -n "PendingTurn|run_pending_turn|pending_initial|pendingInitial" peri-swarm/src
  peri-swarm/tests`：生产与测试无旧执行路径；只剩 `in_memory_test.rs` 断言
  `CreateSessionResult` 不含 `pendingInitial` 的序列化字段。
- `rg -n "create_lock|attach_lock" peri-swarm/src`：无残留；`reset_activation` 仍被删除
  路径使用，不是死代码。
- 删除 `local/`、`retirement.rs` 注释中的计划分片编号与 `host.rs` 中“durable blocker”
  的过时表述；`session_vaults/recovery.rs` 的注释改为当前的 `structure` 锁。
- 文件行数：`actor/swarm.rs` 941、`actor/service/retirement.rs` 557、
  `retirement_test.rs` 390；`actor/service.rs` 1033 为 head 既有值，本片未增长。

## 6. 未运行 / 已知残留

1. **真实 300 秒默认空闲**：`real_default_idle_timeout_retires_once` 仍为 `#[ignore]`，
   本片未运行（5 分钟墙钟）；到期行为由短周期的 `swarm_p4_idle` 用例覆盖。
2. **Cluster 停止未确认的真实 engine 覆盖**：无法在不替换 ACP child 的前提下制造失败
   停止；该结局由 lib 单测覆盖。同一进程内旧宿主 task 是否仍存活、跨 activation 的接管
   风险需 P6/P7 用真实 engine 验证。
3. **后台任务 hold 无上限**：`pending_background` 只在下一 turn 开始时清零，计划 §6 裁决 3
   建议的 300 秒上限未实现；宿主报告过长驻后台任务时，Mini 会话可能长期不退役。
4. **睡眠回退会结算 open turn**：`HostLost` 强制路径把残留 open turn 结算为
   `host_exited`；若引擎在仍有合法工作时休眠，turn 终态是中断而不是继续。
5. **Mini Vault 空闲退役仍关闭**：Vault 宿主阻断 `Idle`，常驻到删除或进程退出；同一进程
   内重新打开的可行性仍未验证（计划 §6 裁决 2）。
6. **Cluster 未确认后的重复回调**：首次关闭会从 slot 取走 runtime；同一 actor 实例若再次
   收到 `on_sleep`，第二次只看到空代次并返回成功。Rivet 对 `on_sleep` 返回错误的实际
   重试/销毁策略未在本机验证；进程内宿主随 runtime Drop abort，跨 activation 的第二执行者
   仍按 P6/P7 范围处理。
7. **真实 PostgreSQL、Sandbox 独立回收、跨实例接管、生产部署**不在本片命令集内。
