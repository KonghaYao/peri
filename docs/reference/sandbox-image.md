# peri-sandbox：独立沙箱执行服务

> 状态：部署与运行参考。这里说明独立启动沙箱镜像的操作。实例的生命周期见[单实例设计](../design/67-sandbox-instance.md)，托管环境的绑定与能力边界见 [Swarm 环境](../design/63-swarm-environments.md)。

一个单副本、有状态的容器服务。它在同一个容器里承载多个 sandbox 进程：每个逻辑环境
（logical environment）对应一个 sandbox 身份、一个 workspace 分区和一条
`/sandboxes/{logicalEnvId}/mcp` 的 MCP 代理路径。编排方（例如 peri-swarm 网关）
通过管理 API 预留环境，agent 通过 MCP 代理调用工具；两者都只走 HTTP。

- 镜像：`peri-sandbox:local`
- 容器内用户：`10001:10001`（非 root）
- 唯一入口：`8081`（容器内；本文只把它发布到宿主 loopback）
- 持久化：卷挂到 `/var/lib/peri-sandbox`（workspace、`HOME`、绑定表）
- 运行栈：Bun（`Bun.serve`）+ Peri 二进制 + SRT/bwrap

## 加载镜像

```bash
docker load -i peri-sandbox.tar
docker images peri-sandbox:local
```

## 运行

服务只应在受信任的网络内运行：容器网络，或仅绑定宿主的 loopback。下面的命令给出
最小可用配置：

```bash
docker volume create peri-sandbox-data

# 只生成一次；后续命令、docker restart 与重建容器都复用它。
export PERI_SWARM_BUN_TOKEN="$(openssl rand -hex 32)"

docker run -d --name peri-sandbox \
  -e PERI_SWARM_BUN_BIND=0.0.0.0:8081 \
  -e PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK=1 \
  -e PERI_SWARM_BUN_TOKEN="$PERI_SWARM_BUN_TOKEN" \
  -p 127.0.0.1:8081:8081 \
  -v peri-sandbox-data:/var/lib/peri-sandbox \
  --security-opt seccomp=unconfined \
  --security-opt systempaths=unconfined \
  --security-opt no-new-privileges:true \
  peri-sandbox:local
```

`PERI_SWARM_BUN_TOKEN` 只生成一次并 `export`。后面的管理 API 与 MCP `curl` 都读这个
变量；不要在 `docker run` 参数里内联生成，否则当前 shell 没有值，照抄后续示例会得到
`401 unauthorized`。`docker restart` 复用容器已有的环境变量；`docker rm` 后重建容器
必须传入同一个值，否则旧客户端的 Bearer 会失效。需要跨 shell 复用时，写入 `0600`
文件再读回：

```bash
(umask 077; printf '%s\n' "$PERI_SWARM_BUN_TOKEN" > peri-sandbox.token)
chmod 600 peri-sandbox.token
export PERI_SWARM_BUN_TOKEN="$(cat peri-sandbox.token)"
```

不要把 token 文件提交到仓库或打进镜像。

镜像内已经固定了这些值，不需要重复传入：

| 变量 | 镜像默认值 | 说明 |
| --- | --- | --- |
| `HOME` | `/var/lib/peri-sandbox` | 必须在持久卷里，否则重启后沙箱身份与工具配置会丢 |
| `PERI_PATH` | `/usr/local/bin/peri` | MCP server 二进制 |
| `PERI_SANDBOX_PROVIDER` | `process-group` | 容器内没有 systemd user manager，必须用进程组 provider |
| `PERI_SWARM_SANDBOXES_ROOT` | `/var/lib/peri-sandbox/s` | 沙箱根；单字母是刻意选择，见「路径长度」 |

必须自己提供的只有两项：

- `PERI_SWARM_BUN_TOKEN`：管理 API 与 MCP 代理共用的 Bearer。非 loopback 绑定时，
  它必须非空，否则服务启动即失败。
- `PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK=1`：显式承认非 loopback 绑定。绑定
  `0.0.0.0` 或容器网络地址时缺一不可。

`--security-opt` 的前两项在 OrbStack/Docker 上实测必需，不是可选项：

- `seccomp=unconfined`：bwrap 需要 `unshare(CLONE_NEWUSER)`，默认 seccomp 会拒绝；
- `systempaths=unconfined`：SRT 在 PID 命名空间里挂载新的 `/proc`，Docker 默认的
  masked paths 会让这次 mount 返回 EPERM（`bwrap: Can't mount proc on /proc`）。

`no-new-privileges:true` 是额外加固：A/B 实测去掉后 Bash 仍可运行，但保留它没有额外
使用成本。

这不是 `--privileged`，也不需要 `SYS_ADMIN`。不要为了省事换成 privileged。

### 端口发布

上面的主命令已经用 `-p 127.0.0.1:8081:8081` 把容器内的 `8081` 发布到宿主 loopback。
本文后续的 `curl` 都走这个地址，管理 API 返回的 `mcpUrl` 也按它生成。这条端口映射
只用于本机调试：Compose 或其他容器网络内的调用方不经过宿主端口，把地址换成服务名
（例如 `http://peri-sandbox:8081`）。

不需要宿主调试时删掉 `-p` 即可，容器网络内的服务发现与调用不受影响。不要发布到
`0.0.0.0`：服务本身只有一层 Bearer，TLS 与更强鉴权应由更外层入口负责。

## 健康检查

`/healthz` 不需要 Bearer，也不触碰任何沙箱状态。宿主上通过发布的 loopback 端口检查：

```bash
curl -fsS http://127.0.0.1:8081/healthz
# {"status":"ok"}
```

容器内直接检查（不依赖 `-p`）：

```bash
docker exec peri-sandbox curl -fsS http://127.0.0.1:8081/healthz
# {"status":"ok"}
```

镜像自带 `HEALTHCHECK`，Compose 之类的编排器会直接看到 healthy。

## 管理 API

以下请求都需要 `Authorization: Bearer $PERI_SWARM_BUN_TOKEN`。示例按宿主机上的
`127.0.0.1:8081`（主命令发布的 loopback 端口）书写；在 Compose 或其他容器网络内，
把基址换成服务名 `http://peri-sandbox:8081`。

### 预留环境

```bash
curl -sS -X POST http://127.0.0.1:8081/v1/sandboxes \
  -H "Authorization: Bearer $PERI_SWARM_BUN_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"logicalEnvId":"env_demo","lazy":true}'
```

返回：

```json
{"sandbox":{"logicalEnvId":"env_demo","sandboxId":"sbx_<32hex>",
 "state":"reserved","runId":null,
 "workspacePath":"/var/lib/peri-sandbox/s/sbx_<32hex>/workspace",
 "mcpUrl":"http://127.0.0.1:8081/sandboxes/env_demo/mcp",
 "lastUsedAt":"...","lastError":null,"providerVersion":null}}
```

`mcpUrl` 由这次请求的 `Host` 生成：从宿主用 `127.0.0.1:8081` 请求就得到宿主地址；
从 Compose 网络用 `peri-sandbox:8081` 请求就得到服务名地址。预留给哪个网络的客户端用，
就按哪个基址请求。

- `lazy:true` 只分配身份、`workspacePath` 和 MCP 路径，不创建目录，也不启动 SRT。
  `<sandboxesRoot>/<sandboxId>/{workspace,home}` 在第一次 `tools/call` 拉起进程时才创建。
  可以用退出码观察：

  ```bash
  # 刚预留：目录不存在，退出码 1
  docker exec peri-sandbox test -d /var/lib/peri-sandbox/s/<sandboxId>/workspace; echo $?
  # 第一次 tools/call 之后：退出码 0
  docker exec peri-sandbox test -d /var/lib/peri-sandbox/s/<sandboxId>/workspace; echo $?
  ```
- 同一个 `logicalEnvId` 再次 POST 会复用原 `sandboxId` 与 workspace；这是重启后
  恢复的手段。
- `logicalEnvId` 只允许 `[A-Za-z0-9][A-Za-z0-9._-]{0,127}`。

### 观察状态

```bash
curl -sS http://127.0.0.1:8081/v1/sandboxes/env_demo \
  -H "Authorization: Bearer $PERI_SWARM_BUN_TOKEN"
```

`state` 取值：`reserved`、`starting`、`ready`、`stopping`、`stopped`、`failed`。
不存在的环境返回 `404 sandbox_not_found`。

启动失败会把环境置为 `failed`。清理能确认时 API 返回 `502 start_failed`，并释放该沙箱的
workspace 锁，因此可以直接用同一 `logicalEnvId` 再 `POST` 一次重新预留并重试，不需要先
`DELETE`；清理无法确认时返回 `500 stop_incomplete` 并保留锁（说明失败进程可能仍在运行）。
服务不会自动重试。失败根因仍只出现在服务日志里（`docker logs <容器名>`）。

### 关闭并清理

```bash
# 只停进程，保留 workspace 与绑定
curl -sS -X DELETE http://127.0.0.1:8081/v1/sandboxes/env_demo \
  -H "Authorization: Bearer $PERI_SWARM_BUN_TOKEN"

# 连 workspace、HOME 与绑定一起删除，不可恢复
curl -sS -X DELETE "http://127.0.0.1:8081/v1/sandboxes/env_demo?deleteData=true" \
  -H "Authorization: Bearer $PERI_SWARM_BUN_TOKEN"
```

`deleteData=true` 的成功响应：

```json
{"logicalEnvId":"env_demo","closed":true,"deletedData":true}
```

`closed` 表示这次是否停掉了一个运行中的进程，`deletedData` 表示这次是否执行了数据删除。
不带 `deleteData` 时响应形状相同，`deletedData` 为 `false`。从未启动过的预留环境会返回
`closed:false`、`deletedData:true`。

## MCP 代理

agent 的工具入口是：

```text
POST http://127.0.0.1:8081/sandboxes/{logicalEnvId}/mcp
```

这里沿用了宿主调试基址，依赖主命令的 `-p 127.0.0.1:8081:8081`。在 Compose 或其他
容器网络内，把 `127.0.0.1:8081` 换成服务名 `peri-sandbox:8081`；管理 API 返回的
`mcpUrl` 由那次请求的 `Host` 生成，在容器里照抄宿主地址会指向容器自己，连不到服务。

代理会剥掉 outer `Authorization`（以及 `Host`/`Origin`），换成该沙箱进程的内层
token；工具进程在 `<sandboxesRoot>/<sandboxId>/workspace` 内执行。客户端只需要持有
outer Bearer，永远看不到内层 token。

协议版本 `2026-07-28` 对请求有额外要求，手写客户端时最容易漏掉：

1. `MCP-Protocol-Version: 2026-07-28`；
2. `Accept: application/json, text/event-stream`；
3. 每个请求的 `params._meta` 必须带信封键：
   ```json
   "_meta": {
     "io.modelcontextprotocol/protocolVersion": "2026-07-28",
     "io.modelcontextprotocol/clientCapabilities": {}
   }
   ```
4. 每个请求必须带与 body 一致的 `Mcp-Method` 头（`initialize`、`tools/list`、
   `tools/call` …）；`tools/call` 还要带 `Mcp-Name: <tool>`。

标准 MCP 客户端会先握手。冷态的 `initialize` 由快照直接回答，不需要先启动沙箱，
完整请求如下：

```bash
curl -sS -X POST http://127.0.0.1:8081/sandboxes/env_demo/mcp \
  -H "Authorization: Bearer $PERI_SWARM_BUN_TOKEN" \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -H 'MCP-Protocol-Version: 2026-07-28' \
  -H 'Mcp-Method: initialize' \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                 "io.modelcontextprotocol/clientCapabilities":{}},
        "protocolVersion":"2026-07-28",
        "capabilities":{},
        "clientInfo":{"name":"curl-demo","version":"0.0.1"}}}'
```

响应形如（`_meta` 里省略了诊断字段）：

```json
{"jsonrpc":"2.0","id":1,"result":{
  "protocolVersion":"2026-07-28",
  "capabilities":{"tools":{"listChanged":false}},
  "serverInfo":{"name":"peri","version":"0.2.0"},
  "_meta":{"peri.swarmColdSnapshot":true}}}
```

`initialize` 是否是调用其它方法的强制前置由 MCP 协议与客户端决定；本文只按标准客户端的
顺序演示，不把代理层写成会额外强制握手。`notifications/initialized` 这类通知返回 `202`，
同样不会拉起沙箱。

一个完整的 Bash 调用：

```bash
curl -sS -X POST http://127.0.0.1:8081/sandboxes/env_demo/mcp \
  -H "Authorization: Bearer $PERI_SWARM_BUN_TOKEN" \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -H 'MCP-Protocol-Version: 2026-07-28' \
  -H 'Mcp-Method: tools/call' -H 'Mcp-Name: Bash' \
  -d '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
        "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                 "io.modelcontextprotocol/clientCapabilities":{}},
        "name":"Bash","arguments":{"command":"pwd; id -u; echo ok > marker.txt"}}}'
```

`initialize` 与 `tools/list` 在沙箱未启动时由冷快照回答（响应 `_meta` 带
`peri.swarmColdSnapshot: true`）；第一个 `tools/call` 才启动真实进程。`GET`
（SSE 流）在冷态返回 `405 sandbox_cold`，避免为一条空闲流启动整个沙箱。

## 持久化与重启

卷内布局：

```text
/var/lib/peri-sandbox/
├── s/
│   ├── bindings.json                      # logicalEnvId → sandboxId，0600
│   └── sbx_<32hex>/
│       ├── workspace/                     # 工具唯一可写的项目目录
│       └── home/                          # 该沙箱的 HOME、TMPDIR、git template
└── ...
```

- 容器重启（或崩溃）只停止 SRT/Peri 进程，`bindings.json` 与两个目录都在卷里。
  重启后 `GET /v1/sandboxes/env_demo` 返回 `state=stopped`、`mcpUrl=null`，
  `runId` 仍是上一次运行的值；代理请求返回 `404 sandbox_not_found`，**不会**隐式重启：

  ```json
  {"sandbox":{"logicalEnvId":"env_demo","sandboxId":"sbx_<32hex>",
   "state":"stopped","runId":"run_<24hex>",
   "workspacePath":"/var/lib/peri-sandbox/s/sbx_<32hex>/workspace",
   "mcpUrl":null,"lastUsedAt":"...","lastError":null,"providerVersion":null}}
  ```

- 恢复：用同一 `logicalEnvId` 再 POST 一次 `/v1/sandboxes`，返回
  `state=reserved`、`runId=null`、同一个 `sandboxId` 与 `workspacePath`；
  下一次 `tools/call` 再拉起进程。

  ```json
  {"sandbox":{"logicalEnvId":"env_demo","sandboxId":"sbx_<32hex>",
   "state":"reserved","runId":null,
   "workspacePath":"/var/lib/peri-sandbox/s/sbx_<32hex>/workspace",
   "mcpUrl":"http://127.0.0.1:8081/sandboxes/env_demo/mcp",
   "lastUsedAt":"...","lastError":null,"providerVersion":null}}
  ```
- `PERI_SWARM_IDLE_MS`（默认 `1800000`，即 30 分钟；`0` 关闭）内没有任何代理请求
  的进程会被回收。回收只停进程，不删工作区、不删绑定。

### 路径长度

沙箱根目录故意使用单字母 `s`。SRT 把代理 socket 放在
`<sandbox home>/tmp`，AF_UNIX 路径上限是 108 字节；写成
`/var/lib/peri-sandbox/sandboxes` 时实测路径到 111 字节，启动以
“Failed to create bridge sockets” 失败。不要把它改回长路径。

## 安全边界

- 只有 `8081` 一个入口；管理 API 与 MCP 代理共用同一个 Bearer，`/healthz` 例外。
- 工具进程以非 root 的 `10001` 运行，SRT 再叠加 bwrap 的文件系统与网络策略。
- 外层 Bearer 不进入沙箱进程；每个沙箱的内层 token 只在 Bun 进程内存里。
- 日志只打印 `auth: true|false`，不打印 token 值。

## 已知限制

| 限制 | 说明 |
| --- | --- |
| 单副本 | bindings、进程组与内层 token 都是进程内状态；两个实例写同一个卷会破坏归属 |
| 无 cgroup 硬限制 | 进程组 provider 不实现 `MemoryMax`/`TasksMax`/`CPUQuota`；需要硬限制时用宿主侧配额 |
| 共享 `/tmp` 可见性 | Linux 策略允许读 `/tmp`、写 `/tmp/claude`；同容器内的沙箱共享该路径的可见性 |
| 无自动恢复 | 容器重启后需要调用方重新 POST 预留；没有后台自动拉起 |

## 清理

```bash
docker rm -f peri-sandbox
docker volume rm peri-sandbox-data   # 同时删除所有 workspace，不可恢复
```
