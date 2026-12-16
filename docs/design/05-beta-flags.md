# Beta 开关与生效时机

> 状态：现行设计。

`config.betas` 是按 ID 存储的布尔覆盖。它让宿主在装配时选定实验行为。成熟能力的长期参数由各领域定义，权限与审批由运行时策略裁决。[配置权威面](02-configuration-authority.md)

## 定位

ACP 开关的稳定 ID、描述、面板顺序由 [注册表](../../peri-acp-types/src/beta_flags.rs) 声明。条目默认关闭。当前 ACP 注册表只有 `coordinator-v1`；旧 `kanban-v1` 只作为 legacy 别名保留一个发布周期。旧 `full-async-tools` 已退出注册表，Agent 委派按常态异步运行。[异步任务](16-session-async-tasks.md)

TUI 的本地历史开关由 [配置投影](../../peri-config/src/betas.rs) 识别，只有客户端启动时消费。有效协议还取决于服务端在 initialize 中的选择。

| 键 | 未配置时 | 显式设置与协商 |
| --- | --- | --- |
| `history-window-v1` | 尝试 V1 历史窗口 | `false` 关闭。需服务端回显 `peri.historyWindowV1` 才走窗口，否则保留已有分页。 |
| `history-v2` | 沿用 V1 路径 | `true` 请求 `peri.history`。V2 激活后使用独立的历史加载协议；请求 V2 却未被选中时显式失败。 |

## 配置面接入

全局与工作区逐键合并，同名键采用工作区值。因此工作区可以用 `false` 覆盖全局的 `true`。非布尔值使该来源解析失败；未知键产生诊断并从有效设置剔除。保存走配置版本检查与字节 CAS。若两层设置恰好相同，来源诊断记录 Global，有效值不受影响。

`ConfigurationSnapshot::flags()` 保存已覆盖且已识别的值。对 ACP 开关，`is_enabled` 在缺省时返回 false。需要区别显式关闭和缺省的 TUI 开关读取 `value`，按上表决定启动行为。

## 消费契约

会话开关在装配时传入，子 Agent 与派生执行消费冻结策略。保存设置影响后续装配。例外：`coordinator-v1` 在 restore / fork 构造新会话生命周期时按**当前配置**重新判定；其他 beta flag 仍取会话冻结值，运行中的会话不做热切换。TUI 本地开关需要重启客户端。ConfigPanel 只按 ACP 注册表渲染行，空注册表不显示该区块；本地键通过 settings 设置，例如：

```json
{"config":{"betas":{"history-v2":true}}}
```

新 ACP 开关随能力实现登记，转正或退出时删除注册项。残留设置按未知键处理。验证可分别检查 [合并测试](../../peri-config/src/app_betas_test.rs) 和 [来源投影测试](../../peri-config/src/betas_test.rs)。

`coordinator-v1` 是 ACP 注册表中的唯一条目，默认关闭；它决定**会话是否激活** Coordinator（含 Kanban）能力（`session/new` 冻结，restore/fork 只重判这一项）：开启且 kanban 能力未被关闭集关闭时，Kanban 替换 TodoWrite 并在会话发布时激活 Coordinator 模式。能力关闭优先于 flag：显式 `kanban=false`、`workspace` 传递关闭、`McpMiddleware=false`、`builtin_mcp=false`、远端 / Vault / bare 会话都保留 Todo 且不激活 Coordinator，`kanban/snapshot` 返回 `-32601 kanban_disabled`。restore/fork 的当前显式关闭与当前部署关闭同样优先，见下。

### 恢复与 fork 的重判顺序

新会话的权威顺序是：当前显式 MetaHarness 关闭 → 当前部署关闭集（含 `builtin_mcp`、`cron`、`closed_builtin`、远端 / bare 与依赖闭包）→ beta 策略。策略只插入关闭项，不删除显式或部署关闭。

restore / fork 解码快照后按同一规则重放。输入是「冻结的关闭集 + 冻结的 beta flags」，唯一例外是 `coordinator-v1` 取当前配置：

1. 只替换 `coordinator-v1` 为当前值；其他 beta flag 保持冻结值。
2. 撤销旧 `coordinator-v1` 的**确定性**策略插入项：旧 off 的 kanban / Coordinator，旧 on 且 kanban 已关闭时的 Coordinator。来源不明的 Todo 关闭不撤销。
3. 合入**当前显式关闭集与当前部署关闭集**（含依赖闭包）。它们只增不减，并在 beta 重放后再次合入；live coordinator on 不能重新打开当前显式关闭的 kanban / Todo / Coordinator，也不能重开当前部署关闭的能力。当前显式 `kanban=false` 即使旧快照没有该关闭项也会生效。当前显式集只取与 coordinator/kanban 判定相关的 `kanban`、`workspace`、`McpMiddleware`、`TodoMiddleware`、`CoordinatorMiddleware`；`PluginMiddleware` 等来源准入仍按冻结快照（ARC-FROZEN-001），不因当前配置改写。
4. 按「冻结 flags + live coordinator」重新应用策略。

持久化快照字节不改写；运行中的会话不经过该路径。remote 判定使用本次已解析的配置来源与会话 MCP 声明，不使用 host startup 的配置来源。

### 旧快照的不可区分限制

本节是旧快照限制的唯一权威。快照只保存策略应用后的关闭集，不保存「策略插入」「显式关闭」「冻结期部署关闭」的来源；无法区分时按保守方向处理，不扩大 schema 猜测 provenance。

1. 旧快照 `coordinator-v1=false`：策略插入的 kanban / Coordinator 与显式关闭、冻结期部署关闭同形。live 开启且当前部署未关闭 kanban 时，这两项会被撤销（显式或冻结期部署关闭可能被重新打开）；当前部署关闭集随后重新合入，因此当前部署仍关闭的 kanban 保持关闭。
2. 旧快照 `coordinator-v1=true` 且 kanban 可用：策略插入的 Todo 与显式关闭同形。来源不明的 Todo 关闭一律保留，不擅自打开：live 关闭时保留；live 开启且当前部署关闭 kanban 时也保留。此时 Coordinator 关闭、Todo 也关闭，**与同配置新建会话不同**（新建会话 Todo 可用）。
3. 旧快照 `coordinator-v1=true` 且 kanban 已关闭：策略不会插入 Todo，现存 Todo 关闭必为显式，始终保留。Coordinator 关闭既可能是策略插入也可能是显式；live 开启且当前部署允许 kanban 时，策略项被撤销，显式 Coordinator 关闭可能被重新打开。
4. V1/V2 旧 blob 的 `runtime_env=None` 与 `legacy_embedded_environment=true` 无法区分真实远端和旧格式；live coordinator on 可能重新打开 kanban。这是旧格式的残余风险，不按当前远端事实反推。
5. V3+ 的 `runtime_env=None` 表示显式远端：kanban 在冻结期已不可用，live 重判不会重新打开。

旧 `kanban-v1` 的迁移规则：

1. 配置读取：`config.betas` 只有旧键时自动搬到 `coordinator-v1`；新旧同时存在时新键胜出。旧键在内存中删除并记录 `from/to` 日志，下一次权威保存时落盘清理。
2. 冻结快照：旧 blob 里的 `kanban-v1` 在恢复时归一化为 `coordinator-v1`；新旧同时存在时新键胜出。
3. 运行时代码只写新 ID；`find("kanban-v1")` 仍解析到新条目，供旧配置校验使用。别名解析只在 `canonical_id` 一处。
4. 旧 ID 只保留一个发布周期；移除条件是确认不再有需要读取的旧 settings / 冻结快照，并同步删除别名测试与迁移日志。

契约见 [35 Coordinator 模式与 Kanban](35-coordinator-kanban.md)。

[返回 01 总体架构](01-architecture.md) · [设计目录](README.md)
