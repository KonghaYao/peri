# Middleware 的装配与执行

> 状态：现行设计。

Middleware 位于会话能力策略与 Agent 执行循环之间。MetaHarness 选出本次可装配的能力，宿主注入实际端口，Agent 在固定阶段调用中间件。Compact、模型 transport、会话存储分别由执行内核、模型 adapter 和 Resources 管理。

## 一项能力怎样进入运行链

1. **声明。** 每个持有者声明槽位、配置名、适用执行面、工具身份与提示词段落。声明顺序即链序。主会话、子 Agent、workflow 在同一声明上选择各自允许的子集。[持有者声明](../../peri-acp-types/src/meta_harness/owners.rs)
2. **装配。** `AssemblyPlan` 消费冻结的关闭策略及执行面。装配器先校验蓝本，再绑定实际 pool、broker、goal controller 等端口；同一 owner 重复时显式失败。外部设置 hooks 与获准的插件 hooks 按选定组展开。[装配实现](../../peri-middlewares/src/assembly.rs)
3. **收集。** 各持有者可提供静态段落、逐请求提示、工具和一个或多个钩子。会话工具视图合并基础绑定与链内声明，已有绑定优先，冲突留下诊断；宿主共享表保持原样。
4. **执行。** 内核按链序遍历相应 hook。审批在工具执行前得到裁决；MCP 准备可见绑定后，ToolSearch 才生成当前目录。逐请求贡献在 Reason 读取，Act 使用该次已固定的工具视图。

## 能力如何组合

| 机制 | 安装后的作用 | 退出条件与效果 |
| --- | --- | --- |
| Full Compact | 仅满足门禁的主会话宿主在 Full 提交后提交整份刷新快照（见 ARC-FROZEN-001）；AgentsMd 与 Skills 在请求组装时读取宿主提交的同一代快照，Skills 仍按实际工具权限过滤。子 Agent / Workflow 不从自身触发刷新，保留继承快照。 | Middleware 不另发读取，也不保存项目指令 overlay。 |
| 技能与项目说明 | workspace 提供冻结的项目指令与技能资料。Skills 按有效 `SkillToolAccess` 生成目录、摘要、`13_skills` 段落与 discovery 协议：Full 同时提 `DiscoverSkillsTool` 与 `SkillTool`，LoadOnly 只提 `SkillTool`，DiscoverOnly 只提 `DiscoverSkillsTool` 且不要求加载正文，None 不发摘要与引导；受限子链的摘要、段落、协议与工具描述只引用实际装配的工具名。目录摘要、工具描述与 `13_skills` 默认主动使用技能（按描述匹配、加载正文并遵守，不等待用户输入 `/skill-name`），`/skill-name` 是次要入口。 | 来源缺失或持有者关闭时，依相应能力契约处理，宿主不自行读盘补正文。 |
| 审批、提问与 hooks | Permission 决定工具调用能否继续，HumanInTheLoop 通过 broker 提问。 | 各自关闭时只撤下对应入口。workflow 能否交互还受其 broker 与权限模式约束。 |
| MCP 与工具检索 | MCP bridge 提供已绑定工具、资源与订阅。ToolSearch 负责发现 deferred 工具，ToolInvoke 按真实绑定调用。 | builtin 可以逐能力关闭；收窄目录、解析、调用、提示与继承必须一致。 |
| 委派、Goal 与任务 | 主会话的 SubAgent 持有委派工具。Goal 可以在已装配控制器的前提下提供目标管理与后续指引。 | 建子链时按 profile 选择允许持有者，避免自动获得主会话权限。 |

完整槽位与工具名只在声明表维护。新增持有者时同时检查主链、派生链和逐请求投影。builtin 能力的路由、资源声明及兼容名见 [MCP 单出口](23-mcp-builtin-routing.md)。

## 顺序、失败与提示

普通 fallible hook 按返回结果结束或向上传递错误。批量审批返回的裁决数必须与输入调用数相同；长度错误时，尚未被拒绝的调用按中间件错误处理，后续审批不再放行。[钩子调度](../../peri-agent/src/middleware/chain.rs)

冻结渲染从被选中的 owner 取得固定段落。逐请求贡献由当前运行链按顺序同步收集，返回拥有其内容的字符串，不持锁等待模型。二者的组合顺序、缓存和边界控制字见 [System Prompt](07-system-prompt.md)。

能力关闭须验证模型首轮描述、延迟搜索、实际调用、子会话继承和相关客户端投影。配置开关及部署上限见 [MetaHarness](03-meta-harness.md)，执行端的名称治理见 [工具系统](20-tool-system.md)。

[返回 01 总体架构](01-architecture.md) · [设计目录](README.md)
