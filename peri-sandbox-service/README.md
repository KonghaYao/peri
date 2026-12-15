# peri-sandbox

Rust 二进制 `peri-sandbox` 同时提供本地单实例和 Swarm 托管服务。两种模式共用
Workspace worker、启动器和内嵌 SRT。独立 npm 沙箱包已删除。Node 或 Bun 用户
从 [SDK](../npm-packages/@peri-sdk/README.md) 的 `@peri-code/sdk/sandbox` 入口导入
`createPeriSandboxAdapter()`，并把 Rust 二进制放在 PATH 上或指定 `binaryPath`。

## 在本机启动一个工作区

在仓库根目录构建。Linux 本地默认使用 systemd 用户单元，macOS 使用进程组。
请先检查[平台依赖与资源额度](#6-隔离与-provider)。

```bash
./scripts/cargo-rmcp-patched.sh build --locked -p peri-sandbox
export PATH="${CARGO_TARGET_DIR:-$PWD/target}/debug:$PATH"
peri-sandbox doctor --local
peri-sandbox run --session-key demo
```

`run` 在前台运行。就绪后输出工作区路径、ID、回环 MCP 地址和本次连接的凭据
文件路径。按 Ctrl+C 停止，之后用相同的根和键重新打开。若需要固定设置，可先用
`peri-sandbox init` 创建默认文件。可用 `--settings` 指定文件，用 `--sandboxes-root`
指定独立的本地数据根。需要清除已停止实例的托管数据时，显式执行
`peri-sandbox delete --sandbox-id <id>`，并传入与启动时相同的设置和根目录。

SDK 使用 `run --stdio`，就绪行含私密凭据，不能写入日志。宿主关闭输入管道后，
Rust 停止该实例。实例选项、显式工作区和迁移步骤见[本地实例契约](../docs/design/67-sandbox-instance.md)。
本地模式无需配置 Swarm 的 Bearer。

## 部署 Swarm 托管服务

下文的服务配置、登记库和 API 均针对 `serve`。服务模式使用独立的数据根，通过
Sandbox API v1 管理多个工作区，并可在 Linux 上启用 Vault 私桥。

- **契约**：[Sandbox v1 OpenAPI](../docs/design/peri-sandbox-v1.openapi.yaml)、
  [Swarm 环境与 MCP](../docs/design/63-swarm-environments.md)、
  [Vault 运行时](../docs/design/68-sandbox-vault-runtime.md)。
- **验收**：[Sandbox v1 / Mini](../docs/verification/peri-sandbox-native-v1.md)、
  [Vault](../docs/verification/peri-sandbox-native-vault.md)、
  [P2 原生化记录](../docs/verification/2026-12-02-p2-peri-sandbox-native.md)。
- **部署**：[Mini](../deploy/peri-swarm-mini/README.md)、
  [完整 Compose](../deploy/README.md)、[镜像](../docs/reference/sandbox-image.md)。
- **实现**：[`src/v1/mod.rs`](src/v1/mod.rs)、[`src/lifecycle/`](src/lifecycle/)、
  [`src/files/`](src/files/)、[`src/vault/`](src/vault/)。
- **CI / 发布**：[`.github/workflows/peri-sandbox.yml`](../.github/workflows/peri-sandbox.yml)
  对 `-p peri-sandbox` / `-p peri-sandbox-protocol` 跑测试，并构建多平台
  **二进制**（linux-x86_64、linux-aarch64、macos-aarch64；无 macos-x86）；
  `peri-sandbox-v*` tag 汇总为 GitHub Release，供 **mise** `github:` 后端安装。
- **Mini 镜像**：`agent-v*` tag 由
  [`release-mini-image.yml`](../.github/workflows/release-mini-image.yml) 发布
  `ghcr.io/<owner>/peri-sandbox-mini` manifest list（linux/amd64 + linux/arm64）；
  多架构由 native runner 构建，打 tag 前逐平台运行真实 worker 冒烟。

本文是操作与契约说明；字段、状态码和错误码以源码、OpenAPI 与验收记录为准。

## 安装（mise）

用 [mise](https://mise.jdx.dev/) 从 GitHub Release 安装本二进制（linux-x86_64 / linux-aarch64 / macos-aarch64）。
与 peri agent 共用仓库 `github:KonghaYao/peri`，但必须用 **`[tool_alias]` 独立别名** `peri-sandbox`，
再配 `version_prefix` / `matching`；不要对 agent 与 sandbox 共用同一个 `tools."github:KonghaYao/peri"` 键，
否则会互相覆盖、无法分开 pin（见 [mise github backend](https://mise.jdx.dev/dev-tools/backends/github.html)）。

全局安装（示例固定 [`peri-sandbox-v0.2.1`](https://github.com/KonghaYao/peri/releases/tag/peri-sandbox-v0.2.1)，不是当前主线构建；可用命令以所安装版本为准）。将下面的设置合并到 `~/.config/mise/config.toml`。已有同名表时更新对应键，不要重复追加表头。

```toml
[tool_alias]
peri-sandbox = "github:KonghaYao/peri"

[tools.peri-sandbox]
version = "0.2.1"
version_prefix = "peri-sandbox-v"
matching = "peri-sandbox-"
```

```bash
mise use -g peri-sandbox@0.2.1
mise install
peri-sandbox --help
```

项目内固定版本（可复制 [`mise.example.toml`](mise.example.toml)）：

```toml
[tool_alias]
peri-sandbox = "github:KonghaYao/peri"

[tools.peri-sandbox]
version = "0.2.1"
version_prefix = "peri-sandbox-v"
matching = "peri-sandbox-"
```

```bash
mise install
peri-sandbox --help
```

上面只检查安装。托管服务的 `doctor` 和 `serve` 即使只监听回环地址也要先配置与网关共享的 `PERI_SWARM_BUN_TOKEN`，见[鉴权](#鉴权)。本地单实例使用 `doctor --local`，无需托管服务密钥；若发行版缺少本地子命令，请从源码构建。

Release 资产：`peri-sandbox-linux-x86_64.tar.gz`、`peri-sandbox-linux-aarch64.tar.gz`、
`peri-sandbox-macos-aarch64.tar.gz`（与 `peri-<platform>.tar.gz` 同形）；容器镜像不在该
Release 中，见上文 Mini 镜像发布线。

从源码构建：`./scripts/cargo-rmcp-patched.sh build --locked --release -p peri-sandbox`。

本地 CLI 和 SDK 需要支持 `run --stdio` 的版本。用 `peri-sandbox --help` 确认所装版本列出该命令。若所选发行版尚未包含它，请按本文开头的步骤从源码构建。

## 1. 服务职责

| 单元 | 职责 |
| --- | --- |
| `peri-sandbox-service`（bin `peri-sandbox`） | v1 API、生命周期、MCP 转发、文件桥、worker 拉起、Linux Vault 私桥 |
| worker `mcp-start` | 同一二进制的隐藏入口；固定 argv：`mcp-start peri --capability workspace --stdio --confine-to-workspace --workspace <path>` |
| `peri-sandbox-protocol` | 共享的 Sandbox 身份派生与工作区响应头，以及 Vault 私桥协议 |
| `SandboxClient`（Swarm 内） | native v1 客户端：预留、读取绑定、观察、停止、退役与文件读写；普通 worker 由执行端按需启动 |

每台执行机运行一个服务实例，由它持有 `workspace`、`home`、`policy.json` 与本地 `sandbox.sqlite`。单个服务可以管理多个 worker。每个 worker 通过 stdio 提供 `workspace` 能力。Swarm 持有逻辑环境与会话绑定；Mini 在本机调度，Cluster 使用 Rivet actor。

## 2. 拓扑与职责边界

```mermaid
flowchart TB
  C[客户端] --> G[Swarm 网关]
  G -->|SandboxClient v1| S[peri-sandbox serve]
  S -->|同二进制| W[mcp-start worker]
  W --> F[(workspace)]
  G --- PG[(Swarm PG)]
  S --- DB[(sandbox.sqlite)]
  S -.->|PVF1 / UDS| V[Vault 私桥]
  V -.->|密文归 Swarm| PG
```

| 资源 | 权威位置 |
| --- | --- |
| 逻辑环境、`swarm_bindings`、`last_run_id`、`last_used_at` | Swarm PostgreSQL |
| 已登记的沙箱身份、目录布局、运行状态 | 本服务的 `sandbox.sqlite` 与进程状态 |
| 普通 `sandbox_id` / `workspace` | 调用方提供 ID，执行端分配物理目录并经 `x-peri-sandbox-workspace` 公布 |
| 执行机持久状态 | `<root>/sandbox.sqlite`；主控模式另用 `<root>/controller.sqlite` |
| Vault 密文 | Swarm PostgreSQL；本服务经私有 socket 只接收内存值 |

Swarm 派生的普通身份为 `sandbox_id = "sbx_" + hex`，`hex` 为
`sha256("peri-sandbox-session:" + logicalEnvId)` 的前 32 个小写十六进制字符。
`peri-sandbox-protocol` 提供共享派生和格式校验。已绑定环境的状态读取核对原工作区。

执行机**不连接 PostgreSQL**。服务依赖树里可能存在经 `peri-middlewares` 传递引入的
`sqlx`，但运行时不初始化 PG/数据库连接。

部署约束：每个执行机一个 `peri-sandbox`，单副本；根目录有 `sandbox.lock` 所有者锁。
不要对同一状态根 `--scale`，也不要把同一卷挂给多台宿主。多机扩展走「主控 + 执行端」，
不是共享同一个 SQLite。

## 3. 请求生命周期

| 步骤 | 调用 | 结果 |
| --- | --- | --- |
| 预留 | `PUT /v1/sandboxes/{id}` | 登记/复用身份，创建 `<root>/<id>/workspace`，写 SQLite 与绑定；新登记 `201`，已存在 `200` |
| 启动 | `POST /v1/sandboxes/{id}/start` | `ensure`；已就绪 `200`，并发进行中 `202` + `Location` |
| 就绪 | worker `initialize` + `tools/list` 完成 | `state=ready`，返回固定 `mcp_url` |
| 停止 | `POST .../stop`、idle 回收 | `close(delete_data=false)`；保留 workspace、绑定与 `last_run_id` |
| 退役 | `DELETE /v1/sandboxes/{id}` | 仅停止后可删；清理目录与绑定，`phase=retired`，ID 永不复用 |

- `PUT` 只预留，不启动 worker；同一 ID 复用身份，`profile` 固定为 `default`。
- 显式 `POST .../start` 可预热 worker。同类启动操作进行中时返回 `202` 和 `Location`，调用方可据此查询状态。普通 Swarm 预留只登记，首次 `POST .../mcp` 可直接触发启动；[并发冷请求共用一次启动](tests/mcp_proxy.rs)。
- idle 默认 30 分钟（`PERI_SWARM_IDLE_MS`，`0` 关闭）。回收后线上投影为 `stopped`，
  保留工作区和登记。下一次 MCP 请求或显式 `POST .../start` 可唤醒，不必重新 `PUT`。
- stop 无法证实整组退出时返回 `outcome-unknown`，manager 记录 `stop_incomplete` 并
  阻止自动重启，直到重新预留。
- `DELETE` 已退役的 ID 幂等返回 `204`；对已退役 ID 再 `PUT` 返回 `409 sandbox-id-retired`。

## 4. v1 契约

| 方法与路径 | 语义 |
| --- | --- |
| `GET /healthz` | 免鉴权健康检查，返回 `{"status":"ok"}` |
| `PUT /v1/sandboxes/{id}` | reserve/复用身份；body `{profile:"default",source?}` |
| `GET /v1/sandboxes/{id}` | describe；携带 workspace 头 |
| `POST /v1/sandboxes/{id}/start` | ensure；`200` 已就绪或 `202` pending |
| `POST /v1/sandboxes/{id}/stop` | `close(delete_data=false)`；`204` 或 `202` |
| `DELETE /v1/sandboxes/{id}` | 退役并删除数据/绑定；`204`；ID 不可复用 |
| `GET .../files` | 有界列表；`prefix`、`cursor`、`limit` 1..100（默认 50）、`order=asc\|desc` |
| `GET .../file?path=` | 原始字节下载；`path` 为 workspace 相对路径 |
| `PUT .../file?path=` | `application/octet-stream` 上传；返回 `{path,size_bytes}` |
| `POST .../mcp` | Streamable HTTP MCP 代理；v1 只注册 POST。普通工作区按需启动或复用 worker，就绪后转发 |
| `GET /internal/v1/node` | 执行端身份；仅执行端模式，standalone 返回 404 |

### 状态与投影

| 层 | 取值 |
| --- | --- |
| 内部生命周期 | `reserved`、`starting`、`ready`、`stopped`、`failed` |
| v1 线上 | `stopped`、`starting`、`ready`、`stopping`、`failed` |
| OpenAPI | 同上，**没有 `reserved`** |

线上不会输出 `reserved`：从未启动的沙箱投影为 `stopped` 且 `has_started=false`。
Swarm 在 `native.rs` 中把 `stopped && !has_started` 映射回逻辑上的 reserved。
`stopping` 可能短暂出现；`mcp_url` 仅在 ready 时非空。`has_started` 等价于
`last_run_id.is_some()`。

### workspace 头

`x-peri-sandbox-workspace` 是绝对 workspace 路径的 **base64url-no-pad**。`PUT`、`GET`
与同步 `start` 的资源响应携带。Swarm 校验绝对路径、末段 `workspace`、父目录名等于
`sandbox_id`、且不含 `..`。路径由 Sandbox 生成，Swarm 不自行拼接。

### 鉴权

- 所有 `/v1` 与 `/internal/v1/node` 都要求 `Authorization: Bearer <token>`；
  `/healthz` 除外。
- `serve` 和托管自检 `doctor` 都要求 `PERI_SWARM_BUN_TOKEN`。两者共用启动配置校验，并拒绝
  `PERI_SANDBOX_LEGACY_HTTP=1` 和非空的 `PERI_SANDBOX_SRT_CLI`。
- 默认监听 `127.0.0.1:8081`。非 loopback 必须同时满足
  `PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK=1` 且 token 非空。
- 主控的节点 endpoint 必须是 loopback HTTP；远端由 [KonghaYao/herdr-compose](https://github.com/KonghaYao/herdr-compose) 做 SSH 与端口转发。

### 错误形状

| 面 | Content-Type | 形状 |
| --- | --- | --- |
| 管理面/文件面（含 `/mcp` 的路由前置校验） | `application/problem+json` | `{type,title,status,detail}`，`type=urn:peri:sandbox:problem:<code>` |
| `/mcp` 代理内部的生命周期/上游错误 | `application/json` | `{error:{code,message}}` |
| `/mcp` 代理读体的 413/408/400 | `application/json` | `{error:"<message>"}` |

管理面/文件面**不是**旧 envelope。典型 code：`sandbox-not-found`、`sandbox-id-retired`、
`sandbox-busy`、`sandbox-not-ready`、`outcome-unknown`、`file-too-large`。

## 5. 配置

### 服务端

| 变量 | 默认 | 说明 |
| --- | --- | --- |
| `PERI_SWARM_BUN_BIND` | `127.0.0.1:8081` | 监听地址；非 loopback 需下一项 + 非空 token |
| `PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK` | 关 | `1/true/yes/on` 或 `0/false/no/off`；其他值启动失败 |
| `PERI_SWARM_BUN_TOKEN` | 无 | v1 必需；非空、无空白；只读一次，不进日志 |
| `PERI_SWARM_SANDBOXES_ROOT` | `$HOME/.peri-swarm/sandboxes` | 必须绝对；启动时创建并校验 0700 |
| `PERI_SWARM_IDLE_MS` | `1800000`（30 分钟） | `0` 关闭 idle 回收 |
| `PERI_SANDBOX_PROVIDER` | 见 §6 | `auto`、`systemd`、`process-group`、`macos`、`direct` |
| `PERI_SANDBOX_SETTINGS` | `$HOME/.peri-sandbox/settings.json` | 显式路径缺失即失败；默认路径缺失视为 absent |
| `PERI_SANDBOX_PUBLIC_BASE_URL` | `http://<bind>` | 生成 `mcp_url`；必须是 HTTP(S) origin，无路径/查询/凭据 |
| `PERI_SANDBOX_NODES_FILE` | 无 | 主控模式：节点清单 YAML 绝对路径 |
| `PERI_SANDBOX_NODE_ID` | 无 | 执行端模式：节点名；与上一项互斥 |
| `PERI_SANDBOX_VAULT_ROOT` | 无 | Linux Vault 根；未设置即不启用 Vault |
| `PERI_SANDBOX_VAULT_SOCKET` | `/run/peri-vault/v.sock` | Vault 私有 UDS；需与 Swarm 一致 |
| `PERI_SANDBOX_VAULT_CA_ROOT` | `/run/user/<uid>/peri-vault-ca` | Vault 出站 CA 私有目录 |
| `PERI_SANDBOX_SRT_CLI` | 无 | 历史外部 SRT 入口；`serve` 和 `doctor` 拒绝非空值 |
| `PERI_SANDBOX_LEGACY_HTTP` | 无 | 历史开关；设为 `1` 时 `serve` 和 `doctor` 启动失败 |

`PERI_SWARM_BUN_BIND`、`PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK`、
`PERI_SWARM_BUN_TOKEN` 是保留的历史命名；其中 `PERI_SWARM_BUN_TOKEN` 与 Swarm
共享同一个值。当前由 Rust 服务读取，保留变量名不代表 Bun 后端仍存在。

### 状态根

| 路径 | 用途 |
| --- | --- |
| `<root>/sandbox.sqlite` | 权威登记：沙箱行、绑定、节点身份 |
| `<root>/bindings.json` | 仅 `import-bindings` 读取旧格式；运行期不作权威 |
| `<root>/controller.sqlite` | 主控模式的放置与命令序号 |
| `<root>/<id>/workspace` | 工作区，0700；`PUT` 时创建 |
| `<root>/<id>/home` | `HOME`、`XDG_CONFIG_HOME`、`.git-template`；启动时补齐 |
| `<root>/<id>/policy.json` | SRT `--settings` 输入 |
| `<vault-root>/vault-reservations.json` | Vault 预留日志 |

macOS 的 `macos-process-group` 使用 `/private/tmp/peri-<id 后缀>` 作为 tmp，
其余 provider 使用 `<root>/<id>/home/tmp` 与 `home/tmp/claude`。

### 网关侧

| 变量 | 说明 |
| --- | --- |
| `PERI_SWARM_SANDBOX_BASE_URL` | hosted 环境使用的 native v1 origin，必须是带显式端口的明文 `http` 地址 |
| `PERI_SWARM_SANDBOX_BEARER_ENV` | **Bearer 环境变量名**，不是值；与直接 token 变量互斥 |
| `PERI_SWARM_SANDBOX_ALLOW_NON_LOOPBACK` | 非 loopback 服务地址的显式 opt-in；默认关 |

`PERI_SWARM_BUN_TOKEN` 仍是与本服务共享的直接 token 变量名，也是未命名
`PERI_SWARM_SANDBOX_BEARER_ENV` 时的默认/共享入口。只要设置了 base URL，网关就要求
token；非 loopback 地址还必须显式开启 allow。IP 字面量只接受 loopback、RFC1918、
ULA 或 link-local，拒绝 `0.0.0.0`、`::` 与公网字面量；域名放行，由部署 DNS 指向私网。

互斥与启动失败：`PERI_SANDBOX_NODES_FILE` 与 `PERI_SANDBOX_NODE_ID` 不能同时设置；
Vault 与 `--disabled-srt`、执行端模式互斥；Vault 根不得与普通根或 socket 目录重叠。

## 6. 隔离与 provider

| `PERI_SANDBOX_PROVIDER` | 平台 | 实际 provider | 隔离 |
| --- | --- | --- | --- |
| 未设置 | Linux | `linux-process-group` | SRT + 进程组；无 cgroup 硬额度 |
| 未设置 | macOS | `macos-process-group` | SRT + `sandbox-exec` + 进程组 |
| `auto` | Linux | `systemd-user-unit` | cgroup 额度：`MemoryMax` / `TasksMax` / `CPUQuota` |
| `auto` | macOS | `macos-process-group` | 同未设置 |
| `systemd` | Linux | `systemd-user-unit` | transient user unit |
| `process-group` | Linux | `linux-process-group` | SRT + detached 进程组 |
| `macos` | macOS | `macos-process-group` | 显式值 |
| `direct` | 任意 | 同二进制 `mcp-start` | 无额外隔离；服务模式必须配 `--disabled-srt` |

上表的未设置行适用于 `serve`。本地 `run` 默认使用 `auto`，在 Linux 上选择 systemd。
`process-group`、`systemd`、`macos` 的平台不匹配会启动失败；未知值也是
`invalid_config`。

- `plan_for` 是 program、argv、cwd 与固定环境的唯一来源；`serve` 的选择与 worker
  实际 argv 不可能分叉。
- 默认使用**内嵌 SRT**；外部 `PERI_SANDBOX_SRT_CLI` 被 `serve` 拒绝。SRT 经
  `--settings <policy.json> -- <peri-sandbox> mcp-start peri ...` 进入隔离。
- systemd 固定 `Type=exec`、`KillMode=control-group`、`PrivateTmp=yes` 等属性；
  默认额度 `1G` / `128` / `100%`，可由 settings profile 覆盖。
- 只有 `systemd-user-unit` 有 cgroup 等价硬额度；其他 provider 由 `doctor` 打印差异
  告警，不伪造限制。
- 停止统一走 `ProcessTree`：取消上游客户端 → 整组 `SIGTERM` → 超时整组 `SIGKILL`
  → 退出确认。默认 stop 超时 15s，`SIGKILL` 后确认窗口 5s；无法确认即
  `stop_incomplete`。
- `direct` 继承宿主环境但剔除 `PERI_SWARM_BUN_TOKEN`；SRT 形状清空环境后注入固定
  变量，systemd 内层用 `env -i` 固定。服务凭据不进入沙箱 worker。
- Linux 进程组依赖宿主 `bwrap`、`socat`、`bash`、`rg`；macOS 依赖
  `/usr/bin/sandbox-exec`。缺失时 `start_failed`，不回落到 `direct`。

## 7. 部署

| 形态 | 组成 | 要点 |
| --- | --- | --- |
| Mini Compose | 网关、PGX（PGBoxDB） 与 `peri-sandbox`（`process-group`） | Sandbox 的 8081 仅在容器网络内可见。网关连接 `http://peri-sandbox:8081`。此部署未配置 Vault。 |
| Cluster 单机演练 Compose | 2 个网关副本 + 单副本有状态 `peri-sandbox` + nginx | 网关共享 PG/engine；sandbox 只在内网，不发布宿主端口 |
| herdr-compose 执行池 | compose 管机器/转发；主控 `serve` + 每机执行端 `serve` | 见 [deploy/peri-sandbox-herdr](../deploy/peri-sandbox-herdr/README.md) |

- 镜像目标 `peri-sandbox` 已是 Rust 二进制；`peri-sandbox-vaults` 追加 Vault 根与
  socket 目录。旧版 Compose 注释中的 “Bun 桥” 只是历史字样。
- Mini 本机与 Compose 均使用 [PGX（PGBoxDB 0.2.0）](../docs/reference/swarm-mini.md#数据库选择)。Cluster 使用 PostgreSQL 18。
  Swarm 使用两个独立数据库，Sandbox 执行端使用本地 SQLite。见 [Mini 启动指南](../docs/reference/swarm-mini.md)。
- 容器内 SRT 需要 `seccomp=unconfined` 与 `systempaths=unconfined`（bwrap 的
  namespace/procfs），再加 `no-new-privileges:true`；不需要 privileged。
- 完整 Compose 的 sandbox 是**单副本**：不要 `--scale`，不要多宿主机共享同一卷。
  升级时先停旧进程再起新进程，不能滚动替换。
- **多机：** 用 [KonghaYao/herdr-compose](https://github.com/KonghaYao/herdr-compose) `up`
  起远端 `peri-sandbox` 并把端口转到主控 loopback；**不要**再手写 Herdr SSH 转发。
  然后 `python3 deploy/peri-sandbox-herdr/generate-nodes-file.py …`（或
  `peri-sandbox compose-nodes -f …`）生成只含 loopback 的 `NODES_FILE`。
  清单里的 `token_env` 是**变量名**，不是 token：

```yaml
nodes:
  - id: box-a
    endpoint: http://127.0.0.1:18081
    token_env: BOX_A_TOKEN
```

- 主控设置 `PERI_SANDBOX_NODES_FILE` 后运行 `peri-sandbox serve`；执行端由 compose
  注入 `PERI_SANDBOX_NODE_ID`。Swarm 仍只连主控的 8081
  （`PERI_SWARM_SANDBOX_BASE_URL`）。完整步骤与无 Herdr 本地模拟见
  [deploy/peri-sandbox-herdr](../deploy/peri-sandbox-herdr/README.md)。
- **Sticky fail-close：** 已放置沙箱的执行端在 identify 前不可达时，主控**退役**该
  placement（控制面 `409 sandbox-id-retired`；读路径 `404 sandbox-not-found`；
  `DELETE` 对已退役 id 仍幂等 `204`，**不**证明 worker 侧副本已删），**不**把
  workspace 迁到其他 worker。identify 已通过后控制面/PUT/MCP 连通失败仍为
  `503 outcome-unknown` 且 placement 保持活跃（副作用可能已发生）。客户端应重建
  新 sandbox id，勿期望持续 503。

## 8. 安全边界

- **外层 Bearer 是唯一鉴权**：定长常量时间比较，只接受 `Bearer <token>`；token
  不写日志、不进错误体。非 loopback 必须显式 opt-in 且 token 非空。
- **路径锚定**：v1 文件接口只接受 workspace 相对路径，拒绝绝对路径、`..`、空段与
  保留目录；读写从 root fd 逐级 `openat(O_NOFOLLOW)`，提交前后复核目录链，符号链接
  逃逸返回冲突而不是跟随。
- **worker 环境裁剪**：`direct` 剔除服务 token；SRT 清空并固定环境；systemd 内层
  `env -i`。外层 Bearer 不会交给沙箱内的 Bash。
- **Vault**：需要非 root Linux + 委派 cgroup v2；socket 目录 0700、socket 0600，
  连接校验 peer UID、Bearer 与私有协议版本。私桥只传内存值，密文归 Swarm PG。
- **TLS**：服务提供明文 HTTP。部署网络负责 TLS 终止。

## 9. 测试与验收

在 Linux 或 macOS 上运行 `mise run test:sandbox-sdk`，验证 SDK 与本地 Rust 子进程交接。
该任务默认构建二进制，也接受 `PERI_SANDBOX_TEST_BIN` 指向已有构建。默认直连模式联测只覆盖协议和生命周期。
具备平台依赖时，可执行 `PERI_SANDBOX_TEST_SRT=1 mise run test:sandbox-sdk` 复跑内嵌 SRT 路径。

Rust 命令必须经仓库补丁脚本，直接 `cargo` 可能因 rmcp 补丁解析失败：

```bash
./scripts/cargo-rmcp-patched.sh build --locked -p peri-sandbox
./scripts/cargo-rmcp-patched.sh test -p peri-sandbox
./scripts/cargo-rmcp-patched.sh clippy -p peri-sandbox --all-targets -- -D warnings
```

测试面包括 `tests/standalone_v1.rs`（v1 路由、生命周期与文件）、`tests/mcp_proxy.rs`
（就绪后的 MCP 转发与订阅）、`tests/provider_launcher.rs`（provider 选择到 argv/起停）和
`tests/mcp_start_smoke.rs`（同二进制启动）。`doctor` 打印宿主与配置 JSON。原生 settings
可省略 `periPath` 和 `periSha256`，旧文件若带这些字段仍校验格式。

验收记录见 [Sandbox v1 / Mini](../docs/verification/peri-sandbox-native-v1.md)、
[Rust Vault](../docs/verification/peri-sandbox-native-vault.md) 与
[功能验收映射](../docs/verification/feature-acceptance.md)；每条记录都注明基线与
未覆盖范围。

## 10. 已知限制 / NOT_RUN

- 真实 macOS `sandbox-exec`、Linux `process-group`/systemd 启动与真实 SRT 隔离在
  本地单测中仍为 **NOT_RUN**；现有测试用假 SRT CLI 覆盖 argv 与起停，不依赖 bwrap
  或真实镜像。发布工作流在 native amd64/arm64 runner 上构建真实镜像，并用
  `scripts/sandbox-image-smoke.sh` 执行 process-group worker 冒烟（PUT 201、POST
  start 200、`state=ready`、日志 ready）。
- `doctor` 在非 macOS/Linux 返回 `unsupported_environment`；文件桥在非 Unix 的
  读写返回 500。
- 文件桥没有删除、重命名：只有 list、download、upload。列表预算 5 万条目录项，
  超出 413；v1 上传上限 8 MiB；网关 inline 文件上限 4 MiB。
- 写入的 15s 是进程内 deadline，不会杀死已进入的系统调用；晚到响应可能返回
  内部 `write_outcome_unknown`（v1 为 `503 outcome-unknown`），调用方必须先核对状态再决定重试。
- idle 回收后的 `stopped` 不是退役；[按需启动](src/v1/mod.rs)仍受登记、操作冲突和旧运行退出证明约束。
- v1 的 MCP 路由仅注册 POST。代理读体 413/408 有单元测试，慢客户端经真实 socket 未覆盖。
- macOS tmp 不可信时停止拒绝删除目录，服务返回 `stop_incomplete`，不伪装成功。
- Vault 需要非 root Linux 与委派 cgroup v2。TLS 部署验收见独立环境的记录。

## 11. 权威顺序与相关文档

1. **源码**：路由与投影在 [`src/v1/mod.rs`](src/v1/mod.rs)，provider 选择在
   [`src/lifecycle/provider.rs`](src/lifecycle/provider.rs)，argv/环境在
   [`src/lifecycle/launch.rs`](src/lifecycle/launch.rs)，停止在
   [`src/lifecycle/worker.rs`](src/lifecycle/worker.rs)，身份在
   [`src/bindings.rs`](src/bindings.rs)。
2. **OpenAPI**：[`peri-sandbox-v1.openapi.yaml`](../docs/design/peri-sandbox-v1.openapi.yaml)。
   公开端点的状态枚举没有 `reserved`。
3. **设计**：[Swarm 环境、MCP 与 Vault](../docs/design/63-swarm-environments.md)、
   [Vault 运行时](../docs/design/68-sandbox-vault-runtime.md)。
4. **验收**：[`docs/verification/`](../docs/verification/) 中带基线与证据局限的记录。

还可查阅 [代码索引](../docs/code-index/peri-sandbox.md)、[Compose 部署](../deploy/README.md)
和 [SDK 本地 Sandbox](../docs/design/67-sandbox-instance.md)。
