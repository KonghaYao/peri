# Swarm MCP `allowed_tools` 强制执行验证记录（2026-11-24）

- 状态：**实现完成（本机 Mini / 进程内 host 验证通过）**；Cluster 形态、真实第三方 MCP server、Windows 未验证，见 §6。
- 日期：2026-11-24（机器时钟）
- 基线：`origin/main` = `a752200a4`（fetch 后）；分支 `fix/swarm-allowed-tools`。
- 设计：[`swarm-allowed-tools-enforcement.md`](../../../peri-worktrees/swarm-audit/.peri/plans/swarm-allowed-tools-enforcement.md)（工作区外文件，仅本记录引用其结论）
- 契约：[调用方声明](../design/63-swarm-environments.md#调用方声明)、[Swarm README 的 P2 MCP 行](../../peri-swarm/README.md)
- 范围：`peri-acp-types`（声明类型与解析）、`peri-acp`（`_meta` 消费）、`peri-swarm`（HTTP 准入 + `_meta` 转发/降级 + e2e）、`peri-middlewares`（桥接过滤 + 调用前复核 + 发现回退 + Host invoke 分类）。

## 1. 行为变化

| 声明 | 入站 | 生效语义 | 存储（`mcp_json`） |
| --- | --- | --- | --- |
| 省略 / `null` | 接受 | 不限制 | `None`（现状不变） |
| `[]` | 接受 | 该 server 全部工具不可达（仍连接、仍 `tools/list`） | 原样 `[]` |
| `["a","b"]` | 接受 | 仅原始名精确命中（区分大小写） | 原样 |
| `{}` / `{"read_only":false}` / `{"tool_names":null}` | 接受 | 无收窄，不产生策略 | 原样 |
| `{"tool_names":[...]}` | 接受 | 同数组 | 原样 |
| `{"read_only":true}` | **422 `unsupported_contract`**（`details.param` 到 `.read_only`，`reason=read_only_unavailable`） | 拒绝 | 不可新增 |
| 未知键 / 非字符串元素 / 空串 / 超长 / 超量 / 非数组对象 | **400 `invalid_input`**（`details.field` 精确到层） | 拒绝 | 不可新增 |
| 重复 `server_label` | **400**（`details.field=…[i].server_label`，`reason=duplicate_server_label`） | 拒绝 | 不可新增 |
| 旧行里的不可解释形状 | —（历史事实） | 转发 `[]` + `warn`（target `mcp.tool_policy`） | 不改写（幂等降级） |

执行点：`build_bridges` 在建 bridge 前按 `(server 名, 原始工具名)` 过滤（同时关闭目录、ToolSearch 索引、Host/App invoke、子 Agent 初始工具面）；`McpToolBridge::invoke_output` 首步同义复核（早于 `call_gate` permit 与 peer 检查）。策略唯一来源是 `pool.configs[*].allowed_tools`，由 ACP `_meta["peri.openai.allowed_tools"]` 填充，`#[serde(skip)]`，`.mcp.json` wire 不提供。

## 2. 本机环境与命令

- macOS（arm64），rustc 随 `rust-toolchain.toml`（1.99.0）；`CARGO_TARGET_DIR=<worktree>/target`、`CARGO_INCREMENTAL=0`、`ulimit -n 10240`。
- 全部 cargo 调用经 `./scripts/cargo-rmcp-patched.sh <subcmd> ... --locked`。

## 3. 单元与集成测试结果

| 命令 | 结果 |
| --- | --- |
| `cargo test -p peri-acp-types --lib -- mcp_tool_policy` | 13 passed |
| `cargo test -p peri-acp-types --lib`（全量） | 885 passed |
| `cargo test -p peri-acp --lib -- session_mcp_setup` | 16 passed |
| `cargo test -p peri-acp --lib`（全量） | 1681 passed / 2 ignored |
| `cargo test -p peri-middlewares --lib -- mcp::tool_bridge` | 37 passed |
| `cargo test -p peri-middlewares --lib -- mcp::discover_tool` | 36 passed |
| `cargo test -p peri-middlewares --lib -- mcp::session_invocation` | 13 passed |
| `cargo test -p peri-middlewares --lib`（全量） | 2193 passed / 2 ignored |
| `cargo test -p peri-swarm --lib`（全量） | 751 passed / 44 ignored |
| `cargo test -p peri-swarm --test it -- mcp_injection` | 10 passed |

覆盖的行为（按设计 §9 矩阵编号）：

- #2 `[]`：建桥 0 个；e2e 中 server 仍 `connected` 且 `toolsCount >= 1`，两个工具 `tools/call` 均为 0。
- #3 对象形状：`{tool_names}` 与数组等价；`{}`/`{read_only:false}` 不产生策略；`{read_only:true}` 422。
- #4 跨 server 同名：只允许 A 时，B 的 `lookup` 既不进目录也不被调用（B 计数 0）。
- #5 延迟发现：目录第二次重建（新工具出现）仍按同一策略过滤；deferred 被排除时 ToolSearch 查不到。
- #6 保存 Agent：既有 `service/session_agent_test` 断言 `McpAgentTool.allowed_tools` → 运行时 `McpToolSpec` 数组；HTTP 层同一 `resolve_tools_value` 校验。
- #9 旧行：可解释 → 原样转发；不可解释 → `[]` + warn，行值不变。
- #10 子 Agent：与父共用 `open_typed_bridges`/同一 pool；本机未新增子 Agent 专项用例（见 §6）。
- #14 `read_only` 注解不产生授权：`{read_only:true}` 一律 422。
- #15 DiscoverMCP 诊断回退：无目录槽时 `list`/`search` 不含被排除名；无策略时输出与今天逐字相同（原用例保持绿）。
- #16 兜底复核：`invoke_output` 在 `call_gate` 已撤销、peer=None 时仍返回 `PolicyDenied`（不是 `Unavailable`/`NotConnected`）。
- #18 重复 label：create 与 update 皆 400 且字段精确；hosted `workspace` 冲突仍 409（既有用例）。

## 4. e2e 证据（Mini / 进程内 host）

`peri-swarm/tests/it/mcp_injection_test.rs` 的本地 Axum MCP fixture 暴露 `lookup` + `secret`，记录每个 `tools/call` 的 `params.name`；model stub 逐步调用 ToolSearch/ToolInvoke。

| 用例 | 关键断言 |
| --- | --- |
| `allowed_tools_admits_only_listed_tools_and_never_calls_the_excluded_one` | `allowed_tools:["lookup"]`；`lookup` 结果回到模型（`called:lookup`）；`secret` 的 `tools/call` 计数 **== 0**；模型结果不含 `called:secret` |
| `empty_allowed_tools_denies_every_tool_but_keeps_the_server_discovered` | `[]`；server 仍 ready、`tools/list` 发生过；`lookup`/`secret` 的 `tools/call` 均 **== 0** |
| `the_same_tool_name_on_another_server_is_not_authorized` | alpha 允许 `lookup`（≥1 次调用）；beta 声明 `[]`，同名 `lookup` 的 `tools/call` **== 0** |
| `a_session_update_rebuilds_the_policy_from_the_new_row` | 建会话 `["lookup"]` → `POST /v1/agents/sessions/{id}` 改为 `["secret"]` → 下一次交互重新握手（第二次 `tools/list`）后 `secret` 可调、`lookup` 计数 **== 0** |

## 5. 构建与静态检查

| 命令 | 结果 |
| --- | --- |
| `cargo build --workspace --locked` | 通过（仅既有 linker 提示） |
| `cargo clippy -p peri-acp-types -p peri-acp -p peri-middlewares -p peri-swarm -p peri-config --all-targets -- -D warnings` | 通过 |
| `cargo fmt --check` | 通过 |
| `./scripts/check-changed.sh` | 通过 |
| `git diff --check` | 通过 |
| `python3 scripts/check-feature-catalog.py` | PASS |

## 6. 未验证项

- **Cluster 形态**：本机无 Rivet engine 与沙箱。结论基于 Mini/Cluster 共用 `AcpSwarmService → AcpChild → spawn_acp_server` 与 `McpToolSpec` wire 未变；未运行 actor hop。
- **真实第三方 MCP server / 真实官方 SDK 客户端**：仅本地 Axum fixture 与 model stub。
- **显式 `session/load` 冷恢复**：e2e 覆盖了 `sessions.update` 触发的 host shutdown + 下一次交互 reattach（走同一 `session/new` 声明解析）；显式 `session/load` 与恢复派生只由共享解析函数的单测覆盖。
- **子 Agent 继承的工具面**：代码同源（同一 `build_bridges`），未新增子 Agent e2e。
- **Windows**：未在 Windows 实机运行。
- **运行中 turn 与更新竞态**：更新后旧 host 的进行中调用按旧声明完成；这是“声明冻结到 host 重建”的既有语义，不是本次放宽。

## 7. 迁移与日志

```sh
# 审计已有声明（响应里 allowed_tools 为 null/省略 = 不限制；数组 = 收窄）
curl -s -H "Authorization: Bearer $TOKEN" "$BASE/v1/agents/sessions/$ID" | jq '.agent.tools[].allowed_tools'

# 观察策略与降级（不含 headers/凭据）
#   declared=deny_all | names=N | unrestricted；excluded / unmatched_declared 有界
journalctl -u peri-swarm | grep 'mcp.tool_policy'
```

- 想保持“全部工具可用” ⇒ 省略 `allowed_tools` 或置 `null`。
- 想限制 ⇒ 非空字符串数组（原始工具名，区分大小写）。
- 曾用 `{"read_only": true}` ⇒ 改为列出只读工具名（该形状现在 422）。
- 旧对象形状（如 `{"mode":"filter"}`）在恢复时会让该 server 工具全部不可达并打 `warn`；用 `POST /v1/agents/sessions/{id}` 重写 `agent.tools` 迁移。
- `mcp/list` 的 `toolsCount` 是 server 侧库存量，不是可执行量；策略证据看模型首轮 `tools[]`、ToolSearch 结果与 Host/App invoke 的 `PolicyDenied`。
- 公开投影 `SessionAgentToolResource.allowed_tools` 仍是历史数组回显（对象 → `null`），**该回显不是执行策略**。
