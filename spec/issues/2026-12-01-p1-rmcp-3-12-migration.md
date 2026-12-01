# P1：升级 rmcp 3.9.0 → 3.12.0 并迁移任务订阅补丁

**状态**：已确认，待修复。
**优先级**：P1。
**类型**：依赖升级 / 补丁迁移。
**创建日期**：2026-12-01。
**来源**：用户要求。
**确认方式**：explorer 只读确认 + 主 agent 复核（基线 `bc2d33cf7`，worktree `fix/rmcp-3-12-patch-migration`）。

## 确认证据

- 根 `Cargo.toml:119-120` 锁定 `rmcp = "=3.9.0"`，注释指向 `patches/rmcp-3.9.0-task-subscriptions.patch`。
- `scripts/cargo-rmcp-patched.sh:6-8` 硬编码 3.9.0 的 patch 路径、crate URL 与 SHA-256；`:25`、`:35`、`:40-55` 使用 `rmcp-3.9.0` 目录与错误文案。
- `scripts/test-cargo-patches.py:48` 断言解析版本为 `3.9.0`，升级后直接失败。
- `Cargo.lock:5522-5525` 解析 `rmcp 3.9.0`，`:5559-5562` 为 `rmcp-macros 3.9.0`；3.12.0 新增 `jiff`、`unicode-general-category`、`unicode-normalization` 等依赖，lock 必须重新生成。
- 3.12.0 源码（`~/.cargo/registry/src/index.crates.io-*/rmcp-3.12.0`）的 `SubscriptionFilter`（`src/model.rs:2288-2301`）仍无 `task_ids`，`src/` 中无 `task_ids` / `notify_task_status`；Peri 的
  `mcp-packages/workspace/src/workspace/workspace_mcp_server.rs:668-676`、
  `peri-middlewares/src/mcp/upstream_proxy.rs:603-608`、
  `peri-middlewares/src/mcp/client/subscription_tasks_test/task_flow.rs:151-153`
  依赖这些扩展。
- 3.12.0 的 `src/transport/streamable_http_server/session/local.rs:432-447` 已实现
  `complete_request_wise_channel`（`completed_at` + 关闭 sender），`:498-511` 实现 TTL 驱逐与 idle deadline，对应上游 PR #1487；现有补丁的 `local.rs` hunk 在 3.12.0 上 `patch --dry-run` FAILED。
- 除 `local.rs` 外，现有补丁各 hunk 在 3.12.0 上只有行号 offset，语义仍需要且可应用。3.12.0 的 `tests/test_subscriptions*.rs` 与 3.9.0 逐字相同，schema 快照仅 `additionalProperties` 差异。

## 根因链

触发：把根 `Cargo.toml` 升级到 3.12.0，但构建脚本仍下载 3.9.0 源码并应用基于 3.9.0 的补丁。
机制：补丁的 `local.rs` hunk 与 3.12.0 上游重构上下文冲突，`scripts/cargo-rmcp-patched.sh` 在下载阶段 `patch --dry-run` 失败；同时 `task_ids` / `notify_task_status` 在 3.12.0 仍缺失，仅改版本会让 Peri 的 Workspace 任务订阅代码编译失败。
用户可见后果：无法构建；即使绕过补丁，任务状态推送不可用，只能退回轮询 `tasks/get`。
（观察：dry-run 与源码符号检查；推断：重新生成补丁后可无损应用。）

## 影响面

- 用户影响：升级后构建失败，或 Workspace 任务状态订阅失效。
- 受影响模块：根 `Cargo.toml` / `Cargo.lock`、`patches/`、`scripts/cargo-rmcp-patched.sh`、`scripts/test-cargo-patches.py`、`patches/README.md`；MCP client/server 任务订阅与 SSE 完成缓存路径。
- 是否可规避：保留 3.9.0；代价是继续缺失 3.12.0 的 SSE 完成缓存、分页上限与安全修复。

## 修复方案

- 范围：
  1. 以 3.12.0 纯净源码重新生成 `patches/rmcp-3.12.0-task-subscriptions.patch`，保留 `taskIds`（`model.rs`、`handler/server.rs`、`service/client.rs`、`service/server.rs`）、成功 response 日志脱敏（`service.rs`）与订阅测试/schema 快照；删除 `local.rs` SSE hunk（上游 #1487 已实现）。
  2. 删除旧 `patches/rmcp-3.9.0-task-subscriptions.patch`。
  3. 更新 `scripts/cargo-rmcp-patched.sh` 的 crate URL、SHA-256、crate 目录与错误文案；更新 `Cargo.toml` 精确版本与注释；重新生成 `Cargo.lock`；更新 `scripts/test-cargo-patches.py` 期望版本；更新 `patches/README.md`。
  4. 运行补丁自检、patched crate 订阅/SSE 测试、Peri 侧任务订阅与 workspace 编译。
- 明确不做：不改 `npm-packages/peri-sandbox` 的 TS SDK 补丁；不新增 Tasks 订阅规范之外的 API；不启用 3.10–3.12 的 `skills-fs` 等未使用功能；不合并 PR。
- 回归测试：
  - patched crate：`test_subscriptions`、`test_subscriptions_model`、`test_message_schema`。
  - 上游 SSE 回归：`test_streamable_http_priming`。
  - Peri：`peri-mcp-common` 的 `standalone::tests`；`peri-middlewares` 的 `mcp::client::subscription_tasks`、`mcp::upstream_proxy`、`mcp::builtin::router`；`peri-mcp-workspace --lib`。
- 已知行为风险（需跑测试确认，暴露回归先报告）：
  - 3.11 默认拒绝未声明 capability 方法（#1446）可能把“只提供 resources/自定义方法”的 server 从连接成功变为连接失败。
  - legacy 对端的非对象 `structuredContent` 会被剥离或改写。
  - `Skill::validate` 收紧名称规则。
  - `list_all_*` 新增 64 页上限与 `ListPaginationExceeded`。

## 验收标准

1. `./scripts/cargo-rmcp-patched.sh check --locked --workspace --all-targets` 通过。
2. `python3 scripts/test-cargo-patches.py` 通过（rmcp 3.12.0、`source = None`、`Cargo.lock` 不变）。
3. 上述 patched crate 与 Peri 回归测试通过；新补丁不含 `local.rs`。
4. 活跃代码与脚本中无 `rmcp-3.9.0` 引用（历史 `spec/issues/` 记录除外）。

## 验证记录

2026-12-01，在 `fix/rmcp-3-12-patch-migration` worktree 执行：

- 新补丁基于 3.12.0 纯净源码生成，9 文件 / 20 hunk；纯净副本上 `patch -p1 --dry-run` 与 `git apply --check` 均通过且无 offset。`grep local.rs` = 0。
- `python3 scripts/test-cargo-patches.py` → OK（1 test；rmcp 3.12.0、`source = None`、`Cargo.lock` 未变更）。主 agent 复核通过。
- `./scripts/cargo-rmcp-patched.sh check --locked --workspace --all-targets` → exit 0。主 agent 复核通过。
- patched crate `test_subscriptions` / `test_subscriptions_model` / `test_message_schema` → 15 / 9 / 3 通过（需 `transport-io`、`client,server,schemars`；在 `/tmp` 副本执行，源码与缓存一致）。
- patched crate `test_streamable_http_priming` → 6 通过，含 `test_resume_after_request_wise_channel_completed`、`test_resume_after_close_sse_stream_replays_completed_response`、`test_completed_cache_ttl_eviction`。
- `peri-middlewares --lib` → 2180 通过，2 ignored（含 `mcp::client::subscription::tasks` 51、`mcp::upstream_proxy` 23、`mcp::builtin::router` 18）。
- `peri-mcp-common --lib` → 41 通过；`standalone::tests` 的晚到 resume 两条用例通过，证明删除 `local.rs` hunk 后 replay 由上游 3.12.0 提供。
- `peri-mcp-workspace --lib` → 508 通过，2 ignored。
- `git diff --check` → 干净。

未覆盖：真实第三方 MCP 对端 E2E；3.11 默认拒绝未声明 capability 方法、legacy 非对象 `structuredContent`、`Skill::validate` 收紧、`list_all_*` 64 页上限等运行时行为仅由现有单测间接覆盖，已在 PR 风险中列出。
