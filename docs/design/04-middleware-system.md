# Middleware 的装配与执行

Middleware 把提示词、工具声明、配置、资源和内部 Hook 组合成一项能力。只提供声明或说明文字的能力可以不实现任何 Hook。RCRA 只调用下表的六个内部 Hook。宿主不加载用户、项目或插件提供的回调。

## 装配与冻结

主会话、子 Agent 和 Workflow 共用[持有者声明](../../peri-acp-types/src/meta_harness/owners.rs)。[生产装配器](../../peri-middlewares/src/assembly/production_chain_assembler.rs)先验证蓝本与冻结的关闭策略，再绑定 MCP 池、审批端口和目标控制器。插件的来源开关独立于链槽位，具体规则见[插件选择](21-plugin-selection.md)。

系统提示可以包含工具指引和技能说明。模型看得到的声明、实际工具绑定和调用权限分别校验。首次预算估算前，ToolSearch 根据初始目录生成说明。每次 Reason 再按当前可见性重建索引与代理解析器。已发出的请求及对应 Act 使用同一份固定目录。

## 状态归属

`AgentState` 借用当前阶段，按需读取工作目录、执行身份、步骤和 Transcript 的可见消息。Hook 通过 `AgentContext` 的窄接口把修改送回对应的状态持有者。只有测试夹具 `TestAgentState` 提供可写的模拟状态。

执行结束后，`ExecOutcome` 直接交接已提交的可见消息、提醒和上下文用量。结果收集复用本次执行的身份，不再生成运行 ID，也不持有额外的消息队列。

## 六个内部调用点

| 调用点 | 触发条件 | 能力和边界 |
| --- | --- | --- |
| `before_input` | Receive 决定继续后，传入本批用户消息 ID 和本 Loop 首次准备标记 | 首次即使没有用户消息也可预载显式技能。附件、文件引用、图片和后续启发式预载只处理本批。按原 ID 替换，出错或取消也同步已经完成的替换。 |
| `before_reason_catalog` | 每次 Reason 刷新目录后、固定请求前 | Skills、SubAgent、MCP 和 ToolSearch 按本次目录准备说明与绑定。已冻结的空技能摘要保持为空。子代理从实际分派上下文继承消息。 |
| `before_tools_batch` | 模型给出整批调用之后、并发执行之前 | 先逐项审批，拒绝的调用不读文件。GitAttribution 只为获准的 Write 和 Edit 保存旧正文。 |
| `after_tool` | 本批实际执行的调用全部汇合后 | 按调用 ID 结清归因。同一文件的多个调用各有独立基线，失败结果不计入贡献。 |
| `after_tools_batch` | 整批工具交换成功提交后 | Workflow 的 StopAfterTool 检查协议指定的调用和结果。不能改写已提交的工具交换。 |
| `after_agent` | 最终回答产出后 | Goal 和 Todo 可经队列贡献去重提醒，保留已提交的回答和停止决定。 |

[调度实现](../../peri-agent/src/middleware/chain.rs) · [阶段适配器](../../peri-agent/src/agent/stages/middleware_runner.rs) · [批次执行](../../peri-agent/src/agent/stages/tool_dispatch/execution.rs)

## 失败与清理

首次输入准备之后、Compact 之前，执行器直接检查必需的系统 MCP 依赖。即使首次输入处理发生可恢复错误也要检查。准入失败或取消会丢弃候选工具，模型不会收到半套绑定。Compact 自身沿用 Task 和 Transcript 的提交规则。满足刷新条件时，宿主在摘要发布后刷新整份冻结快照，后续请求读取新快照。

审批结果必须与调用逐项对应。缺项、多项、改写调用身份或交换调用位置均不能放行。审批保留模型提出的并发关系。文件基线由单次执行批次持有，提前退出、取消或异常时随批次释放，清理无需等到后置 Hook。

冻结说明、逐请求贡献以及工具可见性的细节见[系统提示](07-system-prompt.md)、[能力开关](03-meta-harness.md)和[工具系统](20-tool-system.md)。

[返回 01 总体架构](01-architecture.md) · [设计目录](README.md)
