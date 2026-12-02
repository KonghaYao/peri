# 工具审批与用户问答

状态：现行设计。工具需要批准，或 Agent 需要用户补充信息时，宿主将请求交给 `UserInteractionBroker`。两类请求共用可信执行归属和传输生命周期，由不同中间件拥有能力。

## 从工具到客户端

| 发起方 | 交互类型 | ACP 转发 |
| --- | --- | --- |
| `PermissionMiddleware` | `Approval`，工具执行前获得决策 | 每个待批项一个 `session/request_permission` |
| `HumanInTheLoopMiddleware` 的 `AskUserQuestion` | `Questions`，一组相关问题 | 一个 `elicitation/create` 表单 |

宿主提供可信 owner，模型参数无权指定审批人。TUI 和 stdio 共用 `AcpTransportBroker`。默认审批方式 Forward；显式 AutoApprove 作本地决策。经同一 broker 转发的审批与问答共享容量为一的门，覆盖整组请求；多个审批项之间不会插入另一组表单。关闭提问中间件只移除提问工具与提示词；工具审批由权限中间件独立装配。[交互类型](../../peri-acp-types/src/interaction.rs) · [转发实现](../../peri-acp/src/broker/transport_broker.rs)

## 无法作答时如何结算

| 事实 | 返回给工具的语义 |
| --- | --- |
| 用户提交表单，包括实际提交空答案 | `Answers`；审批用 `Decisions` |
| 用户 decline 或裸 cancel | `Rejected`；不合成空答案 |
| 客户端声明无交互界面、没有匹配 owner、没有在线端点或附件已脱离 | `Unanswered`，保留可判定的原因 |
| 方法不受支持、超时、连接或解码失败 | `Failed`，分别保留 MethodUnsupported、Timeout、Transport |

请求登记绑定当前会话与执行代次。回复、取消和断线竞争时只允许一次结算；旧窗口的关闭不能结算新窗口的问题。任务级 `request_task` 携带创建时的 session 与 task ID。创建轮次已结束时，只有该 session 恰有一个可用端点才可路由；多个或零端点返回无人作答。普通迟到提问不能借此取得任务归属。[会话路由](../../peri-acp/src/host/interaction_router.rs)

## 可复核的不变量

同一 broker 并发收到多项审批和提问时，客户端依次完成两组交互。关闭第一个会话后再回答旧表单，不会授权第二个会话的工具。专用权限模式和 transport 的通用一次性结算分别遵循 ARC-HITL-001、ARC-TRANSPORT-001。[交互门测试](../../peri-acp/src/broker/transport_broker_session_gate_test.rs) · [跨模块契约](../standards/architecture-contracts.md)

[返回 40 ACP 连接与会话协议](40-acp-protocol.md) · [设计目录](README.md)
