# Coordinator 模式与 Kanban 三层任务模型

> 状态：已批准目标设计。适用于工作区级任务协调；不覆盖跨工作区聚合、在途执行恢复与 Workflow 调度。

Coordinator 用会话级模式把工具面收缩到 `Kanban`、`Agent`、`AskUserQuestion`；`Kanban` 是工作区唯一的 goal → task → item 持久看板。用户通过 `/coordinator` 控制模式，模型不能自行开关。执行由 `Agent` 子任务承担，完成由独立 verifier 判定，coordinator 只维护看板状态。

## 1. 目标与边界

**目标**

1. 让 coordinator 用一个持久、可审计的三级任务板管理工作区级目标。
2. 用用户控制的模式切换把 coordinator 的工具面收缩到三个工具。
3. 把任务构建、标注、分派、验收串成一条可重放的流程。
4. 让 TUI 能看到工作区看板，而不是 turn 级的扁平 todo。

**非目标**

1. 不做跨工作区聚合、跨 goal 依赖、分布式锁或自动合并。
2. 不恢复在途 turn、不重建后台任务、不把看板变成执行 journal。
3. 不使用 Workflow 作为 coordinator 的执行器；第一版只分派 `Agent`。
4. 不把 kanban goal 并入现有会话 Goal 状态机。
5. 不自动迁移已有的 TodoWrite 列表。

## 2. 责任与执行路径

| 组件 | 责任 | 不负责 |
| --- | --- | --- |
| 用户 / TUI | 用 `/coordinator` 开关模式；查看看板；取消后台任务 | 不直接编辑看板 |
| CoordinatorMiddleware | 持有会话级模式状态；过滤工具视图；注入提示词；替换 Agent 描述 | 不读文件、不执行任务 |
| Kanban 工具 / Store | 解析、校验、读写 goal/task/item；生成 id；发布变更 | 不分派、不验收 |
| Agent 工具 | 分派 executor 或 verifier；返回后台回执 | 不决定任务状态 |
| Executor | 执行 task，回传改动、命令与证据 | 不自判完成 |
| Verifier | 按验收项独立核对，回传 PASS/FAIL | 不改代码、不更新看板 |
| ACP Host | 处理 `kanban/snapshot`；目标中发送 `peri/kanban`、`peri/coordinator`（首个实现仅快照） | 不解释任务语义 |
| TUI 面板 | 只读展示三层看板与状态 | 不写看板、不触发分派 |
| 会话 Goal | 当前会话的续跑/阻塞意图 | 不与 kanban goal 自动同步 |

```mermaid
flowchart LR
  U[User] -->|/coordinator| C[Coordinator middleware]
  C --> K[Kanban tool]
  K --> F[.peri/kanban/*.md]
  C --> A[Agent]
  A --> E[Executor]
  A --> V[Verifier]
  E --> R[Background result]
  V --> R
  R --> C
  K --> N[peri/kanban]
  N --> T[TUI panel]
```

模式状态只影响当前会话的工具视图。子 Agent 按各自定义装配工具，不继承 coordinator 的三工具白名单；它们也没有 `Kanban` 工具，看板始终由 coordinator 独占写入。

## 3. 领域模型与状态机

| 层 | 含义 | 生命周期 |
| --- | --- | --- |
| Workspace | 看板归属的根；一个工作区一个 kanban 目录 | 长期 |
| Goal | 工作区级调度目标；一个文件 | 持久，直到取消 |
| Task | 可独立分派、独立验收的工作单元 | 持久 |
| Item | task 内的验收检查项；不是分派单元 | 持久 |
| Coordinator 模式 | 当前会话是否收窄到三个工具 | 会话内、内存、重启重置 |
| 会话 Goal | 现有 Goal 工具的当前执行意图 | 会话内、内存 |

**Goal 状态**

| 状态 | 允许迁移 |
| --- | --- |
| `active` | `paused`、`done`、`cancelled` |
| `paused` | `active`、`cancelled` |
| `done` | 终态 |
| `cancelled` | 终态 |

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

1. `pending → ready`：goal 必须 `active`；所有 `depends_on` task 必须 `done`；至少一个验收 item；无依赖环。
2. `ready → running`：必须带 `executor_task_id` 与 `child_thread_id`；`attempts` 自动加一。
3. `running → verifying`：必须带 `verifier_task_id`。
4. `verifying → done`：所有 item 为 `done` 或 `skipped`，且至少一个 `done`。
5. `blocked`、`failed`、`cancelled`：必须带 `reason`。
6. goal `paused` 时禁止下属 task 进入 `ready` 或 `running`。
7. goal `done` 前：至少一个 task，全部为 `done` 或 `cancelled`，无 `failed`/`blocked`/`running`/`verifying`/`pending`/`ready`。
8. goal `cancelled` 前：不得有 `running`/`verifying` task；其余未终态 task 在同一写入中置为 `cancelled`。
9. 不允许删除 goal/task/item；用 `cancelled` 保留审计记录。
10. task 为 `done`/`cancelled` 时禁止再更新其 item。
11. 依赖只允许在 `pending`/`ready`/`blocked` task 上修改；进入 `running`/`verifying`/终态后冻结。修改 `ready` task 的依赖后必须重新校验，不满足则显式改为 `pending`。
12. `reason` 只在 `blocked`/`failed`/`cancelled` 保留；恢复推进时清空。`result` 保留最近一次执行或验证摘要。

task 依赖只允许同一 goal 内。跨 goal 顺序由 coordinator 用优先级和 active goal 选择表达。

## 4. 文件契约

**位置**

`<workspace>/.peri/kanban/<goal-id>.md`

1. 工作区根由宿主从会话解析，工具不接受路径参数。
2. 本仓库 `.gitignore` 忽略 `.peri/*`；其他工作区需自行配置忽略规则，Peri 不修改用户 `.gitignore`。看板是本地工作区状态，默认不应提交。
3. 同一工作区的所有会话共享该目录；不同工作区互不可见；目录不存在视为空看板。
4. goal id 由工具生成：`goal-<uuid-v7>`；task/item 同理。输入 id 必须匹配固定前缀与 UUID 形状，拒绝路径分隔符。

**格式**

```md
# Goal: 交付 coordinator 模式

- version: 1
- id: goal-0193...
- status: active
- priority: P1
- created: 2026-12-10T02:30:00Z
- updated: 2026-12-10T02:35:00Z
- owner_session: 01a25...
- description: 把看板和分派流程落地

## Task: 实现 Kanban 存储

- id: task-0193...
- status: running
- priority: P1
- assignee: coder
- depends_on:
- attempts: 1
- executor_task_id: bg-01a2...
- child_thread_id: 01a2...
- result:

### Acceptance

- [x] item-0193... 解析器拒绝未知字段
- [~] item-0194... 文件写入使用原子替换

### Notes

执行器正在实现 store。
```

**语法规则**

1. 第一行必须是 `# Goal: <title>`。
2. goal 元数据只允许：`version`、`id`、`status`、`priority`、`created`、`updated`、`owner_session`、`description`。
3. task 元数据只允许：`id`、`status`、`priority`、`assignee`、`depends_on`、`attempts`、`executor_task_id`、`child_thread_id`、`verifier_task_id`、`result`、`reason`、`description`。
4. `### Acceptance` 下只允许 checkbox item；`[ ]` pending、`[~]` in_progress、`[x]` done、`[-]` skipped。
5. `### Notes` 为自由文本，遇到下一个 `##` 结束；不允许在其中写 H2。由 `add_task`/`update_task` 的 `notes` 字段写入，空值省略该节。
6. `depends_on` 为逗号分隔的 task id；空值表示无依赖。
7. `result`/`reason` 是单行摘要；写入时把换行规范为空格。详细证据留在子 Agent 结果里。
8. `version` 必须为 `1`；未知字段、未知 H3、重复 id、悬空依赖、依赖环都返回带文件与行号的错误。
9. 写入采用临时文件 + 原子替换；失败时保留原文件。读取时不做自动修复。
10. `priority` 允许 `P0`–`P3`，默认 `P2`；时间使用 RFC3339 UTC。

**并发**

1. 不做跨会话锁、合并或 last-writer 仲裁；冲突由 coordinator 重新读取后自行处理。
2. 同一宿主内由 Kanban 服务串行化单次写入，避免同进程并发覆盖；跨进程仍是 last-write-wins。
3. 每次写入前重新读取文件；响应带 `updated`，供 agent 判断是否看过旧版本。

## 5. Kanban 工具

模型可见名：`Kanban`。单个工具 + `action`，避免工具面膨胀。工具是 direct 工具，不经过 `ToolSearch`。

| action | 必填 | 可选 | 结果 |
| --- | --- | --- | --- |
| `create_goal` | `title` | `description`、`priority` | 新 goal 与文件 |
| `add_task` | `goal_id`、`title` | `description`、`priority`、`assignee`、`depends_on`、`acceptance[]`、`notes` | 新 task，可为每个验收项建 item |
| `add_item` | `goal_id`、`task_id`、`text` | `status` | 新 item |
| `update_goal` | `goal_id` | `status`、`title`、`description`、`priority`、`reason` | 更新后的 goal |
| `update_task` | `goal_id`、`task_id` | `status`、`title`、`description`、`priority`、`assignee`、`depends_on`、`notes`、`result`、`reason`、`executor_task_id`、`child_thread_id`、`verifier_task_id` | 更新后的 task |
| `update_item` | `goal_id`、`task_id`、`item_id` | `status`、`text` | 更新后的 item |
| `get_goal` | `goal_id` | `view`（`summary`/`full`/`task`）、`task_id` | goal 树或单 task |
| `list_goals` | 无 | `status` | goal 摘要 |
| `query` | 无 | `goal_id`、`status`、`assignee`、`ready_only` | 跨 goal 的 task 列表 |

**响应约定**

1. 默认返回紧凑摘要；`get_goal(view=full)` 才返回全部 item，控制上下文增长。
2. `get_goal`/`query` 返回 `ready_candidates`、`blocked_by`、`stale_dispatch` 等派生字段，不自动改状态。
3. `update_task` 成功后返回 `ready_candidates`，由 coordinator 显式把后续 task 置为 `ready`；不做隐式自动推进。
4. 错误使用结构化 tool error：`not_found`、`parse_error`、`invalid_transition`、`missing_acceptance`、`dependency_unmet`、`dependency_cycle`、`io_error`。不吞错、不静默覆盖。
5. `create_goal` 默认 `active`；`add_task` 默认 `pending`、`priority=P2`；`add_item` 默认 `pending`。

**工具描述要点**

1. 看板是工作区唯一、持久、coordinator 独占写入。
2. task 必须带验收 item 才能 ready；分派必须带 task_id。
3. 执行与验证必须分开；验证通过前不得 done。
4. 结果只写摘要，不把完整子 Agent 报告抄进看板。
5. 不把密钥、凭据或敏感内容写进看板。

## 6. Coordinator 模式

**进入与退出**

1. 用户输入 `/coordinator`（无参数切换），或 `/coordinator on|off`。
2. 命令由命令执行器拦截，不进入模型；模型没有切换工具。
3. 模式是会话内状态，不持久化；重启、resume、休眠唤醒后回到关闭。
4. 切换在下一个 turn 边界生效；在途 turn 不打断。TUI 明确提示“下个 turn 生效”。
5. 进入模式不修改现有会话 Goal；Goal 仍是会话执行意图，kanban goal 是工作区调度目标。
6. 命令始终注册；beta flag 关闭时从命令投影过滤，显式调用返回 `kanban_disabled`。

**工具面**

| 保留 | 用途 |
| --- | --- |
| `Kanban` | 读取、构建、更新看板 |
| `Agent` | 分派 executor 或 verifier |
| `AskUserQuestion` | 计划确认、阻塞决策、失败升级 |
| `ReadContextArchive` | 归档恢复的只读例外；仅在目录中存在时保留，不提供文件或执行能力 |

其他工具全部隐藏，包括 `TodoWrite`、`Read`/`Write`/`Bash`、`SkillTool`、`ToolSearch`/`ToolInvoke`、`Workflow`、`Goal`、`AgentResult`。deferred 索引为空。

**装配与模块归属**

| 模块 | 责任 |
| --- | --- |
| `peri-middlewares/src/kanban` | 领域类型、Markdown parser/writer、Kanban store、`Kanban` 工具 |
| `peri-middlewares/src/coordinator` | 模式状态、工具过滤、Agent 描述替换、提示词贡献 |
| `peri-acp-types` | beta flag、事件/请求载荷、控制器端口 |
| `peri-acp/src/session/command` | `/coordinator` 注册与执行 |
| `peri-acp/src/host/requests` | `kanban/snapshot` 读取与事件转发 |
| `peri-tui/src/kit` | 快照 reducer、Kanban 面板、状态栏、双语文案 |

1. 新增 `ChainSlot::Kanban` 与 `ChainSlot::Coordinator`；Kanban 提供工具与事件，Coordinator 挂在链末，确保过滤的是所有 middleware 贡献后的最终工具视图。
2. 两个槽都受 `kanban-v1` 冻结值控制；关闭时都不装配。
3. 开启时：只保留白名单；把 `Agent` 的显示描述替换为 coordinator 变体（schema 不变，`invoke` 委托原工具）；清空 deferred 索引。
4. 关闭时：恢复原工具视图；不修改任何工具实例。
5. 每轮 Reason 前读取模式状态；状态只影响当前 turn 的视图，不改变已装配的工具。
6. 系统提示词增加短段落：模式、白名单、禁止自验、先查板再分派；详细规则留在工具描述。

**Agent 工具描述（coordinator 变体）**

1. 每次分派必须以 `task_id`、`role: executor|verifier`、验收项列表开头。
2. executor：实现并回传改动文件、命令输出、证据；不得自判完成。
3. verifier：独立核对验收项，按项返回 PASS/FAIL 与证据；不得改代码。
4. 一次只派一个角色；执行与验证不得由同一个 Agent 完成。
5. 结果按 task_id / child_thread_id 映射回看板；未知结果不得静默归到别的 task。

**提示词策略**

1. 进入模式先 `list_goals`/`get_goal`，核对 `stale_dispatch`，再分派新工作。
2. 新 goal 或计划变更先用 `AskUserQuestion` 确认；已确认计划内的 task 可直接推进。
3. 只处理 `ready` task；有依赖未满足时不得跳过。
4. 每个 task 执行完必须派 verifier；验证失败可重试，连续两次失败升级给用户。
5. 不直接读写文件、不运行命令、不自行验收、不把子 Agent 自述当证据。
6. 所有状态变化立即写回看板；写回失败时停止新分派并报告用户。
7. 推荐一次只推进一个 active goal；多 goal 时按优先级选择并在面板中可见。

## 7. 执行与验收

```mermaid
sequenceDiagram
  participant U as User
  participant C as Coordinator
  participant K as Kanban
  participant A as Agent
  participant V as Verifier

  U->>C: /coordinator on
  C->>K: get_goal / query ready
  C->>U: AskUserQuestion 确认计划
  C->>K: update_task(ready)
  C->>A: Agent(executor, task_id)
  A-->>C: 后台回执(task_id, child_thread_id)
  C->>K: update_task(running, refs)
  A-->>C: 执行结果
  C->>V: Agent(verifier, task_id, 验收项)
  V-->>C: 后台回执(verifier_task_id)
  C->>K: update_task(verifying, verifier_task_id, result)
  V-->>C: PASS/FAIL + 证据
  C->>K: update_item + update_task(done/failed)
  C->>K: query ready_candidates
```

1. 分派前 task 必须是 `ready` 且有验收 item。
2. 执行回执到达后立即写 `running` 与引用；写回失败则停止后续分派。
3. 执行结果到达后派 verifier；拿到 verifier 回执后再写 `verifying`（带 `verifier_task_id`），不得直接 `done`。
4. verifier 按 item 回传 PASS/FAIL；coordinator 据此更新 item，再更新 task。
5. 失败时 item 重开为 `pending`，task 置 `failed`；重试走 `failed → ready`。
6. 依赖 task 完成后，coordinator 重新查询 `ready_candidates`，显式推进。
7. 所有结果通过后台任务完成通知进入父会话 MQ；不轮询 `AgentResult`。
8. 新 goal 和计划变更需要用户确认；已确认计划内的 task 增减与重排仍要写回看板。

## 8. 失败、恢复与并发

| 场景 | 行为 |
| --- | --- |
| 文件解析失败 | 返回 `parse_error`（路径 + 行号），拒绝写入；要求用户修复或恢复 |
| 非法状态迁移 | 返回当前状态与允许的目标状态；不改文件 |
| 缺少验收项 | 拒绝 `pending → ready` |
| 依赖未满足/成环 | 拒绝并列出未满足或环路径 |
| 写失败 | 临时文件清理，原文件保留 |
| 多会话同时写 | 不做合并；last-write-wins；同宿主单次写入串行化；agent 重新读取后处理 |
| 重启后 running/verifying | 读取时由 dispatch 探针标记 `stale_dispatch`；无法判断时标 `unverified_dispatch`；不自动恢复，coordinator 先核对再由用户决定 |
| 分派成功但看板写失败 | 停止新分派，报告用户；看板仍为 ready，存在孤儿 dispatch |
| 用户取消后台任务 | 用户经 TUI Tasks 面板取消；coordinator 等到终态后更新看板；第一版无 coordinator 取消工具 |
| Agent 未带 task_id | 无法运行时强制；结果可能无法关联；工具描述要求带，属于已知限制 |

## 9. ACP 与 TUI

> 首个实现只落地 `kanban/snapshot` 只读请求、2s 快照轮询与 TUI 面板；`peri.kanban` 能力、`peri/kanban` 失效通知和 `peri/coordinator` 状态通知是后续优化。本节保留目标形状，当前实现不发送这些通知。

**能力与事件**

1. initialize 协商 `peri.kanban`；只有协商过的客户端接收相关通知。
2. `peri/kanban` 通知：`{ revision, goal_id? }`，作为看板变更失效信号；客户端重新取快照。
3. `kanban/snapshot` 请求：`{ sessionId, goalId? }`，宿主从会话解析工作区，返回 `{ revision, goals[] }`；`goals` 是完整 goal 树，`goalId` 可选过滤；只读，要求该会话 `kanban-v1` 开启。
4. `peri/coordinator` 通知：`{ active: bool }`，驱动状态栏与面板可用态。
5. 事件链按 `ARC-EVENT-001` 覆盖：发射、序列化映射、ACP 转发、能力门控、TUI reducer；映射穷尽，不用 wildcard。
6. 首个实现不发送 `peri/kanban`；面板用 2s 快照轮询 + `r` 手动刷新，跨会话打开/刷新时取快照。事件通知与跨会话实时 fan-out 是后续目标。

**面板**

1. `PanelKind::Kanban`，只读；goal 选择器、task 树、item checkbox、状态图标、`stale_dispatch` 标记。
2. 覆盖 loading、空状态、错误、重试；错误显示文件路径与原因，不显示敏感内容。
3. 看板只由 coordinator 写；面板不提供编辑、取消或分派操作。
4. 开启 `kanban-v1` 时，旧的 Todo footer 不再渲染；关闭时保留原 Todo/Plan 路径。两者不并行显示。
5. 新文案同步 `peri-tui/locales/en/main.ftl` 与 `zh-CN/main.ftl`；键位与 footer 同源，遵守 `TUI-EVENT-002`。
6. 面板入口：快捷键 + `ui:kanban` 命令（UI 域，模型不可见）。

## 10. Beta flag 与迁移

1. ID：`kanban-v1`，注册在 `peri-acp-types/src/beta_flags.rs`，默认关闭。
2. 开启：Kanban 替换 TodoWrite；`/coordinator` 可用；看板快照/面板可用。
3. 关闭：TodoWrite 与旧 Plan footer 保留；命令投影过滤 `/coordinator`，不提供看板快照。
4. 会话装配时冻结；修改只影响新会话；子 Agent 与派生执行消费同一冻结策略。
5. 不自动迁移已有 Todo 列表；首次开启从空看板开始。
6. 删除条件：看板通过 L3 验收并稳定一个发布周期后，删除 flag、TodoWrite 与旧 Plan footer 路径。兼容不无限期保留。

## 11. 安全与观测

1. 看板是明文工作区文件；禁止写入密钥、凭据、令牌。需要引用时写资源名或路径。
2. goal/task/item id 由工具生成并校验；不接受任意路径；工作区根由宿主解析。
3. 错误日志记录动作、路径、错误类型；不记录 task 正文或子 Agent 敏感内容。
4. 观测字段：goal id、task id、状态、task 计数、revision；不把看板当执行账本。
5. 每次写入更新 goal 的 `updated`；快照带 revision，TUI 据此去重。

## 12. 验证位置

目标模块与测试入口：

- `peri-middlewares/src/kanban`：parser/store/tool。
- `peri-middlewares/src/coordinator`：模式状态、工具过滤、Agent 描述替换。
- `peri-acp/src/session/command`：`/coordinator` 注册与执行。
- `peri-acp/src/host/requests`：`kanban/snapshot` 与事件转发。
- `peri-acp-types/src/beta_flags.rs`：`kanban-v1` 注册。
- `peri-tui/src/kit`：快照 reducer、Kanban 面板、状态栏。

行为边界：

1. Store/parser：往返、未知字段、重复 id、悬空依赖、依赖环、CRLF、空 Notes、原子写失败。
2. 状态机：三级迁移、验收门槛、dispatch 引用、goal 完成/取消、paused 阻断、重试。
3. 工具：每个 action、错误码、summary/full 视图、ready_candidates、stale_dispatch。
4. Middleware：模式切换、白名单、deferred 清空、Agent 描述替换、提示词段落、退出恢复。
5. 命令：`/coordinator`、`on|off`、flag 关闭报错、available_commands 投影、事件。
6. ACP：`kanban/snapshot` 作用域、flag 门控与错误载荷；`peri/kanban`/`peri/coordinator` 事件后续补。
7. TUI：快照解码、goal 树渲染、loading/空/错/disabled/重试、旧 footer 不并行、双语文案。
8. 集成：执行 → verifying → 验证 PASS/FAIL → done/failed/retry；依赖推进；重启 stale；双会话共享看板。

已落地验证（基线 `727e2b150`）：

1. `./scripts/cargo-rmcp-patched.sh test -p peri-middlewares --lib -- kanban` → 58 passed。
2. `./scripts/cargo-rmcp-patched.sh test -p peri-middlewares --lib -- coordinator` → 6 passed。
3. `./scripts/cargo-rmcp-patched.sh test -p peri-acp --lib -- session::command` → 77 passed。
4. `./scripts/cargo-rmcp-patched.sh test -p peri-acp --lib -- kanban` → 10 passed。
5. `./scripts/cargo-rmcp-patched.sh test -p peri-tui --lib -- kanban` → 12 passed。
6. `./scripts/check-changed.sh` → 通过。

功能登记与验收：

- 功能目录新增 `F-EXT-017`（Kanban）与 `F-CTRL-007`（Coordinator）。
- 验收映射按 L1–L4 记录实现状态、证据或缺口；未实现前写“未实现/未复验”。
- 文档检查：`python3 scripts/check-feature-catalog.py`、`python3 scripts/check-feature-catalog.py --scan-links`、`git diff --check`。

## 13. 已知限制

1. coordinator 模式不持久；重启后用户需重新 `/coordinator`。
2. `task_id` 是提示词约定，无运行时强制；Kanban 只能强制自身字段与状态迁移。
3. 第一版只分派 Agent，不支持 Workflow；跨 goal 依赖不支持。
4. 没有 coordinator 取消工具；运行中任务由用户在 TUI 取消。
5. 同一宿主内由共享锁串行化写入；跨进程仍是 last-write-wins，不提供合并、租约或冲突提示。
6. `.peri/kanban/` 的版本控制状态取决于工作区自身 `.gitignore`；本仓库忽略 `.peri/*`，其他工作区需自行配置。跨机器共享需要另定路径与同步方式。
7. 看板文件过大时的面板性能与上下文预算未验证；`get_goal` 默认 summary 控制上下文。
8. 首个实现用 2s 快照轮询 + `r` 手动刷新，不发送 `peri/kanban` 事件；跨会话打开/刷新时取快照，事件通知是后续目标。
9. 首个实现使用宿主解析的 workspace root；hosted/远端 workspace 的路径一致性未覆盖，只保证本地会话。

[返回 20 工具发现与调用](20-tool-system.md) · [设计目录](README.md)
