# Swarm 65 P3：受理、控制与事件验收

- 基线：`feat/swarm-65-p2` @ `2956a5854`；本片提交前 head `8d60dacd7`（P3 S4）。
- 环境：macOS，`Rivet 3.1.1`（`http://127.0.0.1:6420`），本地 engine；模型为进程内
  OpenAI-compatible stub。真实 provider、真实 PostgreSQL 全量矩阵与跨实例接管不在本片。
- 运行方式：所有 engine 用例都在独立测试进程中逐条 `--exact --ignored` 执行；进程级
  `install_deployment` 与共享 engine 的 pool 不允许同进程并发跑多条 engine 用例。

## 1. 验收命令与结果

| 命令 | 结果 |
| --- | --- |
| `ulimit -n 4096 && ./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- swarm_p3_acceptance` | 11 passed；0 failed |
| `... --test it -- swarm_p3_subscription` | 6 passed；0 failed |
| `... --test it -- swarm_p3_event_contract` | 6 passed；0 failed |
| `... --test it -- swarm_p3_host_replacement` | 1 passed；0 failed |
| `... --test it -- http_contract` | 38 passed；0 failed |
| `... --test it` | 329 passed；0 failed；15 ignored（基线 329/11，新增 4 条 ignored engine 用例） |
| `... --lib` | 850 passed；0 failed；51 ignored |
| `... check --locked -p peri-swarm --no-default-features --lib` | 通过 |
| `... clippy --locked -p peri-swarm --all-targets -- -D warnings` | 通过 |
| `mise run check:docs` | 通过（feature catalog 校验） |

P3 四个模块合计 24 条用例全绿；lib 与 it 的 passed 数不低于 head 基线。新增的 4 条
engine 用例默认 `#[ignore]`，因此 `--test it` 的 ignored 从 11 变为 15，passed 不变。

## 2. Cluster engine 用例（逐条 `--exact --ignored`）

engine 用例位于 `peri-swarm/tests/it/rivet_actor_p3_test.rs`，作为
`rivet_actor_test` 的子模块编译；每条都使用真实 actor action、真实 `/events` 流和本地
engine。

| 用例 | 证明 |
| --- | --- |
| `rivet_actor_test::actor_hosts_sessions_streams_events_and_recovers_max_seq` | 既有 S5 主链路：create/turn/SSE/recovery 不回归 |
| `rivet_actor_test::idle_turn_tests::submitted_turn_completes_after_the_actor_idle_timeout` | 既有 idle 保活不回归 |
| `rivet_actor_test::replica_tests::an_attaching_registry_recovers_actors_started_by_the_spawning_registry` | 既有 replica attach 不回归 |
| `rivet_actor_test::p3_tests::submit_input_hands_off_before_the_terminal` | `submit_input` 在 10 s 内返回回执；turn 行已持久化但未终态；模型调用 1 次；终态只从 actor 事件流到达 |
| `rivet_actor_test::p3_tests::a_pre_create_subscription_delivers_the_first_turn` | 建会话前的 tail 预订阅可失败地建立，并收到首轮 user/assistant item 与 `end_turn` 终态 |
| `rivet_actor_test::p3_tests::a_cancel_bound_to_an_old_turn_does_not_stop_the_next_turn` | 旧取消同键重放返回 `existing`；下一 turn 仍完成 `end_turn`，模型调用恰为 2 次 |
| `rivet_actor_test::p3_tests::the_per_session_budget_rejects_the_thirty_third_live_stream` | 32 个顺序活动订阅成功；第 33 个返回 503 `subscription_budget_exhausted`；释放一个后再次成功 |

逐条结果：7/7 `test result: ok. 1 passed; 0 failed`。命令模板：

```sh
ulimit -n 4096
./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- \
  --ignored --exact rivet_actor_test::p3_tests::submit_input_hands_off_before_the_terminal --nocapture
```

## 3. Cluster 语义结论（D7）

1. **受理只返回回执**：`RivetDispatch::submit_input` 与 `accept_input` 都只发送 `Submit`
   action；action 输出是 `ActionEnvelope<InputOutcome>`，没有 `TurnJob`、`PendingTurn` 或
   任何可执行句柄跨进程。`submit_input` 在 Cluster 返回“已移交”，在 Mini 才等待终态
   （`peri-swarm/src/gateway/rivet_service.rs`、`peri-swarm/src/service/session_port.rs`）。
2. **执行权在 actor**：`Submit::handle` 用 `ctx.keep_awake` 覆盖受理；
   `RivetHandoff::hand_off` 先取 `keep_awake_region` 再 `wait_until`，action reply 之后才
   启动 turn；同步 create 的 `RivetHandoff::run` 内联执行，避免 `wait_until` 等 reply 的
   死锁。该实现与 Mini `LocalHandoff` 的 `hand_off`/`run` 契约一致。
3. **没有补齐代码的缺口**：`begin_activity`/`drain` 的进程级语义只服务 Mini 的关闭/休眠
   记账；actor 的关闭路径用 `drain_stopping_turn` 等待运行 slot，`TurnJob` 的终态由
   `TurnLease` 写入。因此本片不为 `RivetHandoff` 增加无调用方的 drain 实现，避免引入
   第二套生命周期。
4. **控制归属**：取消在 `TurnGate` 准入内绑定当时 slot 的 `requestId`；未启动 turn 的
   取消在同一准入内写 `cancelled`。旧取消同键重放只查已绑定目标，目标不在 slot 时不派发，
   因此不会停掉后来的 turn（engine 用例 4 与 `service_control_test` 共同覆盖）。

## 4. 清理与行数

- `rg -n "PendingTurn|run_pending_turn|pending_initial|pendingInitial" peri-swarm/src
  peri-swarm/tests`：生产代码与测试无 `PendingTurn`/`run_pending_turn`/`pending_initial`
  残留；只剩 `service/in_memory_test.rs` 对 `CreateSessionResult` 不含 `pendingInitial` 的
  序列化断言。
- `rg` 未发现 gateway 的“失败后退回已关闭 `broadcast` 通道”路径；actor 流失败在发头前
  返回 503 JSON，建立后的 EOF/读错误由 `forward_stream` 补 `gap(transport)`。
- `actor/swarm.rs` 把 `Overlay` action 搬到 `actor/swarm/session_actions.rs`，从 975 行降到
  944 行（`session_actions.rs` 334 行），单文件仍远低于 1000 行。
- `MAX_LIVE_STREAMS` 更名为 `MAX_LIVE_STREAM_STARTS`，注释明确它是 engine 的回调启动
  信号量，不是活动订阅预算；活动预算由执行者 `max_subscriptions` 计数。

## 5. 文档

- `docs/code-index/peri-swarm.md`：补充 `commit/handoff/turn_job/control`、`stream.rs`、
  gateway 的“已移交/`gap(transport)`”语义，以及 P3 测试地图。
- `docs/reference/swarm-agent-integration.md`：补充预订阅失败 503、`gap.reason`、Cluster
  受理语义、控制目标绑定与实现定位。
- `docs/design/65-swarm-session-scheduling.md`：把已删除的 `PendingTurn` 表述改为执行者
  受管任务（`TurnJob`）。
- `docs/verification/swarm-65-p0-baseline.md`：把“受理后掉线”的 P3 状态更新为已覆盖的
  用例名，不改写原缺陷描述。

## 6. 未运行 / 未验证

- **40 个并发 live callback 启动被 start 信号量拒绝的比例**：本片只测了 32 个顺序活动
  订阅与第 33 个预算拒绝，没有构造 40 个并发启动；两者是独立指标，不能互相代替。
- 计划 §S5 步骤 2 的 engine 级慢读者 gap、actor 传输中断、重连补缺、删除/休眠明确结束：
  这些行为由 Mini 的 `swarm_p3_subscription_test` / `swarm_p3_event_contract_test` 覆盖；
  engine 侧只跑了本报告第 2 节的 7 条，未逐条重复构造传输中断。
- 跨实例接管、在途工具迁移、真实多副本/容量、真实 PostgreSQL 全量故障矩阵、真实官方
  SDK 进程、全量 e2e：不在 P3 S5 范围，未运行。

## 7. 偏差

1. 计划建议新增 `tests/it/rivet_actor_stream_test.rs`；实现为
   `tests/it/rivet_actor_p3_test.rs`，并作为 `rivet_actor_test` 子模块复用其中的 engine
   harness（`ServedRegistry`、stub、`collect_until_terminal`）。用例名与运行隔离方式不受
   影响。
2. 计划 §S5 的“40 并发启动 429”没有落地；本片只记录 32 活动/33 拒绝的预算数字，并在
   第 6 节明确列为未运行。
3. `RivetHandoff` 没有新增 `drain`/`begin_activity` 覆写：代码事实是 actor 关闭走
   `drain_stopping_turn`，这两个默认值在 Cluster 没有调用方；补齐会引入无消费者的生命周期。
