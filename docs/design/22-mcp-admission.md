# MCP 接入、启动依赖与工具准入

状态：现行设计。默认 builtin 以单出口装配，出口与兼容模式见 [builtin 能力路由](23-mcp-builtin-routing.md)。

MCP 配置回答三个独立问题：何时连接 server、哪些工具必须在首轮就绪、模型如何看到已发现的工具。插件提供配置和使用指引，宿主依据来源、当前会话和权限作出准入决定；插件指引本身不能使工具可调用。

## 配置语义

| 配置 | 连接与准入效果 |
| --- | --- |
| 普通外部 stdio / HTTP | 经 MCP 协商和发现后形成 bridge。默认模型工具名为 `mcp__<server>__<wire 名>`，由 ToolSearch 发现。 |
| `system_mcp: true` | 启动依赖。首次进入 ReAct 前等待可用连接和真实工具发现；失败或超时对调用方可见。 |
| `system_mcp_tools: ["Read", …]` | 仅允许和 `system_mcp: true` 同用。用 wire 原名在该 server 内逐项校验存在性、模型可见性和 schema，整批合格后以原名直接注入。空列表只要求连接就绪。 |
| `defer_loading: false` | 已连接 server 的模型可见工具成为 direct；普通外部工具仍用带 server 的名字。缺省或 `true` 保留默认 deferred 语义。普通连接在后台建立，direct 工具仍可能到后续 Reason 才就绪。[Swarm 调用方声明](63-swarm-environments.md#调用方声明) |
| Dynamic MCP | 初始只登记宿主 Loader，选择插件提供指引，显式加载才建立业务连接。新发现的工具在下一次 Reason 进入视图。详见 [Dynamic MCP](23-mcp-builtin-routing.md)。 |

## 会话内刷新（DiscoverMCP）

实例配置只来自工作区 `{cwd}/.mcp.json` 与全局 `~/.peri/.mcp.json`（全局 settings 同目录），工作区覆盖全局，合并顺序保持 `global < plugin < project`；全局文件沿用 `.mcp.json` 的 `mcpServers`/`mcpCache` schema。`~/.peri/settings.json` 中旧的 `mcpServers`/`mcpCache` 字段硬切忽略，无自动迁移或兜底，`mcpRegistries` 仍留在 settings；配置权威与手工迁移见 [配置权威面](02-configuration-authority.md)。

Agent 只有一个 MCP 控制/发现工具 `DiscoverMCP`：名称固定、`namespace=meta`、由 `McpMiddleware` 提供并保持 deferred（`is_direct() == false`），不新增 `UpdateMCP` 或第二个并列控制工具；既有 `mcp_read_resource` 不在合并范围。`search`/`list`/`detail` 保持只读；`parameters()` 的 `oneOf` 含 `update` 分支，参数为 `{"method":"update","params":{"server":"<name>"}}`（`server` 必填字符串、不允许额外字段），按 `params.server` 刷新当前会话的指定实例。`update` 只允许主执行身份（`ExecutionProfile::Main`，由当前 session 身份判定）；子 Agent/子会话返回 `-32000 update_unavailable`。不新增逐次用户审批 gate；现有文件工具权限、MetaHarness 关闭策略与下述来源边界继续生效。

刷新只作用于当前会话的 pool，要求最新磁盘生效来源为 `Global` 或 `Project`；若存在 live 配置/连接，其来源也必须为 `Global` 或 `Project`。current 与 candidate 都不是 `system_mcp`（含 `system_mcp_tools`/`system_mcp_timeout`）；`Plugin`、`ACP`、`Builtin`、`WorkspaceRemote`、`source=None`/vault、受保护来源一律拒绝且旧实例不变。刷新预检在关闭旧实例前完成：两份 `.mcp.json` 的 JSON/schema、目标 server 校验（含 `${VAR}` 展开后；拒绝空名、控制字符、超长与 builtin 保留名）或目标缺失都直接返回可定位到文件/server 的错误，旧进程与旧工具原样保留；未知字段按现有 loader 忽略且不写回，`x-registry` 保留。

每个 server 的刷新在 pool 的 per-server control lock 上串行；拿到锁后重读最新磁盘配置（工作区优先，latest-wins 语义），复用既有 `reconcile` 的单实例撤销、排空、关闭与启动流程。未运行实例直接启动；重复刷新按最新配置重启但绝不双实例，不触发全量 MCP 重启。最新配置 `disabled=true` 时关闭旧实例并保持 disabled，成功返回 `status="disabled"`；`dynamic=true` 时关闭旧连接、只登记动态 Loader 而不建立连接，成功返回 `status="dynamic"`，两者都不自动回滚。启动失败或缺少依赖时保留新配置与 Failed/Skipped 状态并返回可重试错误，不自动回滚、不启动第二实例；修复文件后再次调用可成功。关闭未完成返回 `shutdown_incomplete` 且不启动新实例。取消只结束调用方等待，pool-owned 任务继续完成，会话/池关闭由 task owner 收尾，不留孤儿进程；沿用的连接/关闭超时不变（stdio 10s、HTTP 30s、shutdown 5s），不新增无界等待或自动重试链。

刷新复制当前 live 的 `allowed_tools`、`workspace_path` 等运行时策略；候选若改变 `allowed_tools` 或把 deferred（缺省/`true`）改为 `defer_loading=false`，以 `policy_relaxation` 拒绝，只允许收窄（direct→deferred）。`McpMiddleware` 与 `ToolSearch` 关闭、`system_mcp`、受保护来源等会话/部署边界继续生效，刷新不能复活已关闭能力或扩大模型可见工具面。没有 `.mcp.json` watcher；配置编辑只有在显式调用 `update` 后才作用于当前会话，其他会话与未来会话按各自创建时的快照。

结果只在下一 Reason 边界发布：刷新只 bump `catalog_generation`，不直接修改当前 Act 固定的 pinned 视图；下一 Reason 按既有 `refresh → working map swap → before_reason_catalog → before_model → pin` 链路发布，旧工具从 refreshed catalog 与 ToolSearch 消失，新工具可搜索/调用，ToolSearch 重绑。`DiscoverMCP` 保持 deferred/meta；`ToolSearch` 关闭时它不作为 direct 工具出现且不可发现；`McpMiddleware: false` 时不构造该 middleware，既不注册 `DiscoverMCP` 也不产生提示。`notifications/tools/list_changed` 行为不变：仍只失效缓存，不自动重连、不重新 `tools/list`、不推进 generation；只有显式 `update` 才刷新实例。

成功返回 JSON：`{"server":"<name>","status":"connected|needs_authorization|disabled|dynamic","source":"global|project","generation":<u64>}`。错误返回 JSON：`{"error":{"code":<-32602|-32001|-32000|-32603>,"message":"<脱敏>","data":{"kind":"<kind>","retryable":<bool>}}}`。参数缺失/非字符串为 `-32602 invalid_request`（非法目标名同码 `invalid_name`）；缺失目标为 `-32001 not_found`；`pool_closed`/`protected_source`/`system_mcp`/`policy_relaxation`/`invalid_config`/`busy`/`cancelled`/`update_unavailable` 为 `-32000`；`not_ready`/`startup_failed`/`missing_dependencies`/`shutdown_incomplete`/`internal` 为 `-32603`。`retryable` 在 `startup_failed`/`missing_dependencies`/`shutdown_incomplete`/`invalid_config`/`busy`/`cancelled`/`not_ready`/`internal` 为 `true`，其余为 `false`。动态原因经 `peri_config::mcp_redact::redact_text` 脱敏，不输出 env/header/url/command/oauth 值；日志只记录 server/source/kind 与脱敏原因；`invoke` 恒返回 `Ok(JSON 字符串)`。刷新走本地 pool 服务，不新增 ACP 请求/响应、DTO、事件或数据库 schema；外部控制仍走 [ACP MCP 控制](42-acp-mcp-control.md) 的既有动作。

`McpMiddleware::overview_text()` 在非空池概览末尾追加固定提示 `MCP_SELF_UPDATE_HINT`：修改工作区或全局 `.mcp.json`（工作区覆盖全局）后，用 ToolSearch 找到 deferred 工具 `DiscoverMCP`，调用 `{"method":"update","params":{"server":"<name>"}}` 刷新当前会话实例；未运行会直接启动，仅影响当前会话，失败保持失败态、修正后可重试。空池时 `first_turn_reminder` 仍以该提示为 body（summary 为 `MCP 自助更新`）；每个启用 `McpMiddleware` 的会话首轮都有该提示，`McpMiddleware: false` 时随工具一并消失。

## 连接与隔离

- 配置快照、插件覆盖和会话装配决定允许的来源。外部连接各自持有 transport、凭据、会话状态和关闭时机；ACP 转发使用宿主提供的绑定。客户端按实际握手协商能力，支持时执行 `server/discover` 并保留 legacy `initialize` 兼容。
- `system_mcp_tools` 的未声明工具沿常规投影；缺失必需项、非法 schema 或 app-only 必需项使启动失败。跨来源名称冲突按目录准入优先级裁决，不能由连接先后决定。缓存不能替代系统依赖的就绪证明。
- Workspace MCP 提供工作区文件、指令、技能与 agent definition 等资源；宿主负责跨 server 的技能聚合、工具权限、提示词冻结和注入。技能的 system 来源身份由可信连接决定。SubAgent 的创建、调度和归属位于 Agent 内，资源提供方不接管这段生命周期。
- 能力关闭同时约束搜索、执行、资源及继承。外部连接不因同名工具获得 builtin 身份。凭据、工作目录、命令与 transport 地址由受控配置提供给连接层。

[系统工具准入测试](../../peri-middlewares/src/mcp/system_tools_test.rs) · [启动闸门测试](../../peri-middlewares/src/mcp/middleware_system_test.rs) · [配置权威面](02-configuration-authority.md) · [模型工具面](20-tool-system.md)

[返回 20 工具发现与调用](20-tool-system.md) · [设计目录](README.md)
