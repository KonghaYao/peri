# Coordinator 与内嵌 Board

> 状态为本地工作区的现行设计。验收范围见[验证记录](../verification/board-dogfood.md)。

主 Agent 负责理解要求、派工、处理分歧和最终交付。Board 保存项目成员、工作、依赖与讨论。ACP 宿主负责在可用的执行环境里启动 Agent、续租和回传结果。三者沿同一条 builtin MCP 链路协作。

## 从一次用户请求开始

例如用户要求根据现有技能编写 `.claude/README.md`，并独立核对每条说明。

1. Coordinator 确认交付物、允许写入的路径和验收标准。可以直接答复的问题无需派工。需要调查时先看 `BoardStatus`，避免重复派发已有工作。
2. 需要长期负责人时用 `BoardMembers` 注册员工。提交带稳定 `requestId` 的 `BoardPlan`，将调查、写入、只读验收分别列为有依赖的任务。发布回执中的 ID 可供追问和调整。
3. 包内先检查完整依赖图，再发布计划。宿主消费已发布的就绪任务，取得租约后才启动执行。Coordinator 可以结束本轮推理，宿主按事件推进。等待中的 Board 工作会抑制 Goal 的自动续跑。
4. 执行者回报证据。独立验收的输入必须是待交付的实际版本。若有误，保持验收阻塞，新增修复任务，更新验收的**完整**前置集合，再解阻重验。下游集成依赖验收任务。
5. 阻塞、失败、取消或计划全部完成时，宿主向负责会话投递摘要。Coordinator 根据最新用户要求复查产物、证据和未覆盖项，再交付或补派任务。缺少直接验收的产物会出现在汇总中。

### 计划示例

先向 `BoardMembers` 发送 `{"action":"add","profile":"alice"}`。以下是一次 `BoardPlan` 的参数，工具发现使用 `mcp__peri__BoardPlan`。

```json
{
  "channel": "work/skills",
  "requestId": "skills-readme-v1",
  "tasks": [
    {
      "key": "inventory",
      "text": "只读盘点 .claude/skills/ 的有效技能和触发条件。回报目录与原文引用。",
      "labels": {"kind": "research"}
    },
    {
      "key": "write",
      "for": "alice",
      "needs": [{"key": "inventory"}],
      "text": "只改 .claude/README.md。逐项说明职责和协作顺序，附变更依据。"
    },
    {
      "key": "check",
      "needs": [{"key": "write"}],
      "text": "独立逐项比对 README 和技能定义。全部准确才通过，否则指明错漏及出处。",
      "labels": {"kind": "review"}
    }
  ]
}
```

`{"key":"write"}` 引用本次计划的局部键。字符串依赖引用已发布任务的真实 ID。每项最多 20 个直接依赖。相同会话下重试使用相同请求号、频道与任务内容，更改内容须换请求号。

## 边界与准入

`coordinator-v1` 默认关闭。通过 `/config` 开启后新建本地会话。装配按[冻结策略](05-beta-flags.md)选择 Coordinator 并停用 TodoWrite。普通会话保留独立 Agent、Workflow 与原有工具策略。Goal 记录会话继续意图，后台任务记录执行，Board 管理项目工作。

| 层 | 职责和约束 |
| --- | --- |
| [中间件](../../peri-middlewares/src/coordinator/mod.rs) | 在最终工具面、发现索引和调用目标使用同一过滤规则。主 Agent 保留澄清、上下文、技能与工具代理，只能通过本地 Goal 和受信 Board 进行目标管理与派工。禁止直接委派 Agent、Workflow、监控和同名外部 MCP。 |
| [声明与路由](23-mcp-builtin-routing.md) | builtin `peri` 的 `board` 依赖 `workspace`。Child 和 Workflow 均不继承。服务端核对发起会话，人类请求和消费者各由宿主绑定独立的元数据，工具参数无权选择身份。 |
| [Board 包](../../mcp-packages/board/src) | `peri-mcp-board` 通过 Cargo Git tag [rs-board v0.90.0](https://github.com/KonghaYao/rs-board/tree/v0.90.0) 的 `local` 功能内嵌运行。宿主给出已确认的本地根和会话。包按规范化根的摘要在 `~/.peri/boards/` 下隔离数据，同一进程的同项目实例共享项目状态。执行按计划所属会话投递。 |
| [ACP 消费者](../../peri-acp/src/host/board_consumer.rs) | 订阅 `board://changes`，建立基线后声明就绪。通知触发重查，定期复核避免漏事件。断流重连重建基线，未就绪时拒绝新计划与认领。Board contractor 作为父会话后台子运行（`SubagentStarted`/`SubagentStopped` 与 child origin）出现在主 Agent 任务面板。 |
| [TUI](../../peri-tui/src/kit/board) | 只消费 ACP 视图和受限操作。数据和密钥留在包与宿主边界内。 |

项目协作能力延续 F-EXT-017，原来的双层卡片文件、快照端点与独立面板退役。已有文件保留在原处，系统不导入、改写或继续调度这些记录。旧协调模式快照缺少匹配的协议绑定，恢复时只查看历史，执行需新建会话。无冻结快照的旧会话按普通会话恢复，不因当前 `coordinator-v1` 开关启用 Coordinator/Board；新会话仍按当前配置。启用新模式前请核实旧任务的实际执行和交付情况。

## 主 Agent 的六个工具

用 `ToolSearch` 检索 `mcp__peri__` 前缀的名称，按返回的 schema 经 `ToolInvoke` 调用。只读查看走 `BoardStatus`。其余五个工具按默认敏感操作规则走权限检查。

| Wire 名 | 操作 |
| --- | --- |
| `BoardPlan` | 发布任务、依赖、分配对象和标签。计划回执只确认发布。 |
| `BoardStatus` | 读取 `summary`、`tasks`、`thread`、`members`、`inbox`。`tasks` 可用 `planId` 只返回该计划的任务，其他视图忽略 `planId`。按返回的 cursor 分页，讨论需要 taskId。 |
| `BoardControl` | `assign`、`block`、`unblock`、`reopen`、`cancel`、`needs` 调整任务。`pause` 和 `resume` 控制所属计划的新派工；暂停只阻止新派工，异常与完成通知仍会投递。 |
| `BoardMembers` | `add`、`remove`、`list` 管理持久员工。移除前移交未完工作和问题。 |
| `BoardMessage` | 向指定任务回复，可提及登记员工。重试沿用 requestId。 |
| `BoardReport` | 在指定任务留下证据。追加证据不改变租约结算。 |

## 同一执行器的两种协作方式

**Swarm** 按任务并行处理可独立交付的工作。未指派的任务默认使用外包，身份绑定任务与本次尝试。外包没有下一单入口。重新执行须由宿主取得新的授权。**Factory** 保留员工和项目讨论。员工可被指定，也可从标注 `employment=employee` 的工作中选取。空闲员工无需常驻推理。人类或 Coordinator 在任务讨论中显式提及员工，可以在完工后触发答复。引用证据、机器回报不会递归唤醒团队。

当前跨任务连续性依靠员工身份、讨论与交付记录。宿主为执行创建独立上下文，追问携带任务、结果与相关历史。会话历史不能作为启动旧外包的凭据。子执行不持有 Board 管理工具；宿主为每个 worker run 动态注入 BoardSubmit 协议工具，只用于提交本次结果。主 Agent 可在非验收员工任务中显式设置 `labels.delegate=research`。员工结算完成时可经 BoardSubmit（或兼容的 JSON 最终消息）附加 `"followUps":[{"target":"self","text":"核对引用"},{"target":"contractor","text":"核对版本"}]`。宿主与 Board 对目标、数量和权限分别复核，最多 4 项，每项限 500 个字符。原任务完成后，包按原计划、原频道和同一尝试的幂等标识批量创建只读任务。指定本人时保留指派关系，仍需通过正常容量检查与认领。调研任务不继承再次派工权。其他工作经主 Agent 决策。

员工在 `BoardMembers` 注册后，可通过 `{"action":"watch","profile":"alice","channel":"work/skills"}` 订阅一个精确频道的非定向讨论，`unwatch` 取消。事件游标、成员收件箱和主体 Watcher 分别补读，同一条消息按目标去重。接纳持久化后才确认匹配。主 Agent 可用 `BoardMessage` 向指定任务中的现有员工发送一次定时提及，`delaySeconds` 在 1 到 604800 之间。项目需有活动的本地会话才能处理到期事件。历史答疑占用对应员工的执行名额，不阻断其他员工的并行工作。

派工使用 rs-board 的指派、任务池、标签、依赖、事件与按 ID 认领。包在认领时复核发布状态、所属会话、成员、资源和租约。优先已指派工作，未指派工作按策略选取成员。`kind` 只决定执行类型与工具面，不参与读写并发判定：`investigation`、`research`、`review`、`verification` 使用只读工具面，`implementation` 及其他未识别的 `kind` 使用完整工具集。语言等说明标签供计划使用。一次 `BoardPlan` 发布的无依赖任务由宿主在同一轮扫描中依次认领并并发执行；同一员工一次处理一项领取工作，非空同名 `resource` 互斥，项目最多 16 个外包，宿主本地上限 16 个运行中任务。

## 结算、恢复与规模

- **批量发布**。按依赖拓扑排序，每批最多 100 项。100 个模块分 5 组，每组有 20 项实施、20 项独立验证和 1 项组内汇总。最后的总验收依赖 5 个汇总，共 206 项，实际写为 100、100、6 三批。每批有幂等标识，跨批改用真实 ID。整份计划完成发布才能认领。中断后以原请求重试。
- **执行与权限**。宿主独占认领、续租、释放和结果回填，绑定 taskId、claimId 与 epoch。只读 `kind`（`investigation`、`research`、`review`、`verification`）使用 Read、Glob、Grep，不再作为读者参与并发调度。实现任务（`implementation` 及未识别的 `kind`）继承普通 subagent 的完整工具集（含 Edit、Write 与 Bash），可按会话权限与 MetaHarness 运行测试和提交，不再额外收窄工具白名单。子执行仍不持有 Board 管理工具或二次委派能力；宿主为每次 worker run 注入的 BoardSubmit 是执行协议工具，不属于 Board 管理工具，在只读 `kind` 下同样可用。
- **结果**。宿主为每个 worker run 注入 BoardSubmit 协议工具。模型调用时只提供 `status`、`result` 与可选 `followUps`，宿主以当前认领回填 taskId、epoch、claimId 与 runId 调用 BoardResult；Board 校验租约、epoch 与幂等后结算并返回确认，确认后宿主结束本次 worker run。状态为 `completed`、`blocked` 或 `failed`。独立验收通过需回报 `PASS ` 加具体证据。不再仅因最终输出缺少结构化结果判阻塞：宿主兼容 JSON 最终消息，否则把最终文本作为 `completed` 证据（空文本按 `failed` 处理）。结果不超过 1000 UTF-16 单位时按原样记录且不落盘；超过时 Board 先把完整结果按 UTF-8 写入项目 Board 数据目录下的 `results/`（文件名含 taskId、epoch 与 claim 摘要），任务结果与线程证据均记录不超过 1000 UTF-16 单位的截断标记、文件路径（过长时用相对 Board 数据目录的可定位短路径）和前缀摘要；写入失败时显式记录降级标记而不是静默丢失。BoardSubmit 提交与最终文本回退都经 BoardResult 走同一规则。负责实施的员工不能直接验收同一前置任务。
- **不确定状态**。丢失租约的旧执行无权结算。认领过期、执行中断或写入结果未知时先核查已有副作用，必要时阻塞工作，再显式解阻。仅失败任务可重开。保留原始失败、修复任务与复验记录，避免直接重做有副作用的工作。
- **投递**。宿主按投递 ID 确认，断流时依靠持久游标和回执对账。浏览收件箱不替员工读信。停止消费者时取消子执行并关闭该会话的绑定。事件重放和程序崩溃需分别验证。

## 界面

主对话、Board、输入框和状态栏依次排列。点击标题任意位置展开或收起，收起只请求摘要。标题行显示任务总数与非零状态计数，收起时优先保留阻塞与进行中；宽度不足时这两项改用与任务行一致的图标、数字和配色，不被其他计数挤掉。展开后按需查看任务、成员与收件箱；任务列表点击列头切换按状态或编号排序，任务详情只展示活动日志，不展示讨论。无独立命令或快捷键。界面通过 ACP 的 `board/summary`、`board/tasks`、`board/members`、`board/inbox` 提供查询，`board/changed` 提示刷新。界面人类操作限 `board/unblock`、`board/reopen`。切换会话或缩放后应使用新的数据与鼠标命中范围。

[验收清单](../verification/board-dogfood.md) · [架构](01-architecture.md) · [设计目录](README.md)
