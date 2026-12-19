# Peri 总体架构

> 状态：现行设计。分布式部署的容量目标与验收边界见 [Peri Swarm](60-swarm-host.md)。

本机从 TUI、print 或 ACP 客户端发起任务；[NSH](https://github.com/KonghaYao/peri-nsh/blob/main/README.md) 和其他 Managed Agents 客户端则先连接 [Swarm 网关](60-swarm-host.md)，由 Mini 本地调度或 Cluster 的 Rivet 适配器把请求路由到会话执行者。网关在进程内使用 ACP Host，不另建 Agent 循环。宿主选择工作目录、配置、资源和模型，为会话准备执行环境。Agent 从该会话的队列接收输入，调用模型和工具，向客户端交付可观察的输出。会话历史跨进程保存，执行中的任务与审批有各自的生命周期。

## 一次输入经过哪些组件

| 阶段 | 责任与交接 |
| --- | --- |
| 接入 | TUI 负责交互和渲染。ACP 解释客户端请求、协商能力并组装宿主依赖。嵌入式与 stdio 入口共用业务分发。 |
| 路由 | Controller 提供业务操作，Runtime 登记会话句柄、聚合事件和转发取消。每个执行会话持有自己的循环和消息归属。 |
| 执行 | Agent 按 Receive、Compact、Reason、Act 推进。Reason 固定本次工具视图并向模型发请求，Act 在同一绑定上执行。新工具可在下一次 Reason 进入目录。[消息与执行](10-agent-loop.md) |
| 能力 | MetaHarness 冻结可用范围。宿主按执行面向 Agent 注入中间件、工具、broker、模型和存储端口。模型 adapter 编解码 provider 协议，MCP 为会话提供外部能力。[Middleware](04-middleware-system.md) · [模型协议](06-model-adapters.md) · [工具](20-tool-system.md) |
| 返回 | Agent 产生执行与展示事件，经宿主映射到协商过的 ACP 出口。TUI 消费事件和历史投影，Langfuse 经旁路记录观测。[ACP](40-acp-protocol.md) · [TUI 数据流](50-tui-data-flow.md) |

## 三种生命周期

- **单次请求。** 模型桥组合冻结前缀、本轮贡献和当前环境，模型 transport 接收取消令牌。调用失败或中断要保留真实终态，未完成的工具参数不能送入执行器。[System Prompt](07-system-prompt.md)
- **活跃会话与进程。** Session 持有循环、运行期身份、异步任务句柄和工作中的状态。Subagent 是会话的内部异步委派，子 thread 保留持久父子关系。任务结果按收件人进入 MQ。[异步任务](16-session-async-tasks.md) · [会话 Cron 与后台任务](34-session-cron.md)
- **跨进程。** Resources 提供会话数据端口，部署可选本地 SQLite 或远程 PostgreSQL。Transcript、冻结输入、待发 MQ 与工作意图有独立的持久语义。只读浏览不启动执行。显式进入有工作意图的会话时可建立新运行。[会话持久性](17-session-durability.md) · [Thread MQ](14-thread-mq.md)

[Coordinator](35-coordinator-board.md) 把用户要求拆成有依赖和验收条件的工作，向内嵌 Board 提交计划。`peri-mcp-board` 通过 rs-board 管理组织、任务、消息和租约，ACP 宿主领取可执行的工作并驱动 Agent。模型结束、任务结算和用户目标通过验收分别判断。

## 装配与依赖

`peri-acp-types` 声明共享协议与端口。`peri-agent` 拥有执行内核与中间件接口，`peri-middlewares` 实现接口，ACP 宿主选择具体实现。`peri-runtime` 依赖会话句柄契约。分层检查允许宿主在装配处引用具体实现，执行路径仍经其端口调用。[分层检查](../../scripts/check-layer-imports.sh)

`peri-config` 从选定输入解析不可变配置快照。Resources 保存与读取会话数据。MCP 连接池归 Middleware，外部工具的文件、进程与环境由相应 provider 访问。`peri-process` 提供 OS 子进程树控制，调用方负责等待与清理。[配置](02-configuration-authority.md) · [交互 broker](43-interaction-brokers.md)

事件途经 Runtime 时补上会话身份与序号，同一会话的旧 epoch 不能与新运行混用。取消由宿主向当前运行转发，执行内核裁决传播范围。关闭时终止和回收本进程持有的资源，已持久接纳的输入按 MQ 契约处理。[Runtime 路由](../../peri-runtime/src/runtime.rs)

修改跨层行为时，从 [架构契约](../standards/architecture-contracts.md) 定位不变量，从 [功能目录](../reference/feature-catalog.md) 和 [验收映射](../verification/feature-acceptance.md) 查用户可见的验收边界。其他主题按 [设计目录](README.md) 阅读。

[Lean 架构验证](../verification/lean-architecture.md)分别检查工作区依赖图和运行期交接，列出上下文、工具绑定及资源回收的证明范围。

## 本章专题

- [02 配置来源与生效边界](02-configuration-authority.md)
- [03 MetaHarness 装配](03-meta-harness.md)
- [04 Middleware 与钩子](04-middleware-system.md)
- [05 实验开关](05-beta-flags.md)
- [06 模型适配](06-model-adapters.md)
- [07 系统提示词](07-system-prompt.md)
- [08 系统提醒](08-system-reminder.md)
- [09 Git 变化提醒](09-git-watch-middleware.md)

观测链路的交付与关闭语义见 [71 遥测导出](71-telemetry-export.md)。

[返回设计目录](README.md)
