# Coordinator 模式与 Kanban 双层任务模型

> 状态：现行实现与已批准目标分列。已实现新会话冻结、工具筛选、普通 Agent → lead → worker 委派、工作区 task → item 持久化、只读查询、TUI 轮询与状态栏。事件推送、跨会话广播不作为现有保证。适用于工作区级任务协调；覆盖工具面例外（ToolSearch / Monitor / Workflow / Goal），不覆盖跨工作区聚合与在途执行恢复。

Coordinator 用会话级模式把工具面收缩到 `Kanban`、`Agent`、`AskUserQuestion`，以及只读的 skill 指令工具 `SkillTool` / `DiscoverSkillsTool`；`ToolSearch` / `ToolInvoke` 作为受限入口保留，只暴露能力开启的 Monitor、Workflow 与会话 `goal`。`Kanban` 是工作区唯一的 task → item 两层持久看板。`coordinator-v1` 开启且 `kanban` 能力可用时，新会话在发布时默认进入该模式；模型不能自行开关。执行由 `Agent` 子任务承担，完成由独立 verifier 判定，各级 Agent 共享工作区看板；Workflow 可编排多阶段 Agent 工作，但不能替代独立验收。

**版本边界。** 在 `agent-v5.8.1` 和 `e20e4c2`，派发、验收和看板登记不是一个事务；旧轮次的验收不会因所有重派路径自动失效。同任务回执互斥检查、重派全面重验、`expected_attempts` 写入保护及折叠行回执/跳过提示属于独立的配套补丁，不能从上述版本推定可用。仅应用文档更新不会改变这些行为。基线实现见 [写入路径](../../mcp-packages/kanban/src/tool/handlers.rs) 与 [底部展示](../../peri-tui/src/kit/message_area/footer_kanban.rs)。

## 1. 目标与边界

**目标**

1. 让 coordinator 用一个持久、可审计的两层任务板管理工作区级任务。
2. 用用户控制的模式切换把 coordinator 的工具面收缩到 direct 核心工具与受限 deferred 入口。
3. 把任务构建、标注、分派、验收串成一条可重放的流程。
4. 让 TUI 能看到工作区看板，而不是 turn 级的扁平 todo。

**非目标**

1. 不做跨工作区聚合、分布式锁、自动合并，也不提供组级汇总、暂停或原子取消。
2. 不恢复在途 turn、不重建后台任务、不把看板变成执行 journal。
3. Workflow 不是所有工作的默认执行器；流程化、有依赖、构成单一交付物的工作应交给 Workflow 编排，结果仍需独立 verifier 与看板记录。
4. 看板 task 与会话 Goal 不自动同步；`goal` 只表达续跑/阻塞意图，不参与看板调度。
5. 不自动迁移已有的 TodoWrite 列表。
6. 不读取、不迁移、不删除旧 `goal-*.md` 文件；旧文件静默不可见。

## 2. 责任与执行路径

| 组件 | 责任 | 不负责 |
| --- | --- | --- |
| 用户 / TUI | 查看看板与模式状态；取消后台任务 | 不直接编辑看板、不切换模式 |
| CoordinatorMiddleware | 持有会话级模式状态；按单一授权谓词过滤 direct 与允许的 deferred；注入协调提示词 | 不读文件、不执行任务 |
| `ToolSearch` / `ToolInvoke` | 在 Coordinator 下按同一 allowlist 发现与代理调用允许的 deferred 工具 | 不扩大白名单；不绕过审批 |
| Monitor（v5 能力 `monitor`） | 启动、读取、停止、枚举会话内受监控命令；输出作为观察证据 | 不执行实现工作；输出不是验收结论 |
| Workflow（v5 能力 `workflow`） | 启动与查询后台 Agent 编排；`WorkflowKill` 终止运行 | 不替代 executor / verifier；不是看板状态权威 |
| `goal`（GoalMiddleware） | 记录当前会话的续跑/阻塞意图 | 不与看板 task 同步、不写看板 |
| `mcp-packages/kanban`（v5 能力 `kanban`） | 解析、校验、读写 task/item；生成 id；提供 `Kanban` 工具与 `kanban://` 只读资源 | 不分派、不验收；不负责会话能力开关 |
| Agent 工具 | 启动或联系子会话、传递普通消息并返回回执 | 不解析卡号和路径、不读写看板或任务材料 |
| Lead | 拆分整项交付、管理 worker、整合证据 | 不代替独立验收 |
| Worker | 执行分工、更新进度并向 lead 汇报 | 不向下派单 |
| Executor | 执行 task，回传改动、命令与证据 | 不自判完成 |
| Verifier | 按验收项独立核对，回传 PASS/FAIL | 不改实现代码 |
| ACP Host | `kanban/snapshot` 的薄适配器：flag/admission 门控后读一次会话 MCP 资源并解包 envelope | 不读 store、不解释任务语义 |
| TUI 面板 | 只读展示两层任务板与状态 | 不写看板、不触发分派 |
| 会话 Goal | 当前会话的续跑/阻塞意图 | 不与看板 task 自动同步 |

### 项目团队配置

`/build-teams` 是可调用的内置技能。先发现工作区已有的角色和实际工具，按交付物、写域和验收责任组成最小团队；经授权才通过 Agent 写入项目级 `.claude/agents/<id>.md` 定义，按资源目录及实际派发核对，不把文件存在当作激活。任务仍只落既有 Kanban。用已验收任务的证据复盘分工，先调整后续派发，再按必要性做可回滚的角色变更；保留仍在使用或可恢复的旧定义。技能不会热改已有线程、扩大工具面或安装复盘调度器。

### 主动并行与前瞻探索

这是 Coordinator 和 lead 的派单策略，不是新的调度器，也不会改看板状态机。由单一 owner 派发；`expected_attempts` 只保护启动后的看板登记，不是启动锁。登记失败不等于没启动，先对账并确认已有执行停止后才接替。分别在首派、收到局部结果和准备等待时，只在当前授权目标范围内检查每项未分派的输出是否已取得自己的直接输入。无关的就绪卡可一起推进；一个较大交付物由同卡的 lead 启动内部 workers，或交给已经接手其阶段的 Workflow，不能在看板上绑定第二个 executor。只在同一个消费者确实需要全部结果时才汇合；在线时 A 的本地检查不需要等无关的 B 跑完；lead 冷恢复可能先等待已有 worker 结算与对账，不能因为没消费回执就重派。

前瞻探索只接受对待定方案仍有用的只读问题，明确消费者、固定输入和失效条件。它在已有授权的范围内收集证据，不提前推进未 ready 卡、执行写入或出具最终验收。通用 `explorer` 仍继承父工具，不能凭角色名判断安全。确认实际生效的工具、作用域和隔离；若所选角色在当前运行及可能的恢复路径都无法确认约束，则不派前瞻子任务，改为顺序处理或使用当前会话已经允许的读取工具。Coordinator 本身不新增这些工具。项目角色白名单约束该定义被实际加载时的工具，不能作为跨恢复权限保证；宿主钩子和工具约束也是两个边界。引用到工作树的路径也不会因附了 commit SHA 自动冻结。没有稳定输入或实际只读工具时，延迟或降级，不声称已验。共享工作树、index、设备或可变 fixture 必须串行或证明隔离，不能仅以文件不同判断。

**路线判断与资源交接**

Coordinator 按看板顺序调度授权范围内的就绪卡。`ready_candidates` 含 `pending`、`blocked` 和 `failed`，须复核阻塞原因、验收项和依赖后显式转为 `ready`。首派给 lead 就说明目标差距、什么证据会改变路线、哪些决定须上报、资源限制和长任务期间可并行的工作。由 lead 在卡内收到局部结果时做判断。给在线 lead 的补充消息入队不代表已读，也不会打断在途工具。

优化任务按同一负载、基线、目标方向与数值、正确性要求核算端到端差距。每次关键回报都核对能同时兑现的收益上限，重叠部分只计一次。缺数据先取最小对照。上限不足、必要条件可疑或测量冲突时，找能区分两种解释的最小实验。需要独立调查时，lead 在上述只读边界内按不同问题各派一次新线程（指明 `subagent_type`，`fork: false`，省略 `resume_thread_id`）。先给事实与固定材料，请调查者提出可证伪的预测，再分享原推理。共享资料仍可能暴露旧判断。没有新证据或预算耗尽就停止调查。确认前提被推翻后，等相关写入停止、复核已有产物再换路线，超出已授权计划先请用户确认。

长任务启动时就安排已就绪、隔离且值得承担返工风险的准备工作。lead 在卡内优先缩短关键路径。明确稀缺资源的占用者和释放证据，确认已释放、版本匹配且实验前提仍成立后才能复用。没有合格工作时，只有存在在途任务或已确认的唤醒事件才等待通知。若仅在等外部设备且无释放通知，报告阻塞和恢复条件。缺可靠时钟或唤醒机制时不承诺定时复查，不为未就绪候选预留设备。

**执行场景验收（不是运行时承诺）：**

固定任务、模型、工具和预算，比较实际派发、回报去向与下一步动作。提示词测试只核对模式开关和指令内容。

- **局部提速**　当前延迟已降至 90 ms，目标 60 ms，整条路线最多再省 10 ms。需要新视角且有合格只读通道时，应在无关长测结束前看到独立调查启动回执。若两项可兼得的实测收益合计能省 30 ms，可继续原路线。普通小任务仍只派一次执行和一次独立验收。
- **快慢包**　分别覆盖直属 Agent 和同卡在线 lead。A 返回后，无关的 B 仍在运行时，A 的本地检查已启动。依赖 A、B 的整体验收不能提前启动。
- **单 GPU**　假设 A 占卡 20 分钟，B 的独立准备需 12 分钟、占卡需 8 分钟。准备与 A 同时启动、释放核实后立即切换时共需 28 分钟。这是推演。若 A 推翻 B 的前提，B 不上卡。
- **前瞻与变更：** A 写当前工作树时，在实际工具面已核实的只读路径上同时调查固定基线 B 的契约；等待一项会改变 B 结果的决策或输入版本时，不提前派 B。将 B 的晚到旧证据送达，不能被记成新 attempt 的结果。
- **验收疑点**　即使各卡均已完成，若计时可能漏算 GPU 同步，仍要核实测量依据。证据充分即结束。
- **缺少安全通道**　只有权限未核实的 `explorer` 时不派并发调查。lead 可在原权限内查证或顺序处理。无 lead 时 Coordinator 仅据回报和看板重评，说明未独立复核。
- **降级：** lead、必要读取工具或预算缺失时，记录具体阻塞，继续无关授权工作；不得用额外的 executor 覆盖本轮回执、重新手派 Workflow stage 或轮询等待。

### 2.1 同目录共享与委派

```mermaid
flowchart TD
  C[Coordinator] -->|整项委托| L[Lead]
  C -->|单项执行| E[Executor]
  C -->|独立验收| V[Verifier]
  L -->|验收项或独立任务| W[Worker]
  W -->|证据路径与短结果| L
  L -->|汇总| C
```

**三套独立的操作**

| 操作 | 入口 | 责任 |
|---|---|---|
| 创建或联系子会话 | `Agent` | 按原有工具约定传递普通消息和线程回执 |
| 记录与查询任务 | `Kanban` | 管理任务、验收项、状态和执行回执 |
| 查阅与交付材料 | `Read`、`Write` 等工作区工具 | 按需读取或写入文件 |

同一工作区的会话、各级 Agent 和 Workflow 读写同一块看板。所有任务和验收项都可见。`owner_session`、`assignee` 和父子关系只用于追踪。完整详情视图可以减少接收方的上下文占用，不改变可见范围。

文件路径、卡片编号和验收项编号在消息里只是文字。发送方自行选择怎样表达，接收方按任务需要查询。没有专用消息格式，也没有隐式读取、内容注入、状态校验或状态同步。Coordinator 仅提供工作指引和可用工具范围，不替换 `Agent` 的描述、参数或实现。没有看板或文件时，一条普通消息也能启动委派。

**交接示例**

1. Coordinator 用 `Kanban` 记录任务、验收项和已有材料的位置，核对依赖与状态，选择已就绪的任务。大型交付物用现有的 `subagent_type` 选择 `lead`。示例中的省略号用真实 ID 代替。

```json
{"subagent_type":"lead","prompt":"负责 task-…，按卡片要求交付并附检查记录。"}
```

2. Lead 主动调用 `Kanban`，用 `action=get_task`、`view=full` 和对应的 `task_id` 获取最新内容。接收方也可以直接使用 `Read` 查阅约定文件。涉及不同工作目录时，发送方应附上明确的绝对路径。
3. Lead 为可并行的部分划分工作范围。可以共享父卡下的验收项，也可在看板上新建独立任务。下面的分工只用文件引用。

```json
{"subagent_type":"coder","prompt":"按 /repo/docs/parser.md 实现解析器，把测试证据写入 /repo/out/parser.log。"}
```

4. Worker 查阅所需材料并用短消息交回结论、路径和阻塞项。Lead 负责合并与检查，结果通过直属父会话的消息队列逐层返回。发起人用 `Kanban` 登记执行回执和验证结论。Coordinator 另开 `verification` 线程独立验收整体交付物。遇到缺卡、无效路径或过期状态，由接收方报告问题，双方核对后再继续。

**委派边界**

- 顶层新建本地 `lead` 时，会话装配为其绑定一层 `Agent`。同名定义沿用项目、内置、插件的既有查找顺序，定义必须允许 `Agent`。远端 `mcp__…` 定义、普通子代理、fork 和 worker 不获得向下委派能力。子链不能再新建 lead。
- 中间层可以用原有 `resume_thread_id` 联系和恢复直属 worker。冷恢复不根据标题或消息重新授予下派能力。取消中间层会传递给其 worker。
- `lead` 委派独立于 `coordinator-v1`。关闭模式后，顶层仍可发普通消息启动 lead，且保留普通会话原有的等待策略。
- 取消、失去运行句柄或停止钩子仍走原有收尾流程，已开始的收尾窗口不会被延长。

### 2.2 结果回传

| 时点 | 接收者与行为 |
| --- | --- |
| 启动委派 | 发起方得到任务与线程回执，可继续做其他工作。Coordinator 可以先结束当前回合。 |
| 一名 worker 完成 | 按保存的收件人提交终态与结果。常规委派通知直属 lead，允许乱序处理，其他 worker 继续运行。 |
| lead 收到回报 | 处理该条消息并按需派出下一批。Worker 的终态投递与后台检查各有 120 秒等待上限，已结清的等待不限制新一批 worker 的执行时间。 |
| lead 正常结束 | 所有受管任务已结算且必处理消息已消费。lead 向上交付整合结果。Coordinator 收到后才发起独立验收。 |
| 投递超时、取消或错误 | 按既有交接、取消、失败机制处理。未完成的交接保留待处理项，不能算作成功。 |

父子关系由 `parent_thread_id` 记录。显式恢复沿用[结果路由约定](17-session-durability.md)，收件人由登记的 `completion_target` 决定。看板状态、启动回执和界面上的停止事件都不能单独证明父线程已消费结果。

## 3. 领域模型与状态机

| 层 | 含义 | 生命周期 |
| --- | --- | --- |
| Workspace | 看板归属的根；一个工作区一个 kanban 目录 | 长期 |
| Task | 可独立分派、独立验收的工作单元；一个文件 | 持久 |
| Item | task 内的验收检查项；不是分派单元 | 持久 |
| Coordinator 模式 | 当前会话是否收窄到 direct 核心工具与受限 deferred | 会话内、内存、重启重置 |
| 会话 Goal | 现有 Goal 工具的当前执行意图 | 会话内、内存 |

**Task 状态**

| 状态 | 允许迁移 |
| --- | --- |
| `pending` | `ready`、`cancelled` |
| `ready` | `running`、`pending`、`blocked`、`cancelled` |
| `running` | `verifying`、`blocked`、`failed`、`cancelled` |
| `blocked` | `ready`、`failed`、`cancelled` |
| `verifying` | `done`、`failed`、`running` |
| `failed` | `ready`、`cancelled` |
| `done` | 终态 |
| `cancelled` | 终态 |

**Item 状态**

| 状态 | 允许迁移 |
| --- | --- |
| `pending` | `in_progress`、`done`、`skipped` |
| `in_progress` | `done`、`skipped`、`pending` |
| `done` | `pending`（重开） |
| `skipped` | `pending`（重开） |

**强制校验**

1. `pending → ready`：所有 `depends_on` task 必须 `done`；至少一个验收 item；无依赖环。
2. 每次实际进入 `running` 都需 `executor_task_id` 与 `child_thread_id`；`attempts` 加一（溢出拒绝）。再次派发重开全部 item，包括之前跳过的检查；首次派发不重置预置项。验证中同一执行回执重放不重开。
3. `running → verifying` 和 `verifying → done`：须保有执行与子线程回执，且 `verifier_task_id` 不得与 `executor_task_id` 相同。这只排除显式复用同一回执，不证明独立性。
4. `verifying → done`：所有 item 为 `done` 或 `skipped`，且至少一个 `done`。
5. `blocked`、`failed`、`cancelled`：必须带 `reason`。
6. 没有组级完成：`done` 不要求其他 task terminal；调用方只能对 `query` 结果自行汇总，不能写回看板。
7. 没有级联取消：取消一个 task 不触碰其他 task，同样需要带 `reason`。
8. 不允许删除 task/item；用 `cancelled` 保留审计记录。
9. task 为 `done`/`cancelled` 时禁止再更新其 item。
10. 依赖只允许在 `pending`/`ready`/`blocked`/`failed` task 上修改；进入 `running`/`verifying`/终态后冻结。`failed` 任务可在返回 `ready` 前替换被取消的依赖。修改 `ready` task 的依赖后必须重新校验，不满足则显式改为 `pending`。
11. `reason` 只在 `blocked`/`failed`/`cancelled` 保留；恢复推进时清空。`result` 保留最近一次执行或验证摘要。
12. item id 只在同一 task 内唯一；不同 task 可以使用相同 item id。

依赖是整块 workspace board 的全局任务图：任意 task 可依赖任意 task，悬空依赖与环检测覆盖全板。依赖 `cancelled` task 永远不会满足 `done`，依赖方只能修改依赖或取消；`failed` 任务可先修改 `depends_on` 再转 `ready`。

## 4. 文件契约

**位置**

`<workspace>/.peri/kanban/task-<id>.md`

1. 工作区根由宿主从会话解析，工具不接受路径参数。
2. 本仓库 `.gitignore` 忽略 `.peri/*`；其他工作区需自行配置忽略规则，Peri 不修改用户 `.gitignore`。看板是本地工作区状态，默认不应提交。
3. 同一工作区的所有会话共享该目录；不同工作区互不可见；目录不存在视为空看板。
4. 只把扩展名为 `.md` 且文件名以 `task-` 开头的条目视为看板文件；旧 `goal-*.md` 与任意其他 `.md` 直接跳过、不打开、不迁移、不删除。
5. task id 由工具生成：`task-<uuid-v7>`；item id 同理。输入 id 必须匹配固定前缀与 UUID 形状，拒绝路径分隔符；`goal-…` 在访问文件前返回 `invalid_argument`。文件名与 task id 不一致返回 `parse_error`。
6. 一个坏 task 文件同时阻断所有读取与写入，只能手动修复；不提供跳过坏文件或修复入口。

**格式**

```md
# Task: 实现 Kanban 存储

- id: task-0193...
- status: running
- priority: P1
- created: 2026-12-10T02:30:00Z
- updated: 2026-12-10T02:35:00Z
- owner_session: 01a25...
- assignee: coder
- depends_on: task-0192..., task-0194...
- attempts: 1
- executor_task_id: bg-01a2...
- child_thread_id: 01a2...
- verifier_task_id: bg-verify
- result: docs/evidence/build.log
- reason:
- description: 实现原子写入

### Acceptance

- [x] item-0193... 解析器拒绝未知字段
- [~] item-0194... 文件写入使用原子替换

### Notes

执行器正在实现 store。
```

**语法规则**

1. 第一行必须是 `# Task: <title>`；空标题拒绝。
2. 元数据只允许：`id`、`status`、`priority`、`created`、`updated`、`owner_session`、`assignee`、`depends_on`、`attempts`、`executor_task_id`、`child_thread_id`、`verifier_task_id`、`result`、`reason`、`description`。
3. `id`、`status`、`created`、`updated` 必填；其余可选。`priority` 默认 `P2`，`attempts` 默认 0。
4. `depends_on` 为逗号分隔的 task id；空值表示无依赖；引用同板任意 task。
5. `### Acceptance` 下只允许 checkbox item；`[ ]` pending、`[~]` in_progress、`[x]` done、`[-]` skipped。
6. `### Notes` 为自由文本，直到文件末尾；不得出现 H2/H2-like 标题。由 `create_task`/`update_task` 的 `notes` 字段写入，空值省略该节。
7. `result`/`reason`/`description` 是单行摘要；写入时把换行规范为空格。详细证据放工作区文件，结果中给出路径。
8. 不写 `version` 字段；不允许出现任何 H2。未知字段、未知 H3、重复字段、重复 item id（同一 task 内）、非法 id、自依赖与重复依赖返回带 `path:line` 的 `parse_error` / `dependency_cycle`；悬空依赖与依赖环是整板语义错误，消息携带 task id 与依赖 id，不承诺行号。
9. 写入采用临时文件 + 原子替换；失败时保留原文件。读取时不做自动修复。
10. `priority` 允许 `P0`–`P3`，默认 `P2`；时间使用 RFC3339 UTC。

**并发**

1. 四个写动作（`create_task`、`add_item`、`update_task`、`update_item`）在加载看板前取得进程内互斥锁与 `.peri/kanban/.write.lock` 本地排他锁，持有至原子替换完成。锁文件常驻，关闭句柄释放锁。只读不建目录。
2. 两层锁共用 2 秒等待预算，等待时每 10 ms 检查取消。锁失败或超时返回 `io_error`。不同进程须共同遵守文件锁。串行化只覆盖单次读改写，跨调用重复派单和同字段业务冲突仍需调用方协调。
3. 每次写入前重新读取整板，成功写入更新该 task 的 `updated`，响应带 `updated`，供 agent 判断是否看过旧版本。同次执行或验证的线程回执允许原值重放，冲突的回执返回 `invalid_transition`，不得覆盖先前绑定。新尝试进入 running 或 verifying 时再绑定对应回执。
4. 变更已有卡片时可传 `expected_attempts`。在同一写锁内按卡片写前的 `attempts` 比较；不符先于回执重放返回 `invalid_transition`，不写盘。登记执行时传派发前计数，后续按登记返回的计数回写。重发登记遇冲突先比对原回执，相符即已登记；不可盲目再次分派或用新计数补写旧结果。旧客户端省略时保留原接口，不保护跨轮写入；同轮同字段仍需协调。

## 5. Kanban 工具

模型可见名：`Kanban`。单个工具 + `action`，避免工具面膨胀。工具是 direct 工具，不经过 `ToolSearch`。

能力归属：v5 单出口能力 `kanban`，依赖 `workspace`，执行绑定 `InProcess("host://kanban")`。能力关闭（flag 关闭、显式关闭、`workspace` 关闭、`McpMiddleware=false`、`builtin_mcp=false`、远端/Vault/bare）时，工具与 `kanban://` 资源读取同时不可用。资源读取按 RFC 3986 scheme 判定，`KANBAN://`、`kanban:snapshot` 等变体不会绕过能力门。

| action | 必填 | 可选 | 结果 |
| --- | --- | --- | --- |
| `create_task` | `title` | `description`、`priority`、`assignee`、`depends_on`、`acceptance[]`、`notes` | 新 task、`ready_candidates`、文件路径 |
| `add_item` | `task_id`、`text` | `expected_attempts`、`status` | 新 item、更新后的 task |
| `update_task` | `task_id` | `expected_attempts`、`status`、`title`、`description`、`priority`、`assignee`、`depends_on`、`notes`、`result`、`reason`、`executor_task_id`、`child_thread_id`、`verifier_task_id` | 更新后的 task、`ready_candidates`、`auto_pending`、文件路径 |
| `update_item` | `task_id`、`item_id` | `expected_attempts`、`status`、`text` | 更新后的 item、task |
| `get_task` | `task_id` | `view`（`summary`/`full`） | task 摘要或完整详情 |
| `query` | 无 | `status`、`assignee`、`ready_only` | task 列表、`ready_candidates`、`total` |

删除旧 action：`create_goal`、`add_task`、`update_goal`、`get_goal`、`list_goals`；删除 `goal_id` 属性，旧调用返回 `invalid arguments`，不静默忽略。工具 schema 通过条件 `required` 对齐上表每个 action 的必填字段。

**响应约定**

1. 默认返回紧凑摘要；`get_task(view=full)` 才返回 `description`、`notes` 与全部 item，控制上下文增长。
2. `get_task`/`query` 返回 `blocked_by`、`stale_dispatch`、`unverified_dispatch` 等派生字段，不自动改状态；`query` 的 `ready_candidates` 不受过滤条件影响。
3. `update_task` 成功后返回 `ready_candidates` 与 `auto_pending`，由 coordinator 显式把后续 task 置为 `ready`；不做隐式自动推进。
4. 错误使用结构化 tool error：`not_found`、`parse_error`、`invalid_transition`、`missing_acceptance`、`dependency_unmet`、`dependency_cycle`、`io_error`、`invalid_argument`。不吞错、不静默覆盖。
5. `create_task` 默认 `pending`、`priority=P2`，`owner_session` 由会话身份注入；`add_item` 默认 `pending`。

**工具描述要点**

1. 看板是 task → item 两层，在工作区持久化，所有层级共享读写。
2. task 必须带验收 item 才能 ready；协调者用 task_id 跟踪分派。
3. 执行与验证必须分开；验证通过前不得 done。
4. 结果只写摘要，不把完整子 Agent 报告抄进看板。
5. 不把密钥、凭据或敏感内容写进看板。
6. task 标题不超过 40 个字符，验收项文本不超过 60 个字符；超限返回 `invalid_argument`，消息包含上限、当前长度与精简提示，不做截断或自动改写。
7. 依赖可跨整个 board，并在 `pending`/`ready`/`blocked`/`failed` 可修改；`failed` 可替换被取消的依赖后再转 `ready`。

## 6. Coordinator 模式

**进入与退出**

1. `coordinator-v1` 是**新会话是否激活**的冻结开关：开启且 kanban 能力未被关闭集（显式关闭、workspace 依赖关闭、`McpMiddleware=false`、`builtin_mcp=false`、远端/Vault/bare）关闭时，会话发布即激活；关闭时不激活。
2. 模式不是命令，不进入模型；模型没有切换工具。
3. 模式是会话内状态，不持久化；根会话或可见 fork 冷恢复按会话冻结的 flag 重新激活。隐藏子线程冷恢复只保留看板和执行工具，不恢复协调或委派能力。同一宿主内的 warm `session/resume`/attach 保留当前值，并重新向 TUI 发送一次当前模式，避免 footer 与宿主状态不一致。
4. 会话发布后立即生效；宿主在 `session/new`、fork、load、resume 发布后发送 `CoordinatorMode` 事件，TUI 据此切换 footer 与状态栏标签。
5. 进入模式不修改现有会话 Goal；Goal 仍是会话执行意图，看板 task 是工作区调度单元。
6. 不提供 slash 命令；beta 关闭时没有可显式启用的入口。

**工具面**

| 保留 | 用途 |
| --- | --- |
| `Kanban` | 读取、构建、更新看板 |
| `Agent` | 分派 lead、executor 或 verifier |
| `AskUserQuestion` | 计划确认、阻塞决策、失败升级 |
| `ReadContextArchive` | 归档恢复的只读例外；仅在目录中存在时保留，不提供文件或执行能力 |
| `SkillTool` | 按名加载 skill 正文；只提供指令，不授予执行能力 |
| `DiscoverSkillsTool` | 发现可用 skill；只提供指令，不授予执行能力 |
| `ToolSearch` / `ToolInvoke` | 受限发现与调用入口；只解析下方允许的 deferred 工具 |
| `monitor_start` / `monitor_read` / `monitor_stop` / `monitor_list` | `monitor` 能力开启且能力工具存在时经 ToolSearch 暴露；用于观察受控命令 |
| `Workflow` / `WorkflowStatus` / `WorkflowKill` | `workflow` 能力开启时经 ToolSearch 暴露；其余 workflow 工具 `model_visible=false`，不可见不可调 |
| `goal` | `GoalMiddleware` 开启时经 ToolSearch 暴露；表达会话续跑/阻塞意图 |

其他工具全部隐藏且不可调用，包括 `TodoWrite`、`Read`/`Write`/`Edit`/`Glob`/`Grep`/`Bash`、`AgentResult`、Cron、Web、Artifact、Credentials 与外部 MCP。skill 正文描述的工作仍必须由 `Agent` 执行并由独立 verifier 判定（简单工作交 executor，大型任务交 lead，既定流程由 Workflow 编排），coordinator 不因加载 skill 获得文件、终端或执行权限。

**ToolSearch 例外**

1. Coordinator 不再抑制 ToolSearch；改为注入同一个授权谓词 `coordinator_tool_allowed`。
2. 谓词同时约束三层：Coordinator 最终工具视图；ToolSearch 的 direct 声明与 deferred 索引；`ToolInvoke` / `ExecuteExtraTool::invoke` 的最终目标。
3. deferred 只按能力身份放行 `monitor` 与 `workflow`，并要求可信 `builtin_mcp_instance`；外部 MCP 即使提供同名 `monitor_start` / `WorkflowStatus` 也不进入。`goal` 按工具名放行。
4. 模型即使猜中 `mcp__peri__cron_*`、`Bash` 等名称，也会在索引、resolver map 与最终目标校验处被拒绝；执行前不会触发审批或工具调用。
5. 能力关闭时对应工具在目录中不存在，谓词不会凭空合成；直接白名单不得扩展到文件、终端、Todo 或外部 MCP 工具。

**装配与模块归属**

| 模块 | 责任 |
| --- | --- |
| `mcp-packages/kanban` | 领域类型、Markdown parser/writer、Kanban store、`Kanban` 工具、`kanban://` 资源与 envelope |
| `peri-middlewares` | 能力装配：dispatch / router / `BuiltinInstanceContext.workspace_root`；资源继承门 |
| `peri-middlewares/src/coordinator` | 模式状态、工具过滤、提示词贡献 |
| `peri-acp-types` | 能力表、继承策略、依赖闭包、beta flag、事件/请求载荷 |
| `peri-acp` | `kanban/snapshot` 薄适配、root/remote/bare 关闭策略、CoordinatorMode 发布 |
| `peri-tui/src/kit` | 快照 reducer、Kanban 面板、状态栏、双语文案、Disabled 停止轮询 |

1. Kanban 不再有链槽：v5 能力表声明 `kanban`，由 builtin MCP bridge 提供 direct `Kanban` 工具与 `kanban://` 资源；只有 `ChainSlot::Coordinator` 保留在链末，确保过滤的是所有 middleware 贡献后的最终工具视图。
2. `coordinator-v1` 冻结值决定新会话是否激活 Coordinator 与 kanban 能力；能力关闭集（含依赖闭包）优先于 flag。
3. 开启且能力可用时：按 `coordinator_tool_allowed` 保留白名单 direct 与允许的 deferred；保留 `Agent` 原始工具实例；ToolSearch 索引只含允许项；ToolInvoke 校验最终目标。
4. 关闭或能力不可用时：恢复原工具视图；不修改任何工具实例。
5. 每轮 Reason 前读取模式状态；状态只影响当前 turn 的视图，不改变已装配的工具。
6. 系统提示词增加一段模式说明：模式、工具面、审批语义、禁止自验、先查板再分派、流程化工作走 Workflow 编排；交接约定由协调提示词和角色定义说明。
7. `workspace_root` 由宿主准入解析后经 `PreparedSessionInputs → HostAssemblyInput → BuiltinInstanceContext` 注入，看板始终写 workspace 根，不随会话 cwd 分叉。
8. 继承面：资源读取与工具面使用同一 `CapabilityInheritance`；`kanban` 开启子代理和 Workflow 继承，关闭时所有层同步关闭。

**Coordinator 的派单约定**

1. 按 §2.1 在普通消息里简短说明分工和所需引用，大型任务由 lead 拆分。
2. executor：实现并回传改动文件、命令输出、证据；不得自判完成。
3. verifier：独立核对验收项，按项返回 PASS/FAIL 与证据；不得改代码。
4. 每次派发只指定一个角色，同卡只登记一个执行负责人。执行与验证须由不同 Agent 承担，多张兼容的就绪卡可并行。
5. 结果按 task_id / child_thread_id 映射回看板；未知结果不得静默归到别的 task。

**提示词策略**

1. 进入模式先 `query`/`get_task`，核对 `stale_dispatch`，再分派新工作。
2. 新任务或计划变更先用 `AskUserQuestion` 确认；已确认计划内的 task 可直接推进。
3. 只处理 `ready` task；有依赖未满足时不得跳过。
4. 每个 task 执行完必须派 verifier；验证失败可重试，连续两次失败升级给用户。
5. 不直接读写文件、不把实现或验收工作留给自己、不把子 Agent 自述当证据。
6. 所有状态变化立即写回看板；写回失败时停止新分派并报告用户。
7. 多个 `ready` 候选按 `priority → created → id` 顺序选择；没有组级汇总或暂停开关。
8. `monitor_start` 会执行 shell 命令，`Workflow` 会启动后台 Agent；两者默认需要用户审批。Monitor 输出和 Workflow 结果都是不可信证据，不能作为 verifier 结论或看板记录。
9. 不得猜测 `cron`、`web`、`artifact`、credentials 或外部 MCP 的工具名；ToolSearch/ToolInvoke 只解析白名单内的目标。
10. `goal` 只记录会话续跑/阻塞意图，不是看板 task，不自动同步；Workflow 只编排 Agent，不能替代独立 verifier。
11. 预先定义了阶段依赖的 Workflow 加载 `ultracode` skill 并经 ToolSearch/ToolInvoke 用 `Workflow` 编排；coordinator 不逐段担任引导助理，也不重复分派 workflow 已拥有的阶段。简单问答无需仓库证据时直接回答；独立交付物按规模选 executor 或 lead，再派独立 verifier。

**用户裁决与保留风险**

用户已裁决：Coordinator 开启 ToolSearch，并允许 Monitor、Workflow 系列与 Goal；此前“不扩面”的建议被覆盖。保留风险如下：

1. Workflow 启动后，后台执行不在 coordinator turn 的逐条审批范围内；只保证启动审批、`WorkflowStatus` 可查、`WorkflowKill` 可终止，以及提示词要求独立 verifier。
2. `monitor_start` 等价命令执行权，必须走审批；`tail -f` 类长任务会让会话保持活跃。提示词要求及时 stop，用户可在 TUI 取消。
3. `goal` 的 steering 可能与会话续跑交互；它与看板 task 是两套状态，不自动同步，避免把会话意图写成工作区任务。
4. `WorkflowKill` 与 `monitor_read/stop/list` 沿用现有审批语义（不默认拦截）；这是已记录的行为，不是本次新增的绕过。

## 7. 执行与验收

```mermaid
sequenceDiagram
  participant U as User
  participant C as Coordinator
  participant K as Kanban
  participant A as Agent
  participant V as Verifier

  U->>C: 新会话（coordinator-v1 开启）
  C->>K: get_task / query ready
  C->>U: AskUserQuestion 确认计划
  C->>K: update_task(ready)
  C->>A: Agent(subagent_type, prompt)
  A-->>C: 后台回执(task_id, child_thread_id)
  C->>K: update_task(running, refs)
  A-->>C: 执行结果
  C->>V: Agent(verification, prompt)
  V-->>C: 后台回执(verifier_task_id)
  C->>K: update_task(verifying, verifier_task_id, result)
  V-->>C: PASS/FAIL + 证据
  C->>K: update_item + update_task(done/failed)
  C->>K: query ready_candidates
```

1. 分派前 task 必须是 `ready` 且有验收 item。
2. 给新执行方传目标轮次（当前计数加一），给验证方传当前轮次；登记未完成时先向父线程回传证据，不猜轮次。执行回执到达后立即写 `running` 与引用；写回失败则停止后续分派。
3. 执行结果到达后派 verifier；拿到 verifier 回执后再写 `verifying`（带 `verifier_task_id`），不得直接 `done`。
4. verifier 按 item 回传 PASS/FAIL；coordinator 据此更新 item，再带本轮 verifier 回执更新 task。向用户说明跳过的检查与剩余假设。
5. 失败时 item 重开为 `pending`，task 置 `failed`；重试走 `failed → ready`。
6. 依赖 task 完成后，coordinator 重新查询 `ready_candidates`，显式推进。
7. 所有结果通过后台任务完成通知进入父会话 MQ；不轮询 `AgentResult`。
8. 新任务和计划变更需要用户确认；已确认计划内的 task 增减与重排仍要写回看板。

## 8. 失败、恢复与并发

| 场景 | 行为 |
| --- | --- |
| 文件解析失败 | 返回 `parse_error`（路径 + 行号），拒绝写入；一个坏 task 文件同时阻断整板所有读取与写入，只能手动修复 |
| 旧 goal 文件 | 按文件名过滤忽略：不读取、不迁移、不删除；只有旧文件时显示空看板，revision 为 0 |
| 非法状态迁移 | 返回当前状态与允许的目标状态；不改文件 |
| 缺少验收项 | 拒绝 `pending → ready` |
| 依赖未满足/成环 | 拒绝并列出未满足或环路径；取消依赖永不满足 `done` |
| 写失败 | 临时文件清理，原文件保留 |
| 多会话同时写 | 同目录本地写操作串行化。回执冲突报错，说明等普通字段以后写为准，更新前重新读取 |
| 重启后 running/verifying | 活动卡片回执缺失或执行与验证 ID 冲突时标 `stale_dispatch`；回执齐全也只标 `unverified_dispatch`，不作活性推断；不自动恢复，coordinator 先核对再由用户决定 |
| 分派成功但看板写失败 | 停止新分派，报告用户；看板仍为 ready，存在孤儿 dispatch |
| 用户取消后台任务 | 用户经 TUI Tasks 面板取消；coordinator 等到终态后更新看板；第一版无 coordinator 取消工具 |
| 缺少编号或文件不可用 | 子会话可以启动。接收方在需要时查证并向发起人报告缺失内容 |

## 9. ACP 与 TUI

> 首个实现只落地 `kanban/snapshot` 只读请求、2s 快照轮询、TUI 面板与 `peri/agent_event` 的 Coordinator 模式事件；`peri.kanban` 能力与 `peri/kanban` 失效通知是后续优化。看板数据仍只经快照读取。

**能力与事件**

1. initialize 协商 `peri.kanban`；只有协商过的客户端接收相关通知。
2. `peri/kanban` 通知：`{ revision }`，作为看板变更失效信号；客户端重新取快照。
3. `kanban/snapshot` 请求：`{ sessionId }`；显式拒绝 `goalId`（`-32602 goalId is no longer supported`），不静默忽略。宿主只做 gate、会话准入与一次 MCP 资源读取 `kanban://snapshot`；资源正文是 `{ok,snapshot}` / `{ok:false,error:{kind,message,path,line}}` envelope，ACP 解包后返回 `{ revision, tasks[] }`；缺 `tasks` 或类型不对返回 `INTERNAL_ERROR "kanban snapshot payload is malformed"`，旧 `{revision, goals}` 载荷同样显式失败。只读，要求该会话 kanban 能力可用。
4. Coordinator 模式状态：`session/new`、fork、load、resume 发布后由宿主经 `peri/agent_event` 发送 `CoordinatorMode { active }` 事件；attach 时重发当前值。TUI 据此在 footer 原 todo 行渲染看板摘要，并启停快照轮询；状态栏标签见本节「模式可见性」；未激活时 Todo/Plan 路径不变。
5. 事件链按 `ARC-EVENT-001` 覆盖：发射、序列化映射、ACP 转发、能力门控、TUI reducer；映射穷尽，不用 wildcard。
6. 首个实现不发送 `peri/kanban`；面板/看板摘要用 2s 快照轮询，跨会话打开时取快照。看板变更通知与跨会话实时 fan-out 是后续目标。

**面板**

1. `PanelKind::Kanban`，只读；平铺 task 列表、item checkbox、状态图标、`stale_dispatch` 标记；无单卡或组级选择器。面板顺序等于快照顺序（`priority → created → id`）。面板状态为 `Disabled` 时 `consumer_active` 返回 false，轮询停止；保留显式 Disabled 文案，不伪造空看板。
2. 覆盖 loading、空状态、错误；错误显示文件路径与原因，不显示敏感内容，由 2s 轮询自动重试。
3. 看板只由 coordinator 写；面板不提供编辑、取消或分派操作。
4. Coordinator 激活时，旧的 Todo footer 行由工作区看板摘要替代；未激活时保留原 Todo/Plan 路径。`coordinator-v1` 开启会关闭 Todo 槽，因此激活态不能依赖 TodoWrite。
5. 新文案同步 `peri-tui/locales/en/main.ftl` 与 `zh-CN/main.ftl`；键位与 footer 同源，遵守 `TUI-EVENT-002`。
6. 面板入口：`/kanban` 命令（UI 域，模型不可见）。

**折叠看板提示**：终态仍不展开；完成卡片有跳过项时在标题前显示跳过数及总数。执行或验证中的卡片若 `stale_dispatch` 为真，在同一逻辑行提示回执缺失或冲突，不改变统计、点击目标和排序。

**模式可见性**

目标：Coordinator 激活时，用户无需打开看板面板或阅读 footer 就能确认当前会话处于该模式。状态栏 Row1 在权限模式段后显示轻量标签；本决策只补状态栏一处，不改变工具面、看板数据或执行语义。

1. 事实源：唯一模式状态是 `peri-tui/src/kit/atoms/state.rs` 的 `COORDINATOR_ACTIVE`，由 `peri-tui/src/kit/acp_events/system/system_projection.rs` 写入、`peri-tui/src/kit/session_boundary.rs` 在会话边界复位。标签只读该 atom，不引入第二份模式状态。
2. 位置与样式：放在状态栏 Row1 权限模式段之后，沿用该段的分隔与纯前景色文本样式；颜色复用现有 `semantic.accent`（状态栏 Goal 段已使用同一 token），不新增主题 token。标签固定显示 `Coordinator`，不展示 task 计数或状态。
3. 轻量边界：没有常驻动画、闪烁、背景块或图标；输入区、消息区、footer 看板与主题定义都不增加第二个标识。REDUCED_MOTION 下行为不变，因为本就没有动画。
4. 终端与行数：标签只占 Row1 的文本宽度，不增加状态栏行数，也不增加 footer 看板行数。终端高度小于 8 时状态栏整体不显示，标签随之不可见；这是既有布局限制，不用浮层补救。
5. 主题与无色模式：颜色只取主题 token，不硬编码；NO_COLOR 下颜色被根级剥离，标签文本仍然可见。
6. 文案：经 i18n 提供，`peri-tui/locales/en/main.ftl` 与 `zh-CN/main.ftl` 同时登记；模式名在两种语言中都显示 `Coordinator`。Row1 已订阅 `LANG_VERSION`，语言切换后标签随之刷新。
7. 缓存取舍：模式开关只写 `COORDINATOR_ACTIVE`，在下一个 Reason 边界生效。激活时工具视图收缩到 8 个 direct 白名单工具（含 `ToolSearch` / `ToolInvoke`；`ReadContextArchive` 视目录存在与否）与允许的 deferred 工具，`Agent` 的描述保持原样；工具定义位于请求缓存前缀前部，工具段一变，其后前缀失配。静态 system 段由 `combine_system_prompt_with_dynamic` 边界保护，coordinator 指令位于动态尾部。关闭后工具视图恢复为完整工具集，未过期的旧缓存可能重新命中。供应商侧 TTL（Anthropic ephemeral、OpenAI best-effort）属外部行为，仓库只编码 ephemeral 标记，不承诺实际时长。
8. 不优化决定：mid-turn RPC 切换当前不可达——`prompt_lock` 串行化命令执行，execute-command 不注入模式；工具集每个 Reason 边界重建。`coordinator-v1` 是 beta flag，决定新会话是否激活，不是用户运行中的模式切换；单次前缀重建的成本低于维护双前缀或延迟生效的复杂度，因此本次不为切换缓存做优化。若未来引入运行中切换，另立设计。
9. 被拒方案：
   1. 常驻动画或闪烁：增加渲染成本，受 REDUCED_MOTION 约束，且不增加信息量。
   2. coordinator 专用第二 atom：与 `COORDINATOR_ACTIVE` 的单一事实源冲突。
   3. 新增主题 token：旧主题反序列化会因缺少字段回退默认主题；复用现有 token 即可表达强调。
   4. 输入区或消息区重复标识：轻量强度下重复；面板打开时输入区隐藏，标识反而不可见。
10. 验收口径：
   1. 激活时标签出现，关闭时消失，状态与 `COORDINATOR_ACTIVE` 一致；会话边界复位后不残留。
   2. 标签位于 Row1，颜色等于 `semantic.accent`；不新增主题字段，旧主题加载不回退。
   3. NO_COLOR 下无颜色但标签文本仍在；终端高度小于 8 时状态栏与标签一起隐藏，不崩溃、不占位。
   4. en / zh-CN 都有文案，不出现空标签；REDUCED_MOTION 下无动画。
   5. 标签不改变 footer 看板、输入区与消息区的布局和行为。

## 10. Beta flag 与迁移

1. ID：`coordinator-v1`，注册在 `peri-acp-types/src/beta_flags.rs`，是注册表唯一条目，默认关闭。
2. 配置迁移：`config.betas` 只有旧 `kanban-v1` 时自动搬到新键；新旧同时存在时新键胜出。旧键在内存中删除并记录 `from/to` 日志，下一次权威保存时落盘清理。
3. 冻结快照：旧 blob 的 `kanban-v1` 在恢复时归一化为 `coordinator-v1`；新旧同时存在时新键胜出。
4. 运行时代码只写 `coordinator-v1`；`find("kanban-v1")` 仍可解析到新条目，别名解析只在 `canonical_id` 一处。
5. 开启：kanban 能力可用时会话发布即激活 Coordinator（含 Kanban）；Todo 槽关闭。
6. 关闭：Todo 槽保留；kanban 能力关闭、Coordinator 不激活、`kanban/snapshot` 返回 `-32601 kanban_disabled`。
7. 能力被关闭集关闭时（显式 `kanban=false`、`workspace` 传递关闭、`McpMiddleware=false`、`builtin_mcp=false`、远端/Vault/bare），即使 flag 开启也不激活 Coordinator；Todo 保留。
8. 会话装配时冻结；修改只影响新会话；子 Agent 与派生执行消费同一冻结策略。
9. 不做数据迁移：`.peri/kanban` 路径不变，但格式改为 `# Task:` 一任务一文件；旧 goal 文件不读取、不迁移、不删除，只有旧文件时看板为空。
10. 移除条件：旧 `kanban-v1` 别名只保留一个发布周期，确认不再有需要读取的旧 settings / 冻结快照后删除；`coordinator-v1` 在看板通过验收并稳定一个发布周期后，与 Todo / 旧 Plan footer 路径一并删除。
11. 拒绝项：
   1. 不为旧 ID 保留第二个注册项：注册表只保留 `coordinator-v1`，旧 ID 只做别名归一化。
   2. 不让资源面绕过继承：`mcp_read_resource` 与工具面共用 `CapabilityInheritance`；关闭能力后所有层都停止读取。
   3. 不在远端/Vault/bare 会话读写宿主本地看板：这些会话没有宿主 workspace root，冻结期显式关闭 `kanban`，不回落本地路径。
   4. 不做数据迁移：旧 goal 文件不读取、不迁移、不删除；不引入 `group`/`goal_id` 等分组字段。

## 11. 安全与观测

1. 看板是明文工作区文件；禁止写入密钥、凭据、令牌。需要引用时写资源名或路径。
2. task/item id 由工具生成并校验；不接受任意路径；工作区根由宿主解析。
3. 错误日志记录动作、路径、错误类型；不记录 task 正文或子 Agent 敏感内容。
4. 观测字段：task id、状态、item 计数、revision；不把看板当执行账本。
5. 每次成功写入更新该 task 的 `updated`；快照带 revision，TUI 据此去重。
6. Monitor 输出是命令输出，不是可信结论；不得写进看板当作验收证据，也不能替代 verifier。
7. Workflow 启动需要审批；后台子链不继承 Coordinator 的 root resolver，Coordinator filter 只作用于主视图与入口，不误伤子 Agent / Workflow 的默认工具面。
8. 猜测未授权工具名不会产生审批或执行：ToolSearch 索引、ToolInvoke resolver map 与 `ExecuteExtraTool::invoke` 三处均拒绝。
9. Monitor / Workflow 的 owner 隔离、取消与不可信标记沿用现有 MCP bridge 语义，本次不降级；长任务占用会话按已知限制处理。

## 12. 验证位置

目标模块与测试入口：

- `mcp-packages/kanban`：parser/store/tool、`KanbanMcpServer` 与 `kanban://` envelope。
- `peri-middlewares`：v5 dispatch/router/context、能力关闭闭包、资源继承门、Coordinator 过滤、lead 与共享看板集成。
- `peri-acp/src/host/requests/kanban.rs`：`kanban/snapshot` 薄适配。
- `peri-acp-types/src/builtin_mcp/v5.rs`：七项能力、`kanban` 与继承策略。
- `peri-acp/src/session`：冻结策略、`kanban_capability_enabled`、root/remote/bare 关闭。
- `peri-tui/src/kit`：快照 reducer、Kanban 面板、状态栏、Disabled 停止轮询。

行为边界：

1. Store/parser：往返、未知字段、重复 item id（task 内）、自依赖、CRLF、空 Notes、原子写失败、文件名与 id 不一致、旧 `goal-*.md` 忽略且不修改、坏 task 文件阻断读写。
2. 状态机：task/item 迁移、验收门槛、dispatch 引用、done 不要求其他 task 终态、单 task 取消不级联、`failed` 可替换 `cancelled` 依赖后转 `ready`、重试。
3. 工具：6 个 action 与条件 required schema、错误码、summary/full 视图、全板 `ready_candidates`、`stale_dispatch`、`owner_session`、旧 action/`goal_id` 拒绝。
4. Middleware：模式激活、direct 白名单、允许的 deferred 保留、Agent 实例与接口保持不变、提示词段落、退出恢复；ToolSearch direct 声明 / deferred 索引 / ToolInvoke 最终目标过滤。
5. 会话发布：beta 开启且能力可用时激活、显式关闭能力不激活、`CoordinatorMode` 事件覆盖 new/fork/load/resume。
6. ACP：`kanban/snapshot` 作用域、flag 门控与错误载荷、`goalId` 拒绝、缺 `tasks`/旧 `goals` 载荷 malformed；`peri/kanban`/`peri/coordinator` 事件后续补。
7. TUI：快照解码、双层任务树渲染、loading/空/错/disabled/重试、旧 footer 不并行、双语文案。
8. 集成：执行 → verifying → 验证 PASS/FAIL → done/failed/retry；依赖推进；重启 stale；主/子/worker/workflow 共享看板；lead 单验收项委派。
9. 工具面例外：允许项可见可调；Cron/Web/Artifact/Credentials/文件终端工具/外部 MCP 不可见且 ToolInvoke 拒绝；能力关闭时不可见；direct 白名单不扩大；提示词包含 Monitor/Workflow/Goal 与审批语义，不含“run commands”绝对禁令。

验证入口（均带 `--locked` 并通过 `./scripts/cargo-rmcp-patched.sh` 执行）：

1. `./scripts/cargo-rmcp-patched.sh test -p peri-acp-types --locked --lib kanban`
2. `./scripts/cargo-rmcp-patched.sh test -p peri-acp-types --locked --lib builtin_mcp`
3. `./scripts/cargo-rmcp-patched.sh test -p peri-mcp-kanban --locked`
4. `./scripts/cargo-rmcp-patched.sh test -p peri-middlewares --locked --lib mcp::builtin`
5. `./scripts/cargo-rmcp-patched.sh test -p peri-middlewares --locked --lib coordinator`
6. `./scripts/cargo-rmcp-patched.sh test -p peri-middlewares --locked --lib subagent::tool::shared_references_test`
7. `./scripts/cargo-rmcp-patched.sh test -p peri-acp --locked --lib kanban_endpoint`
8. `./scripts/cargo-rmcp-patched.sh test -p peri-tui --locked --lib kanban`
9. `./scripts/cargo-rmcp-patched.sh test -p peri-tui --locked --lib footer_kanban`
10. `bash scripts/check-mcp-data-boundary.sh`
11. `python3 scripts/check-feature-catalog.py` 与 `python3 scripts/check-feature-catalog.py --scan-links`
12. `git diff --check`

后续补充（coordinator skill 工具面，按测试名核对）：真实 `McpSkillRegistry` + 真实 `SkillTool`/`DiscoverSkillsTool` 经 CoordinatorMiddleware 过滤后的按名加载、发现、未知 skill、未装配 registry 的显式失败，见 `peri-middlewares/src/mcp/skill_activation_test/test_cases.rs` 的 `coordinator_tool_face`；关闭后下一次 Reason 恢复完整工具集由 `peri-middlewares/src/coordinator/coordinator_test.rs` 的 `deactivated_mode_restores_full_tool_set_on_next_turn_catalog` 覆盖（使用 Stub 工具，不是真实 SkillTool）。

后续补充（Coordinator footer 看板摘要）：footer 在 coordinator 激活时替代原 todo 行，task/item 按 0/2 空格缩进；看板投影区与上方 spinner/耗时行之间保留一行空行。每行只在行首渲染一个单宽状态符号，不再输出行尾状态文本：running/in_progress 用 `●`，verifying 用 `◐`，ready 用 `◎`，pending 用 `○`，blocked 用 `▲`，done 用 `✓`，failed/cancelled/skipped 用 `✗`，未知状态用 `?`。排序在渲染前完成且保持同组输入顺序：task 为 running→verifying→blocked→ready→pending→failed→done→cancelled，item 为 in_progress→pending→done→skipped。状态色复用主题 token：running/in_progress 与 verifying 用 accent，blocked 用 warning，failed 用 error，done/cancelled/skipped 用 dim，pending/ready/未知用 text.primary；即未完成行更亮、终态行整体 dim。footer 看板摘要不设固定行数上限：全部 task 与已展开子项自然展开，超出视口部分随消息区滚动显示；终态 task 只渲染标题行、不展开子项。统计行为 `{tasks} tasks · {running} running`（running 包含 verifying）。

后续补充（footer 看板点击展开）：看板 footer 默认渲染 task 行，验收子项默认折叠。只用鼠标点击，不绑定键盘快捷键：点击 task 行按 task id 展开/收起其验收子项（`KANBAN_FOOTER_EXPANDED_TASKS`）。只给非终态且存在子项的 task 行生成热区；终态 task 保持收起且不可点击。状态是会话内 `HashSet<String>`，会话边界清空，不持久化。热区与绘制同源：由 footer 逻辑行的 `wrap_map` 视觉范围换算屏幕行（`area.y + core_total_visual_rows + visual_start - scroll_y`），折行后的每个视觉行都属于同一目标；footer 滚出视口后不保留热区，弹窗/面板遮挡时点击让路。有意折叠的子项不渲染；展开后的子项全部自然展开，不设行数上限，超出视口部分随消息区滚动显示。统计行在存在可点击行时追加 `· click rows to toggle`（zh-CN：`点击行展开/收起`），不新增行。取舍：默认折叠子项因为 footer 是摘要而非看板全量视图；不做键盘快捷键，避免再增加一个全局键位所有者与按键提示；不做每个 task 的独立悬浮按钮，行本身就是稳定命中目标，且不新增图标或主题 token。

后续补充（footer 看板与消息区跟随视口）：看板块不进入吸底跟随锚点。follow 锚点 = core 对话内容 + Kanban 块之前的 footer 前缀（含 loading/spinner/状态摘要）；总内容行数仍包含完整 footer 与滚动 padding，用作滚动条长度与浏览态最大滚动范围。follow 态下 scroll_y 收敛到锚点对应的最大滚动偏移（`usize::MAX` 哨兵解析为锚点底），视口显示最新输出与实时状态而非被任务行占满；非 follow 浏览态可滚到 total 最底查看全部 task/item。用户滚动进入锚点下方（有限偏移严格越过锚点）视为浏览并关闭 follow_bottom，滚回锚点附近按现有粘性语义恢复；Kanban 数据刷新与任务展开/收起不改变锚点，不触发 scroll_to_bottom 或移动跟随视口。无看板 footer 时 follow 锚点等于原总高度（含 padding）。历史分页边界判定、新输出指示器与滚动事件使用 follow 锚点，滚动条长度与浏览最底仍用 total。回归见 `peri-tui/src/kit/message_area/follow_anchor_test.rs`。

后续补充（看板文本长度软限制）：task 标题不超过 40 个字符，验收项文本不超过 60 个字符，均要求单行短句。`create_task` / `add_item` / `update_task` / `update_item` 在写入前按 Unicode 字符计数校验；超限返回 `[kanban:invalid_argument]`，消息包含上限、当前长度与精简提示，不做静默截断或自动改写。上限定义在 `mcp-packages/kanban/src/types.rs`，工具 schema 与 coordinator 注入提示词同步声明。

功能登记与验收：

- 功能目录登记 `F-EXT-017`（Kanban：共享任务和验收项）与 `F-CTRL-007`（Coordinator）。
- 验收映射按 L1–L4 记录实现状态、证据或缺口；未实现前写“未实现/未复验”。
- 文档检查：`python3 scripts/check-feature-catalog.py`、`python3 scripts/check-feature-catalog.py --scan-links`、`git diff --check`。

## 13. 已知限制

1. coordinator 模式不持久；重启后按会话冻结的 `coordinator-v1` 值重新激活。
2. 只有接收方调用看板或文件工具时才会发现引用无效。启动与回写回执分两步，未提供跨调用的独占认领。
3. Workflow 是流程化、有依赖工作的编排路径，但不是所有工作的默认执行器，也不是看板状态权威；后台执行不进入 coordinator turn 的逐条审批，启动后仍需独立 verifier 核对结果。无组级汇总、暂停或原子取消。
4. 没有 coordinator 取消工具；运行中任务由用户在 TUI 取消，`WorkflowKill` 只能终止 workflow run。取消一个 task 不级联其他 task。
5. 写锁仅覆盖遵守协议的本地进程。不保证旧客户端、直接编辑 Markdown 或网络盘的并发一致性。
6. `.peri/kanban/` 的版本控制状态取决于工作区自身 `.gitignore`；本仓库忽略 `.peri/*`，其他工作区需自行配置。跨机器共享需要另定路径与同步方式。
7. 看板文件过大时的面板性能与上下文预算未验证；`get_task` 默认 summary 控制上下文。
8. 首个实现用 2s 快照轮询，不发送 `peri/kanban` 事件；跨会话打开时取快照，事件通知是后续目标。
9. 看板只在宿主本地 workspace 提供；远端、Vault 与 bare 会话在冻结期显式关闭 `kanban`，不把宿主路径当远端看板根。
10. `ToolSearchIndex` 是 host 级缓存；模型实际使用的是每 turn 的 `request_index`。本次不重构 per-session 索引，诊断时不要把控制面缓存当作另一会话的模型面。
11. Monitor 生命周期跟随会话与后台任务；`tail -f` 类长任务会让会话保持活跃，需要提示 stop 或由用户在 TUI 取消。
12. `WorkflowKill` 与 `monitor_read` / `monitor_stop` / `monitor_list` 不默认审批；这是现有语义，写进提示词与安全章节以便审计。
13. 一个坏 task 文件同时阻断整板读取与写入，只能手动修复；不提供跳过坏文件或修复入口。
14. 旧 `goal-*.md` 文件静默不可见、不读取、不迁移、不删除；只有旧文件时看板显示空状态。
15. item id 只在同一 task 内唯一；外部若曾假设全局唯一需要调整。

[返回 20 工具发现与调用](20-tool-system.md) · [设计目录](README.md)
