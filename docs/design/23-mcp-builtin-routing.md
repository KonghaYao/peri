# Builtin MCP 单出口与 Dynamic MCP

状态：默认单出口、兼容装配与 Dynamic MCP 为现行设计。跨进程 workspace 代理的完整关闭和恢复契约为已批准目标，其验收范围见 [原单出口验收矩阵](https://github.com/KonghaYao/peri/blob/d4ea19c72b401786440c54879c0002c9c05aa7a6/spec/issues/2026-11-15-v5-single-exit-acceptance.md)。

## 1.2 取代的 v4 条款

默认宿主注入一个 builtin system MCP，wire 名为 `peri`。一个 transport 承载多个 capability，`workspace`、`web`、`artifact`、`cron`、`monitor`、`workflow`、`board` 各自拥有 handler、资源根、任务和关闭策略。外部 MCP 保留各自连接和会话来源。迁移期的逐实例装配只经部署开关选择。

## 出口如何路由

| 请求 | 选择归属 | 关闭或故障 |
| --- | --- | --- |
| 列工具、调用 | 声明表把 wire 原名绑定到 capability；direct 保持原名，deferred 以 `mcp__peri__<原名>` 暴露。 | 投影和服务端执行使用有效能力集，猜到名字也无法调用已关闭能力。 |
| 读资源、订阅 | URI 按 scheme 归属能力：`board://` 路由到 `board`，`workspace://` / `skill://` / `agent://` / `peri-instruction://` 等路由到 `workspace`；订阅沿同一路径发往资源所有者。 | 关闭能力应撤下目录、拒绝读取并释放订阅；资源继承与工具面使用同一 `CapabilityInheritance`。 |
| 后台任务 | 创建时记录 task ID 与 capability 归属，保留会话 owner，再路由查询、取消和投递。 | 进程内各能力分开结算；整个出口 transport 中断影响该连接上所有能力。 |

配置冻结能力集，运行时 readiness 在此基础上区分 ready、degraded、disabled。局部失败可收缩有效面，全部失败时启动依赖拒绝放行；能力的继承、实际访问、宿主任务和面板都应反映同一结论。批准的关闭矩阵与真实部署覆盖范围分开记录。

v5 能力表固定七项。`board` 依赖 `workspace`，关闭集由 `closed_capability_names` 计算传递闭包。`board` 的 `CapabilityInheritance` 为 `{subagent:false, workflow:false}`。继承仅决定能力可见范围，调用还需经包内身份与当前任务校验。六个模型工具通过 deferred 发现，宿主独占的执行接口禁止模型访问。工具和 `board://changes` 使用相同关闭策略。装配和生命周期见 [Coordinator 与内嵌 Board](35-coordinator-board.md)。

部署 `PERI_MCP_BUILTIN` 缺省使用 v5，`legacy` / `v4` 选择旧实例，`off` / `0` 零注入。兼容表由 v5 声明导出；旧逐实例配置与 middleware 策略键显式映射，旧 transcript 名可展示、过滤，v5 执行不接受旧 builtin 前缀。退出兼容期须确认旧配置可解释、仍需冷恢复的会话能读取、外部 MCP 不受影响。部署开关只影响新会话装配，已有会话不热切换；冷恢复按会话冻结的装配模式解释。Standalone `peri mcp-start peri` 的显式 `--capability` 优先于工作区扩展 `mcpServers.peri.x-peri.capabilities`。

会话 artifacts 的 `swarm_artifacts` server 不属于 `peri` 出口或七项 builtin 能力：配置了 artifact 后端时，网关在 `mcpServers` 额外注入按会话令牌认证的内部 HTTP MCP（保留名，调用方不能声明），只暴露裸工具 `upload_artifact`，不经过 `peri` 内置出口的装配与关闭逻辑。见[外部 Agent 接入指南](../reference/swarm-agent-integration.md) §8.6。

关闭 workspace 时，技能、Agent 定义、项目指令及 MetaHarness 的工作区段落覆盖也按来源一起撤下。宿主不能改读本地磁盘找回已关闭资源；缺少可选段落覆盖时保留内置段落并给出诊断。同名外部 MCP 不受 builtin 能力关闭影响。

## Workspace 与 Sandbox

workspace 可在本地服务，也可由受信的远端工作区提供。远端读写只在绑定的 workspace 上运行；上游故障不允许回落计算宿主的本地文件。Sandbox 的生命周期归宿主资源管理者，MCP 出口负责请求、订阅与任务的路由。远端 task ID 需连同上游连接代际校验。

宿主显式启用 `lazy_workspace` 时，受信 WorkspaceRemote 首次只协商连接与工具目录，避免在用户尚未使用工作区时拉起真实后端。首个业务调用后补做资源发现；非 lazy 的远端工作区维持启动探测和失败处理。单出口路由、上游代理 wire 及真实 Sandbox 部署分别验收。

## Dynamic MCP 的用户路径

1. 用户在编辑框选插件并提交需求。输入队列按本次输入保存插件 ID；宿主查询本会话插件元数据并附上指引。选择只表达意图。
2. `dynamic: true` 的外部 server 只登记配置及一个延迟的 `LoadMCP__<规范键>_<身份摘要>`。模型经 `ToolSearch` 找到它，使用 `ToolInvoke` 传空对象。地址、headers、环境与凭据由池解析。继承配置本身不会连接。
3. 首次加载建立 transport，完成协商和真实 `tools/list` 才发布连接。并发加载共享 attempt；失败、OAuth 未完成或目录未就绪向等待者返回。已经连接时复用已有连接。
4. 后续 Reason 才绑定新工具。模型查询业务 schema 并按 [工具执行契约](20-tool-system.md) 调用；授权仍针对业务目标。停用时先撤销目录和调用门，再排空、关闭，迟到的连接结果受配置代际和取消状态约束。

[能力声明源](../../peri-acp-types/src/builtin_mcp/v5.rs) · [出口路由](../../peri-middlewares/src/mcp/builtin/router.rs) · [Loader 实现](../../peri-middlewares/src/mcp/loader.rs) · [停用与并发测试](../../peri-middlewares/src/mcp/dynamic_cleanup_test.rs) · [MCP 接入](22-mcp-admission.md)

[返回 20 工具发现与调用](20-tool-system.md) · [设计目录](README.md)
