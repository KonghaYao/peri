# peri-swarm-mini

## 裸机启动

准备 `pgx`、`peri-sandbox` 和 Mini 构建的 `peri-swarm`。从源码构建 Rust 服务时使用 `scripts/cargo-rmcp-patched.sh build --locked --release -p peri-sandbox` 和 `scripts/cargo-rmcp-patched.sh build --locked --release -p peri-swarm --no-default-features`。完整构建也可以用 `peri-swarm --mini` 启动。默认 SRT 在 Linux 使用宿主的 `bwrap`、`socat` 和 `bash`，在 macOS 使用 `sandbox-exec`。

先保存状态目录，运行以下三段命令，每段使用一个终端。终端启动前加载同一份环境配置。模型配置沿用 `~/.peri/settings.json`。

```bash
export PERI_MINI_DATA="$HOME/.local/state/peri-mini"
mkdir -p "$PERI_MINI_DATA/workspace"
pgx start --data-dir "$PERI_MINI_DATA/pg" \
  --installation-dir "$PERI_MINI_DATA/pg-install" \
  --password-file "$PERI_MINI_DATA/pg.password" \
  --database peri_session --database peri_swarm_state
```

```bash
export PERI_SWARM_BUN_TOKEN='<生成的沙箱凭据>'
export PERI_SWARM_SANDBOXES_ROOT="$PERI_MINI_DATA/sandboxes"
peri-sandbox serve
```

```bash
export PERI_SWARM_BUN_TOKEN='<同一个沙箱凭据>'
export PERI_SWARM_API_KEY='<独立生成的网关凭据>'
export PERI_SWARM_MACHINE_ID='<此部署固定的 UUID>'
export PERI_SWARM_WORKSPACE_ROOT="$PERI_MINI_DATA/workspace"
export PERI_SWARM_SANDBOX_BASE_URL=http://127.0.0.1:8081
PGX_PASSWORD="$(cat "$PERI_MINI_DATA/pg.password")"
export PERI_SWARM_SESSION_STORE="postgresql://postgres:$PGX_PASSWORD@127.0.0.1:5432/peri_session"
export PERI_SWARM_STATE_STORE="postgresql://postgres:$PGX_PASSWORD@127.0.0.1:5432/peri_swarm_state"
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

## 旧版容器部署

单机版的 Peri Swarm：**一个网关容器**跑完网关、PostgreSQL 和 Rivet engine，
再加**一个沙箱容器**承载 hosted 会话。不需要单独的 `postgres`、`rivet-engine`、
`rivet-init` 或 `nginx`。

## 拓扑

```text
宿主 127.0.0.1:8080
        │
┌───────▼──────── peri-swarm-mini 容器 ────────┐      ┌──── peri-sandbox 容器 ────┐
│ peri-swarm ──spawn──▶ rivet-engine :6420     │      │ Bun swarm service :8081   │
│     │                                        │ HTTP │   └─ SRT/bwrap 沙箱       │
│     └──▶ pgx / PostgreSQL 17 :5432           │─────▶│      workspace + home     │
│            ├── peri_session                  │Bearer│                           │
│            └── peri_swarm_state              │      │ 8081 只在 Compose 内网     │
└──────────────────────────────────────────────┘      └───────────────────────────┘
```

所有容器进程都以 UID 10001 运行；PostgreSQL 只监听容器内 loopback，不接受
容器外连接。沙箱服务不发布端口，只通过 Compose 内网和内部 Bearer 被网关访问。

## 快速开始

```bash
cd deploy/peri-swarm-mini
cp .env.example .env
chmod 600 .env                    # 里面有 API key 与沙箱 token
chmod 700 config                  # 其他本机用户不能进入这个目录
cp config/settings.example.json config/settings.json
# 编辑 .env：PERI_SWARM_API_KEY 与 PERI_SANDBOX_TOKEN 都填 openssl rand -hex 32 的输出
# 编辑 config/settings.json 的 provider / model / key
chmod 644 config/settings.json    # 容器以 UID 10001 读取 secret；目录已限制遍历

docker compose up -d --build --wait
curl -fsS http://127.0.0.1:8080/healthz
```

`config/settings.json` 在宿主上是 Compose secret 的 bind-mount 源，Compose 不会
收紧它；用 `config` 目录的 `0700` 权限阻止其他本机用户读取。`/healthz` 不需要
鉴权；其余 `/v1/*` 请求必须带 `Authorization: Bearer <PERI_SWARM_API_KEY>`。
宿主 `8080` 已被占用时，在 `.env` 里改 `PERI_SWARM_PORT`。

`PERI_SANDBOX_TOKEN` 是网关与沙箱服务之间的内部 Bearer，两边必须相同。它不暴露
给客户端，但 8081 只有这一层鉴权，所以不要写进日志，也不要把 8081 发布到宿主。

首次启动会从网关卷里解出内嵌的 PostgreSQL 安装包，并初始化
`peri_session` / `peri_swarm_state` 两个空库；沙箱容器会安装 Bun 依赖并启动
`Bun.serve`。之后重启直接复用两个卷里的数据。

## 为什么是 pgx

上游 [`pgx`](https://github.com/usecontextlayer/pgx) 是一个把 PostgreSQL 安装包
嵌进二进制的 CLI，正好省掉独立的 `postgres` 容器。但它每次启动都会安装
`pg_search` 扩展，而 `pg_search_compiled` 只发布了 Linux/amd64 与 macOS/arm64
构建；在 Apple Silicon 的 Linux 容器里没有可用产物，启动会直接失败。

`pgx/` 是同一思路的最小实现，只做 mini 需要的事：

- 构建时把 PostgreSQL 17.12.0 的安装归档嵌进单个 `pgx` 二进制（无需运行时下载）；
- 启动时解包、`initdb`、启动服务；
- 用 `--database` 幂等地创建两个库；
- 密码文件放在卷里，权限 `0600`，用 `--ready-file` 通知 entrypoint；
- 收到 SIGTERM 时优雅停止 PostgreSQL。

因为没有 `pg_search`，它也不需要任何扩展下载。二进制仍然只有一个。

## 配置

| 位置 | 作用 |
| --- | --- |
| `.env` | `PERI_SWARM_API_KEY`、`PERI_SANDBOX_TOKEN`、宿主发布端口、可选的 `PERI_SANDBOX_IDLE_MS` |
| `config/settings.json` | 模型 provider 与 profile；entrypoint 复制到 `$HOME/.peri/settings.json` |
| `peri-swarm-mini-data` 卷 | PostgreSQL 数据、密码文件、machine-id、工作区、Rivet 状态 |
| `peri-sandbox-data` 卷 | 沙箱的 workspace、HOME 与 `bindings.json` |

服务端需要的环境变量（两个 DSN、Rivet 本地拉起、machine-id）都由
`entrypoint.sh` 根据卷内状态生成，不需要写进 Compose。

hosted（`openai_hosted`）会话由独立的 `peri-sandbox` 容器承载：网关通过 Compose
内网 `http://peri-sandbox:8081` + 内部 Bearer 访问它，`type=none` 会话仍直接使用
网关容器内的工作区。沙箱服务不发布宿主端口，正常请求只来自 Compose 内网的服务名；
Linux 上宿主仍可通过容器 IP 直连 8081，所以这层边界靠内部 Bearer，不是网络隔离。

## 操作

```bash
docker compose logs -f peri-swarm-mini   # 网关与 PostgreSQL 的合并日志
docker compose logs -f peri-sandbox      # 沙箱服务
docker compose restart peri-swarm-mini   # 重启网关；数据保留
docker compose restart peri-sandbox      # 重启沙箱；workspace 与绑定保留
docker compose down                      # 停止；数据保留
docker compose down -v                   # 停止并删除全部数据
```

重启沙箱容器会停止运行中的沙箱；`workspace`、`HOME` 与 `bindings.json` 保留，
但已有 hosted 环境的运行时需要在下次创建/预留时重新拉起。

改 `PERI_SANDBOX_TOKEN` 后要用更新后的配置重建两个容器
（`docker compose up -d --force-recreate peri-sandbox peri-swarm-mini`，卷保留）；
只 `restart` 不会重新读取 `.env`，两个容器会继续使用旧 token。

排查 PostgreSQL：

```bash
docker compose exec peri-swarm-mini pgx --help
docker compose exec peri-swarm-mini sh -lc '
  psql_bin=$(ls -d "$HOME"/.theseus/postgresql/*/bin/psql | head -1)
  "$psql_bin" "postgresql://postgres:$(cat "$HOME/pg.password")@127.0.0.1:5432/peri_session" -c "select 1"'
```

## 边界与限制

- 两个容器、单副本、单卷，不做高可用；不要 `--scale`。
- 只适合本机/开发环境。没有 TLS，没有 nginx；`8080` 默认只发布到宿主
  `127.0.0.1`，`8081` 不发布宿主端口（Linux 上宿主仍可经容器 IP 直连 8081）。
- 沙箱容器需要 `seccomp=unconfined` 与 `systempaths=unconfined` 才能运行
  bwrap/SRT；这两项只放宽沙箱容器，网关容器仍保持 `no-new-privileges`。
- 沙箱与网关各自有卷，不能挂在不同的宿主机上共享；沙箱服务是单副本有状态服务。
- 遥测（OpenObserve/OTLP）没有包含；需要时请用 `deploy/` 下的完整 Compose。
- 网关与 PostgreSQL 共享同一个容器，PostgreSQL 重启会随容器一起发生；这不是
  `postgres` 容器的替代品，而是单机试用/开发形态。

## 验收记录

2026-11-29，本地 arm64（macOS + OrbStack），宿主端口用 `8090`（本机 `8080`
被完整 Compose 占用）：

- `docker compose up -d --wait` 返回时两个容器都已 `healthy`（首次约 12 秒）；
  `GET /healthz` 返回 `{"status":"ok"}`，网关容器内 `pgx`、`postgres`、
  `peri-swarm`、`rivet-engine` 在运行，沙箱容器内 `Bun.serve` 监听 8081；
- `POST /v1/agents/environments`（`{"environment":{"type":"openai_hosted"}}`）
  返回 201、状态 `pending`（lazy 预留）；经 `/sandboxes/<env>/mcp` 发
  `tools/call Bash` 后 workspace 出现写入结果，`GET` 状态变为 `ready`；
- `POST /v1/agents/sessions`（`environment.type=openai_hosted` +
  `environment_id`）返回 201，`sandbox.workspacePath` 指向沙箱容器内的
  `/var/lib/peri-sandbox/s/<sandboxId>/workspace`；
- `docker compose restart` 两个服务：6 秒内恢复 `healthy`；`bindings.json`
  的 SHA-256 前后一致（本次 `cf953aad…`），workspace 里的 `marker.txt` 仍在；
  网关把环境投影为 `suspended`，沙箱容器里只剩 `tini` 与 `bun`，没有
  bwrap/SRT 进程；重新附着会话后为 `pending`，第一个 `tools/call` 拉起同一
  `sandboxId` 并读到 `marker.txt` 内容；
- `docker compose stop` 约 2 秒完成、退出码 0，两个容器 `ExitCode=0`；网关日志出现
  `shutdown signal received`、`remote Peri session store closed`、
  `swarm state store closed` 与 `pgx: stopping PostgreSQL`；沙箱日志出现
  `swarm_server_stopping signal=SIGTERM`；
- `docker compose down -v` 退出码 0，两个命名卷与 Compose 网络都被删除；
- 8081 没有发布宿主端口（`docker port` 为空）；卷内 `bindings.json` 为
  `0600`，workspace 与 HOME 都归 `perisbx`（UID 10001）。

网关容器的 pgx 崩溃恢复（`PostgreSQL stopped unexpectedly` → `RestartCount=1`
→ 8 秒恢复 `healthy`）与空 `machine-id` 重建沿用上一版记录，本次没有重复触发。
