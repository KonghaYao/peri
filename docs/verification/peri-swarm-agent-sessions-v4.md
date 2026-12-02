# Saved Agent 会话（C1/C2/C3）本机验收记录

- 基线：分支 `feat/swarm-agent-sessions`，C1 `7db67d569`、C2 `2e5089df0`、C3 `b90f3176c`；PR #661。
- 计划：`.peri/plans/swarm-agent-sessions-v4.md` §2–§8（本地规划，未入库）。
- 契约：[Agent 快照绑定到会话](../design/61-swarm-managed-api.md#保存的-agent-如何绑定到会话)、[feature-acceptance](feature-acceptance.md) F-SWARM-032。
- 范围：C1 状态库 v4/快照投影；C2 顶层 `agent_id`、attach、过滤、update 与读路径统一；C3 automation `new_session` 复用同一选择器、移除 delivery 的 Agents 端口与两库用例（本机临时双库实跑通过）。
- 结论：本机契约、真实 PostgreSQL 存储层与交互式双库重开通过；不是部署、SDK、真实 Rivet 或多副本验收。F-SWARM-032 仍为“目标/未验收”。

## 已执行证据

| 检查 | 结果 | 边界 |
| --- | --- | --- |
| C1 CI（run `46801379161`，提交 `7db67d569`） | Classify、Workflow sidecar、Ubuntu、Windows、macOS、E2E replay、CI result、CodeRabbit 全部 pass | C1 提交 |
| C2 CI（run `46812320169`，提交 `2e5089df0`） | 首轮 E2E B10 因代理 `clientError: Request timeout` 抖动失败；`--failed` 重跑后 E2E 与 CI result 全部 pass，三平台构建 pass | 功能观测已记录，`proxy.errors` 为空 |
| C3 CI（run `46817682294`，提交 `b90f3176c`） | 首轮同一 B10 抖动失败；`--failed` 重跑后全部 job pass | 同一 harness socket 抖动 |
| `cargo fmt --all -- --check` | exit 0 | 本机 |
| `cargo clippy --locked -p peri-swarm --all-targets -- -D warnings` | exit 0 | 本机 |
| `cargo test -p peri-swarm --lib` | 725 passed / 44 ignored / 0 failed | 本机；ignored 为 PG/Rivet 等 |
| `cargo test -p peri-swarm --test it -- --test-threads=1` | 275 passed / 9 ignored / 0 failed | 本机 |
| 真实 PostgreSQL `--ignored store::postgres --test-threads=2` | 44 passed / 0 failed / 0 ignored | 临时 role/db（`127.0.0.1:5432`），验后删除；含 v4 空库/迁移、快照冻结、`agent_id` 过滤/游标、EXPLAIN 观察 |
| 无 DSN 显式运行 v4 用例 | 0 passed / 6 failed（预期） | 严格 fixture 明确要求 `PERI_TEST_POSTGRES_URL`，不再 0.01s 假绿 |
| 无 DSN 显式运行 C2 saved-agent 过滤用例 | 0 passed / 2 failed（预期） | 同上 |
| 无 DSN 显式运行 C1 快照冻结用例 | 0 passed / 1 failed（预期） | 本轮将该用例改为严格 fixture |
| C1 评审修正 | 8 条 minor 全部修复 | 见 `deploy/README.md`、`reader_test_a.rs`、`session_agent.rs`、`service/mod.rs`、`swarm_v4_schema.rs`、memory store、replica 测试、schema 测试文档 |
| 文件规模 | 本轮触及文件最大 986 行 | `scripts/check-file-size.sh` 因本机 `rg` mise shim 不可用而 NOT_RUN；用 `find`/`wc -l` 手工核对 |

定向测试覆盖：`http_agents_test` 22、`session_resources_test` 20、`streaming_test` 15、`actor::reader` 79、`store::postgres::sql::tests` 16、`domain::mcp` 4、v4 compact 2、`no_agents` 1；服务/存储新增用例见测试文件本身。

## 关键行为

- 创建：顶层 `agent_id` 与 inline `agent` 合并；绑定 `id`/`name` 来自 `AgentRow`；legacy 顶层字段冲突 422；非法/未知/不可用分别 400/404/503；快照 `agent_id`/`agent_json`/model/instructions/mcp_tools 在首次行固化，读路径不查 registry。
- inline `agent.tools` 覆盖按请求原样写入：`allowed_tools` 数组/过滤对象、`require_approval`、`defer_loading` 保留；公开 11 键投影仍只回显历史数组形式，过滤对象为 `null`，不发布审批/延迟字段。
- attach：同保存 ID 不重读 registry；换绑任一方向 409 `identity_conflict`；显式覆盖差异 409；模型差异 400；`agent_id:"root"` 恒 404，不 attach 已有 root 行。
- 列表：`agent_id` 精确过滤在分页之前；省略=全部、空串=空页、`root`=旧行、未知/删除 ID 不查 registry；NUL 400。
- update：只改本会话 model/tools；instructions 冻结 422；reasoning/service_tier 422；重绑字段 400；PATCH 405。
- 读路径：JSON、list、SSE、actor live、memory fake、replay 共用 `row.agent_resource()`；live 终态帧 `tools` 已修复；读不到行时不伪造 root。
- 本地形状校验（agent/tools/metadata/prompt cache/input/environment）在 `resolve_cwd` 之前，4xx 不创建默认工作目录；registry 404/503 仍可能在 cwd 之后。

## 已知偏差与限制

- 真实 Rivet engine、官方 SDK、外部模型、多副本 claim 竞争、1000 Agent、SIGTERM 排空、Compose 部署、真实 Vault 栈、生产 TLS、DDL 锁时长/WAL 预演均 **NOT_RUN**。
- CI 已覆盖 C1/C2/C3 的 Ubuntu/Windows/macOS 与 E2E；C2、C3 首轮均遇到同一 B10 代理 socket 抖动，`--failed` 重跑后全绿。
- memory mounted 校验拒绝为 `vault_snapshot_unavailable`，PG CHECK 映射为 `vault_storage_unavailable`；两者同为 503，稳定码尚未完全对齐。
- `peri-swarm/src/bootstrap.rs` 1044 行为已登记既存超限，本轮未改。
- C3 双库 host 级用例已在本机以一次性 role + 两个隔离库实跑通过（`1 passed / 0 failed`，1.13s）：HTTP 建 saved 会话、完成一轮、重开状态库、编辑/删除 registry 后 GET/list/恢复仍使用冻结快照。DSN 只经环境变量注入，未打印、未写入本记录；验后 role/库已删除，`peri_c3%` 残留为 0。该用例覆盖交互式 create/reopen/recovery，**不**覆盖 automation 投递 + 双库组合，因此 F-SWARM-032 仍不能标为端到端验收。该用例已改为严格 DSN guard：显式 `--ignored --exact` 运行且未设置 `PERI_SWARM_SESSION_STORE`/`PERI_SWARM_STATE_STORE` 时固定错误信息并以 exit 101 失败，不再以 skip 产生绿色证据。
- 实现过程中曾误覆盖未跟踪的 `in_memory_test_replay_a.rs`，随后按 `HEAD` 拆分前块重建；当前文件前 460 行与 `HEAD:in_memory_test.rs` 第 1022–1478 行加 header 逐字节一致，5 个原测试保留，新增 2 个读失败用例。

## 复现入口

```bash
./scripts/cargo-rmcp-patched.sh fmt --all -- --check
./scripts/cargo-rmcp-patched.sh clippy --locked -p peri-swarm --all-targets -- -D warnings
./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib
./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- --test-threads=1
# 需要隔离 DSN；不要指向共享库
PERI_TEST_POSTGRES_URL=... ./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib -- --ignored store::postgres --test-threads=2
```

真实 PG 证据来自一次性 role/db，命令与凭据未写入本记录；验后已删除。

## C3 增量（automation saved target）

基线：分支 `feat/swarm-agent-sessions`，HEAD `b90f3176c`（C1+C2+C3），已推送；CI run `46817682294` 首轮 E2E B10 抖动，重跑全绿。实现：`scheduler/delivery.rs` 的 `new_session` 对 saved target 只构造
`SavedAgentSelection::automation(id)`（无 overrides），`model/instructions/mcp_tools` 为空，
首次读取、`target.agent` 前缀应用检查与快照固化全部由 create owner 的
`service/session_agent.rs::resolve_create` 完成；inline target 仍是 `root`。
`deliver_invocation`/`deliver_new_session` 不再接收 `&dyn AgentStore`，
`scheduler/mod.rs` 不再为 delivery 打开 `swarm_agents()`。错误分类只把
`target.agent` 前缀的 `unsupported_contract`/`unsupported_tool` 422 改写为
`agent_config_unsupported`（不暂停）；下游 422 保留原码，503 重试，404 `unknown_agent`
不暂停。`delivery_test.rs` 的旧 saved 用例迁到 `delivery_saved_test.rs` 并用真实
`InMemorySwarmService`，稳定码断言保留。

| 检查 | 结果 | 边界 |
| --- | --- | --- |
| `./scripts/cargo-rmcp-patched.sh fmt --all -- --check` | exit 0 | 本机 |
| `./scripts/cargo-rmcp-patched.sh clippy --locked -p peri-swarm --all-targets -- -D warnings` | exit 0 | 本机 |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib` | 725 passed / 44 ignored / 0 failed | 本机；`scheduler::tests::saved` 9 项通过 |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- --test-threads=1` | 275 passed / 9 ignored / 0 failed | 本机；新增 `http_automations_test::saved_agent` 3 项通过 |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it --no-run` | exit 0；`--list` 含 `state_store_agent_sessions_test::saved_agent_session_survives_postgres_reopen_and_uses_snapshotted_acp_config`（ignored） | 只证明两个测试 target 编译 |
| C3 ignored 用例显式无 DSN 运行 | 0 passed / 1 failed，exit 101（预期） | 固定错误信息要求 `PERI_SWARM_SESSION_STORE` 与 `PERI_SWARM_STATE_STORE` 两个隔离库；未连接数据库、未打印 DSN |
| C3 双库 ignored 用例 | **1 passed / 0 failed**（1.13s） | 本机一次性 role + 两个隔离库；DSN 经环境变量注入，未打印/未写入；验后 role/库已删除，残留 0。覆盖交互式 saved 会话重开与冻结，不覆盖 automation + 双库组合 |
| `PATH="/tmp/peri-py:$PATH" python3 scripts/check-feature-catalog.py` | PASS（结构与链接，不是运行时验收） | 本机 |
| `git diff --check` | exit 0 | 本机 |
| 改动 `.rs` 行数 | 全部 ≤1000（最大 `http_automations_test.rs` 986） | `delivery_test.rs` 853、`delivery_saved_test.rs` 589、`state_store_agent_sessions_test.rs` 370、`state_store_support.rs` 526 |

C3 定向覆盖：`scheduler::tests::saved` 验证 saved 选择器原样转发且 Agents 端口 detach 后
仍投递、inline 仍为 `root`、不可应用 agent 稳定码、registry 503 release/retry、同一
invocation 重试复用快照与首条输入收据、下一 invocation 读编辑后定义；分类矩阵覆盖
contract `param`、tool `field`、transport `field`、下游 422、404、503 与
`409 turn_in_progress`（经 `agent_failure` 仍为 `Skipped/pending_delivery`，不暂停）。
`http_automations_test::saved_agent` 用同一 store + 真实 `InMemorySwarmService` 驱动一次
tick，验证 automation 会话与交互式 create 的 11 键 `agent` 投影完全一致、`?agent_id=`
过滤、registry 编辑只影响下一 invocation、不可应用 agent 的 failed/不暂停。

与计划偏差：`tests/it/http_automations_test/saved_agent.rs` 未覆盖“同一 invocation 在编辑后
重试”，因为已完成的 invocation 没有 HTTP 重队列入口，且内存 store 的 agent 故障注入只在
`cfg(test)` 下编译；该行为由 `scheduler/delivery_saved_test.rs` 直接重放同一
`InvocationRow` 覆盖。HTTP 层只覆盖下一次 invocation 读新定义与首投唯一输入。
