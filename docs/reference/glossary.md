# Peri 领域术语

本文用于查词。会话绑定、MCP 缓存与配置的行为契约分别由下列设计维护。

## 会话与工作区

| 术语 | 在 Peri 中的含义 |
| --- | --- |
| 机器（Machine） | 用稳定 UUID 标识的部署环境，可拥有多个工作区；机器名称可改。Native 使用本机保存或显式提供的 ID，Virtual 使用部署提供的 ID。 |
| 项目（Project） | 组织相关会话的单位。本地仓库及其关联 worktree 可同属一个项目，独立 clone 默认分别归属。 |
| 工作区（Workspace） | 某台机器上的 Git worktree 或非 Git 启动目录，以机器和规范根路径登记。一个 worktree 的不同子目录通常共享工作区。 |
| 执行目录（Execution directory） | 会话解析相对路径、启动工具和发现项目说明的位置，可以是工作区的子目录。 |
| 会话（Session / Thread） | 具有连续历史的持久记录，代码用 `ThreadId` 寻址。同一终端可以先后进入不同会话。 |
| 根会话（Root session） | 父子会话树的根。按 ID 可在有读取权限的存储中查历史；执行仍需验证保存的绑定与环境。 |
| 执行环境（Execution environment） | 为本次执行提供机器身份及有效工作区位置的宿主环境。持久归属经 `threads.workspace_id → workspaces.machine_id` 查询。 |
| 执行绑定（Session binding） | 会话保存的项目、工作区与工作区内相对目录。宿主据此复核执行资格；跨实例互斥另由部署管理。 |
| 运行资源所有者（Runtime resource owner） | 负责一次运行及其子任务、后台资源和关闭结算的实例。该实例退出后，持久会话仍有独立身份。 |
| 归档（Archived） | 将根会话在普通列表和归档列表之间移动，可撤销。隐藏（hidden）、删除和停止执行有各自的操作。 |
| 工作区鉴权范围（Workspace authorization scope） | MCP OAuth 按 principal、工作区和 server key 保存。相同 principal 下的兄弟 worktree 有独立的工作区凭证。 |
| 位置重定位（Relocation） | 工作目录搬到新路径的情形。现行绑定保留原路径，宿主不会自动把它改指新位置。 |
| 跨工作区续作（Continue in another workspace） | 从已有历史在另一个工作区建立新会话。普通 load/resume 使用原绑定。 |

[会话身份与执行绑定](../design/11-session-identity.md) · [Machine、Workspace 与 Session 存储](../design/12-session-storage.md)

## 回合与执行

| 术语 | 在 Peri 中的含义 |
| --- | --- |
| 回合（Turn） | 准入/托管层对一次被接纳输入（根会话为用户输入）的持久任务单元：从受理到最终结果或终止的全过程，包含为其服务的 `0..n` 次执行尝试、steer 与宿主自动续跑（后台结果、pending result、崩溃恢复）。`TurnId` 由开启该回合的持久用户条目派生（`turn_input_<inputId>` / `turn_<itemId>`），跨重连与回放稳定；状态 `queued → in_progress ⇄ waiting → completed / failed / cancelled`：`waiting` 表示当前没有执行尝试在跑，但本回合仍预期自动续跑或恢复；终态只在最后一次尝试结束且没有后续自动续跑时写入（取消可立即写入），写入后不可重开。同一会话同一时刻至多一个普通 open 回合（等待期仍占位，普通新回合返回 `turn_in_progress`）。边界：Swarm 的 `turns.*` 与 `agent.session.turn.*` 是唯一公开 Turn 表面，`turns.*` 不暴露尝试列表、等待原因或尝试数；直接 ACP / TUI 的轮次是视图；子线程 `turns` 是只读历史投影；`peri_acp_types::session::TurnId` 与 `AttemptContext.turn_id`（legacy execution correlation）不是本词条的 `TurnId`；无 live host 时 `update` / `delete` / `cancel` 为 `502 session_resume_required`，live open Turn 阻塞普通新输入为 `409 turn_in_progress`。 |
| 执行尝试（Attempt） | 一次由宿主发起的 prompt 派发及 ReAct 执行：从执行装配到循环退出、终态发布并释放执行锁。每次派发新建；可在同进程挂起等待并在唤醒后继续；不可跨进程恢复、不持久化、不可重放；同一线程同一时刻至多一个前台 Attempt；一个 Attempt 至多属于一个 Turn；宿主自动续跑产生的 Attempt 属于开启相关工作的原 Turn，不新建 Turn；直接 ACP prompt、cron、Turn 终态后到达的后台结果、子 Agent 任务与 Workflow Agent 任务是无 Turn 的独立 Attempt。边界：`AttemptContext` 是它的执行上下文；执行身份概念是 `AttemptId`（字段 `attempt_id`），线缆关联字段是 `_meta.peri.requestId` + `generation`（两者不合并、不相等）；`AttemptContext.turn_id` 是遗留执行关联字段（legacy execution correlation），不是 `TurnId`。执行层事件与线缆字段用 `attempt_id`（真实 AttemptId），`_peri/attempt` 一次调用对应一次 Attempt。 |
| 步骤（Step） | Attempt 内一次语义 ReAct 迭代：Receive 接纳语义迭代 →（有压力时）Compact → 一次成功 Reason → 一轮 Act（工具批次或最终/截断响应）。`step` 仅在 Attempt 内从 1 递增；每次 Step 结束发出 `StepCommitted`（每 Act 提交的唯一现行名），不是 Turn 或 Attempt 的终态。边界：deferred steer、idle 等待、挂起/唤醒与 provider 传输重试不推进 Step；截断/流中断的续跑在同一 Attempt 进入下一 Step，受迭代预算约束。 |
| 模型请求（Model request） | Reason 阶段向 provider 发出的一次逻辑推理请求，包含该请求的传输重试。归属 `(attempt_id, step, message_id)`，可带 provider `request_id`。边界：不是对外执行对象，也不单独跨层；provider 重试计数 `LlmRetrying.attempt` 不是 Attempt；标题、预测、compact 摘要等辅助模型调用不在本模型与 Turn 用量内。 |
| 自动续跑（Automatic continuation） | 宿主在没有用户新输入时，为处理后台结果、pending result 或崩溃恢复而自动发起的执行派发；每次创建新的 Attempt，归属开启相关工作的原 Turn，不新建 Turn；宿主以 `runKind="continuation"` 与 `idle._meta.peri.pendingContinuation` 报告归属与继续条件。边界：原 Turn 已终态（尤其取消）之后到达的后台结果不重开原 Turn，也不新建 Turn，按无 Turn 的独立 Attempt 处理；直接 ACP 无 Turn；cron/scheduled 等非 Turn 触发不是原 Turn 的自动续跑（`runKind="execution"` 不满足采纳条件）；子 Agent / Workflow 内部执行不是 Turn 的自动续跑；Swarm 不向宿主传 TurnId（D7）。 |

[Swarm 托管 API](../design/61-swarm-managed-api.md) · [ACP 协议](../design/40-acp-protocol.md)

## 协调、运行与验收

| 术语 | 不能混淆的边界 |
| --- | --- |
| 回执 / 终态 / 验收 | 任务 ID 能定位派发；执行终态说明这次运行如何结束；验收需要另行核对产物。Automation 的 Invocation completed 也只代表目标已受理。[异步任务](../design/16-session-async-tasks.md) · [自动化](../design/62-swarm-registry.md) |
| Mini / Cluster | Mini 在本地调度，Cluster 通过 Rivet 定位会话；两者复用进程内 ACP Host。NSH 是接入 Mini 的客户端。[调度](../design/65-swarm-session-scheduling.md) · [NSH](https://github.com/KonghaYao/peri-nsh/blob/main/README.md) |
| ACP v2 / History V2 | 前者是连接协议；后者是独立协商的历史加载能力。握手成功不代表已启用 History V2。[协议](../design/40-acp-protocol.md) |

## MCP 缓存

| 术语 | 在 Peri 中的含义 |
| --- | --- |
| MCP 响应缓存（MCP response cache） | 复用已读取的工具描述、资源或技能响应。正在运行的服务、工具授权和工具执行输出分别由各自的模块维护。 |
| 缓存总开关（Cache master switch） | 控制当前 pool 是否允许保存或复用响应；开启后，每条响应仍须满足认证、来源及有效期等条件。 |

[MCP 客户端响应缓存](../design/24-mcp-cache.md)

## 配置

| 术语 | 在 Peri 中的含义 |
| --- | --- |
| 配置来源（Configuration source） | 提供输入的文件、具名环境变量或显式部署参数。 |
| 有效配置（Effective configuration） | 经过默认值、来源合并和领域校验后给业务使用的配置。 |
| 配置权威面（Configuration authority） | 负责解析、解释来源及接纳配置变更的模块。业务组件从它产生的快照读取。 |
| 配置作用域（Configuration scope） | 由绝对执行目录和选定的全局 settings 路径界定的一份配置视图。 |
| 配置快照（Configuration snapshot） | 采集到的输入经过解析得到的不可变视图。重载会产生新快照，原使用方仍可持有旧视图。 |
| 配置版本（Configuration revision） | 由作用域及来源内容计算的版本标识，用于冲突检测；不能用作凭据或全局递增序号。 |
| 编辑基线版本（Edit baseline revision） | 编辑开始时捕获、随草稿提交的 expected revision；以保存操作返回的已接纳快照更新界面。 |
| 字节 CAS（Byte compare-and-swap） | 比对预期正文后才替换一个文件。能区分不存在与空文件；协作写者共用该路径上的锁。保证范围仅为该文件。 |

[配置来源与生效边界](../design/02-configuration-authority.md)
