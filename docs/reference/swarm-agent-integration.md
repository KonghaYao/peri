# Peri Swarm 外部 Agent 接入指南

> 面向使用者：把外部 Agent 客户端接到 Peri Swarm 网关。
> 本文是操作参考，**不构成仓库设计或工程规则**；发生冲突时以代码、`docs/standards/` 与
> `docs/design/` 为准。权威设计按主题分流：[Swarm 托管宿主](../design/60-swarm-host.md)
> （归属与故障）、[托管会话与事件](../design/61-swarm-managed-api.md)（会话、SSE、用量）、
> [环境、MCP 与 Vault](../design/63-swarm-environments.md)（工具声明与沙箱）、
> [注册表与自动化](../design/62-swarm-registry.md)、[模型网关](../design/66-swarm-llm-gateway.md)。
> 部署步骤见 [Cluster 部署手册](../../deploy/README.md) 与
> [Mini 部署手册](../../deploy/peri-swarm-mini/README.md)；源码定位见
> [peri-swarm 代码索引](../code-index/peri-swarm.md)。

本文只描述**已经实现的接口形状**，不预设尚未交付的能力；文末集中列出限制与未验证项。
字段名以 Rust 类型序列化后的 wire 名为准（大量响应是 camelCase，用量对象是 snake_case）。

## 1. 连接准备

### 1.1 地址与端口

| 形态 | 默认地址 | 依据 |
| --- | --- | --- |
| 进程入口（`peri-swarm` / `peri-swarm --mini`） | `127.0.0.1:8080` | `PERI_SWARM_BIND` 缺省值，`peri-swarm/src/bootstrap.rs:123` |
| 嵌入方直接构造 `SwarmConfig::from_env()` | `127.0.0.1:8787` | `peri-swarm/src/config.rs:45`，仅库/测试入口 |
| Compose 集群 | nginx 发布的 `${PERI_SWARM_PORT:-8080}` | `deploy/README.md`「端口」 |

客户端只需要 **base URL**（例如 `http://127.0.0.1:8080`）和部署级 API Key。改端口时同时改
`PERI_SWARM_BIND` 与客户端 base URL，不要只改一处。

### 1.2 鉴权与健康检查

- 所有数据请求带 `Authorization: Bearer <PERI_SWARM_API_KEY>`。scheme 大小写不敏感，
  比较是常量时间（`peri-swarm/src/http/auth.rs:113`、`peri-swarm/src/config.rs:97`）。
  失败返回 `401 unauthorized` 并附 `WWW-Authenticate: Bearer`。
- `GET /healthz` 是唯一免鉴权路由，返回 `{"status":"ok"}`（`peri-swarm/src/http/handlers.rs:21`）。
  它位于门禁之外，因此响应不带契约头。
- 没有 `X-Api-Key`、query token 或其他鉴权拼写；没有内置用户体系，部署级 Bearer 即全部权限。

### 1.3 两个门禁头（方向相反）

| 头 | 方向 | 语义 |
| --- | --- | --- |
| `x-peri-swarm-expect: 1` | **请求**（可选） | 客户端声明期望的契约版本。缺省放行；出现但不等于 `1` 时返回 `409 unsupported_contract`，`details` 为 `{received, supported}`（`peri-swarm/src/http/auth.rs:81`、`peri-swarm/src/domain/error.rs:252`） |
| `x-peri-swarm-contract: 1` | **响应** | 网关在通过门禁的响应上固定注入，供客户端核对版本（`peri-swarm/src/http/auth.rs:72`） |

不要把两者写反：`x-peri-swarm-contract` 不是请求头，网关也不读取它。

### 1.4 Vault 的 Beta 头

- `/v1/vaults*` 必须带唯一一个 `OpenAI-Beta: agents=v1`；缺失、重复或值不符返回
  `400 unsupported_beta`（`peri-swarm/src/http/auth.rs:126`）。
- 带 `vault_ids` 或 Vault 网络限制的会话创建走同一 Beta 门禁，并复用 Vault 错误信封
  （`peri-swarm/src/http/handlers.rs:117`）。
- 普通路由该头**可选**；但一旦出现且值不是 `agents=v1`，同样返回 `400 unsupported_beta`
  （`peri-swarm/src/http/auth.rs:135`）。普通路由不带该头时不做任何隐含升级。

### 1.5 请求体与字段上限

| 范围 | 上限 | 依据 |
| --- | --- | --- |
| 普通数据路由请求体 | 8 MiB | `peri-swarm/src/http/mod.rs:48` |
| Vault 路由请求体 | 256 KiB（请求目标另限 16 KiB） | `peri-swarm/src/http/vaults.rs:23` |
| 单段 `text` / 附件文本 | 1 MiB | `peri-swarm/src/http/mod.rs` `MAX_TEXT_BYTES` |
| `instructions` | 64 KiB | `peri-swarm/src/http/mod.rs` `MAX_INSTRUCTIONS_BYTES` |
| `model` | 256 字节 | `peri-swarm/src/http/mod.rs` `MAX_MODEL_BYTES` |

超限映射为 `413 request_too_large`（Vault 请求目标过长时为 `414 query_too_large`）。

### 1.6 错误信封

普通路由：

```json
{ "error": { "code": "turn_in_progress", "message": "…", "details": {} } }
```

Vault 路由在 `error` 内额外投影 `type`（`authentication_error` / `invalid_request_error` /
`api_error`）与 `param`（`peri-swarm/src/http/error.rs:57`）。

**没有 `status` 字段**：HTTP 状态码由错误类型决定（`peri-swarm/src/http/error.rs:22`）。
不要把 `code` 当 HTTP 状态使用，也不要期望 `error.status`。

## 2. 路由表

以 `peri-swarm/src/http/mod.rs:220` 的路由构造为准。三类路径必须区分：官方已实现、Peri 扩展、
官方存在但本网关**未映射**（返回 `404 unsupported_contract`，`details.resource` 指明资源）。

### 2.1 会话与事件（官方）

| 方法 | 路径 | 语义 |
| --- | --- | --- |
| `POST` | `/v1/agents/sessions` | `sessions.create`：首次创建 `201`，同 `logicalId` 复用 `200`；`stream=true` 返回 SSE |
| `GET` | `/v1/agents/sessions` | `sessions.list`：`after` 为上一页末项 `logicalId`，`agent_id` 按会话快照过滤，`metadata[key]=value` 精确匹配 |
| `GET` | `/v1/agents/sessions/{logical_id}` | `sessions.retrieve`；hosted 会话尽力观察沙箱状态，并返回聚合 `usage` |
| `POST` | `/v1/agents/sessions/{logical_id}` | `sessions.update`（官方 SDK 用 POST）；`PATCH` 及其它未注册方法返回 `405` |
| `DELETE` | `/v1/agents/sessions/{logical_id}` | `sessions.delete` → `{id, object:"agent.session.deleted", deleted:true}` |
| `GET` | `/v1/agents/sessions/{logical_id}/events` | SSE 事件流（无游标为实时 Tail） |
| `POST` | `/v1/agents/sessions/{logical_id}/events` | 单条输入 / 取消 / MCP 审批答复，返回 `202` 回执 |
| `GET` | `/v1/agents/sessions/{logical_id}/items` | item 页；`data` 是官方投影，`items` 是原始行 |
| `GET` | `/v1/agents/sessions/{logical_id}/turns` | `turns.list`，每项带 `usage` |
| `GET` | `/v1/agents/sessions/{logical_id}/turns/{turn_id}` | `turns.retrieve`，带 `usage` |
| `GET` | `/v1/agents/sessions/{logical_id}/subagents` | 从 Peri 会话树派生的子线程 |
| `GET` | `/v1/agents/sessions/{logical_id}/subagents/{subagent_id}` | 单个子线程 |

### 2.2 未映射的官方资源（`404 unsupported_contract`）

| 路径 | `details.resource` 示例 |
| --- | --- |
| `…/turns/{turn_id}/items` | `sessions.turns.items` |
| `…/traces` | `sessions.traces` |
| `…/artifacts`、`…/artifacts/{id}`、`…/artifacts/{id}/content` | `sessions.artifacts` / `sessions.artifacts.content` |
| `…/subagents/{id}/items` | `sessions.subagents.items` |
| `…/subagents/{id}/turns`、`…/subagents/{id}/turns/{turn_id}`、`…/subagents/{id}/turns/{turn_id}/items` | `sessions.subagents.turns` / `sessions.subagents.turns.items` |

这些路径是**明确的 404**，不是权限错误，也不代表「稍后可用」；不要用重试掩盖
（`peri-swarm/src/http/handlers.rs:370`、`peri-swarm/src/domain/error.rs:268`）。

### 2.3 Peri 扩展

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/v1/agents/metrics` | 跨会话 turn 用量窗口，`start_time`/`end_time` 为 Unix 微秒 |
| `DELETE` | `/v1/agents/environments/{id}` | 仅停止无引用环境并移除绑定，保留工作区数据 |

### 2.4 保存的 Agent、环境、模板与自动化

| 方法 | 路径 |
| --- | --- |
| `POST` \| `GET` | `/v1/agents` |
| `GET` \| `POST` \| `DELETE` | `/v1/agents/{agent_id}` |
| `POST` \| `GET` | `/v1/agents/environments` |
| `GET` \| `DELETE` | `/v1/agents/environments/{environment_id}` |
| `POST` \| `GET` | `/v1/agents/environments/{environment_id}/files`（只支持 inline create/list） |
| `POST` \| `GET` | `/v1/agents/environments/templates` |
| `GET` \| `POST` \| `DELETE` | `/v1/agents/environments/templates/{environment_template_id}` |
| `POST` \| `GET` | `/v1/agents/automations` |
| `GET` \| `POST` \| `DELETE` | `/v1/agents/automations/{automation_id}` |
| `POST` | `/v1/agents/automations/{automation_id}/pause` · `/resume` |
| `POST` \| `GET` | `/v1/agents/automations/{automation_id}/invocations` |
| `GET` | `/v1/agents/automations/{automation_id}/invocations/{invocation_id}` |

`/v1/agents/metrics`、`/v1/agents/sessions`、`/v1/agents/environments…` 是静态段，不会被当作
`{agent_id}`。保存 Agent、模板、自动化与 Vault 路由对未注册方法返回固定 JSON 信封
（`code: method_not_allowed`）；sessions / environments 路由的未注册方法由 axum 返回 `405`，
没有 JSON 信封（`peri-swarm/src/http/mod.rs` 中只有注册表子树设置 fallback）。

### 2.5 Vault 与可选直通

| 方法 | 路径 | 条件 |
| --- | --- | --- |
| `GET` \| `POST` | `/v1/vaults` | 部署开启 Vault 且通过 Beta 门禁 |
| `GET` \| `POST` \| `DELETE` | `/v1/vaults/{vault_id}` | 同上 |
| `GET` \| `POST` | `/v1/vaults/{vault_id}/credentials` | 同上 |
| `GET` \| `POST` \| `DELETE` | `/v1/vaults/{vault_id}/credentials/{credential_id}` | 同上 |
| `POST` | `/v1/chat/completions` | opt-in `PERI_SWARM_OPENAI_PASSTHROUGH`；未开启 `404 passthrough_disabled` |
| `GET` | `/v1/models` | 同上 |

Vault 未启用时全部 Vault 路由 `503 vaults_disabled`；注册表未接线时为 `503 registry_unavailable`。

### 2.6 分页

会话、turn、子线程、items、保存 Agent 与注册表资源都用 **`after` = 上一页最后一项的 id**
（排他）翻页。响应同时给出 `hasMore` 与 `has_more`（同值）；`nextCursor` 在还有下一页时给出，
否则为 `null`（字段仍在）。items 的 `nextCursor` 是页尾条目的最大 `seq`，`after` 也接受十进制
`seq` 或 `itim_` item id。

environments 是官方 `CursorPage` 形状：`{object:"list", data, first_id, last_id, has_more}`，
**没有** `nextCursor`/`hasMore`；下一页仍用 `after=<last_id>`。环境文件列表用
`{data, has_more, next}`，`next` 是下一次请求的 `page`（末页 `null`）。

| 资源 | 默认 `limit` | 上限 | 依据 |
| --- | --- | --- | --- |
| sessions / turns / subagents | 20 | 500 | `peri-swarm/src/domain/session.rs:78`、`official.rs:285`、`subagent.rs:28` |
| items | 200 | 500 | `peri-swarm/src/domain/item.rs:184` |
| saved agents | 20 | 20 | `peri-swarm/src/domain/page.rs:23` |
| environments / templates / automations / invocations | 20 | 100 | `peri-swarm/src/domain/environment.rs:39`、`page.rs:25` |
| metrics sessions | 50 | 500 | `peri-swarm/src/domain/usage.rs:423` |

`limit=0`、超限或重复 query 参数返回 `400 invalid_query`（`peri-swarm/src/http/request/pages.rs:87`、
`peri-swarm/src/http/agent_request.rs:486`）。

## 3. 创建会话

### 3.1 三层身份

```
agent（root 或 agent_<uuidv7>）
  └── session：公开 logicalId  ↔  持久 rootSessionId
        └── turn：官方 Turn，用量与终态挂在 turn 上
```

- 客户端只持有 `logicalId`（或 create 响应里的 `id`）。持久 `rootSessionId` 是内部身份，
  重启与恢复都按它核对。
- 同 `logicalId` 再次 `POST /v1/agents/sessions` 是 **attach**：返回 `200` 与已有会话；
  首次创建返回 `201`，并带 `created:true`（`peri-swarm/src/http/handlers.rs:237`）。
- 省略 `logicalId` 时可用 `Idempotency-Key` 派生稳定身份（`agent-` + sha256 前 16 字节），
  两者都省略则生成一次性 `agent-<uuidv7>`（`peri-swarm/src/http/request.rs:194`、
  `peri-swarm/src/domain/identity.rs:40`）。

### 3.2 最小创建

```bash
BASE="http://127.0.0.1:8080"
curl -fsS -X POST "$BASE/v1/agents/sessions" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "logicalId": "agent-demo-01",
    "agent": { "model": "sonnet" },
    "environment": { "type": "none" }
  }'
```

- `agent.model` 只写 profile 别名（如 `sonnet`），不要写上游模型名；省略时用部署的
  `active_alias`。
- `environment.type=none` 使用网关宿主工作区；`openai_hosted` 需要部署配置沙箱服务，
  否则创建显式失败（见 [环境与 MCP](../design/63-swarm-environments.md)）。
- 可选 `input` 提交首轮输入；首轮同样受「同一时刻一个 turn」约束。

### 3.3 用 `stream=true` 直接读首轮流

`stream=true` 时先建立订阅再调度首轮，响应是 `text/event-stream`：

```bash
curl -N -X POST "$BASE/v1/agents/sessions?stream=true" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "logicalId": "agent-demo-02",
    "environment": { "type": "none" },
    "input": [{ "role": "user", "content": [{ "type": "input_text", "text": "只回复 pong" }] }]
  }'
```

帧顺序（`peri-swarm/src/http/sse.rs:36`）：真实创建先发官方 `agent.session.created`，再发网关
`session` 帧，然后是该 turn 的实时帧；attach（`created=false`）只发 `session` 帧，不伪造
「刚创建」。响应头返回时首轮可能已经开始，读取晚于首轮属于正常情形。

## 4. 读取流式事件

### 4.1 响应头与帧

```bash
# 实时 Tail：不读历史，只收订阅之后的帧
curl -N "$BASE/v1/agents/sessions/agent-demo-01/events" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY"

# 回放 + 实时：从 0 开始补齐
curl -N "$BASE/v1/agents/sessions/agent-demo-01/events?afterSeq=0" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY"
```

响应头固定为 `Content-Type: text/event-stream`、`Cache-Control: no-cache`、
`x-accel-buffering: no`（`peri-swarm/src/http/sse.rs:68`）。

| 事件名 | 是否持久化 | SSE `id` | 说明 |
| --- | --- | --- | --- |
| `item`（持久化行） | 是 | **等于 `seq`** | 用户输入、工具、审批、完成后的 assistant 行 |
| `item`（实时 delta） | 否 | 无 | 正文/思考的逐 chunk 增量；不推进游标 |
| `turn` | 否 | 无 | 网关 turn 快照：`started` → `completed` / `failed` |
| `gap` | 否 | 无 | `{"fromSeq","toSeq"}`；发出后流结束 |
| `heartbeat` | 否 | 无 | `{"lastItemSeq": <MAX(seq)>}` |
| `agent.session.*` | 否 | 无 | 官方帧（16 种，见 §10） |

**只有携带 `id` 的持久化 `item` 才推进持久游标**。不要把实时 delta、`turn`、官方事件或
`gap` 的到达当作续读位置（`peri-swarm/src/http/sse.rs:76`）。

### 4.2 游标规则

- 三个来源：`?afterSeq=`、`?after=`、`Last-Event-ID`。任意一个出现即进入回放模式，
  包括 `0`（从头回放）。
- 三者同时给出必须相等，否则 `400 conflicting_cursor`
  （`peri-swarm/src/domain/cursor.rs:58`、`peri-swarm/src/domain/error.rs:402`）。
- 全都不给 = Tail：不读历史，只收订阅之后的实时帧。
- `after` 等于或超过末尾时只有心跳，流不会自行关闭；用客户端超时或 `items.list` 收尾。

### 4.3 心跳与 `gap`

心跳默认 15 s（`PERI_SWARM_SSE_HEARTBEAT_MS`，范围 1..=600000），载荷的 `lastItemSeq`
是会话当前 `MAX(seq)`，不是本流已投递的位置（`peri-swarm/src/http/sse.rs:127`）。

订阅落后于广播容量时，网关发一帧 `gap{fromSeq,toSeq}` 后**结束流**。`gap` 的范围是持久化行
的上界，不精确对应丢失行数（未持久化的 delta 不占 `seq`）。客户端应使用已处理的最后一个
持久 item `seq` 重连补齐；`turn` 终态可能落在缺口内，静默续读会让官方 SDK 永远等待。

## 5. 追问、取消与审批

### 5.1 准入与 202 回执

同一会话同一时刻只准入一个普通 turn；冲突返回 `409 turn_in_progress`。已持久化但尚未启动的
turn 也占位（[托管会话与事件](../design/61-swarm-managed-api.md)）。

```bash
INPUT_ID="$(uuidgen | tr 'A-Z' 'a-z')"
curl -sS -o /tmp/ack.json -w '%{http_code}\n' \
  -X POST "$BASE/v1/agents/sessions/agent-demo-01/events" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY" \
  -H "Content-Type: application/json" \
  -H "Idempotency-Key: $INPUT_ID" \
  -d '{
    "events": [{
      "type": "agent.session.input.message",
      "input": [{ "role": "user", "content": [{ "type": "input_text", "text": "继续" }] }]
    }]
  }'
```

`202` 回执（`peri-swarm/src/domain/input.rs:165`）：

```json
{ "inputId": "…", "accepted": true, "disposition": "inserted", "mode": "turn", "lastItemSeq": 3 }
```

- `disposition` 的 wire 值只有 `inserted`（新受理）与 `existing`（同键同内容重放）；
  同键异内容在写回执之前就以 `409 input_conflict` 失败。
- 回执只证明输入、用户 item 与 turn 预留已持久化；模型输出与终态从 SSE 或 `turns` 读取。
- 要观察本轮，**先开流再 POST**；`lastItemSeq` 已包含用户输入，不能用它开流补看本轮。
- 重试必须复用同一 `inputId` 或同一 `Idempotency-Key` 字节串。无键的官方消息由客户端生成
  `inputId`；服务端不代生成事件键。

### 5.2 取消

```bash
curl -sS -X POST "$BASE/v1/agents/sessions/agent-demo-01/events" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY" \
  -H "Content-Type: application/json" \
  -H "Idempotency-Key: $(uuidgen | tr 'A-Z' 'a-z')" \
  -d '{ "events": [{ "type": "agent.session.input.cancel" }] }'
```

取消只向已取得 slot 的 turn 投递；空闲时是 no-op。`202` 不证明执行已停止，也不保证工具调用
已中断——以 `turn` 终态与后续 `turns.retrieve` 为准。

### 5.3 审批答复

只有客户端**声明过的 MCP 绑定**才可能产生审批。待办出现在 `sessions.retrieve` 的
`required_actions`（`type: "mcp_approval_request"`），会话状态投影为 `requires_action`。
答复走**同一个** `POST .../events`，不新建 turn：

```bash
curl -sS -X POST "$BASE/v1/agents/sessions/agent-demo-01/events" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "events": [{
      "type": "agent.session.input.mcp_approval_request_result",
      "request_id": "appr_…",
      "response": { "type": "mcp_tool_call", "decision": "approve" }
    }]
  }'
```

`decision` 只接受 `approve` / `deny` / `cancel`。必须给出当前 pending 的 `request_id`；
旧 turn 的审批不能重定向到新 turn。过期、turn 结束或宿主丢失后待办会结算
（`expired` / `turn_ended` / `actor_lost`），不再可答复。结算写库失败返回
`503 required_action_settlement_failed` 并保留待办，可原样重试。

## 6. 查询 turn 与用量

**没有 `/usage` 路由**。用量只在三处：`turns.list` / `turns.retrieve` 的每个 turn、`sessions.retrieve`
的会话聚合、`GET /v1/agents/metrics` 的跨会话窗口。

```bash
curl -sS "$BASE/v1/agents/sessions/agent-demo-01/turns?limit=20" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY"
curl -sS "$BASE/v1/agents/sessions/agent-demo-01/turns/$TURN_ID" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY"
```

### 6.1 `turn.usage` 字段（snake_case）

`input_tokens`、`output_tokens`、`cache_read_tokens`、`cache_creation_tokens`、`total_tokens`、
`context_used`、`context_size`、`model`、`request_id`、`request_ids`、`request_ids_omitted`、
`calls`、`model_calls`、`coverage`
（`peri-swarm/src/domain/usage.rs:1`）。

### 6.2 计数规则

- `input_tokens = inputTokens - cacheReadTokens - cacheCreationTokens`（饱和减，缓存桶不重复
  计入）；`total_tokens` 是四项之和（`peri-swarm/src/domain/usage.rs:96`）。
- 宿主没有上报 `_meta` 时只写 `context_used` / `context_size`，不写 token 计数。
- `calls` = **携带 token 计数的调用数**（历史语义）。
- `model_calls` = **全部已观察调用**：token 样本、`tokensReported=false` 收据、失败调用与
  转发进本 turn 的子 Agent 调用都计入。恒有 `calls ≤ model_calls`；两者只在有事实时出现。
- `coverage` 由计数派生，不是独立列：`complete`（全部调用都上报 token）/ `partial` /
  `none`（有调用但无人上报 token）/ `unknown`（聚合含无 `model_calls` 的旧行）。写入时由
  `to_json` 注入 `usage_json`；聚合解码时按计数重算，不信任外部写入的 `coverage`。
- **未知不等于免费**：只有调用收据的 turn 仍然有 `usage` 对象（`model_calls ≥ 1`、
  `coverage:"none"`），并且 `total_tokens` 缺省而不是 `0`。
- `request_ids` 按观察顺序保留最近 32 个（允许重复）；更早的以 `request_ids_omitted` 计数。
  `request_id` 是最近一次。root 与子 Agent 的 id 混在一起。
- 辅助调用（标题生成、下一步预测、compact）不在 turn 计量范围；子 Agent 的 token 与调用
  并入父 turn。两者都**未按来源拆分**，不要用 `request_ids` 反推成本。

### 6.3 会话聚合与指标

- `sessions.retrieve` 的 `usage` 是 turn 聚合；扫描上限 10000 个 turn，超出时带
  `truncated:true`（`peri-swarm/src/service/usage.rs:20`）。
- `sessions.list` 固定返回 `usage:null`，避免逐会话扫描。
- 聚合含旧行时 `coverage:"unknown"` 且 `model_calls` 只是下限；`turns_without_model_calls`
  记录这些行数。
- `GET /v1/agents/metrics` 的窗口默认 24 小时、最长 31 天；扫描上限 50000 个 turn，超出时
  `truncated:true`，只覆盖最新行。

### 6.4 能力协商

Swarm 在 ACP `initialize` 中请求 `peri.tokenStats` 与 `peri.usageCoverage`（以及其余
`all_enabled()` 能力，仅关闭活动/提醒流；`peri-swarm/src/actor/runtime.rs:532`、
`peri-acp-types/src/peri_caps.rs:14`）。

- 有 token 的观测帧在 `_meta` 带数值与 `tokensReported=true`。
- 两个能力**同时**协商时，provider 未返回 usage 的调用才发 `tokensReported=false` 收据；
  只开 `peri.usageCoverage` 不改变 wire。
- 收据的 `used=0` / `size` 是 ACP 必填占位：`tokensReported=false` 时消费端必须忽略，
  不得当成 0 用量（`peri-acp/src/event/mapper.rs:270`）。

## 7. MCP 工具声明

工具声明写在 create 的顶层 `tools` 或 `agent.tools`（两处同时给出必须相同）。只支持
HTTP MCP server，`stdio` 与未知 transport 返回 `422 unsupported_tool`。

```json
{
  "type": "mcp",
  "server_label": "search",
  "transport": {
    "type": "http",
    "server_url": "https://mcp.example.com/mcp",
    "headers": { "X-Tenant": "acme" },
    "authorization": "sk-…"
  },
  "require_approval": "never",
  "allowed_tools": ["search", "fetch"],
  "defer_loading": false
}
```

### 7.1 `transport`

- `{type:"http", server_url, headers?, authorization?}` 是官方形状
  （`peri-swarm/src/http/request/mcp.rs:281`）。
- `authorization` 没有认证 scheme 前缀时补 `Bearer `；`Bearer …` / `Basic …` 原样保留。
  已显式提供 `Authorization` 头时不重复写入。
- 平铺 `server_url` / `headers` 是 **deprecated alias**；与 `transport` 同时给出且 URL 不一致
  返回 `400 invalid_input`。
- headers 支持对象与 `[{name,value}]` 数组，按 name 稳定排序后存储。

### 7.2 `require_approval`

- 取值：字符串 `"never"` / `"always"`，或对象 `{always, never, default}`
  （`peri-swarm/src/domain/approval.rs:220`）。
- 对象中未命中且无 `default` 的工具按 **always** 处理（fail-closed）；无法解释的形状同样按
  `always`，不会降级为「无需审批」（`approval.rs:257`）。
- 只有声明的 MCP 绑定会产生 `requires_action`。纯官方 SDK 入参无法声明审批，因此不会触发
  这一状态（见 §10）。
- `deny` / `cancel` 只结算当前工具调用，不结束 turn。

### 7.3 `defer_loading`（Peri 扩展）

server 级布尔：`false` → 该 server 全部工具 direct；缺省或 `true` → deferred；`null` 或非布尔
→ `400 invalid_input`（`peri-swarm/src/http/request/mcp.rs:194`）。direct 工具仍使用
`mcp__{label}__{tool}` 名称，不会改名为裸工具名。

`defer_loading:false` 依赖 server 已连接：池在后台完成 `initialize` / `tools/list`，连接完成前
的首轮 Reason 可能看不到这些工具，下一轮自动出现。

### 7.4 `allowed_tools`（收窄，不是授权）

形状与解析的唯一权威是 `peri-acp-types/src/mcp_tool_policy.rs:66`；HTTP 校验、ACP `_meta`
消费与桥接准入都调用同一解析器。

| 取值 | 结果 |
| --- | --- |
| `null` / 缺省 | 不收窄 |
| 字符串数组 | 只准入列出的原始 wire 工具名 |
| `[]` | **deny-all**：仍连接、仍 `tools/list`，但无工具可执行 |
| `{}` / `{read_only:false}` / `{tool_names:null}` | 接受，等价于不收窄 |
| `{tool_names:[...]}` | 按 `tool_names` 收窄；`[]` 同 deny-all |
| `{read_only:true}` | `422 unsupported_contract`，`details.reason="read_only_unavailable"`，`details.param` 精确到声明路径（例如 `tools[0].allowed_tools.read_only`） |
| 未知键、非字符串元素、空串、超长 / 超数量 | `400 invalid_input`，`details.field` 精确到元素 |

- 匹配按 `(server_label, 原始 wire 工具名)` **字节相等**：区分大小写，不折叠、不反推
  `mcp__…` 有效名。
- 它是**收窄**：不产生授权、不替代审批，也不能重新打开被部署关闭的能力。
- 重复 `server_label` 在 HTTP 层 `400`（策略身份必须唯一）。
- 旧持久行里无法解释的形状在转发时降级为 `[]` 并打 `mcp.tool_policy` 警告，**不改写行**；
  同一会话 attach/恢复保持幂等（`peri-swarm/src/actor/runtime.rs:226`）。
- 模型可见名恒为 `mcp__{label}__{tool}`。内部 workspace MCP 固定名 `workspace`，不携带
  `allowed_tools` / `require_approval`（`peri-swarm/src/actor/runtime.rs:309`）。
- 更新 `agent.tools` 会重启 host，下一次交互按新声明重建策略，不会在 turn 之间放宽。

## 8. 错误与重试

| `code` | HTTP | 何时出现 | 正确处理 |
| --- | --- | --- | --- |
| `unauthorized` | 401 | Bearer 缺失/不匹配 | 修正密钥；不要重试 |
| `unsupported_contract` | 409 | `x-peri-swarm-expect` 不匹配 | 对齐契约版本 |
| `unsupported_beta` | 400 | `OpenAI-Beta` 缺失/重复/值错（Vault 或显式出现） | 发唯一一个 `agents=v1` |
| `unknown_agent` | 404 | 会话或保存的 Agent 不存在 | 不要重试；重新创建 |
| `turn_in_progress` | 409 | 已有 turn 占位 | 等终态或取消；不要并发重发 |
| `input_conflict` | 409 | 同 `inputId`/键、不同内容 | 复用原内容或换新键 |
| `conflicting_cursor` | 400 | `afterSeq` / `after` / `Last-Event-ID` 不等 | 统一游标 |
| `items_scan_limit` | 422 | items 扫描预算耗尽 | 缩小 `limit` 或换 `after` |
| `unsupported_tool` | 422 | 非 MCP 工具或非 `http` transport | 改为 HTTP MCP |
| `invalid_input` / `invalid_query` / `unknown_field` | 400 | 字段形状或未知键 | 按 `details.field` 修正 |
| `request_too_large` | 413 | 超过 8 MiB / 256 KiB | 拆分请求 |
| `passthrough_disabled` | 404 | 直通未开启 | 不要重试；改用 Agents 路由 |
| `registry_unavailable` | 503 | 注册表未接线 | 等待部署修复 |
| `required_action_settlement_failed` | 503 | 审批结算写库失败 | 原键重试 |
| `sandbox_bridge_unavailable` | 503 | 沙箱服务缺失/不可达 | 先核环境状态再重试 |

重试要点：

- `202` 只是受理。重试用**同一** `inputId` 或 `Idempotency-Key`；同内容返回原回执，不会重复执行。
- 创建幂等键稳定的是 `logicalId`；对已空闲会话再次提交带初始输入的 create 可能发起新 turn。
  追问去重要用 events 的输入键。
- SSE 断流或 `gap` 后，用最后一个**持久 item** 的 `seq` 重连，不要按 delta 数量推算。
- 取消、删除、审批都是「先受理、后生效」的语义；以随后的读接口为准。

## 9. Mini 与 Cluster 的部署差异

| 项 | Mini | Cluster |
| --- | --- | --- |
| 启动 | `peri-swarm --mini` | `docker compose up -d --build` |
| 会话执行 | 本机 `AcpSwarmService`，无 Rivet | 网关 + Rivet actor |
| 状态库 | pgx 本地 PostgreSQL 18 | Compose `postgres`（会话库 + 状态库分离） |
| 入口 | 网关自身 `127.0.0.1:8080` | nginx，默认 `${PERI_SWARM_PORT:-8080}` |
| 沙箱 | `127.0.0.1:8081` | Compose 内网 `peri-sandbox:8081`，由 nginx 后的网关访问 |
| 遥测 | 无内置收集端 | OpenObserve（OTLP/HTTP） |
| 入口文档 | [peri-swarm-mini](../../deploy/peri-swarm-mini/README.md) | [deploy/README.md](../../deploy/README.md) |

Cluster 的 Rivet engine 是 3.x、filesystem 存储、单节点，外部 engine 通过
`PERI_SWARM_RIVET_ENDPOINT` 接入且 `PERI_SWARM_RIVET_ENGINE_SPAWN=never`。状态库 schema 当前为
`SWARM_STATE_SCHEMA_VERSION=4`（`peri-swarm/src/store/postgres/schema.rs:25`）；同一 PostgreSQL
实例可承载两库，但 DSN 必须指向**不同数据库**。

**Cluster 尚未验证的项目（不得读作已验收）**：

- 真实 Compose 网络下的跨容器可达性与故障切换；
- 多副本并发下的在途执行接管与跨机调度；
- 多租户隔离；
- Linux SRT 在完整集群链路上的行为；
- 真实第三方 MCP server（公网、鉴权、长连接）；
- 外部 Rivet engine 的活体验收（镜像 tag 需 pin，兼容性待实测）。

Mini 的边界见其 README：SRT 依赖宿主工具，Vault 仅在本机/契约测试范围内。

## 10. 限制与未验证项

**没有实现、不要依赖**：

- **CORS**：网关没有 CORS 层，浏览器跨域直连不可用；请走服务端代理。
- **TLS**：网关自身不终止 TLS，由外部 nginx/网关承担。
- **速率限制、配额、多租户隔离**：未实现；部署级 Bearer 即全部权限。
- **版本端点**：没有 `/version`；版本只有响应头 `x-peri-swarm-contract`。
- **`/usage` 路由**：不存在；用量按 §6 读取。
- **`traces` / `artifacts` / `turns/{id}/items`**：未映射（§2.2）。
- **17 种官方事件**：官方 `AgentSessionEvent` 共 33 种，本网关发 16 种；缺环境生命周期
  8 种、工具输出增量、subagent 3 种、`turn.cancelled` 与 reasoning 4 种。取消在实时流折叠为
  `turn.completed(status="cancelled")`，回放固定为 `completed`。
- **`turn.cancelled`**：不存在该官方事件。
- **stdio MCP**：`422 unsupported_tool`；只支持 HTTP transport。
- **纯官方 SDK 触发审批**：`require_approval` 是 Peri 扩展，官方入参无法声明，因此
  `requires_action` 不会被纯官方调用触发。
- **真实 provider 全链路**：仓库内验收使用确定性 stub；真实模型需要部署注入
  provider/profile。
- **真实 PostgreSQL / Rivet 活体**：两库、Rivet 路由与重连的证据来自受限测试与本地
  Compose 记录，不等于生产验收。

**已知行为边界**：

- 同一会话只准入一个普通 turn；并发追问得到 `409 turn_in_progress`。
- 实时 delta 不落库，回放只有 turn 终止时的合并行；实时与回放的 delta `event_id` 不保证一致。
- turn 执行中崩溃会丢失尚未写入的 assistant/thought 文本，恢复从最后一行继续。
- 合并 payload 超过 1 MiB 时存截断标记，回放与 `items.list` 看不到全文。
- hosted 会话 `retrieve` 观察沙箱服务单次上限 1500 ms；`sessions.list` 不探测沙箱。
- `environment.files` 只支持 inline create/list，没有下载、删除或 Files API。
- `sessions.list` 的 `usage` 恒为 `null`；会话聚合只在 `retrieve`。

## 实现定位

- 路由、门禁、SSE 与错误信封：[`peri-swarm/src/http/mod.rs`](../../peri-swarm/src/http/mod.rs)、
  [`peri-swarm/src/http/auth.rs`](../../peri-swarm/src/http/auth.rs)、
  [`peri-swarm/src/http/sse.rs`](../../peri-swarm/src/http/sse.rs)。
- 请求解析与 MCP 声明：[`peri-swarm/src/http/request.rs`](../../peri-swarm/src/http/request.rs)、
  [`peri-swarm/src/http/request/mcp.rs`](../../peri-swarm/src/http/request/mcp.rs)。
- 会话/turn/用量领域类型：[`peri-swarm/src/domain/session.rs`](../../peri-swarm/src/domain/session.rs)、
  [`peri-swarm/src/domain/official.rs`](../../peri-swarm/src/domain/official.rs)、
  [`peri-swarm/src/domain/usage.rs`](../../peri-swarm/src/domain/usage.rs)。
- 逐文件入口与测试套件：**[peri-swarm 代码索引](../code-index/peri-swarm.md)**。
