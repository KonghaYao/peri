# peri-swarm-mini

## 裸机启动

准备 `pgx`、`peri-sandbox` 和 Mini 构建的 `peri-swarm`。从源码构建 Rust 服务时使用 `scripts/cargo-rmcp-patched.sh build --locked --release -p peri-sandbox` 和 `scripts/cargo-rmcp-patched.sh build --locked --release -p peri-swarm --no-default-features`。完整构建也可以用 `peri-swarm --mini` 启动。Mini 跳过 Rivet 环境变量，使用本机调度。默认 SRT 在 Linux 使用宿主的 `bwrap`、`socat`、`bash` 和 `rg`，在 macOS 使用 `sandbox-exec`。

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
