# Beta 开关与生效时机

> 状态：现行设计。

`config.betas` 是按 ID 存储的布尔覆盖。它让宿主在装配时选定实验行为。成熟能力的长期参数由各领域定义，权限与审批由运行时策略裁决。[配置权威面](02-configuration-authority.md)

## 定位

ACP 开关的稳定 ID、描述、面板顺序由 [注册表](../../peri-acp-types/src/beta_flags.rs) 声明。条目默认关闭。当前 ACP 注册表包含 `coordinator-v1` 与 `async-compact-v1`。旧 `full-async-tools` 已退出注册表，Agent 委派按常态异步运行。[异步任务](16-session-async-tasks.md)

TUI 的本地 beta 开关（`history-window-v1`、`history-v2`、`quest-mode`）由 [配置投影](../../peri-config/src/betas.rs) 识别，只有客户端启动时消费。有效协议还取决于服务端在 initialize 中的选择；`quest-mode` 不请求服务端协商。

| 键 | 未配置时 | 显式设置与协商 |
| --- | --- | --- |
| `history-window-v1` | 尝试 V1 历史窗口 | `false` 关闭。需服务端回显 `peri.historyWindowV1` 才走窗口，否则保留已有分页。 |
| `history-v2` | 沿用 V1 路径 | `true` 请求 `peri.history`。V2 激活后使用独立的历史加载协议；请求 V2 却未被选中时显式失败。 |
| `quest-mode` | 保持 Chat | `true` 启用 Quest 消息区与新交互会话指令；`false` 保持 Chat。TUI 本地 beta，不进入 ACP 注册表与 ConfigPanel，不请求服务端协商；需重启客户端并新建会话（指令在会话创建时冻结）。 |

## 配置面接入

全局与工作区逐键合并，同名键采用工作区值。因此工作区可以用 `false` 覆盖全局的 `true`。非布尔值使该来源解析失败；未知键产生诊断并从有效设置剔除。保存走配置版本检查与字节 CAS。若两层设置恰好相同，来源诊断记录 Global，有效值不受影响。

`ConfigurationSnapshot::flags()` 保存已覆盖且已识别的值。对 ACP 开关，`is_enabled` 在缺省时返回 false。需要区别显式关闭和缺省的 TUI 开关读取 `value`，按上表决定启动行为。

## 消费契约

会话开关在装配时传入，子 Agent 与派生执行消费冻结策略。保存设置影响后续装配。TUI 本地开关需要重启客户端；Quest 还需新建会话。ConfigPanel 只按 ACP 注册表渲染行，空注册表不显示该区块；本地键通过 settings 设置，例如：

```json
{"config":{"betas":{"history-v2":true}}}
```

Quest 同样通过本地键开启，例如 `{"config":{"betas":{"quest-mode":true}}}`；默认关闭，未配置或显式 `false` 保持 Chat。

新 ACP 开关随能力实现登记，转正或退出时删除注册项。残留设置按未知键处理。验证可分别检查 [合并测试](../../peri-config/src/app_betas_test.rs) 和 [来源投影测试](../../peri-config/src/betas_test.rs)。

`coordinator-v1` 决定新会话是否激活 [Coordinator 与外部 rs-board](35-coordinator-board.md)。开启且能力可用时，Board 替换 TodoWrite，普通子 Agent 派发工具和提示一并撤下。显式关闭 Coordinator 槽位、`ToolSearch`、`board`、`workspace`、`McpMiddleware` 或部署的 `stdio_mcp` 或 `builtin_mcp` 都会使该模式不可用。远端、Vault 与 bare 会话也关闭 Board。上述情形下保留普通工具策略和 Todo 的原有开关。修改设置后创建新会话核验。

`async-compact-v1` 决定新会话的自动压缩是否采用 [实验性异步压缩](18-context-compaction.md)。开启时 `build_stage_context` 将冻结值投影为 `CompactContext.async_compact`，子 Agent 沿用同一冻结值；关闭或未配置时保持同步 Micro/Smart/Full。自动压缩总开关、shadow、手动 Full 与驻留上限不受该开关影响。该能力没有独立环境变量或 `config.compact` 字段。修改设置后创建新会话核验。

[返回 01 总体架构](01-architecture.md) · [设计目录](README.md)
