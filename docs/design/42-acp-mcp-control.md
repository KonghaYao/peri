# ACP MCP 运行控制

> 状态：现行设计。外部客户端经 [ACP](40-acp-protocol.md) 管理已打开会话的 MCP 服务，Agent 从自己的工具目录观察结果。

## 身份和准入

客户端显式协商 `peri.mcpControlV1`，在 `peri/mcp/control` 中提供 sessionId 和 serverName。Host 在发起连接上检查能力，找到该会话的开放环境和 MCP pool。共享环境的父子 Agent 观察同一服务变更，独立环境互不影响。注册及 stop 状态仅在该进程的 pool 中生效；持久配置、会话存储和 OAuth 凭据各有其生命周期。

普通 stdio/HTTP 服务可管理；builtin、WorkspaceRemote、system MCP 与 MCP-over-ACP 条目拒绝 restart/stop。可用动作由 `mcp/list` 中服务自己的 `control` 字段决定。关闭 middleware 或以 bare 模式运行时，运行控制不能重新开放被关闭的能力。能力协商之外，部署负责鉴别连接与会话访问权。[请求准入](../../peri-acp/src/host/requests/mcp_control.rs)

Agent 的配置刷新走本地 pool 服务（`McpClientPool::refresh_server_from_disk`，由 deferred 工具 `DiscoverMCP` 的 `update` 动作调用），复用 `reconcile` 的单实例关闭/排空/启动语义；它不新增 ACP 请求/响应、DTO 或事件，也不改变既有 `peri/mcp/control` 的动作集合。刷新每次生成新的 `operationId`（`refresh:<server>:<attempt>`），直接调用 `reconcile_upsert`，不经过 `reconcile` 入口的 `previous_reconcile` 幂等短路，并覆盖该 server 的 `AppliedReconcile` 记录；因此旧 `reconcile` 的 `operationId` 重试不会返回 `alreadyApplied`，而会按旧目标重新 apply（仍保持单实例）。Agent 刷新只接受 Global/Project 来源，复制并只允许收窄会话策略，受保护来源、`system_mcp`、`McpMiddleware`/`ToolSearch` 关闭边界约束，且只在下一 Reason 边界发布目录（见 [MCP 准入](22-mcp-admission.md)）。`notifications/tools/list_changed` 仍只失效缓存，不触发刷新。

## 请求与结果

| action | 入参和结果 |
| --- | --- |
| `register` | 以新名称注册严格的 stdio 或 HTTP 配置；不覆盖静态或临时同名服务。完成后状态为 connected 或 needsAuthorization。 |
| `restart` | 按目录中稳定名称复用原配置，撤销旧调用权并排空旧实例，然后建立新连接。 |
| `stop` | 撤销新调用、排空关闭、保留配置和 stopped 条目，可重复 stop 或稍后 restart。 |
| `reconcile` | 宿主在配置已提交后，按有效快照协调**单实例**：`upsert`（新增/替换）或 `remove`（卸载）。携带 `operationId`；同 id 成功重试返回 alreadyApplied，不得重选版本。`projectShadowed` 时不停止项目管理的实例。缺依赖保留诊断且不重连；dynamic 仅进入可发现目录；disabled 保持禁用。响应可带 `apply`（outcome / generation / effectiveSource）。不写全局配置，也不向 Agent 开放新的写盘权。 |

HTTP 注册请求示例：

```json
{"sessionId":"s1","action":"register","serverName":"docs","config":{"type":"http","url":"https://example.com/mcp"}}
```

新名称仅允许字母、数字、下划线和连字符，检查规范化冲突及保留名。已有名称按原始字符精确匹配。注册配置要求显式 type，不允许伪造 system 或部署来源。成功响应携带 sessionId、serverName、action 和 status。`needsAuthorization` 只表示等待授权，客户端需另行发起 OAuth。[请求与响应 DTO](../../peri-acp-types/src/mcp_control.rs)

| JSON-RPC code | 处理依据（`data.kind`） |
| --- | --- |
| `-32601` / `-32602` | 能力未协商或输入无效，修正请求后再发。 |
| `-32001` / `-32000` | 会话/服务不存在，或遇到 busy、名称冲突、关闭、来源不支持。 |
| `-32603` | 连接失败、清理未完成或内部错误；保留原因，按当前目录查询后处理。 |

## 生命周期和可见性

同 pool 同 server 同时只接纳一个控制操作。注册预留名称再连接；失败可留下可查询、可重试的 failed 条目，不能发布半连接工具。关闭或重启先撤销旧 handle，取消并回收 OAuth、重连、订阅和发现工作，排空在途调用。清理未完成时保留原资源 owner，返回 shutdown_incomplete；重试应继续清理同一实例，不能创建第二个进程。旧连接的发现、通知与 OAuth 回调校验代次后才能提交结果。

运行控制更新可发现目录。下一次 Reason 可以取得新目录；已开始的 Act 使用原快照，旧服务 handle 的执行准入仍可撤销。刷新不能复活会话或子 Agent 已禁用的能力。旧的模型侧动态注册工具已退出；ToolSearch 与 ToolInvoke 的职责见[工具系统](20-tool-system.md)。MCP 消息转发和 Apps 交互有各自的协议入口。

TUI MCP 面板按目录动作与稳定名称提供重启、关闭；每个控制动作绑定当前会话和操作票。超时、取消等待或观察者离开均不能证明后端已停止；不要自动重发，应刷新 `mcp/list`。慢操作由宿主持有，传输取消不会转移清理责任。[Host 契约测试](../../peri-acp/src/host/requests_mcp_control_test.rs) · [pool 生命周期测试](../../peri-middlewares/src/mcp/control_test.rs)

[返回 40 ACP 连接与会话协议](40-acp-protocol.md) · [设计目录](README.md)
