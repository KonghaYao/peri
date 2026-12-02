# 会话消息、Transcript 与历史读取

状态：现行设计。会话存储保留已提交的规范历史，执行器从中构造本轮模型所需的有效上下文。待发送输入、模型请求和客户端历史窗口各有自己的生命周期。

## 1. 消息身份与顺序

消息以稳定的 `MessageId` 寻址。内部新建消息默认生成 UUIDv7；[stdio v2](41-acp-stdio-preview.md) 为有幂等键的输入派生 UUIDv5，以便跨连接重试识别原消息。重放顺序取决于已提交的历史顺序，不能按 UUID 或显示行号重新排序。`BaseMessage` 保存规范内容块；文本、工具调用/结果、图片、推理和 provider 状态按各自类型保留。适配器可在请求边界转换表示，例如为 Chat Completions 工具结果图片生成 wire 消息；这些投影不写回真实用户历史。[内容类型](../../peri-acp-types/src/messages/) · [模型适配](06-model-adapters.md)

## 2. 写入与加载

| 事件 | 写入或读取边界 |
| --- | --- |
| 用户输入、可信提醒、异步结果 | Receive 经 [Thread MQ](14-thread-mq.md) 原子移交到历史，持久确认后的消息只装入热态一次 |
| 模型输出与工具交换 | 普通追加经有序 writer；Act 将 assistant 工具调用和完整结果作为同一批提交，确认后才发布，避免半个工具交换进入下一轮 |
| 冻结与继承 | 子会话持有创建时的继承 payload 与 flags 快照，先重建继承区再加载自己的历史。父会话后续追加、压缩或回滚不会改写子快照 |
| 独立 fork | 读取冻结继承和自有历史，按授权补齐归档。复制到新 thread 的消息获得新 ID，成为该会话自有历史 |
| turn 取消、失败或 writer 结果不确定 | 保留已提交的交换和 Compact 结果。能确认的快照正常采纳；无法确认时失效热态，下一次使用从持久状态重读 |

[Transcript 实现](../../peri-agent/src/session/transcript/message_transcript.rs) · [工具交换提交](../../peri-agent/src/session/transcript/atomic_batch.rs)

### Compact 与 rewind

Micro 将投影指令与相关标记持久化，保留原文。Full 原子提交摘要及旧消息的 excluded 标记。两者都等待前面的 writer，并在提交成功后发布有效视图；手动 Compact 读取当前有效集。相同迭代中 Reason 与 Compact 检查可按 transcript 实例和修订号复用模型视图，视图随内容变化或跨迭代失效。[Compact 设计](18-context-compaction.md)

rewind 按消息 ID 裁剪自有区的后缀，并在同一事务撤销因裁剪而无效的投影。内部 `rewind_to` 保留目标，ACP 用户入口含目标一起移除；所需工作区文件复原失败时不裁剪历史。事务结果不确定时须重读，不能继续显示旧热态为已确认结果。[Transcript rewind](../../peri-agent/src/session/transcript/rewind.rs) · [ACP rewind](../../peri-acp/src/session/command/rewind.rs)

### 2.8 有效上下文所有权、手动 Compact 与历史窗口

宿主同一时刻只有一份有效正文责任。窗口进入后可为 `Deferred`，首次实际执行才加载；`Resident` 时宿主持有有效 payload；`HandedOff` 时执行器持有正文，宿主容器为空；`ReloadRequired` 表示提交不确定，必须冷读。后两种状态都不能被解释为空会话。[宿主状态](../../peri-acp/src/host/acp_server_config.rs)

历史浏览另走存储的有界读口。可按已提交范围及稳定锚点读取消息，超大条目先给描述符再按块读正文；归档正文不会因此常驻模型上下文。V1 窗口与显式协商的 History V2 是不同协议；同一连接不能混用。SQLite 提供相应端口；PostgreSQL 当前不能协商这些窗口能力。页面、ticket 和详情按连接及快照验证，失效时保留错误，不能因分页失败隐式加载完整长历史。[能力协商](../../peri-acp/src/host/requests/session_caps.rs) · [ACP 协议](40-acp-protocol.md)

TUI 可释放远离视口的已提交显示段，同时失效派生索引和渲染缓存，等待渲染确认才归还预算。这不会删除历史。对象释放、分块读取和模型有效集的契约可以分别验证；仅看列表长度或一次进程 RSS 不能说明长会话的所有资源已释放。[窗口预算](../../peri-tui/src/kit/history_window/budget.rs) · [TUI 数据流](50-tui-data-flow.md)

[返回 10 Agent 执行循环](10-agent-loop.md) · [设计目录](README.md)
