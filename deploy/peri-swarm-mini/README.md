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

网关 `GET http://127.0.0.1:8080/healthz` 可检查进程。OpenAI Agents 客户端使用网关地址和 `PERI_SWARM_API_KEY`。普通工作区显式裸跑时使用 `peri-sandbox serve --disabled-srt`。

### 接入 Herdr 管理的机器

每台执行机在 Herdr 的 tab 中运行 `peri-sandbox serve`，并设置自己的 `PERI_SANDBOX_NODE_ID`、`PERI_SWARM_BUN_TOKEN` 和状态根。由 Herdr 的 SSH 会话把各台机器的 `127.0.0.1:8081` 分别转发到主控回环端口。主控读取这些转发地址和节点凭据的环境变量名。

```yaml
nodes:
  - id: box-a
    endpoint: http://127.0.0.1:18081
    token_env: BOX_A_TOKEN
  - id: box-b
    endpoint: http://127.0.0.1:18082
    token_env: BOX_B_TOKEN
```

主控设置 `PERI_SANDBOX_NODES_FILE` 为此 YAML 的绝对路径，再运行 `peri-sandbox serve`。Swarm 仍连接主控的 8081。主控和执行端使用不同的 Bearer 凭据以及各自的状态根。集群显式裸跑时在主控和每个执行端都使用 `--disabled-srt`。

## Vault

Vault 使用同一份 Rust Sandbox，在启用的 Linux 宿主上以独立根和私有 Unix socket 运行。启动参数和接管要求见 [Rust Vault 运行时](../../docs/design/68-sandbox-vault-runtime.md#裸机启用)。

## 可选容器运行

保留 [Compose 配置](docker-compose.yml) 以便使用容器运行相同的 Rust Mini。网关镜像包含 Mini 与外部 pgx 二进制，不含 node、mise 或 PostgreSQL；首次启动在容器内下载 PostgreSQL 18 与 `pg_search` 到数据卷，需要出网。执行镜像包含 peri-sandbox。运行 Vault 的宿主需要为执行服务委派可写的 cgroup v2。
