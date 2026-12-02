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

## 连接与隔离

- 配置快照、插件覆盖和会话装配决定允许的来源。外部连接各自持有 transport、凭据、会话状态和关闭时机；ACP 转发使用宿主提供的绑定。客户端按实际握手协商能力，支持时执行 `server/discover` 并保留 legacy `initialize` 兼容。
- `system_mcp_tools` 的未声明工具沿常规投影；缺失必需项、非法 schema 或 app-only 必需项使启动失败。跨来源名称冲突按目录准入优先级裁决，不能由连接先后决定。缓存不能替代系统依赖的就绪证明。
- Workspace MCP 提供工作区文件、指令、技能与 agent definition 等资源；宿主负责跨 server 的技能聚合、工具权限、提示词冻结和注入。技能的 system 来源身份由可信连接决定。SubAgent 的创建、调度和归属位于 Agent 内，资源提供方不接管这段生命周期。
- 能力关闭同时约束搜索、执行、资源及继承。外部连接不因同名工具获得 builtin 身份。凭据、工作目录、命令与 transport 地址由受控配置提供给连接层。

[系统工具准入测试](../../peri-middlewares/src/mcp/system_tools_test.rs) · [启动闸门测试](../../peri-middlewares/src/mcp/middleware_system_test.rs) · [配置权威面](02-configuration-authority.md) · [模型工具面](20-tool-system.md)

[返回 20 工具发现与调用](20-tool-system.md) · [设计目录](README.md)
