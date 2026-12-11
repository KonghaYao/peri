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

会话开关在装配时传入，子 Agent 与派生执行消费冻结策略。保存设置影响后续装配。TUI 本地开关需要重启客户端。ConfigPanel 只按 ACP 注册表渲染行，空注册表不显示该区块；本地键通过 settings 设置，例如：

```json
{"config":{"betas":{"history-v2":true}}}
```

新 ACP 开关随能力实现登记，转正或退出时删除注册项。残留设置按未知键处理。验证可分别检查 [合并测试](../../peri-config/src/app_betas_test.rs) 和 [来源投影测试](../../peri-config/src/betas_test.rs)。

`coordinator-v1` 是 ACP 注册表中的唯一条目，默认关闭；它决定**新会话是否激活** Coordinator（含 Kanban）能力：开启且 kanban 能力未被关闭集关闭时，Kanban 替换 TodoWrite 并在会话发布时激活 Coordinator 模式。能力关闭优先于 flag：显式 `kanban=false`、`workspace` 传递关闭、`McpMiddleware=false`、`builtin_mcp=false`、远端 / Vault / bare 会话都保留 Todo 且不激活 Coordinator，`kanban/snapshot` 返回 `-32601 kanban_disabled`。

旧 `kanban-v1` 的迁移规则：

1. 配置读取：`config.betas` 只有旧键时自动搬到 `coordinator-v1`；新旧同时存在时新键胜出。旧键在内存中删除并记录 `from/to` 日志，下一次权威保存时落盘清理。
2. 冻结快照：旧 blob 里的 `kanban-v1` 在恢复时归一化为 `coordinator-v1`；新旧同时存在时新键胜出。
3. 运行时代码只写新 ID；`find("kanban-v1")` 仍解析到新条目，供旧配置校验使用。别名解析只在 `canonical_id` 一处。
4. 旧 ID 只保留一个发布周期；移除条件是确认不再有需要读取的旧 settings / 冻结快照，并同步删除别名测试与迁移日志。

契约见 [35 Coordinator 模式与 Kanban](35-coordinator-kanban.md)。

[返回 01 总体架构](01-architecture.md) · [设计目录](README.md)
