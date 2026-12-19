# peri-swarm-mini

Mini 适合**单操作者、单租户、可信调用方**。网关在一个进程内调度会话。持有 API key 的人可以在
`type=none` 会话的工作目录读写文件，还可能通过内置工作区、插件、settings hooks 或 stdio MCP
执行本机命令。每个会话默认有自己的目录，仍共享网关进程的系统权限。只向可信调用方提供
Bearer，保护模型配置和项目文件。多副本演练见 [Cluster Compose](../README.md)。

## 本机启动（bare metal）

详细的启动、停止、恢复与故障排查见 [Mini 本机运行指南](../../docs/reference/swarm-mini.md)。

Linux 可直接使用[原生发行包](../peri-mini-native/README.md)。从源码启动时，准备 mise 和
`~/.peri/settings.json`（参照[模型模板](config/settings.example.json)），在仓库根目录执行以下命令。
mise 安装 PGBoxDB 和 Sandbox。已有 `peri-swarm` 在 PATH 时可跳过构建。默认启用 SRT，
Linux 需要 `bwrap`、`socat`、`bash` 和 `rg`，macOS 使用 `sandbox-exec`。

```bash
mise -E mini install --locked
mise -E mini run cargo build --locked --release -p peri-swarm --no-default-features --bin peri-swarm
mise -E mini run mini preflight
mise -E mini run mini up
```

`up` 在前台运行。Mini 使用 [pgx.dev](https://pgx.dev/) 的 PGX，项目已更名为
[PGBoxDB](https://github.com/pgrundev/pgboxdb)。本机与 Compose 使用相同的 0.2.0 发行包。
启动器依次启动 PGBoxDB、创建两个持久库、启动 Sandbox 和网关，通过健康与依赖检查后才报告就绪。
三个端口分别是回环地址上的 5432、8081、8080。按 Ctrl-C 退出，或在另一个终端运行下列命令。

```bash
mise -E mini run mini status
mise -E mini run mini logs
mise -E mini run mini down
```

状态目录默认是 `PERI_MINI_DATA=$HOME/.local/state/peri-mini`。其中 `env`（0600）保存自动生成的
独立凭据，`machine-id` 持续标识本机，日志分别为 `pgboxdb.log`、`sandbox.log`、`gateway.log`。
`down` 保留数据。**仅在明确要销毁本地状态且已备份后**使用 `mise -E mini run mini reset --yes`。
该命令只删除已停止、带 supervisor 标记的专用目录。首次启动前已存在状态或额外文件的目录
不会自动获得标记，不能用此命令清空。后来在顶层加入额外文件也会阻止重置。

离线使用前完成上面的安装和构建。Mini 的 `preflight` 和 `up` 都只使用已安装的依赖，
`--offline` 保留用于兼容旧命令。设置 `MISE_OFFLINE=1` 可让 mise 离线运行。
模型和外部工具可能仍需联网。详见[离线预置与常见故障](../../docs/reference/swarm-mini.md#离线预置与常见故障)。

### 构建与配置预检

`peri-swarm` 的 feature 决定编入哪些能力：`rivet` 是 Cluster 的 actor 宿主并启用 `artifacts-s3`（S3 兼容对象存储后端），`telemetry` 是 OTLP/HTTP 导出，`full = ["rivet", "telemetry"]` 是默认值。`fs` artifacts 后端始终编译，`s3` 后端与 HTTP 传输依赖只在 `artifacts-s3` 下启用。Mini 只需要网关，因此精简构建固定 `--no-default-features`（不启用 `rivet`/`artifacts-s3`，仅编入 `fs` artifacts 后端；`scripts/mini.py` 启动时也固定 `PERI_SWARM_ARTIFACT_BACKEND=fs`，根目录指向数据目录下的 `artifacts`）；要在 Mini 里启用 OTLP，用 `--no-default-features --features telemetry`，它与完整构建的 `--mini` 走同一个初始化。没有 `telemetry` feature 时，如果设置了任一 `OTEL_EXPORTER_OTLP_*_ENDPOINT`（且 `OTEL_SDK_DISABLED` 不是 `true`），进程会启动失败并只报变量名，不会静默无遥测。

启动前可先用同一份环境跑只读预检。`check-config` 不会启动网关、建库、迁移或建会话；默认只做结构校验，`--probe` 才连接依赖：

```bash
peri-swarm check-config --mini              # 结构校验；不触库
peri-swarm check-config --mini --json       # 保存为 baseline.json
peri-swarm check-config --mini --probe      # 状态库只读 schema + 会话库 SELECT 1 + sandbox /healthz
peri-swarm check-config --mini --json --compare baseline.json
```

`--probe` 的状态库检查要求当前 `swarm_meta` schema，首次部署（空库）会报 `failed`，因此首次启动前用默认预检；数据库初始化完成后可加 `--probe` 复验。报告与错误只含变量名、布尔、枚举与库 `target()`，不含 API key、DSN 密码、沙箱 token 或 settings 密钥。字段与退出码见 [网关说明](../../peri-swarm/README.md#配置预检check-config)。

本机自动生成的沙箱凭据名为 `PERI_SWARM_BUN_TOKEN`。手工启动二进制时使用同一份凭据和两个不同的
数据库，并在启动网关前配置 `PERI_SWARM_MACHINE_ID`、`PERI_SWARM_WORKSPACE_ROOT`、
`PERI_SWARM_API_KEY` 等[部署变量](../../peri-swarm/README.md)。请保护 `pgboxdb/config.json` 和
`pgboxdb url` 的输出，两者均包含数据库密码。

网关 `GET http://127.0.0.1:8080/healthz` 可检查进程。OpenAI Agents 客户端使用网关地址和 `PERI_SWARM_API_KEY`。连接、会话与流式读取的完整流程见 [外部 Agent 接入指南](../../docs/reference/swarm-agent-integration.md)。普通工作区显式裸跑时使用 `peri-sandbox serve --disabled-srt`。

### 模型 profile 与 OpenAI 直通

托管 Agent 只认四个 profile 槽：`fable`、`opus`、`sonnet`、`haiku`（见 [settings.example.json](config/settings.example.json)）。`profiles.custom` 这类未知槽不参与解析，但不再静默：配置加载会 warn 并列出被忽略的键与合法槽；`PERI_SWARM_SETTINGS_PATH` 指向的直通文档也会 warn 后过滤，不会出现在 `/v1/models`。`active_alias` 指向未知槽时，创建会话返回 `502 agent_error`，`details` 带 `reason="unknown_profile_slot"`、`activeAlias` 与 `validSlots`。失败的会话身份留在 `creating`；修正配置后用同一 `logicalId` 重试即可，不会多出会话，也不会重放初始输入。

直通的 `/v1/models` 只列出固定槽中已配置的别名，与托管 Agent 使用同一份解析结果；只配置了未知槽时直通启动失败并指出被忽略的键。默认启动与探活都不发送模型请求，也没有 `/readyz` 之类的预检端点。

### 启动与退出时的 turn 结算

Mini 是单进程部署，状态库里的 `swarm_sessions.state=running` 和 open turn（`queued` /
`in_progress` / `waiting`）在服务开始前只可能属于**上一个**进程。`peri-swarm --mini` 因此：

1. 启动时先扫描这些会话，把 turn 置 `failed`（`{code:"internal_error",
   message:"the host exited before the turn reached a terminal"}`），会话置 `idle`，然后才
   开始监听和接收请求。重启后的首次 `GET /v1/agents/sessions` 不再显示 `in_progress`。
2. 收到 SIGTERM / Ctrl-C 后停止调度器与 ACP host，并**有界等待**在途 turn 自己写终态；
   先重试已保留的待写终态（真实结果优先），仍未结束的按同一 `host_exited` 规则结算，最后才
   关闭两个数据库。**状态库可写时**，干净退出不留下 `running + in_progress`。

等待只有 2 s 上限，结算写库仍受 store 每调用 20 s 预算约束：状态库被阻塞时进程可能明显超过
2 s 才退出（实测约 40 s，且结算本身可能失败，退出后仍显示 `running + in_progress`）。这种
残留由下一次启动的扫描结算兜底；不要因为退出慢就手工改库或删表。

Vault 会话不参与启动扫描，仍由 Vault 的专用 stop/opening fence 与 `vault-drain` 负责。
如果启动日志出现 `cannot settle turns left open by the previous mini host: ...`，进程会退出而
不提供服务：先检查 `PERI_SWARM_STATE_STORE` 连接与 schema，不要手工删表。

排障：

- `sessions.retrieve` 仍显示 `in_progress`：看 `turn.requestId`。非空表示本进程正在执行；
  为空时 `sessions.retrieve` / `turns.list` 会重试终态并结算无主 open turn（#732）。Mini 假定
  独占状态库；不要让两个 Mini 进程共用同一个 `PERI_SWARM_STATE_STORE`。
- `turns.list` 出现 `queued` 行：`202` 已受理但执行尚未开始；宿主已退出时该行会在下次恢复
  时变 `failed`，同键重试不会补执行（收据已 `failed` 时重放继续返回 `503 queue_unavailable`），
  需换新 `Idempotency-Key`。
- `status=failed` 的 `session.error` 现在带最近一次失败 turn 的 message（控制字符替换为空格、
  截断到 512 字符）；完整形状仍看 `turns.retrieve` 的 `error`。
- 终态写库短暂失败时进程不会丢终态：日志有 `swarm_terminal_write_pending`，下一次读取
  （`sessions.retrieve` / `turns.list`）、取消、新输入或优雅退出会重试。

### 接入多机执行池（herdr-compose）

机器登记、SSH、远端 `peri-sandbox serve` 与端口转发交给
[KonghaYao/herdr-compose](https://github.com/KonghaYao/herdr-compose)，不要手写 Herdr 转发。
主控只消费 loopback `NODES_FILE`；Swarm 仍只连主控 `PERI_SWARM_SANDBOX_BASE_URL=http://127.0.0.1:8081`。

步骤、样例 manifest、清单生成与无 Herdr 本地模拟见
[peri-sandbox-herdr](../peri-sandbox-herdr/README.md)。

## Compose 常驻运行

[Compose 配置](docker-compose.yml) 启动两个容器。网关镜像包含 `peri-swarm --mini` 和
经过 SHA-256 校验的 PGBoxDB 0.2.0 完整发行包。首次启动在网关卷中初始化 PGX，使用
`full` 持久化模式，同一实例中的 `peri_session` 和 `peri_swarm_state` 均不设过期时间。
独立的 `peri-sandbox` 容器为
`openai_hosted` 会话管理工作目录，默认不挂载宿主仓库。启动前确认 Docker Compose v2、
OpenSSL 可用，构建时能访问发行包和基础镜像。

以下命令用于全新部署。已有部署请保留现有密钥和配置。先在仓库根目录运行第一段，再编辑
`config/settings.json`，填入实际的 provider 凭据、地址和模型名称，替换全部模板标记。

```bash
cd deploy/peri-swarm-mini
umask 077
(
  set -euC
  api_key="$(openssl rand -hex 32)"
  sandbox_token="$(openssl rand -hex 32)"
  sed -e "s/^PERI_SWARM_API_KEY=$/PERI_SWARM_API_KEY=$api_key/" \
      -e "s/^PERI_SANDBOX_TOKEN=$/PERI_SANDBOX_TOKEN=$sandbox_token/" .env.example > .env
  cat config/settings.example.json > config/settings.json
)
```

两个 Bearer 各自至少 16 个可见 ASCII 字符，不含空白，不能相同。`.env` 用 `PERI_SWARM_API_KEY` 和
`PERI_SANDBOX_TOKEN`。后者由 Compose 映射为两容器内相同的 `PERI_SWARM_BUN_TOKEN`，
只用于内部服务。宿主 shell 同名变量会覆盖 `.env`。不要提交或打印包含这些值的完整 Compose 配置。

`swarm_settings` 文件 secret 在网关容器内挂载到 `/run/secrets/swarm_settings`。
Linux 上 Compose 可能保留宿主文件权限。确认容器用户可读该文件，例如在默认 UID 映射的
Linux 上执行 `setfacl -m u:10001:r config/settings.json`。使用 rootless 或用户命名空间重映射时
按实际映射的 UID 授权。网关在每次启动时更新卷中的 `$HOME/.peri/settings.json`（0600）。

```bash
docker compose config --quiet
docker compose up --build -d --wait --wait-timeout 780
docker compose ps
curl -fsS http://127.0.0.1:8080/healthz
```

网关容器显式设置 `PERI_SWARM_BIND=0.0.0.0:8080` 和 `PERI_SWARM_BIND_ALLOW_NON_LOOPBACK=1`，
宿主只发布 `127.0.0.1:${PERI_SWARM_PORT:-8080}`。数据库仅监听网关容器回环地址，
Sandbox 的 8081 仅供容器内网访问。二者都不发布到宿主。网关先执行 `check-config --mini`，
首次迁移后等待 `/healthz`，再运行 `check-config --mini --probe`，核对状态库 schema v5、
会话库连接和 Sandbox。全部通过后容器才变为健康。后续健康检查持续访问 `/healthz`。
排障可用 `docker compose logs --tail=100 peri-swarm-mini`。不要公开原始日志。
客户端使用网关地址和独立的 API key，示例见[接入指南](../../docs/reference/swarm-agent-integration.md)。

`docker compose down` 停止服务并保留两个数据卷。网关先排空会话再停止 PGBoxDB。
`down -v` 会删除数据库、machine-id、沙箱及工作目录。请勿把旧 Mini 的原生 PostgreSQL 卷
直接挂到 PGBoxDB。先备份旧卷和设置，再用新卷初始化。此流程不自动迁移旧数据。

### 版本与验收

| 路径 | 数据库 | 验证范围 |
| --- | --- | --- |
| Mini 本机运行 | PGX（PGBoxDB 0.2.0） | Linux amd64、arm64 和 macOS arm64。离线启动需要预置完整发行包 |
| Mini Compose | 与本机相同的 PGBoxDB，Debian trixie 运行镜像 | 发布流程在原生 Linux amd64 和 arm64 上分别启动两容器。实际验收以对应镜像的工作流结果为准 |
| Cluster Compose、Swarm 数据库 CI | 官方 `postgres:18-alpine` | [Cluster 升级说明](../README.md)。CI 的数据库契约测试不覆盖整栈 |
| 旧原生端到端记录 | 17.12 | 仅代表旧版本的历史验证 |

PGBoxDB 面向本机开发和测试。正常重启时保留工作区、机器标识和两个数据库。
需要生产数据库保障的服务请使用 [Cluster 与 PostgreSQL 18](../README.md)。

`agent-v*` 发布的二进制压缩包与 GHCR 上的 `peri-swarm-mini`、`peri-sandbox-mini` OCI 镜像
分开构建。要在本机检查原生镜像，在仓库根目录运行以下命令（arm64 主机将末尾参数改为 `arm64`）。
脚本创建独立的临时 Compose 项目和数据卷，验证端口、就绪、鉴权和 `type=none` 会话的创建、
重启后读取，最后清理临时卷。测试不调用上游模型。

```bash
docker compose -f deploy/peri-swarm-mini/docker-compose.yml build
python3 scripts/swarm-mini-image-smoke.py peri-swarm-mini:local peri-sandbox:mini amd64
```

网关镜像包含 Node 和经过摘要校验的 Workflow sidecar。构建时检查入口和运行时，镜像 smoke 还会
向 sidecar 发送 `workflow/start`，确认一个本地脚本运行到 `workflow/done`。通过网关委派
模型任务的完整流程需要单独验收。
本机源码构建要使用 Workflow 时，请准备 Node，用锁定的 Bun 执行
`scripts/build-workflow-sidecar.sh --out-dir target/release`，将校验后的资源放在网关可执行文件旁。

镜像默认使用 `--no-default-features`。如需 OTLP，在仓库根目录构建相同 Mini 模式的遥测版本。

```bash
docker build \
  --build-arg PERI_SWARM_BUILD_FEATURES="--no-default-features --features telemetry" \
  -f deploy/peri-swarm-mini/Dockerfile -t peri-swarm-mini:telemetry .
```

## Vault

Vault 仅在 Linux cgroup v2 本机路径有验证记录。Mini Compose 没有 Vault 配置，不能据此认定
Vault 生产部署已经验收。独立根、私有 Unix socket 与接管要求见
[Rust Vault 运行时](../../docs/design/68-sandbox-vault-runtime.md#linux-本机验证)。
