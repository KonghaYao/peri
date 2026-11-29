# peri-swarm-mini

单机版的 Peri Swarm：**一个容器**跑完网关、PostgreSQL 和 Rivet engine，
不需要单独的 `postgres`、`rivet-engine`、`rivet-init` 或 `nginx`。

## 拓扑

```text
┌──────────────────────── peri-swarm-mini 容器 ────────────────────────┐
│                                                                      │
│  peri-swarm ──spawn──▶ rivet-engine (127.0.0.1:6420)                 │
│      │                                                               │
│      └──▶ pgx / PostgreSQL 17 (127.0.0.1:5432)                       │
│             ├── peri_session                                         │
│             └── peri_swarm_state                                     │
│                                                                      │
│  只把 8080 发布到宿主机 loopback                                      │
└──────────────────────────────────────────────────────────────────────┘
```

所有进程都以 UID 10001 运行；PostgreSQL 只监听容器内 loopback，不接受
容器外连接。

## 快速开始

```bash
cd deploy/peri-swarm-mini
cp .env.example .env
chmod 600 .env                    # 里面有 API key
chmod 700 config                  # 其他本机用户不能进入这个目录
cp config/settings.example.json config/settings.json
# 编辑 .env 的 PERI_SWARM_API_KEY，编辑 config/settings.json 的 provider / model / key
chmod 644 config/settings.json    # 容器以 UID 10001 读取 secret；目录已限制遍历

docker compose up -d --build --wait
curl -fsS http://127.0.0.1:8080/healthz
```

`config/settings.json` 在宿主上是 Compose secret 的 bind-mount 源，Compose 不会
收紧它；用 `config` 目录的 `0700` 权限阻止其他本机用户读取。`/healthz` 不需要
鉴权；其余 `/v1/*` 请求必须带 `Authorization: Bearer <PERI_SWARM_API_KEY>`。
宿主 `8080` 已被占用时，在 `.env` 里改 `PERI_SWARM_PORT`。

首次启动会从网关卷里解出内嵌的 PostgreSQL 安装包，并初始化
`peri_session` / `peri_swarm_state` 两个空库。之后重启直接复用卷里的数据。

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
| `.env` | `PERI_SWARM_API_KEY`、宿主发布端口 |
| `config/settings.json` | 模型 provider 与 profile；entrypoint 复制到 `$HOME/.peri/settings.json` |
| `peri-swarm-mini-data` 卷 | PostgreSQL 数据、密码文件、machine-id、工作区、Rivet 状态 |

服务端需要的环境变量（两个 DSN、Rivet 本地拉起、machine-id）都由
`entrypoint.sh` 根据卷内状态生成，不需要写进 Compose。

hosted（`openai_hosted`）会话不在 mini 范围内：网关只接受 loopback 的 Bun 桥，
而仓库当前的 Linux 沙箱依赖 systemd user manager，普通容器没有。`type=none`
会话直接使用容器内的工作区，不受影响。

## 操作

```bash
docker compose logs -f peri-swarm-mini   # 网关与 PostgreSQL 的合并日志
docker compose restart peri-swarm-mini   # 重启；数据保留
docker compose down                      # 停止；数据保留
docker compose down -v                   # 停止并删除全部数据
```

排查 PostgreSQL：

```bash
docker compose exec peri-swarm-mini pgx --help
docker compose exec peri-swarm-mini sh -lc '
  psql_bin=$(ls -d "$HOME"/.theseus/postgresql/*/bin/psql | head -1)
  "$psql_bin" "postgresql://postgres:$(cat "$HOME/pg.password")@127.0.0.1:5432/peri_session" -c "select 1"'
```

## 边界与限制

- 单副本、单卷，不做高可用；不要 `--scale`。
- 只适合本机/开发环境。没有 TLS，没有 nginx；`8080` 默认只发布到宿主
  `127.0.0.1`。
- 不内置 Bun 沙箱，因此不支持 hosted（`openai_hosted`）会话。网关只接受
  loopback 的 Bun 桥，而当前仓库的 Linux 沙箱需要 systemd user manager；
  等容器友好的 Linux provider 与 non-loopback opt-in 进入 `main` 后，可以再把
  沙箱并入同一个容器。
- 遥测（OpenObserve/OTLP）没有包含；需要时请用 `deploy/` 下的完整 Compose。
- 网关与 PostgreSQL 共享同一个容器，PostgreSQL 重启会随容器一起发生；这不是
  `postgres` 容器的替代品，而是单机试用/开发形态。

## 验收记录

2026-11-29，本地 arm64（macOS + OrbStack），宿主端口用 `8090`（本机 `8080`
被完整 Compose 占用）：

- 首次 `docker compose up -d --wait` 后约 5 秒容器达到 `healthy`，
  `GET /healthz` 返回 `{"status":"ok"}`；
- 日志出现 `pgx: PostgreSQL ready`、`peri-swarm gateway is listening`；
  容器内进程包含 `pgx`、`postgres ... -c fsync=on`、`peri-swarm` 和
  `rivet-engine --config ...`；
- `show fsync` 为 `on`，`pg_database` 中存在 `peri_session` 与
  `peri_swarm_state`；
- 卷内存在 `pg/PG_VERSION`（17）、`pg.password`（`0600`）、`machine-id`
  （`0600`）；
- `POST /v1/agents/sessions`（`environment.type=none`）返回 201；重启后
  `GET /v1/agents/sessions` 仍返回同一会话，machine-id 不变；
- `docker compose stop` 退出码为 0，日志出现 `shutdown signal received` 与
  `pgx: stopping PostgreSQL`；
- 杀掉 postmaster 后 `pgx` 在 5 秒内以退出码 1 报
  `PostgreSQL stopped unexpectedly`，entrypoint 停止整个栈；容器按
  `restart: unless-stopped` 重启（`RestartCount=1`），8 秒后恢复 `healthy`，
  `/healthz` 正常；
- 把卷内 `machine-id` 截断为空文件后重新启动，entrypoint 重新生成合法 id 并
  正常启动。

hosted 沙箱与遥测不在上述验收范围内。
