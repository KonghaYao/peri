# 会话 Cron 与后台任务

> **现行设计**　会话 Cron 只在内存中调度。本文定义计划、触发和会话执行各自能证明的事实。第 5 节说明计划与执行在底部任务区的分列展示，验收状态见[功能验收映射](../verification/feature-acceptance.md)。

**一条计划可以触发多次。调度器为每次实际生成的触发保留一条待提交指令。** 在交互式 ACP 会话中，宿主复核准入和本次审批后，尝试按原身份向所属会话提交指令。Agent 通过同一条 [RCRA 执行循环](10-agent-loop.md)处理输入。注册成功、输入入队、执行结束和结果送达分别需要证据。

**调度器实例决定计划的寿命。** 同一会话环境中的计划跨轮有效。释放实例即结束其周期调度权限。重新进入同一 thread 只按[会话持久性](17-session-durability.md)处理已有消息与工作意图。Cron 不建持久表，不从历史重新注册，不补跑实例消失期间的时间点。跨进程调度由 [Swarm Automation](62-swarm-registry.md)另行定义。

## 1. 计划、触发与执行

| 对象 | 身份 | 事实来源 |
| --- | --- | --- |
| 计划 | 所属会话环境、调度器实例和完整计划 ID | [Cron 调度器](../../mcp-packages/cron/src/scheduler/cron_scheduler.rs)持有表达式、指令、启停及下次时间 |
| 单次触发 | 同一归属内的 `(task_id, firing_id)` | `task_id` 指计划，`firing_id` 取原定 UTC 时刻。同一次重试沿用原值 |
| 会话输入 | 目标 thread 与 `delivery_id` | ACP 会话路径用[既有函数](../../peri-acp-types/src/cron.rs)从上述二元组派生消息 ID。[Thread MQ](14-thread-mq.md)确认接纳，Receive 确认移交历史 |
| 执行与交付 | 所属会话的消息、turn、attempt、工具调用及实际任务句柄 | Agent 决定执行终态，结果接收方确认交付。[会话异步任务](16-session-async-tasks.md)管理真实后台工作 |

[标准 MCP Tasks](https://tasks.extensions.modelcontextprotocol.io/specification/2026-07-28/tasks) 描述一次异步请求和最终结果。`cron_register` 在调度器接纳计划时同步返回。等待下个时刻无需创建一个长期处于 `working` 的任务。后续工具调用若返回真正的 MCP Task，沿原任务链登记。计划 ID、宿主后台任务 ID 和远端 Task ID 不能互换。

同一轮可处理多条输入，一条输入也可产生多个工具调用。仅凭时间接近、指令相同、审批交互结束或最近一轮成功，无法给某次触发判定业务成功。

## 2. 从哪里启动调度

先判断本次装配是否提供 Cron，再分别核对时钟驱动和输入消费者。能查到计划只说明调度器保存了配置。

| 入口 | 时钟与消费边界 |
| --- | --- |
| [交互式 TUI](../../peri-tui/src/launch.rs) 内嵌 ACP | 启用 Cron 时请求自动 tick。[MCP 池](../../peri-middlewares/src/mcp/client/mcp_client_pool.rs)按有效能力装配驱动。[会话桥](../../peri-acp/src/session/bridges.rs)跨轮消费 |
| [print](../../peri-tui/src/cli_print.rs) 与 [ACP stdio](../../peri-acp/src/host/stdio/mod.rs) | 装配参数关闭宿主自动 tick。仅据此不能推定有手动触发入口 |
| [独立 MCP 服务](../../peri-middlewares/src/mcp/builtin/standalone.rs) | 独立 Cron 工厂自带 tick，可以生成待发记录。单独启动服务不会提供会话审批、MQ 或 Agent 消费 |
| [Swarm 会话宿主](../../peri-swarm/src/actor/runtime/host_open.rs) | 此装配关闭内置 Cron 和自动 tick。Swarm 的自动化投递沿自己的路径运行 |

没有会话桥启动器时，另有[轮级转发路径](../../peri-agent/src/session/exec/stage_builder/session_setup.rs)只转交 prompt 给 [CronOwner](../../peri-acp-types/src/session/cron_owner.rs)。下文关于审批、稳定消息身份与回执的说明限定于 ACP 会话链。只传正文不能证明具备这些保证。

### 时间与变更

[调度器](../../mcp-packages/cron/src/scheduler/cron_scheduler.rs)按 UTC 解释表达式。墙钟决定到期时间，间隔和超时按[时间契约](28-time-runtime.md)处理。

- 注册和重新启用取生效时刻之后的匹配点。生效前的时间点没有执行义务。
- tick 发现到期时先保留待发记录，再从当前时间计算下一次。待发区满则保留原到期点。跨过多个匹配点时只生成原到期点的一次触发。当前列表无法据此还原所有跳过的时刻。
- 暂停停止产生新触发，旧的 `next_fire` 可能仍在字段中。显示和选择最近时间时必须同时检查 `enabled`。删除移除计划。两者都不会自动撤回已经生成的待发记录、已接收输入或真实后台任务。
- tick 与变更按调度器锁内的实际顺序生效。因容量不足而尚未生成的点仍属于计划。此时删除不会留下该点的待发记录。现有按计划时刻派生的 ID 本身不保证墙钟回拨后不会再生成同一时刻。

例如 `5 1 * * *` 对应上海时间每日 09:05。若在 12 月 10 日 09:06（UTC+8）注册，首次匹配为 12 月 11 日 09:05（UTC+8）。若计划早已启用，12 月 10 日也可能已经触发过。只看相同的下次时间无法区分两者。[工具回执](../../mcp-packages/cron/src/tools.rs)带 UTC，[当前面板](../../peri-tui/src/kit/panels/cron/cron_panel.rs)与底部计划行按[部署本地日历](../../peri-tui/src/kit/cron_format.rs)显示日期和时间，并标注 UTC 偏移（如 `12-10 09:45 UTC+8`）。标注时区只消除「同一天几点」的歧义；仍没有执行或调度健康证据时，这些行只描述计划。

## 3. 一次 ACP 触发能确认到哪里

```mermaid
flowchart TD
    T["到期并保留触发"] --> B["会话桥读取待发记录"]
    B --> C["本地转发通道接收"]
    C -->|"桥的确认到达"| K["移除匹配待发项"]
    C -->|"宿主独立处理"| A{"本次准入与审批"}
    A -->|"未获准"| D["不提交原指令"]
    A -->|"获准并复核队列"| Q["按消息 ID 提交 MQ"]
    Q -->|"可消费输入"| R["原会话 Receive"]
    Q -->|"提交报错"| F["宿主记录错误"]
```

1. [会话桥](../../peri-acp/src/session/session_cron_bridge.rs)通过 [MCP 消费路径](../../peri-agent/src/session/cron_events.rs)读取 `cron://triggers`。转入本地通道后即可调用 `cron_acknowledge`。当前确认按两个 ID 移除全部匹配项，未知 ID 也可返回确认文本。只要同一触发持续出现在该桥读到的待发列表中，确认重试不会重复本地转发。记录消失后再出现，或桥被重建时，这项去重不再成立。
2. 注册时的工具审批与到期后的[本次审批](../../peri-acp/src/host/prompt/prompt_turn.rs)各有作用域。当前 Bypass 模式按策略放行，其他模式须由[宿主交互](../../peri-acp/src/host/execution.rs)取得本次明确批准。缺少有效批准不能提交原指令。失败提示遵守[提醒受众](08-system-reminder.md)，不能借提醒重新执行被拒指令。
3. [宿主续跑](../../peri-acp/src/host/continuation.rs)复核目标队列绑定与关闭状态，将完整指令作为 `CronTrigger` 来源的 Defer 提交。原会话决定何时消费。当前续跑处理把多种成功入队回执归为同一分支。列表没有逐次执行或结果送达记录。

图中两支可以独立结束。**现有 ACK 只对应待发项清理。** 宿主后续拒绝审批或未能入队时，待发项也可能已经消失。待发为空、下次时间推进、转发成功都不能证明消息已入队。

### 解释队列回执

| [存储回执](../../peri-acp-types/src/session/mq.rs)或观察 | 可以得出的结论 |
| --- | --- |
| `Inserted` | 本次接纳。可使用实际入队时间 |
| `Existing` | 原项已在队列，沿用原接纳时间。不能计为另一次接纳 |
| `AlreadyHandedOff` | 此 thread 历史已有该 ID。返回条目由请求投影，时间不能当作实际入队时间。队列不会为它再次发出唤醒，但现行宿主把成功回执合并处理，仍可能尝试调度 |
| 超时、取消等待或查不到待发行 | 独立写入可能尚在进行，行也可能已移交或撤回。核对在途写入和历史，证据不足保留未知 |

[队列门面](../../peri-acp-types/src/session/message_queue/message_queue.rs)与[历史比对](../../peri-resources/src/sessions/mq_rows.rs)有各自边界。同 ID 的历史命中不能单独证明 Cron 正文一致。判断某次指令的处理需核对目标、来源、触发身份和内容。仅凭缺行无法授权重发。模型实际处理、可归属的执行终态和特定接收方的结果回执仍须分别观察。

## 4. 归属、授权与释放

以下边界沿用[跨模块架构契约](../standards/architecture-contracts.md)。是否在每个入口得到验证，另看验收映射。

- **协议边界。** 宿主经标准 MCP 资源读取、工具调用或已协商订阅取得业务数据，同进程也不能通过共享表或 downcast 兜底。客户端经 ACP 查询和操作。TUI 不驱动调度，不直接调用 Agent。[响应缓存](24-mcp-cache.md)不证明当前状态或授权。不能据缓存重建计划、接纳触发或替代失败的协议读取。
- **权限边界。** 会话 ID 用于定位。受信调用身份、能力准入和目标归属各自校验。模型目录隐藏与服务端授权分开。当前[声明表](../../peri-acp-types/src/builtin_mcp/v5/tools.rs)隐藏确认工具，[处理器](../../mcp-packages/cron/src/server/cron_mcp_server.rs)按 URI 和参数分派。仅凭工具不可见不能断言普通调用已被拒绝。宿主专用操作应由服务端核对受信调用资格与会话范围，不能信任调用方自行填写的身份。
- **能力关闭。** 复用[单出口声明与有效能力](23-mcp-builtin-routing.md)。[v5 能力声明](../../peri-acp-types/src/builtin_mcp/v5.rs)是内置能力的声明源。同一冻结策略约束发现、调用、指令和补全、子任务继承、资源读取、订阅、驱动、桥及客户端投影。明确关闭或失权时撤下对应入口和活动，清除旧值和操作。不能连带关闭同出口的其他能力或外部同名服务。
- **会话边界。** 一条 ACP 连接切换当前会话须遵循[连接协议](40-acp-protocol.md)，先成功关闭或删除旧绑定。只读历史不建立执行资格。计划只随原调度器实例存活。重连若仍指向原实例，以重新读取的事实为准。相同 thread ID 不能证明实例相同。
- **停止与关闭。** 取消一轮、撤回消息、删除计划各有入口。Agent 决定取消与激活资格。审批等待与提交、自动激活之间可能发生 Stop 或换代。按会话停止契约，旧审批或迟到唤醒不得覆盖更新的停止决定。正常关闭先停新准入，协调审批、在途写入和任务收尾，按 `ARC-HOST-SHUTDOWN-001` 排空。不得持会话或资源注册锁等待关闭、join 或外部回调。未确认排空报告 `Incomplete`，保留实际清理责任供重试。
- **异常退出。** 进程内计划、待发记录与在途身份随实例消失。已进入 MQ 或历史的消息按原存储契约处理。无跨进程执行恢复、追发或恰好一次副作用保证。

## 5. 计划如何与后台任务共同展示

```mermaid
flowchart TD
    M["Monitor 返回 MCP Task"] --> B["会话后台任务目录"]
    W["Workflow 运行资源"] --> B
    B -->|"ACP 任务事件"| E["执行活动"]
    C["Cron 计划资源"] -->|"ACP 计划查询"| S["计划快照"]
    E --> P["任务面板"]
    S --> P
    E --> U["最底部任务区"]
    S -->|"计划行"| U
```

[Monitor](26-monitor-mcp.md)通过[工具桥](../../peri-middlewares/src/mcp/tool_bridge/task_start.rs)登记为通用 MCP 任务。[Workflow](../../peri-acp/src/host/workflow_projection.rs)从运行资源映射到后台任务目录。两者都可以产生执行行。通用 MCP 行的可用操作取决于真实绑定，不能从文案推断专用详情或取消目标。

模型工具 `cron_list` 与资源 `cron://jobs` 读取同一调度器。[ACP `cron/list`](../../peri-acp/src/host/requests/cron.rs)读该资源，TUI [采样会话服务](../../peri-tui/src/kit/service_snapshot/session_services.rs)，再由[快照提交逻辑](../../peri-tui/src/kit/service_snapshot/commit.rs)向 `CRON_JOBS` 发布计划。`/cron-list` 和 `/tasks` 消费计划快照。[最底部逐行区域](../../peri-tui/src/kit/bg_task_area/bg_task_area.rs)消费 `BG_DISPLAY`，并从 `CRON_JOBS` / `CRON_PROJECTION` 读取计划行：执行行与计划行分列，计划行由同一份[行计划纯函数](../../peri-tui/src/kit/bg_task_area/rows.rs)供绘制与命中共用。[上方状态栏](../../peri-tui/src/kit/status_bar.rs)另从 `BG_DISPLAY` 的活跃执行行按稳定 `task_id` 去重计数（包含通用 MCP）。两处的可见性分别判断。

### 底部区域分列展示的判据

**底部任务区已能展示仅计划的情形：在有展示空间、会话有效且已取得成功快照时，仅有一条明天到期的启用计划，也会出现在最底部。** 下列判据沿用这项边界，只涉及现有计划的展示。它不要求新增 MCP Task、修改 ACK、增加历史存储或启动新的轮询器。

| 情形 | 可观察边界 |
| --- | --- |
| 等待中的计划 | 计划时间应标明日期和时区。暂停项和无匹配项不贡献最近时间。没有调度健康证据时只描述计划 |
| 与执行并存 | 分别展示计划和执行。计数按当前来源、稳定身份和真实活跃状态去重，包含通用 MCP 活动。历史回放、仅待交付、终态短暂保留和等待计划都不增加运行数。计划不改变忙闲、锁、唤醒或取消资格 |
| 首读、空与失败 | 首次加载和成功的空快照都不占计划行，只有后者表示零项。不可用与读取失败分别呈现。仅在同一作用域且仍有权限的暂时失败时可保留标记过期的只读值。失败应允许重新查询。其他服务的错误不能单独证明 Cron 失败 |
| 切换、重连或迟到更新 | 检查会话、连接代次、前端重置和来源连续性。身份改变、失权或无法证明仍为同一实例时，同步撤下旧列表、计数、选择、命中和操作，按资格重新取数。计划与执行独立更新。迟到响应直接丢弃，不能清除当前有效视图 |
| 查看与操作 | 查看只定位完整 ID，不能复用会触发 toggle 或取消的行激活动作。顺序改变仍按 ID 定位。目标消失或确认内容改变时停止操作并提示。变更按原操作作用域和完成门去重，超时或放弃等待后先回读 |
| 可用高度变化 | 维护消息与输入的空间。空间受限时可合并计划摘要。无可用行则回收高度和命中，保留键盘查询入口，尺寸恢复后按当前快照重绘 |

例如，四条启用计划、没有实际执行时，紧凑显示可写作 `◷ Cron  4 已启用 · 下次 12-10 09:45 UTC+8`。打开列表只查看计划，不改变启停状态。

按[面板契约](52-tui-panels.md)和 [TUI 标准](../standards/tui.md)处理布局、键鼠与前景遮挡。显示和点击共享最近完成帧的几何，动作执行前复核目标。业务投影与副作用留在应用层，公共组件只做展示与局部交互。渲染不请求服务、不写 atom。静态等待不会因每次 tick 唤醒整棵视图。按显示列宽处理截断，复用主题及中英文界面文本，切换语言后更新，不能只靠颜色区分状态。

这些判据不表示客户端已提供全部交互或新鲜度信息。[服务采样](../../peri-tui/src/kit/service_snapshot/session_services.rs)分别保存 plugin、MCP 与 Cron 的错误，[快照提交](../../peri-tui/src/kit/service_snapshot/commit.rs)分别发布，一个来源失败不证明另一个失败。[点击路由](../../peri-tui/src/kit/bg_task_click.rs)覆盖计划、摘要与重试目标，动作执行前按稳定 ID 复核。仍没有可核对的状态时，保留未知。

错误详情与诊断遵循 `ARC-SECRET-001`，保留原始错误和原因链。底栏可以只显示状态、短摘要和授权详情入口。受众、长度限制、终端控制字符处理与诊断保真独立。

## 6. 契约检查入口

- **调度与授权**　[时间和启停](../../mcp-packages/cron/src/mod_test.rs)、[真实 MCP 资源及确认](../../mcp-packages/cron/src/server_test.rs)、[会话隔离和关闭能力](../../peri-acp/src/host/requests_cron_test.rs)。核对实例释放、跨轮、无自动驱动和审批拒绝。确认记录不能替代执行结果。
- **队列与关闭**　[队列存储](../../peri-resources/src/sessions/resources_mq_test.rs)、[会话消息契约](14-thread-mq.md)。区分在途写入、历史命中、撤回与未知，验证停止和关闭不误报成功。
- **终端展示**　[快照](../../peri-tui/src/kit/service_snapshot_test/cron_refresh.rs)、[底部点击](../../peri-tui/src/kit/bg_task_click_test.rs)、[面板场景](../verification/tui-integration-cases/13-panel-display.md)。从实际注册到关闭面板后的底部绘制，分别检查有无执行、失权、切换、重排和窄屏。仅有组件断言不能证明整条路径成立。

[总体架构](01-architecture.md) · [时间契约](28-time-runtime.md) · [TUI 数据流](50-tui-data-flow.md) · [设计目录](README.md)
