# Swarm token 用量：缺失 vs 显式 0（验收记录 2026-12-07）

- 分支：`fix/swarm-usage-coverage`，基线 `origin/main` @ `a752200a4`
- 设计：[`swarm-usage-missing-vs-zero.md`](../../.peri/plans/swarm-usage-missing-vs-zero.md)（规划者已落盘）
- 范围：v2 `ObserveEvent::LlmCallEnd.usage` 改为 `Option<TokenUsage>`；新增客户端能力
  `peri.usageCoverage` 与「调用收据」`UsageUpdate._meta.tokensReported=false`；
  `peri-swarm` 的 turn/会话/metrics 计量新增 `model_calls`、`coverage`、
  `request_ids`/`request_ids_omitted` 与 `turns_without_model_calls`。无 schema/列变更，
  无新依赖；`swarm_turns.usage_json` 仍是 TEXT，旧行按 serde default 解码。
- 结论：本机门禁全绿；四组输入（两次主调用）按设计目标输出；收据不写 token 数值且不
  影响 TUI/cli_print 显示；旧行聚合显式标记为 `unknown`。真实 provider、真实
  Postgres/Rivet 与双版本互操作未验证（见 §5）。

## 1. 环境

| 项 | 值 |
| --- | --- |
| 主机 | macOS 26.5.1（arm64） |
| 工具链 | rustc 1.99.0（workspace `rust-version = 1.95`） |
| 构建 | `CARGO_TARGET_DIR=<worktree>/target CARGO_INCREMENTAL=0`，`ulimit -n 10240`；cargo 一律经 `./scripts/cargo-rmcp-patched.sh … --locked` |
| 数据库 / 引擎 | 未使用（memory store + 进程内 actor 路径） |
| 模型 | 脚本化 mock（`peri-agent` HTTP fixture、`peri-swarm` 内存投影）；未连接真实 provider |

## 2. 四组输入（两次主调用，domain 层精确断言）

入口：`peri-swarm/src/domain/usage_test.rs`。四个用例逐项断言
`calls`/`model_calls`/`total_tokens`/`coverage`（A 与 B 的差异同时体现在
`calls`、`total_tokens` 是否存在、`coverage` 三处）：

| 组 | 调用 1 | 调用 2 | `calls` | `model_calls` | `total_tokens` | `coverage` | 用例 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| A 缺失/缺失 | 无 usage 收据 | 无 usage 收据 | 缺省 | 2 | 缺省 | `none` | `two_calls_without_usage_report_calls_as_missing_not_zero` |
| B 0/0 | `Some(0,0)` | `Some(0,0)` | 2 | 2 | `0` | `complete` | `two_explicit_zero_reports_stay_complete_with_zero_total` |
| C 缺失/33 | 收据 | 合计 33 | 1 | 2 | `33` | `partial` | `one_missing_and_one_reported_call_is_partial` |
| D 22/33 | 合计 22 | 合计 33 | 2 | 2 | `55` | `complete` | `two_reported_calls_add_up_and_stay_complete` |

补充覆盖：`request_ids` 每 group 长度 2（按观测顺序）、`request_id` 为末次 id；
cache 缺失时键不出现、显式 0 时键存在且为 0；缺失 usage 的调用只增加
`model_calls`/`request_ids`，不增加 `calls`；`33` 次观测后 `request_ids` 保留最近
32 条且 `request_ids_omitted=1`；旧 `usage_json`（无新字段）往返不变、聚合
`coverage=unknown`、`turns_without_model_calls=1`、`model_calls` 仅为已知 turn 的下限；
外部写入的 `coverage` 键被忽略并按计数重算。

## 3. 门禁命令与结果

在本 worktree 工作树上执行（结果取自本次运行）：

| 命令 | 结果 |
| --- | --- |
| `./scripts/cargo-rmcp-patched.sh test -p peri-acp-types --lib --locked` | 874 passed, 0 failed |
| `./scripts/cargo-rmcp-patched.sh test -p peri-agent --lib --locked -- reason observation subagent_event_forwarder budget_recovery` | 98 passed, 0 failed（1523 filtered） |
| `./scripts/cargo-rmcp-patched.sh test -p peri-agent --test responses_terminal_test --locked` | 9 passed, 0 failed |
| `./scripts/cargo-rmcp-patched.sh test -p peri-acp --lib --locked` | 1682 passed, 0 failed, 2 ignored |
| `./scripts/cargo-rmcp-patched.sh test -p peri-controller --lib --locked` | 206 passed, 0 failed |
| `./scripts/cargo-rmcp-patched.sh test -p peri-swarm --lib --locked` | 764 passed, 0 failed, 44 ignored |
| `./scripts/cargo-rmcp-patched.sh test -p peri-swarm --lib --locked -- domain::usage::tests` | 25 passed, 0 failed（四组输入与聚合/旧行） |
| `./scripts/cargo-rmcp-patched.sh test -p peri-swarm --test it --locked -- usage` | 6 passed, 0 failed |
| `./scripts/cargo-rmcp-patched.sh test -p peri-tui --lib --locked -- acp_notifier usage` | 63 passed, 0 failed |
| `./scripts/cargo-rmcp-patched.sh test -p peri-tui --bins --locked -- print_usage` | 4 passed, 0 failed |
| `./scripts/cargo-rmcp-patched.sh build --workspace --locked` | 成功 |
| `./scripts/check-changed.sh` | 成功（反向依赖闭包 `cargo check`） |
| `./scripts/cargo-rmcp-patched.sh clippy -p peri-acp-types -p peri-agent -p peri-acp -p peri-controller -p peri-tui -p peri-swarm --all-targets --locked -- -D warnings` | 通过（仅 workspace manifest 的既有 `unused toml` 警告） |
| `git diff --check` | 无告警 |
| `python3 scripts/check-feature-catalog.py` | PASS（结构与目标；非运行时验收） |

关键行为断言：

- **事件层**：provider `usage=None` 与 `Some(0,0)` 产生不同 `LlmCallEnd`
  （`reason_test.rs::provider_usage_none_and_explicit_zero_emit_different_events`）；
  成功但无 usage 仍带 `request_id`；失败路径 emit `usage=None` 的 `LlmCallEnd`
  并随后 `TurnError`（`test_run_reason_emits_turn_error_interrupted_on_null_llm`）。
- **v2→v1 映射**：`usage` 原样透传 Option，未构造 `Some(0,0)`、无 u64→u32 截断；
  `request_id` 独立保留（`executor_mapping_test.rs` 新增 None 用例）。
- **mapper 门控**：`caps.token_stats=false` 时行为与今天一致（空 updates）；
  `token_stats=true` + `usage_coverage=true` 且 `usage=None` → 收据
  （`used=0`、`size=context_window`，meta 仅 `tokensReported=false`/`model`/`requestId`）；
  `usage_coverage=true` 但 `token_stats=false` 不产生收据；有数值且协商 coverage 时
  `tokensReported=true`；未协商 coverage 的旧 wire 不新增键。
- **投影/持久化**：收据投影为 `call_observed=true`、`tokens=None`、忽略 `used`/`size`
  占位；收据每帧写入 `usage_json`（`model_calls`、`coverage:"none"`，无 token/context
  键），终止写同一累计值，实时 frame 与 `turns.retrieve` 一致；终态后的迟到帧不串轮；
  显式 0 cache 与缺失 cache 在投影和持久层可区分。
- **TUI/cli_print**：`tokensReported=false` 收据不更新 spinner token 数（已置 42 的
  基线保持不变）、不覆盖 cache 样本；cli_print 不输出 0 用量行、`result.usage` 保持 null。
- **workflow**：`usage=None` 时 `usage_reported=false`，`reported_output_tokens()==None`。
- **Langfuse**：v2/v1 转换都原样透传 `usage=None`，bridge 的 Generation 不写
  `usage`/`usageDetails`（即不伪造 0 计费），`request_id` 仍进 metadata。

## 4. 兼容/回滚核对

| 组合 | 结论（代码 + 单测） |
| --- | --- |
| 新 host + 旧 TUI/SDK/cli_print | 旧客户端不声明 `peri.usageCoverage` → 无收据、无 `tokensReported`，wire 不变（mapper 用例固定） |
| 旧 host + 新客户端 | 无收据；有 usage 的样本沿用；cache 缺失保持缺失 |
| 旧 `usage_json` | serde default 解码；新字段 None；聚合 `coverage=unknown`、`turns_without_model_calls` 计数 |
| 旧 reader 读新 `usage_json` | 未知字段被忽略；`turn.usage` 原样透出；聚合忽略新字段（回滚安全） |
| 新 reader 读未来 `coverage` | `coverage` 不参与持久解码，只在 `to_json` 注入 |

## 5. 未验证项（不构成验收）

- **真实 provider**：Anthropic/OpenAI 等实际返回「无 usage」的端到端链路。本机只用
  脚本化 HTTP fixture 覆盖 agent 层与事件形状，未连接真实 provider。
- **真实 Postgres / Rivet**：`usage_json` 仍是 TEXT、SQL 未改，但本机未运行真实数据库；
  「Postgres usage SQL 未对真实数据库运行」的既有缺口继续存在。
- **双版本二进制互操作**：旧发布版 TUI/SDK 与新 host 的实际互操作只以 cap 协商单测
  模拟，未跑双版本进程。
- **官方 SDK 严格解析**：收据-only 的 turn 从 `usage:null` 变为「无 token 键的对象」；
  未用官方 Python/严格生成模型对真实响应做解析验证（发布前 gate）。
- **在途 turn 重建**：每帧已写 `usage_json`，但内存累加器不 rehydrate；actor 中途重建
  后新帧会覆盖已存累计值（既有缺口，本变更不修）。
- **request_ids 压力**：上限固定 32 条，未做大请求体压力测试。
- **v2 stdio 预览路径**：`usage_update._meta` 在该预览路径被剥离（现有行为），收据标记
  在其中不可见；swarm 走 v1 ACP，不受影响。
- **重试计数**：`model_calls` 统计 `LlmCallEnd` 观测，provider 内部重试只发
  `LlmRetrying`，不按 HTTP 尝试计数。
