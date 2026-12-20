# 固定第三方补丁

## 版本约束与锁文件维护

根 workspace 的 `rmcp` 使用精确版本约束，与脚本中的补丁版本保持一致，避免普通依赖更新选择更高版本的未打补丁发布包。

若锁文件已偏离补丁配置，保留 `dev.sh` 的 `--locked`，通过补丁脚本定向修复，而不是直接运行 `cargo update` 或删除锁文件：

```bash
./scripts/cargo-rmcp-patched.sh update --offline -p rmcp --precise 3.16.0
python3 scripts/test-cargo-patches.py
```

只定向修正该包，不升级其他依赖，不修改或删除第三方缓存来掩盖问题。

`--offline` 要求依赖索引已缓存；首次拉取缺失依赖时可省略它。回归测试在仓库目录和外部工作目录分别执行真实的 `metadata --locked --offline`，核对补丁版本、来源、实际解析图及锁文件未变更；运行环境需要 Python 3.9+、Rust 与依赖缓存。

仓库使用 `rmcp 3.16.0`，并通过 [补丁](rmcp-3.16.0-task-subscriptions.patch)补齐 Tasks 扩展的 `taskIds` 订阅和 `notifications/tasks`。补丁不依赖 GitHub fork，也不提交第三方源码。补丁与补丁脚本都按版本固定，升级 rmcp 时必须同时重新生成补丁。

同一补丁还限制 generic service loop 的成功 response payload 日志：`CustomResult` 可能承载凭据，且 response 事件没有 method 关联，故收发 TRACE 仅记录请求 ID 与方向，成功 response payload 的 TRACE 仅记录请求 ID（不记录 `?result`），handler DEBUG 仅记录请求 ID。请求、通知、JSON-RPC 错误与传输错误仍保留完整诊断；业务 `Err` 被成功 `CustomResult` 包装时，由 credentials handler 自己记录类型化错误。此调整不修改 MCP wire、不隐藏错误内容、不绕过 credentials MCP。回归位于 `mcp-packages/credentials` 的模型认证测试，覆盖 DEBUG/TRACE 下合成成功 token 不落日志和错误诊断保留。

request-wise SSE 通道完成后的 replay cache 不再由本补丁维护：rmcp 3.12.0 的上游改动（#1487）在发出最终 response 后标记 `completed_at` 并关闭 sender，缓存按 `completed_cache_ttl`（默认 60s）回收，活动 SSE 流仍随 response 结束；rmcp 3.16.0 按 `Last-Event-ID` 做 exclusive replay（从游标之后的下一个 index 重放），晚到的 resume 只重放已完成的 response，不重复 priming 事件。补丁因此删除了 `src/transport/streamable_http_server/session/local.rs` 段落，只按 3.16.0 源码重新生成其余 hunk。回归用例位于 `mcp-packages/common` 的 `standalone::tests`：`late_resume_from_priming_cursor_replays_only_the_completed_reply`、`resume_during_execution_replays_only_the_reply_without_reexecuting_the_write`，经真实 HTTP 与 SSE 覆盖 standalone transport；上游行为由 rmcp `session/local.rs` 的 `completed_request_wise_channel_retains_cache_for_resume_within_ttl`、`request_wise_resume_replays_only_events_after_last_event_id` 与 `test_streamable_http_priming` 覆盖。

补丁曾为 `matches_response_id`、`set_client_request_metadata`、`is_authorization_required` 加 `cfg_attr(not(feature = "client"), allow(dead_code))`：三者只在 `client` feature 下被调用，而 path 覆盖的依赖不享受 Cargo 对 registry 依赖的 lint cap，未启用该 feature 时会暴露 dead_code 告警。上游 3.6.0 已改用 `#[cfg(feature = "client")]` 门控这三个函数，补丁不再包含该变通。

从新 checkout 构建时，用仓库脚本代替直接调用 Cargo：

```bash
./scripts/cargo-rmcp-patched.sh check --locked --workspace
./scripts/cargo-rmcp-patched.sh test --locked -p peri-mcp-workspace --lib
```

原生发布构建默认使用 Fat LTO、单个 codegen unit、`opt-level = "z"` 和符号裁剪，优先控制分发体积；dev profile 不受影响。构建发布二进制：

```bash
./scripts/cargo-rmcp-patched.sh build --locked -p peri-tui --release --bin peri
```

配置取舍以根 `Cargo.toml` 的 `[profile.release]` 为事实源。不通过改变 panic unwind 语义或平台专用导出白名单缩小产物。

脚本下载 crates.io 的固定发布包，核验 SHA-256，用 `patch`（缺少时以独立临时 Git 仓库执行 `git apply`）应用补丁并反向校验缓存，再以 Cargo `[patch.crates-io]` 配置运行所给命令。生成的源码位于 gitignored 的 `target/peri-rmcp-patches/`，按补丁哈希隔离；第二次运行复用缓存。`Cargo.lock` 记录本地 patched crate，因此直接运行 `cargo --locked` 不会偷偷回退到未打补丁的 registry 版本。CI、pre-release、release、Lefthook 和 `./dev.sh` 的编译命令也使用该脚本；Windows CI 用 Git Bash 运行脚本，脚本将 crate 和 Cargo 配置路径统一转换给原生 `cargo.exe`。脚本保留调用者的工作目录，让 `./dev.sh --cwd=...` 仍以指定目录启动 TUI。Linux 的 cross 构建使用 `./scripts/cargo-rmcp-patched.sh --cross build …`；cross 在构建前会先运行一次不带 `--config` 的 `cargo metadata`，调用方（如 release workflow）须把同一份 `[patch.crates-io]` 配置写入 `$CARGO_HOME/config.toml`，否则这次调用会按 crates.io 版本改写 `Cargo.lock`，令 `--locked` 构建失败。更新补丁后，使用脚本执行 `update -p <crate>` 并提交更新后的 lockfile。

## rs-board 自由长度结果补丁

仓库通过 [rs-board-v0.91.0-free-length-results.patch](rs-board-v0.91.0-free-length-results.patch) 固定 rs-board v0.91.0（rev `bb96867a93293715fd99584f6795bc88e12a8367`）的文本校验边界，不提交第三方源码、不改表结构或 wire 格式：

- `board-tasks`：`Complete` 的结果与 `Fail`/`Block` 的原因在保留空值/NUL 拒绝的前提下允许自由长度；`Cancel` 原因仍限 1000 UTF-16 单位。
- `board-messages`：任务根消息（BoardPlan 任务说明）及其编辑仍限 10k UTF-16 单位；回复、线程证据编辑与员工答疑不再受 10k 限制，空文本与 NUL 仍拒绝。
- 标签、`requestId`、followUps 等业务输入上限不变。

`./scripts/cargo-rmcp-patched.sh` 通过 [prepare-peri-rs-board-patch.sh](../scripts/prepare-peri-rs-board-patch.sh) 拉取该 revision、应用补丁并反向校验，缓存到 gitignored 的 `target/peri-rs-board-patches/`，再用 `[patch."https://github.com/KonghaYao/rs-board"]` 覆盖 `board-core`、`board-access`、`board-tasks`、`board-messages`。`Cargo.lock` 因此记录本地 patched crate；升级 rs-board 时须重新生成补丁并同步锁文件。`scripts/ci-materialize-patches.sh` 只预物化 rmcp，rs-board 补丁由准备脚本在构建时解析缓存或联网获取。两个准备脚本共用 [prepare-patch-cache.py](../scripts/prepare-patch-cache.py)，在构建与发布缓存期间持有操作系统文件锁，进程被终止时由内核释放，不留下阻塞后续构建的陈旧目录锁。

Workspace 的 Bash 任务通过 `tasks/get`、`tasks/cancel` 和 `subscriptions/listen` 发布状态；Peri 以 Tasks-capable MCP client 接收任务回执和完成通知。完整链路由 Workspace 线路测试与 middleware 桥接测试验证。
