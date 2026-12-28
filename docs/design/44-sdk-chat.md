# 宿主 SDK 的 Chat 与 Session

> 状态：现行设计。`@peri-code/sdk` 是仓库内的 ACP/Chat 宿主 SDK；仓内支持本地构建，SDK 的 npm 发布工作流已移除。调用 Swarm 托管 HTTP 接口使用 OpenAI SDK。两者的生命周期和接口独立。[SDK 接入说明](../../npm-packages/@peri-sdk/README.md) · [Swarm](60-swarm-host.md)

应用向 SDK 提供 ACP transport、Store 与路由，用 Chat 接收用户动作，用事实流形成只读视图。运行模型、调用工具、持久化 Session 的职责在 Peri。宿主可以采用进程、容器或已有的托管 transport，不必依赖特定 actor 平台。

## 谁持有哪个生命周期

| 对象 | 责任 |
| --- | --- |
| `ChatManager` | 持有部署级 Store、machineId、句柄目录与归属协调。同步登记 Chat，shutdown 时关闭新准入并结算在途绑定。 |
| `ChatService` | 管单 Chat 的动作、绑定代次和事实日志。创建句柄时不启动 ACP；首次新建或切换 Session 才激活后端。 |
| `PeriInstance` | 内部对象，按激活创建 transport，执行 ACP 交互、队列、历史与载荷操作。 |
| `ChatView` / `ChatReplica` | 前者将一代绑定的事实投影到 Yjs，后者作为浏览器只读副本消费快照和增量；物理连接与鉴权归应用。 |

Manager 可服务多个工作区。每次 `createChat` 提供自己的 `workspace` 与 `agent`，SDK 从绝对 `runtimePath` 派生 cwd；`hostPath` 对远程环境可省略。单 Chat 不可覆盖 Store 的 `storage` 或 `machineId`。会话参数按整份覆盖默认值；激活已存 Session 时读取其持久 cwd，并验证仍在同一工作区。[绑定与装配](../../npm-packages/@peri-sdk/src/chat)

## ACP v2 连接

每次激活先用 `initialize` 发送版本 2、`info` 和 `capabilities`。SDK 依赖 Peri 的队列、历史和事件扩展，声明 `peri.eventSchema: 2`，只有宿主选择版本 2 且在 `capabilities._meta` 回显 `"peri.extensions": true` 与 `"peri.eventSchema": 2` 后才进入会话；回显缺失或不符时本地显式失败，不尝试降级。[握手实现](../../npm-packages/@peri-sdk/src/agent/acp-handshake.ts) · [启动测试](../../npm-packages/@peri-sdk/test/session-start-cleanup.test.ts)

新会话调用 `session/new`。恢复时用 `session/resume` 发送持久 cwd、`replayFrom: { type: "start" }` 和本次 `loadGeneration`。SDK 在成功响应前暂存带有匹配代次的回放，失败时丢弃。首屏返回的 `snapshotToken` 与 `nextCursor` 绑定浏览窗口，后续用 `_peri/history/read` 读取更早的历史。翻页不触发会话装配。[分页测试](../../npm-packages/@peri-sdk/tests/history-pagination.test.ts)

工具以 `tool_call_update` 按 `toolCallId` 创建和更新，审批从 `subject.toolCall` 取得同一身份。计划读取 `plan_update.plan` 的条目，模式和模型从 `configOptions` 的 `configId` 派生。选择项通过 `session/set_config_option` 发送 `type: "id"` 与所选值。

## 用户动作与停止证明

`send` 的 accepted 表示输入被接收，后续投递回执才表示 Peri 已接手。只有在 `state_update` 的 `running` 通知上收到 `peri.runKind`（`queued`、`execution` 或 `continuation`）与请求 ID、代次时才登记本次执行。无元数据的 `running` 只表示交互结束后继续运行。取消的 requested 表示已写出 `session/cancel` 通知。仅 `queued` 执行在 `_meta` 附上 `peri.requestId` 和 `peri.generation`，由宿主核对。`execution` 未注册队列票据，按会话取消。一次 Attempt 结束由 `session/update` 下带 `stopReason` 的 `state_update` 空闲通知确认，`_meta["peri.requestId"]` 用于识别迟到通知；`turn:<serial>` 是 SDK 视图分段的保留名，不是 Swarm 权威 Turn。动作失败需区分明确拒绝与结果未知；后一种不能自动重试。待决输入、在途 Attempt、交互或清理未确认时，旧绑定继续占有执行位置。

**现行**（D2/D4）：`initialize` 声明 `peri.eventSchema: 2` 并校验服务端回显（缺失或不为 `2` 时本地显式失败）；`runKind` 白名单含 `continuation`；状态解码消费 `step_committed` / `attempt_suspended`（`attempt_id` 为真实 AttemptId，`suspendedTurnId` 的值取该 AttemptId）；视图名 `TurnDone` / `TurnInterrupted` / `TurnSuspended` 与 `turn:<serial>` 保留。

Manager 使用 `ownership:<base64url(sessionId)>` 记录 owner。KV 协议是读后写，跨进程并非 CAS；部署必须让同一 Session 的绑定串行进入同一个 owner。没有 TTL 续租，只有在旧实例被确认停止或已隔离后才能清理孤立标记。关闭超时时保留 ownership、索引与待清理资源，不发布 closed，可重试。关闭逻辑 transport 成功的意义由宿主 adapter 的停止契约决定。[归属实现](../../npm-packages/@peri-sdk/src/chat/ownership.ts) · [关闭测试](../../npm-packages/@peri-sdk/tests/chat-close-bounded.test.ts)

## 视图与扩展入口

每次换绑产生新一代事实与独立投影，旧代次不能写入当前视图。晚加入者可从事实日志构建视图，断线用 HELLO/SNAPSHOT/UPDATE/ACK 续读；未就绪或版本不支持分别可见。浏览器断线不会取消后端执行。原始会话内容的访问控制由发布通道执行，持久历史由 Peri Store 提供。[事实与同步](../../npm-packages/@peri-sdk/src/view)

| 入口 | 适用范围 |
| --- | --- |
| 主入口、`/portable` | Chat 控制面；portable 另导出可由嵌入方驱动的执行准入核心，仍依赖 Node 能力。 |
| `/view` | 浏览器只读副本、载荷与同步协议。 |
| `/sandbox` | 宿主显式注入 adapter。随 SDK 提供的 `createPeriSandboxAdapter()` 启动 [Rust 本地实例](67-sandbox-instance.md)。manager 按 sandbox ID 管理实例，handle 给出工作区引用与 MCP descriptor，调用方决定附着哪些会话。 |
| `/observe`、`/openui` 及其子入口 | 宿主观测接口与展示组件，按需引入。 |

同一 sandbox ID 的重复启动必须与已有选项相容，冲突显式失败。SDK 不打包沙箱二进制。实际公开导出与支持端以 [包清单](../../npm-packages/@peri-sdk/package.json) 和 [代码索引](../code-index/peri-ts-sdk.md) 为准。

[返回 40 ACP 连接与会话协议](40-acp-protocol.md) · [设计目录](README.md)
