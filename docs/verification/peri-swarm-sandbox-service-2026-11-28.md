# peri-sandbox 独立服务与 OpenAI `environments` 验收（2026-11-28）

**基线**：`94210cb4967d31edbb7415b8434ee8b88a2f1e18`（main）+ 本工作树未提交改动。
镜像：`peri-sandbox:local`（`d1e1d15d36be`）、`peri-swarm:local`（`f0a6fb55ae44`）。
平台：macOS 26.6.2，OrbStack；沙箱容器内 `uid=10001(perisbx)`；
模型：`deepseek-v4-flash`（OpenAI 兼容 provider）。
**范围**：独立沙箱镜像（跨容器 MCP、持久化、重启）与网关官方
`/v1/agents/environments` 的真实 Compose 链路。未运行真实官方 SDK，未验证 idle
回收与 amd64。

## 实现事实（本批）

- 独立服务镜像：`oven/bun:1.4.5-debian` + Peri 二进制 + SRT/bwrap，单副本、有状态；
  卷挂 `/var/lib/peri-sandbox`；沙箱根 `/var/lib/peri-sandbox/s`（AF_UNIX 108 字节
  限制，长路径实测 111 字节启动失败）。
- Linux 容器内没有 systemd user manager，provider 固定为 `process-group`，
  不实现 cgroup 硬限制。
- 网关新增官方 `environments.create/retrieve/list`，生产适配器是
  `RivetSwarmService`。本轮发现并修复：它的 `create/get/list_environment` 未委派，
  落到 trait 默认的裸 `503 sandbox_bridge_unavailable`；现在与
  `AcpSwarmService` 一样委派 `service::environments`，只多一个部署级 Bun 桥字段。
- `peri-process` 修复：SRT PID 命名空间内 `getpgrp()` 返回 0，旧实现据此
  `setpgid(0, 0)` 让子进程成为组长，`setsid()` 必然 EPERM，沙箱 Bash 无法启动
  任何进程。现在只在 `getpgrp() > 0` 时设置进程组，会话检查跳过 0。

## 独立镜像（跨容器）

容器 `peri-sbx-smoke`（网络 `peri-sbx-smoke-net`，卷 `peri-sbx-smoke-data`），
MCP 客户端在第二个容器里，只走 `http://peri-sandbox:8081`。

| 步骤 | 命令要点 | 结果 |
| --- | --- | --- |
| 启动 | `docker run` + 卷 + `seccomp/systempaths=unconfined` + `no-new-privileges` | healthz `{"status":"ok"}` |
| 预留 | `POST /v1/sandboxes {"logicalEnvId":"env_smoke","lazy":true}` | `state=reserved`，`sbx_5ef731ae…`，workspace `/var/lib/peri-sandbox/s/<id>/workspace` |
| 冷快照 | `initialize` / `tools/list`（`MCP-Protocol-Version: 2026-07-28`） | 冷态回答，返回 Bash/Read/Write/Edit… 工具清单 |
| Bash | `tools/call Bash`：`pwd; id -u; echo PERI_BASH_OK > marker.txt; cat marker.txt` | `pwd` 为 workspace，`id -u` 为 10001，输出 `PERI_BASH_OK` |
| 宿主核对 | 容器内 `cat <root>/<sbx>/workspace/marker.txt` | `PERI_BASH_OK` |
| 重启 | `docker restart` | 状态 `stopped`、`mcpUrl=null`；workspace 文件仍在 |
| 复用 | 同 `logicalEnvId` 再 POST | 同一 `sandboxId`，`reserved`；再次 Bash 成功 |
| 清理 | `DELETE ?deleteData=true` | `deletedData=true`；再 GET 为 `404 sandbox_not_found`；根目录只剩 `bindings.json` |

协议细节（手工客户端容易漏）：`2026-07-28` 要求每个请求 `params._meta` 带
`io.modelcontextprotocol/protocolVersion` 与
`io.modelcontextprotocol/clientCapabilities`，并带 `Mcp-Method`（`tools/call`
还要 `Mcp-Name`）。缺 envelope 返回 `-32602`，缺头返回 `-32020`。

## 网关（真实 Compose 栈）

栈：`postgres` + `rivet-engine` + 2×`peri-swarm` + `nginx` + `peri-sandbox`，
`PERI_SWARM_BUN_BASE_URL=http://peri-sandbox:8081`、非 loopback 双条件满足。

| 步骤 | 结果 |
| --- | --- |
| `POST /v1/agents/environments` `{"environment":{"type":"openai_hosted"}}` | `201`，`EnvironmentInfo` 未包裹，`status=pending` |
| `GET /v1/agents/environments/{id}` / `?limit=5` | `200`；list 为 `{object:"list",data,first_id,last_id,has_more}` |
| 桥观察（容器内 GET `/v1/sandboxes/{id}`） | `state=reserved`，`sandboxId` 与网关绑定一致 |
| 会话 attach | `POST /v1/agents/sessions` 带 `environment.environment_id`，返回同一 `sandboxId` |
| agent turn | 输入要求执行 `echo GATEWAY_MCP_OK > gateway-marker.txt && cat gateway-marker.txt`；2s 内在沙箱 workspace 看到文件 |
| items | `function_call` + `function_call_output`（`output:"GATEWAY_MCP_OK\n"`），最终消息 `DONE`；usage 记录 `deepseek-v4-flash` |
| 删除会话 | `DELETE /v1/agents/sessions/{id}` → `200` |
| 字段契约 | 已知字段有值 → `422 unsupported_environment_field`，`param=environment.<field>`；空 `files/plugins/skills` → `201`；未知字段 → `400 unknown_field`；缺 `type` → `400 invalid_request`；`files` 路由 → `501 unsupported_contract` |

`environments` 没有独立 DELETE（官方面如此）。测试创建的环境由桥
`DELETE ?deleteData=true` 清理，随后删除对应 `swarm_bindings` 行。状态库里保留两条
更早的 `logical-env-state-*` 绑定（postgres 契约测试遗留），它们在 list 中按
`failed` + `sandbox_not_found` 投影，属于预期行为。

## 回归与静态门

| 命令 | 结果 |
| --- | --- |
| `cargo-rmcp-patched.sh test --locked -p peri-swarm --lib` | 502 passed / 21 ignored |
| `cargo-rmcp-patched.sh test --locked -p peri-swarm --test it` | 140 passed / 8 ignored |
| 新增回归 `environment_surface_delegates_instead_of_falling_back_to_the_trait_default` | 1 passed；断言生产适配器委派到 `reason=unconfigured` 的桥前置错误 |
| `cargo-rmcp-patched.sh clippy --locked -p peri-swarm --all-targets -- -D warnings` | 通过 |
| `cargo fmt --check` | 通过 |
| `cargo test -p peri-process` | 14 + 4 passed（1 ignored），Bash 修复所在 crate |
| `PERI_TEST_POSTGRES_URL=…/peri_test … test -p peri-swarm --lib -- --ignored` | 21 passed / 0 failed（真实 Compose PostgreSQL，含新增 `swarm_list_bindings` 的 keyset 契约） |

## 用户路径验收（dogfood）

按 `dogfood-user-persona` 用两个互不复用的全新 user agent，只凭 `docker save` 的
tarball 与 `deploy/peri-sandbox-image.md` 副本从零操作。

- 第一轮（README sha256 `ee0589…`）：6/6 用户步骤完成，无阻塞性产品缺陷；记录 6 条
  文档缺陷（3 高 / 1 中 / 2 低：token 变量未导出、主命令缺端口发布、MCP 示例用容器
  网络名、`lazy` 目录出现时机、缺 `initialize` 示例、响应形状缺失），全部落在同一文档。
- 修复：只改文档，镜像 digest 不变（tarball 仍为 `1e6c32…`）；执行 agent 用唯一后缀
  资源逐条实测，包括 `initialize` 真实响应与 `DELETE`/重启/re-POST 形状。
- 第二轮（README sha256 `75fb16…`）：另一全新 user agent，A1–A8 全部 `PASS`，无
  `FAIL`/`PARTIAL`；清理后主机资源计数回到基线，8081 无监听。
- 协调者补验：不带 `deleteData` 的 DELETE 保留 workspace 与绑定（同 id 复用同一
  `sandboxId`）；非法 `logicalEnvId` → `400 invalid_logical_env_id`；工具进程环境无
  外层 `PERI_SWARM_BUN_TOKEN`；冷态 `GET` → `405 sandbox_cold`。
- 报告：`.peri/plans/dogfood-report-2026-11-28.md`（工作区产物，不进仓库）。

第二轮提出的 4 条观察中，3 条属于核对方法或验收约束（固定资源名、`security-opt` 的
inspect 表示、命名卷无宿主路径），1 条是环境局限（本机已有同 ID 镜像，首次导入未独立
证明）；均不构成用户路径缺陷，未改发布物。

## 未验证

- 真实官方 OpenAI SDK 调用 `environments`（仅 curl 与 SDD 记录的形状）。
- idle 回收（`PERI_SWARM_IDLE_MS`）在真实容器中的时间行为。
- amd64 / 其他容器运行时；镜像未发布 registry。
- 多副本并发创建同一 `logicalEnvId` 的竞争。
- TLS 终止与公开暴露：dogfood 两轮已验证 `-p 127.0.0.1:8081:8081` 的宿主 loopback
  访问，未验证任何公开入口。
- 空白 Docker daemon 上的首次导入：本机已有同 ID 镜像，`docker load` 幂等，无法区分。
- 三项 `--security-opt` 各自是否严格必需：只验证三项齐备时 Bash 可用，未做 A/B。

未验证项不构成验收。
