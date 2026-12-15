# Swarm 65 P0 行为基线

> **历史记录。** 下列进行中状态、日期和行号保留原记录口径，不能作为当前调度实现或验收结果。原基线所列文件按文内 SHA 查阅；现行边界见 [设计 65](../design/65-swarm-session-scheduling.md)，后续证据见 [P3](swarm-65-p3-acceptance-events.md)、[P4](swarm-65-p4-local-scheduling.md)、[P5](swarm-65-p5-telemetry-maintenance.md) 与 [Mini PGX](swarm-mini-pgx.md)。

> **状态**　P0 进行中。跨键创建、跨键冷附着、旧审批恢复、预订阅失败四例已建立并确认
> 当前为红色；Mini 依赖门脚本已建立并通过。空闲释放、受理后掉线与 Mini 二进制/OTLP
> 仍未建用例或环境未备。本文不把未运行项写成通过。
>
> - 日期：2026-11-11
> - 基线：`1525d2103`（分支 `feat/swarm-65`；worktree 内设计补丁尚未提交）
> - 设计：[Swarm 会话调度与共享运行时](../design/65-swarm-session-scheduling.md)
> - 范围：`peri-swarm` 的 Mini/Cluster 入口、服务共享粒度、跨键调度、遥测与测试边界。

## 1. 工具链与依赖

| 项 | 值 | 来源 |
| --- | --- | --- |
| rustc | 1.99.0 (b940084d7 2026-09-28) | `rustc --version` |
| cargo | 1.99.0 (5f94df478 2026-08-27) | `cargo --version` |
| toolchain | 1.99.0，含 rustfmt/clippy | `rust-toolchain.toml` |
| OS | macOS 26.5.1，arm64 | `sw_vers` / `uname -m` |
| rivetkit | 3.1.1 | `Cargo.lock` |
| opentelemetry | 0.28.0 | `Cargo.lock` |
| sqlx | 0.9.0 | `Cargo.lock` |
| tokio | 1.53.1 | `Cargo.lock` |
| reqwest | 0.12.28 | `Cargo.lock` |

## 2. 两套入口与服务路径

| 入口 | 启动链 | 服务对象与会话状态 |
| --- | --- | --- |
| Mini | `peri-swarm --mini`（完整构建）或 `--no-default-features` 默认入口 → [`main.rs:48`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/main.rs#L48) 解析 → [`main.rs:72-75`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/main.rs#L72-L75) 只初始化 `fmt` 日志 → [`bootstrap/mini.rs:16`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/bootstrap/mini.rs#L16) `run_mini` | [`bootstrap/mini.rs:27`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/bootstrap/mini.rs#L27) 构造**一个** `AcpSwarmService`，Router 与 Automation 共享它。`sessions`/`channels` 是进程级多会话 map（[`actor/service.rs:345-346`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/actor/service.rs#L345-L346)），`create_lock`/`attach_lock` 因而跨所有 `logicalId` 生效 |
| Cluster | `peri-swarm`（默认 `full`）→ [`main.rs:78-84`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/main.rs#L78-L84) `telemetry::init` + `run_with_telemetry` → [`bootstrap.rs:681`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/bootstrap.rs#L681) | [`gateway/rivet_service.rs:61`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/gateway/rivet_service.rs#L61) 是每请求转发适配器；每个 Rivet actor 在 [`actor/swarm.rs:276`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/actor/swarm.rs#L276) 单独构造 `AcpSwarmService`。因此同一把 `create_lock`/`attach_lock` 只覆盖该 actor 的一个 `logicalId` |

直接后果：**跨键串行是 Mini 单服务导致的当前差异**，Cluster 的每 actor 服务天然按键隔离。P4 去掉 Mini 的全进程锁后，两套调度器仍使用同一个单会话执行逻辑。

## 3. 构建特性与测试分层

`Cargo.toml` 当前只有两个 feature：

| feature | 内容 |
| --- | --- |
| `default` | `["full"]` |
| `full` | `rivetkit`、`opentelemetry`/`opentelemetry_sdk`/`opentelemetry-otlp`/`opentelemetry-http`、`tracing-opentelemetry` |

没有独立的 `rivet` 或 `telemetry` feature；`gateway`/`telemetry` 模块由 `cfg(feature = "full")` 整体门控（[`lib.rs:23-31`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/lib.rs#L23-L31)）。`tests/it` 没有 `cfg(feature = ...)` 门控。目标中的四种组合（精简、仅遥测、仅 Rivet、完整）尚未建立。

### 忽略测试清点

| 位置 | 基线 | P0 后 | 性质 |
| --- | --- | --- | --- |
| `peri-swarm/tests/it` | 10 | 14 | 真实环境用例 + 新增 4 条红色 P0 基线（2 条跨键调度、1 条旧审批恢复、1 条预订阅失败；按 `#[ignore]` 属性计数） |
| `peri-swarm/src`（lib 单测） | 44 | 44 | 全部是 `requires PERI_TEST_POSTGRES_URL` 的真实 PostgreSQL 用例（按属性计数） |

`tests/it` 基线 10 条：

- 双 PostgreSQL 库 5 条：`state_store_test`、`state_store_failure_test`（2）、`state_store_none_delete_test`、`state_store_agent_sessions_test`。
- 本地 Rivet Engine 3 条：`rivet_actor_test`、`rivet_actor_replica_test`、`rivet_actor_idle_turn_test`。
- Node.js + `openai@7.60.0` 1 条：`items_official_pagination_test`。
- 本地 ACP 测量 1 条：`actor_runtime/messaging`。

真实/替身分层：默认 `tests/it` 用 `MemorySwarmStore`、模型 stub 与进程内 ACP；真实 PostgreSQL、Rivet、官方 SDK 的用例全部显式 `#[ignore]`。新增的 4 条 P0 用例也使用 `MemorySwarmStore`/`InMemorySwarmService`，但它们验证的是**调度、恢复与订阅边界**，不把内存替身当作持久化或真实传输证据。预订阅用例的 `ClosedStreamProxy` 只替换 `open_stream` 的返回形状并统计 `create_session`，其余方法委托现有 fake。

## 4. P0 差异表

| 场景 | 期望（设计） | 实际与失败位置 | 修复阶段 | 当前 `#[ignore]` |
| --- | --- | --- | --- | --- |
| 跨键创建 | A 的 `create_session` 被阻塞时，B 在 A 释放前完成；同键仍只初始化一次 | Mini 一个 `AcpSwarmService`，`create_lock` 在读取 store **之前**取全进程锁（[`actor/service/api.rs:15`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/actor/service/api.rs#L15)，store 读在 `:25-29`）。新增用例红色 | P4（P2 提取单会话执行者后） | 是：`swarm_p0_scheduling_test::cross_key_create_is_not_serialized` |
| 跨键冷附着 | B 的冷附着不等待 A；订阅也按单键协调 | Mini 的 `attach_lock` 覆盖 store 读取与 `swarm_has_open_turn`（[`actor/service/host.rs:14`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/actor/service/host.rs#L14)，恢复判定在 [`service/mod.rs:478-489`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/service/mod.rs#L478-L489)）；`subscribe` 也取同一把锁（[`actor/service/api.rs:906`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/actor/service/api.rs#L906)）。新增用例红色 | P4（P2 后） | 是：`swarm_p0_scheduling_test::cross_key_cold_attach_is_not_serialized` |
| 空闲不释放 | 默认 300 秒；最后一份活动凭证释放后无持有者则停止准入、排空；冷读不启动 ACP | Mini 由按键目录的空闲堆按单调时间退役（`PERI_SWARM_SESSION_IDLE_SECS` 默认 300，`0` 关闭），到期前经共享 `RetirementBlockers` 复核；停止未确认保留阻断条目并拒绝重建。Cluster 保留 Rivet `SLEEP_TIMEOUT = 300s`，`on_sleep`/`on_destroy` 转发同一退役规则 | P4（已完成） | 否：[P4 验收](swarm-65-p4-local-scheduling.md) 的 `swarm_p4_idle_test`；真实默认 300 秒用例为 `#[ignore]` |
| 受理后掉线 | 已受理 turn 继续完成或明确中断；断开不取消，进程退出可解释；外部调用不重复 | Mini 在 HTTP 受理后直接 `tokio::spawn(run_pending_turn)`（首次创建 [`http/handlers.rs:224`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/http/handlers.rs#L224)，追问 `:432-436`），任务未登记、关闭时不结算；简单断线不取消它，但进程退出会丢失。Cluster 用 `keep_awake` + `wait_until`（[`actor/swarm.rs:154-164`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/actor/swarm.rs#L154-L164)） | P3 | 是：[P3 验收](swarm-65-p3-acceptance-events.md) 的 `dropping_the_http_future_after_acceptance_still_completes`；Cluster engine `submit_input_hands_off_before_the_terminal` |
| 预订阅失败 | 建会话前预订阅必须确认就绪；失败在发头前报错并释放接收端，不能把关闭通道当成功 | Cluster `open_stream` 捕获订阅错误后返回一个立即关闭的 `broadcast` 通道（[`gateway/rivet_service.rs:528-545`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/gateway/rivet_service.rs#L528-L545)），HTTP 仍继续 create；Mini 的 `open_stream` 不核对会话行，直接分配 hub（[`actor/service/api.rs:931-939`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/actor/service/api.rs#L931-L939)）。新增用例红色：关闭接收端后仍调用 `create_session`（count=1），并返回 `200` + `text/event-stream` | P3 | 是：`swarm_p0_subscription_test::failed_pre_subscribe_does_not_start_the_first_turn` |
| 旧审批恢复 | 激活时按持久事实结算无法作答的旧审批；两端同一逻辑 | 只有 Cluster `on_start` 调用 `settle_orphan_approvals`（[`actor/swarm.rs:295-322`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/actor/swarm.rs#L295-L322)）。Mini 没有激活钩子，新服务从 START 订阅时旧审批仍保留：seq 1 之后没有 `settled` 行，末尾 `requires_action` 快照仍含 `appr_seeded`。新增用例红色 | P2 | 是：`swarm_p0_recovery_test::mini_restart_settles_the_orphan_approval` |
| Mini 依赖门 | 精简特性（`--no-default-features`）依赖树不含 `rivetkit`/`opentelemetry`；lib+bins 可编译 | 当前已满足：`scripts/check-swarm-mini-deps.sh` 的 `cargo tree --edges normal` 无命中，`cargo check --lib --bins` 通过。`--all-targets` 因 `tests/it/main.rs` 的 full-only 模块不可用，属 P5 前置，未纳入通过条件 | 无（P5 前置门） | 否：脚本 `scripts/check-swarm-mini-deps.sh` |
| 无遥测 Mini | 结构化日志始终可用；OTLP 为可选能力，未配置时本地可运行 | Mini 分支只 `tracing_subscriber::fmt().try_init()`（[`main.rs:72-75`](https://github.com/KonghaYao/peri/blob/1525d210304264e1995b2c1f09b199a9be10dcc1/peri-swarm/src/main.rs#L72-L75)），不调用 `telemetry::init`，也不传播 OTLP 上下文 | P5 | 未建用例/环境未备 |
| 完整二进制 `--mini` | 与精简构建共享同一启动与遥测初始化；不连接 Engine | `--mini` 已绕过 `run_with_telemetry`、不连接 Engine；但仍跳过 `telemetry::init`，与 `run_with_telemetry` 是两套启动函数 | P5（P1 收敛后） | 未建用例/环境未备 |
| Mini OTLP | Mini 可单独启用遥测且依赖树无 Rivet；完整构建跑 Mini 也用同一遥测初始化 | 没有 `telemetry` feature；OTLP 依赖与 `rivetkit` 同在 `full` 下，Mini 路径永不初始化导出器 | P5 | 未建用例/环境未备 |

## 5. P0 用例：执行方式与真实结果

### 5.1 跨键调度（已有基线）

```sh
cargo fmt --check -p peri-swarm
ulimit -n 8192
./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it \
    -- swarm_p0_scheduling_test
./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it \
    -- swarm_p0_scheduling_test --ignored
```

结果（2026-11-11，本 worktree）：

| 命令 | 真实结果 |
| --- | --- |
| `cargo fmt --check -p peri-swarm` | 通过（无 diff） |
| `test --test it --no-run` | `Finished test profile ... in 12.00s`；只有 `ld: __eh_frame section too large` 链接器警告 |
| 默认过滤（不加 `--ignored`） | `1 passed; 0 failed; 2 ignored; 292 filtered out; finished in 0.00s`。通过的是 `fixture_gate_and_approval_seed_smoke` |
| 两条跨键用例 `--ignored` | `0 passed; 2 failed; 0 ignored; 293 filtered out`，`exit 101`，三次复跑结果相同（0.33–0.65s） |

红色失败位置（原文）：

```text
---- swarm_p0_scheduling_test::cross_key_create_is_not_serialized stdout ----
panicked at peri-swarm/tests/it/swarm_p0_scheduling_test.rs:155:5:
cross-key create was serialized: B did not settle while A was blocked in
swarm_get_session (create_lock in actor/service/api.rs holds across the store read)

---- swarm_p0_scheduling_test::cross_key_cold_attach_is_not_serialized stdout ----
panicked at peri-swarm/tests/it/swarm_p0_scheduling_test.rs:224:5:
cross-key cold attach was serialized: B did not settle while A was blocked in
swarm_has_open_turn (attach_lock in actor/service/host.rs is process-wide)
```

两条用例在 B 的 300ms 判定窗口内都没有完成；释放 A 后 B 才继续并停在模型校验错误
（`model_not_supported`），说明失败不是 fixture 提前返回或模型路径造成的。未出现挂死。

### 5.2 旧审批恢复与预订阅失败（本次新增）

```sh
ulimit -n 8192
./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- swarm_p0_recovery_test
./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- swarm_p0_recovery_test --ignored
./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- swarm_p0_subscription_test
./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- swarm_p0_subscription_test --ignored
```

结果（2026-11-11，本 worktree；`--no-run` 本次 `Finished test profile ... in 5.85s`）：

| 命令 | 真实结果 |
| --- | --- |
| 默认过滤 `swarm_p0_recovery_test` | `0 passed; 0 failed; 1 ignored; 296 filtered out; finished in 0.00s` |
| `swarm_p0_recovery_test --ignored` | `0 passed; 1 failed; 0 ignored; 296 filtered out`，`exit 101`，0.05s |
| 默认过滤 `swarm_p0_subscription_test` | `0 passed; 0 failed; 1 ignored; 296 filtered out; finished in 0.00s` |
| `swarm_p0_subscription_test --ignored` | `0 passed; 1 failed; 0 ignored; 296 filtered out`，`exit 101`，0.03s |

红色失败位置（原文，长行按阅读宽度折行）：

```text
---- swarm_p0_recovery_test::mini_restart_settles_the_orphan_approval stdout ----
panicked at peri-swarm/tests/it/swarm_p0_recovery_test.rs:83:9:
Mini restart left approval appr_seeded pending: no settled row was appended after seq 1;
restart replay still projects [Object {"type": String("mcp_approval_request"), "request_id":
String("appr_seeded"), "turn_id": String("turn_seeded"), "request": Object {"type":
String("mcp_tool_call"), "server_label": String("server-a"), "name": String("search"),
"arguments": Object {}, "message": String("MCP tool `search` on server `server-a` requires
approval")}}] (cluster settles it on start; fix in P2/P4)

---- swarm_p0_subscription_test::failed_pre_subscribe_does_not_start_the_first_turn stdout ----
panicked at peri-swarm/tests/it/swarm_p0_subscription_test.rs:237:5:
assertion `left == right` failed: the closed pre-subscribe still reached create_session
(status 200 OK, content-type "text/event-stream"); http/handlers.rs:201-215 continues after
open_stream
  left: 1
 right: 0
```

恢复用例先确认 `subscribe` 成功并取到重放快照，再断言持久结算：新服务（同一 store、
没有 `shutdown_all`）收到 START 订阅，但 seq 1 之后没有 `settled` 行，末尾快照仍为
`appr_seeded`。预订阅用例确认 handler 在关闭接收端后仍调用 `create_session`（count=1）
并返回 `200` + `text/event-stream`；`open_stream` 本身是 `ClosedStreamProxy` 直接构造的
“sender 已丢弃”形状，与 `gateway/rivet_service.rs:528-545` 的失败返回一致。

### 5.3 Mini 依赖门

```sh
bash scripts/check-swarm-mini-deps.sh
```

真实输出（`exit 0`；首次冷构建 `check` 用 1m 13s，复跑输出相同）：

```text
[swarm-mini-deps] cargo tree -p peri-swarm --no-default-features --edges normal
[swarm-mini-deps] OK: 精简特性依赖图不含 rivetkit/opentelemetry
[swarm-mini-deps] cargo check -p peri-swarm --no-default-features --lib --bins
[swarm-mini-deps] OK: lib + bins 在 --no-default-features 下编译通过
[swarm-mini-deps] NOTE: --all-targets 不纳入通过条件（tests/it 的 full-only 模块属 P5 前置）
```

脚本使用 `scripts/cargo-rmcp-patched.sh` 执行同一条 `cargo tree` / `cargo check`，并加
`--locked`；`--all-targets` 当前因 `tests/it/main.rs` 的 full-only 模块不可编译，未纳入
本脚本的通过条件。

## 6. 环境矩阵与未运行项

| 项 | 状态 | 说明 |
| --- | --- | --- |
| Docker | 可用 | `docker --version` 29.4.0；daemon 可达。已有与本任务无关的 PostgreSQL 容器，但**未**为本任务创建专用双库 |
| PostgreSQL 双库 | 未建立 | 未设置 `PERI_SWARM_SESSION_STORE` / `PERI_SWARM_STATE_STORE`；未创建临时数据库、未导出 DSN |
| psql / pg_isready | 不存在 | 宿主 PATH 无这两个客户端；未通过容器内客户端执行 SQL |
| Rivet CLI / Engine | 不存在 / 未运行 | 宿主无 `rivet`；未启动本地 Engine，Cluster 真实入口未验证 |
| peri-sandbox | 不存在 | 宿主无 `peri-sandbox`；Sandbox 路径未运行 |
| 官方 SDK | 未安装 | Node v26.9.0 / npm 11.19.1 可用，但 `node_modules/openai` 不存在 |
| 精简构建（lib+bins） | 已运行 | `scripts/check-swarm-mini-deps.sh` 通过（依赖树无 `rivetkit`/`opentelemetry`，`cargo check --lib --bins` 成功）；未启动 Mini 进程，未跑 `--all-targets` |
| OTLP collector | 未运行 | 无接收端，未验证导出、失败退避或 flush |
| 真实 300 秒空闲 | 未运行 | 未等待默认期限，也未使用受控时钟替代 |

## 7. 未测量项

以下项目本次**未测量**，不作为基线结论：

- 启动耗时、进程树、监听器数量、连接数/池占用、活动 Host/任务/通道数量。
- RSS、FD、对象回收和 trim 行为。
- 真实 HTTP/SSE 的首帧延迟、断线续读、慢读者与预订阅失败轨迹。
- PostgreSQL 双库下的持久行、事务边界和恢复轨迹。
- 真实 Rivet 多副本、Sandbox、官方 SDK 的外部调用计数与错误映射。

## 8. 结论与下一步

1. 当前可以稳定复现的 P0 差异有四条红色用例（2 条跨键调度、1 条旧审批恢复、1 条预订阅失败）；它们默认不运行，避免把现状录成通过。
2. `GatedStore`、`free_addr`、`SessionSeed`/`ApprovalSeed` 已落在测试边界；`ApprovalSeed` 的 session/turn/pending-approval 形状由一条非 ignored 冒烟用例覆盖。预订阅用例新增的 `ClosedStreamProxy` 只在测试内委托现有 `InMemorySwarmService`。
3. Mini 依赖门 `scripts/check-swarm-mini-deps.sh` 已通过（精简特性 tree 无 `rivetkit`/`opentelemetry`，lib+bins 可编译）；`--all-targets` 仍是 P5 前置。
4. 仍未建用例：空闲释放（P4）、受理后掉线（P3）；Mini 二进制与 OTLP（P5）环境未备。
5. 本阶段未修改生产代码、未新增依赖、未提交。

## 9. P1a：统一 Mini/Cluster 进程信号（2026-11-11）

> 本节只记录 P1 的第一刀：共享信号与关闭触发。P0 的用例、计数和结论不变；资源装配、
> 网关/Router/TLS/Registry 收敛等 P1 其余内容未做。

### 9.1 改动

1. 新增 [`bootstrap/signal.rs`](../../peri-swarm/src/bootstrap/signal.rs)：Mini 原有的 `shutdown_signal()` 原样迁入（Unix 同时等待 `SIGINT` 与 `SIGTERM`，非 Unix 仅 Ctrl-C），两套入口共用；失败的映射收敛为 `signal_error()` → `BootstrapError::Signal`。
2. Mini（[`bootstrap/mini.rs:61`](../../peri-swarm/src/bootstrap/mini.rs)）改为调用共享信号。`shutdown.cancel()` → scheduler drain → `shutdown_all()` → gateway drain → `stores::close` 的顺序与错误归并未改。
3. Cluster（[`bootstrap.rs:852`](../../peri-swarm/src/bootstrap.rs)）由只等待 `tokio::signal::ctrl_c()` 改为共享信号。成功分支仍打印 `shutdown signal received`，失败仍映射 `BootstrapError::Signal`；`shutdown.cancel()`、HTTP/Registry/trim/scheduler drain 与 `stores::close` 的顺序未改。
4. [`main.rs`](../../peri-swarm/src/main.rs) 模块注释的退出信号从 SIGINT 更正为 SIGINT 或 SIGTERM。
5. 未改公共 API、协议、持久化、Cargo feature 与依赖。

### 9.2 Cluster 行为差异

Cluster 此前只响应 SIGINT；现在 SIGTERM 进入同一 select 分支：记录 `shutdown signal received`、返回 `Ok(())`，再按原顺序 cancel/drain/close，进程以成功退出。这是本次统一的目标行为，不是回退。

### 9.3 验证

| 命令 | 真实结果 |
| --- | --- |
| `./scripts/cargo-rmcp-patched.sh fmt --check -p peri-swarm` | 通过（exit 0） |
| `git diff --check` | 通过（exit 0） |
| `./scripts/cargo-rmcp-patched.sh check --locked -p peri-swarm --features full` | 通过，`Finished dev profile ... in 1m 06s` |
| `./scripts/cargo-rmcp-patched.sh check --locked -p peri-swarm --no-default-features` | 通过，`Finished dev profile ... in 13.98s` |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib -- bootstrap` | `51 passed; 0 failed; 0 ignored; 765 filtered out` |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --no-default-features --lib -- bootstrap::signal` | `1 passed; 0 failed`（测试构建 1m 48s） |

新增纯逻辑单测 `bootstrap::signal::tests::signal_error_keeps_the_io_message`：`std::io::Error` 的文本原样进入 `BootstrapError::Signal`；两种特性下均通过。

### 9.4 未验证

1. **真实 SIGTERM 进程级用例未建/未运行**：Mini 与 Cluster 启动都要求双 PostgreSQL DSN（Cluster 还需可用的 Rivet Engine），本 worktree 未建立专用双库，环境不备；未用“启动失败即退出”的进程冒充信号验证。
2. 环境就绪后的建议命令（Mini，需先构建二进制）：

   ```sh
   PERI_SWARM_BIND=127.0.0.1:18080 \
   PERI_SWARM_API_KEY=<deployment-key> \
   PERI_SWARM_SESSION_STORE='postgres://…/peri_session' \
   PERI_SWARM_STATE_STORE='postgres://…/peri_swarm' \
   PERI_SWARM_MACHINE_ID=<uuid> \
   PERI_SWARM_WORKSPACE_ROOT=/tmp/peri-swarm-ws \
   ./target/debug/peri-swarm --mini & pid=$!
   sleep 2 && kill -TERM "$pid" && wait "$pid"
   ```

   断言：进程退出码为 0；日志出现双库 close 记录（`remote Peri session store closed`、`swarm state store closed`）；无残留监听器或子进程。Cluster 入口用同一组变量再加 Rivet 配置启动，额外断言 `shutdown signal received`。
3. 未验证 SIGTERM 与在途 turn 的交互（“拒绝新工作、限时结算”属 P1 后续）。

## 10. P1b2a：资源所有权与绑定顺序（2026-11-11）

> 本节只记录 P1b 的第一刀：`Stores` 结构体与 Mini/Cluster 的启动顺序对齐。不合并两套
> 启动函数；Mini 专用数据库锁、单一 assembly 与 P2–P7 未做。

### 10.1 改动

1. [`bootstrap/stores.rs`](../../peri-swarm/src/bootstrap/stores.rs) 的 tuple 返回改为
   `Stores { resources, session, state }`，提供 `Stores::open` / `Stores::close`。打开仍是
   会话库 → 状态库；状态库失败时先关会话库并返回原错误。关闭仍是会话库 → 状态库，会话库
   关闭失败不跳过状态库关闭，错误合并顺序 `outcome.and(session).and(state)` 未变。
2. [`bootstrap.rs`](../../peri-swarm/src/bootstrap.rs) 新增 `bind_listener(addr)`，统一返回
   `(TcpListener, SocketAddr)` 与 `BootstrapError::Bind`。Cluster 顺序改为
   preflight → Vault runtime → bind → `Stores::open` → deployment/service/Router → registry；
   原先 stores 在 bind 之前。
3. [`bootstrap/mini.rs`](../../peri-swarm/src/bootstrap/mini.rs) 顺序改为
   Vault runtime → bind → `Stores::open`（原先 bind 在 Vault/stores 之前）。两端的
   service/scheduler/gateway 构造与关闭排空顺序未改。
4. 未改 service/actor/registry 签名，未新增 `launch.rs`/`modes.rs`、依赖、schema 或 feature；
   HTTP 与存储契约不变。

### 10.2 行为差异

1. Cluster 端口在打开双库前已被占用。store 打开/迁移期间监听端只进入内核 backlog，没有
   请求被处理；若打开失败，listener 随错误释放，等待中的连接被重置。这是“端口冲突不留
   已打开 store”的直接结果。
2. Mini 的 Vault runtime 条件先于 bind：Vault 配置或桥探测失败优先报错，端口冲突只在 Vault
   通过后出现。这是与 Cluster 对齐的目标顺序，不是回退。
3. `Stores.resources` 现在随 `Stores` 在 `close` 末尾释放；`session.shutdown()` 与
   `state.close()` 仍先执行，关闭权与执行顺序不变。
4. 日志 `opening the remote Peri session store` 仍在 bind 之后打印；其 `bind` 字段仍是配置
   地址，端口为 `0` 时与 Cluster 监听日志里的实际 `bound` 地址不同（旧行为相同）。

### 10.3 端口冲突优先于 store

新增两条 lib 测试（full 构建同时运行）：

- `bootstrap::tests::a_bind_conflict_fails_before_any_store_is_opened`
- `bootstrap::tests::mini_reports_a_bind_conflict_before_any_store_is_opened`

两条用例都占用 `127.0.0.1:0`，把双库 DSN 指向已关闭的 `127.0.0.1:1`，断言启动返回
`BootstrapError::Bind`；随后释放占用端口并再次 bind 成功。全程不依赖 PostgreSQL 或 Rivet。

真实结果：

1. 实现前运行 Cluster 用例为红色：`StoreOpen("无法打开远程会话存储: store operation timed
   out (NotApplied)")`，20.04s；旧顺序确实先尝试打开 store。
2. 实现后 `-- bootstrap::tests::` 为 `55 passed; 0 failed`（full）、`52 passed; 0 failed`
   （`--no-default-features`），两次运行均在 0.1s 内；启动在 bind 即返回，未接触数据库。
3. 端口释放断言在实现后通过。

| 命令 | 真实结果 |
| --- | --- |
| `./scripts/cargo-rmcp-patched.sh fmt --check -p peri-swarm` | 通过（exit 0） |
| `git diff --check` | 通过（exit 0） |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib -- bootstrap` | `55 passed; 0 failed; 765 filtered out` |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --no-default-features --lib -- bootstrap` | `52 passed; 0 failed; 738 filtered out` |
| `./scripts/cargo-rmcp-patched.sh check --locked -p peri-swarm --features full --lib --bins` | 通过，`Finished dev profile ... in 10.24s` |
| `./scripts/cargo-rmcp-patched.sh check --locked -p peri-swarm --no-default-features --lib --bins` | 通过，`Finished dev profile ... in 9.14s` |

### 10.4 未验证与后续

1. 未用真实 PostgreSQL/Rivet 验证新顺序下的成功启动路径；本 worktree 未备双库与 Engine。
   端口冲突路径是纯启动路径，不依赖外部服务。
2. bind 提前后，真实客户端在 store 打开期间的连接排队、超时与重置行为未测量，未跑 E2E。
3. Mini 专用 advisory lock（P1b 计划中的 `[Mini lock]`）未实现；目标位置是 bind 之后、
   `Stores::open` 之前。
4. 未合并两套启动函数，未引入单一 assembly；属 P1b2b。
5. 未跑全量 E2E 与 `mise run check`。
## 11. P1b2b：单启动函数与模式装配（2026-11-11）

> 本节把 Mini 与 Cluster 的两套启动函数收敛为一个共享 runner。不实现 TaskSet 监督（P1b3）
> 与 Mini advisory lock（P1b4）；`main.rs`、`run`、公开入口签名均未改。

### 11.1 改动

1. 新增 [`bootstrap/launch.rs`](../../peri-swarm/src/bootstrap/launch.rs)：
   `LaunchMode { Mini, Cluster(full) }`、`LaunchEnv`（full 构建携带可选 telemetry）、
   `run_process` 与可注入停止信号的 `run_until`；共享顺序与清理都在此处。
2. 新增 [`bootstrap/modes.rs`](../../peri-swarm/src/bootstrap/modes.rs)：
   `Assembly { service, tasks, host_stop }`、`assemble_mini` / `assemble_cluster`（full）、
   `SessionHostStop` 端口与 Mini 的 `AcpSwarmService::shutdown_all` 适配。具体 ACP/Rivet
   类型只出现在此模块，runner 不引用。
3. `run_mini` / `run_with_telemetry` 只做参数转换；Mini 的 `AcpSwarmService`、Cluster 的
   `StaticDeployment`/`RivetSwarmService`/registry 构造保持原样。
4. 未改 service/actor/deployment 签名、Cargo feature、依赖、HTTP/SSE、存储或配置契约。

### 11.2 共享顺序

1. 非 loopback 警告。
2. Cluster：解析 Rivet token、打印配置、外部 engine preflight；Mini 跳过。
3. Vault runtime。
4. bind（端口冲突仍先于任何 store）。
5. `Stores::open`（Mini lock 预留位置）。
6. 模式装配：Mini 构造 ACP 服务；Cluster 安装 deployment、构造 Rivet 服务与 registry 任务。
7. AppState（registry/Vault/passthrough/telemetry）→ `build_router`。
8. 启动 gateway、模式任务、scheduler、allocator trim。
9. 打印实际 bound 地址；等待信号或任一 server task 结束。
10. cancel → drain server/mode 任务与 scheduler → `hosts.stop_all`（Mini）→ drain trim →
    `Stores::close`。

### 11.3 行为差异

1. Mini 现在也打印非 loopback 警告；原先只有 Cluster 打印。
2. Mini 新增周期 allocator trim（600s）；`trim_allocator` 不再受 `full` feature 限制。
3. Mini 清理顺序变为 gateway drain → scheduler drain → `shutdown_all` → trim drain →
   close。原先为 scheduler drain → `shutdown_all` → gateway drain；host stop 前网关已停止
   接受/排空请求。Cluster 的 scheduler 与 trim drain 顺序互换，语义不变。
4. Mini 监听日志使用实际 bound 地址（配置端口为 `0` 时与旧日志不同），并新增
   `shutdown signal received`。
5. Cluster 的 gateway/scheduler 使用本次启动打开的 `Stores`；若同一进程已安装另一
   deployment（仅嵌入式/测试可能），actor 服务使用首次安装的状态库，而网关使用本次库。
   正常进程只启动一次，两者相同。
6. `/healthz` 与路由构造未变；Mini 调用 `with_optional_telemetry(None)` 与旧默认等价。

### 11.4 测试与检查

新增 `bootstrap::launch::tests`：fake `SessionHostStop` 调用一次、`wait_any` 的完成槽位
与错误通道、空模式任务保持 pending、trim 任务随 cancel 退出、plain env 无 telemetry。

| 命令 | 真实结果 |
| --- | --- |
| `fmt --check -p peri-swarm` / `git diff --check` | 通过（exit 0） |
| `check --locked -p peri-swarm --features full --lib --bins` | 通过 |
| `check --locked -p peri-swarm --no-default-features --lib --bins` | 通过 |
| `test --locked -p peri-swarm --lib -- bootstrap` | `60 passed; 0 failed; 765 filtered out` |
| 同上 `--no-default-features` | `56 passed; 0 failed; 738 filtered out` |
| `clippy -p peri-swarm ... --no-deps -- -D warnings`（两种 feature） | 通过 |

### 11.5 未验证与后续

1. 未用真实 PostgreSQL/Rivet 验证成功启动、信号排空与 Vault 顺序；本 worktree 未备双库与
   Engine。bind 冲突路径仍由既有 Mini/Cluster 用例覆盖。
2. TaskSet 监督属 P1b3；Mini advisory lock 属 P1b4，保留注释位置，未实现（已由 §13 实现）。
3. 未跑全量 E2E 与 `mise run check`。

## 12. P1b3：必要任务监督与清理（2026-11-11）

> 本节把共享 runner 的 `select!` 与手工 handle 集合替换为单一 `TaskSet` 监督。
> 只改变进程内任务的退出语义与清理入口；不实现 Mini advisory lock（P1b4），不改
> `SwarmService`/actor/HTTP/SSE/存储/配置契约、Cargo feature 或依赖。

### 12.1 改动

1. 新增 [`bootstrap/supervise.rs`](../../peri-swarm/src/bootstrap/supervise.rs)：
   - `TaskRole::{Required(failure), Optional}`：必要任务退出映射为进程错误，非必要任务只告警。
   - `NamedTask { component, role, task }`：由模式贡献的类型化任务描述，从 `modes.rs` 移入。
   - `TaskSet`：内部持有 `JoinSet<Result<(), String>>`，按注册顺序记录 component/role/abort handle。
   - `supervise(stop)`：只等待注入的 stop future 或首个必要任务退出；非必要任务退出记录后继续。
   - `drain_required` / `drain_all`：按注册顺序等待退出，超过 `DRAIN_GRACE`（10s）后 abort
     并等待 join 完成；等待期间先完成的其他任务立即按 `task_end` 记录。
2. [`bootstrap/launch.rs`](../../peri-swarm/src/bootstrap/launch.rs) 删除 `wait_any`、`select_all`
   和手工 handle 集合。注册顺序为 gateway → 模式任务（Cluster registry）→ scheduler → allocator
   trim；前三个为必要任务，trim 为非必要任务。
3. [`bootstrap/modes.rs`](../../peri-swarm/src/bootstrap/modes.rs) 的 `Assembly.tasks` 改为
   `Vec<NamedTask>`；Cluster registry 不再在装配阶段 `tokio::spawn`，而是把同一 future 交给
   `TaskSet` 启动。`Assembly` 的 service/host_stop 形状未变。
4. [`scheduler/wiring.rs`](../../peri-swarm/src/scheduler/wiring.rs) 增加 `pub(crate) run`，
   `spawn` 改为 `tokio::spawn(run(...))`。runner 直接 await `run` 的 future，避免为受监督任务
   再套一层 JoinHandle。公开的 `scheduler::spawn` 签名与行为未变。
5. `BootstrapError` 新增 `Scheduler(String)`；gateway 与 registry 继续使用原有错误通道。
6. `tasks.rs` 只保留 `DRAIN_GRACE`、`TaskResult`、`task_end` 与新增的 `log_task_end`；
   单个 `JoinHandle` 的 `drain` 原语由 TaskSet 的 JoinSet 清理替代。

### 12.2 监督语义

1. 必要任务无论以 `Ok(())`、`Err(reason)` 还是 panic/abort 结束，`supervise` 都返回对应的
   `BootstrapError`；原因经 `task_end` 保留 component 与 join 错误上下文。
2. `supervise` 不 cancel token、不 drain。`launch` 在它返回后只执行一次
   `shutdown.cancel()`，顺序为：`drain_required`（gateway → 模式任务/registry → scheduler）→
   Mini `hosts.stop_all` → `drain_all`（allocator trim）→ `stores.close`。
3. 信号语义保持原样：成功打印 `shutdown signal received` 并返回 `Ok(())`；等待信号失败仍映射
   `BootstrapError::Signal`。信号与必要任务同时就绪时仍由 `select!` 决定，未新增优先级。
4. 非必要任务提前退出只记录 `warn`，不取消进程；全部任务消失后仍只等待信号。
5. `TaskSet::spawn` 接收 future 而不是预启动的 `JoinHandle`：`JoinSet` 拥有并负责启动任务，
   无法接管已有 handle。任务仍在注册时立即启动；abort 作用于真实任务，drain 能等待其 join。

### 12.3 行为差异

1. **scheduler 退出从静默变为进程失败**：此前只在关闭时 drain、运行期退出不可见；现在
   `automations.enabled` 时它是必要任务，提前退出返回 `BootstrapError::Scheduler`。关闭时它
   在 token cancel 后以 `Ok(())` 结束，属于正常 drain，不会覆盖信号成功的结果。
2. allocator trim 提前退出（例如 panic）现在会记录 `optional task exited` 警告；进程继续运行。
   关闭时仍最后 drain，默认 10s 后 abort。
3. gateway 与 Cluster registry 的语义不变：提前退出仍是进程失败，信号关闭仍成功返回。
4. 清理等待期间，先结束的其他任务按完成顺序记录，而不是严格的注册顺序；每个任务仍有独立的
   10s 宽限与 abort 回退，最终关闭顺序不变。
5. `NamedTask` 从 `modes.rs` 移到 `supervise.rs`；`Assembly.tasks` 字段类型名不变，仍是任务描述。
6. `scheduler::spawn` 的外部行为不变；新增的 `run` 仅为进程 runner 复用同一循环。

### 12.4 测试与检查

新增 `bootstrap::supervise::tests`（fake task/oneshot，不依赖 PostgreSQL 或 Rivet）：

- `a_required_task_exit_is_a_process_failure`
- `signal_resolves_without_a_task_exit`
- `drain_aborts_a_task_that_ignores_cancellation`
- `an_optional_task_exit_does_not_stop_the_process`

删除已无生产调用的 `wait_any` 用例与单 handle `drain_with_grace` 用例；trim 用例改为直接等待
`allocator_trim` future。

| 命令 | 真实结果 |
| --- | --- |
| `fmt --check -p peri-swarm` / `git diff --check` | 通过（exit 0） |
| `check --locked -p peri-swarm --features full --lib --bins` | 通过 |
| `check --locked -p peri-swarm --no-default-features --lib --bins` | 通过 |
| `test --locked -p peri-swarm --lib -- bootstrap` | `61 passed; 0 failed; 765 filtered out` |
| 同上 `--no-default-features` | `57 passed; 0 failed; 738 filtered out` |
| `clippy -p peri-swarm --no-deps -- -D warnings`（两种 feature） | 通过 |

### 12.5 未验证与后续

1. 未用真实 PostgreSQL/Rivet 验证启动、scheduler 失败与信号排空；本 worktree 未备双库与 Engine。
2. 未建进程级用例验证“必要任务退出导致非零退出码”；当前由 `BootstrapError` 映射与单测覆盖。
3. 信号与必要任务同时就绪的选择仍是竞态：信号可能胜出，此时已完成的任务在 drain 中记录，
   不改变 `Ok(())`；与 P1b2b 行为一致，未新增确定性优先级。
4. 若任务卡在不 yield 的同步阻塞段，abort 仍需等其恢复，drain 可能超过宽限期；与旧 `drain`
   语义相同。
5. Mini advisory lock 属 P1b4，未实现（已由 §13 实现）；TaskSet 已提供必要任务入口与错误通道。
6. 未跑全量 E2E 与 `mise run check`。

## 13. P1b4：Mini 重复实例拒绝与锁失联监督（2026-11-11）

> 本节在 Mini 启动路径上加入进程期独占锁：状态库上的一条 session-level PostgreSQL
> advisory lock，由专用长连接持有；第二个 Mini 在 bind 之后、`Stores::open` 之前被拒绝。
> 锁连接作为必要任务监督，失联即退出并由 `TaskSet` 触发取消与排空。不改表结构/schema/迁移、
> pool 容量、Cluster 多副本语义或依赖。

### 13.1 改动

1. 新增 [`store/postgres/process_lock.rs`](../../peri-swarm/src/store/postgres/process_lock.rs)：
   - `PROCESS_LOCK_KEY`：固定 key `0x7065_7269_7377_6d36`
     （十进制 `8099005302130044214`，即 ASCII `periswm6` 按大端折叠为 `i64`）。单键 advisory
     lock 与 schema 初始化使用的双 int 键空间不重叠，不会互相阻塞。
   - `try_process_lock(config, key)`：用一条**专用** `PgConnection`（不是 pool）执行
     `pg_try_advisory_lock($1)`；连接与取锁各有 20s 预算。已被占用返回 `Ok(None)`。
   - `ProcessLock::check()`：`SELECT 1`，10s 预算；失败返回 `SwarmStateError::ProcessLock`，
     消息只含脱敏的 `postgres://host:port/db`。
   - `ProcessLock::release()`：显式关闭会话（5s 预算），失败只告警，drop 仍会断开 socket。
   - `monitor()`：每 30s 检查一次；取消时关闭连接并返回 `Ok(())`，检查失败时关闭连接并返回
     `Err(reason)`。任务拥有锁，退出即释放。
2. [`bootstrap/launch.rs`](../../peri-swarm/src/bootstrap/launch.rs)：Mini 在 bind 之后、
   `Stores::open` 之前调用 `acquire_process_lock`。取锁失败（连接/查询）映射
   `BootstrapError::ProcessLock`；锁被占用映射 `BootstrapError::DuplicateInstance { target }`，
   target 为脱敏定位串。monitor 在 scheduler 之后注册为 `TaskRole::Required`。
   Cluster 不取锁，多副本语义不变。
3. [`bootstrap.rs`](../../peri-swarm/src/bootstrap.rs)：新增 `DuplicateInstance { target }` 与
   `ProcessLock(String)` 两个错误通道。前者提示停旧宿主并核对会话与外部工具已停止。
4. [`store/mod.rs`](../../peri-swarm/src/store/mod.rs) 与 `store/postgres/mod.rs` 仅增加
   `process_lock` 的 crate 内导出与 `SwarmStateError::ProcessLock`；未改任何表、索引、迁移或
   schema 版本。
5. 修正 HEAD 上 P1b3 遗留的测试引用：`launch_test.rs` 仍引用已删除的 `wait_any` /
   `spawn_allocator_trim` / 旧 `NamedTask` 形状，`tasks_test.rs` 仍引用已删除的
   `drain_with_grace`，导致 `--lib` 测试目标无法编译。按 P1b3 验证文档描述的最小结果删除
   `wait_any` 与单 handle drain 用例，trim 用例改为直接 await `allocator_trim`。

### 13.2 锁语义

1. **key 与作用域**：固定 key，advisory lock 以数据库为作用域。同一状态库的两个 Mini 互斥；
   两个使用不同状态库的部署互不影响。lock 不建表、不写 schema，不依赖 `swarm_meta`。
2. **获取时机**：bind 已成功、双库尚未打开。重复启动既不会碰 session store，也不会建 pool；
   失败返回时监听端口随 listener drop 释放。
3. **释放**：正常关闭为 `shutdown.cancel()` → `drain_required`（gateway → 模式任务 → scheduler
   → monitor，monitor 关闭连接）→ Mini `host_stop` → trim drain → `Stores::close`。
   进程崩溃时由 PostgreSQL 在会话断开后自动释放。
4. **失联监督**：monitor 每 30s `SELECT 1`，10s 预算。失败即退出必要任务，`supervise` 返回
   `BootstrapError::ProcessLock`，runner 取消 token 并按上述顺序排空；不再接受新准入。
5. **边界**：该锁只防误启，不证明旧宿主的外部工具已退出；切换 Mini/Cluster 仍须停旧宿主并
   核对停止证明。
6. **事务池限制（未验证）**：advisory lock 是会话级状态。PgBouncer `pool_mode=transaction`
   不保证一条客户端连接固定映射到同一条服务端会话，锁可能在连接归还时被重置，monitor 的
   `SELECT 1` 也可能落到别的会话。该部署方式不支持且未验证；需要直连或 session 模式连接。

### 13.3 测试

新增 `store::postgres::process_lock_tests`：

- `the_process_lock_key_is_the_documented_ascii_bytes`：key 与 `b"periswm6"` 及十进制值一致。
- `a_connect_error_never_renders_the_password`：带密码的不可达 DSN，错误不含密码且含脱敏 target。
- `the_process_lock_is_exclusive_and_drop_releases_it`（`#[ignore]`，需 PG）：两个独立连接，
  第二个返回 `None`；drop 第一个后限时重试可重新获取。
- `a_lost_backend_fails_the_health_check`（`#[ignore]`）：`pg_terminate_backend` 终止锁会话，
  `check()` 返回错误且含脱敏 target。
- `the_monitor_releases_the_lock_on_shutdown`（`#[ignore]`）：cancel 后 monitor 返回 `Ok`，
  同 key 可重新获取。
- `the_monitor_exits_when_the_lock_session_is_lost`（`#[ignore]`）：会话被杀后 monitor 以
  `Err` 退出，错误含脱敏 target。
- `process_lock_holder_helper` + `a_second_process_is_refused_until_the_holder_exits`
  （`#[ignore]`）：driver 用 `current_exe()` 派生第二个 OS 进程持有生产 key；driver 再用独立
  连接与完整 `run_mini` 各验证一次拒绝（`DuplicateInstance` target 正确）；关闭 holder 的
  stdin 后重新获取成功。helper 只在 `PERI_LOCK_HELPER=1` 时持有，正常 `--ignored` 过滤不会挂起。

隔离 PostgreSQL 上的真实结果：

| 命令 | 真实结果 |
| --- | --- |
| `PERI_TEST_POSTGRES_URL=<isolated> ./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --features full --lib -- store::postgres::process_lock` | `2 passed; 0 failed; 6 ignored` |
| 同上加 `--ignored` | `6 passed; 0 failed; 0 ignored`（含双进程 driver） |

双进程真实二进制实测（本机隔离 PG，`127.0.0.1:55433/peri_swarm_state`）：

`<hash>` 用 `cargo test -p peri-swarm --lib --no-run` 打印的 `Executable unittests ...`
路径替换；`<isolated>` 是同一隔离库的 DSN。

```bash
# 终端 A：持有生产 key，等待 stdin 关闭
PERI_TEST_POSTGRES_URL=<isolated> PERI_LOCK_HELPER=1 \
  target/debug/deps/peri_swarm-<hash> --ignored --exact \
  store::postgres::process_lock::process_lock_tests::process_lock_holder_helper --nocapture

# 终端 B：真实入口；session store 指向另一个不可达数据库，锁检查先于 Stores::open
PERI_SWARM_API_KEY=manual-lock-test \
PERI_SWARM_SESSION_STORE=postgresql://.../peri_session \
PERI_SWARM_STATE_STORE=<isolated> \
PERI_SWARM_MACHINE_ID=<uuid> PERI_SWARM_WORKSPACE_ROOT=<absolute> \
PERI_SWARM_BIND=127.0.0.1:0 \
  ./target/debug/peri-swarm --mini
```

断言与实测：

1. 终端 A 输出 `PERI_LOCK_HELPER_LOCKED`。
2. 终端 B 退出码 `1`，stderr 含
   `another Mini instance already holds the swarm state store at postgres://127.0.0.1:55433/peri_swarm_state`；
   错误串不含 DSN 凭据。
3. 关闭终端 A 的 stdin 后 holder 退出码 `0`；再次运行终端 B 不再出现 duplicate 行，而是继续
   执行到 `cannot open the remote Peri session store: ... store operation timed out (NotApplied)`
   （session store 故意不可达）。这说明锁已在 holder 退出后释放。

### 13.4 检查结果

| 命令 | 真实结果 |
| --- | --- |
| `./scripts/cargo-rmcp-patched.sh fmt --check -p peri-swarm` | 通过（exit 0） |
| `git diff --check` | 通过（exit 0） |
| `check --locked -p peri-swarm --features full --lib --bins` | 通过 |
| `check --locked -p peri-swarm --no-default-features --lib --bins` | 通过 |
| `test --locked -p peri-swarm --features full --lib -- bootstrap` | `61 passed; 0 failed` |
| 同上 `--no-default-features` | `57 passed; 0 failed` |
| `test --locked -p peri-swarm --features full --lib -- process_lock` | `2 passed; 6 ignored` |
| 同上加 `--ignored`（隔离 PG） | `6 passed; 0 failed` |

### 13.5 未验证与风险

1. 未用真实双库完成 Mini 成功启动与信号排空：本 worktree 只有隔离状态库，session store 指向
   不可达地址。已用真实二进制验证拒绝与释放，未验证成功启动后的完整 drain。
2. 锁在 `host_stop` **之前**释放（monitor 是必要任务，`drain_required` 先于
   `SessionHostStop::stop_all`）。旧进程的 ACP 子进程在停止窗口内理论上仍可能写库，而新 Mini
   此时可能已取得锁。已在 §14 修复：锁使用独立 token，`host_stop` 与结算后才释放。
3. 事务池（PgBouncer `pool_mode=transaction`）部署未验证，且会破坏会话级锁的前提；没有启动
   预检能识别这种连接方式。
4. 只有持有锁的会话能显式解锁；若运维在同一会话上执行 `pg_advisory_unlock_all()`，
   `SELECT 1` 监督无法发现。实际只能通过连接/服务端故障丢锁。
5. 进程锁以数据库为作用域而非 schema：同一数据库内不同 schema 的两个部署会互相拒绝。这是
   符合“一个状态库一个部署”的预期，但没有额外的错误区分。
6. 未跑全量 E2E 与 `mise run check`。

## 14. #734 × #735 组合、锁加固与双 Mini 复测（2026-12-08）

### 14.1 基座与合并方式

- #735 已于 2026-12-08T05:13:40Z 以 `84c37e497` 合入 main（squash）。
- #734 以合并提交 `48a8a319e` 合入 main 基座（`git merge origin/main`，不改写已推送历史；
  合并后的 PR diff 与 rebase 等价）；随后合入 `28ca9dba5`（#738 本地 pre-commit 基线门禁），
  当前 head 为 `1a6d1f6fa`。
- 冲突仅 3 处：`bootstrap.rs`、`bootstrap/mini.rs`、`docs/code-index/peri-swarm.md`，
  采用隔离工作树中已验证的组合版本。
- 额外适配 5 处（把 #735 行为落到 #734 的新模块）：
  1. `bootstrap/modes.rs`：`SessionHostStartup::settle_previous_host`；Mini 启动结算；
     `host_stop` 走 `shutdown_all_and_settle(2s)`。
  2. `bootstrap/launch.rs`：取锁后、serve 前调用 `settle_startup`；失败即关库退出
     （`StaleTurnSettlement`）。
  3. `bootstrap/launch_test.rs`：启动结算失败用例。
  4. `tests/it/swarm_fixture.rs`：补齐 #735 新增的 store trait 方法。
  5. `docs/reference/swarm-agent-integration.md`：入口改为 `bootstrap/modes.rs`。

启动顺序：bind → advisory lock → 5s 接管宽限 → 打开双库 → 启动结算 → 服务。
退出顺序：停止准入 → drain required → host_stop（2s 有界结算）→ 释放锁 → 关闭双库。
拿不到锁：`DuplicateInstance`，rc=1，未打开任何 store，不做结算。

### 14.2 锁加固

- `PROCESS_LOCK_CHECK_INTERVAL` 30s → 1s；`CHECK_BUDGET` 10s，锁失联检测上限约 11s。
- 取得锁后 `LOCK_TAKEOVER_GRACE=5s` 再打开双库，避免在上一宿主的失联排空窗口内扫描或结算；
  代价是每次 Mini 启动固定多约 5s。
- 锁 monitor 在启动结算前启动；宽限后与开库后各做一次存活检查。启动结算与锁失联竞速，
  失锁立即中止结算并关库退出，不写入任何终态。
- 锁 monitor 使用独立 `lock_shutdown`，只在 `host_stop` 与结算后释放。
- 仍是有界缓解，不是 fencing lease：被暂停的旧进程或超过 11s 的挂起检查仍可能造成短时重叠。

### 14.3 验证（48a8a319e）

| 检查 | 结果 |
| --- | --- |
| `./scripts/cargo-rmcp-patched.sh check --locked --workspace` | 通过 |
| `test --locked -p peri-swarm --lib` | `796 passed; 0 failed; 50 ignored` |
| `test --locked -p peri-swarm --test it` | `293 passed; 0 failed; 14 ignored`（`ulimit -n 4096`） |
| pre-commit（check/clippy/fmt/layers/tui/docs） | 通过 |

真实 PostgreSQL 双库、同库异端口双 Mini（`run-734main-r5-20261208-165557`，
binary sha256 `ae1f0778…`，head `1a6d1f6fa`，工作树干净；S1–S3b 与 S5 在 `agent-65-r5` 上执行，
S4 使用独立会话 `agent-65-r5-s5`）：

| 场景 | 结果 |
| --- | --- |
| S1 A 活跃时启动 B | PASS：B rc=1，`DuplicateInstance`，未打开 store；turn/session/items 与模型调用数不变 |
| S2 A 收到 SIGTERM、Host 未退出时启动 B | PASS：B 208ms 内被拒；A 2.7s 完成排空退出；锁先释放、store 后关闭 |
| S3 A 完全退出后启动 B | PASS：B 5.3s 内服务（含 5s 宽限）；旧 turn 字节一致、无模型重放、输入回执不变；B 正常执行新 turn |
| S3b SIGKILL 留下 open turn 后启动 D | PASS：D 7.3s 内启动并结算遗留 turn，无重放，turn id 保留 |
| S4 人为终止锁连接（旧宿主有在飞 turn） | PASS：08:56:39.755 断锁；+708ms 停止受理；旧宿主在 F 服务前退出（rc=1）；旧 turn 终态写于 08:56:40，新宿主首个新 turn 写于 08:56:46（旧写 ≤ 新写）；state DB 全程可访问 |
| S5 启动宽限期内只断专用锁连接 | PASS：G rc=1，`ProcessLock`；未打开任何 store、未结算、DB 行不变；宽限后检查在断锁 4.7s 内终止启动 |

### 14.4 未验证与风险

1. 事务池（PgBouncer `pool_mode=transaction`）部署仍未验证，会破坏会话级锁前提。
2. 被暂停（SIGSTOP、长 GC）超过检查与宽限窗口的旧进程仍可能与新宿主短暂重叠。
3. 真实 Rivet Cluster、Rust Sandbox、官方 SDK、OTLP 接收端、隔离部署与回退演练仍未执行。
4. 发布/部署前置：#734 落地前同一状态库只允许一个 Mini 实例，且旧实例必须完全退出。
5. 本机完整 Rust 工作树存在 49 个未提交的 rustfmt 漂移文件（主基线同样不满足
   `cargo fmt --check`）；它们不属于本次提交，验证二进制与提交内容不受影响。
6. PR CI（1a6d1f6fa）在本节写入时正在运行，以 PR 页面为准。
