# Peri Swarm（单机 Compose）

一个 compose 拉起 Peri Swarm core、OpenObserve 遥测栈和 LLM 网关：

- `postgres`：`peri_session`（Peri 会话库）+ `peri_swarm_state`（Swarm 状态库）
- `rivet-engine`：独立运行的 Rivet 3.x 控制面，filesystem 存储
- `rivet-init`：一次性创建 `peri-swarm` node pool
- `openobserve`：单节点 OpenObserve v1.2.0，接收 OTLP 并提供查询 UI/API
- `openobserve-init`：一次性创建 OTLP 与查询用的两个专用 admin 账号
- `llm-gateway`：Respan LLM 网关，只走 Compose 内网；上游 key 只在这个容器里
- `llm-gateway-config`：一次性把 `upstreams.json` 渲染成网关与 Peri 配置（`--profile tools`）
- `mock-upstream`：自检用的假 OpenAI 上游（`--profile tools`）
- `peri-swarm`：网关二进制（HTTP API + 进程内 ACP Host），默认 2 个副本
- `peri-sandbox`：独立、单副本、有状态的沙箱执行服务（Bun + SRT/bwrap）
- `nginx`：副本组前面的入口，负责 HTTP 转发与 SSE 透传

> 本机已按下面步骤启动并完成检查（2 副本 + nginx + 一次建/删会话）；
> OpenObserve 的健康、账号与写入检查见「检查」。
> `peri-sandbox` 是独立镜像：healthz、预留、真实启动、经 MCP 代理的 Bash/文件工具、
> 容器重启持久化都已验证；本轮还把整个栈拉起来跑通了
> 网关 `environments.create` → 会话 attach → agent 在沙箱内执行 Bash 的完整链路。
> 只运行沙箱服务（不启整个栈）的说明见 [peri-sandbox-image.md](peri-sandbox-image.md)。

## 前置

- Docker + Docker Compose v2
- 磁盘至少 4 GiB 空闲，且保留 10% 以上（Rivet engine 的硬性要求）
- 一个上游模型 provider 的 API key；只用 `mock-upstream` 自检时不需要

## 准备

1. 生成 `.env`：

```bash
cd deploy
cp .env.example .env
openssl rand -hex 24   # POSTGRES_PASSWORD
openssl rand -hex 32   # PERI_SWARM_API_KEY
openssl rand -hex 32   # RIVET_ADMIN_TOKEN
openssl rand -hex 32   # PERI_SANDBOX_TOKEN（peri-swarm 与 peri-sandbox 的内部 Bearer）
printf '%sAa1!' "$(openssl rand -hex 12)"   # OpenObserve root/ingest/dashboard（各跑一次）
```

把值填进 `.env`；`POSTGRES_PASSWORD` 只用 URL 安全字符，因为它会拼进两个 DSN。
OpenObserve 密码要求 8–128 位，且包含大写、小写、数字和特殊字符；root、ingest、
dashboard 各用一个独立值。不要把 `replace-with-*` 占位值直接用于启动：
`OPENOBSERVE_ROOT_EMAIL` 必须换成合法邮箱地址（OpenObserve 把它用作 root 登录名，
保留 `replace-with-root-email` 会导致 `openobserve-init` 失败）；root 密码不满足策略
会导致 OpenObserve 启动失败。生成 ingest 的 Basic auth：

```bash
printf '%s:%s' "$OPENOBSERVE_INGEST_EMAIL" "$OPENOBSERVE_INGEST_PASSWORD" \
  | base64 | tr -d '\n'
```

把结果填到 `OPENOBSERVE_INGEST_AUTH`；ingest 密码变化后必须重新生成。

2. 填写模型网关配置：

模型上游、model 与 profile 别名都写进 `config/llm-gateway/upstreams.json`，它是唯一
事实源；`gateway.toml`（网关配置）和 `config/peri-swarm/settings.json`（peri-swarm 的
模型配置）都由渲染器生成，**不要手改这两个产物**。

```bash
cd config/llm-gateway
cp upstreams.example.json upstreams.json
cp gateway.env.example gateway.env
chmod 600 gateway.env
printf 'sk-gw-%s\n' "$(openssl rand -hex 24)"   # LLM_GATEWAY_CLIENT_KEY
$EDITOR upstreams.json gateway.env
cd ../..

docker compose --profile tools run --rm llm-gateway-config
```

`upstreams.json` 的每个 provider 都必须写 `credentialEnv`，且该键在 `gateway.env` 中
有非空值；键名不一致、缺少 `LLM_GATEWAY_CLIENT_KEY` 或 JSON 不合法时渲染器直接失败，
一个文件都不写。`LLM_GATEWAY_CLIENT_KEY` 会同时渲染进 `settings.json`，peri-swarm 用它
访问网关。渲染成功只打印两个产物路径和各对象数量，不打印凭据值；只校验不写文件用
`docker compose --profile tools run --rm llm-gateway-config --check`，只打印产物用
`--print`（其中 `settings.json` 的 `apiKey` 会脱敏，写文件时才是真实值）。生成的
`gateway.toml` 是 `0644`（网关以非 root uid 读取），`settings.json` 是 `0600`。

只想先跑通链路、暂时没有真实上游 key 时，不必先渲染默认 `upstreams.json`：直接按
「自检」用 `--upstreams` 指向 `upstreams.selfcheck.json`，它的 provider 只引用
`MOCK_UPSTREAM_KEY`（`gateway.env.example` 里已是 `dummy`）。若坚持先渲染默认配置，
`OPENAI_API_KEY` 必须填任意非空占位值（例如 `sk-not-a-real-key`），并且要把
`models[].upstreamModel` 的 `REPLACE-WITH-UPSTREAM-MODEL` 换成任意非空字符串：
渲染器只校验非空和哨兵，不校验真实性，这样能渲染成功，但真实请求仍会失败。渲染器
对空值的 fail-closed 校验不变，不会因为这段说明放宽。

`models[].id` / `models[].upstreamModel` 以及 `providers[].id` / `providers[].endpoint`
里出现 `REPLACE-WITH` 或 `replace-with` 哨兵时，渲染器报出对应 JSON 路径并退出，
不写任何产物——example 里的模型占位值必须替换成真实值。直接对未修改的
`upstreams.example.json` 和刚复制的 `gateway.env` 跑 `--check`，会因两个模型占位值和
为空的 `OPENAI_API_KEY` 一起失败，3 条错误一次列出，这是预期行为。
`upstreams.selfcheck.json` 不含哨兵，自检不受影响。

在未启用用户命名空间重映射的 rootful Linux 上，Compose 将 `settings.json` 作为文件型
secret 绑定挂载进容器，保留宿主文件的属主和权限。`llm-gateway-config` 默认以 root
运行，渲染器会把生成的 `settings.json` 设为 `0600` 并尝试 `chown 10001:10001`
（peri-swarm 的 UID/GID）；chown 失败或容器不是以 root 运行时，需要手工补上。先确认
宿主 UID `10001` 没有分配给无关账号：

```bash
sudo chmod 600 config/peri-swarm/settings.json
sudo chown 10001:10001 config/peri-swarm/settings.json
```

macOS / OrbStack 下不需要上面这两条：宿主侧 `config/peri-swarm/settings.json` 的属主
仍是当前宿主用户（bind mount 的 UID 不映射），entrypoint 复制到容器内
`$HOME/.peri/settings.json` 后仍是 `0600 10001:10001`，服务正常。`sudo chown` 只用于
未启用用户命名空间重映射的 rootful Linux。

手工编辑过 `settings.json` 就要重新渲染，不要绕过渲染器直接改。

3. 启动：

```bash
docker compose up -d --build
```

`openobserve-init` 会在 OpenObserve healthy 后创建两个账号并退出；`docker compose ps -a`
中应为 `Exited (0)`。

若本机 buildkit 拉不到基础镜像或解析不了外网域名，改用文末的 host 网络预构建 + `--no-build`。

## 端口

| 用途 | 端口 | 说明 |
| --- | --- | --- |
| 对外入口 | `${PERI_SWARM_PORT:-8080}` + `${PERI_SWARM_PUBLISH_HOST:-127.0.0.1}` | nginx 发布，正常客户端只用这个 |
| 副本直连 | `${PERI_SWARM_REPLICA_PORT_RANGE:-8100-8199}` | Docker 给每个副本分配一个空闲宿主端口，仅调试用 |
| OpenObserve UI/API | `${OPENOBSERVE_PUBLISH_HOST:-127.0.0.1}:${OPENOBSERVE_PORT:-5080}` | OTLP 接收与查询；只发布 loopback，禁止公开暴露 |
| `peri-sandbox` | `8081`（仅容器网络） | 不发布宿主端口；正常访问只来自 Compose 内网的 `peri-swarm` |
| `llm-gateway` | `8080`（仅容器网络） | 不发布宿主端口，只有 `peri-swarm` 访问 |

副本不发布固定端口，否则 `--scale` 会互相抢端口；范围由 Docker 逐个分配。
`docker compose ps` 的 PORTS 列就是各副本实际拿到的端口。正常流量走 nginx 的
容器网络，不经过这些宿主端口。`peri-sandbox` 的 8081 故意只写在 `expose`，
`ports` 为空：它没有发布宿主端口，但这不是网络隔离——Linux 上宿主仍可以通过容器
IP 直接访问 8081，所以仍然只靠 `PERI_SWARM_BUN_TOKEN` 防护。`llm-gateway` 的
8080 同理只 `expose`；它的唯一前置鉴权是 client key。

## 模型网关（llm-gateway）

```text
外部调用方 → peri-swarm:8080 → http://llm-gateway:8080/v1 → 上游 LLM
```

- 网关只 `expose: 8080`，不写 `ports:`：宿主不发布网关端口，只有 Compose 内网的
  `peri-swarm` 访问它。上游 provider 的 key 只注入网关容器；peri-swarm 的
  `settings.json` 里只有 client key（`apiKey`）和网关内部地址。
- peri-swarm 用一条 `type=openai` 的 provider 指向网关，四个 profile 的 `model`
  就是 route 名，也等于 profile 别名（`fable`/`opus`/`sonnet`/`haiku`）。外部调用方
  只提交 profile 别名，route 名与上游模型不对外。
- 网关不可达时 peri-swarm 的推理请求显式失败，不会退回直连上游；部署里没有旁路。

### 单一事实源与生效

`upstreams.json` 是唯一事实源，渲染器产出两个投影：

| 输入 | 产物 | 读取方 |
| --- | --- | --- |
| `config/llm-gateway/upstreams.json` + `gateway.env` | `config/llm-gateway/gateway.toml` | `llm-gateway` |
| 同上 | `config/peri-swarm/settings.json` | `peri-swarm`（启动时） |

profile 别名 = `[routes.<alias>]` 名 = `settings.json` 里的 `model`，靠命名保持一致，
没有额外映射表。`profiles.<alias>` 还可带可选的 `contextWindow`、`maxTokens`、`effort`；
它们只写进 `settings.json` 的对应 profile（未提供就不输出）。容量仍归 profile 所有，
切换 `profiles.<alias>.targets` 不改变 peri-swarm 侧的容量。

改 `upstreams.json` 或 `gateway.env` 后重新渲染：

```bash
docker compose --profile tools run --rm llm-gateway-config
```

`llm-gateway` 以 `--watch` 每 2 秒轮询配置；渲染器用同目录临时文件 + `os.replace`
原子替换，网关会自动重载。新配置非法时网关拒绝重载并继续服务旧路由（日志 warn），
进程不退出。只改 `profiles` / `targets`（重新渲染生成新的 `routes`）不需要重建
peri-swarm；client key 变了才会改变 `settings.json`，必须重建 peri-swarm 才生效。

### 校验

渲染器先校验 `upstreams.json` 结构与 env 引用；`gateway.toml` 的语法、未知字段和
`env:` 引用再由 Respan 自带的离线检查确认：

```bash
docker compose run --rm --no-deps --entrypoint respan-gateway llm-gateway \
  check -c /etc/llm-gateway/gateway.toml
```

### 自检（不需要真实上游 key）

```bash
# 如果 gateway.env 里还没有自检用的占位 key，先加一行 MOCK_UPSTREAM_KEY=dummy
docker compose --profile tools run --rm llm-gateway-config \
  --upstreams /work/llm-gateway/upstreams.selfcheck.json
docker compose --profile tools up -d mock-upstream llm-gateway
```

这里用 `--upstreams` 指向自检文件，不覆盖 `upstreams.json`，但会覆盖渲染产物
`gateway.toml` / `settings.json`。自检结束后怎么继续取决于是否有真实上游 key，见本节末尾。

用户只编辑 `upstreams.json` 的 `profiles` / `targets`；`gateway.toml` 里的
`[routes.<alias>]` 是渲染器生成的产物，不要手改。

从同一网络发起请求（不发布宿主端口；用渲染器容器的 Python 标准库）：

```bash
docker compose --profile tools run --rm -T --no-deps --entrypoint python3 \
  llm-gateway-config - <<'PY'
import json, pathlib, urllib.request

env = dict(
    line.split("=", 1)
    for line in pathlib.Path("/work/llm-gateway/gateway.env").read_text().splitlines()
    if line and not line.startswith("#")
)
req = urllib.request.Request(
    "http://llm-gateway:8080/v1/chat/completions",
    data=json.dumps(
        {"model": "sonnet", "messages": [{"role": "user", "content": "ping"}]}
    ).encode(),
    headers={
        "Content-Type": "application/json",
        "Authorization": "Bearer " + env["LLM_GATEWAY_CLIENT_KEY"],
    },
)
with urllib.request.urlopen(req) as resp:
    print(json.load(resp)["choices"][0]["message"]["content"])
PY
# mock reply
```

整个栈已启动时，也可以从 peri-swarm 容器验证网关健康：

```bash
docker compose exec --index=1 peri-swarm curl -fsS http://llm-gateway:8080/healthz
```

自检只验证链路与回复。mock turn 仍会持久化 `usage` 对象（实测 `turns=1, calls=1`），
只是 `input_tokens` / `output_tokens` 等计数全为 0；真实计数要等接上真实上游才会出现。

#### 仅 mock 时验证失败语义

要验证「route 的所有 target 都失败返回 502」，不需要真实上游：从
`upstreams.selfcheck.json` 复制一份临时配置，增加一个必然连不上的 provider 和一个
model，只把 `haiku` 的 target 换成它，其余 profile 保持 `mock-model`。先复制文件：

```bash
cd config/llm-gateway
cp upstreams.selfcheck.json upstreams.routecheck.json
cd ../..
```

把 `upstreams.routecheck.json` 的内容改成下面这份（与 selfcheck 的差异只有三处：
`providers` 增加 `dead`，`models` 增加 `dead-model`，`profiles.haiku.targets` 改成
`["dead-model"]`）。它仍只引用 `gateway.env` 里已有的 `MOCK_UPSTREAM_KEY`：

```json
{
  "version": 1,
  "gatewayBaseUrl": "http://llm-gateway:8080/v1",
  "activeAlias": "sonnet",
  "providers": [
    {
      "id": "mock",
      "protocol": "openai-chat",
      "endpoint": "http://mock-upstream:9099/v1",
      "credentialEnv": "MOCK_UPSTREAM_KEY"
    },
    {
      "id": "dead",
      "protocol": "openai-chat",
      "endpoint": "http://127.0.0.1:1/v1",
      "credentialEnv": "MOCK_UPSTREAM_KEY"
    }
  ],
  "models": [
    {
      "id": "mock-model",
      "provider": "mock",
      "upstreamModel": "mock-model"
    },
    {
      "id": "dead-model",
      "provider": "dead",
      "upstreamModel": "dead-model"
    }
  ],
  "profiles": {
    "fable": {
      "targets": ["mock-model"]
    },
    "opus": {
      "targets": ["mock-model"]
    },
    "sonnet": {
      "targets": ["mock-model"]
    },
    "haiku": {
      "targets": ["dead-model"]
    }
  }
}
```

用临时文件渲染（`--watch` 约 2 秒内热重载；`haiku` 会解析到 `dead`，`sonnet` 仍是
`mock-model`）：

```bash
docker compose --profile tools run --rm llm-gateway-config \
  --upstreams /work/llm-gateway/upstreams.routecheck.json
```

从同一网络请求两个 profile，断言 `haiku` 返回 `502`、`sonnet` 仍返回 `200`：

```bash
docker compose --profile tools run --rm -T --no-deps --entrypoint python3 \
  llm-gateway-config - <<'PY'
import json, pathlib, urllib.error, urllib.request

env = dict(
    line.split("=", 1)
    for line in pathlib.Path("/work/llm-gateway/gateway.env").read_text().splitlines()
    if line and not line.startswith("#")
)

def status(model):
    req = urllib.request.Request(
        "http://llm-gateway:8080/v1/chat/completions",
        data=json.dumps(
            {"model": model, "messages": [{"role": "user", "content": "ping"}]}
        ).encode(),
        headers={
            "Content-Type": "application/json",
            "Authorization": "Bearer " + env["LLM_GATEWAY_CLIENT_KEY"],
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=10) as resp:
            return resp.status
    except urllib.error.HTTPError as exc:
        return exc.code

haiku, sonnet = status("haiku"), status("sonnet")
print(f"haiku={haiku} sonnet={sonnet}")
assert haiku == 502, "haiku 应因 route 全部 target 失败返回 502"
assert sonnet == 200, "sonnet 应继续走 mock-model"
PY
# haiku=502 sonnet=200
```

`haiku` 的响应体是「故障语义」里那条 OpenAI 错误形状，`message` 带 provider `dead`
和 `127.0.0.1:1` 的 connection refused。验证完立即恢复 selfcheck 渲染并删除临时文件：

```bash
docker compose --profile tools run --rm llm-gateway-config \
  --upstreams /work/llm-gateway/upstreams.selfcheck.json
rm config/llm-gateway/upstreams.routecheck.json
```

`upstreams.routecheck.json` 只用于这次验证，不要留在工作区或提交。

自检之后按有没有真实上游 key 二选一：

- **有真实上游 key**：恢复默认渲染，停掉 mock，再进入「会话」：

  ```bash
  docker compose --profile tools run --rm llm-gateway-config
  docker compose --profile tools rm -sf mock-upstream
  ```

- **只有 mock**：**保留** `mock-upstream` 容器和 selfcheck 渲染结果，直接完成「会话」
  「环境」的验证；全部验证完再停 mock 并清理：

  ```bash
  docker compose --profile tools rm -sf mock-upstream
  ```

  这条路径不要执行默认渲染：`upstreams.json` 还没有可用的真实配置（`credentialEnv`
  为空或 `upstreamModel` 仍是占位值），渲染器会按设计退出 1，所以此时不存在“恢复默认
  渲染”这一步。其余服务照「准备」第 3 步启动（`docker compose up -d --build`）；不带
  `--profile tools` 的 `up` 不会停掉已运行的 `mock-upstream`。之后要接真实上游，先按
  「准备」填好 `upstreams.json` 与 `gateway.env` 并重新渲染；`settings.json` 只在
  peri-swarm 启动时读取，需要重建 peri-swarm 才生效。重新渲染前，停掉 mock 后网关仍
  指向它，真实推理会失败。

### 故障语义

- 网关不可达或未启动：peri-swarm 的推理请求按 transport 错误重试
  （`max_attempts=10`，指数退避），最终显式失败；不会直连上游，也没有旁路。
  在重试窗口内恢复网关，进行中的 turn 会正常完成。
- client key 错误，或已轮换但未重建 peri-swarm：网关返回 `401`。
- route 的所有 target 都失败：网关实测返回 `502`，响应体是 OpenAI 错误形状，没有
  归一错误码，也没有 correlation id；`message` 直接带 provider 名、内部地址和原始
  cause，例如：

  ```json
  {"error":{"message":"provider 'dead' at 127.0.0.1:1 could not be reached: Connection refused (os error 111)","type":"upstream","param":null,"code":"upstream"}}
  ```

  当前唯一调用方是 Compose 内网的 peri-swarm，网关也不发布宿主端口，所以这段文本
  不构成外部契约；错误归一与 correlation id 是目标设计，尚未实现。
- `gateway.toml` 被改成非法内容：`--watch` 拒绝重载，继续用上一版路由。

### 轮换

- 上游 key：改 `gateway.env` 后 `docker compose up -d llm-gateway`。`env_file` 不会
  热加载，重建容器才会读到新值；`gateway.toml` 不变，不用重渲染。
- client key：改 `gateway.env` → 重新渲染（`settings.json` 同时更新）→
  `docker compose up -d --force-recreate peri-swarm`。
- 上游 endpoint / model / profile targets：改 `upstreams.json` → 重新渲染；网关约
  2 秒内热重载，peri-swarm 不用重启（profile 别名和 `model` 名没变）。

### 当前实现边界

- 注册面 API（`/v1/llm/*`）尚未实现；`upstreams.json` 就是注册存储，validate 由渲染
  器与 `respan-gateway check` 承担，activate 是原子替换 + `--watch`。
- 网关没有模型白名单：未匹配的 model 会走默认 provider 透传，不是 404。外部只提交
  profile 别名的约束在 peri-swarm 侧，不依赖网关。
- 错误码归一与 correlation id 未实现：route 全部 target 失败时，网关 `502` 会把
  provider 名、内部地址和原始 cause 返回给唯一调用方 peri-swarm（形状见「故障语义」），
  没有 `upstream_failed` 归一码。该响应不越过 Compose 内网，但在实现前不能按
  「外部只见归一错误」验收。
- route 名不是安全边界；当前只有一把 client key，没有按 route 分 scope。
- `peri-swarm-mini` 不接入网关，仍是两容器直连上游。

### Vaults HTTPS 入口（候选，未部署）

- [Vaults overlay](docker-compose.vaults.yml) 与 `docker-compose.yml` 一起使用，要求 Docker Compose 2.24.4+。网关要求从环境显式开启 `PERI_SWARM_VAULTS_ENABLED`（`1/true/yes/on`）；不加 overlay 时沿用上面的端口与 HTTP 入口。启用前核对[部署约束与 TLS 要求](../peri-swarm/README.md#vault-部署-overlay-与-tls候选未部署)。
- 从受控环境注入 `PERI_SWARM_VAULT_KEY_ENV` 指定的变量；未指定时只注入 `PERI_SWARM_VAULT_KEY`。不要用实际凭据渲染或打印 Compose 模型。
- `PERI_SWARM_VAULT_TLS_DIR` 指向构建上下文之外的绝对目录。`ingress.crt` / `ingress.key` 供 nginx 对外提供 HTTPS；`gateway.crt` / `gateway.key` 供网关 listener 使用。网关启动只接受单一 `DNS:peri-swarm` SAN；`gateway-ca.crt` 对应的专用 CA 只签发这种网关证书，不用于入口或出站。Compose 不挂载 CA 签名私钥；本地文件 secret 保留宿主文件权限，确保 Swarm UID `10001` 和 nginx master 分别可读自己的私钥，不得放宽为所有用户可读。
- `${PERI_SWARM_PORT:-8080}` 只接受 HTTPS，不发布网关副本端口。两个副本与单个 sandbox 在同一 Docker 主机共享本地 tmpfs 命名卷 `vault-socket`（UID/GID `10001`、目录 `0700`）；Swarm 只读，Bun 创建 `0600` socket。离线排空期间保留 sandbox 和卷挂载，保持父目录 inode 不变。普通 sandbox 请求仍用既有桥；Vault 材料不走 TCP。
- 出站 TLS 的临时 CA 使用仅挂到 `peri-sandbox` 的 `/run/peri-vault-ca` 专用 tmpfs（`nodev,nosuid,noexec`，UID/GID `10001:10001`、目录 `0700`），不进入 `peri-sandbox-data` 或私桥卷。Bun 验证实际挂载；缺失、不受支持或权限不符时 Vault 不可执行，不回退到磁盘。带凭据的每个 run 使用独立目录，确认停止后清理；沙箱只读信任包。
- CA 校验的 `/healthz` 只检查网关 HTTPS，不等于 Vault 就绪。Linux Vault 执行还须通过委派 cgroup v2（含 `cgroup.kill`）、SRT 和停止证明门禁；overlay 不引入宿主全局特权，也不替宿主完成 cgroup 委派。参见 [Vault 运维边界](../peri-swarm/README.md#vault-专用会话停用与满表恢复尚未开放)，勿在生产启用。
- [隔离验收 overlay](docker-compose.vaults-test.yml) 作为第三个 `-f` 文件使用。用 `-p` 显式指定独立项目（避免继承已有 `COMPOSE_PROJECT_NAME`），另选未占用的 loopback HTTPS 端口和已构建的候选镜像。Swarm settings 指向 `http://model-stub:9496/v1`，sandbox settings 只允许经批准的独立 HTTPS fixture。验收者另行准备 fixture、证书和隔离 settings，不复用部署配置或凭据；发布包保留 model stub 的相对路径。

## 检查

`docker compose config` 不带 `-q` 会打印变量展开后的完整配置：实测
`PERI_SWARM_API_KEY`、`PERI_SWARM_RIVET_TOKEN`、`PERI_SWARM_BUN_TOKEN` 是明文
（只有 DSN 里的密码被 Compose 显示为 `***`）。结构校验只用 `-q`；不要把原始输出
贴到 issue、CI 日志或聊天里，必须查看时先自行脱敏。

```bash
set -a; . ./.env; set +a
BASE="http://${PERI_SWARM_PUBLISH_HOST:-127.0.0.1}:${PERI_SWARM_PORT:-8080}"

docker compose config -q            # 只校验结构与变量展开（-q 不打印环境变量值；不启动容器）
docker compose ps -a                # -a 才列出已退出的一次性容器；默认只显示运行中
curl -fsS "$BASE/healthz"
docker compose exec postgres psql -U peri -d peri_swarm_state -c '\dt'
docker compose exec postgres psql -U peri -d peri_swarm_state -c '\di'
docker compose exec --index=1 peri-swarm curl -fsS http://rivet-engine:6420/health
docker compose exec --index=1 peri-swarm sh -c \
  'curl -fsS -H "Authorization: Bearer $PERI_SWARM_RIVET_TOKEN" \
   "http://rivet-engine:6420/pools/peri-swarm/nodes?namespace=default"'
```

`docker compose ps -a` 里只有配置了 healthcheck 的 4 个服务会显示 `healthy`：
`postgres`、`openobserve`、`peri-swarm`（两个副本各一行）、`peri-sandbox`，合计 5 行
`healthy`；`rivet-engine`、`nginx`、`llm-gateway` 没有 healthcheck，只显示 `Up`。
`llm-gateway` 是刻意不配：镜像 distroless，没有 shell/curl/wget，容器内无法探活；
网关不可达由 peri-swarm 的请求显式失败，不直连上游。`rivet-init`、`openobserve-init`
是一次性容器，应为 `Exited (0)`，只有 `-a` 才看得到。不要把「全部 healthy」当验收
条件——没有 healthcheck 的容器不会出现 `healthy`。

多栈提示：`8080` 只是 `.env` 的默认值。同一台机器上跑多套栈时，下面这些变量必须
逐栈错开，否则会抢端口、抢容器名或共用卷：

| 变量 | 隔离什么 | 冲突后果 |
| --- | --- | --- |
| `COMPOSE_PROJECT_NAME` | Compose project 名，也是容器名前缀、默认网络和命名卷的前缀 | 同名时两套栈共用 `postgres-data`、`peri-swarm-data`、`peri-sandbox-data`、`openobserve-data` 等卷（互相写对方数据），容器名与默认网络也会冲突 |
| `PERI_SWARM_PORT` / `PERI_SWARM_PUBLISH_HOST` | nginx 宿主入口的端口和绑定地址 | 同端口时后启动的栈绑定失败；宿主侧拼入口照抄 `127.0.0.1:8080` 可能把请求发给别的栈 |
| `POSTGRES_PUBLISH_PORT` | Postgres 调试直连的宿主端口（默认 `5432`） | 同端口时后启动的栈绑定失败 |
| `OPENOBSERVE_PORT`（配合 `OPENOBSERVE_PUBLISH_HOST`） | OpenObserve UI/API 的宿主端口（默认 `5080`） | 同端口时后启动的栈绑定失败，查询可能打到别的栈 |
| `PERI_SWARM_REPLICA_PORT_RANGE` | 每个副本分配宿主调试端口的范围（默认 `8100-8199`） | 范围重叠时两套栈共用同一个端口池，副本的调试端口会落进对方的范围；池被占满或与固定端口冲突时副本启动失败。范围长度还必须不小于副本数 |

容器内命令里的 `127.0.0.1:8080` 是容器自己的监听，不能改。

`\dt` 应看到 v5 的 14 张 `swarm_*` 表（含 `swarm_meta` 和 `swarm_environment_applications`）。`\di` 会同时列出 10 个显式
`CREATE INDEX` 的 `swarm_*` 索引和各表主键/`UNIQUE` 约束自动生成的索引（如
`swarm_sessions_pkey`、`swarm_sessions_root_session_id_key`）；10 个只数显式索引，
不把约束自动索引算进去。节点列表应看到 **2 个** `connected: true` 的 node。两个副本
应读到同一个 machine-id：

```bash
docker compose exec --index=1 peri-swarm cat /var/lib/peri-swarm/machine-id
docker compose exec --index=2 peri-swarm cat /var/lib/peri-swarm/machine-id
```

### Swarm 环境模板对象存储（v5）

Compose 将 `PERI_SWARM_TEMPLATE_BACKEND`（默认 `local`）和 `PERI_SWARM_TEMPLATE_OBJECT_ROOT`（默认 `/var/lib/peri-swarm/template-objects`）传给 gateway。沿用 `peri-swarm-data:/var/lib/peri-swarm`，同宿主两个 gateway 共用，`peri-sandbox` 不挂载。如果副本跨宿主且卷不共享，改用 S3。

S3 始终使用私有桶：`PERI_SWARM_TEMPLATE_S3_BUCKET` / `PERI_SWARM_TEMPLATE_S3_REGION` 必填；Compose 还传递 `ENDPOINT`、`PREFIX`、`VIRTUAL_HOSTED_STYLE` 和 `ALLOW_HTTP` 对应的同前缀变量。默认 HTTPS、path-style。凭据使用部署秘密机制注入标准 AWS 链，不写 Compose，不输出配置值。[变量、默认值与限制](../docs/standards/environment-variables.md#swarm-模板对象存储)。

和状态库一起备份 local 根或 S3 对象；切换后端/prefix 要停写并迁移引用，不能只换配置。Bun 的持久卷须保留 workspace 和私有 seed 回执：已发布环境恢复不读取模板/对象。升级前停旧 writer 并取一致备份，先升级 Bun，再启动 v5 gateway；不混版。

### Sandbox 服务

`peri-sandbox` 也可以脱离整个栈单独运行（加载镜像 tar、持久卷、管理 API 与 MCP
代理的完整说明见 [peri-sandbox-image.md](peri-sandbox-image.md)）。下面的命令验证
它在当前 Compose 内网里的位置。

8081 服务只在内网；下面的命令都从容器内部发起，不需要也不应该发布宿主端口。

```bash
docker compose ps peri-sandbox        # 应为 healthy
docker compose exec peri-sandbox curl -fsS http://127.0.0.1:8081/healthz
# {"status":"ok"}

# 真正的调用方是内网里的另一个容器：用 Compose DNS 名验证，而不是 exec 进服务本身。
docker compose exec --index=1 peri-swarm sh -c \
  'curl -fsS http://peri-sandbox:8081/healthz'

# healthz 以外的 /v1 与 /sandboxes 都需要内部 Bearer；容器里已有变量。
docker compose exec peri-sandbox sh -c \
  'curl -fsS http://127.0.0.1:8081/v1/sandboxes/env_ops_probe \
     -H "Authorization: Bearer $PERI_SWARM_BUN_TOKEN"'
# 首次返回 404 sandbox_not_found；先 POST 预留：

docker compose exec peri-sandbox sh -c \
  'curl -fsS -X POST http://127.0.0.1:8081/v1/sandboxes \
     -H "Authorization: Bearer $PERI_SWARM_BUN_TOKEN" \
     -H "Content-Type: application/json" \
     -d "{\"logicalEnvId\":\"env_ops_probe\",\"lazy\":true}"'
# 200 {"sandbox":{"logicalEnvId":"env_ops_probe","sandboxId":"sbx_<32hex>","state":"reserved","workspacePath":"/var/lib/peri-sandbox/s/sbx_<32hex>/workspace",...}}
# 顶层只有 sandbox；state / workspacePath 在它内部。
```

工作区持久化（卷 `peri-sandbox-data`，容器重启后仍在）：

```bash
# 懒预留不创建 workspace：先发第一个 tools/call，让代理拉起进程并在工作区写标记。
docker compose exec peri-sandbox sh -c \
  'curl -fsS -X POST http://127.0.0.1:8081/sandboxes/env_ops_probe/mcp \
     -H "Authorization: Bearer $PERI_SWARM_BUN_TOKEN" \
     -H "Content-Type: application/json" \
     -H "Accept: application/json, text/event-stream" \
     -H "MCP-Protocol-Version: 2026-07-28" \
     -H "Mcp-Method: tools/call" -H "Mcp-Name: Bash" \
     -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"_meta\":{\"io.modelcontextprotocol/protocolVersion\":\"2026-07-28\",\"io.modelcontextprotocol/clientCapabilities\":{}},\"name\":\"Bash\",\"arguments\":{\"command\":\"printf persisted > marker\"}}}"'
# result: {"content":[...],"isError":false,"_meta":{"peri.dev/tool-execution-v1":{"status":"completed","exit_code":0,...}}}
# isError 在 result 顶层；exit_code 在 result._meta["peri.dev/tool-execution-v1"].exit_code，不在顶层。
# 用预留返回的 sandboxId 定位工作区。
docker compose restart peri-sandbox
docker compose exec peri-sandbox cat \
  /var/lib/peri-sandbox/s/<sandboxId>/workspace/marker   # persisted

# 重启后状态是 stopped，代理不会自动重启；用同一 logicalEnvId 再 reserve 一次。
docker compose exec peri-sandbox sh -c \
  'curl -fsS -X POST http://127.0.0.1:8081/v1/sandboxes \
     -H "Authorization: Bearer $PERI_SWARM_BUN_TOKEN" \
     -H "Content-Type: application/json" \
     -d "{\"logicalEnvId\":\"env_ops_probe\",\"lazy\":true}"'
# 返回同一个 sandboxId / workspacePath；再发一次代理请求即可拉起进程。
```

清理这个探针环境：去掉 `deleteData=true` 只停进程并保留工作区；带上它会删除
workspace、home 和绑定。

```bash
docker compose exec peri-sandbox sh -c \
  'curl -fsS -X DELETE "http://127.0.0.1:8081/v1/sandboxes/env_ops_probe?deleteData=true" \
     -H "Authorization: Bearer $PERI_SWARM_BUN_TOKEN"'
```

这里的 `docker compose exec` 只用于读卷验证；agent 的工具路径只有
`/sandboxes/<logicalEnvId>/mcp` 代理。

### OpenObserve

```bash
set -a; . ./.env; set +a
OO_URL="http://${OPENOBSERVE_PUBLISH_HOST:-127.0.0.1}:${OPENOBSERVE_PORT:-5080}"

curl -fsS "$OO_URL/healthz"
docker compose ps openobserve          # 应为 healthy
docker compose ps -a openobserve-init  # 应为 Exited (0)

curl -fsS -u "$OPENOBSERVE_ROOT_EMAIL:$OPENOBSERVE_ROOT_PASSWORD" \
  "$OO_URL/api/default/users" \
  | jq -r '.data[] | [.email, .role] | @tsv'   # 需要 jq；也可直接看 JSON
# 期望 peri-swarm-ingest 和 peri-swarm-dashboard，role 都是 admin

# OTLP/HTTP 写入，与 peri-swarm 使用同一个 ingest 账号
now=$(($(date +%s) * 1000000))
curl -fsS -u "$OPENOBSERVE_INGEST_EMAIL:$OPENOBSERVE_INGEST_PASSWORD" \
  -H 'Content-Type: application/json' -H 'stream-name: peri_swarm_logs' \
  -d "{\"resourceLogs\":[{\"resource\":{\"attributes\":[{\"key\":\"service.name\",\"value\":{\"stringValue\":\"peri-swarm\"}}]},\"scopeLogs\":[{\"logRecords\":[{\"timeUnixNano\":\"${now}000\",\"severityText\":\"INFO\",\"body\":{\"stringValue\":\"deploy-check\"}}]}]}]}" \
  "$OO_URL/api/default/v1/logs"

# dashboard 专用账号查询（它能写，见下方注意）
curl -fsS -u "$OPENOBSERVE_DASHBOARD_EMAIL:$OPENOBSERVE_DASHBOARD_PASSWORD" \
  -H 'Content-Type: application/json' \
  -d "{\"query\":{\"sql\":\"SELECT * FROM \\\"peri_swarm_logs\\\"\",\"start_time\":$((now-3600000000)),\"end_time\":$((now+3600000000)),\"size\":10}}" \
  "$OO_URL/api/default/_search?type=logs"
```

## 会话

客户端用 OpenAI 兼容 SDK 指向
`http://${PERI_SWARM_PUBLISH_HOST:-127.0.0.1}:${PERI_SWARM_PORT:-8080}/v1`（默认值；
多栈机器以 `.env` 为准，不要写死 `8080`），Bearer 为
`PERI_SWARM_API_KEY`（Agents API；追问示例见 `../peri-swarm/README.md` 的 Node SDK
一节，Chat Completions 直通见下一节）。

`environment.type=none` 直接使用网关宿主的工作区；`openai_hosted` 由独立的
`peri-sandbox` 服务承载。网关需要 `PERI_SWARM_BUN_BASE_URL=http://peri-sandbox:8081`、
`PERI_SWARM_BUN_ALLOW_NON_LOOPBACK=1` 和 `PERI_SWARM_BUN_TOKEN` 三项同时存在；
bridge 未配置或不可达时，环境创建返回 `503 sandbox_bridge_unavailable`，workspace
工具失败，**不会**回退到网关宿主的文件系统。

最小闭环（在 `deploy` 目录执行）：

```bash
set -a; . ./.env; set +a
BASE="http://${PERI_SWARM_PUBLISH_HOST:-127.0.0.1}:${PERI_SWARM_PORT:-8080}"
SESSION_ID="agent-$(openssl rand -hex 4)"
IDEMPOTENCY_KEY="$(openssl rand -hex 16)"

# 创建：logicalId 是调用方给的会话身份；重复同一个值是 attach（200），不是新建。
# agent.model 只填 profile 别名（fable/opus/sonnet/haiku），不要写上游模型名；省略时用 active_alias。
curl -fsS -X POST "$BASE/v1/agents/sessions" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY" \
  -H "Content-Type: application/json" \
  -d "{\"logicalId\":\"$SESSION_ID\",\"agent\":{\"model\":\"sonnet\"},\"environment\":{\"type\":\"none\"}}"
# 201，返回 session 对象（含 logicalId、created:true）

# 发消息：202 只是受理回执，turn 在后台运行。
curl -fsS -X POST "$BASE/v1/agents/sessions/$SESSION_ID/events" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY" \
  -H "Content-Type: application/json" \
  -H "Idempotency-Key: $IDEMPOTENCY_KEY" \
  -d '{"events":[{"type":"agent.session.input.message","input":[{"role":"user","content":[{"type":"input_text","text":"只回复 pong"}]}]}]}'
# 202 {"inputId":"...","accepted":true,"disposition":"inserted","mode":"turn","lastItemSeq":1}

# 读结果：asc 按时间顺序；data 是官方投影，items 是原始行。
curl -fsS "$BASE/v1/agents/sessions/$SESSION_ID/items?order=asc" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY"
```

`202` 只表示输入已受理并持久化，不代表 turn 已结束；需要终态就轮询
`GET /v1/agents/sessions/{id}`，或先开 `GET /v1/agents/sessions/{id}/events` 流再发消息。

`items` 响应顶层同时给出 `hasMore` 与 `has_more`（同值，两个名字等价）；`nextCursor`
在还有条目时是页尾条目的最大 `seq`，否则为 `null`（字段仍在）。没有 `hasNextPage`。
`data` / `items` 是同一页的两种投影；分页字段按原始条目计，两个别名任选其一即可。

### OpenAI Chat Completions 直通

部署默认开启 `PERI_SWARM_OPENAI_PASSTHROUGH=1`，外部应用可以不经会话直接调用模型：

```python
import os
from openai import OpenAI

base = os.environ.get("PERI_SWARM_BASE", "http://127.0.0.1:8080")
client = OpenAI(base_url=f"{base}/v1", api_key=os.environ["PERI_SWARM_API_KEY"])

print([model.id for model in client.models.list()])   # fable / opus / sonnet / haiku

stream = client.chat.completions.create(
    model="sonnet",                                   # 只能是 profile 别名
    messages=[{"role": "user", "content": "只回复 pong"}],
    stream=True,
    stream_options={"include_usage": True},           # 流式要 usage 必须显式请求
)
for chunk in stream:
    if chunk.choices and chunk.choices[0].delta.content:
        print(chunk.choices[0].delta.content, end="")
```

或只用 curl 验证：

```bash
set -a; . ./.env; set +a
BASE="http://${PERI_SWARM_PUBLISH_HOST:-127.0.0.1}:${PERI_SWARM_PORT:-8080}"
curl -fsS "$BASE/v1/models" -H "Authorization: Bearer $PERI_SWARM_API_KEY"
curl -fsS "$BASE/v1/chat/completions" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"sonnet","messages":[{"role":"user","content":"只回复 pong"}],"stream":false}'
```

- `model` 只填别名；网关 route 名与上游模型名不会出现在响应里。未知别名返回
  `404 model_not_found`。
- 上游是内网 `llm-gateway`；client key 只存在于 `gateway.env` 和生成的
  `settings.json`，不发给外部。外部只持有 `PERI_SWARM_API_KEY`。
- 网关非 2xx 的响应体不会转发：`429` 保留 `Retry-After`，`400/413/422` 保留状态并返回
  通用 `invalid_input`，其余返回 `502 upstream_unavailable`。错误里不会出现 provider
  名、内部地址或上游模型名。
- 关闭直通：把 compose 里的 `PERI_SWARM_OPENAI_PASSTHROUGH` 设为 `0`，两个路由返回
  `404 passthrough_disabled`。settings 只在启动时读取，轮换 key 或增删别名需要重启网关。
- 只实现 `POST /v1/chat/completions` 与 `GET /v1/models`；`/v1/responses`、embeddings
  与模型 retrieve 未提供。单租户：持有部署 Bearer 就能使用全部别名，没有按调用方的
  配额或隔离。
- 对外暴露范围仍由 `PERI_SWARM_PUBLISH_HOST` 或外层入口决定；TLS 与集群级鉴权在更外层
  ingress 完成。

### 沙箱 MCP 链路

agent 在 `session/new.mcpServers` 里只拿到一个内部条目 `workspace`：

```json
{
  "name": "workspace",
  "type": "http",
  "url": "http://peri-sandbox:8081/sandboxes/<logicalEnvId>/mcp",
  "headers": [{ "name": "Authorization", "value": "Bearer <outer Bun token>" }],
  "_meta": { "peri": { "swarmSandbox": true } }
}
```

URL 由 `PERI_SWARM_BUN_BASE_URL` 推导，不硬编码 loopback。工具调用经
`peri-sandbox` 反向代理：代理剥掉 outer `Authorization`/`Host`/`Origin`，注入该
沙箱的 inner token，工具在 `<sandboxesRoot>/<sandboxId>/workspace` 内执行。agent
自己完成 `initialize` + `tools/list`，网关不代替它握手。

## 环境（OpenAI Agents API）

网关实现官方 `agents/environments` 的 create/retrieve/list，并额外提供 Peri 扩展的
DELETE；形状按官方 Agents API，而不是内部 Bun 桥的 `/v1/sandboxes`。下面的命令经
网关容器发起：

```bash
ENV_ID=$(docker compose exec -T --index=1 peri-swarm sh -c '
  curl -fsS -X POST http://127.0.0.1:8080/v1/agents/environments \
    -H "Authorization: Bearer $PERI_SWARM_API_KEY" \
    -H "Content-Type: application/json" \
    -d "{\"environment\":{\"type\":\"openai_hosted\"}}" ' \
  | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')

docker compose exec --index=1 peri-swarm sh -c \
  "curl -fsS http://127.0.0.1:8080/v1/agents/environments/$ENV_ID \
     -H \"Authorization: Bearer \$PERI_SWARM_API_KEY\""

docker compose exec --index=1 peri-swarm sh -c \
  'curl -fsS "http://127.0.0.1:8080/v1/agents/environments?limit=20&order=desc&type=openai_hosted" \
     -H "Authorization: Bearer $PERI_SWARM_API_KEY"'

# 停止并移除网关绑定（Peri 扩展；保留 workspace 数据）；语义见下。
docker compose exec -T --index=1 peri-swarm sh -c \
  "curl -fsS -X DELETE http://127.0.0.1:8080/v1/agents/environments/$ENV_ID \
     -H \"Authorization: Bearer \$PERI_SWARM_API_KEY\""
```

`POST` 返回 `201` 和未包装的 `EnvironmentInfo`：

```json
{"id":"env_...","object":"agent.environment","status":"pending","type":"openai_hosted","files":[],"plugins":[],"skills":[]}
```

创建是**惰性预留**：只分配 logical env、sandboxId 和
`<root>/<sandboxId>/{workspace,home}` 的路径，不创建目录、不启动 SRT，所以初始
`status=pending`。
只有会话附着并真正使用该环境后，桥观察到的 `ready` 才会出现。状态映射：
`pending`（reserved/starting）、`ready`（运行中）、`suspended`（停止中/已停止）、
`failed`（provider 失败或桥已不认识该 id）。`error` 字段是网关扩展，只在
`failed` 时出现。

已注册的创建字段 `files`、`setup_commands`、`packages`、`network`、`env`、
`skills`、`plugins`、`vault_ids`、`capability_directories`、`desktop`、
`environment_template_id`、`container_size` 只接受空值（`[]`/`{}`/`null`）。
有内容时返回 `422 unsupported_environment_field`，`details.field`/`details.param`
给出 `environment.<field>`；未知键返回 `400 unknown_field`；其它 `type` 返回
`422 unsupported_environment`。

列表是 `logical_env_id` keyset 分页：`limit` 1..=100（默认 20），`after` 取上一页的
`last_id`，`order` 为 `asc`/`desc`，返回
`{"object":"list","data":[...],"first_id":...,"last_id":...,"has_more":false}`。
每个 item 都要实时观察一次 Bun 桥，所以是有界 N+1；桥不可达时整页 `503`，
不会伪造状态。

环境的停止与删除：

- 网关扩展 `DELETE /v1/agents/environments/{id}` 可用：只停止未被 hosted session
  引用的环境并移除网关绑定，保留 workspace 数据。成功
  `200 {id,object:"agent.environment.deleted",deleted:true}`；未知或已删除
  `404 unknown_environment`，有引用 `409 environment_in_use`，桥失败
  `503 sandbox_bridge_unavailable`。
- 对单个环境要真正删除数据，只能用 Bun 私有的
  `DELETE /v1/sandboxes/{logicalEnvId}?deleteData=true`（见「Sandbox 服务」）；
  不带 `deleteData=true` 时也只停进程并保留数据。它不会清理网关的
  `swarm_bindings` 行，之后该环境仍能 retrieve，但显示 `failed` +
  `sandbox_not_found`。

本期明确的契约缺口：

- `GET|POST /v1/agents/environments/{id}/files` 返回 `501 unsupported_contract`，
  `details.resource="environments.files"`。
- 未知 `environment_id` 返回 `404 unknown_environment`；bridge 未配置或不可达返回
  `503 sandbox_bridge_unavailable`。

## 副本行为

- 两个副本共享同一个 engine、namespace/pool、两个数据库，以及同一个
  `peri-swarm-data` 卷（machine-id 和工作区同路径共享）。同一个
  `agent/<logicalId>` 同一时刻只在一个副本上运行。
- 入口任意请求都可以落到任意副本；action 由 engine 定位到承载 actor 的副本，
  不依赖粘滞会话。nginx 用 Docker DNS（10s 重解析）做轮询，扩缩容后不用重启。
- 扩副本：`docker compose up -d --scale peri-swarm=3`（会覆盖 `deploy.replicas`），
  端口范围要留够空闲端口。
- 在途 turn 的跨实例接管是设计非目标：杀掉承载 actor 的副本，该 turn 会 502，
  行保持 `running`；下一次输入触发只读恢复 + `session/load`。网络分区下的双写
  没有 fencing，不能按高可用验收。
- `peri-sandbox` 是**单副本有状态**服务，不能 `--scale`。两个网关副本共用它；
  同一个 logical environment 在它内部只对应一个 sandbox 进程。
- 上述自动恢复只适用于普通会话。Vault 候选跨 actor 实例不继承 ACP 停止确认；
  停用、故障与 Bun 重启后请按 [Vault 离线排空说明](../peri-swarm/README.md#vault-专用会话停用与满表恢复尚未开放) 核对，勿直接启用生产开关。

## 沙箱与持久化

- 卷 `peri-sandbox-data` 挂到 `/var/lib/peri-sandbox`，镜像里该目录属于
  `10001:10001` 且为 `0700`。卷内布局：
  - `/var/lib/peri-sandbox/s/bindings.json`：logical env → sandbox 身份，`0600`；
  - `/var/lib/peri-sandbox/s/<sandboxId>/workspace`：workspace 工具唯一可写的
    项目目录；
  - `/var/lib/peri-sandbox/s/<sandboxId>/home`：该沙箱的 HOME、
    `TMPDIR`/`CLAUDE_CODE_TMPDIR`、git template；每个沙箱独占，互不可见。
- 沙箱根目录故意只有一个字母 `s`。SRT 把代理 socket 放在
  `<root>/<sandboxId>/home/tmp`，AF_UNIX 路径上限是 108 字节；用
  `/var/lib/peri-sandbox/sandboxes` 时实测路径到 111 字节，启动以
  “Failed to create bridge sockets” 失败。不要把它改回长名字。
- 进程与工作区分离：`docker compose restart peri-sandbox`（或容器崩溃）会停止
  SRT/Peri 进程，但 `bindings.json` 和两个目录都在卷里。实测重启后该 logical env
  的状态是 `stopped`、`mcpUrl` 为 `null`，代理请求返回
  `sandbox_not_found: sandbox is not running.`，**不会**隐式重启。用同一
  `logicalEnvId` 再 POST 一次 `/v1/sandboxes` 可以恢复原来的 sandboxId 和
  workspace（`sandboxId` 不变），下一次代理请求再拉起进程。网关只在创建
  environment 时 reserve，没有独立的 resume API，因此网关侧的既有 hosted
  environment 在沙箱服务重启后需要重新创建；workspace 数据仍在卷里，不会丢失。
- `PERI_SWARM_IDLE_MS`（默认 `1800000`，即 30 分钟；`0` 关闭）没有任何代理请求
  的沙箱进程会被回收。回收只停进程，不删工作区、不删绑定；下次请求重新拉起。
- 镜像内置 `HEALTHCHECK`，Compose 也用 `curl -fsS http://127.0.0.1:8081/healthz`
  做 healthcheck（该路径不需要 Bearer）。
- 安全边界：
  - 8081 只 `expose`，没有 `ports`，即不发布宿主端口；正常访问只来自
    Compose 网络内的 `peri-swarm`。Linux 上宿主仍可经容器 IP 直连 8081，
    因此这层边界靠 `PERI_SWARM_BUN_TOKEN`，不是靠网络隔离。
  - `PERI_SWARM_BUN_TOKEN` 是唯一的前置鉴权；`/healthz` 例外。token 只通过
    `.env`/Compose 环境注入，日志只打印 `auth: true|false`，不打印值。
  - 非 loopback 绑定要求 `PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK=1` **和**非空
    token；两者缺一，服务启动即失败。网关侧对非 loopback 的
    `PERI_SWARM_BUN_BASE_URL` 也做同样的双条件校验。
  - `security_opt` 需要 `seccomp=unconfined` **和** `systempaths=unconfined`，
    再加 `no-new-privileges:true`。前者是因为 bwrap 需要
    `unshare(CLONE_NEWUSER)`，OrbStack/Docker 的默认 seccomp 会拒绝；后者是因为
    SRT 在 PID 命名空间里挂载新的 `/proc`，Docker 默认的 masked paths 让这次
    mount 返回 EPERM（`bwrap: Can't mount proc on /proc`）。两者都实测必需，但
    仍然**不是** `privileged`，也没有 `SYS_ADMIN`；不要为了省事加这两个权限。
  - 沙箱内的工具进程是非 root 的 10001，SRT 再叠加 bwrap 文件系统/网络策略；
    唯一的跨边界入口是带 inner token 的 MCP 代理。
- Bash 工具已在沙箱内可用（实测：工具进程 uid 10001，`pwd` 为
  `<PERI_SWARM_SANDBOXES_ROOT>/<sandboxId>/workspace`）。此前的失败原因是
  `peri-process` 在 SRT 的 PID 命名空间里把 `getpgrp()` 返回的 0 当成可继承的进程组：
  子进程先成为组长，随后的 `setsid()` 必然 EPERM。现在只有 `getpgrp() > 0` 时才
  `setpgid`，会话检查也跳过 0。这是源码修复，不需要放宽 PID 命名空间或 SRT 策略。

## 注意

- 两个 DSN 必须指向不同数据库；不要把 `PERI_SWARM_STATE_STORE` 指向
  `peri_session`，否则启动会报「这是 Peri 会话库」。
- 状态库首次启动必须是空的；网关会自己建表并写 `swarm_meta`。
- `docker compose down -v` 会同时清空两个数据库、Rivet 的
  `rivet-log`/`rivet-objects`、`peri-swarm-data`、`peri-sandbox-data` 和
  `openobserve-data`。`peri-swarm-data` 包含默认本地模板对象根，`peri-sandbox-data` 包含沙箱 workspace 和私有 seed 回执；删除不可恢复。
  `rivet-log` 里有尚未落到对象存储的写入，**有数据时不要单独删它**。
  跑过 `--profile tools` 的 `mock-upstream` 时，要再执行
  `docker compose --profile tools down -v --remove-orphans`，否则
  `mock-upstream` 容器和默认网络会残留（`Network ... Resource is still in use`）。
  不带 `--profile tools` 的 `down -v` 即使返回 `0` 也可能留下这些残留（实测 mock
  运行时仍留下 `mock-upstream` 容器和默认网络），不要把退出码当作清理成功的判据；
  要用 `docker compose ps -a`、`docker volume ls`、`docker network ls` 复核，或直接
  执行上面带 `--profile tools` 的 `down -v --remove-orphans`。
- `peri-swarm` 在容器内绑 `0.0.0.0:8080`（端口映射需要），对外只发布
  `127.0.0.1`；启动日志里的 non-loopback WARN 是预期。`peri-sandbox` 的
  `0.0.0.0:8081` 没有端口映射，只暴露在 Compose 网络。
- `PERI_SANDBOX_TOKEN` 必须与 `peri-swarm` 的 `PERI_SWARM_BUN_TOKEN` 是同一个值；
  两者由 Compose 从同一变量注入。轮换时用更新后的配置重建两个服务
  （`docker compose up -d --force-recreate peri-sandbox peri-swarm`，命名卷保留）：
  只 `restart` 不会重新读取 `.env`，两个服务会继续使用旧 token。
- 不要给 `peri-sandbox` 增加 `ports`、`network_mode: host` 或第二个副本。它没有
  集群协调，两个实例写同一个卷会破坏 bindings 与 workspace 归属。
- 沙箱镜像必须用 Bun（`Bun.serve` + 直接跑 TypeScript 源码），不能用 Node 替代；
  `bun.lock` 固定 `@anthropic-ai/sandbox-runtime` 0.0.81，镜像内的 frozen install
  是运行时要求，不是风格选择。
- 上游模型 key 与网关 client key 只在 `config/llm-gateway/gateway.env`（`0600`，
  已被 `.gitignore`）；`settings.json` 只含 client key，且是渲染产物；`.env` 不含任何
  模型凭据。`settings.json` 仍是占位 client key 时 peri-swarm 能启动，但第一次推理
  会因 401 失败。
- `llm-gateway` 故意没有 healthcheck：镜像 distroless 且没有 shell/curl/wget，容器内
  无法探活，`depends_on` 只能用 `service_started`。网关真正不可达时由 peri-swarm 的
  请求显式失败，不直连上游。
- `gateway.env` 通过 `env_file` 注入，修改后不会热加载：上游 key 轮换要
  `docker compose up -d llm-gateway` 重建容器；只有 `gateway.toml` 由 `--watch` 热重载。
- `--profile tools` 的 `llm-gateway-config` 与 `mock-upstream` 不参与正常运行：不带
  profile 的 `docker compose up -d` 不会启动它们；`mock-upstream` 不是生产上游。
- nginx 只做 HTTP 转发和 SSE 透传；TLS 与统一鉴权应由更外层入口负责。Vaults 候选使用上文的两跳 HTTPS 入口。
- OpenObserve 镜像没有 shell/curl/wget；`openobserve` 的 healthcheck 使用镜像内的
  `/openobserve node metrics`，不要改成 curl。
- OSS v1.2.0 不能创建 viewer/editor；`openobserve-init` 创建的
  `peri-swarm-ingest` 和 `peri-swarm-dashboard` 都是 admin。dashboard 账号
  可以写，dashboard 的 SELECT-only 只是客户端校验，**不是安全边界**；安全性依赖
  OpenObserve 只在 loopback/内网、专用账号和凭据保密。凭据泄露即等于写权限。
- `openobserve-init` 是幂等的，但**不轮换已存在账号的密码**：改密码需要先在 OpenObserve
  内更新，再把新值同步到 `.env`；只改 `.env` 不会更新已有账号。
- 网关对 OpenObserve 没有硬依赖：compose 刻意不给 `peri-swarm` 加 `depends_on`，
  OpenObserve OOM 或重启不阻塞网关启动与请求服务，只影响遥测导出和观测页。
- OpenObserve 的 root/ingest/dashboard 凭据与 Postgres/Rivet/Peri 的 secret 是
  两套秘密，不要复用。这些变量都在 `.env.example` 的 `--- Observability: OpenObserve
  ---` 分组；所有 OpenObserve 凭据都应定期轮换：在 OpenObserve 内更新账号密码，再把
  新值同步到 `.env`（dashboard 账号还要同步到 dashboard 配置）；root 轮换后要保证
  `openobserve-init` 能登录，ingest 密码变化后要重新生成并同步
  `OPENOBSERVE_INGEST_AUTH`。
- OpenObserve 数据在 `openobserve-data` 卷，按 stream 配置 retention；
  不设置保留期会持续增长。`down -v` 会清空。
- OpenObserve 使用 AGPL-3.0；分发修改版或作为网络服务提供前确认许可证义务。
- `rivetdev/engine` 的 tag 需要 pin；官方文档默认 `latest`，与仓库
  `rivetkit 3.1.1` 的兼容性需要实测。engine 的 `/health` 之后几秒内 API 可能
  返回 `depot.overloaded`，`rivet-init` 会重试。
- 若本机 buildkit 拉不到 Dockerfile frontend，或构建容器解析不了
  `deb.debian.org` / `static.crates.io`（OrbStack 默认网络会这样），用 host
  网络预构建，再跳过构建启动：

  ```bash
  docker buildx build --network=host --pull=false \
    -f images/Dockerfile --target peri-swarm -t peri-swarm:local ..
  docker buildx build --network=host --pull=false \
    -f images/Dockerfile --target peri-sandbox -t peri-sandbox:local ..
  docker compose up -d --no-build
  ```
- 没有 `peri-sandbox` 时 `PERI_SWARM_BUN_BASE_URL` 未设置，`openai_hosted`
  创建会返回 `503 sandbox_bridge_unavailable`；这是有意的失败，不是回退到宿主
  文件系统。`type=none` 不受影响。
