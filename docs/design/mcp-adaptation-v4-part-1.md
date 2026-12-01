# MCP 适配清单（v4-part-1）

> 状态：已批准目标设计（v4-part-1）
>
> 目的：定义 MCP 适配的目标架构、System MCP 启动依赖、一等工具注入契约、隔离与复用边界，以及 middleware 拆分分类。本文件是 v4 迁移范围、外部 MCP 规则与兼容期行为的事实源；v5 builtin 单出口目标见 [MCP v5 设计](mcp-v5-single-exit.md)。代码、协议和契约测试是当前实现行为的事实源，若与本文件冲突，必须先修正实现或明确记录本文件的变更。
>
> 规范性用语：**必须**表示不可违反的契约，**不得**表示禁止行为，**可以**表示实现选择。本文描述目标契约，不把尚未完成的迁移写成已实现能力；状态列的归属标注表示 v4 目标归属，不表示当前代码已经完成迁移。
>
> 版本范围：本文件只覆盖 v4 的 part-1。part-1 解决 MCP 实例划分、启动准入、工具注入和 middleware 归属；具体迁移批次、实现提交和现场验收不得回填到本文件，另以对应 issue 或验收记录为准。
>
> **v5 取代关系（2026-11-15，Issue #409）**：builtin MCP 的长期目标已改为单出口 `peri`，见 [MCP v5：builtin 单出口目标设计](mcp-v5-single-exit.md)。本文件关于「隔离单位是 builtin MCP 实例」、逐实例 transport/client pool 与六实例目标形态的条款由 v5 取代；迁移期 v4 六实例仍是兼容期与回滚路径，不是目标设计。外部 MCP（stdio/HTTP/ACP）与本文其余启动依赖、工具注入和隔离规则继续有效。v5 `peri` 已是宿主默认装配；workspace 代理及其余验收的覆盖与限制见 [active spec](../../spec/issues/2026-11-15-v5-single-exit-acceptance.md)。
>
> 完整性口径：下表只统计具体 `impl Middleware for ...` 类型，不统计 `ChainSlot`、目录名、目标包分组或 builtin MCP 实例（`BUILTIN_MCP_INSTANCES`）；已删除类型不再列入。

## 事实源与实现状态

本文件的设计结论以以下事实源为边界：

- Agent 层链序：`peri-agent/src/session/factory.rs::ChainSlot` 与 `production_blueprint`。
- MCP 对接与工具 bridge：`peri-middlewares/src/mcp/`，生产装配入口为 `peri-middlewares/src/assembly.rs`。
- MCP 配置与协议行为：`peri-middlewares/src/mcp/config.rs`、`peri-middlewares/src/mcp/client/transport.rs` 及其契约测试。
- 当前实现验证优先级：代码与契约测试 > `docs/standards/` > 本设计文档 > 对应 active issue。本文作为 v4 目标架构文档，不替代当前实现的事实记录。

当前路径导航：Builtin MCP 的 handler 与工具位于 `mcp-packages/{common,web,artifact,cron,monitor,workspace,workflow}` 独立 crate；`peri-middlewares` 继续持有实例装配、context、dispatch、transport 与生命周期。具体入口、边界及测试命令见 [MCP packages 代码索引](../code-index/mcp-packages.md) 与 [`peri-middlewares` 代码索引](../code-index/peri-middlewares.md)。旧 middleware 路径不是现行源码路径。

## MCP 运行形态

v4 允许两种运行形态，但不改变 MCP 实例的隔离契约：

- **Builtin MCP**：由 Peri 内部装配和调用；可以使用 `rmcp` 的内存 transport，使 client/server 在同一进程内通过内存通道通信，不启动外部 MCP 进程。
- **External MCP**：通过现有配置接入外部 stdio 或 HTTP transport。是否提供独立的宿主 CLI 暴露入口不属于本 part-1 的已实现承诺，不能把未存在的命令写成当前用法。

当前客户端统一使用 `rmcp` 的 `Auto` lifecycle：先尝试 `server/discover`，不支持时回退 legacy `initialize`；用户配置不声明 `protocolVersion`。System MCP 不得绕过协议初始化、能力协商或 transport 生命周期；协商结果由实际连接提供，不按配置假定固定版本。

无论使用 builtin 还是 external transport，每个 MCP 实例都必须保持独立的 transport、状态、凭据和 capability root；复用 Rust library、schema、错误类型或测试 fixture 不构成运行时实例复用。v5 目标下 builtin 收敛为单出口 `peri`：对外 transport 合并，但 capability 级状态、凭据、资源根与任务归属仍保持独立；外部 MCP 与 v4 兼容期实例继续适用本句。

## System MCP 启动依赖

v4 MCP 配置定义 `system_mcp` 标识，用于声明该 MCP 是 react loop 的启动依赖，而不是普通的延迟可用工具源：

- `system_mcp = true` 的 MCP 必须在 react loop 启动前完成 transport、initialize、能力协商和必要的健康检查。
- `McpMiddleware` 在 `before_react_start` 启动闸门负责等待所有 system MCP ready；等待期间阻塞后续 loop 启动。
- 等待超过配置的 timeout 必须返回明确错误并终止本次启动，不得降级、跳过或把未知状态当作 ready。
- `system_mcp = false` 或未标识的 MCP 可以按普通 MCP 生命周期建立，不阻塞 react loop 启动。
- `system_mcp` 只表达启动依赖等级，不改变 MCP 的隔离边界；每个 MCP 仍拥有独立 transport、运行时实例、状态、凭据和 capability root。
- v5 目标中 `peri` 是唯一 builtin system MCP 条目；启动闸门按该条目的有效能力集聚合 readiness，能力级降级不绕过启动依赖语义。实现前仍以现行六实例行为为准。

### `system_mcp_tools` 一等工具注入

与 `system_mcp` 配套增加一等配置 key：`system_mcp_tools`，值为该 System MCP 必须提供的工具名数组。它描述的是启动期必需工具，不是普通工具搜索提示。

```json
{
  "mcpServers": {
    "workspace": {
      "system_mcp": true,
      "system_mcp_tools": ["Read", "Write", "Edit", "Glob", "Grep"]
    }
  }
}
```

契约如下：

- `system_mcp_tools` 只能与 `system_mcp = true` 配合使用；没有 `system_mcp` 时配置非法。
- MCP 完成协议初始化、能力协商和 `tools/list` 后，`McpMiddleware` 必须逐项确认数组中的工具存在；具体协商版本遵循当前 transport 配置和客户端 lifecycle 契约。
- 所有必需工具确认 ready 后，直接把对应 tool declaration/bridge 注入 RCRA loop 的工具列表；这些工具不是 deferred tool，不经过 `ToolSearchMiddleware`，也不需要模型先搜索。
- 工具名仍在所属 MCP 的命名空间内匹配；入选 `system_mcp_tools` 的工具以 wire 原名作为模型可见名，调用目标仍绑定所属 server 与原始工具名。未入选工具和普通 MCP 工具保留 `mcp__<server>__<tool>` 前缀。
- 模型可见名冲突不阻断启动：按确定的准入顺序保留先准入工具，跳过后续冲突项并记录 warning；不得依赖连接完成顺序或 HashMap 遍历顺序决定胜者。
- 任一必需工具缺失、工具 schema 无法解析、initialize 失败或等待超时，都必须在启动闸门返回明确错误并阻止 react loop 启动。
- `system_mcp_tools` 为空数组表示该 System MCP 只要求连接 ready，不向 RCRA 直接注入工具。
- 原名注入不改变 `system_mcp_tools` 的选择语义；未列入数组的工具继续走 deferred 发现与执行路径。缺失必需工具、schema 无效与启动失败仍 fail closed。

调用方的 server 级 `defer_loading`（Peri 扩展）是另一条机制：`false` 把该 server 全部工具提升为 direct，省略/`true` 保持 deferred，不涉及 `system_mcp` 启动依赖，也不改模型可见的 `mcp__{server}__{tool}` 名。语义与首轮就绪边界以 [Peri Swarm §5.1](peri-swarm.md#51-调用方声明) 为唯一事实源。

## 最小 MCP 隔离设计

> **状态说明**：本节关于 builtin 实例作为最小隔离单位的长期目标已被 v5 取代（见文首取代关系）。以下保留 v4 兼容期路径与外部 MCP 的隔离事实，不再作为 v5 目标设计；v5 的单出口、capability router 与 workspace 代理见 [MCP v5 设计](mcp-v5-single-exit.md)。

**隔离单位是 builtin MCP 实例**，而不是让每个 middleware 各自实现一套 MCP 协议；实例与工具声明以 `peri-acp-types/src/builtin_mcp.rs::BUILTIN_MCP_INSTANCES` 为准：

1. **Workspace MCP**：由 `peri-mcp-workspace` 提供 handler、文件与进程工具实现（`mcp-packages/workspace/src/`）；宿主在 `peri-middlewares/src/mcp/builtin/` 持有实例 context 与 runtime。schema 与描述从工具实现生成，不维护独立服务器或第二份工具实现。
2. **Artifact MCP**：提供 HTML/Markdown 内容发布、转换、TTL 和公开 URL 能力。
3. **Web MCP**：将 `WebSearch` 与 `WebFetch` 合并，提供外部网页搜索和抓取能力。
4. **Cron MCP**：提供定时任务注册、查询、删除与开关能力。
5. **Workflow MCP**：提供编排工具与任务资源；任务信道见 [Workflow as MCP](workflow-mcp.md)。

MCP 是最小隔离单位：这些实例可以复用 Rust library、schema、错误类型和测试工具，但不能复用运行时实例、进程、状态、凭据、capability root 或 client pool。不同 MCP 之间不互相调用；如果需要传递内容、文件变更或触发事件，由 Agent/Runtime 分别调用 MCP，并通过宿主端口接收结果。v5 目标中，builtin 改为单出口 `peri`；上述隔离要求转为 capability 级状态、凭据、资源根与任务归属隔离，不再要求逐实例 transport。

### 复用边界

| 能力 | 目标 MCP | 说明 |
| --- | --- | --- |
| 文件读取、目录扫描、文件写入 | Workspace MCP | `AgentsMd` 与 agent definition（经 `agent://` 资源）的正文读取、文件系统、终端执行与 git ref 观察等能力归入 Workspace MCP；每个 MCP 实例拥有独立的 capability root 和状态。 |
| Skills 工具 | Workspace MCP（**仅来源**） | `SkillTool` / `DiscoverSkillsTool` **保留在宿主**（`peri-middlewares`），跨多个 MCP server 聚合与把控——不下放到 Workspace MCP 工具包，包内不注册同名工具。下沉的只是 **skill 来源**：本地三根 / 插件根 / builtin 静态资产由 Workspace MCP 的资源面（`skills/list` + `resources/read`）提供，宿主技能文件系统读取点为零；`SkillsMiddleware` / `SkillPreloadMiddleware` 只做 registry 投影、摘要与预载语义。 |
| 本地命令与 Git 查询 | Workspace MCP | 文件、终端与 git ref 观察能力归入 Workspace MCP；`GitAttribution` 只复用 Workspace MCP 的查询能力，hook、notification 和归属注入仍由宿主持有。 |
| Default system prompt | 部分复用 Workspace MCP | 当前基础段通过 `include_str!` 在编译期嵌入，不能简单改成 MCP `Read`；只有运行时 persona、language、项目指引等文件读取适合调用 Workspace MCP，prompt 合并、优先级、冻结和缓存仍属于 middleware/Agent。 |
| Artifact 发布 | Artifact MCP | Agent/Runtime 显式准备内容后调用 Artifact MCP；Artifact MCP 只处理显式传入的内容，不能访问 Workspace MCP 的文件系统，也不能共享 Workspace MCP 的 capability root。 |
| Web 搜索与抓取 | Web MCP | `WebSearch` 与 `WebFetch` 可以共享代码和协议面，但运行时使用独立的 Web MCP 进程、网络策略和凭据。 |
| Cron 调度 | Cron MCP | 注册表和触发器留在 Cron MCP 内，Agent 只通过工具请求和宿主事件端口接入。 |
| Plugin MCP/Skills 配置 | Workspace MCP + 宿主语义 | 可以调用 Workspace MCP 读取 manifest 和配置文件，但来源合并、命名空间、去重和插件生命周期仍属于 Plugin/MCP adapter。 |
| Approval、Question、Hook、SubAgent、Workflow 运行时、Goal | 不经 builtin MCP | 这些需要交互 broker、Agent state、外部 runtime 或宿主生命周期，强行映射为 MCP 会损失契约并扩大权限。 |

因此隔离单位是**彼此隔离、互不调用的 builtin MCP 实例**，不是每个 middleware 对应一个 MCP server；代码可以复用，MCP 运行时不能复用：Workspace MCP 负责本地能力，Artifact MCP 负责发布，Web MCP 负责外部信息读取，Cron MCP 负责调度，Workflow MCP 负责编排，其余 middleware 通过 `peri-agent` / `peri-acp-types` 的宿主 seam 直接实现。实例清单以 `peri-acp-types/src/builtin_mcp.rs::BUILTIN_MCP_INSTANCES` 为事实源。v5 目标以 capability 为隔离与开关单位，六实例仅保留为兼容期路径；见文首取代关系。

## Middleware 归属

状态标识：**部分下放** = 只有文件/工具等子能力进入目标 MCP，Agent hook、prompt、state 或生命周期仍保留；**来源下放 Workspace MCP** = 资源或技能来源由 Workspace MCP 提供，宿主只做投影与注入；**宿主保留** = 继续由 Agent / Runtime 直接持有；**独立 Middleware** = 作为链上 middleware 执行，不定义为 MCP。这些标注表示目标归属，不表示当前实现已经完成迁移。

| Middleware 类型 | 当前源码 | 归属/状态 | 说明 |
| --- | --- | --- | --- |
| `DefaultSystemPromptMiddleware` | `peri-middlewares/src/default_system_prompt/mod.rs` | 部分下放 | 文件载体可由 Workspace MCP 读取，但 prompt contribution、合并、优先级、冻结和缓存仍由 Agent 持有。 |
| `LangMiddleware` | `peri-middlewares/src/default_system_prompt/mod.rs` | 宿主保留 | 语言段落属于 Agent prompt 装配语义，不应下放为 Workspace MCP 工具。 |
| `AgentsMdMiddleware` | `peri-middlewares/src/agents_md/mod.rs` | 部分下放 | 正文由 builtin `workspace` 实例的 `peri-instruction://workspace/{main\|local}` 资源在会话内容准入期读取并随冻结数据注入（provider 负责候选优先级、`@import` 展开与越界拒绝）；middleware 是纯 adapter（无 `std::fs`），只持有并注入贡献文本；`excludes` 迁 provider 输入 `instruction_excludes`；不可得时**不回落磁盘**。 |
| `PluginMiddleware` | `peri-middlewares/src/plugin/middleware.rs` | 部分下放 | Plugin manifest 文件可由 Workspace MCP 读取，但来源合并、命名空间、hooks、agents、commands 和生命周期仍由宿主持有。 |
| `SkillsMiddleware` | `peri-middlewares/src/skills/mod.rs` | 来源下放 Workspace MCP | 技能发现与正文读取全部归 provider（`resources/list\|read`、`skills/list\|get` + digest/frontmatter 校验）；宿主**零技能文件系统读取**（`skills/` 无 `std::fs`），宿主只 `resolve_skill_roots` 构造 provider 输入，`before_agent` 只做 `McpSkillRegistry` 投影；冻结摘要经内容准入的 `read_workspace_skill_catalog` 读取，`core:{skill}` 命令由发现管线投影。 |
| `SkillPreloadMiddleware` | `peri-middlewares/src/subagent/skill_preload.rs` | 来源下放 Workspace MCP | 只在会话级 `McpSkillRegistry` 中按名查找并注入已激活正文；未命中 ⇒ 缺口，**不回落磁盘**。缺口按路径分流：宿主显式名单路径（子代理 / workflow agent 声明的 `skills`）注入假 `SkillTool` 调用 + `is_error` 回执（文案与 SkillTool 失败串同源，单一派生点 `peri-middlewares/src/skills/mod.rs`），主 Agent 路径（启发式 `/token` 提取）缺口零注入；SubAgent 输入、预加载顺序和取消生命周期仍由宿主持有。 |
| `AtMentionMiddleware` | `peri-middlewares/src/at_mention/mod.rs` | 宿主保留 | `@mention` 输入转换依赖 Agent 消息内容和工具上下文，不是 Workspace MCP 工具。 |
| `ImageMiddleware` | `peri-middlewares/src/middleware/image/mod.rs` | 宿主保留 | 图片输入解析直接依赖 Agent message/content 类型，属于消息处理而非 Workspace MCP 能力。 |
| `GitAttributionMiddleware` | `peri-middlewares/src/attribution/mod.rs` | 部分下放 | Git/file 查询由 Workspace MCP 提供，但 before/after tool hook 和归属注入仍由 Agent 持有。 |
| `TodoMiddleware` | `peri-middlewares/src/middleware/todo.rs` | 部分下放 | Todo 文件/工具操作可由 Workspace MCP 执行，但 todo channel 与 session/UI 状态回写仍由宿主注入。 |
| `HookMiddleware` | `peri-middlewares/src/hooks/middleware.rs` | 独立 Middleware | Claude Plugin Hook 继续作为 Middleware 执行，不定义为 MCP；hook loader、executor、Permission、Plugin、Agent event/state 和 command 执行端口属于宿主。 |
| `PermissionMiddleware` | `peri-middlewares/src/permission/mod.rs` | 独立 Middleware | Permission mode、effective tool name、ToolSearch、Hook 和 broker 构成宿主安全边界，不下放到 MCP。 |
| `HumanInTheLoopMiddleware` | `peri-middlewares/src/hitl/mod.rs` | 独立 Middleware | Question broker、工具注册、取消和 ACP/TUI 交互通道属于宿主交互生命周期，不下放到 MCP。 |
| `SubAgentMiddleware` | `peri-middlewares/src/subagent/mod.rs` | 独立 Middleware | parent/child session、fork/resume、取消、事件、frozen context、hooks、skills、tools 和 MCP activation 属于 Runtime，不下放到 MCP。 |
| `McpMiddleware` | `peri-middlewares/src/mcp/middleware.rs` | 独立 Middleware | 统一 MCP 对接核心，并在 `before_react_start` 启动闸门等待 `system_mcp` 完成 ready；超时报错并阻止 react loop 启动。 |
| `ToolSearchMiddleware` | `peri-middlewares/src/tool_search/middleware.rs` | 独立 Middleware | deferred tool、MCP、Permission 和 SubAgent 的工具目录属于 Agent 工具编排，不下放到 MCP。 |
| `GoalMiddleware` | `peri-middlewares/src/goal/middleware.rs` | 独立 Middleware | controller、Goal tool、system prompt steering 和 session 生命周期属于 Agent/Runtime，不下放到 MCP。 |

已删除或转为非 middleware 的能力：GitWatch 由 builtin `workspace` 实例的 `workspace://git/ref` 资源 + 订阅承担；AgentDefine 由 `McpAgentRegistry` 的 `agent://` 资源承担；文件系统与终端能力由 `workspace` 实例承担；Web / Artifact / Cron / Workflow 由对应 builtin MCP 实例承担（实例与工具声明见 `peri-acp-types/src/builtin_mcp.rs::BUILTIN_MCP_INSTANCES`）；LSP 整体移除。历史实现由 Git 保留，不在本表重复。

## 不属于实际 Middleware 实现、但迁移时会受影响的类型

以下类型没有自己的 `impl Middleware for ...`，因此不计入上表，但会影响对应 middleware 的拆包：

- `CronScheduler`：位于 `mcp-packages/cron/src/scheduler.rs`；宿主消费 `CronSchedulerPort` 并负责该代 tick task 的监督。
- `McpClientPool`、`McpTaskOwner`：`peri-middlewares/src/mcp/`，由 `McpMiddleware` 使用；运行控制由 ACP 经 pool 端口驱动，见 [ACP MCP 运行控制](acp-mcp-control.md)。
- `SkillTool`、`DiscoverSkillsTool`、`SubAgentTool`、各类 workspace/web/terminal/workflow 工具：由对应 middleware 的 `collect_tools` 或 builtin 实例 bridge 提供，不是单独的 middleware。**两个技能工具保留在宿主**（workspace 不注册同名工具），只消费 MCP 来源（`resources/read` + digest/frontmatter 校验，本地技能同规则）。
- `ProductionChainAssembler`：`peri-middlewares/src/assembly.rs`，是所有 middleware 的组合根，不是 middleware；迁移时应保留为装配层。

## v4-part-1 验收契约

实现 v4-part-1 时，至少必须验证以下可观察结果；测试应在 MCP transport、宿主装配和 RCRA 工具视图的实际 seam 上断言，不以静态清单代替运行时验证：

1. 配置解析拒绝没有 `system_mcp = true` 却声明 `system_mcp_tools` 的配置，并保留明确错误。
2. System MCP 在 transport、协议初始化、能力协商和必需工具检查完成前，不得进入可启动的 react loop；任一失败或 timeout 都返回错误，不发布 ready。
3. `system_mcp_tools` 的每个工具都经过所属 MCP namespace 解析，工具 schema 可构造为 bridge，并直接出现在 RCRA 工具列表；普通 deferred tool 仍走既有 `ToolSearchMiddleware` 路径。
4. 必需工具为空数组时只验证 System MCP ready，不注入额外工具。
5. 各 builtin MCP 实例的 transport、状态、凭据、capability root 和 client pool 不共享；MCP 之间不得通过隐式调用建立依赖。
6. 对宿主保留的 Permission、HITL、Hook、SubAgent、Workflow、Goal 能力，迁移设计不得绕过既有 cancel、审批、事件、session 或 effective tool name 契约。
7. v4 目标归属未完成迁移前，当前实现和文档必须能区分“目标归属”与“已落地能力”，不得以绿色的局部单测宣告整体迁移完成。

验证范围由对应实现 issue 记录；本文件只定义必须满足的行为契约，不保存某一次执行的勾选状态、耗时或提交号。

## 完整性依据

完整性依据为：

- Agent 层链序事实源：`peri-agent/src/session/factory.rs::ChainSlot` 与 `production_blueprint`。
- 实际实现搜索：`peri-middlewares/src/**/*.rs` 中的 `impl Middleware for ...`。
- 生产装配入口：`peri-middlewares/src/assembly.rs`。
- MCP 协议与配置事实源：`peri-middlewares/src/mcp/config.rs`、`peri-middlewares/src/mcp/client/transport.rs` 及其测试。
