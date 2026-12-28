# Swarm 托管会话与事件

> 状态：现行设计。本文描述 Swarm 已实现的 Managed Agents 会话子集。具体方法、请求约束及错误体由 [HTTP 路由](../../peri-swarm/src/http/mod.rs) 和 [请求解析](../../peri-swarm/src/http/request.rs) 定义；使用者视角的端到端流程见 [外部 Agent 接入指南](../reference/swarm-agent-integration.md)。相邻资源见 [环境与 MCP](63-swarm-environments.md)、[注册表](62-swarm-registry.md)。

## 从创建到追问

1. 网关用部署级 Bearer 校验数据请求，健康检查独立。支持的 beta 值为 `agents=v1`；另有 `x-peri-swarm-contract` 响应头（当前契约 `2`）与 `x-peri-swarm-expect` 请求版本门禁。Vault 的 beta 门禁与错误信封另见其专题与接入指南。
2. `POST /v1/agents/sessions` 创建或复用公开会话；会话执行者在状态库登记身份后建立 ACP Session。首轮 `input` 支持一个官方 `user` 消息，按顺序用换行合并非空 `input_text`，也接受已有的字符串和文本对象。流式创建先建立订阅，再调度首轮，客户端读取响应可能晚于首轮开始。非流式首轮错误可直接返回 HTTP 错误，流式首轮失败通过流报告。
3. `POST .../{id}/events` 接受一条消息、取消、MCP 审批回复或 [AskUserQuestion 表单答复](../reference/swarm-agent-integration.md)。表单通过 `peri_elicitation_request` 标识，答复类型为 `agent.session.input.peri_elicitation_request_result`。回答只能结算原问题，不能结算其他会话或审批。普通新回合消息的 `202 inserted` 表示已持久化输入收据、用户 item 和 `queued` 预留。向已有 turn 注入 steer 或提交控制答复不会新建 turn。模型的输出和终态从 SSE、items 或 turns 读取。官方 events 信封只受理一条，不提供整批原子提交。
4. 重试同一输入需复用同一 `inputId` 或 `Idempotency-Key` 字节串。普通输入同键同内容不重复执行，失败收据的重放规则见下文；不同内容为 `409 input_conflict`。无键的官方消息生成一次性 ID。未指定 `logicalId` 时，创建键可派生稳定的会话身份，不是追问键。普通 HTTP 创建的[首轮](../../peri-swarm/src/actor/service/turns.rs)按根会话身份使用内部收据；已有首轮不能用重复 create 追加。冷会话已有历史时还可能只返回已存会话。追问请向 events 提交新的输入键。

普通输入先登记不可撤销的收据，再记录用户条目并预留 turn。每条收据从 `accepted` 走向 `handed_off` 或 `failed`，重复写同一状态安全，迟到的相反结算不能改写结果。失败收据再次提交返回 `503 queue_unavailable`。普通 turn 的提交已不在途时，若收据仍为 `accepted` 但预留行缺失或已失败，[重放检查](../../peri-swarm/src/actor/service/turns.rs)也返回 `503`（`operation=replay_failed_input`）。确认需要重新执行后才换新键。已启动的 turn 不能再排队，已结束的 turn 不能被迟到的启动写入重新打开。恢复时仍以 turn 记录判定执行结果。[收据提交](../../peri-swarm/src/actor/service/commit.rs) · [持久化并发测试](../../peri-swarm/src/store/postgres/contract_test/turns.rs)

会话同一时刻只准入一个普通 turn，已持久化但尚未启动的 turn 也占位。冲突返回 `409 turn_in_progress`。取消运行中的 turn 时绑定当前 `requestId`，收到 `202` 不证明执行已停止。若只有 `queued` 预留，取消在同一准入锁内将其结算为 `cancelled`，执行者随后不再调用模型。没有目标的空闲会话接受未指定目标的取消，但不影响下一轮。Peri 扩展支持在取消事件中指定 `turn_id`：首次提交时目标不匹配返回 `409 session_conflict`，不写收据；同一键改换目标返回 `409 input_conflict`。首次下发失败不写成功收据，同键重试下发失败会标示原收据已受理。actor 重启后不会把同一取消键误投给新的 turn。等待期（`waiting`）取消在准入锁内立即写 `cancelled` 并保留 `created_at` / `started_at` / `usage`，且在 `session/cancel` 入队前持有 steer 与准入锁，避免旧取消命中随后准入的新 Turn；无 live host 的 `update` / `delete` / `cancel` 返回 `502 session_resume_required`，有 live host 且存在 open Turn 时阻塞普通新输入的是 `409 turn_in_progress`，两者分开判定。[准入与控制](../../peri-swarm/src/actor/service) · [HTTP 契约测试](../../peri-swarm/tests/it/http_contract)

[写入口](../../peri-swarm/src/actor/service/api.rs)会在查旧收据前尝试[结算未启动的预留](../../peri-swarm/src/actor/service/activation.rs)。普通非 Vault 会话在没有活动宿主、受管任务或待移交工作的情况下，单次扫描最多 200 行，将无人领取的 queued 行及相应收据置为 failed。只读查询不做这项清理；同键重试可能改变旧预留状态，但不会因此重放执行。

## SDK 请求边界

兼容基线包含官方 Node `openai@7.73.0` 的 `client.beta.agents.sessions`。HTTP 层把 SDK 请求、旧版别名和流选项转换为服务命令。对声明不一致的 `tools` 与 `agent.tools` 返回 400，包括一侧明确传入空列表或 `null` 而另一侧授予工具的情况。工具准入及旧会话恢复共用 Peri 的允许列表解析规则。已存声明不可解释时，当前连接的工具列表关闭，原始记录保持不变。

鉴权头、协议期望头、beta 头和幂等键各至多一份。会话、环境和文件列表按解码后的参数名拒绝重复键。事件游标的多个来源必须一致，序号范围为 0 到有符号 64 位整数上限。错误对象 `error` 包含 `type`、`message`、`param`、`code` 和 `details`。已知的字段路径放入 `param`，其他情况为 `null`。原有 Peri 错误码和详情继续可读。

创建或更新支持 `review: "none"`，其他 review 配置返回 400。当前网关没有计费和访问计划执行能力，`spend_control` 返回 `{"limit":null,"consumed":null}`。请求可省略预算，或用 `null` 和 `{"limit":null}` 表示无限额。正整数分限额和 `access_programs` 返回 422。验证在创建工作目录和启动执行前完成。

## 保存的 Agent 如何绑定到会话

新会话可以提交顶层 `agent_id` 并用 inline `agent` 显式覆盖支持的属性。会话 owner 读取一次注册表，检查可执行性，在首次创建的会话行持久化 `agent_id`、`agent_json`、model、instructions 和 MCP 声明。仅提供 inline 配置的会话使用内部身份 `root`；顶层 `agent_id:"root"` 不指代注册项。

按相同 logical ID 重试时先检查已保存的选择与覆盖。相同保存 ID 复用会话快照；换绑或显式覆盖与已有内容冲突会被拒绝，不能用重试更新定义。后续 POST update 可改本会话的 model 和 tools，不能改 instructions 或换绑。注册表后续改名、不可用或删除不改变旧会话。

list 的 `agent_id` 按会话快照精确过滤后才分页。`root` 只匹配 inline 或旧行，省略为全部，空串为空页。REST、SSE、actor 活动帧和回放使用同一会话投影。工具 URL 去掉 userinfo、query 与 fragment，headers、凭据、审批或延迟加载声明不进入公开投影。[选择器与投影](../../peri-swarm/src/domain/session_agent.rs) · [双库重开验证](../verification/peri-swarm-agent-sessions-v4.md)

## 会话投影

| 读取 | 投影来源与边界 |
| --- | --- |
| sessions.list / retrieve | `requires_action` 优先于 `in_progress`，其后为失败或空闲。只有在当前 prompt 代次、未过期且未结算的请求才可答复。失去 actor 后遗留的审批按 `actor_lost` 或 `turn_ended` 结算。 |
| hosted 环境 / cwd | `environment` 投影公开类型与 ID；有绑定时，公开 cwd 为工具实际运行的沙箱工作目录。持久行的 cwd 用于网关侧 ACP 装配。单条读取仅尽力观察沙箱服务状态，列表不会逐条探测沙箱。 |
| usage | 单个会话按 turn 聚合已观察的调用事实。`input_tokens`/`output_tokens`/`cache_*`/`total_tokens` 只在有 token 上报时出现；`calls` 是**有 token 上报的调用数**（历史语义不变），`model_calls` 是**全部已观察模型调用**（含未上报收据与失败调用）；`coverage` 由二者派生（`complete`/`partial`/`none`/`unknown`）；`request_id` 保留最新 provider id。请求 id 只存在于 `turn.usage`：`request_ids` 按顺序保留最近 32 个、`request_ids_omitted` 记录截断数（混有 root/子 Agent id）；会话级 `UsageTotals`（sessions.retrieve / metrics）不保留任何请求 id。未知不等于免费：只有「调用收据」的 turn 仍有 `usage` 对象（`model_calls≥1`、`coverage:"none"`），聚合把无 `model_calls` 的旧行计为 `turns_without_model_calls` 并令 `coverage:"unknown"`（此时 `model_calls` 是下限）。辅助模型调用（标题、预测、compact）**不在 turn 计量范围**，不是「未知=免费」；子 Agent 调用并入父 turn，不单列来源。列表固定返回 `usage:null`，避免逐会话扫描 turn。 |
| turns / subagents | 按会话归属分页；subagents 从 Peri 会话树派生，包含下级与已关闭子线程，排除根。读取接口不提供外部启动或迁移子 Agent 的操作。 |

发送审批答复时须给出当前 request ID，决策支持 approve、deny、cancel。禁止将旧 turn 的审批重定向到新 turn。先交付给活动请求，再持久化结算，最后从内存待办移除。送达失败返回 502；结算写入失败返回 `503 required_action_settlement_failed` 并保留待办。重连时先结算过期项，回放按 pending/settled 折叠，再补当前有效快照，覆盖申请早于游标但仍待答复的情况。审批结算本身不会结束 turn。更新会话可替换支持的模型、工具、metadata 与 prompt cache 选项，修改 instructions 不受支持。更新和删除在有 live host 且存在 open Turn（含 `waiting`）时返回 `409 turn_in_progress`；无 live runtime 但持久 Turn 仍开放时，返回 `502 session_resume_required`，先完成恢复判定。[审批验证](../verification/peri-swarm-requires-action-2026-11-21.md) · [子线程投影](../verification/peri-swarm-subagents-2026-11-27.md)

## Turn / Attempt 与等待期

Turn 是 Swarm 准入/托管层的持久任务单元；Attempt 是 ACP Host 发起的一次 prompt 派发及 ReAct 执行。Turn : Attempt = 1 : 0..n，Attempt : Turn = 0..1。`turns.*` 仍是唯一公开 Turn 表面，字段集合不变（`id/object/agent_id/session_id/status/created_at/started_at/completed_at/subagent_id/error/usage`），不暴露 Attempt 列表、序号、等待原因或 pending 计数。术语见[术语表](../reference/glossary.md#回合与执行)，跨模块契约见 [ARC-TURN-001](../standards/architecture-contracts.md#arc-turn-001)。

以下为现行行为（D4 / Q1 方案 A）：

- 状态机：`queued → in_progress ⇄ waiting → completed / failed / cancelled`。`waiting` 表示当前无 Attempt 在跑，但原 Turn 仍预期自动续跑（后台结果 / pending result）、恢复或显式 steer；等待期仍占同一会话唯一 open Turn 名额。
- 等待期事件与终态：`waiting` 不产生新的官方 Turn 事件；Turn 级 `agent.session.turn.in_progress` 与 `TurnEvent::Started` 只在首次启动发一次，终态事件只在最终终态发一次，`waiting ↔ in_progress` 不重发。终态只在最后一次 Attempt 结算且宿主报告 `pendingContinuation=false` 且无未决 steer 时写入；失败且 `pendingContinuation=true` 时保持 `waiting` 且不写 Turn `error`。取消 `queued` 或 `waiting` Turn 直接写入 `cancelled`；取消 `in_progress` Turn 须等待宿主结算当前 Attempt。终态不可重开。等待期取消保留 `created_at` / `started_at` / `usage`，不复用 `cancel_unstarted_turn`，并在 `session/cancel` 入队前持有 steer 与准入锁。`queued` Turn 在宿主丢失时仍按 #731 置 `failed`，`in_progress` 规范为 `waiting`，`waiting` 保持。
- 续跑归属：宿主自动续跑（`runKind="continuation"`，会话级 `_meta.peri.pendingContinuation`）归开启相关工作的原 Turn，不新建 Turn，不向宿主传 TurnId（D7）。`waiting` 期被采纳的 continuation 是原 Turn 的下一 Attempt；并发 cron / scheduled 等 `execution` 不采纳、不改变 Turn、不计 usage、不分配 `outputIndex`，根输出写无 Turn 标记（`recovered:true`）；终态后迟到后台结果不重开原 Turn。宿主丢失后 `session/resume` 的恢复续跑归原 Turn，作为下一 Attempt；只有恢复失败、阻断、根被 `skipped` 或无可恢复工作才写 `failed`，并保留稳定恢复原因分类。
- 等待期 steer 与输入门：`waiting` 期显式 steer 作为同 Turn 下一 Attempt 受理（`runKind="queued"`），不新建 Turn；有 live host 且存在 open Turn 时普通新输入返回 `409 turn_in_progress`。无 live host 期间只读 `turns.retrieve` 返回 `status="waiting"`、`completed_at=null`、`error=null`，`update` / `delete` / `cancel` 返回 `502 session_resume_required`；502 是恢复门，不能与 live open Turn 阻塞新输入的 409 混写。无 per-Turn 墙钟；1800 s / 300 s 是每次 Attempt / steer 等待终态的上限，不是 Turn 墙钟。
- usage 与输出：`usage` 跨所有已采纳 Attempt 累计（含自动续跑与恢复续跑），等待期与未采纳的并发执行不计入；`started_at` 为第一个 Attempt 启动时间，`completed_at` 只在最终终态写入；`waiting` 行保留已累计 `usage`。`next_output_index` 与 `closed`/`identities` 属于 Turn 级，续跑 Attempt 继续编号并拒绝迟到块。
- 会话投影：只要存在 open Turn（`queued` / `in_progress` / `waiting`），`sessions.retrieve/list` 的 `status` 投影为 `in_progress`（`requires_action` 优先）；不新增 `SessionStatus` 取值。`SessionView.turn` 仍只投影 live Attempt 槽，等待期为空形状。
- HTTP 契约：`x-peri-swarm-contract` 为 `2`（响应头始终 `2`）；请求携带 `x-peri-swarm-expect: 1` 时返回 `409 unsupported_contract`。普通路由错误 `details` 为 `{received, supported}`（`supported` 为 `"2"`）；`/v1/vaults*` 走同一校验但使用 Vault 错误信封（额外 `type`/`param`，`details` 为 `{}` 且不回显收到的头值）。不带 expect 的 OpenAI 兼容客户端仍可连接，但会观察到 D4 语义（`waiting`、终态延后、`usage` 归属扩大，见[接入指南](../reference/swarm-agent-integration.md) §1.3 与 §7）；旧客户端须锁步升级。
- 存储边界：不新增表/列/索引/约束/检查值，无 DB schema/DDL 变更；`SWARM_STATE_CONTRACT` 保持 `peri.swarm.postgres/v1`。状态转换经既有行上的条件转换（`TurnTransition::{Wait,Resume,FailQueued}`）实现。

## 事件日志与续读

流式创建在 JSON 请求体中传 `stream: true`，可选 `stream_options.include_obfuscation`。独立订阅使用 `GET .../{id}/events?include_obfuscation=false` 关闭填充。两者默认在官方事件加随机字母数字 `obfuscation`，仅影响当前连接。自定义帧、持久行、事件身份与续读游标都不包含填充。非流式创建附带 `stream_options` 返回 400。

实时和回放用同一个事件构造器。助手开始时，`item.added` 的状态为 `in_progress` 且内容为空，`content_part.added` 开始一个空文本块。完成时按顺序发 `output_text.done`、`content_part.done` 和带完整文本的 `item.done`，SDK 通过最终条目收集 `finalResult()`。

`GET .../{id}/events` 无游标时从当前末尾监听；指定 `afterSeq=0` 才从头回放。有游标时先补读 `seq > after` 的 backlog，再接实时广播。网关重启后，即使尚未重新附着 ACP 宿主，已登记的会话也可从持久化日志订阅；当新输入重新附着宿主时，同一订阅继续收到事件。`Last-Event-ID`、`?afterSeq=`、`?after=` 同时给出时必须相等，否则返回 `400 conflicting_cursor`。持久化 item 的 SSE `id` 等于递增的 `seq`。实时 delta、turn、官方事件和 gap 都不推进持久游标。收到 gap 或断流时，用最后一个已处理持久 item 的序号补读；只按实时 delta 的数量续读会遗漏或重复内容。

| 数据 | 实时发送 | PostgreSQL 与回放 |
| --- | --- | --- |
| assistant 正文 | 按 chunk 发送文本 delta，并提供官方文本事件 | 同一流写成完成 item；回放可合成为一次全文 delta，chunk 边界不保留。 |
| 推理 | 自定义推理 delta | 与正文各有独立 item；不生成没有真实来源的官方推理 delta。 |
| 工具、审批、用户输入 | 按事件投递 | 各帧持久化，可按 item/审批 ID 关联；已结算或过期待办不得重放为可操作审批。 |
| turn 与用量 | 在途状态、已观察的用量、终止结果 | 终态和用量可另由 turns 查询。历史回放不重复计数。 |

`GET .../{id}/items` 的 `data` 是官方 item 投影，`items` 为 Peri 原始行。兼容历史上一项占多行的数据时，在存储内按 item 分组，以项的最大 seq 决定页界；同一页不会只返回该 item 的半段。官方 `after` 用 item ID，原始序号另有游标；读取中新增的帧可改变尚在增长的 item 边界。扫描或请求预算耗尽会显式返回 `422 items_scan_limit`，存储失败也不返回部分成功页。[事件写入](../../peri-swarm/src/actor/reader.rs) · [分页测试](../../peri-swarm/tests/it/items_official_pagination_test.rs) · [官方 SDK 事件验证](../verification/peri-swarm-official-text-delta-2026-11-26.md)

客户端断线不会停止执行。读历史不会重放旧命令；宿主中断后何时能继续执行、何时应报告结果未知，见 [Swarm 恢复边界](60-swarm-host.md)。

[返回 60 Swarm 托管宿主](60-swarm-host.md) · [设计目录](README.md)

## SDK 的历史范围与终态

1. create 可接受单条文本 message 的 `events`，与 `input` 互斥。明确指定 `expires_after`（含 null）会被拒绝。Mini 无到期删除能力。
2. 取消请求只表明控制操作被受理。排队中取消、执行中取消与回放使用同一官方终态 `agent.session.turn.cancelled`，Peri 原生帧保持原契约。
3. `HistoryQuery` 将目标和窗口一起交给拥有会话的执行者。根 turn 先验证归属、定位起始项并核对边界，随后按公开 item ID 翻页。其他会话的 ID 无权扩大范围。页内附 `first_id`、`last_id`，空页均为 null。
4. 子线程查询只读取当前会话树内目标 thread 自己的用户与助手消息。排除继承记录、系统内容、压缩记录、隐藏消息、工具内部内容和推理。每批 100 行，最多 20 批和 8 MiB。读取前后核对元数据，超限或证据不足时明确报错。
5. 当前子 turn 采用子线程生命周期。更早的 turn 需要有最终回答才能确认完成。没有分轮用量时返回 null。只读投影不唤起第二套执行循环。

[协议清单与缺口](../verification/swarm-agents-api.md) · [集成调用](../reference/swarm-agent-integration.md)

## 历史与记忆目录

[历史库与记忆库](72-swarm-agent-stores.md)规定了两个命名空间、成员身份、笔记版本与删除边界。历史库登记会话，消息仍由原会话保存。笔记属于独立记忆库。
