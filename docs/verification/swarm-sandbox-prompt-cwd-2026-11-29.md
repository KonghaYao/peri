# 沙箱会话环境块 `Working directory` 对齐验收

基线 `dd567564b`（分支 `feat/sandbox-confinement-lifecycle`）加本次工作树修改。
环境：macOS 单机 Compose（`deploy/docker-compose.yml`，网关 2 副本，`peri-sandbox`
未改动），peri-chat 运行在 `127.0.0.1:3000`，模型 `deepseek-v4-flash`。

## 问题与修复

hosted 会话的操作 `cwd` 是网关宿主路径
`/var/lib/peri-swarm/workspace/<session-id>`，而 workspace 工具在桥报告的沙箱根
`/var/lib/peri-sandbox/s/<sandbox-id>/workspace` 执行。ACP 原先用会话 `cwd` 渲染
agent 可见的环境块，导致两者不一致。

修复只改环境块的渲染输入：网关在 `workspace` MCP 条目的
`_meta["peri.workspacePath"]` 携带绑定路径，ACP 只接受非空绝对路径并存入
`McpServerConfig.workspace_path`（`#[serde(skip)]`，不进入 `.mcp.json` wire），
冻结渲染用它作为 `PromptEnv` 的 `prompt_cwd`。会话 `cwd`、配置解析、workspace
资源与 MCP 流量不变。缺失或非法 meta 回落会话 `cwd` 且不拒绝会话。

## 构建与部署

```
docker compose -f deploy/docker-compose.yml build peri-swarm
docker compose -f deploy/docker-compose.yml up -d --no-deps peri-swarm
```

镜像 `peri-swarm:local` = `sha256:b8f2fda5f4a112346873bd52afae9206232409d45cadd0d87659fe43c26b3252`
（Rust release 构建 6m19s）。只重建两个网关副本（`peri-swarm-peri-swarm-1/2`），
其余服务容器未变；两个副本启动 13 秒后 `healthy`，`http://127.0.0.1:8080/healthz`
返回 200。

## 实时验收（2026-11-29T12:10Z）

通过 peri-chat `POST /api/conversations`（`{"title":"cwd-fix-verify"}`，未带
sandbox 字段）创建会话 `9fa3b33d-d811-49e1-8267-c8d9eba8f70b`。单轮耗时 3.94s，
`stopReason=end_turn`，1 次 `Bash` 工具调用 `pwd`（`completed`，无工具错误）。

| 观察 | 值 |
|---|---|
| 环境块原文 | `Working directory: /var/lib/peri-sandbox/s/sbx_113ce574b7e0a905755bda28e0def609/workspace` |
| `pwd` stdout | `/var/lib/peri-sandbox/s/sbx_113ce574b7e0a905755bda28e0def609/workspace` |
| 会话 `sandbox.workspacePath` | `/var/lib/peri-sandbox/s/sbx_113ce574b7e0a905755bda28e0def609/workspace` |
| 助手结论 | “相等。`pwd` 输出与 `Working directory:` 后面的路径逐字符一致” |
| 上游会话 `cwd` | `/var/lib/peri-swarm/workspace/9fa3b33d-d811-49e1-8267-c8d9eba8f70b`（未变） |

清理：`DELETE /api/conversations/{id}` → 200 `{"deleted":true}`；随后会话 GET 404
`unknown_agent`、环境 GET 404 `unknown_environment`。上游恢复基线：9 个会话、
1 个 environment（用户会话 `dfc59b1c-b185-4106-a5ff-0c68b10e7016` 的
`env_01a22711-71e6-7aa1-a667-1a725a644327`）；`/api/conversations` 恢复 7 条；
用户会话的 `cwd`、environment、`sandboxId` 与 `workspacePath` 均未变。

## 仓内回归

```
./scripts/cargo-rmcp-patched.sh test -p peri-acp-types
  861 lib + 3 integration passed；7 doc passed（2 ignored）
./scripts/cargo-rmcp-patched.sh test -p peri-acp --lib -- --test-threads=4
  1664 passed / 0 failed / 2 ignored
./scripts/cargo-rmcp-patched.sh test -p peri-swarm
  514 lib passed / 0 failed / 22 ignored；156 integration passed / 8 ignored
./scripts/cargo-rmcp-patched.sh test -p peri-middlewares --lib
  2104 passed / 0 failed / 2 ignored
./scripts/cargo-rmcp-patched.sh clippy -p peri-swarm -p peri-acp -p peri-acp-types --all-targets -- -D warnings
  exit 0
cargo fmt --all -- --check / git diff --check
  exit 0
```

`-p peri-acp --lib` 默认并行度下为 1663 passed / 1 failed：失败项
`host::mcp_v4_wire_fixture::wire_fixture_script_logs_wire_and_answers_tools_call`
（`channel is empty and sending half is closed`），单跑通过，且已在
[既有记录](peri-swarm-requires-action-2026-11-21.md)第 13 条记为负载 flake；
`--test-threads=4` 全量 1664 通过。本次未改动该夹具。

## 边界与残余

- 环境块在创建期冻结；已存在会话（如 `dfc59b1c`）保留旧的冻结环境块，不做回溯
  重写。只有新建会话获得修复；若需旧会话生效必须另做迁移，本次未做。
- 用户会话的桥状态在本轮观测中从 `ready` 变为 `reserved`（桥 `lastUsedAt`
  12:05:38Z，早于网关重建），属沙箱空闲回收；其身份、绑定与 `workspacePath`
  未变，未被本次操作删除或改写。
- 验收为单机、单模型、单 workspace 绑定；未覆盖并发、多副本同 id 竞争或
  `Working directory` 之外的环境段变化。
