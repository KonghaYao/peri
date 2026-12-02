# Saved Agent 会话（C1/C2）本机验收记录

- 基线：分支 `feat/swarm-agent-sessions`，C1 提交 `7db67d569`，C2 与 CodeRabbit 修正为本记录写入时的工作树变更；PR #661。
- 计划：`.peri/plans/swarm-agent-sessions-v4.md` §2–§8（本地规划，未入库）。
- 契约：[peri-swarm.md](../design/peri-swarm.md)、[feature-acceptance](feature-acceptance.md) F-SWARM-032。
- 范围：C1 状态库 v4/快照投影；C2 顶层 `agent_id`、attach、过滤、update 与读路径统一。automation 接线（C3）不在本记录内。
- 结论：本机契约与真实 PostgreSQL 存储层通过；不是部署、SDK、真实 Rivet 或多副本验收。F-SWARM-032 仍为“目标/未验收”。

## 已执行证据

| 检查 | 结果 | 边界 |
| --- | --- | --- |
| C1 CI（run `46801379161`，提交 `7db67d569`） | Classify、Workflow sidecar、Ubuntu、Windows、macOS、E2E replay、CI result、CodeRabbit 全部 pass | 只覆盖 C1 提交；C2 尚未进入 CI |
| `cargo fmt --all -- --check` | exit 0 | 本机 |
| `cargo clippy --locked -p peri-swarm --all-targets -- -D warnings` | exit 0 | 本机 |
| `cargo test -p peri-swarm --lib` | 717 passed / 44 ignored / 0 failed | 本机；ignored 为 PG/Rivet 等 |
| `cargo test -p peri-swarm --test it -- --test-threads=1` | 272 passed / 8 ignored / 0 failed | 本机 |
| 真实 PostgreSQL `--ignored store::postgres --test-threads=2` | 44 passed / 0 failed / 0 ignored | 临时 role/db（`127.0.0.1:5432`），验后删除；含 v4 空库/迁移、快照冻结、`agent_id` 过滤/游标、EXPLAIN 观察 |
| 无 DSN 显式运行 v4 用例 | 0 passed / 6 failed（预期） | 严格 fixture 明确要求 `PERI_TEST_POSTGRES_URL`，不再 0.01s 假绿 |
| 无 DSN 显式运行 C2 saved-agent 过滤用例 | 0 passed / 2 failed（预期） | 同上 |
| 无 DSN 显式运行 C1 快照冻结用例 | 0 passed / 1 failed（预期） | 本轮将该用例改为严格 fixture |
| C1 评审修正 | 8 条 minor 全部修复 | 见 `deploy/README.md`、`reader_test_a.rs`、`session_agent.rs`、`service/mod.rs`、`swarm_v4_schema.rs`、memory store、replica 测试、schema 测试文档 |
| 文件规模 | 本轮触及文件最大 995 行 | `scripts/check-file-size.sh` 因本机 `rg` mise shim 不可用而 NOT_RUN；用 `find`/`wc -l` 手工核对 |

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
- C1 CI 已覆盖 Windows/macOS；C2 尚未推送，因此 C2 的三平台 CI 未运行。
- memory mounted 校验拒绝为 `vault_snapshot_unavailable`，PG CHECK 映射为 `vault_storage_unavailable`；两者同为 503，稳定码尚未完全对齐。
- `peri-swarm/src/bootstrap.rs` 1044 行为已登记既存超限，本轮未改。
- 规划建议的 C3（automation `new_session` 复用同一选择器）未实现，F-SWARM-032 不能标为端到端验收。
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
