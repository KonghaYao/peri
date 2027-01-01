# 模型协议、请求映射与流终态

> 状态：现行设计。

Agent 的模型桥将历史、工具定义及 system prompt 组成 `ModelRequest`。`peri-model` 将请求映射到选定协议，处理认证接口、HTTP/SSE、重试与解码，再返回统一事件流。工具是否执行、历史如何保存和任务是否结束由 Agent 根据该流决定。[模型接口](../../peri-model/src/protocol/model.rs)

## 请求契约

`Model::stream` 是执行入口，`complete` 聚合同一条流。`prepare_request` 为观测构造 provider 请求，`prepare_stream` 是可选的冻结请求接口。模型支持的上下文窗口与输出上限由已解析的配置提供；调用方不能用猜测值替代。消息映射要保留工具调用与结果的身份、推理签名、usage 和停止原因。

| 协议 | 选择与请求特点 |
| --- | --- |
| Anthropic 兼容 | 依据精确模型、历史签名和输出预算选择 adaptive 或手动 thinking。DeepSeek 官方 Anthropic 域名独立处理配置的 `output_config.effort`，即使预算不足以发送手动 thinking 也不应遗漏 effort。 |
| OpenAI Chat Completions | `openai` 继续选择该编码。流内错误必须可见，结束需要有效 `finish_reason`，[DONE] 单独不足以确认成功。只在同一响应、同一候选中按索引聚合工具分片，调用 ID 不得改变。工具名可在参数开始前分片，已有参数后不得改名。结束后允许补报 usage，追加输出或改写停止原因会终止请求，整批工具不执行。 |
| OpenAI Responses | `openai_responses` 显式选择独立编码。Platform 用配置的 endpoint 和 API Key；ChatGPT plan 通过宿主注入凭据，固定公共 Responses endpoint，function tools 带 `peri` namespace。两者均发送全历史 input 和 `store:false`。 |

模型层从宿主取得 `RequestAuth`，不承担登录或读取凭据文件的职责。ChatGPT plan 认证失败不切换凭据类型。缓存分界符须在 adapter 内消费，不进入 wire。[System Prompt](07-system-prompt.md) · [模型代码索引](../code-index/peri-model.md)

## Responses 的历史与身份

普通内容块供展示和工具调度；`ProviderState` 另保存保持顺序的原生 output items，并绑定 endpoint、model、profile 和 credential reference。同一绑定重放原生项时，必须替换普通内容投影，避免重复发送。协议不依赖 `previous_response_id` 或 server 保存的 conversation。

切换绑定时先验证普通内容与原生状态一致，再只投影普通内容。旧 encrypted reasoning 不跨绑定转发。无法解释的可执行项或不一致的编辑历史显式失败。异步压缩保留需要完整回放的原生交换。新摘要不携带旧 provider 状态。[重放实现](../../peri-model/src/openai_responses/replay.rs) · [Compact](18-context-compaction.md)

## 流、取消与重试

| 观测到的事实 | 执行结果 |
| --- | --- |
| 首个可见增量前发生可重试错误 | 公共 runtime 根据错误分类、剩余次数与退避策略重试。 |
| 已交付增量后中断 | 交付 Interrupted 与部分正文，原请求不重放；Agent 在预算内决定是否进行新一轮。半成品工具调用不执行。 |
| Provider 明确给出失败终态 | 保留已交付正文与真实错误，禁止自动续跑或触发成功 hook。Chat Completions 和 Anthropic 在 SSE 错误帧中识别与 HTTP 错误相同的硬配额标识。只要结构化错误的 `code` 或 `type` 明确指向硬配额，即终止重试。收到 `content_filter`、`refusal` 或其他不支持的非空停止原因时立即终止，即使后续缺帧或覆盖结束原因也不重试、不执行工具。Anthropic 在确认停止原因后才解码完整工具参数，避免半截参数遮蔽拒绝。 |
| Responses 达到输出上限 | 仅明确的 `response.incomplete` / `max_output_tokens` 可投影已完成 items、部分正文与严格 usage。有完整工具调用时使用 ToolUse，否则为 MaxTokens，后续处理仍受预算限制。 |
| 正常完成或取消 | 已有明确协议完成证据时只发一次 Completed。无效 EOF 或取消不能伪造 Completed。流持有父取消令牌的 child，停止本流不反向取消整个会话。 |

普通限流和临时过载仍按原预算重试。明确的 `ProviderTerminal`（含 content_filter/refusal 与不完整 ToolUse 拒绝）也会停止 Active Goal 已安排的周期恢复，目标状态保持不变；空或仅推理的 EndTurn 仍报模型错误，但按可恢复错误交给 Goal 恢复。[配额与重试测试](../../peri-model/src/runtime/stream_test.rs) · [Goal 恢复测试](../../peri-acp/src/session/goal_state/mod_test.rs)

重试和观测保留底层失败原因；观测投影按级别、大小边界截断并标明截断。诊断策略服从 [架构契约](../standards/architecture-contracts.md)。新增 adapter 应在工厂显式注册，核对失败、中断、历史切换以及最后发出的原生请求。[重试实现](../../peri-model/src/runtime/retry.rs) · [Responses 流边界测试](../../peri-model/src/openai_responses/stream_incomplete_test.rs)

[返回 01 总体架构](01-architecture.md) · [设计目录](README.md)
