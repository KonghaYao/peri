# Beta 开关与生效时机

> 状态：现行设计。

`config.betas` 是按 ID 存储的布尔覆盖。它让宿主在装配时选定实验行为。成熟能力的长期参数由各领域定义，权限与审批由运行时策略裁决。[配置权威面](02-configuration-authority.md)

## 定位

ACP 开关的稳定 ID、描述、面板顺序与生效时机由 [注册表](../../peri-acp-types/src/beta_flags.rs) 声明。条目默认关闭。当前 ACP 注册表包含 `async-compact-v1` 与 `quest-mode`。旧 `full-async-tools` 已退出注册表，Agent 委派按常态异步运行。[异步任务](16-session-async-tasks.md)

TUI 本地 beta 开关（`history-window-v1`、`history-v2`）由 [配置投影](../../peri-config/src/betas.rs) 识别，只有客户端启动时消费。有效协议还取决于服务端在 initialize 中的选择。

`quest-mode` 同样在 ACP 注册表登记（ConfigPanel 可展示与切换），但由 TUI 在客户端启动时读取一次，不请求服务端协商。

| 键 | 未配置时 | 显式设置与协商 | 生效时机 |
| --- | --- | --- | --- |
| `async-compact-v1` | 关闭 | `true` 开启实验性异步自动压缩（见下）。 | 新会话 |
| `history-window-v1` | 尝试 V1 历史窗口 | `false` 关闭。需服务端回显 `peri.historyWindowV1` 才走窗口，否则保留已有分页。 | 启动客户端 |
| `history-v2` | 沿用 V1 路径 | `true` 请求 `peri.history`。V2 激活后使用独立的历史加载协议；请求 V2 却未被选中时显式失败。 | 启动客户端 |
| `quest-mode` | 新会话默认保持 Chat | `true` 作为新会话默认启用 Quest 消息区与任务引导指令；`false` 作为新会话默认保持 Chat。已登记 ACP 注册表与 ConfigPanel，不请求服务端协商。 | 启动客户端读取一次作为新会话默认；重启客户端后新建会话采用新默认。已有会话按会话模式（首请求经 consumer 确认受理后按实际生成的信封固定，或恢复时读取标记/按历史推断；历史未到不固定不落盘；partial/超时下的临时 pin 只写可被迟到历史重写的 marker）显示 UI 与发送信封，不随 beta 改变；`session/new` 冻结指令。 |

## 配置面接入

全局与工作区逐键合并，同名键采用工作区值。因此工作区可以用 `false` 覆盖全局的 `true`。非布尔值使该来源解析失败；未知键产生诊断并从有效设置剔除。保存走配置版本检查与字节 CAS。若两层设置恰好相同，来源诊断记录 Global，有效值不受影响。

`ConfigurationSnapshot::flags()` 保存已覆盖且已识别的值；已知键来自 ACP 注册表与 TUI 本地键（`history-window-v1`、`history-v2`）。对 ACP 开关，`is_enabled` 在缺省时返回 false。需要区别显式关闭和缺省的 TUI 开关读取 `value`，按上表决定启动行为。`quest-mode` 经注册表识别并由 `is_enabled`/`value` 消费，默认 false，workspace 显式 `false` 覆盖 global `true`。

## 正确实现规范

1. **注册表是唯一权威**：用户可见或 ACP 消费的 beta flag 必须登记在 `peri-acp-types/src/beta_flags.rs` 的 `BETA_FLAGS`，声明稳定 kebab-case id、canonical 描述与 `BetaFlagLifecycle`。ConfigPanel 只按注册表顺序渲染行并呈现生命周期，不得另写 flag 清单。键常量从 `peri_acp_types::beta_flags` 引用；`peri-config` 可以 re-export，不得再定义同名字符串常量。flag 转正或退出时删除注册项，残留设置按未知键忽略。
2. **配置与投影**：beta flag 只通过 `config.betas` 稀疏布尔覆盖表持久化，并经合并设置/`BetaFlags` 投影消费（默认 `is_enabled`，需区分显式 `false` 时用 `value`）。未配置、未知 id 与缺失快照一律按关闭；注册表不得声明默认开启条目。global → workspace 逐 key 合并，workspace 显式 `false` 必须能关闭 global `true`。消费方不自行解析配置文本或另建旁路开关。
3. **生效时机**：注册表用 `BetaFlagLifecycle` 声明实际生命周期，实现、UI 与文档必须一致：
   - `NewSession`：随新会话装配冻结，保存后新建会话生效，已运行会话不受影响（如 `async-compact-v1`）。
   - `Restart`：客户端启动时读取一次并写入运行开关，修改后需重启客户端；若指令或布局随会话创建冻结，还需新建会话（如 `quest-mode`）。
   - 不做会话内热切换。ConfigPanel 的区块说明与行标注必须如实反映生命周期，不得把 `Restart` 项描述为「新会话生效」。
4. **验证**：注册表约定测试覆盖唯一 id、kebab-case、非空描述、默认 false 与 lifecycle；投影测试覆盖默认关闭、显式 `true`/`false` 与 workspace `false` 覆盖 global `true`；ConfigPanel 测试覆盖注册表行渲染、切换写入 `config.betas[id]`、持久化与重读；消费入口测试验证只能由 beta 状态开启对应能力。

## 禁止事项

- **禁止使用环境变量作为功能开关或 beta flag 门控**（包括任何 `PERI_*_MODE` 形式，例如已移除的 Quest 模式环境变量）。不得在代码中读取环境变量决定功能/beta 是否开启，不得保留环境变量兼容别名，也不得在测试中夹带生产环境变量后门。功能/beta 开关只能经 `BETA_FLAGS` 注册表与 `config.betas` settings 配置及其快照投影生效；验证旧环境变量无效的测试只能动态拼接变量名，生产代码不得读取该变量。
- 禁止在 `peri-config`、TUI 或其他层维护与 `BETA_FLAGS` 重复的 flag 清单或同名常量定义。
- 禁止声明默认开启的注册表条目，禁止因配置缺失、未知 id 或快照不可用而开启能力（TUI 本地 `history-window-v1` 的显式缺省开启语义不属于 ACP 注册表约定，仍须在文档与测试中明确）。
- 禁止省略生命周期声明，或让 UI/文档把需要重启生效的 flag 描述为「新会话生效」。
- 禁止以环境变量或旁路配置替代 `config.betas` 的校验、持久化与投影。

## 消费契约

会话开关在装配时传入，子 Agent 与派生执行消费冻结策略（`NewSession`）。TUI 本地开关与 `quest-mode` 在客户端启动时读取一次并写入运行开关（`Restart`）；`quest-mode` 的值作为新会话默认，还需新建会话冻结指令，已有会话按自己的会话模式运行（首请求确认受理后固定，恢复时读标记或历史；历史未到不固定不落盘；partial/超时下的临时 pin 只写可被迟到历史重写的 marker）而不随 beta 改变。ConfigPanel 按 ACP 注册表渲染行，空注册表不显示该区块；行内用 `BetaFlagLifecycle` 标注生效时机（`Restart` 项显示需重启）。切换写入当前生效层的 `config.betas[id]`，经配置版本检查与 CAS 保存后再提交内存句柄。除面板外仍可通过 settings 设置，例如：

```json
{"config":{"betas":{"history-v2":true}}}
```

Quest 同样可经 `/config` 面板 Beta 区块开启，或写入 `{"config":{"betas":{"quest-mode":true}}}`；默认关闭，未配置或显式 `false` 时新会话默认 Chat。在面板或 settings 修改后需重启客户端并新建会话采用新默认；已有会话的 UI 与 Quest 信封由会话模式决定：首个请求经 consumer 确认受理后按实际生成的信封固定，恢复时读取本地标记或按历史推断（历史未到达不固定也不落盘），不随 beta 漂移；服务端指令保持创建时冻结版本。

新 ACP 开关随能力实现登记，转正或退出时删除注册项。残留设置按未知键处理。验证可分别检查 [合并测试](../../peri-config/src/app_betas_test.rs)、[来源投影测试](../../peri-config/src/betas_test.rs) 与 [注册表测试](../../peri-acp-types/src/beta_flags_test.rs)；`cargo test -p peri-acp-types --lib -- beta_flags` 约束注册表约定。


`async-compact-v1` 决定新会话的自动压缩是否采用 [实验性异步压缩](18-context-compaction.md)。开启时 `build_stage_context` 将冻结值投影为 `CompactContext.async_compact`，子 Agent 沿用同一冻结值；关闭或未配置时保持同步 Micro/Smart/Full。自动压缩总开关、shadow、手动 Full 与驻留上限不受该开关影响。该能力没有独立环境变量或 `config.compact` 字段。修改设置后创建新会话核验。

`quest-mode` 已登记注册表并由 TUI 启动时读取一次（`BetaFlagLifecycle::Restart`）。开启后作为新会话默认显示 Quest 消息区与任务视图、附加交互会话指令；不请求服务端协商，不改变服务端协议。修改设置后需重启客户端并创建新会话核验；已有会话按自己的会话模式（首请求确认受理后固定，恢复时读标记或历史）运行而不随 beta 改变，详见 [Quest 模式](55-tui-quest-mode.md)。

[返回 01 总体架构](01-architecture.md) · [设计目录](README.md)
