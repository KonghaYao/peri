# MetaHarness 与会话能力策略

> 状态：现行设计。

MetaHarness 在会话创建时，把可用的能力来源、工具提供者和提示词覆盖固化为一份策略。宿主用这份策略装配主会话，再按子 Agent 或 workflow 的执行条件收窄范围。后续配置变化只影响新准入的会话；已启用段落正文、配置语言与本地环境属于快照内容域，可在已提交 Full Compact 后由主会话刷新，能力/关闭策略与行为开关不随刷新改变。[策略契约](../../peri-acp-types/src/meta_harness.rs)

## 如何解释设置

`config.meta_harness` 是布尔映射，工作区逐键覆盖全局。键可以属于以下类型。

| 键 | true | false |
| --- | --- | --- |
| 已声明段落 ID | 使用工作区该段覆盖 | 采用持有者提供的段落 |
| 中间件槽位名 | 允许装配该持有者 | 移除相应钩子、工具与提示 |
| 内置 MCP 能力名 | 在部署允许范围内启用 | 裁剪对应内置绑定及其资源/订阅 |
| `BuiltInSubagents` | 允许内置定义来源（默认） | 同时从目录和新建 named subagent 的回退路径排除内置定义 |
| `SessionTitle` | 自动生成会话标题（默认） | 不发起自动标题请求；手动改名仍可用 |
| `Prediction` | 发起下一步预测请求（默认） | 不发起预测模型请求 |

关闭 `BuiltInSubagents` 后，项目或插件仍可提供符合策略的 Agent 定义。关闭 `SubAgentMiddleware` 则直接撤下会话的委派入口。关闭审批与关闭提问也各自独立。

`SessionTitle` 与 `Prediction` 默认开启，交互客户端因此保持既有行为。托管部署若不需要每个会话的辅助模型请求，可显式设为 false。关闭只阻止对应请求的调度：主轮、手动命名（`session/rename`）和客户端能力协商都不受影响；`peri_caps.prediction` 仍只决定预测结果是否投递通知。旧配置与旧冻结块缺少这两个键时按开启解释。

未知键诊断后忽略，非布尔值或同一 JSON 对象重复键导致解析错误。旧 builtin 策略名经适配映射到同一能力；新旧拼写冲突时产生诊断，任何显式 false 都能关闭该能力。当前映射由 [能力声明](../../peri-acp-types/src/builtin_mcp/v5.rs) 维护。

## 覆盖从哪里来

工作区 provider 暴露 `peri-meta://workspace/{section_id}`，从 `.peri/meta/*.md` 一级目录读取。宿主只从已绑定的真实 builtin workspace 读取，外部 server 自称相同 URI 不获得资格。策略启用且持有者在所选执行面存在时，覆盖才参加渲染。

文档缺失、无 workspace 来源时保留内置段。已建立可信连接后发生读取错误或重复目标，在发布前失败。正文超限、含保留分界符或不合法模板时，渲染器拒绝该段覆盖并诊断。段落分区、继承和缓存规则由 [System Prompt](07-system-prompt.md) 维护。[资源实现](../../mcp-packages/workspace/src/resources/meta.rs)

## 冻结与派生

V5 的 `enabled_sections` 保存准入时所有为 true 的 `SECTION_IDS`，即使当时没文件；解码与编码都要求其为 `SECTION_IDS` 子集，未知键、畸形数据 fail closed。V1–V4 只从已有 `section_overrides` 键推导，不从当前设置补开。Full Compact 提交后的整份刷新仅由存在宿主 `SessionState` 与执行环境、`AgentsMdMiddleware` 面未关闭且非冷恢复隐藏子线程的主会话触发，读取只接受 Unix 本地已连接可信 builtin workspace：按 `enabled_sections` 重读段落正文，不重算行为开关或关闭集合；子 Agent / Workflow 保留继承快照、不自行刷新，新建 child / workflow run 取直接父线程最新已保存/已发布快照，已有实例与运行中 run 及旧 fork 保留旧快照。明确缺失才移除覆盖。连接不可用、读取或来源摘要验证失败、任何 `sanitize_section_overrides` 拒绝项均使整份刷新失败，不沿用创建时逐段降级的语义。冻结状态分持久基线字节、宿主热态 `SessionState.frozen`（可叠加运行态收紧，不落盘）与仅进程内传播的 `LiveFrozenSnapshot` 三层；刷新在历史事务提交成功后、`MessagesCompacted` / `CompactCompleted` 前按旧字节 CAS 替换基线并形成新代次，候选失败或 CAS 冲突保留旧持久快照，CAS 成功后热态拒绝不回滚已持久新值并告警（见 [Compact](18-context-compaction.md)）。

会话冻结覆盖正文、关闭的策略键、`BuiltInSubagents` 与行为策略键 `SessionTitle`、`Prediction`。部署第一次未提供的来源也记录在冻结状态中；恢复与派生执行采用历史上限和当前部署的交集。旧快照缺少的来源证据不能事后从当前环境补写。

标题与预测的开关在会话准入时定格：之后修改 `settings.json` 只影响新准入会话，恢复会话继续按冻结值执行；旧冻结块缺少这两个字段时恢复为开启。自动标题（含确定性兜底）在 ACP prompt、队列投递和 await-wake 挂起注入的命名入口之前短路，预测在主轮结束后的调度点前短路——关闭时不排后台任务、不调用模型。

`AssemblyPlan` 根据固定槽位顺序、执行面和实际绑定选择持有者。主链、空闲时的 MCP 调用、子 Agent 和 workflow 都受同一策略裁剪。子会话只继承获准工具。审批 broker、当前工作目录、模型可见目录和真实调用入口分别受其运行时契约约束。

例如，`workspace: false` 会撤下内置文件与终端绑定和对应资源，`ToolSearch: false` 同时撤下搜索与调用的两项元工具。外部 MCP 的同名工具仍按自己的绑定身份判定。关闭 `McpMiddleware` 时整个 MCP 槽位不构造：不注册 deferred `DiscoverMCP`，MCP 候选不进入会话工具目录，也不注入首轮自助更新提示（含空池提示）；`ToolSearch: false` 时 deferred `DiscoverMCP` 不可发现、不进入 direct 工具。关闭策略随会话冻结，`DiscoverMCP update` 不能复活已关闭能力，也不能放宽 `allowed_tools` 或把 deferred 改为 direct；刷新只作用于 Global/Project 来源的 MCP 实例。关闭一项能力不修改其他会话共享的连接目录。

装配顺序、投影和行为检查见 [Middleware](04-middleware-system.md)、[持有者声明](../../peri-acp-types/src/meta_harness/owners.rs) 与 [策略装配测试](../../peri-middlewares/src/assembly_test_meta.rs)。

[返回 01 总体架构](01-architecture.md) · [设计目录](README.md)
