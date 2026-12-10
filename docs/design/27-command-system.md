# Slash 命令与技能路由

状态：现行设计。

用户输入 `/` 时，TUI 用会话的可用命令投影提供补全。提交后按精确名字或登记的别名分派。命令定义包含出处、生命周期、元数据和执行器；命令所有者决定实际操作，统一注册表决定哪些入口可用。

## 名称与来源

| 用户输入 | 注册来源与解析 |
| --- | --- |
| `/compact`、`/core:compact` | 内置一级命令。一级域为 `core`、`ui`，可用裸名或显式域；UI 面板由 TUI 消费。 |
| `/<skill>` | builtin 或受信 WorkspaceRemote 发现的技能投影为 `core:<skill>`。判定依据是连接来源，普通 server 的 `system_mcp` 标志只控制启动准入。 |
| `/demo:hello` | 普通 MCP server `demo` 发布技能 `hello` 时的实际输入。服务名是动态域，必须使用完整显示名。 |
| `/plugin:ecc:deploy` 等 | 词法支持保留二级域加命名空间；实际可执行性取决于注册条目和来源校验。词法也可解析 `mcp:demo:hello`，普通外部技能注册的是上一行的形态。 |

全名和别名按小写比较，路由不做模糊匹配；`mcp__…` 属于模型工具命名，在 slash 词法中非法。补全可模糊搜索，提交后仍须解析到确定条目。注册时校验来源域、全名与别名冲突；动态来源由连接身份标记，断连或替代连接撤销该代投影。

## 执行与用户反馈

- 会话把可用条目投影为 `available_commands_update`，保留 kind、等级和可选参数信息；客户端按投影渲染。发现技能和禁用技能都会影响命令可见面。系统技能关闭时也须关闭相应 slash token 自动预载。
- 正常 prompt 提交遇到已注册的即时命令，由执行器拦截。未解析的 slash 文本继续送入 Agent，因此绝对路径也能作为消息开头。当前 Host 没有注册独立的 `session/execute-command` 方法。外部客户端通过 `session/prompt` 提交 slash 文本；仓库中的同名 dispatch helper 不构成可调用的 wire 方法。[Host 路由](../../peri-acp/src/host/requests/request_dispatch.rs)
- `CommandHandler` 用 `Done` 返回结果、`Inject` 把文本交回 Agent 管线、`Delegate` 交给相应执行者。例如 `/loop <prompt>` 注入目标；清理、压缩、回退走各自的执行体。默认反馈通道为 `UiOnly`，只有显式选择 `Session` 才写入会话反馈。

`/coordinator` 是内置一级命令，始终注册；`kanban-v1` 关闭时从命令投影过滤，handler 返回 `kanban_disabled`。无参数切换，`on|off` 显式设置；反馈走 UI，不写入会话，成功切换另发 `CoordinatorMode` 状态事件驱动 TUI footer。模式与工具收缩见 [34](34-coordinator-kanban.md)。

[命名词法](../../peri-acp-types/src/command_name.rs) · [注册与冲突规则](../../peri-acp-types/src/command_registry.rs) · [内置命令装配](../../peri-acp/src/session/command/mod.rs) · [MCP 技能注册测试](../../peri-middlewares/src/mcp/skill_discovery_commands_test.rs)

[返回 20 工具发现与调用](20-tool-system.md) · [设计目录](README.md)
