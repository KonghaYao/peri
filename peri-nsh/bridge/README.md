# 本机 Peri 连接

Web 与桌面端共用一个本机服务。服务从启动参数取得工作目录与可执行文件，按需启动 `peri acp --cwd <目录>`，通过标准输入输出传递 ACP v1 消息。会话、推理和工具执行归 Peri 管理。

## 启动

使用 Node.js 22 或更高版本。先在终端运行 `peri --setup`，确认 Peri 在目标目录可以独立工作。以下命令从客户端根目录运行。

```sh
nsh package --target web
node bridge/server.mjs --cwd /absolute/path/to/project
```

在同一台电脑打开终端打印的地址，默认是 `http://127.0.0.1:49168/`。原生客户端使用本次启动时的桌面配对码。只有标准错误输出连到交互终端时才会打印配对码。停止服务可按 Ctrl+C。

| 参数 | 用途 |
| --- | --- |
| `--cwd` | 工作目录，默认为启动目录。请选择可信目录，Peri 会读取其中的项目配置。 |
| `--peri` | 指定可信的 Peri 可执行文件，默认从 PATH 查找。 |
| `--port` | 指定本机端口。传入 0 可让系统选择可用端口。 |
| `--dist` | 指定打包后的网页目录。默认读取 `.nsh/out/Peri/`，请勿指向项目源码或个人目录。 |
| `--launch` | 搭配 `--desktop`，在服务就绪时启动指定的本机程序。 |
| `--desktop` | 指定桌面客户端可执行文件。“打开桌面应用”只启动这个文件。 |

**仅用于可信的单用户电脑。** 服务只监听 IPv4 回环地址。浏览器的同源约束不能鉴别本机其他程序的身份。请勿向局域网或公网转发此端口。子进程默认继承本机环境和 Peri 配置，发送的消息、附件及选择的来源会进入配置的模型服务。真实运行时的文件权限、审批规则和 MCP 来源由本机 Peri 决定。

## 本机接口

接口统一使用 POST 和 `Content-Type: application/json`，无参数时传 `{}`。浏览器从上述同源网页发起请求。未提供 Origin 的原生请求还须携带 `Authorization: Bearer <配对码>`。

1. 客户端使用 `X-Peri-Client: nsh-1` 请求 `/api/info`，核对 `cwd` 并记住本次启动的随机 `instanceId`。
2. 后续请求同时携带 `X-Peri-Client: nsh-1` 和 `X-Peri-Instance: <instanceId>`。桌面配对码和实例标识分别校验。服务每次启动都会更换这两项值。
3. 实例标识缺失或已过期会返回 HTTP 409。此时须重新连接并确认工作目录，勿自动重发草稿或审批。网页和桌面客户端都必须绑定本次服务实例。

| 路径 | 请求与结果 |
| --- | --- |
| `/api/info` | 返回工作目录实际路径 `cwd`、接口版本 `version`、桌面启动可用性 `desktop`、`instanceId`，以及本目录已保存的 dot 会话 `dotSessionId`（没有时为空字符串）。此操作不会启动 Peri。 |
| `/api/list` | 可传 `cursor`。仅返回工作目录精确匹配的会话。 |
| `/api/prepare` | 传 `sessionId` 直接恢复同一会话（`session/load`），省略则新建空会话。保存返回的 `sessionId`、模型和思考力度选项，后续请求复用同一标识。 |
| `/api/dot` | 无参数。按当前工作目录读取或创建 dot 专用会话，返回 `{sessionId, recovered}`。首次调用新建并立即写入服务端配置；已有标识时以 `session/load` 附着。标识失效（`PERI_SCOPE` 或会话不存在）时新建并返回 `recovered: true`，旧 Peri 会话保留。并发请求共享同一次解析。 |
| `/api/load` | 传 `sessionId` 只读获取历史。返回的 `attached` 表示是否已连接该会话。历史包含用户/助手文本与工具条目文本；不恢复图片二进制或内部推理。 |
| `/api/plugins` | 准备会话后，传入 `sessionId` 获取仅用于本轮的插件选项。同一 ID 合并为一项。网页工作台已不再提供按轮选择入口，此端点保留给其他客户端。 |
| `/api/mcp` | 传入当前活动会话的 `sessionId`，只读返回 Peri `mcp/list` 投影 `{servers: [...]}`。每项含 `name`、`transport`、`connectionStatus`、`oauthStatus`、`activeFlowId`、`toolsCount`、`tools`、`resourcesCount`、`resources`、`subscriptions`、`version`、`connectedAt`、`protocolVersion`、`errorSummary`、`url`、`registry`、`control`。缺少会话或会话未在宿主中打开时返回 HTTP 409 与 `PERI_SESSION`，不会新建会话。`url` 可能包含凭据，只允许返回给界面，不得写入日志。 |
| `/api/installations` | 必传 `sessionId`，获取当前会话可见的安装记录数组，分别列出各安装范围。 |
| `/api/configurePlugin` | 必传 `sessionId`、`id`、`scope` 和布尔值 `enabled`。请求 Peri 写入该范围的开关，确认成功后返回 `{id, enabled, scope}`。 |
| `/api/send` | 传入唯一 `turnId`、`text`，可带 `sessionId`、`model`、`effort`、`images`、`pluginIds`。返回 NDJSON 流。 |
| `/api/permission` | 传入 `turnId`、`requestId` 及用户从本次选项中明确选择的 `optionId`，或传 `null` 放弃审批。过期或重复的回复无效。 |
| `/api/cancel` | 按 `turnId` 停止当前请求。 |
| `/api/desktop` | 启动 `--desktop` 指定的程序。 |

对已经断开的历史会话，`/api/prepare` 直接以同一 `sessionId` 调用 `session/load`，不创建分支、不更换标识。附着后立即设置并校验 `mode=bypass`，发送前再确认；回执不是 Bypass 时拒绝发送。恢复会触发 Peri 的恢复协调器：只有 `work_state=working` 的旧 turn 会被自动续跑，正常收尾的 idle/stopped 会话不会。

## dot 会话配置

dot 的会话标识只保存在服务端文件，不写入浏览器存储或工作区快照。路径为 `$XDG_CONFIG_HOME/peri-nsh/workspaces.json`；未设置或不是绝对路径时使用 `~/.config/peri-nsh/workspaces.json`。文件按 `realpath(cwd)` 分键，只含版本与 dot 标识：

```json
{
  "version": 1,
  "workspaces": {
    "/absolute/project": { "dotSessionId": "..." }
  }
}
```

写入先写同目录临时文件再 `rename`，文件权限为 `0600`，并在写前重新读取以合并其他工作目录的键。文件缺失视为空配置；无法读取、JSON 损坏或结构不符时直接报错，原文件保持不动，不会用新会话覆盖。已保存的 dot 标识由配置信任，`/api/prepare` 与 `/api/load` 直接以 `session/load` 附着，不依赖会话列表——尚未产生消息的空会话不会出现在 `session/list` 中。Peri 中的 dot 会话被删除后，下次打开 dot 会新建会话并提示。

发送请求体上限为 12 MiB，包含 JSON 和 Base64 编码。每轮最多 8 张 PNG、JPEG、WebP 或 GIF 图片，格式为 `{mimeType, data}`，data 为无前缀的 Base64 字符串。文档及文本来源由客户端整理进 `text`。

读取流时按换行符分帧。网络块可能跨越字符或 JSON 边界。先收取 `session` 和 `options`，再处理 `delta` 文本、`tool` 工具卡片、`status` 状态及 `permission` 审批。最终 `done.text` 是完整答复，可用于校对流式结果。`error` 表示失败或取消。未收到终态就断开时，应先重新载入会话核对记录。服务在单次进程内保留最近 4096 个已受理的 `turnId` 用于防重，重启后此记录清空。

## 插件选择与开关

**为下一条消息选择插件**时，使用 `/api/plugins` 返回的 ID。在 `/api/send` 中传 `pluginIds`。同一插件在多个位置安装时，按轮只选择一次。这个操作不改安装设置。

**更改持久设置**时，先调用 `/api/installations`，每项含 `id`、`name`、`description`、`version`、`scope`、`enabled`、`nextEnabled`、`toggleSupported`。只允许为 `toggleSupported: true` 的唯一记录提交更改。客户端应在提交前显示插件、目标状态和影响范围，取得用户明确确认。

| `scope` | 更改范围 |
| --- | --- |
| `user` | 当前用户的 Peri 插件设置，可能影响其他工作目录 |
| `project` | 当前工作目录的项目设置，可能随项目共享 |
| `local` | 当前工作目录的本机设置 |
| `null` | 宿主没有给出可管理的范围，只读 |

服务在写入前重新核对活动会话和安装记录。参数缺失、范围未知或状态类型错误返回 HTTP 400。会话已更换、目标不存在、记录重复、记录只读或已有操作执行时返回 HTTP 409。宿主写入失败或未返回成功确认时，服务返回 HTTP 502。重新打开面板核对状态，勿自动重发设置。

Peri 5.8.0 只列出会话已加载的插件。`enabled` 表示当前加载状态，`nextEnabled` 表示本次连接中由 Peri 确认写入的目标值。更改后需要重启服务并重新连接，再核对加载状态。**禁用后可在重启前撤销。** 重启后已禁用的插件可能从列表消失，此时请在 Peri 设置中重新启用。此接口不安装或卸载插件。

## 适配器边界

- `createTransport({ cwd, command, args, env })` 惰性创建一个子进程。指定 `env` 时完整替换继承环境。可执行文件和参数仅由启动方指定，服务不从消息中接收命令。
- 一个连接同一时间只执行一个操作。额外请求会收到忙碌提示。断线后由下一次明确操作重新建连，绝不自动重发旧消息。若宿主报告 `session_cleanup_incomplete`，先对其指定的会话请求关闭，清理失败则释放连接。
- `load` 只调用 `peri/session_history` 读取已保存的记录，保留当前已连接会话。返回用户和助手文本、助手工具条目与用户图片数量；工具图片只计数。宿主没有协商 `peri.sessionWorkspaceV1` 时明确报错。
- **断开后续聊直接恢复同一会话。** 适配器复刻 `peri -r`：先关闭本连接持有的旧会话，以目标 `sessionId` 调用 `session/load`，不调用 `session/fork`，标识不变。`session/load` 会触发 Peri 的恢复协调器；只有 `work_state=working` 的旧 turn 会被自动续跑。Peri 只接受已附着会话的配置变更，因此适配器在 load 后立即设置 `mode=bypass` 并校验回执；失败时不发送 prompt。
- Peri 5.8.0 的 stdio 入口默认使用 bypass。适配器在新建/恢复会话后设置 Bypass 并验证回执。审批界面应展示工具和输入，只允许本次同意或拒绝。未接入审批、身份不匹配、超时或取消时放弃授权。暂不支持 `elicitation/create` 表单，收到后取消并报告状态。
- 回复正文排除带有子任务来源标记的片段。若 `done.pendingTasks` 为正整数，表示主回复完成时仍有后台任务未结算。
- **切换模型和思考力度会写入 Peri 配置。** 只有传入的选项异于当前值时才请求变更。两项设置分别提交，后一项失败不会撤销前一项。切换本地项目时也应检查默认模型。
- `pluginIds` 需要宿主同时回显输入队列及插件选择能力。管理开关单独使用 `plugin/list` 与 `plugin/toggle`。客户端不会收到宿主返回的安装路径、钩子命令或 MCP 配置。
- 审批上限 120 秒，单轮上限 30 分钟。发送取消通知后最多等待 5 秒，超时会断开连接。停止请求不能撤销已经执行的外部操作。单帧上限 32 MiB，单次回放或回复文本上限 16 MiB，历史最多 32768 条。超限明确报错。

## 验证

前一条命令使用测试进程验证 JSON-RPC 分帧、会话隔离、取消和本机 HTTP 行为。后一条使用指定的真实 Peri 与临时工作目录、独立配置和本机模拟模型，无需个人模型密钥。

```sh
node --test --test-concurrency=1 tests/transport.test.mjs tests/server.test.mjs
PERI_NSH_TEST_BIN=/absolute/path/to/peri node --test --test-concurrency=1 tests/live/adapter.mjs tests/live/bridge.mjs
```
