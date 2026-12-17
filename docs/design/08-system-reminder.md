# System Reminder 的来源、传递与显示

> 状态：现行设计。

System Reminder 让能力变化、任务结果与控制提示携带可验证的分类和受众。生产者提供正文及结构化语义，消息队列决定接收时机，每个出口按受众投影。因而同一条提醒可以对模型可见、对终端隐藏，也可以只供人阅读。[协议及过滤器](../../peri-acp-types/src/system_reminder.rs)

## 一条提醒的三个判断

| 判断 | 参与字段 | 例子 |
| --- | --- | --- |
| 内容表达什么 | `category`、`source`、`kind`、`severity` | 精确匹配来源与 kind 可区分 MCP 连接概览、外部订阅和工具结果；严重程度只用于展示/筛选。 |
| 去往哪个消费面 | `audiences`、`delivery` | Model、TUI、Diagnostics、Automation 可分别选择。Required 只在已声明受众内必达。 |
| 是否要求运行 | 队列 `MessageKind`、接收会话与激活策略 | Git ref 提醒以 Info 跟随正常循环消费。某些外部通知用 Defer，可在符合运行资格时唤醒。[消息与执行](10-agent-loop.md) |

Envelope 还含 `version`、`body`、可选 `summary` 及受限的对象 `metadata`。source、kind 使用稳定标识。category 是有限枚举，包含 Capability、Task、Lifecycle、Guidance、Security、ExternalEvent、Diagnostic 与历史兼容用的 Legacy。路由按字段判断，正文和本地化标题可以独立演进。

同一 `McpNotification` 来源可以承载普通事件和待处理结果。Receive 读取队列中持久化的处理策略，只有承担处理责任的后台结果才进入受保护结果集。被动 Info 可随下一次正常请求送达，仅面向界面的诊断仍按受众过滤。队列恢复也遵循这一规则。[队列恢复测试](../../peri-agent/src/agent/stages/receive_delivery_test.rs)

## Goal 续跑与阻塞唤醒

Goal 提醒会唤醒同一个任务。普通接续按用户最新要求、压缩摘要或会话中的工具结果继续执行。轮次只用于记录。只有验收证据覆盖所请求的结果才声明完成；一条路径受阻时，仍可执行的独立工作应继续。

当所有获准步骤都卡住时，调用 `goal` 的 `block`，用 `reason` 记录具体障碍。`resume_hint` 用来交接醒来时要检查的对象、条件满足后的第一步。旧调用只提供 `reason` 时，恢复提醒以已记录的原因和目标为依据。`retry_after_minutes` 接受 3 至 120 的整数，省略时为 15。每次重新 block 可以调整间隔与交接内容。会话中的定时提醒同时携带目标和此次阻塞信息，后来的用户暂停或改动优先。可恢复的 turn 错误沿用独立的 3 分钟重试，中断操作有副作用时先检查回执。[Goal 工具](../../peri-middlewares/src/goal/tool/goal_tool.rs) · [恢复调度](../../peri-acp/src/session/goal_state/recovery.rs)

## 信任与过滤顺序

可信来源由宿主构造 `TrustedSystemReminder`，反序列化成功只证明资料可解析。外部工具返回或用户粘贴相同的标签均不获得控制权限。边界检查版本、标识、受众唯一性、正文与摘要字节上限，以及 metadata 的大小、深度与节点数。未来版本和无效结构不能沿用当前控制语义。

1. 检查目标受众及 envelope 合法性。Legacy 仅在显式兼容的展示出口投影为可配置提醒。
2. Required 对该受众直接放行。DiagnosticOnly 只向明确允许它的诊断出口投递。
3. 可配置提醒按 `source + kind`、source、category、最低 severity、默认值依次判断。同一维度排除优先，高优先级已有决定时不再查低优先级。
4. 先过滤，再编码结构化通知或文本 fallback。持久层保存原始 canonical 提醒，多个出口可作不同决定。

## 出口和历史

- **模型。** 通过 Human-role 的受控文本块注入。可信运行期提醒与冻结 system prompt 各自保留所在层。兼容文本 codec 对属性和正文转义，限制解析输入与单消息提醒数。
- **ACP / TUI。** live 与 replay 使用相同出口规则，协商结果决定结构化 `system-reminder` 或有界文本 `system-reminder-fallback`，两者统一经 `peri/unstable_event` 下发，标准 `session/update` 不另发一份。未声明受众的内容也不能通过 fallback 泄出。
- **子 Agent 转发。** 父会话展示可携带 `source_agent_id`，展开时标注处理该提醒的子任务。其持久记录留在子会话；父会话的 live 转发仅是显示归属。
- **诊断。** 专用诊断 DTO 只含 category、source、kind、severity。程序匹配精确标识，模型和 UI 可独立使用正文或摘要。

旧 transcript 中可能混有普通用户文本与一个或多个提醒。兼容 parser 将二者分开，rewind 和输入框回填只取用户文本。旧 Compact 的文件回注、Skill 回注和摘要续接标记只按明确的历史形状识别。未知或不完整标签保留可恢复正文；解析结果仅用于展示或模型投影，不能恢复可信身份、改写用户输入或驱动授权。

验收可用同一条 Model-only、Tui-only、Required 和 Legacy 输入，分别检查 live、重放与文本 fallback 的实际输出。[协议测试](../../peri-acp-types/src/system_reminder_test.rs) · [消息历史](13-message-transcript.md)

[返回 01 总体架构](01-architecture.md) · [设计目录](README.md)
