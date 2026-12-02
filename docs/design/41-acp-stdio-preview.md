# ACP v2 stdio 预览

> 状态：现行预览，默认关闭。仅为已配置 provider 的 stdio 部署提供 v2 适配。基础宿主、会话与执行边界见 [ACP 协议](40-acp-protocol.md)。

以 `PERI_ACP_V2_PREVIEW=1 peri acp --cwd /absolute/project` 启动。客户端在 `initialize` 职责范围内请求 v2；不请求 v2 的现有客户端仍可使用该入口。适配器投影协议并关联请求，实际执行和持久事实沿用 Host、Agent mailbox 与 transcript。兼容目标由[仓库固定的协议 schema](../../scripts/verification/fixtures/acp-v2-schema.json)界定。

## 连接与会话

一次 stdio 连接可以同时附着多个 session。每个 slot 单独管理 setup、turn epoch、待答 prompt 及前台状态。首个阻塞交互把 running 推为 requires_action，当前 epoch 的最后一个交互完成才回到 running，回合结束发布 idle 与 stopReason。陈旧交互或 attach 尝试不能复活上一回合，也不能结算后来的 attach。

| 操作 | 语义 |
| --- | --- |
| `session/new`、`session/resume` | 分别创建、附着；resume 未提供 replayFrom 时只刷新当前状态与元信息。 |
| `session/list` | 支持精确 cwd 与 opaque cursor。默认 100 项，预览 limit 上限 500；继续位置基于最后消费的原始页。 |
| `session/prompt` | 接受文本、图片和仅作为文本引用的 resource_link。成功表示消息已写入 transcript；后续执行结果看状态通知。 |
| `session/set_config_option` | 按该 slot 最近一次收到的选项与合法值验证。 |
| `session/cancel`、`$/cancel_request` | 前者作用于整个 turn，后者只处理可以确认撤回的单个 prompt 请求。 |
| `session/close`、`session/delete` | 都转发给宿主。close 释放附着，delete 提交持久删除。确认撤回的 prompt 应逐项结算，即便后续清理失败。 |

协商只公布实际支持的图片、stdio/HTTP MCP 和 session delete。permission 为基础反向请求；只有客户端声明 `elicitation.form` 后才发送表单。fork、provider 变更、鉴权方法和 MCP-over-ACP 均不由这个适配器提供。对 terminal/tool 单对象取消返回 invalid params；其他未支持方法返回 method not found。[能力声明](../../peri-acp/src/host/stdio/v2/capabilities.rs)

## 重试与取消

设置 idempotencyKey 后，消息 id 以 UUIDv5 从 sessionId 和 key 派生；无键时生成新的 UUIDv7。正在等待的同键同内容请求共享一次提交；已写入 transcript 的同键同内容重试直接返回原 messageId。复用 key 提交不同内容返回 `-32602`。幂等识别期限随消息保留期限变化，会话删除或 rewind 真正移除相应历史后，不能依赖原记录去重。Compact 只改变模型投影并保留原文。

确认撤回才以 `-32800` 结算。只有执行终态、没有具体 input 身份时，不猜测某条待答 prompt 已被撤回。相同 session 内待提交和单次提交等待者均有上限，超额返回 `-32020`。客户端可据 `data.reason` 区分容量与会话忙。close 未清理完时保留可重试 close 的 slot，拒绝通过该 slot 继续投递 prompt。[请求归并](../../peri-acp/src/host/stdio/v2/prompts.rs) · [错误映射](../../peri-acp/src/host/stdio/v2/errors.rs)

## 回放一致性

目前只接受 `replayFrom: {"type":"start"}`。适配器使用持久记录中的消息 id，给重放的消息块标记替换边界；后来的 live chunk 仍为追加。成功顺序为最后一条回放更新、`replay_complete`、当前状态快照、resume 响应、暂存的 live 更新。空回放也发送完成标志；失败或截断不产生成功标志。

回放时按 session 有界暂存 live 更新（最多 1024 条）。全量命令表与配置可合并，增量 session-info patch 保序；超限丢弃最新 live 更新并记诊断，客户端可重新同步。前台状态继续演进，失败的回放也应向客户端交还被暂缓的终态。Host 对正在执行的会话保留 setup 互斥；收到 `session_busy` 时等 idle 再 resume。目前不能承诺运行途中完整重放。

协议适配、replay、slot 所有权和外部 SDK 烟测分别有可复查入口。[适配器实现](../../peri-acp/src/host/stdio/v2/) · [兼容性验证记录](../verification/acp-v2-stdio-preview.md)

[返回 40 ACP 连接与会话协议](40-acp-protocol.md) · [设计目录](README.md)
