# ACP 协议与会话边界

> 状态：现行设计。适用于 TUI、进程内客户端与默认 stdio 宿主。可选的 [ACP v2 stdio 预览](41-acp-stdio-preview.md) 另行协商。

ACP 让客户端提交意图、观察 Agent 和回答交互。Host 管理连接、会话装配和请求路由，Agent 通过 mailbox 执行，持久化服务保存历史。打开一个只读历史窗口不会启动任务。方法注册、wire 类型及事件映射分别见[请求路由](../../peri-acp/src/host/requests/request_dispatch.rs)、[协议契约](../../peri-acp-types/src/lib.rs)和[事件出口](../../peri-acp/src/event/)。

## 1. 连接与能力

`initialize` 协商协议版本与能力。扩展只能按各自的协商契约调用。例如历史窗口和 MCP 运行控制在发起连接上检查能力，重连后需重新协商。会话工作区查询使用 Host 的有效 capabilities。能力声明说明操作是否可用，部署侧仍负责连接与会话访问授权。未配置 provider 的默认 stdio 宿主可以完成初始化；会话操作返回 `auth_required` 并提示完成设置。

声明终端认证能力的客户端可获得 `peri-setup` 方法；未配置宿主用 `-32000` 和 `data.reason=auth_required` 指示运行 `peri --setup` 后重连。仅支持 terminal 工具不代表能启动认证向导。显式 `--settings-stdin` 提供无效配置时按启动错误处理。[初始化](../../peri-acp/src/dispatch/init.rs) · [未配置宿主](../../peri-acp/src/host/stdio/auth_required_gate.rs)

传输区分请求、反向请求和通知。请求的 JSON-RPC id 关联唯一响应；`session/cancel` 是通知。慢 prompt、MCP 控制以及独立历史请求通过宿主任务执行，server loop 仍可处理取消和反向交互。协议 id、会话 id、执行 request id、消息 id、工具调用 id 各有生命周期。

## 2.1 会话生命周期

| 操作 | 客户端可以依赖的结果 |
| --- | --- |
| `session/new` / `session/fork` | 成功返回新会话身份。可信宿主可选择允许根会话预留 UUIDv7；身份冲突显式失败。 |
| `session/load` / `session/resume` | 按已保存的绑定装配已有身份。初始 load 的历史交付由协商决定。进入会话时才尝试必要的恢复。 |
| `session/list` / `session/rename` | 列表查询持久会话，显式改名写入标题。自动标题只填允许的空值；浏览历史不生成标题。 |
| `session/close` / `session/delete` | 前者释放运行与连接绑定，后者删除会话树。清理未完成须显式重试 close。 |
| `session/prompt` / `session/cancel` | prompt 返回回合停止原因；取消可绑定 generation 与 requestId，防止迟到取消命中新执行。 |

默认每个连接同时只绑定一个 setup 会话。已绑定 A 时，客户端先成功关闭 A 再切换 B；同一 ID 可以再次 load/resume。并发 setup、未完成关闭及切换冲突均显式返回错误。若宿主已经留下未清理的会话，其错误回执携带 `session_cleanup_incomplete` 和 owner 的 `sessionId`。客户端需用该 id 排空资源。迟到操作只能清理自己创建的 generation。

进入会话的结果可附 `_meta["peri.recovery"]`，报告恢复、复用、跳过与各项失败。阻止执行的损坏、缺失或只读状态仍可展示历史，执行入口返回 `-32017` / `recovery_execution_blocked`。可重试失败等待下次明确进入。恢复沿已记录的 completion target 投递结果，不按 UI 当前选中的父会话推断收件人。另见[会话持久性](17-session-durability.md)和[会话工作区](12-session-storage.md)。

## 3. 历史读取

| 连接协商 | 首屏 | 继续浏览 |
| --- | --- | --- |
| 标准 load / 旧分页 | 标准回放或协商的初始分页，通知可带 load generation | 旧分页以 `session/load` 的顶层 `cursor` 取更早一页 |
| `peri.historyWindowV1` | setup load 抑制回放，客户端另行发 `session/load` 的 `history.open` | 同方法 `history.page/seek`，`session/history/body` 分块读取 |
| `_meta["peri.history"]` V2 | setup load 内嵌 `initial` 首屏及 live boundary | `_peri/history` 的 open/page/seek/body/close |

标准初次 load 在协商 `peri.replay` 时，通过响应与通知的 `_meta.periLoadGeneration` 关联同一次回放；分页能力与该标记独立。回放向客户端投递失败时初次 load 失败。[回放投递契约](../../peri-acp/src/host/requests_unnegotiated_replay_delivery_test.rs)

**V1。** wire 缺省不启用窗口。TUI 的本地 `history-window-v1` 缺省开启，仍需要服务端回显。宿主先区分只读读取再进入 setup。窗口票据绑定持票连接与 session，open 成功才替换旧票。page、seek、body 对 snapshot、结构代次与票据复验。成功 rewind 撤销旧票；不能确认持久化时要求重新读取。提交通知 `peri/history_committed` 和再次 open 的 committed tail 用于核对可释放数据。只读 child history 单独校验祖先关系与读取身份。

**History V2。** TUI `history-v2` 缺省关闭。打开时只声明 `peri.history` 的 `versions: [2]` 和 `requestedProfile: "windowed"`。本地后端能兑现、服务端明确选中后才投入使用；协商失败显式报错。它与 stdio 协议 v2 是两项独立能力。只读请求使用连接递增的 requestKey；同键同参数可重取保留结果，同键不同参冲突。游标绑定窗口；失效锚点给出恢复指示。正文按经授权的 descriptor 及 offset 限量读取，V2 以 base64 返回。客户端从 live boundary 后按序接纳事件；缺号显示缺口。当前不能依赖主动 history-changed 通知，需按请求结果重新打开。[历史契约](../../peri-acp-types/src/history_v2.rs) · [V2 验收及限制](../verification/history-v2-acceptance.md)

## 输入与交互

协商 `peri.userInputQueue` 后，enqueue、dispatch、takeback 和 snapshot 维护同一批输入。队列受理、输入写入 transcript、回合完成分别有自己的事实。普通 enqueue 不打断执行；用户显式发送特定输入时按当前模型或工具阶段交接。[用户输入队列](15-user-input-queue.md)

宿主通过 `session/request_permission` 和 `elicitation/create` 发起反向请求。回答绑定请求身份；拒绝、超时、断连、客户端不支持与真实提交空内容分别处理。放弃在途 elicitation 应取消该请求，使前端有机会结算交互。[交互 Broker](43-interaction-brokers.md)

## 管理操作的作用域

| 用户动作 | 客户端入口与提交条件 |
| --- | --- |
| 切换模型或设置 | 在当前会话通过 `session/set_config_option` 修改已声明的配置项；配置整份替换使用 `session/update_config` 并接受宿主的校验结果。[配置处理](../../peri-acp/src/host/requests/config_options.rs) |
| 安装、开关或移除插件 | `plugin/*` 使用真实安装 scope。user 为缺省；project/local 的路径来自活动会话，不能由请求自报目录或列表中的来源文字任意指定。同名插件按安装记录区分；`marketplace/*` 操作全局市场目录。[插件作用域](../../peri-acp/src/host/requests/plugin.rs) |
| MCP 授权 | `mcp/oauth_start`、`mcp/oauth_callback`、`mcp/oauth_cancel` 在所选会话环境和服务上衔接一次授权；授权完成才可确认凭证写入。注册服务返回 needsAuthorization 时仍需此流程。[OAuth 入口](../../peri-acp/src/host/requests/mcp_oauth.rs) |
| 回退消息和文件 | 协商 `peri.rewind` 后，从 `session/rewind-candidates` 选消息，调用 `session/rewind-preview` 获取范围、文件影响和指纹，再提交 `session/rewind`。历史或选项变化使指纹过期时，重新预览后才能执行。[预览与提交](../../peri-acp/src/dispatch/rewind.rs) |

## 4. 事件目录

标准 `session/update` 承载正文、推理、工具、用量与会话元信息等投影；协商过的 `peri/agent_event` 补充 Agent 生命周期与 Peri 语义。特定兼容通知保留原用途。消息 chunk 复用 messageId，子 Agent 活动保留来源。只有匹配的执行终态能结算对应回合。新增投影应从 producer、mapper、能力门控一直核对到客户端 reducer。[TUI 数据流](50-tui-data-flow.md)

| 通知 | 关联和去向 |
| --- | --- |
| `peri/agent_event` 的 ExecutionStarted | 附带 mailbox generation 和当前 attempt 的 request id；对应终态 `peri/agent_event_done` 只结算该身份。 |
| `peri/agent_activity` / `peri/prediction_ready` | 按各自能力投递活动摘要或输入建议；不参与执行结算。 |
| `peri/systemReminder` | 协商结构化 reminder 的 stdio 客户端接收此通知；其他客户端沿自己的投影处理。 |
| `peri/unstable_event` | 遗留扩展载荷继续按原契约读取，新增 Agent 事件优先使用类型化的标准或 Peri 事件面。 |

客户端插件、MCP、后台任务和 workflow 操作各有作用域。特别是 `mcp/message` 转发 MCP 流量，`peri/mcp/control` 管理服务生命周期，Apps facade 路由应用交互。不可仅通过一种能力的协商推断另一项可用。[MCP 运行控制](42-acp-mcp-control.md) · [MCP 多路复用](25-mcp-app-relay.md) · [会话异步任务](16-session-async-tasks.md)

## 本章专题

- [41 stdio Preview](41-acp-stdio-preview.md)
- [42 会话 MCP 控制](42-acp-mcp-control.md)
- [43 用户审批与提问](43-interaction-brokers.md)
- [44 宿主 SDK](44-sdk-chat.md)

- [45 SDK 部署归属](45-sdk-ownership.md)

[返回设计目录](README.md)
