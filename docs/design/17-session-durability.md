# 进入会话时恢复中断工作

状态：现行设计。正常执行由在线会话持续推进。进程中断后，用户再次进入可执行会话，Peri 从已提交事实建立一次新运行。端到端验收的证据与缺口独立记录于[恢复验收](../../spec/issues/2026-11-18-session-durability-verification.md)。

## 1. 进入条件

普通 `session/load` 或 `session/resume` 进入恢复流程。进程启动、列表、只读历史浏览、创建新会话及 fork 均不触发旧工作的恢复。进入一个根的子树只检查该范围；已在线的执行沿用原实例。父会话可以空闲，只有有工作意图的 child 续跑。[宿主入口](../../peri-acp/src/host/recovery/wiring.rs)

## 2. 持久事实

### 2.1 工作意图

| 字段或状态 | 中断后如何解释 |
| --- | --- |
| `threads.work_state = working` | 可进入候选，须复核存储、工作区、生命周期和终态 |
| `idle` | 不自动续跑；仍可接受显式新工作 |
| `stopped` | 保留用户停止意图；被动回调不能解除 |
| `agent_status` 和关闭状态 | 已终态或关闭不重新启动；历史遗留的单独 Active 标记不足以授权 |

`work_state` 表达工作意图；运行令牌、TaskManager 和当前运行身份属于进程。老库迁移默认为 idle，不因升级唤醒历史会话。

### 2.2 上下文占用

`context_usage_tokens` 是最近一次已保存的有效上下文占用。空值表示未知；展示它不需要加载历史正文或启动模型。

## 3. 根范围与结果路由

恢复按 `parent_thread_id` 解析根和子树，检查关系、环境和可执行性。工作子会话使用原 thread、已保存的冻结配置与继承上下文。以保存的 `completion_target` 找实际结果收件人，显式 resume 的收件人可以与创建它的父级不同。缺失、无效或跨根的结果目标暴露失败，避免把结果送错会话。

## 4. 一次恢复

1. 根范围合并重复进入，协调器逐个复核 working 候选，建立直接收件地址与当前运行登记。
2. 按直接 owner 查询 Workspace 中仍存活的 Shell。查询不可达时标为未知；同一进程可为查到的任务重新建立观察。外围服务没有保留的进程、连接及停机期间事件无法重放。
3. 外围查询结束后再检查 generation、Stop、关闭和是否出现新运行。接纳的 thread 通过 MQ 得到可信恢复提醒，再走原执行循环。旧运行绑定的控制消息保持失效。
4. 历史展示可成功而恢复失败。宿主通过 `_meta.peri.recovery` 报告结果；可展示但不能执行时标记 blocked，执行请求收到 `-32017`。窗口加载可延后读取有效正文，`executionReady` 描述执行资格。[准入](../../peri-acp/src/host/recovery/coordinator/admission.rs) · [协议测试](../../peri-acp/src/host/recovery_wire_test.rs)

## 5. 并发与事务

### 5.1 准入与收尾

启动前先持久提交 working；若写入失败，本轮不调用模型。自然收尾以存储操作检查是否仍有要求处理的工作，再决定能否转 idle。恢复启动过早失败，撤销本次内存准入，遗留提醒可在下次进入复用。

### 5.2 消息接纳

满足 Required、模型可见及相应激活条件的消息可将活动目标由 idle 提升为 working。待发草稿和仅 UI 可见的提醒不自动放行。尚未进入该根时，持久写入不会冷启动模型。

### 5.3 Child 终态

child 终态、工作意图、原目标 MQ 的结果和适用的接收方意图由后端原子结算。重复或迟到回调以稳定身份核对，已经写下的终态优先。没有结果的终态使用单独的原子端口；无法确定提交结果时保留不确定性。[资源端口](../../peri-acp-types/src/session_resources/session_resources.rs) · [嵌套恢复测试](../../peri-acp/src/host/recovery_parent_binding_test.rs)

### 5.4 Stop

显式 Stop 与准入共用协调；取消范围按已登记的父子取消策略计算。停止不撤销已提交历史，尚未移交的 MQ 消息留待显式继续。

### 5.5 历史 sync 中断

非根 child 残留 Active、工作意图为 idle/stopped、本进程无活动实例且关闭已结清时，依次按 Error/Cancelled 收敛。此处只处理旧记录，不注入提醒、不产生虚构结果。V5 的 Agent 工具委派统一后台执行。[中断处理](../../peri-acp/src/host/recovery/interrupted.rs)

## 6. 保证范围

存储保存历史、MQ、工作意图和既有配置，不保存原执行栈、每条结果的模型 ACK 或第三方调用的副作用。模型根据恢复提醒和当前证据继续工作；返回未知的外部写入不能自动重做。正常后台投递和处理责任见[异步任务](16-session-async-tasks.md)，崩溃时的消息归属见 [Thread MQ](14-thread-mq.md)。

[返回 10 Agent 执行循环](10-agent-loop.md) · [设计目录](README.md)
