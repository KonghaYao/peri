# 工具目录、发现与执行

状态：现行设计。

模型每次推理看到的是本会话、本次 Reason 获准的工具视图。直接工具附带可调用的 schema；延迟工具通过 `ToolSearch` 查 schema，用 `ToolInvoke` 执行。宿主把两条路径解析为同一个具体调用，审批、执行、取消和结果归属都跟随目标工具。

## 模型能看到什么

| 工具状态 | 模型看到什么 | 如何调用 |
| --- | --- | --- |
| Direct | 当前请求的工具声明，可选的用法指引 | 直接使用声明的名字 |
| Deferred | 可发现的名字；查询后得到匹配项的参数和描述 | `ToolInvoke({"name":"…","arguments":{…}})` |
| 仅 App 或仅宿主 | 模型目录、搜索结果均排除 | 由受信入口按各自的身份与权限处理 |

`BaseTool::visible_to_model` 决定能否进入模型面，`is_direct` 再决定如何展示。提示词中的 deferred 摘要只枚举非 `mcp__` 前缀的候选，并按 32 KiB 预算整项收录或省略；这不会缩小索引，MCP 工具和摘要放不下的项目仍可搜索。关键字检索结合词项和 TF-IDF，同分按名称稳定排序。注册表中存在同名工具不代表模型有权访问。MCP 的 system 必需工具、普通 server 全量 direct 选项及命名规则见 [MCP 准入](22-mcp-admission.md)。

## 一次发现与调用

1. 工具收集应用会话过滤、来源和冲突规则。`ToolSearchMiddleware` 在首个 Reason 前绑定目录，也在后续 Reason 前按当前视图重绑搜索和执行入口。同一冻结代次内冻结的基础提示词保持稳定（异步摘要发布后的刷新形成新代次），延迟工具清单和 direct 工具指引作为本次请求的贡献拼接。
2. `ToolSearch` 对获准的延迟目录检索，支持关键字、`+` 必选词和 `select:` 精确选择；名称、说明和 schema 来自同一份视图。没有命中时返回空结果，`select:` 按请求中的名称顺序返回可见匹配项。命中只提供调用说明，不在本轮模型工具表中追加同名直接工具。
3. `ToolInvoke` 解析目标与 JSON 对象参数。旧入口 `SearchExtraTools`、`ExecuteExtraTool` 作为解析别名保留，旧参数 `tool_name`、`params` 可归一；新旧字段矛盾或类型错误会拒绝，代理也不能调用自身。
4. 执行器在当前 Act 已固定的目录中绑定规范调用，再以目标身份运行过滤、权限和工具 hook。记录同时保留原始调用与规范目标，工具结果关联原调用 ID。未授权、找不到目标和取消均沿本次调用返回。

例如，用户选择仅登记了 Loader 的插件时，先搜索并调用 Loader，然后在下一次 Reason 搜索业务工具，最后调用业务工具。同批 Act 内的其他调用仍使用旧视图。连接建立、重连和释放归 [MCP 生命周期](23-mcp-builtin-routing.md)。

## 并发、取消与回执

同次推理给出的完整调用构成一个并发批次。调用有依赖时，模型在后续 Step 发出依赖项。审批针对实际参数和请示时的目标，通过后复核原绑定。先返回的结果可以先显示。历史以调用 ID 配对，按模型给出的顺序提交整批回执与助手消息，包含解析失败和审批拒绝。该批全部工具结果在写入模型历史前共享单步合计预算 `min(8_000, window/10)`（字符 `chars/4` 估算；主会话与子代理按各自窗口）：超出时按调用顺序截断正文并附加已显示/总 token 标记，每个调用仍保留自己的 `tool_result` 消息与配对；Read 结果按行截断并给出建议的下一 `offset`/`limit`，小输出批次保持原样（实现见 `peri-agent/src/agent/stages/tool_dispatch/tool_output_budget.rs`）。允许助手消息只提供独立调用列表。若还内嵌了工具调用，数量、顺序、身份和参数都必须与列表一致，原生内容块也须能回放。调用 ID 为空、同批重复或与当前有效历史冲突时不执行任何工具，整批逐条返回 ToolResult 错误供模型纠正，并以可回放的替代 ID 提交助手消息与错误回执；若助手消息无法按本批调用及参数回放，审批前拒绝整批，不写入历史，也不确认输入。

Stop 阻止尚未派发的调用，并结束本地等待。本地策略拒绝、连接缺失和准入失败保留明确的未发出结论。已派发的 MCP 请求遇到客户端取消、超时或传输中断，仍需按原身份查询外部状态。没有证据时记录结果未知，不能直接重试写操作；声明为只读的工具按取消/超时记录，不追加写未知警告。后台任务的接纳回执与之后的独立终态分别投递。操作主动取消由任务执行方处理。

## MCP 发现与刷新

`DiscoverMCP` 是唯一的 Agent MCP 控制/发现工具：名称固定、`namespace=meta`、由 `McpMiddleware` 提供并保持 deferred（`is_direct() == false`）；不另设 `UpdateMCP` 或第二个并列控制工具，`mcp_read_resource` 保留。`search`/`list`/`detail` 保持只读，`update` 只刷新当前会话中 `params.server` 指定的 Global/Project 实例，且只允许主执行身份（`ExecutionProfile::Main`）；子 Agent 或子会话返回 `-32000 update_unavailable`。成功返回 `{"server","status","source","generation"}`；失败固定 `{"error":{"code","message","data":{"kind","retryable"}}}`，动态原因经共享脱敏。详细动作、来源/策略边界与错误码见 [MCP 准入](22-mcp-admission.md)。

刷新只推进 pool 的 `catalog_generation`，复用单实例关闭/排空/启动语义，由下一 Reason 边界按本页的 `refresh → working map swap → before_reason_catalog → pin` 顺序发布：当前 Act 的固定视图不变，旧工具从目录与 ToolSearch 消失，新工具可搜索/调用，ToolSearch 重绑。`McpMiddleware: false` 时不构造该 middleware，因此不注册 `DiscoverMCP` 也不产生自助更新提示（首轮概览与空池提示同步消失）；`ToolSearch: false` 时 deferred `DiscoverMCP` 不进入 direct 工具且不可发现。`notifications/tools/list_changed` 仍只失效缓存，不自动重连、不重新 `tools/list`、不推进 generation，只有显式 `DiscoverMCP update` 才刷新实例。

## 工具作者与验证

工具声明用途、schema、来源/命名空间及可选 `prompt_declaration`。声明模板只引用静态 `name`、`title`、`description`、`namespace`，按命名空间和名称排序；当前目录变化可以更新请求贡献。敏感操作的权限应绑定实际目标，确认提示可展示代理外层名与目标。

工具应在能识别错误的边界提供诊断和恢复指引。例如，参数中引用不存在的文件时，具体工具可以说明如何检查路径。内置 MCP 的 `ToolFailure` 分别承载诊断 `detail` 与下一步 `recovery`，结果映射会限制因果链深度和诊断字节数。[失败类型](../../mcp-packages/common/src/failure.rs) · [结果映射](../../mcp-packages/common/src/result_mapping.rs)

[会话工具目录](../../peri-agent/src/session/tool_catalog.rs) · [当前视图投影](../../peri-middlewares/src/tool_search/middleware/tool_search_middleware.rs) · [规范调用契约测试](../../peri-middlewares/tests/canonical_tool_invocation_contract.rs)

## 本章专题

- [21 选择插件到调用](21-plugin-selection.md)
- [22 MCP 启动与准入](22-mcp-admission.md)
- [23 内置 MCP 路由](23-mcp-builtin-routing.md)
- [24 MCP 响应缓存](24-mcp-cache.md)
- [25 MCP Apps 中继](25-mcp-app-relay.md)
- [26 Monitor 任务](26-monitor-mcp.md)
- [27 命令与技能](27-command-system.md)
- [28 时间与定时能力](28-time-runtime.md)
- [29 会话元数据查询](29-meta-control.md)

相关集成见 [34 会话 Cron 与后台任务](34-session-cron.md) 和 [70 长期记忆 MCP](70-memory-plugin.md)。

[返回设计目录](README.md)

## MCP 派发后失去连接

模型批次通过审批后，Act 在首次轮询可能产生副作用的 MCP 调用前以本批助手消息 ID 派生稳定的恢复记录 ID，向会话 MQ 写入一条被动的 `mcp_dispatch_guard`；内置声明为只读的工具不写入。记录仅含助手消息 ID 和获准调用的服务器、工具名、调用 ID。参数、ToolCall 和 ToolResult 沿直接执行链路传递。恢复记录没有运行资格。写入失败、身份已存在或原批次已提交时不得再次派发。

整批交换得到持久确认后，Act 按原记录身份和入队水位清理。若进程在此之前退出，Receive 对留存的记录核对原助手消息是否已经提交；已提交的残留记录在选页前直接清理，只有未决记录参与后续页扫描。

| 核对结果 | 下一步 |
| --- | --- |
| 已提交 | 仅清理记录，保留原回执 |
| 未找到 | 把未知结果警告移交到历史，终止这次自动推进，停止 Active Goal 的周期恢复。后续先按原身份经 MCP 查证 |
| 查询失败 | 保留记录并报告错误，禁止猜测外部操作是否生效 |

这条记录证明本批可能已经发出。批准后、发出前发生崩溃也会按未知处理。外部服务若未提供可核验的操作身份，Peri 不能判断写入是否生效，也不会自动重放。正常等待时若明确收到服务端回执，按回执记录。派发后本地超时或停止只说明本地不再等待。
