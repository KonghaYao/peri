# peri-swarm-mini

Mini 用于单机开发和本地验证。Swarm 在一个进程中调度会话，PostgreSQL 与 Sandbox 独立运行。正式部署使用 [Cluster](../README.md)。现行差异见[托管宿主](../../docs/design/60-swarm-host.md)，共享实现的目标与验收边界见[会话调度](../../docs/design/65-swarm-session-scheduling.md)。

## 裸机启动

准备 `pgx`、`peri-sandbox` 和 Mini 构建的 `peri-swarm`。从源码构建 Rust 服务时使用 `scripts/cargo-rmcp-patched.sh build --locked --release -p peri-sandbox` 和 `scripts/cargo-rmcp-patched.sh build --locked --release -p peri-swarm --no-default-features`。完整构建也可以用 `peri-swarm --mini` 启动。Mini 跳过 Rivet 环境变量，使用本机调度。默认 SRT 在 Linux 使用宿主的 `bwrap`、`socat`、`bash` 和 `rg`，在 macOS 使用 `sandbox-exec`。

`peri-swarm` 的 feature 决定编入哪些能力：`rivet` 是 Cluster 的 actor 宿主，`telemetry` 是 OTLP/HTTP 导出，`full = ["rivet", "telemetry"]` 是默认值。Mini 只需要网关，因此精简构建固定 `--no-default-features`；要在 Mini 里启用 OTLP，用 `--no-default-features --features telemetry`，它与完整构建的 `--mini` 走同一个初始化。没有 `telemetry` feature 时，如果设置了任一 `OTEL_EXPORTER_OTLP_*_ENDPOINT`（且 `OTEL_SDK_DISABLED` 不是 `true`），进程会启动失败并只报变量名，不会静默无遥测。

启动前可先用同一份环境跑只读预检。`check-config` 不会启动网关、建库、迁移或建会话；默认只做结构校验，`--probe` 才连接依赖：

```bash
peri-swarm check-config --mini              # 结构校验；不触库
peri-swarm check-config --mini --json       # 保存为 baseline.json
peri-swarm check-config --mini --probe      # 状态库只读 schema + 会话库 SELECT 1 + sandbox /healthz
peri-swarm check-config --mini --json --compare baseline.json
```

`--probe` 的状态库检查要求当前 `swarm_meta` schema，首次部署（空库）会报 `failed`，因此首次启动前用默认预检；数据库初始化完成后可加 `--probe` 复验。报告与错误只含变量名、布尔、枚举与库 `target()`，不含 API key、DSN 密码、沙箱 token 或 settings 密钥。字段与退出码见 [网关说明](../../peri-swarm/README.md#配置预检check-config)。

`pgx` 是外部工具，PostgreSQL 由 pgx 在首次启动时下载，不随网关发布。本目录的 [mise.toml](mise.toml) 声明上游 pgx 原生发行包，裸机和镜像共用锁文件，先在该目录安装：

```bash
cd deploy/peri-swarm-mini
mise install --locked github:usecontextlayer/pgx
```

pgx 0.3.0 的 PostgreSQL 是 **18**。旧 Mini 镜像的 17.12 数据卷不能直接复用：数据目录版本不匹配会让启动失败，需重建数据卷，或先用旧版本 `pg_dump` 后导入。首次启动需要出网：pgx 先下载自身平台二进制，再通过 GitHub 下载 PostgreSQL 18 安装包并安装/启用 `pg_search`，缓存位于 `$HOME/.theseus/postgresql`。`pgx start` 前台运行时会向 stdout 打印含密码的连接 URL，不要把它写进日志或提交。密码和状态 sidecar 由 pgx 放在数据目录同级：`<data-dir>.pgx-password` 与 `<data-dir>.pgx-state.json`（0600）。

先保存状态目录，运行以下三段命令，每段使用一个终端。终端启动前加载同一份环境配置。模型配置沿用 `~/.peri/settings.json`。以下命令都在 `deploy/peri-swarm-mini` 目录执行，`mise exec` 使用该目录的 `mise.toml`。

```bash
export PERI_MINI_DATA="$HOME/.local/state/peri-mini"
mkdir -p "$PERI_MINI_DATA/workspace"
mise exec -- pgx start --data-dir "$PERI_MINI_DATA/pg" \
  --host 127.0.0.1 --port 5432
```

```bash
export PERI_MINI_DATA="$HOME/.local/state/peri-mini"
export PERI_SWARM_BUN_TOKEN='<生成的沙箱凭据>'
export PERI_SWARM_SANDBOXES_ROOT="$PERI_MINI_DATA/sandboxes"
peri-sandbox serve
```

```bash
export PERI_MINI_DATA="$HOME/.local/state/peri-mini"
PGX_URL="$(mise exec -- pgx url --data-dir "$PERI_MINI_DATA/pg")"
PSQL="$(find "$HOME/.theseus/postgresql" -type f -path '*/bin/psql' | sort | tail -n 1)"
for db in peri_session peri_swarm_state; do
  if [ "$("$PSQL" "$PGX_URL" -tAc "SELECT 1 FROM pg_database WHERE datname = '$db'")" != "1" ]; then
    "$PSQL" "$PGX_URL" -c "CREATE DATABASE \"$db\""
  fi
done
export PERI_SWARM_BUN_TOKEN='<同一个沙箱凭据>'
export PERI_SWARM_API_KEY='<独立生成的网关凭据>'
export PERI_SWARM_MACHINE_ID='<此部署固定的 UUID>'
export PERI_SWARM_WORKSPACE_ROOT="$PERI_MINI_DATA/workspace"
export PERI_SWARM_SANDBOX_BASE_URL=http://127.0.0.1:8081
export PERI_SWARM_SESSION_STORE="${PGX_URL%/postgres}/peri_session"
export PERI_SWARM_STATE_STORE="${PGX_URL%/postgres}/peri_swarm_state"
peri-swarm
```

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

## Vault

Vault 使用同一份 Rust Sandbox，在启用的 Linux 宿主上以独立根和私有 Unix socket 运行。启动参数和接管要求见 [Rust Vault 运行时](../../docs/design/68-sandbox-vault-runtime.md#裸机启用)。

## 可选容器运行

保留 [Compose 配置](docker-compose.yml) 以便使用容器运行相同的 Rust Mini。网关镜像包含 Mini 与外部 pgx 二进制，不含 node、mise 或 PostgreSQL；首次启动在容器内下载 PostgreSQL 18 与 `pg_search` 到数据卷，需要出网。执行镜像包含 peri-sandbox。运行 Vault 的宿主需要为执行服务委派可写的 cgroup v2。

镜像默认用 `--no-default-features` 构建（无 Rivet、无 OTLP）。需要 Mini + OTLP 时改构建参数，产物仍是 Mini：

```bash
docker build \
  --build-arg PERI_SWARM_BUILD_FEATURES="--no-default-features --features telemetry" \
  -f deploy/peri-swarm-mini/Dockerfile -t peri-swarm-mini:telemetry .
```
