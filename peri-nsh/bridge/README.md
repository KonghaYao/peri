# NSH 本机服务与 Swarm Mini

Web 和原生桌面共用一个只监听 `127.0.0.1` 的 Node.js 22+ 服务。它负责启动 Mini、检查网关和转发会话操作。Mini 的部署密钥只在服务端使用。工作台面向可信的单用户电脑，请勿把端口转发到其他主机。

## 从源码启动

使用托管模式时，先按 [Mini 本机运行指南](../../docs/reference/swarm-mini.md) 准备 `peri-swarm`、本机模型配置和平台依赖。在仓库根目录执行 `mise -E mini install --locked` 安装 PGBoxDB 和 Sandbox，再执行 `mise -E mini run mini preflight` 检查环境。独立运行的 Mini 可按[外接说明](#接入独立运行的-mini)直接连接。

以下命令在 `peri-nsh/` 执行。网页和桌面任选一种。

```sh
nsh package --target web
mise -E mini exec -- node bridge/server.mjs --cwd /absolute/path/to/project
```

```sh
mise -E mini exec -- node scripts/desktop.mjs --cwd /absolute/path/to/project
```

网页打开终端显示的地址，默认是 `http://127.0.0.1:49168/`。桌面启动器优先使用完整桌面包里的原生程序。源码版在客户端目录运行 PATH 中的 NSH 0.9.0。macOS 打包目录中的 `Peri.command` 会验签并启动服务和应用。

网页和桌面首次连接都要输入终端显示的本次配对码，桌面还需填写服务端口。配对码只在标准错误输出接入交互终端时打印，每次启动都会更换。关闭启动器打开的桌面窗口，或在终端按 Ctrl+C，会关闭本机服务并等待自己启动的 Mini 排空。

### 托管与复用

默认调用仓库的 `scripts/mini.py up`，用 `PERI_MINI_DATA` 指定状态目录，默认是 `~/.local/state/peri-mini`。Mini 的目录锁决定是否已经有可复用的实例。只有在 supervisor 报告就绪、`/healthz` 正常且受保护的会话接口通过鉴权后，工作台才接受请求。

本机服务只向自己的前台子进程发送关闭信号，保留原有实例、数据库和用户文件。主管进程因信号退出、返回非零状态或排空超时均视为关闭失败。若复用的实例退出或替换，请重启本机服务。多个工作台复用同一实例时，最先启动它的工作台退出会使其他工作台失去连接。需要独立生命周期时请使用下节的接入方式。

### 接入独立运行的 Mini

建议使用与工作台同一版本的 Mini。启动时的健康检查和会话列表请求不验证停止功能。网关必须支持带 `turn_id` 的 `agent.session.input.cancel`；如果停止请求被拒绝，先核对目标回合和服务版本，不要改发无目标的取消请求。只有收到目标回合的取消终态才表示已取消。

在运行本机服务的终端设置以下两个环境变量。地址只能是本机 IPv4 回环上的 HTTP 端口。服务会验证密钥和网关协议，连接失败不会另起实例。

```sh
export PERI_NSH_MINI_URL=http://127.0.0.1:8080
read -rs -p 'Mini API key ' PERI_SWARM_API_KEY
export PERI_SWARM_API_KEY
node bridge/server.mjs --cwd /absolute/path/to/project
unset PERI_SWARM_API_KEY PERI_NSH_MINI_URL
```

以上示例使用 Bash。桌面可将启动命令换为 `node scripts/desktop.mjs --cwd /absolute/path/to/project`。Windows 需接入独立运行的 Mini。不要将部署密钥填入桌面配对栏、网页、URL 或启动命令行。

## 启动参数

| 参数 | 作用 |
| --- | --- |
| `--cwd DIR` | 从真实路径派生会话分区，默认取当前目录。 |
| `--port PORT` | 选择工作台端口，0 表示自动选择。 |
| `--offline` | 仅供托管模式兼容旧命令。Mini 始终使用预装依赖。要让 mise 离线运行，另设 `MISE_OFFLINE=1`。 |
| `--dist DIR` | 网页资源目录，默认 `.nsh/out/Peri/`。只指定可信的打包产物。 |
| `--desktop EXE` | 在 `bridge/server.mjs` 启动时固定桌面程序，网页只能请求打开该程序。 |
| `--launch` | 搭配 `--desktop` 在服务就绪后启动桌面端，退出时关闭服务。 |

服务按规范化工作目录的 SHA-256 值过滤会话，并核对会话标识和元数据。新建会话使用 Mini 的 `environment.type = "none"`。**`--cwd` 只标识工作台分区，不会挂载或同步本机项目文件。** 实际文件和命令执行位置由 Mini 管理。不同分区的会话无法通过本机接口交叉读取或写入。

## 本机接口

统一使用 POST 和 `Content-Type: application/json`。无参数时传 `{}`。所有 API 首次配对都要提供 `Authorization: Bearer <本次配对码>`，包括 `/api/info`。网页还须来自本机服务同源并发送 `X-Peri-Client: nsh-1`。网页配对成功后，`/api/info` 在 `X-Peri-Web-Session` 响应头返回本次启动专用的 Web 令牌。后续网页请求可把它用作 Bearer 凭据，原生请求继续使用配对码。网页仅在当前标签页的 `sessionStorage` 暂存令牌，不保存原配对码。

先请求 `/api/info` 核对工作目录，后续请求携带 `X-Peri-Instance: <instanceId>`。服务重启会更换实例标识。HTTP 409 表示请求冲突或绑定过期，先核对服务和会话，不要自动重发草稿或审批。

| 路径 | 请求与结果 |
| --- | --- |
| `/api/info` | 返回 `cwd`、`version`、`instanceId`、`desktop`、`dotSessionId`、`backend: "mini"` 和 `miniMode`。后者为 `managed`（含复用）或 `external`。 |
| `/api/list` | 可传 `cursor`，列出当前工作目录分区内的会话。每页重新核对并返回 `dotSessionId`。 |
| `/api/prepare` | 新建可传 `title` 和 `model`，后者为至多 256 字节的提供方模型 ID。省略即用默认模型。重试新建时沿用 `Idempotency-Key` 请求头（13 位毫秒时间戳、连字符和小写 UUID）。恢复会话只传 `sessionId`。 |
| `/api/load` | 只传 `sessionId` 读取最新一页及活动回合。用返回的 `older` 或 `newer` 作为下一次的 `cursor`，读取相邻完整回合。消息按时间正序返回，消息中的 `turnId` 标识所属回合，用于翻页时对齐实时消息。没有该方向的游标即到边界。 |
| `/api/search` | 传 `sessionId`、`query` 和从零开始的 `index`。按消息统计，不区分大小写。返回目标页、命中总数 `total`、实际序号 `index`、页内行号 `focus`。无结果时消息为空且 `focus = -1`。若仅工具预览外有匹配，会附上最多 180 个字符的 `excerpt`。 |
| `/api/contains` | 传 `sessionId` 和 `query`，返回 `sessionId` 和布尔值 `matched`，用于跨会话查找。 |
| `/api/export` | 传 `sessionId`，按需返回完整的消息投影，保留工具预览的长度上限。 |
| `/api/dot` | 获取当前分区的 dot 会话。首次打开时创建，已有会话失效时重新创建并标记 `recovered`。 |
| `/api/tools` | 传 `sessionId` 读取该会话的工具信息。 |
| `/api/send` | 传 `turnId`、`sessionId` 和非空 `text`，返回 NDJSON。按 Mini 持久化的 UTF-8 JSON 计算，含文本转义、角色和输入 UUID，最多 1 MiB。 |
| `/api/resume` | 传 `sessionId` 和历史中的活动 `turnId` 继续读取回合，不重复提交输入。若旧输入超过 Mini 的存储上限，网关仍按根消息的稳定 ID 归属回复与工具记录，无法还原已截断的正文。 |
| `/api/cancel` | 传 `turnId` 请求取消。桥将当前读取的 Mini 回合 ID 作为 `turn_id` 交给网关核对，目标已变化时返回 409。结果以后续回合终态为准。 |
| `/api/permission` | 传 `turnId`、`requestId` 和 `optionId`（`approve` 或 `deny`）。 |
| `/api/answer` | 传 `turnId`、`requestId` 和 `action`。选择 `accept` 时带上按问题 ID 组织的 `content`，值为字符串或字符串数组。选择 `decline`、`cancel` 时省略 `content`。 |
| `/api/desktop` | 打开启动时指定的程序，不接受命令、路径或额外参数。 |

每次读取均核对工作台归属。历史游标绑定当前服务实例、会话和方向，重启后请重新打开会话。常规页以 64 个上游条目为目标，多读一个条目判断边界。跨页的单个超长回合会读完再返回。多帧条目触发 `items_scan_limit` 时，在同一位置缩小上游页重试一次。

搜索词去除首尾空白后须非空，原文长度不超过 4096。首次搜索在 Node 服务内读取官方条目和回合，索引消息正文、思考摘要、计划和工具内容。仅缓存可核对版本的空闲会话，每次命中前重查会话状态及版本。每个服务最多保留四份索引，总估算预算 16 MiB，60 秒过期。超额查询改为分批扫描，保留命中附近的回合，不缓存残缺索引。连接中断时取消上游请求。

`turnId` 使用 1 至 128 个 ASCII 字母、数字、下划线或连字符。单个工作台同时只读取一个前台回合，期间仍可查看会话列表、其他会话的历史和工具，也可提交审批、回答或取消。流按换行分帧，处理 `done` 或 `error` 后结束。网络中断只会停止本地读取，重新载入会话后可通过 `resume` 追赶。

创建会话时取消发送会中止上游请求，Mini 已提交的会话仍保留。在当前窗口重试同一份未修改的草稿时复用创建标识。关闭工具面板的请求也会中止上游历史扫描。

发送结果不明时，失败草稿保留原 `turnId` 和会话、完整输入的摘要。再次发送相同内容时 Mini 通过原键查找已有回执，已接受的回合返回带 `existing: true` 的 `session` 帧。更换会话、改动输入、收到明确拒绝（`INPUT_REJECTED`）或回合执行失败（`TURN_FAILED`）后再次发送会生成新键。停止请求失败时继续读取原回合，直到收到终态或超时。

桥按 UTF-8 字节增量读取 Mini 的 SSE，单帧含分隔符最多 4 MiB。单行同样受此上限约束。收到超限帧、无效 JSON 或错误的数据结构时，桥通过协议错误结束读取，避免把格式错误当作断线反复重连。

dot 标识按规范化工作目录保存在 `$XDG_CONFIG_HOME/peri-nsh/workspaces.json`，默认 `~/.config/peri-nsh/workspaces.json`，权限为 0600。同一目录的首次创建由跨进程锁串行化，其他目录只在提交配置时共用写入锁。锁由进程号和随机标识共同标记，确认原进程退出后只移除该标记。创建前在配置目录暂存本次创建标识，写入失败或进程中断后重试仍使用同一 Mini 会话。

配置损坏时保留原文件。映射不可读或新标识尚未提交时，`/api/info` 和 `/api/list` 返回 `dotUnavailable: true`。工作台保留已归属的会话，暂停自动导入。打开 dot 可查看错误或重试创建，修复后刷新会话列表即可恢复导入。

## 代码入口

- [server.mjs](server.mjs) 组装服务和命令行入口。[mini.mjs](mini.mjs) 管理 Mini 进程与连接，[dot.mjs](dot.mjs) 维护工作目录到助手会话的映射。
- [http/](http/) 负责请求校验、静态文件与前台回合的独占和释放。
- [managed/transport.mjs](managed/transport.mjs) 组合 Managed Agents 客户端、会话操作、历史分页和事件流。[projection.mjs](managed/projection.mjs) 把上游数据转换为工作台消息。
- [errors.mjs](errors.mjs) 统一错误类型、脱敏和对外错误码。输入大小限制与界面共用 [input-size.mjs](../shared/input-size.mjs)。

## 验证

```sh
npm run test:node
```

生命周期测试使用隔离的临时目录、真实子进程和模拟网关，不启动个人数据库。托管模式出错时在仓库根目录检查 `mise -E mini run mini status` 和 `mise -E mini run mini logs`。
