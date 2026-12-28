# Peri Swarm 外部 Agent 接入指南

> 面向使用者：把外部 Agent 客户端接到 Peri Swarm 网关。
> 本文是操作参考，**不构成仓库设计或工程规则**；发生冲突时以代码、`docs/standards/` 与
> `docs/design/` 为准。权威设计按主题分流：[Swarm 托管宿主](../design/60-swarm-host.md)
> （归属与故障）、[托管会话与事件](../design/61-swarm-managed-api.md)（会话、SSE、用量）、
> [环境、MCP 与 Vault](../design/63-swarm-environments.md)（工具声明与沙箱）、
> [注册表与自动化](../design/62-swarm-registry.md)、[模型网关](../design/66-swarm-llm-gateway.md)。
> 部署步骤见 [Cluster 部署手册](../../deploy/README.md) 与
> [本机启动](swarm-mini.md)和 [Mini Compose](../../deploy/peri-swarm-mini/README.md)；源码定位见
> [peri-swarm 代码索引](../code-index/peri-swarm.md)。

本文只描述**已经实现的接口形状**，不预设尚未交付的能力；文末集中列出限制与未验证项。
字段名以 Rust 类型序列化后的 wire 名为准（大量响应是 camelCase，用量对象是 snake_case）。

## 1. 连接准备

### 1.1 地址与端口

| 形态 | 默认地址 | 依据 |
| --- | --- | --- |
| 进程入口（`peri-swarm` / `peri-swarm --mini`） | `127.0.0.1:8080` | `PERI_SWARM_BIND` 缺省值，`peri-swarm/src/bootstrap.rs` 的 `DEFAULT_BOOTSTRAP_BIND` |
| 嵌入方直接构造 `SwarmConfig::from_env()` | `127.0.0.1:8787` | `peri-swarm/src/config.rs` 的 `DEFAULT_BIND`，仅库/测试入口 |
| Compose 集群 | nginx 发布的 `${PERI_SWARM_PORT:-8080}` | `deploy/README.md`「端口」 |

客户端只需要 **base URL**（例如 `http://127.0.0.1:8080`）和部署级 API Key。改端口时同时改
`PERI_SWARM_BIND` 与客户端 base URL，不要只改一处。

### 1.2 鉴权与健康检查

- 部署密钥至少 16 个可见 ASCII 字节，不含空格。Mini 客户端可执行本机命令，密钥仅限可信操作者使用。
- 所有数据请求带 `Authorization: Bearer <PERI_SWARM_API_KEY>`。scheme 大小写不敏感，
  比较是常量时间（`peri-swarm/src/http/auth.rs` 的 `authorized`、`peri-swarm/src/config.rs`
  的 `DeploymentApiKey::verify`）。失败返回 `401 unauthorized` 并附 `WWW-Authenticate: Bearer`。
- `GET /healthz` 是唯一免鉴权路由，返回 `{"status":"ok"}`（`peri-swarm/src/http/handlers.rs`
  的 `healthz`）。它位于门禁之外，因此响应不带契约头。
- 没有 `X-Api-Key`、query token 或其他鉴权拼写；没有内置用户体系，部署级 Bearer 即全部权限。

### 1.3 两个门禁头（方向相反）

| 头 | 方向 | 语义 |
| --- | --- | --- |
| `x-peri-swarm-expect: 2` | **请求**（可选） | 客户端声明期望的契约版本。缺省放行；出现但不等于 `2` 时返回 `409 unsupported_contract`。普通路由 `details` 为 `{received, supported}`，其中 `supported` 为 `"2"`（`peri-swarm/src/http/auth.rs` 的 `check_contract`、`peri-swarm/src/domain/error.rs` 的 `SwarmError::unsupported_contract`）；`/v1/vaults*` 走同一校验但用 Vault 错误信封（`check_contract` 的 vault 分支 → `VaultApiError::unsupported_contract`），`details` 为 `{}`，且不回显收到的头值 |
| `x-peri-swarm-contract: 2` | **响应** | 网关在**所有经过 `auth::guard` 的响应**上注入，包括门禁自身失败的 `401` / `409` / `400`，供客户端核对版本（`peri-swarm/src/http/auth.rs` 的 `guard` 与 `finish`）。门禁之外只有 `GET /healthz` 不带该头 |

不要把两者写反：`x-peri-swarm-contract` 不是请求头，网关也不读取它。

Swarm HTTP 契约当前版本为 `2`：响应头始终为 `2`，请求携带 `x-peri-swarm-expect: 1` 时返回 `409 unsupported_contract`（错误文案为支持 `2`；普通路由 `details` 带 `received` 与 `supported: "2"`，Vault 错误信封 `details` 为 `{}` 且不回显收到的头值）。不带 expect 头的 OpenAI 兼容客户端仍可连接，但会观察到 D4 语义（`turns.*` 出现 `waiting`、终态延后、`usage` 归属扩大）。旧客户端须在锁步升级窗口改为 `2`。

### 1.4 Vault 的 Beta 头

- `/v1/vaults*` 必须带唯一一个 `OpenAI-Beta: agents=v1`；缺失、重复或值不符返回
  `400 unsupported_beta`（`peri-swarm/src/http/auth.rs` 的 `require_vault_beta`）。
- 带 `vault_ids` 或 Vault 网络限制的会话创建走同一 Beta 门禁，并复用 Vault 错误信封
  （`peri-swarm/src/http/handlers.rs` 的 `create_session` 与 `session_vaults::has_create_intent`）。
- 普通路由该头**可选**；但一旦出现且值不是 `agents=v1`，同样返回 `400 unsupported_beta`
  （`peri-swarm/src/http/auth.rs` 的 `check_beta`）。普通路由不带该头时不做任何隐含升级。

### 1.5 请求体与字段上限

| 范围 | 上限 | 依据 |
| --- | --- | --- |
| 普通数据路由请求体 | 8 MiB | `peri-swarm/src/http/mod.rs` 的 `MAX_BODY_BYTES` |
| Vault 路由请求体 | 256 KiB（请求目标另限 16 KiB） | `peri-swarm/src/http/vaults.rs` 的 `MAX_BODY_BYTES` / `MAX_REQUEST_TARGET_BYTES` |
| 单段 `text` / 附件文本 | 1 MiB | `peri-swarm/src/http/mod.rs` 的 `MAX_TEXT_BYTES` |
| `instructions` | 64 KiB | `peri-swarm/src/http/mod.rs` 的 `MAX_INSTRUCTIONS_BYTES` |
| `model` | 256 字节 | `peri-swarm/src/http/mod.rs` 的 `MAX_MODEL_BYTES` |
| 内部 artifacts MCP 请求体 | 1 MiB | `peri-swarm/src/http/internal_artifacts.rs` 的 `MAX_MCP_BODY_BYTES` |

超限的 `code` 与状态码按**发生位置**区分，不能混用：

| 情形 | HTTP | `code` | 依据 |
| --- | --- | --- | --- |
| 普通路由整个 body 超过 8 MiB | 413 | `request_too_large` | `peri-swarm/src/http/error.rs` 的 `from_json_rejection` / `from_bytes_rejection` |
| 普通路由字段级超限（`text`、`instructions`、`model` 等） | 400 | `invalid_input`，`details` 带 `field` / `maxBytes` / `actualBytes` | `peri-swarm/src/http/request/metadata.rs` 的 `check_len` |
| 官方资源字段的形状/长度校验（`required_string` / `optional_string`，含保存 Agent、自动化等） | 400 | `invalid_input`，`details` **只有** `field`；长度范围写在 `message`，不带 `maxBytes` / `actualBytes` | `peri-swarm/src/http/agent_request.rs` 的 `required_string` / `optional_string` |
| Vault 路由 body 超过 256 KiB | 413 | `body_too_large`（Vault 信封，`type: "invalid_request_error"`、`param: null`） | `peri-swarm/src/http/error.rs` 的 `VaultApiError::body_too_large` 与 `from_vault_body_rejection`；契约测试 `tests/it/http_vaults_test.rs` 的 `methods_media_types_and_request_limits_fail_with_fixed_envelopes` |
| Vault 请求目标超过 16 KiB | 414 | `query_too_large`（Vault 信封） | `peri-swarm/src/http/auth.rs` 的 `check_target` |
| 内部 artifacts MCP body 超过 1 MiB | 413 | `request_too_large`（`error` 内只有 `type` / `code` / `message`，`message` 为 `request body exceeds 1 MiB`） | `peri-swarm/src/http/internal_artifacts.rs` 的 `body_rejection_response` |

### 1.6 错误信封

普通路由：

```json
{ "error": { "code": "turn_in_progress", "message": "…", "details": {} } }
```

Vault 路由在 `error` 内额外投影 `type`（`authentication_error` / `invalid_request_error` /
`api_error`）与 `param`（`peri-swarm/src/http/error.rs` 的 `session_vault_response` /
`VaultApiError::into_response`）。

**没有 `status` 字段**：HTTP 状态码由错误类型决定（`peri-swarm/src/http/error.rs` 的 `status_for`）。
不要把 `code` 当 HTTP 状态使用，也不要期望 `error.status`。

## 2. 路由表

以 `peri-swarm/src/http/mod.rs` 的 `build_router` 为准。三类路径必须区分：官方已实现、Peri 扩展、
官方存在但本网关**未映射**（返回 `404 unsupported_contract`，`details.resource` 指明资源）。

### 2.1 会话与事件（官方）

| 方法 | 路径 | 语义 |
| --- | --- | --- |
| `POST` | `/v1/agents/sessions` | `sessions.create`：请求体 `"stream": false` 或缺省时，首次创建 `201`、同 `logicalId` attach `200`，两者都是 `application/json` 收据；请求体 `"stream": true` 时返回 `200 text/event-stream` 首轮流。`stream` 只是请求体字段，不接受 query 参数 |
| `GET` | `/v1/agents/sessions` | `sessions.list`：`after` 为上一页末项 `logicalId`，`agent_id` 按会话快照过滤，`metadata[key]=value` 精确匹配 |
| `GET` | `/v1/agents/sessions/{logical_id}` | `sessions.retrieve`；hosted 会话尽力观察沙箱状态，并返回聚合 `usage` |
| `POST` | `/v1/agents/sessions/{logical_id}` | `sessions.update`（官方 SDK 用 POST）；`PATCH` 及其它未注册方法返回 `405` |
| `DELETE` | `/v1/agents/sessions/{logical_id}` | `sessions.delete` → `{id, object:"agent.session.deleted", deleted:true}` |
| `GET` | `/v1/agents/sessions/{logical_id}/events` | SSE 事件流（无游标为实时 Tail） |
| `POST` | `/v1/agents/sessions/{logical_id}/events` | 单条输入 / 取消 / MCP 审批答复 / AskUserQuestion 答复，返回 `202` 回执 |
| `GET` | `/v1/agents/sessions/{logical_id}/items` | item 页；`data` 是官方投影，`items` 是原始行 |
| `GET` | `/v1/agents/sessions/{logical_id}/turns` | `turns.list`，每项带 `usage` |
| `GET` | `/v1/agents/sessions/{logical_id}/turns/{turn_id}` | `turns.retrieve`，带 `usage` |
| `GET` | `/v1/agents/sessions/{logical_id}/subagents` | 从 Peri 会话树派生的子线程 |
| `GET` | `/v1/agents/sessions/{logical_id}/subagents/{subagent_id}` | 单个子线程 |
| `GET` | `…/turns/{turn_id}/items` | 仅该根 turn 的公开 items |
| `GET` | `…/subagents/{id}/items` | 该子线程自己的公开对话 |
| `GET` | `…/subagents/{id}/turns`、`…/turns/{turn_id}`、`…/turns/{turn_id}/items` | 在同一子线程下列举、读取 turn 和按 turn 读取消息 |

创建会话时可用 `events` 提交一个文本消息事件，与 `input` 互斥。取消的终态事件为 `agent.session.turn.cancelled`。

历史库与记忆库的 15 个官方管理操作见[资源定义](../design/72-swarm-agent-stores.md)。用 `POST /v1/agents/history_stores/{store_id}/sessions` 和 `{"session_id":"…"}` 可登记已有会话。此路径的 POST 为 Peri 扩展。更新或删除笔记须携带当前 revision。

### 2.2 未映射的官方资源（`404 unsupported_contract`）

| 路径 | `details.resource` 示例 |
| --- | --- |
| `…/traces` | `sessions.traces` |
| `…/outcomes/{id}/evaluations` 及单条评价 | 结果评价 |

这些路径是**明确的 404**，不是权限错误，也不代表「稍后可用」；不要用重试掩盖
（`peri-swarm/src/http/handlers.rs` 的 `unsupported_resource`、`peri-swarm/src/domain/error.rs`
的 `SwarmError::unsupported_resource`）。

会话 artifacts 已实现（§2.7）；上表只列仍未映射的官方资源。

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
`{agent_id}`。所有经过门禁的数据路由（sessions / environments / artifacts、保存 Agent、
模板、自动化与 Vault）对未注册方法返回固定 JSON 信封（HTTP `405`，
`code: method_not_allowed`，`peri-swarm/src/http/error.rs` 的 `method_not_allowed`）；
artifacts 列表只注册了 `GET`，`POST` 不创建任何内容。内部 artifacts MCP 路由例外：非 `POST`
由 axum 直接返回无信封的 `405`（§2.7.2）。

### 2.5 Vault 与可选直通

| 方法 | 路径 | 条件 |
| --- | --- | --- |
| `GET` \| `POST` | `/v1/vaults` | 部署开启 Vault 且通过 Beta 门禁 |
| `GET` \| `POST` \| `DELETE` | `/v1/vaults/{vault_id}` | 同上 |
| `GET` \| `POST` | `/v1/vaults/{vault_id}/credentials` | 同上 |
| `GET` \| `POST` \| `DELETE` | `/v1/vaults/{vault_id}/credentials/{credential_id}` | 同上 |
| `POST` | `/v1/chat/completions` | opt-in `PERI_SWARM_OPENAI_PASSTHROUGH`；未开启 `404 passthrough_disabled` |
| `GET` | `/v1/models` | 同上 |

Vault 路由先过 `auth::guard` 的 Beta 门禁：缺失、重复或值不符的 `OpenAI-Beta` 返回
`400 unsupported_beta`，**先于**「部署是否启用 Vault」的判定。通过门禁后，未启用 Vault 的部署
才返回 `503 vaults_disabled`（Vault 信封，`type: "api_error"`）。`503 registry_unavailable`
来自需要 `registry` 的路径（注册表路由、创建会话等），不适用于 Vault 路由。

### 2.6 分页

会话、turn、子线程、items、保存 Agent 与注册表资源都用 **`after` = 上一页最后一项的 id**
（排他）翻页。响应同时给出 `hasMore` 与 `has_more`（同值）。sessions / turns / subagents /
items 在末页把 `nextCursor` 置为 `null`（字段仍在）；保存 Agent、模板、自动化与 invocation
走 `ResourcePage::from_rows`，`has_more=false` 时仍回显末行 ID 作为 `nextCursor`
（`peri-swarm/src/domain/page.rs`）。客户端必须以 `has_more` 判断是否结束，不能把
`nextCursor == null` 当停条件，否则末页后会多发一次空页请求。items 的 `nextCursor` 是页尾
条目的最大 `seq`，`after` 也接受十进制 `seq` 或 `itim_` item id。

environments 与 artifacts 是官方 `CursorPage` 形状：`{object:"list", data, first_id, last_id, has_more}`，
**没有** `nextCursor`/`hasMore`；下一页仍用 `after=<last_id>`；空页 `first_id`/`last_id` 为 `null`。
环境文件列表用 `{data, has_more, next}`，`next` 是下一次请求的 `page`（末页 `null`）。

| 资源 | 默认 `limit` | 上限 | 依据 |
| --- | --- | --- | --- |
| sessions / turns / subagents | 20 | 500 | `domain::session` 的 `SessionsWindow`、`domain::official` 的 `TurnsWindow`、`domain::subagent` 的 `SubagentsWindow` |
| items | 200 | 500 | `domain::item` 的 `ItemsWindow` |
| saved agents | 20 | 20 | `domain::page` 的 `MAX_AGENT_LIMIT` |
| environments / templates / automations / invocations | 20 | 100 | `domain::environment` 的 `EnvironmentsWindow`、`domain::page` 的 `MAX_RESOURCE_LIMIT` |
| artifacts | 20 | 100 | `domain::artifact` 的 `ArtifactsWindow` |
| metrics sessions | 50 | 500 | `domain::usage` 的 `MetricsWindow` |

`limit=0` 或超过该资源上限一律 `400 invalid_query`。重复 query 参数**没有统一规则**：
`sessions.list` / `environments.list` 的 query 以 `HashMap` 解析，重复键由后者覆盖、不报错；
保存 Agent 与模板列表走 `resource_window`，自动化列表走 `automations_window`
（`peri-swarm/src/http/automation_request.rs`），两者都对重复参数显式 `400 invalid_query`
（`details.field`）；items / turns / subagents / metrics 的结构体 query 由 serde 提取，重复或未知字段
在提取阶段失败，同样映射为 `400 invalid_query`（`peri-swarm/src/http/request/pages.rs` 的
`resolve_*_window`）；artifacts 列表走 `query_fields` 与 `resolve_artifacts_window`（§2.7），
重复、未知参数与 NUL 都显式 `400 invalid_query`（`details.field`）；invocations 列表才走 `resource_window`
（`peri-swarm/src/http/automation_request.rs` 的 `invocations_window` →
`peri-swarm/src/http/agent_request.rs` 的 `resource_window`）。

### 2.7 会话 artifacts（官方 4 路由 + Peri 内容扩展）

会话 artifacts 由**显式上传**产生。官方 artifacts API 只定义元数据资源，没有 upload 路由；
本网关的 `POST /v1/agents/sessions/{logical_id}/artifacts` 已移除（返回
`405 method_not_allowed` JSON 信封，不创建任何内容）。上传只能由模型调用网关注入的内部工具
`upload_artifact` 完成（§2.7.2）；数据存于状态库 `swarm_artifacts`（schema v5）与 OpenDAL
blob 后端（本地 `fs` 或 S3，由 `PERI_SWARM_ARTIFACT_*` 配置，见
[环境变量标准](../standards/environment-variables.md#swarm-启动与部署) 与
[peri-swarm 运维说明](../../peri-swarm/README.md#环境变量网关)）。未配置 artifact 后端时，
下面四条 REST 路由一律 `503 storage_unavailable`，也不注入 `swarm_artifacts` MCP。

#### 2.7.1 REST 路由与投影

四条路由都在部署 Bearer 门禁内（§1.2），使用普通 8 MiB body 上限与响应契约头；
Bearer 校验先于一切，未带/错误 → `401 unauthorized`。路径参数 `{logical_id}` / `{artifact_id}`
含控制字符 → `400 invalid_input`。

| 方法 | 路径 | 语义 |
| --- | --- | --- |
| `GET` | `/v1/agents/sessions/{logical_id}/artifacts` | `sessions.artifacts.list`：`after` / `limit` / `order` / `environment_id`；响应 `CursorPage` 形状 `{object:"list", data, first_id, last_id, has_more}` |
| `GET` | `/v1/agents/sessions/{logical_id}/artifacts/{artifact_id}` | 单个 artifact 投影 |
| `DELETE` | `/v1/agents/sessions/{logical_id}/artifacts/{artifact_id}` | 删除元数据行 → `{id, object:"agent.session.artifact.deleted", deleted:true}` |
| `GET` | `/v1/agents/sessions/{logical_id}/artifacts/{artifact_id}/content` | **Peri 扩展**：流式字节读取，支持单区间 `Range`、`ETag` 与 `If-None-Match` |

- 列表 query 只接受：`after`（本会话已有 artifact id，排他；不存在或含控制字符 →
  `400 invalid_query`，`details.field="after"`）、`limit`（`1..=100`，默认 `20`；非整数或越界
  → `400 invalid_query`，`details.field="limit"` 并带 `received`）、`order`（`asc`/`desc`，
  默认 `desc`；非法 → `400 invalid_query`，`details.received`，`param:null`）、
  `environment_id`（与所属会话**当前投影**的环境 id 比较，不是行字段：不同值返回 `200` 空页，
  会话无 hosted 环境时投影为 `""`；含控制字符 → `400 invalid_query`，`details.field="environment_id"`）。
  未知参数、重复参数与 NUL → `400 invalid_query`（`details.field` 为参数名）。
- 排序键为 `(created_at, artifact_id)`；读取 `limit+1` 行作为 `has_more` 探针。空页
  `first_id`/`last_id` 为 `null`；响应没有 `nextCursor`/`hasMore`（同 §2.6 的 `CursorPage`）。
- 投影字段（官方 `additionalProperties:false` 形状）：
  `{id, object:"agent.session.artifact", session_id, environment_id, turn_id, path, size_bytes, created_at}`。
  `id` 形如 `art_<uuid>`；`session_id` 是 `logical_id`；`turn_id` 恒为 `""`；`path` 是上传时的
  artifact `name`；`environment_id` 是所属会话的环境 id（无 hosted 环境时为 `""`）；
  `size_bytes` 每次读取时从 blob 后端实时 `stat`（PostgreSQL 只存九列元数据，不保存
  size/content-type/ETag）。列表页按 `PERI_SWARM_ARTIFACT_READ_CONCURRENCY` 并发 stat；任一
  blob 缺失、存储失败或超时都会使整页或该次读取 `503 storage_unavailable`。
- 会话不存在 → `404 unknown_agent`（`details.logicalId`）。会话内找不到的 artifact（不存在、
  已删除或属于其他会话）→ `404 unknown_artifact`（`artifact not found`，不区分原因）。
- 未配置 artifacts 时，get / delete / content 在会话校验前直接 `503 storage_unavailable`；
  列表在 query 校验后返回同一 `503`。`storage_unavailable` 消息固定为
  `artifact storage is unavailable`，`details:null`，不泄露路径、桶或凭据。
- `DELETE` 只删除元数据行，**不删除 blob**：blob 按 SHA-256 内容寻址（CAS 键
  `aa/bb/<sha256 余 60 位十六进制>`），可能被其他 artifact 行复用；没有 GC 或 TTL，`expires_at`
  当前恒为 `null`。删除后 get / delete / content 都是 `404 unknown_artifact`，列表不再包含。
- content 响应：完整读取 `200`，带 `content-type: application/octet-stream`、
  `accept-ranges: bytes`、`etag: "<sha256>"` 与 `content-length`。若带 `If-Range`，只有单个
  强 ETag 与当前值完全一致时才解析区间。弱标签、日期、重复值或不匹配时返回完整内容。单区间
  `Range: bytes=a-b` / `bytes=a-` / `bytes=-n` → `206`，带 `content-range: bytes a-b/size`；
  越界、反向、非 `bytes` 单位、重复 `Range` 头或多区间 → `416 invalid_range`（普通 JSON 错误
  信封）。`If-None-Match` 是 Peri 扩展：`*`、精确强 ETag、`W/` 弱 ETag 或逗号列表命中当前
  SHA-256 → `304`（带 `etag` 与 `accept-ranges: bytes`、空 body；先于 `Range` 判断）；不命中时
  忽略条件按普通读取。响应体开始后流失败会中止连接并记录日志，不会伪装成完整传输。

#### 2.7.2 内部 MCP 端点与 `upload_artifact`

网关为 `POST /v1/internal/artifacts/mcp` 单独监听 `127.0.0.1` 的动态端口，仅向本进程的
ACP 宿主提供地址。主监听器无此路由，启用 Vault TLS 时内部回环仍走 HTTP。内部路由单独校验
会话 token，body 上限 1 MiB（§1.5）。嵌入式调用者若使用 `build_router` 合并了两组路由，
须限制该监听器的访问范围。
非 `POST` 由 axum 返回无 JSON 信封的 `405`；其它未注册的 `/v1/internal/...` 路径落到根
fallback 返回 `404`。默认部署的 nginx 对 `/v1/internal/` 一律拒绝
（`deploy/config/nginx/default.conf`）。

- 鉴权：必须恰好一个 `Authorization: Bearer <token>`；缺失、重复、`Basic` 或 token 含空白
  → `401` JSON `{error:{type:"authentication_error", code:"unauthorized", message:"missing or invalid artifact token"}}`
  并附 `WWW-Authenticate: Bearer`。Token 形如 `v1.<b64url payload>.<b64url signature>`，
  payload 为 `{v, sid, root, iat, exp, scope:"artifact:write"}`，HMAC-SHA256 密钥由部署 API key
  经域标签 `peri-swarm/artifact-mcp-secret/v1` 派生：部署 API key 本身不能通过校验，其他部署
  签发的 token 也不行。TTL 为 7 天（`604800` 秒）；过期、篡改、畸形与 `iat` 超前 300 秒以上
  都返回同一个 `401`。会话身份只取自 token claims，JSON-RPC 参数不能选择会话。
  `sid` 是逻辑会话 ID，`root` 是签发时的根会话 ID。缺少 `root` 的旧令牌无效。
  打开工作区前锁定匹配的根会话，读取到暂存文件后释放锁。写入和幂等重试也按根会话校验。
  删除后复用同一逻辑 ID 时，
  旧令牌无法读取新工作区，调用上传工具会返回 `unknown_agent`。
- 协议：无状态 Streamable HTTP JSON-RPC 2.0，纯 JSON（`content-type: application/json`），
  没有 SSE 与 `Mcp-Session-Id`。有 `id`（`null`/字符串/数字）的消息返回 `200` JSON；无 `id`
  的通知（含 `notifications/initialized` 与未知通知）返回 `202` 空 body。`jsonrpc` 必须为
  `"2.0"`；解析失败 `-32700`、非法请求 `-32600`、未知方法 `-32601`、非法参数/未知工具/未知
  工具参数 `-32602`（JSON-RPC 错误信封，HTTP 仍 `200`）。

| 方法 | 结果 |
| --- | --- |
| `server/discover` | `{resultType:"complete", supportedVersions:["2026-07-28"], capabilities:{tools:{}}, ttlMs:0, cacheScope:"private", _meta:{"io.modelcontextprotocol/serverInfo":{name:"swarm-artifacts", version:"1.0.0"}}}` |
| `initialize` | `{protocolVersion, capabilities:{tools:{}}, serverInfo:{name:"swarm-artifacts", version:"1.0.0"}}`；`protocolVersion` 省略回显默认 `2026-07-28`，非字符串 `-32602` |
| `notifications/initialized` | `{}`（作为通知时返回 `202` 空 body） |
| `ping` | `{}` |
| `resources/list` | `{"resources":[]}` |
| `tools/list` | 只含一个工具 `upload_artifact`（无 `nextCursor`） |
| `tools/call` | 仅接受 `name:"upload_artifact"` 与对象 `arguments` |

`upload_artifact` 的 `inputSchema` 是 `additionalProperties:false` 的对象，唯一必填参数
`path`，可选项 `name`、`source`、`metadata`、`idempotency_key`；不接受 `session_id`、
`logical_id`、`content` 等参数（未知参数 → `-32602`）。参数语义：

- `path`：会话工作区相对路径，非空且 ≤4096 字节；不得以 `/` 开头、不得含 `\` 或控制字符，
  按 `/` 分段不能有空段、`.` 或 `..`。
- `name`：artifact 名，1..=255 字节且不含控制字符；缺省为 `path` 的文件 basename。
- `source`：1..=64 字符且不含控制字符，缺省 `upload`。
- `metadata`：JSON 对象，键和字符串值均不得含 U+0000，序列化后 ≤8 KiB（8192 字节）；非对象 → `-32602`。
- `idempotency_key`：1..=128 字符且不含控制字符。

参数形状错误（缺 `path`、字段类型不对、未知参数）由 JSON-RPC `-32602` 拒绝；取值非法
（路径越界或含 symlink、名称/来源/键超限、metadata 过大）→ 工具错误 `invalid_input`。

读取来源按会话环境类型区分：

- `type=none`：读取会话 `cwd` 下的宿主文件。网关逐段打开路径并从已验证的文件句柄读取，任一路径分量是
  symlink、目标不是普通文件、越出 `cwd`、缺失或不可访问 → 工具错误 `invalid_input`。
- `openai_hosted`：只把清理后的工作区相对路径交给绑定沙箱的文件桥（经
  `download_environment_file`），**不在宿主解析 `cwd`**。未绑定环境 → `invalid_input`；
  绑定未知或沙箱丢失 → `unknown_environment`。沙箱 400、404、409 → `invalid_input`，
  413 → `request_too_large`。沙箱不可达、其他 5xx 或无效响应 → `sandbox_bridge_unavailable`。
  工具错误的 `structuredContent.error` 仅含 `code` 与 `message`。流式读取不受内联创建文件的
  4 MiB 限制。

上传把字节流写入 `PERI_SWARM_ARTIFACT_STAGING_DIR` 的暂存文件并计算 SHA-256，超过
`PERI_SWARM_ARTIFACT_MAX_FILE_BYTES` 立即 `request_too_large`（`artifact body exceeds {limit} bytes`），
暂存文件在错误或结束时删除；完成后若 CAS blob 不存在则写入 blob，再插入 `swarm_artifacts`
行。同一会话内：

- 带 `idempotency_key` 且定义（`name`/`source`/`metadata`）与 SHA-256 都相同 → 重放原
  artifact，`structuredContent.replayed=true`，不新建行；
- 同键但定义或内容不同 → `artifact_conflict`；并发创建冲突会复检后重放或冲突；
- 不带键 → 每次新建 artifact（新 `art_<uuid>`）。

成功结果是
`{"resultType":"complete","isError":false,"content":[{"type":"text","text":"<structuredContent 的 JSON>"}],"structuredContent":{...}}`，
其中 `structuredContent` 是官方 artifact 字段外加 `replayed` 布尔值。工具级失败（输入、
会话、冲突、大小、沙箱与存储错误）以 HTTP `200` 的
`{"resultType":"complete","isError":true,"content":[{"type":"text","text":"<code>: <message>"}],"structuredContent":{"error":{"code","message"}}}` 返回，
可用 `code`：`invalid_input`、`unknown_agent`、`artifact_conflict`、`request_too_large`、
`unknown_environment`、`sandbox_bridge_unavailable`、`storage_unavailable`。

#### 2.7.3 存储、配置与 schema

状态库 schema v5 新增 `swarm_artifacts`（9 列：`artifact_id`、
`logical_id`、`name`、`sha256`、`metadata_json`、`source`、`created_at`、`expires_at`、
`idempotency_key`；`logical_id` 外键指向 `swarm_sessions`、`ON DELETE CASCADE`；唯一索引
`(logical_id, idempotency_key) WHERE idempotency_key IS NOT NULL` 与按会话、按 sha256 的索引）。
blob 字节在 OpenDAL 后端：`fs` 根目录或 S3 兼容桶，CAS 键为
`aa/bb/<sha256 余 60 位十六进制>`；size、content-type、ETag 不写 PostgreSQL。

开关与取值见 [环境变量标准](../standards/environment-variables.md#swarm-启动与部署)：
`PERI_SWARM_ARTIFACT_BACKEND` 取 `fs` 或 `s3`；未设置且没有其他 `PERI_SWARM_ARTIFACT_*`
时 artifacts 关闭（路由 `503 storage_unavailable`、不注入 MCP）；只设其它 `PERI_SWARM_ARTIFACT_*`
而不设 BACKEND 是启动配置错误。`fs` 需要绝对专用的 `PERI_SWARM_ARTIFACT_ROOT`（可选
`PERI_SWARM_ARTIFACT_STAGING_DIR`，默认 `<root>/.staging`）；`s3` 需要构建 feature
`artifacts-s3` 与 `PERI_SWARM_ARTIFACT_S3_BUCKET` / `PERI_SWARM_ARTIFACT_S3_REGION` /
`PERI_SWARM_ARTIFACT_STAGING_DIR` 等。自定义 S3 端点只允许 HTTPS，凭据通过变量名选择器读取，不进入日志或错误。
`PERI_SWARM_ARTIFACT_MAX_FILE_BYTES` 默认 100 MiB（`1..=1 GiB`），
`PERI_SWARM_ARTIFACT_READ_CONCURRENCY` 默认 8（`1..=64`），`PERI_SWARM_ARTIFACT_IO_TIMEOUT_MS`
默认 10000（`1..=120000`）。该超时也限制单次打开工作区文件到暂存完成的总时长。
每个服务实例最多同时暂存 4 个上传，为其他状态查询预留数据库连接。网关注入 `swarm_artifacts` 还要求 internal base URL（监听实际
端口）与由部署 API key 派生的签名密钥；`scripts/mini.py` 固定 `fs` 后端到 `<数据目录>/artifacts`
（见 [本机启动](swarm-mini.md)）。

## 3. 创建会话

### 3.1 三层身份

```
agent（root 或 agent_<uuidv7>）
  └── session：公开 logicalId  ↔  持久 rootSessionId
        └── turn：官方 Turn，用量与终态挂在 turn 上
```

- 客户端只持有 `logicalId`（或 create 响应里的 `id`）。持久 `rootSessionId` 是内部身份，
  重启与恢复都按它核对。
- 同 `logicalId` 再次 `POST /v1/agents/sessions` 是 **attach**：非 stream 时返回 `200` 与已有会话
  （`created:false`），首次创建返回 `201`（`created:true`）（`peri-swarm/src/http/handlers.rs` 的
  `create_session` 状态分流）。attach 仍按冻结快照核对，不会静默改配置：
  - 请求的 `model` 与快照不同 → `400 model_not_supported`，`details` 为 `{configured, requested}`；
  - `instructions` 或 `tools` 与快照不同，或保存 Agent 的 `agent` 字段（`reasoning`、`text`、
    `service_tier`、`multi_agent`、`compaction`、`experimental`）不同 → `409 identity_conflict`，
    `details.field` 指明字段（`peri-swarm/src/service/session_agent.rs` 的 `compare_attach`）。
- 省略 `logicalId` 时可用 `Idempotency-Key` 派生稳定身份（`agent-` + sha256 前 16 字节），
  两者都省略则生成一次性 `agent-<uuidv7>`（`peri-swarm/src/http/request.rs` 的
  `resolve_logical_id`、`peri-swarm/src/domain/identity.rs` 的 `LogicalId::generate` 与
  `LogicalId::derived_from_idempotency_key`）。

### 3.2 最小创建

```bash
BASE="http://127.0.0.1:8080"
curl -fsS -X POST "$BASE/v1/agents/sessions" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "logicalId": "agent-demo-01",
    "agent": { "model": "your-deployment-model" },
    "environment": { "type": "none" }
  }'
```

- `agent.model` 是**上游 provider 的模型名**（部署实际使用的名称），不是 profile 别名；
  省略时用部署模型，部署也未配置则沿用 provider 自身模型名。网关不做别名解析：`host_open`
  用 `with_model_name` 直接替换 provider 的模型名，provider 只把该字符串发给上游
  （`peri-swarm/src/actor/service.rs` 的 `resolve_model`、
  `peri-swarm/src/actor/runtime/host_open.rs` 的 `build`、
  `peri-acp/src/provider/llm_provider.rs` 的 `with_model_name`）。
- 部署已配置模型（Mini 的 `PERI_SWARM_MODEL`）且请求值不同 → `400 model_not_supported`，
  `details` 为 `{configured, requested}`；请求值相同则用部署值。部署未配置时请求值原样
  透传。不确定模型名时省略 `agent.model`，不要写 `sonnet` 这类 profile 别名。
- `environment.type=none` 不创建托管沙箱。Mini 默认使用本机会话目录，Cluster 不会因此开放宿主工作区工具；`openai_hosted` 需要部署配置沙箱服务，
  否则创建显式失败（见 [环境与 MCP](../design/63-swarm-environments.md)）。
- 可选 `input` 提交首轮输入；首轮同样受「同一时刻一个 turn」约束。

### 3.3 用请求体里的 `"stream": true` 直接读首轮流

`stream` 是 **`POST /v1/agents/sessions` 的请求体字段**（`peri-swarm/src/http/request.rs` 的
`CreateSessionBody.stream`，缺省 `false`），不是 query 参数；把它拼成 URL 的 query 不会生效。
请求体 `"stream": true` 时先建立订阅再调度首轮，响应固定为 `200 text/event-stream`
（与是否新建无关）。预订阅失败发生在发送任何 SSE 头之前：网关返回 JSON `503`
（`details.reason` 可能是 `subscription_budget_exhausted` 或上游原因），create 不会执行；
客户端可以用原键重试。

```bash
curl -N -X POST "$BASE/v1/agents/sessions" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "logicalId": "agent-demo-02",
    "environment": { "type": "none" },
    "stream": true,
    "input": [{ "role": "user", "content": [{ "type": "input_text", "text": "只回复 pong" }] }]
  }'
```

非 stream（`"stream": false` 或缺省）走 JSON 收据：首次创建 `201`、attach `200`。stream 请求
不区分这两个状态码，`created` 标志改由首帧 `session` 暴露。

帧顺序（`peri-swarm/src/http/sse.rs` 的 `create_response`）：真实创建先发官方
`agent.session.created`，再发网关 `session` 帧，然后是该 turn 的实时帧；attach（`created=false`）
只发 `session` 帧，不伪造「刚创建」。响应头返回时首轮可能已经开始，读取晚于首轮属于正常情形。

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
`x-accel-buffering: no`（`peri-swarm/src/http/sse.rs` 的 `event_response_with_initial`）。

| 事件名 | 是否持久化 | SSE `id` | 说明 |
| --- | --- | --- | --- |
| `item`（持久化行） | 是 | **等于 `seq`** | 用户输入、工具、审批、完成后的 assistant 行 |
| `item`（实时 delta） | 否 | 无 | 正文/思考的逐 chunk 增量；不推进游标 |
| `turn` | 否 | 无 | 网关 turn 快照：`started` → `completed` / `failed` |
| `gap` | 否 | 无 | `{"fromSeq","toSeq"}`；发出后流结束 |
| `heartbeat` | 否 | 无 | `{"lastItemSeq": <MAX(seq)>}` |
| `agent.session.*` | 否 | 无 | 官方帧（17 种，见 §10） |

**只有携带 `id` 的持久化 `item` 才推进持久游标**。不要把实时 delta、`turn`、官方事件或
`gap` 的到达当作续读位置（`peri-swarm/src/http/sse.rs` 的 `event_stream`）。

### 4.2 游标规则

- 三个来源：`?afterSeq=`、`?after=`、`Last-Event-ID`。任意一个出现即进入回放模式，
  包括 `0`（从头回放）。
- 三者同时给出必须相等，否则 `400 conflicting_cursor`
  （`peri-swarm/src/domain/cursor.rs` 的 `Cursor::reconcile_events`、
  `peri-swarm/src/domain/error.rs` 的 `SwarmError::conflicting_cursor`）。
- 全都不给 = Tail：不读历史，只收订阅之后的实时帧。
- `after` 等于或超过末尾时没有持久 item 可补；若游标处存在**已结束的**上一 turn，服务端仍会
  **先重发该 turn 的终态**（`turn.completed` + `session.idle`，失败 turn 为 `turn.failed` +
  `error` + `session.failed`；事件 id 与首次相同，空窗口也会重发），随后新到达的持久 item、
  实时 delta、`turn` 与官方帧照常推送。客户端应按事件 id 去重，不要把旧终态当作新 turn
  （`peri-swarm/src/service/replay.rs` 的 `seed_for` / `push_terminal`）。用客户端超时或
  `items.list` 收尾，不要等待流自行关闭。

### 4.3 心跳与 `gap`

心跳默认 15 s（`PERI_SWARM_SSE_HEARTBEAT_MS`，范围 1..=600000），载荷的 `lastItemSeq`
是会话当前 `MAX(seq)`，不是本流已投递的位置（`peri-swarm/src/http/sse.rs` 的 `event_stream`
心跳分支）。

订阅落后于广播容量时，网关发一帧 `gap{fromSeq,toSeq}` 后**结束流**。`gap` 可带
`reason`：`lag`（本读者落后于广播容量）、`transport`（actor→gateway 传输中断或意外 EOF）、
`host_gone`（Mini 空闲退役、宿主替换失败、休眠或销毁）、`deleted`（会话删除）、`capacity`（容量上限）；
缺省按 `lag` 读取，旧客户端可忽略该字段。`gap` 的范围是持久化行的
上界，不精确对应丢失行数（未持久化的 delta 不占 `seq`）。客户端应使用已处理的最后一个
持久 item `seq` 重连补齐内容。turn 终态行会落库（`peri-swarm/src/actor/reader/turns.rs` 的
`persist_terminal_turn`），但终态**帧**不作为 item 持久、也没有自己的 `seq` 可供补发：重连
能否重发上一 turn 的终态取决于窗口与 `seed_for`（空窗口或窗口落在上一 turn 内才重发；窗口内
首个参与 turn 归类的行是 user 且上一 turn 已关闭时不再补发），所以不要依赖它——若终态可能
落在缺口内，按 item `seq` 重连补齐内容后，用 `turns.retrieve`（或 `turns.list`）核对 turn
状态，不能只等 SSE（`peri-swarm/src/service/replay.rs` 的 `seed_for` / `render`、
`peri-swarm/src/store/mod.rs` 的 `SwarmTurnRow::to_official`）。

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

`202` 回执（`peri-swarm/src/domain/input.rs` 的 `InputOutcome`）：

```json
{ "inputId": "…", "accepted": true, "disposition": "inserted", "mode": "turn", "lastItemSeq": 3 }
```

- `disposition` 的 wire 值只有 `inserted`（新受理）与 `existing`（同键同内容重放）；
  同键异内容在写回执之前就以 `409 input_conflict` 失败。
- 回执只证明**受理**：普通用户 turn 输入（`mode=turn`，非 steer、非 control）`inserted` 时，
  响应前已持久化收据、用户 item 和一行 `queued` turn 预留。
  turn id 由输入键派生（`turn_input_<inputId>`）。`commit.rs` 的 `CommitJob` 以收据 insert
  为不可撤销提交点，随后写用户条目并 `swarm_reserve_turn`；执行开始时 `turn_job.rs` 在
  `TurnGate` 准入内 `claim_turn`，把**同一行**提升为 `in_progress`，因此不会出现第二行
  （`peri-swarm/src/actor/service/commit.rs`、`peri-swarm/src/actor/service/turn_job.rs`、
  `peri-swarm/src/actor/reader/turns.rs` 的 `begin_turn`）。因此 `202 inserted` 且预留已持久化时，
  `turns.list` 一定能看到这一行；预留写失败不会返回 `202`，而是 `503 queue_unavailable`（§9）。
  例外：`mode=steer` 且已有活 turn 时走 `handoff_steer`，只写收据与用户 item 并注入现有 turn，
  不写新的 turn 行；取消、审批答复等 control 输入只写收据。这些输入的 `inserted`
  不承诺 `turns.list` 出现新行。
- 普通 turn 的同键重放不新增 item 或 turn，也不会补执行。收据为 `failed` 时返回
  `503 queue_unavailable`（`details.operation=replay_failed_input`、`inputId`、`receipt=failed`）。
  即使首次失败后没能写入失败状态，只要提交已不在途、收据仍是 `accepted`，
  而对应 turn 行缺失或已为 `failed`，[重放检查](../../peri-swarm/src/actor/service/turns.rs)
  也会尝试把收据置为 `failed` 并返回同一错误。其他可重放的收据返回 `202 existing`；
  例如，已移交的回合即使后来执行失败，也不能靠重放原键重启。先查 `turns` 和 `items`，确定需要重新执行再换键。
- `202` 不表示模型已收到输入：turn 在后台执行，模型输出与终态从 SSE 或 `turns` 读取。
  收据状态随执行推进：受理 `accepted`、开始执行 `handed_off`、开始前失败 `failed`
  （`peri-swarm/src/domain/input.rs` 的 `InputState`）。
- **执行权只在会话执行者**：Mini 的 HTTP 受理把 turn 交给进程内的 `LocalHandoff`；Cluster 的
  `Submit` action 在收据、用户 item 与 turn 预留完成后返回“已移交”，`RivetHandoff` 在 action
  reply 之后用 `wait_until` 执行 turn（`peri-swarm/src/dispatch/cluster/actor.rs`）。网关侧没有可执行的
  turn 句柄，`submit_input` 在 Cluster 也只返回回执；要等终态必须读 SSE，或用
  `turns.retrieve` / `turns.list` 轮询（`peri-swarm/src/dispatch/cluster/client.rs`）。
- 接受后宿主崩溃（或预留后未开始执行）：turn 停在 `queued`，恢复（§7.3）把它置 `failed`。
- 要观察本轮，**先开流再 POST**；`lastItemSeq` 已包含用户输入，不能用它开流补看本轮。
- 可重试的**官方消息**必须在首次请求就带 `Idempotency-Key`，重试复用同一字节串。官方
  `events` 信封不接受 body `inputId`（`peri-swarm/src/http/request/events.rs` 的
  `resolve_official_envelope` 经 `native_field` 拒绝）；无键时服务端用 `Uuid::now_v7()`
  生成**一次性** ID（`official_submission`），每次请求都不同，重试不幂等，可能重复输入并
  开启新 turn。
- **原生提交**（body 直接给 `inputId`/`kind`/`text`，不带 `events` 信封）必须显式给出
  `inputId` 或 `Idempotency-Key`；服务端不代生成事件键（同一文件 `resolve_submission` 的
  `(None, None)` 分支返回 `invalid_input`）。同键同内容在可重放时返回 `existing`，失效预留或失败收据按 §5.1 返回 `503`；同键异内容
  `409 input_conflict`。

### 5.2 取消

```bash
curl -sS -X POST "$BASE/v1/agents/sessions/agent-demo-01/events" \
  -H "Authorization: Bearer $PERI_SWARM_API_KEY" \
  -H "Content-Type: application/json" \
  -H "Idempotency-Key: $(uuidgen | tr 'A-Z' 'a-z')" \
  -d '{ "events": [{ "type": "agent.session.input.cancel" }] }'
```

取消作用于运行中或已受理未启动的 turn。两者都不存在时，不指定目标的取消是 no-op。
`202` 只表示已受理，执行是否停止以 `turns.retrieve` 返回的终态为准。

控制命令由会话执行者的 `TurnGate` 裁决（`peri-swarm/src/actor/service/control.rs`）：
Peri 扩展允许在取消事件内指定 `"turn_id": "turn_input_…"`，值取自会话的 turns 响应。
网关在准入时核对当前运行或已排队的回合。若目标已结束或被替换，首次请求返回
`409 session_conflict`，不写收据。重试沿用原键和目标，改换目标会触发 `409 input_conflict`。
省略字段时保留上述会话级行为，显式传 `null` 或空字符串会返回 400。

已排队的 turn 在准入锁内直接标为 `cancelled`，runner 领取时退出，不调用模型。已运行的 turn 绑定
准入时的 `requestId`，网关等宿主确认该轮开始执行后，复核目标仍在当前 slot 才发送取消。有收据的同键重放仍只指向原目标。
启动确认超时返回 `503 queue_unavailable`，`details.reason=execution_start_timeout`，不写取消收据。
需要自动重试时，首次发送就指定 `turn_id`，重试保留原键和目标。未指定目标且没有收据时，再次发送会按当时的运行轮次重新裁决。
宿主替换后旧代的取消和审批目标随 gate 丢弃。迟到的取消重放是 no-op，审批按
`unknown_required_action` / `required_action_settled` 拒绝。

`waiting` 期间有 live host 且存在 open Turn 时，普通新输入仍返回 `409 turn_in_progress`；显式 steer 作为原 Turn 下一 Attempt 受理（不新建 Turn）。对 `waiting` 的取消在准入锁内立即写 `cancelled`，保留 `started_at` / `created_at` / `usage`，不复用未启动取消；取消在 `session/cancel` 入队前持有 steer 与准入锁，避免旧取消命中随后准入的新 Turn。取消后迟到的后台结果不重开原 Turn、不计原 Turn 用量。无 live host 时 update / delete / cancel 返回 `502 session_resume_required`（只读 `turns.retrieve` 返回 `waiting`），与 live open Turn 阻塞普通新输入的 `409` 分开判定，见 §7.3。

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
旧 turn 的审批不能重定向到新 turn。答复失败的三种事实必须分开处理：

| HTTP | `code` | 含义 |
| --- | --- | --- |
| 404 | `unknown_required_action` | `request_id` 不是本会话当前可答复的动作（从未发出、由上一代 actor 发出或属于别的会话）；`details.requestId` 回显该 id |
| 409 | `required_action_settled` | 待办已结算或不再可答复：`details.reason` ∈ `answered` / `expired` / `turn_ended` / `actor_lost`；并发答复在途时为 `delivering` |
| 502 | `upstream_unavailable` | 决策没有送达宿主进程（`details` 只有 `requestId`，不含 `operation`）；待办**未被结算**，仍可答复 |

结算写库失败返回 `503 required_action_settlement_failed` 并保留待办，可原样重试。依据：
`peri-swarm/src/domain/error.rs` 的 `unknown_required_action` / `required_action_settled`、
`peri-swarm/src/domain/approval.rs` 的 `SettlementReason`、
`peri-swarm/src/actor/service/turns.rs` 的 `respond_required_action`。

### 5.4 回答 Mini 或 Cluster 的 AskUserQuestion

根会话的原生 AskUserQuestion 通过 `GET /v1/agents/sessions/{id}` 或 SSE 的 `agent.session.requires_action` 暴露。读取 `session.required_actions[]` 中 `type=peri_elicitation_request` 的 `request_id`、`turn_id` 和 `request`。表单的 `request.message` 提供提示，`request.requestedSchema.properties` 提供 1 至 4 道题。使用返回的属性名提交全部答案。单选和文本题用非空字符串，多选用非空字符串数组，可以自填选项。

向同一会话的 `POST /v1/agents/sessions/{id}/events` 提交下列形式的请求。将示例 ID 和题目键换成本次实际值。重试时复用同一 `Idempotency-Key`。

```json
{
  "events": [{
    "type": "agent.session.input.peri_elicitation_request_result",
    "request_id": "elicit_<uuidv7>",
    "response": {
      "action": "accept",
      "content": {
        "ask_user_question_0": "上海",
        "ask_user_question_1": ["火车", "步行"]
      }
    }
  }]
}
```

拒绝或取消时只传 `response.action` 为 `decline` 或 `cancel`。成功返回 202，`disposition` 标明首次答复或重放。问题答复与 MCP 审批不能混用，格式不符返回 400，问题仍待回答。请求撤回、回合结束或宿主丢失都会清除待答项。外部 MCP 表单、URL 模式及未知题型不开放。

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
（`peri-swarm/src/domain/usage.rs` 的 `TurnUsage`）。

### 6.2 计数规则

- `input_tokens = inputTokens - cacheReadTokens - cacheCreationTokens`（饱和减，缓存桶不重复
  计入；`peri-swarm/src/actor/projection.rs` 的 `token_sample`）；`total_tokens` 是四项之和
  （`peri-swarm/src/domain/usage.rs` 的 `TokenSample::total` 与 `TurnUsage::observe`）。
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
- `usage` 在 D4 下跨同一 Turn 的所有已采纳 Attempt 累计（含自动续跑与恢复续跑）；`waiting`
  期与未采纳的并发执行（如 cron / scheduled）不计入。`waiting` 行保留已累计值，终态延后到
  最后一次 Attempt 结算且 `pendingContinuation=false`。

### 6.3 会话聚合与指标

- `sessions.retrieve` 的 `usage` 是 turn 聚合；扫描上限 10000 个 turn，超出时带
  `truncated:true`（`peri-swarm/src/service/usage.rs` 的 `MAX_SESSION_USAGE_TURNS`）。
- `sessions.list` 固定返回 `usage:null`，避免逐会话扫描。
- 聚合含旧行时 `coverage:"unknown"` 且 `model_calls` 只是下限；`turns_without_model_calls`
  记录这些行数。
- `GET /v1/agents/metrics` 的窗口默认 24 小时、最长 31 天；扫描上限 50000 个 turn，超出时
  `truncated:true`，只覆盖最新行（`peri-swarm/src/service/usage.rs` 的 `MAX_METRIC_TURNS`）。

### 6.4 能力协商

Swarm 在 ACP `initialize` 中请求 `peri.tokenStats` 与 `peri.usageCoverage`（以及其余
`all_enabled()` 能力，仅关闭活动/提醒流；`peri-swarm/src/actor/runtime.rs` 的 `AcpChild::initialize`、
`peri-acp-types/src/peri_caps.rs` 的 `PeriCaps::token_stats` 与 `usage_coverage`）。

- 有 token 的观测帧在 `_meta` 带数值与 `tokensReported=true`。
- 两个能力**同时**协商时，provider 未返回 usage 的调用才发 `tokensReported=false` 收据；
  只开 `peri.usageCoverage` 不改变 wire。
- 收据的 `used=0` / `size` 是 ACP 必填占位：`tokensReported=false` 时消费端必须忽略，
  不得当成 0 用量（`peri-acp/src/event/mapper.rs` 的 `map_event` 中 `LlmCallEnd { usage: None }`
  分支）。

### 6.5 多会话增量观察

跨会话轮询时，四类读取各有边界：

- `sessions.list`：`after` 是上一页末项的 `logicalId`（排他），排序键是 `logicalId` 而非
  时间；默认 `desc`，`limit` 1..=500。响应恒带
  `{object,data,has_more,hasMore,nextCursor}`，`nextCursor` 字段始终存在、末页为 `null`；
  **以 `has_more` 判停**（`peri-swarm/src/service/mod.rs` 的 `list_sessions_from_store`）。
  `usage` 恒为 `null`。游标只保证按 id 的集合遍历：并发新建的会话可能落在已翻过的区间，
  需要新一轮全量扫描，不能把一次翻页当作时间线。
- 每会话 `turns.list`：`after` 必须是本会话的 turn id（排他），每项带 `usage`；默认 `desc`。
- `items`：`data` 是官方投影，`items` 是原始行；完整原始遍历用响应体 `nextCursor`
  （页尾条目的最大 `seq`，末页 `null`），`after` 接受十进制 `seq` 或 `itim_` item id
  （`peri-swarm/src/domain/item.rs` 的 `ItemPage`、`peri-swarm/src/service/official_items.rs`）。
- `events`：`afterSeq` / `after` / `Last-Event-ID` 任一出现即回放（含 `0`）；全缺为 Tail。
  `gap` 后流结束，用最后处理的**持久 item** `seq` 重连；实时 delta、`turn` 与官方帧不推进
  游标。终态帧可能不补发，收尾用 `turns.retrieve`（§4.2、§4.3）。

多个会话并发观察的建议：

1. 每会话一条独立订阅；不要用一个流覆盖多个会话。6 个以上在途会话时按会话分别限速与重连。
2. 每会话持久化自己的游标（例如 JSON 文件 `{"<logicalId>": {"lastSeq": N}}`），断流只重连
   该会话的 `afterSeq`。
3. 推进进度只用持久 item 的 `seq`。心跳的 `lastItemSeq` 是会话当前 `MAX(seq)`，不是本流
   已投递位置，也不代表模型在流式输出。
4. 去重键用 `(logicalId, turn.id, item.id)` 与持久 `seq`；实时 delta 与持久行可能交错，
   不要按 delta 数量推算进度。
5. 列表增量不能替代逐会话读取：`sessions.list` 不返回活 turn，终态只在 `turns`。

## 7. 会话状态、恢复与关联

本章回答三个接入问题：读取到的 `in_progress` 是否代表执行者还活着；允许哪些恢复动作；
同一输入会不会再次触发模型调用。相关缺陷跟踪：
[#730](https://github.com/KonghaYao/peri/issues/730)（读取侧存活不可判）、
[#731](https://github.com/KonghaYao/peri/issues/731)（`202` 后未投递）、
[#732](https://github.com/KonghaYao/peri/issues/732)（终态写失败留下永久 open turn）。

### 7.1 `state` 与 `status` 从哪里派生

- 持久 `state` 是 `swarm_sessions.state`（`creating` / `idle` / `running` / `recovering` /
  `stopped` / `failed` 与 Vault 专用值）。公开 `status` 是派生值
  （`peri-swarm/src/domain/session.rs` 的 `SessionStatus::project`）：
  `requires_action`（当前待审批）优先；否则「有活 turn 槽」或「存在持久 open Turn（含
  `waiting`）」或「`state=running`」为 `in_progress`；`state=failed` 为 `failed`；其余（含
  `creating` / `recovering` / `stopped`）为 `idle`。
- turn 槽只在 `sessions.retrieve` 投影（`peri-swarm/src/actor/service.rs` 的 `view_by_id`
  读取运行时 `turn`）。`sessions.list` 永远 `turn: null`，只根据持久行叠加「ACP 正在恢复」
  与当前审批（`peri-swarm/src/service/production.rs` 的 `list_sessions`）。Mini 与 Cluster
  同一规则：只探测 `state ∈ {running, recovering}` 的行、单页最多 32 行；探测失败（无活宿主、
  actor 不可达）按无叠加处理，整页仍成功返回。`retrieve` 仍是权威读取。
- 普通 turn 在[受理](../../peri-swarm/src/actor/service/commit.rs)时写入一行 `swarm_turns(status=queued)`。
  [执行者](../../peri-swarm/src/actor/service/turn_job.rs)先以 `swarm_claim_turn` 将同一行提升为
  `in_progress`，再发布执行槽并调用 `begin_turn`。`turns.list` 因此能区分
  “已受理、未开始”（`queued`）与“执行中”（`in_progress`）。
- 终态写入成功后才把会话置 `idle` / `failed`（`publish_terminal_turn`）。终态 upsert 失败会做
  3 次短退避重试；仍失败则保留待写终态并在下一次读取、取消或新输入时重试（#732）。重试成功
  前 `turns` 仍显示 open，也不会广播未落库的终态；恢复后以 `turns.retrieve` 为准。
- 反过来，崩溃也可能让会话行先被重置而 turn 行仍 open，所以 `swarm_has_open_turn` 不能由
  `state` 代替（`peri-swarm/src/store/mod.rs`）。
- **读取会按状态分流结算无主的 open turn**：`sessions.retrieve`、`turns.list` / `turns.retrieve` 在
  “本进程有 runtime、但活 turn 槽与内存 turn 都为空”时，经 `settle_ownerless_turns` /
  `TurnTransition` 只把 `queued` 置 `failed`（错误 `{code:"internal_error", message:"the host exited before the turn reached a terminal"}`），
  把 `in_progress` 规范为 `waiting`，`waiting` 保持，并把 `running` 会话行置 `idle`；随后重建
  持久 waiting Turn 的内存 owner（`rehydrate_open_turn`），使 open Turn 仍阻塞准入。存在 open
  Turn 时 `sessions.retrieve/list` 的 `status` 仍投影 `in_progress`，`turns.retrieve` 返回
  `waiting`、`completed_at=null`、`error=null` 并保留 `started_at` / `usage`；等待期不产生新的
  官方 Turn 事件，终态延后。正在执行的 turn 有槽或有内存 turn，不会被误结算
  （`peri-swarm/src/actor/service/lifecycle.rs` 的 `reconcile_ownerless_turns`）。
- **单进程 Mini 在启动时按同一分流结算上一宿主留下的 turn**：开始服务前扫描 `state=running`
  或存在 open turn 的普通会话（跳过 Vault）；若没有已启动的 open Turn，先用
  `settle_lost_root` 收敛无待处理工作的 `work_state`；随后 `settle_ownerless_turns` 只把
  `queued` 置 `failed`、把 `in_progress` 规范为 `waiting`、`waiting` 保持，会话行置 `idle`
  （`settle_ownerless_sessions`，只在 Mini 路径调用）。因此重启后的首次读取不再把已启动 Turn
  一律显示为 failed：存在 open Turn 时公开 `status` 仍为 `in_progress`，`turns.retrieve` 返回
  `waiting`（#730）。
- **优雅退出也会结算**：`run_mini` 在停止 ACP host 后有界等待在途 turn 写终态，先重试已保留的
  待写终态（真实结果优先），仍未结束的按 `host_exited` 走同一分流（`queued` → `failed`，
  `in_progress` → `waiting`，`waiting` 保持），再关库（`shutdown_all_and_settle`）；状态库可写时，
  干净 SIGTERM 不留下 `running` 会话行，未结算的已启动 Turn 保持 `waiting`（公开 `status` 因
  open Turn 仍投影 `in_progress`，#730）。结算写受 store 预算约束，存储阻塞时退出可能超时且
  残留 open 行，由下次启动结算兜底（`deploy/peri-swarm-mini/README.md`）。
- **`session.error`**：`status=failed` 的会话投影最近一次 `failed` turn 的 `message`：控制字符
  **替换为空格**（不是去掉），再截断到 512 字符。投影文本的内容与 `turns.list` 的
  `turn.error.message` 相同，但控制字符已被替换、长度被截断（`turns.list` 返回未截断原文）；
  除此之外不做额外脱敏；`sessions.list` 也会返回该字段，因此
  provider 错误原文的可见范围从单 turn 扩大到会话列表。非 failed 会话仍为 `null`。
  `sessions.list` 同样投影（只对 failed 行做一次单行查询）。
- Cluster / Rivet 的 actor 语义不变：启动扫描只在 `run_mini` 调用；读取结算要求本进程拥有该
  runtime（活槽与内存 turn 为空是所有权证明）。

结算分流为现行：`settle_interrupted_turn`、读取侧 `reconcile_ownerless_turns`、Mini 启动
`settle_ownerless_sessions` 与 retirement 关停结算均按同一规则处理——只把 `queued` 置
`failed`（#731），把无主 `in_progress` 规范为 `waiting`，`waiting` 保持；恢复失败、阻断或根无
可恢复工作才写 `failed`。存在 open Turn（含 `waiting`）时 `sessions.retrieve/list` 的
`status` 仍投影 `in_progress`（`requires_action` 优先）；`turns.retrieve` 对等待期返回
`status="waiting"`、`completed_at=null`、`error=null`，保留 `started_at` 与已累计 `usage`。

### 7.2 唯一活执行信号与调用方判定表

`sessions.retrieve` 的 `turn: {requestId, startedAt}` 是 Peri 扩展字段，也是公开 API 中
**唯一**的活执行信号：非空表示本进程已为该 turn 写入执行槽
（`peri-swarm/src/actor/service/turn_job.rs` 的 `TurnJob::execute`）。它不在官方 `AgentSession` 类型里，
TypeScript 调用方需要类型扩展（见 §7.6 与 `examples/swarm-mini-ops`）。

| 观察 | 含义 | 建议动作 |
| --- | --- | --- |
| `in_progress` + `turn.requestId` 非空 | 本进程正在执行该 turn | 等待；不要重投同键，也不要并发发新输入 |
| `in_progress` + `turn` 为空 | 没有本进程的活 Attempt：可能是 `waiting`（含恢复中 overlay）、终态写重试或无主 open Turn 待读侧结算 | 读 `turns.retrieve`：`waiting` 时等待自动续跑或显式 steer，普通新输入 409；无 live host 的 update/delete/cancel 为 502（见 §7.3） |
| `turns.list` 有 `queued` 行 | 已受理、尚未开始执行（含接受后宿主退出） | 等待；宿主已退出时用**新键**恢复，旧行会被置 `failed` |
| `idle` / `failed` + `turns.list` 仍有 open turn | 终态未落库或旧写者丢失（#732） | `sessions.retrieve` / `turns.retrieve` 会重试待写终态并按分流结算无主 turn（`queued`→`failed`、`in_progress`→`waiting`、`waiting` 保持）；以结算后的 `turns.retrieve` 为准 |
| `failed` | `session.error` 有最近一次失败 turn 的 message（有界）；细节仍看 `turn.error` | 按错误码处理；不要重投同键 |
| `idle` + `queued` turn + `turn=null` | 可能处于预留和执行之间，仅凭这次读取不能判定宿主退出 | 先等待并复查；确认旧执行者已退出后再按 §7.3 恢复 |

- 重启后 `turn` 为 `null`；但「首个模型调用完成前」的活 turn 也可能为 `null`。**不能只凭
  `turn == null` 判死**。
- 没有 liveness 字段或端点：`GET /healthz` 只证明进程；`state` 是持久值，不是存活证明；
  也没有 `/readyz` 或能力端点。
- SSE 心跳只证明订阅连接活着：默认 15 s 一次，载荷 `lastItemSeq` 是会话当前 `MAX(seq)`，
  模型思考与流式期间都不变化；死会话也会持续心跳。不要用 `lastItemSeq` 判断思考或流式是否
  在推进。
- 没有 per-turn 墙钟。普通 prompt 等待终态的安全上限是 1800 s
  （`peri-swarm/src/actor/service.rs` 的 `ATTEMPT_REPLY_TERMINAL_TIMEOUT`），steer 续跑为
  300 s；它们是每次 Attempt / steer 等待终态的上限，不是 Turn 墙钟（`waiting` 可长期存在，只能由取消、恢复失败等退出）。超时只把当前 Swarm turn 置 failed，不向 ACP 发 cancel，模型仍可能继续运行与计费。
- 客户端自己的超时阈值只能得出「未知」，不能当作服务端终态；判定终态必须读 `turns`。

### 7.3 恢复动作：区分旧预留结算和新输入

[写入口](../../peri-swarm/src/actor/service/api.rs)在查重前先尝试[结算旧预留](../../peri-swarm/src/actor/service/activation.rs)。非 Vault 会话无活动宿主、受管任务和待移交工作时，一次最多扫描 200 行，将未领取的旧预留与对应收据置为 failed。同键也可能触发结算，但不会因此唤醒 ACP 补跑；只读查询不做这项清理。

普通用户输入同键重试在 `ensure_live` 之前检查收据，不触发恢复、也不重新执行。
可重放的输入返回 `202 existing`；失败收据或已不在途且无有效预留的 `accepted` 收据
按 §5.1 返回 `503 queue_unavailable`。若需要重新执行，两种情况都须换新键。

用**新的 `Idempotency-Key`**（或原生提交的新 `inputId`）向同一 `logicalId` 提交一次用户
输入。对失去宿主且仍有未结回合的普通会话，`ensure_live` 选择 `SessionEntry::Interrupted`
（`peri-swarm/src/actor/service/host.rs`、`peri-swarm/src/actor/runtime/host_open.rs`）：

1. 结算 Peri `work_state`（`settle_work_state_after_turn`；durable EnsureProcessing MQ
   保留工作态）。
2. 按状态分流结算该 `logicalId` 遗留的 open Turn（`settle_interrupted_turn` 与
   `settle_ownerless_turns`）：`queued` 行置 `failed`，错误固定为
   `{code:"internal_error", message:"the turn was interrupted before it reached a terminal"}`
   （#731，从未执行）；`in_progress` 行规范为 `waiting`，保留 `created_at` / `started_at` /
   `usage`；`waiting` 保持；会话行置 `idle`。等待期不产生新的官方 Turn 事件，终态延后。
3. ACP 用 `session/resume`（省略 `replayFrom`）附着持久 root。`recovery.recovered` 包含根时
   原 Turn 保持 `waiting`，恢复续跑（`runKind="continuation"`）作为原 Turn 的下一 Attempt 被
   采纳，Attempt 结束的 `pendingContinuation` 决定继续等待或写入终态；恢复失败、执行被阻断、
   根出现在 `failures` / `skipped` 或无可恢复工作才把原 Turn 置 `failed`（保留 `started_at` /
   `usage` 与稳定恢复原因分类，阻断保留既有 502/上游错误语义）。
4. 新 Turn 由新 `inputId` 派生（`turn_input_<inputId>`），与旧 Turn **没有** parent/attempt
   字段；原 Turn 终态后才准入新 Turn。无 live host 期间只读 `turns.retrieve` 返回 `waiting`，
   `update` / `delete` / `cancel` 返回 `502 session_resume_required`；有 live host 且原 Turn 仍
   open 时普通新输入返回 `409 turn_in_progress`，显式 steer 作为同 Turn 下一 Attempt。无
   per-Turn 墙钟。

恢复后的事实：

- 已落库 item 保留：user item、已 flush 的 assistant item 都不会被覆盖。未 flush 的流式
  文本（内存中的 delta）丢失。
- 旧 turn 处于 `waiting` 或已被结算为 `failed` 都**不代表没有答案**：assistant item 可能已完整落库。先读 `items` 再决定
  是否重问，避免重复付费调用。
- 接受后、turn 开始前崩溃：`202` 已写入 `queued` turn 预留与 user item，但模型从未收到；
  恢复把该行置 `failed`。若收据仍是 `accepted` 且原提交已不在途，同键重试返回 `503 queue_unavailable`（`details.operation=replay_failed_input`），不会补执行（#731）。
  要重试必须用新键。
- `session/resume` 可能先消费 durable EnsureProcessing MQ，产生没有 Swarm turn 的模型调用；
  其输出以恢复行 flush（`finish_recovered_root`）。
- 边界：`work_state` 或旧 turn 结算写失败时整个恢复失败，输入不被受理并得到 502；
  MQ 恢复期间若 5 s 内拿不到 terminal，新输入得到 `409 turn_in_progress`，此时收据尚未写入，
  同键重试是安全的。
- `sessions.update` / `sessions.delete` / 无 live runtime 的 cancel 在「持久 turn 仍开放且无
  所有权证明」时返回 `502 session_resume_required`。本进程持有 runtime 时，这三个入口会先
  重试待写终态并结算无主 open turn（#732；`queued` → `failed`、`in_progress` → `waiting`、`waiting` 保持）；重启后的 Mini 已在启动时按同一分流结算上一宿主的 turn
  （#730）。只有在没有 runtime、无法证明“无人执行”时（例如 Cluster 中 actor 已被卸载）才需要
  按本节用新键恢复。

### 7.4 哪些情形会重复模型调用

| 情形 | 是否执行 | 说明 |
| --- | --- | --- |
| 官方 `events` 信封未带 `Idempotency-Key` | **会** | 服务端每次生成一次性 `inputId`，重试即重复输入、重复 turn、重复调用 |
| 同键、同内容 | 不会 | 可重放的收据返回 `202 existing`；失败收据和 §5.1 的失效预留返回 `503 queue_unavailable` |
| 同键、异内容 | 不会 | `409 input_conflict`，在写回执前失败 |
| 重启后同键 | 不会 | 同样按 §5.1 查收据，**不会恢复**会话 |
| 同会话、同正文、新键 | **会** | 没有正文去重：新 user item + 新 turn + 新调用 |
| 新会话、同正文或同键 | **会** | 输入键按 `logicalId` 作用域派生，跨会话不去重 |
| 新键恢复（§7.3） | 旧轮不再执行 | 但旧轮可能已产生部分模型调用（含已落库答案） |
| `session/resume` 消费 durable MQ | **会** | 可能产生没有 Swarm turn 的调用 |
| 终态超时（1800 s / 300 s） | 可能仍在跑 | Swarm 侧 failed，ACP 未取消；调用方重试会再加一次调用 |

`waiting` 期无 live Attempt，`sessions.retrieve` 的 `turn` 槽为空但会话 `status` 仍为 `in_progress`（存在 open Turn）；`turns.retrieve` 返回 `status="waiting"`、`completed_at=null`、`error=null`。Turn 终态延后到最后一次 Attempt 结算且 `pendingContinuation=false`；`usage` 跨所有已采纳 Attempt 累计（含自动续跑与恢复续跑），等待期与未采纳的并发执行不计入；取消后迟到的后台结果按无 Turn 独立 Attempt，不重开原 Turn、不计原 Turn 用量。恢复续跑作为原 Turn 的下一 Attempt；等待期不产生新的官方 Turn 事件。

### 7.5 关联字段与重投对照

| 维度 | 字段 | 读取位置 | 说明 |
| --- | --- | --- | --- |
| 逻辑任务 | `logicalId`、`metadata` | create / `sessions.retrieve` / `sessions.list?metadata[k]=v` | `metadata` 的值必须是字符串；没有 first-class `taskId` |
| 物理会话 | `rootSessionId` | `sessions.retrieve`、create 响应、创建恢复 502 的 `details` | 服务端分配，只读 |
| turn | `turn.id` | `turns.list` / `turns.retrieve` / SSE | 事件输入为 `turn_input_<inputId>`；普通 HTTP create 首轮使用内部输入键 `initial:<rootSessionId>` 派生稳定 ID，公开用户 payload 不带该键；以返回的 turn ID 为准 |
| 输入键 | `inputId`（`Idempotency-Key`） | `202` 回执；item `payload.inputId`；`data[].id = itim_input_<inputId>` | 非 UUID 键经 `UUIDv5(logicalId + key)` 派生，按会话作用域；没有公开的收据读接口 |
| 尝试序号 / 来源 / 原因 / 父 turn | 无 | — | 只能由调用方写进 `metadata`（字符串）并自建账本 |
| 用量 | `usage.request_id`、`request_ids`、`model_calls`、`calls`、`coverage` | `turns.retrieve` / `turns.list` | 完成的 turn 可精确关联 provider request id；失败的 turn `usage` 可能为 `null` |
| 错误 | `turn.error = {code, message}` | `turns.retrieve` | `session.error` 在 `status=failed` 时投影最近一次 failed turn 的 message（控制字符替换为空格、512 字符上限） |

`turns.*` 字段集合不变，不新增 Attempt 列表、序号、等待原因或 pending 计数；`waiting` 复用既有 `status` 字段；Q1 方案 A 的 `_meta.peri.pendingContinuation` 属 ACP 会话级扩展，不是 Turns 字段或 HTTP 字段。`usage` 在 `waiting` 期间保留已累计值，`completed_at` 只在最终终态写入。不新增表/列/索引/字段，无 DDL，`SWARM_STATE_CONTRACT` 保持 `peri.swarm.postgres/v1`。

同键 / 新键 / 新会话对照：

| 操作 | 结果 |
| --- | --- |
| 同 `logicalId`、同键、同正文 | 可重放时 `202 existing`，失败收据或 §5.1 的失效预留返回 `503 queue_unavailable`；都不新增 item / turn，也不调用模型 |
| 同 `logicalId`、同键、异正文 | `409 input_conflict`（`details.inputId`）；不执行 |
| 同 `logicalId`、新键、同正文 | `202 inserted`；新 user item + 新 turn + 新模型调用 |
| 新 `logicalId`、同正文或同键 | 照常执行；服务端不跨会话去重 |

调用方必须自己声明逻辑任务、尝试序号、来源与原因（`metadata` 值必须是字符串），并维护
客户端账本；**不得按正文相同自动判定重复**。重启后收据不可查询，公开可追溯点只有 item 的
`payload.inputId` 与 `itim_input_<inputId>` 身份。

### 7.6 TypeScript 调用方的类型扩展

官方 `openai@7.60.0` 的 `AgentSession` 不包含 `state`、`rootSessionId`、`lastItemSeq`、
`turn`。运行时这些字段存在，调用方需要本地类型扩展；`events.create` 的返回类型是 `void`，
要读 `202` 收据必须调用 `.asResponse()`。可运行示例见
[`examples/swarm-mini-ops`](../../examples/swarm-mini-ops/README.md)。

## 8. MCP 工具声明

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

### 8.1 `transport`

- `{type:"http", server_url, headers?, authorization?}` 是官方形状
  （`peri-swarm/src/http/request/mcp.rs` 的 `OfficialTransport` / `official_transport`）。
- `authorization` 没有认证 scheme 前缀时补 `Bearer `；`Bearer …` / `Basic …` 原样保留。
  已显式提供 `Authorization` 头时不重复写入。
- 平铺 `server_url` / `headers` 是 **deprecated alias**；与 `transport` 同时给出且 URL 不一致
  返回 `400 invalid_input`。
- headers 支持对象与 `[{name,value}]` 数组，按 name 稳定排序后存储。

### 8.2 `require_approval`

- 取值：字符串 `"never"` / `"always"`，或对象 `{always, never, default}`
  （`peri-swarm/src/domain/approval.rs` 的 `ApprovalPolicy`）。
- 对象中未命中且无 `default` 的工具按 **always** 处理（fail-closed）；无法解释的形状同样按
  `always`，不会降级为「无需审批」（`ApprovalPolicy::requires_approval`）。
- 只有声明的 MCP 绑定会产生 MCP 审批。根会话主动提问也会触发 `requires_action`，请根据待办的 `type` 选择回答方式（见 §5.4）。
- `deny` / `cancel` 只结算当前工具调用，不结束 turn。

### 8.3 `defer_loading`（Peri 扩展）

server 级布尔：`false` → 该 server 全部工具 direct；缺省或 `true` → deferred；`null` 或非布尔
→ `400 invalid_input`（`peri-swarm/src/http/request/mcp.rs` 的 `normalize_tool` 对
`defer_loading` 的校验）。外部 MCP 的 direct 工具仍使用 `mcp__{label}__{tool}` 名称，
不会改名为裸工具名。

`defer_loading:false` 依赖 server 已连接：池在后台完成 `initialize` / `tools/list`，连接完成前
的首轮 Reason 可能看不到这些工具，下一轮自动出现。

### 8.4 `allowed_tools`（收窄，不是授权）

形状与解析的唯一权威是 `peri-acp-types/src/mcp_tool_policy.rs` 的 `ToolAllowlist::parse`；HTTP
校验、ACP `_meta` 消费与桥接准入都调用同一解析器。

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
  同一会话 attach/恢复保持幂等（`peri-swarm/src/actor/runtime.rs` 的 `forwarded_allowed_tools`）。
- 模型可见名**按来源**区分：外部 MCP server 的工具是 `mcp__{label}__{tool}`（`defer_loading:false`
  的 declared-direct 也不改名）；内部 workspace / builtin direct 工具沿用原始工具名
  （`full_name = tool_name`，如 `Read`、`Bash`），不加 `mcp__` 前缀
  （`peri-middlewares/src/mcp/tool_bridge.rs` 的 `with_system_direct`、
  `with_declared_direct` 与 `build_bridges` 的分支）。内部 workspace MCP 固定 server 名
  `workspace`，不携带 `allowed_tools` / `require_approval`
  （`peri-swarm/src/actor/runtime.rs` 的 `workspace_mcp_entry`）。
- 更新 `agent.tools` 会重启 host，下一次交互按新声明重建策略，不会在 turn 之间放宽。

### 8.5 权限的声明面与生效面

会话读取里的 `agent.tools` 是**声明**，不是已生效权限。没有能力查询端点，也没有
`/v1/agents/capabilities` 之类的路由；调用方只能从部署事实与声明推导生效面：

- **部署策略**由启动模式确定。Mini 允许内置能力、stdio MCP、Cron、插件及 settings hooks，Cluster 关闭这五类来源。两者共用会话冻结策略，按关闭集的并集收窄。Mini 的 `type=none` 使用会话 cwd。托管会话通过绑定的远端 workspace 使用文件与终端。网关按 `Bypass` 运行，只有显式声明的 MCP 绑定进入工具审批。HTTP API 不能声明 stdio 命令或提高部署权限。
- **读模型只投影一部分**：`allowed_tools` 只在历史字符串数组形状下回显，过滤对象形状投影为
  `null`（`peri-swarm/src/domain/session_agent.rs` 的 `SessionAgentToolResource`）。
  `require_approval`、`defer_loading`、`headers`、`authorization` 与
  `environment.network` 不在会话读模型中；`transport` 只回显去掉 userinfo、query 与
  fragment 的 `server_url`。
- **`state` 不是存活或生效证明**：它只是持久会话状态（§7.1）。
- **可构造性证明**：`agent.tools: []`（或省略）、`environment.type: none` 且部署未配置
  artifact 后端时，会话没有 workspace MCP、没有调用方声明的 server，也不注入
  `swarm_artifacts`；`session/new` 的 `mcpServers` 键被整体省略。再叠加部署闭包，可执行
  工具集为**空**。配置了 artifact 后端时网关仍只注入内部 `swarm_artifacts`（工具可见性见 §8.6）。`allowed_tools: []` 是 server 级 deny-all：server
  仍连接、仍发现，但没有可执行工具（§8.4）。
- **拒绝原因只在写路径可见**：部署不支持的官方字段（`multi_agent.enabled`、
  `reasoning`、`service_tier`、`text`、`compaction.async`、`experimental.time_awareness`）
  在 create / update 时返回 `422 unsupported_contract`，`details` 为
  `{param, supported:false, reason}`（`peri-swarm/src/domain/error.rs` 的
  `unsupported_contract_field`、`peri-swarm/src/service/agents.rs` 的
  `ensure_agent_config_applicable`）。读取侧不会重放这些原因。

### 8.6 内部保留 MCP：`swarm_artifacts`

- 只有在部署配置了 artifact 后端（`PERI_SWARM_ARTIFACT_BACKEND`）、能取到网关自身的
  internal base URL 与由部署 API key 派生的签名密钥时，网关才在每次 `session/new` 与
  `session/resume` 注入内部 server `swarm_artifacts`（HTTP，`/v1/internal/artifacts/mcp`，
  `Authorization: Bearer <按会话 token>`，§2.7.2）。它排在内部 workspace 之后、调用方声明
  之前。未配置 artifacts 时不注入；配置了 artifacts 但缺少签名密钥时记录 warn 并跳过注入。
- 它不是 `peri` 内置 capability（见[内置 MCP 路由](../design/23-mcp-builtin-routing.md)），
  也不能由调用方声明。`tools[].server_label` / `agent.tools[].server_label` 的保留名为
  `workspace`、`peri`、`swarm_artifacts`（ASCII 大小写不敏感）：命中任一返回
  `409 identity_conflict`，`details` 为 `{field:"<声明路径>.server_label", serverLabel,
  reason:"reserved_server_label"}`；仅相似名（如 `swarm_artifacts_backup`）可用
  （`peri-swarm/src/service/agents.rs`、`peri-swarm/src/http/request/mcp.rs`）。
- 当前 Swarm 发送普通 HTTP 条目。仅识别 `workspace` 的 ACP 会将其作为普通延迟加载的 MCP，
  工具名为 `mcp__swarm_artifacts__upload_artifact`。要直接调用裸名 `upload_artifact`，
  应配套部署支持该 system MCP 的 ACP（[PR #808](https://github.com/KonghaYao/peri/pull/808)）。
- 恢复时跳过旧会话中与 `swarm_artifacts` 同名的调用方声明（含大小写变体），记录告警，
  保留数据库原值及其他声明。需要继续使用该外部服务时，请换名后更新会话工具配置。
- 令牌剩余有效期不足一小时或已到期时，下次交互会尝试重建空闲宿主并重新签发。
  已运行的 turn、审批及后台任务会推迟替换。Mini 的定时任务活跃或状态无法确认时也会推迟。
  已在到期前通过认证的上传可以继续。延期期间使用过期令牌发起的新请求会收到 `401`，
  包括在途任务和新轮次发起的请求，直到宿主重新挂载。
  Vault 宿主换代需要先确认旧宿主和沙箱停止，无法确认时会阻止本次交互。

## 9. 错误与重试

| `code` | HTTP | 何时出现 | 正确处理 |
| --- | --- | --- | --- |
| `unauthorized` | 401 | Bearer 缺失/不匹配 | 修正密钥；不要重试 |
| `unsupported_contract` | 409 | `x-peri-swarm-expect` 不匹配 | 对齐契约版本 |
| `unsupported_beta` | 400 | `OpenAI-Beta` 缺失/重复/值错（Vault 或显式出现） | 发唯一一个 `agents=v1` |
| `unknown_agent` | 404 | 会话或保存的 Agent 不存在 | 不要重试；重新创建 |
| `identity_conflict` | 409 | attach 的 `instructions` / `tools` 与冻结快照不同，或保存 Agent 的 `agent` 字段不同 | 改回快照值，或换新 `logicalId` |
| `model_not_supported` | 400 | attach 请求的 `model` 与已冻结快照不同，或与 actor 的部署模型不同（`details` 为 `{configured, requested}`） | 用快照/部署模型；不要靠重试换 model |
| `agent_error` | 502 | 子宿主装配找不到可解析的 provider；`details.reason` 为 `unknown_profile_slot` 时还带 `activeAlias` / `validSlots` | 修正 profile 槽或 `active_alias`，再用同一 `logicalId` 重试 |
| `turn_in_progress` | 409 | 已有 turn 占位 | 等终态或取消；不要并发重发 |
| `input_conflict` | 409 | 同 `inputId`/键、不同内容 | 复用原内容或换新键 |
| `conflicting_cursor` | 400 | `afterSeq` / `after` / `Last-Event-ID` 不等 | 统一游标 |
| `items_scan_limit` | 422 | items 扫描预算耗尽 | 缩小 `limit` 或换 `after` |
| `unsupported_tool` | 422 | 非 MCP 工具或非 `http` transport | 改为 HTTP MCP |
| `invalid_input` / `invalid_query` / `unknown_field` | 400 | 字段形状、字段级超限或未知键 | 按 `details.field` 修正 |
| `request_too_large` | 413 | **普通路由**整个 body 超过 8 MiB；内部 artifacts MCP body 超过 1 MiB；artifacts 上传超过上限（`upload_artifact` 工具错误时 HTTP 仍为 `200`，见 §2.7.2） | 拆分请求或调整上限 |
| `body_too_large` | 413 | **Vault 路由** body 超过 256 KiB（Vault 信封） | 拆分请求 |
| `query_too_large` | 414 | Vault 请求目标超过 16 KiB（Vault 信封） | 缩短 path + query |
| `unknown_required_action` | 404 | 审批 `request_id` 不是本会话当前可答复的动作 | 重新 `sessions.retrieve` 取当前 `required_actions` |
| `required_action_settled` | 409 | 审批已结算：`details.reason` ∈ `answered` / `expired` / `turn_ended` / `actor_lost`（并发在途为 `delivering`） | 不再答复；重新读取待办 |
| `rate_limited` | 429 | **仅** `/v1/chat/completions` 直通：上游模型网关返回 429，网关原样映射并透传 `Retry-After` | 按 `Retry-After` 退避；网关自身没有限流 |
| `upstream_unavailable` | 502 | 上游/宿主不可用；通常 `details.operation` 指明操作；审批送达失败只提供 `details.requestId`。`session_resume_required` 表示持久 turn 仍开放，且当前调用方没有 runtime 能证明它无主（有 runtime 时先结算）。`local_stop_unconfirmed` 表示宿主停止未确认，该代次保留阻断依据（`details.report` 为稳定原因）；重试同一命令仍得到 502，直到确认关闭或删除证明，不要换键另起执行者 | 不要盲重试；先看 `details.operation`，存在则按它处理（见下） |
| `passthrough_disabled` | 404 | 直通未开启 | 不要重试；改用 Agents 路由 |
| `registry_unavailable` | 503 | 注册表未接线 | 等待部署修复 |
| `queue_unavailable` | 503 | 输入未进入会话队列：收据或 turn 预留守卫写库失败（`details.operation` 为 `put_input` / `reserve_turn`）、宿主入队 RPC 失败（`session/input/snapshot` / `enqueue` / `dispatch`）、失败收据的同键重放（`details.operation=replay_failed_input`），或取消首投未送达（`details.operation=session/cancel`，只受理不写收据，**无** `receipt`）。Mini 冷键初始化准入饱和/超时为 `local_attach_admission`（`reason=local_admission_saturated` / `local_admission_timeout`），等待旧代关闭超时为 `local_generation_closing`（`reason=generation_closing_timeout`），两者都可重试。预留失败与失败重放带 `inputId` 和 `receipt=failed` | 按 `details.receipt` 判断：`failed` 表示该输入永久失败，必须换新键；无 `receipt` 的取消首投失败可原键重试 |
| `cancel_redelivery_failed` | 503 | 同键重放已受理的取消，但这次重投仍未送达宿主。收据已存在（`details.receipt=accepted`），取消可能已生效、turn 可能仍在运行 | 原键重试（重投成功返回 `202 existing`）；换键会另起一条取消输入，不会复用已写的收据 |
| `required_action_settlement_failed` | 503 | 审批结算写库失败 | 原键重试 |
| `sandbox_bridge_unavailable` | 503 | 沙箱服务缺失/不可达 | 先核环境状态再重试 |
| `unknown_artifact` | 404 | 本会话不存在该 artifact（含已删除、属于其他会话） | 不要重试；核对会话与 artifact id |
| `artifact_conflict` | 409 | 同一会话的 `idempotency_key` 被不同定义或内容复用（仅 `upload_artifact` 工具错误） | 换新键，或保持定义与内容一致 |
| `storage_unavailable` | 503 | artifacts 未配置，或 blob 缺失/存储失败/超时（四条 REST 路由与 `upload_artifact`） | 检查 artifact 后端与 blob；不要靠重试掩盖缺失 blob |
| `invalid_range` | 416 | `GET .../content` 的 `Range` 不满足（越界、反向、多区间、重复头、非 `bytes`） | 改为单个合法字节区间或不带 `Range` |

Swarm HTTP 契约当前版本为 `2`：响应头 `x-peri-swarm-contract` 为 `2`；请求带 `x-peri-swarm-expect: 1` 返回 `409 unsupported_contract`（普通路由 `details` 为 `{received, supported}`，`supported` 为 `"2"`；Vault 路由继续用 Vault 错误信封，`details` 为 `{}` 且不回显收到的头值）。不带 expect 头的 OpenAI 兼容客户端仍可连接但会观察到 D4 语义（`waiting`、终态延后、`usage` 归属扩大）；旧 `expect: 1` 客户端必须锁步升级。

重试要点：

- `202` 只是受理。重试用**同一**输入键：官方 `events` 消息用同一 `Idempotency-Key`，原生
  提交还可用同一 `inputId`；可重放的同内容返回原回执，失败收据和失效预留按 §5.1 报错，不补执行。
- `503 queue_unavailable` 不是一律可原键重试：`details.receipt=failed`（预留失败或失败收据
  重放）表示该输入永久失败、没有 turn 可补执行，必须换新键；未写收据的取消首投失败或准入前拒绝可以原键重试。
  结果不明先用原键核对，不要把超时当作已失败。
- `503 cancel_redelivery_failed` 是取消重投失败的特例：首次取消已写收据
  （`details.receipt=accepted`），本次重投没有送达宿主，取消未必未生效。原键重试即可；
  不要换键，也不要按 `queue_unavailable` 的 `receipt=failed` 处理。
- 未指定 `logicalId` 时，创建键可派生稳定身份。[普通 HTTP 首轮](../../peri-swarm/src/actor/service/turns.rs)使用独立的内部收据，重复 create 不能当作追问。已有历史的冷会话可能只返回原会话；追问要用 events 的新输入键。
- SSE 断流或 `gap` 后，用最后一个**持久 item** 的 `seq` 重连，不要按 delta 数量推算。
- 取消、删除、审批都是「先受理、后生效」的语义；以随后的读接口为准。
- `429 rate_limited` 只来自直通路由对上游 429 的映射（`peri-swarm/src/http/openai.rs` 的
  `normalize_gateway_failure`），不是网关自己的配额；上游的 400/413/422 映射为 `invalid_input`
  一族，其余失败才折叠为 `502 upstream_unavailable`。
- `502 upstream_unavailable` 不要按「同键重试」的直觉处理：先看 `details.operation`，存在则按它处理；
  审批送达 502 **没有** `operation`，`details` 只有 `requestId`
  （`peri-swarm/src/actor/service/turns.rs` 的 `respond_required_action`），只能按该 id 确认待办
  仍在、保持待办并稍后答复。创建恢复失败则按实际错误码和 `details` 处理（见 §10.1）。
  `session_resume_required` 来自 update / delete / cancel 在「无 runtime 可证明 turn 无主、
  但持久 turn 仍开放」时的拒绝（`peri-swarm/src/actor/service/api.rs`）。同一进程内的
  update / delete / cancel / 读取会先重试待写终态并结算可证明无主的 open turn（#732），
  Mini 重启时也会在服务前结算上一宿主的 turn（#730）；只有仍存在所有权疑问时才需要手工恢复：
  用**新的输入键**（新的 `Idempotency-Key` / 原生 `inputId`；同键重放会在 `accept_input`
  早于 `ensure_live` 返回旧回执，旧 turn 仍开放，不会触发恢复）向同一 `logicalId` 提交一次
  用户输入。该输入经 `ensure_live` 的 `SessionEntry::Interrupted` 分支恢复会话，并**开启一个新 turn**
  （`peri-swarm/src/actor/service/host.rs`；完整语义与副作用见 §7.3）；随后用
  `turns.retrieve` / `turns.list` 核对旧 turn 的持久终态。恢复前重复 update/delete 只会继续
  得到同一 502。
  其它带 `operation` 的 502（如 `sandbox_binding_changed`、`session_not_live`）
  同样先按操作定位事实，再决定是否重试。

## 10. Mini 与 Cluster 的部署差异

| 项 | Mini | Cluster |
| --- | --- | --- |
| 启动 | `mise -E mini run mini up`（先 `mise -E mini install --locked`）或手工 `peri-swarm --mini` | `docker compose up -d --build` |
| 会话执行 | 本机 `AcpSwarmService`，无 Rivet | 网关 + Rivet actor |
| 受理回执 | 进程内 `LocalHandoff` 登记后执行；`submit_input` 等终态 | actor action 返回“已移交”；`submit_input` 不等模型，终态走 SSE/`turns` |
| 订阅 | 进程内 hub，预订阅失败返回 503 JSON | actor `/events` 转发；actor 流异常以 `gap(transport)` 结束 |
| 状态库 | [PGX（PGBoxDB）](swarm-mini.md#数据库选择) 本地双库 | Compose PostgreSQL 18（会话库 + 状态库分离） |
| 入口 | 网关自身 `127.0.0.1:8080` | nginx，默认 `${PERI_SWARM_PORT:-8080}` |
| 沙箱 | `127.0.0.1:8081` | Compose 内网 `peri-sandbox:8081`，由 nginx 后的网关访问 |
| 遥测 | 默认无 OTLP；可用 `--no-default-features --features telemetry` 编入，与 Cluster 同一 `telemetry::init` | OpenObserve（OTLP/HTTP），`telemetry` feature |
| 配置预检 | `peri-swarm check-config --mini [--probe] [--json] [--compare <baseline>]`；只读结构校验，默认不触库 | `peri-swarm check-config [--mini\|--cluster] --probe --json`；同一命令可对比 Mini/Cluster 报告 |
| 入口文档 | [peri-swarm-mini](../../deploy/peri-swarm-mini/README.md) | [deploy/README.md](../../deploy/README.md) |

Cluster 的 Rivet engine 是 3.x、filesystem 存储、单节点，外部 engine 通过
`PERI_SWARM_RIVET_ENDPOINT` 接入且 `PERI_SWARM_RIVET_ENGINE_SPAWN=never`。状态库 schema 当前为
`SWARM_STATE_SCHEMA_VERSION=5`（`peri-swarm/src/store/postgres/schema.rs` 的
`SWARM_STATE_SCHEMA_VERSION`）：v5 在 v4 之上新增 `swarm_artifacts` 表与索引，已有 v1–v4 库
在事务内校验并迁移到 v5；同一 PostgreSQL 实例可承载两库，但 DSN 必须指向**不同数据库**。

`check-config` 是部署前预检，不是新的 HTTP/存活端点：它复用启动解析，报告
`report_version: 1`（`contract`、`build.features`、`capabilities`、`checks[]`、`unverified[]`），
默认不连接依赖；`--probe` 只读状态库当前 schema、会话库 `SELECT 1`、sandbox `/healthz`、
Rivet/OTLP TCP 与 Vault 握手。`--compare` 只比较 check id/status 与 capabilities，基线能力
消失才算 regression。字段、退出码与 Mini/Cluster 差异见
[peri-swarm 配置预检](../../peri-swarm/README.md#配置预检check-config)。

构建 feature：`rivet` 决定是否有 Cluster，`telemetry` 决定是否有 OTLP，`artifacts-s3` 决定是否
编入 S3 兼容的 artifact blob 后端；默认 `full = ["rivet", "telemetry"]`，其中 `rivet` 依赖
`artifacts-s3`，因此默认构建含 S3 后端。`--no-default-features` 的精简 Mini 构建仍编入 `fs`
artifact 后端，但配置 `PERI_SWARM_ARTIFACT_BACKEND=s3` 会在启动配置解析时拒绝。
`--mini` 在任何构建中都选 Mini 且不解析/探测 engine。
没有 `telemetry` 却设置了任一 `OTEL_EXPORTER_OTLP_*_ENDPOINT`（`OTEL_SDK_DISABLED` 不为
`true`）时进程拒绝启动，错误只列变量名。

### 10.1 Mini 的配置与 profile 预检

Mini 的模型配置沿用 `~/.peri/settings.json`，也可用 `PERI_SWARM_SETTINGS_JSON` 注入托管
Agent 的 settings。`PERI_SWARM_SETTINGS_PATH` 只被 OpenAI 直通读取，不影响托管 Agent 的
provider 解析。启动时只校验环境变量形状与 settings 是否是合法 JSON 文档，**不发送模型请求、
不探测路由**（`peri-swarm/src/bootstrap.rs` 的 `BootstrapConfig::from_env_map_for_mode`）。
provider/profile 的解析发生在配置加载与子宿主装配两处：前者对未知槽发 warn，后者严格解析并把
可判定原因放进 502 `details`。

- **profile 只有四个固定槽**：`fable` / `opus` / `sonnet` / `haiku`
  （`peri-config/src/app.rs` 的 `Profiles`）。未知槽名仍被 serde 忽略，但不再静默：配置加载
  会输出一条 warn，含 `ignored_slots`（被忽略的键名）与 `valid_slots`
  （`warn_unknown_profile_slots`，接入 `peri-config/src/assembly.rs` 的 `parse_settings`
  与 `peri-config/src/settings/config_source.rs` 的 `load_with_raw`）。文档照常接受，不要求
  用户迁移。
- **未知 alias 是可判定错误**：`active_alias` 或环境 `MODEL_TYPE` 指向未知槽时，
  `peri-config/src/provider.rs` 的 `try_resolve` / `try_resolve_for_alias` 返回
  `reason="unknown_profile_slot"`、`activeAlias` 与 `validSlots`（
  `ProviderError::failure_details`）。持久化边界的快照解析仍容忍该配置（只 warn，保存不会被
  永久阻塞），运行期宿主装配保持严格，所以失败会进入 502。
- **槽名不能推断实际供应商**：`profile.provider` 选择 `providers[]` 的 `id`，
  `provider.type` 决定协议，`profile.model` 决定上游模型字符串。例如 `sonnet` 槽完全可以
  指向 `id="codex-host"` 的 provider。
- **`/v1/models` 与 Managed Agents 共用 profile 解析**：开启直通时，模型列表不再用独立的
  map 解析器，而是经 `peri-swarm/src/config/profile_slots.rs` 读取同一份类型化
  `Profiles`。未知槽 warn 后被过滤，不会出现在 `/v1/models`；`POST /v1/chat/completions`
  对它返回 404 `model_not_found`。若 settings 只剩未知槽，直通启动失败并同时列出被忽略键与
  合法槽。`PERI_SWARM_SETTINGS_PATH` 与托管 Agent 的 settings 是两份来源时，仍需操作者保证
  内容一致；两边共用固定槽集合与未知槽过滤，但**直通仍要求每个已配置 profile 自带非空
  `provider` 与 `model`**（`peri-swarm/src/http/openai.rs`）：只靠
  `providers[].models.sonnet` 解析出模型、`profiles.sonnet` 没有 `model` 的配置，托管 Agent
  解析器接受，直通却以 `profile sonnet must name a model` 拒绝启动。因此两边的槽位和过滤规则
  相同，直通的可接受配置仍是子集。
- **健康/认证通过 ≠ 推理可用**：`/healthz` 是常量 `{"status":"ok"}`，Bearer 门禁只校验部署
  密钥；创建会话也不做网络探测（不可达路由仍返回 `201`）。首个 turn 才真正调用模型，默认
  10 次指数退避（单次上限 32 s，`peri-model/src/runtime/retry.rs` 的 `RetryConfig`），期间
  会话保持 `in_progress`；最终失败只报 “HTTP 502, retry exhausted…”，失败 turn 的
  `usage` 可能为 `null`。默认检查不发送付费请求；没有 `/readyz` 之类的探测端点，也没有
  可选的无付费预检。
- **建会话失败后的残留身份**：普通会话[先持久化身份再装配宿主](../../peri-swarm/src/actor/service/create.rs)。
  若在这两步之间失败，原行保留 `state=creating` 和 `rootSessionId`。先按[宿主错误](../../peri-swarm/src/actor/service/errors.rs)排查；
  例如 `502 agent_error` 的 `details.reason=unknown_profile_slot` 还会给出 `activeAlias`、`validSlots`。
  修正配置后以同一 `logicalId` 重试 create。通过身份核对后先 `session/resume`，
  只有恢复失败且[会话元数据明确不存在](../../peri-swarm/src/actor/runtime/host_open.rs)时才用原 root ID 创建。
  不要假定所有失败都返回同一种 `attach` / `spawn` 嵌套结构。已记录的首轮不会因此再次执行。

### 10.2 空闲退役、休眠与停止证明

- **Mini 默认 300 秒空闲退役**：最后一份活动释放后计时，`PERI_SWARM_SESSION_IDLE_SECS`
  调整秒数，`0` 关闭（保持进程退出前常驻）。冷读、列表、指标和健康检查**不**续期。
  提交与 turn 执行、可答复审批、已建立订阅、受管提交、恢复中的宿主、持久 `running` 行或
  open turn、宿主最后报告的后台任务、待答表单或 Vault 宿主任一存在都阻断退役。启用且仍有下次触发时间的 Cron、待交付及在途触发也会阻止退役。查询失败时保留宿主。
- 退役只关闭这一代的 ACP 宿主与转发通道，不写 session/turn 行；root、cwd、环境绑定、
  历史、游标与冻结配置保留。下一次输入按原身份重新附着（普通 `session/resume`，不走
  `SessionEntry::Interrupted`），不重放已持久化的工具或 item。公开 `state` 不新增 `sleeping`。
- 退役后再次读取是冷读：不启动 ACP，`sessions.retrieve` 的 `turn` 为空；订阅从游标回放
  持久 item。
- **停止未确认**：宿主关闭未得到停止证明时，Mini 的该代次保留阻断依据，后续命令返回
  `502 upstream_unavailable`，`details.operation=local_stop_unconfirmed`（含 `report`，
  不含宿主输出与凭据）。控制命令（cancel/审批/steer）不进入准入队列，但在同一阻断期间
  同样失败，不会转交给第二个执行者；只有确认关闭或删除证明后才允许新代。
- **Cluster 使用 Rivet 原生 300 秒 idle 与保活**，不运行第二套淘汰器。`on_sleep` 先让
  正在结束的 turn 离开 slot，再调用共享退役规则：静默代次按空闲关闭；仍有持有者（含
  Vault 专用宿主）时按宿主丢失强制关闭并结算，记录为 loss 而不是 idle。未确认的停止
  不会被报告为休眠成功（回调返回错误）；`on_destroy` 无法返回错误，但会以 error 级记录
  `logicalId`、`report` 与阻断计数，并保留未确认结局。回调本身不发布第二个执行者；
  同一进程内旧宿主 task 是否仍存活属于跨 activation 风险，需真实 engine 验收。

**Cluster 尚未验证的项目（不得读作已验收）**：

- 真实 Compose 网络下的跨容器可达性与故障切换；
- 多副本并发下的在途执行接管与跨机调度；
- 多租户隔离；
- Linux SRT 在完整集群链路上的行为；
- 真实第三方 MCP server（公网、鉴权、长连接）；
- 外部 Rivet engine 的活体验收（镜像 tag 需 pin，兼容性待实测）。

Mini 的边界见其 README：SRT 依赖宿主工具，Vault 仅在本机/契约测试范围内。

## 11. 限制与未验证项

**没有实现、不要依赖**：

- **CORS**：网关没有 CORS 层，浏览器跨域直连不可用；请走服务端代理。
- **TLS**：网关自身不终止 TLS，由外部 nginx/网关承担。
- **速率限制、配额、多租户隔离**：未实现；部署级 Bearer 即全部权限。
- **版本端点**：没有 `/version`；版本只有响应头 `x-peri-swarm-contract`。
- **`/usage` 路由**：不存在；用量按 §6 读取。
- **traces、outcome evaluations** 见 §2.2。
- **artifacts 上传 REST 路由**：官方 artifacts API 没有定义 upload；`POST .../artifacts`
  返回 `405 method_not_allowed`，不创建内容。上传只经模型侧注入的工具 `upload_artifact`
  完成（§2.7）。未配置 artifact 后端时四条 REST 路由 `503 storage_unavailable`，也不注入
  `swarm_artifacts`。
- **artifacts 的 TTL/GC 与内容编辑**：没有过期清理或 blob GC；`expires_at` 保留为列但恒为
  `null`，`DELETE` 只删元数据行，CAS blob 保留（可能被其他行共享）。删除会话按外键级联
  删除其元数据行，blob 不删除。
- **官方事件** 已声明 17/43，缺环境、评价、预算、过期、子代理、命令增量与推理摘要等 26 种。详见[核验矩阵](../verification/swarm-agents-api.md)。
- **stdio MCP**：`422 unsupported_tool`；只支持 HTTP transport。
- **纯官方 SDK 触发审批**：`require_approval` 是 Peri 扩展，官方入参无法声明。客户端仍需识别主动提问产生的 `requires_action`。
- **没有能力/存活端点**：没有 `/readyz`、`/livez` 或 capabilities 路由；存活判定与生效权限
  只能按 §7.2、§8.5 推导。
- **真实 provider 全链路**：仓库内验收使用确定性 stub；真实模型需要部署注入
  provider/profile。
- **真实 PostgreSQL / Rivet 活体**：两库、Rivet 路由与重连的证据来自受限测试与本地
  Compose 记录，不等于生产验收。

**已知行为边界**：

- 同一会话只准入一个普通 turn；并发追问得到 `409 turn_in_progress`。
- `waiting` 期间 `turns.retrieve` 返回 `status="waiting"`、终态延后、`sessions.status` 仍投影 `in_progress`；等待期不产生新的官方 Turn 事件；`turns.*` 字段集合不变；无 live host 时 update/delete/cancel 返回 `502 session_resume_required`（只读返回 `waiting`），live open Turn 阻塞普通新输入返回 `409 turn_in_progress`；HTTP 契约为 `2`，`x-peri-swarm-expect: 1` 返回 `409 unsupported_contract`，Vault 路由错误信封 `details` 为 `{}` 且不回显收到的头值。
- 无主 open turn 的读取侧结算要求本进程拥有 runtime（活槽与内存 turn 为空是所有权证明），按 `queued` → `failed`、`in_progress` → `waiting`、`waiting` 保持分流；
  Mini 在启动时按同一分流结算上一宿主遗留的 `running` 会话与 open turn，优雅退出也会结算在途 turn
  （§7.1、#730、#732）。Cluster 中 actor 被卸载、且没有 runtime 可证明时，仍需新键输入恢复。
- 普通新回合的 `202 inserted` 已持久化 `queued` turn 预留（steer 与控制答复不另开回合），`turns.list` 能区分“已受理未开始”与“执行中”；接受后
  崩溃的输入仍从未投递，恢复把它置 `failed`，同键重试不会补执行（失败收据则返回 503）；
  要重试必须换新键（§5.1、#731）。
- `session.error` 在 `status=failed` 时投影最近一次 failed turn 的 message（控制字符替换为空格、
  截断到 512 字符）；非 failed 会话为 `null`，细节仍在 `turn.error`。
- `sessions.retrieve` 的 `turn.requestId` / `startedAt` 仍是唯一“本进程正在执行”的活信号；
  `sessions.list` 不返回 `turn`，也不结算 open turn（只做 failed 错误的单行投影）。
- 实时 delta 不落库，回放只有 turn 终止时的合并行；实时与回放的 delta `event_id` 不保证一致。
- turn 执行中崩溃会丢失尚未写入的 assistant/thought 文本，恢复从最后一行继续。
- 合并 payload 超过 1 MiB 时存截断标记，回放与 `items.list` 看不到全文。
- hosted 会话 `retrieve` 观察沙箱服务单次上限 1500 ms；`sessions.list` 不探测沙箱。
- `environment.files` 只支持 inline create/list，没有下载、删除或 Files API。
- `sessions.list` 的 `usage` 恒为 `null`；会话聚合只在 `retrieve`。
- artifacts 是**显式上传**，不是 hosted turn 的发布产物：投影的 `turn_id` 恒为 `""`，`path`
  等于上传时的 `name`（默认文件 basename），`size_bytes` 每次读取时从 blob 后端实时 `stat`；
  列表页并发 `stat`（`PERI_SWARM_ARTIFACT_READ_CONCURRENCY`），任一行 blob 缺失或超时都会
  使整页/单项 `503 storage_unavailable`。`environment_id` 过滤只比较所属会话当前投影的环境
  id（会话无环境时为 `""`），不是行字段；`path` 不参与过滤。
- `GET .../content` 的 `Range`、`ETag`（存储的 SHA-256）、`Accept-Ranges` 与 `If-None-Match`
  （`304`）是 Peri 扩展，官方 artifacts 资源未定义内容读取；只支持单区间，多区间/越界/重复
  `Range` 头 → `416 invalid_range`。`If-None-Match` 先于 `Range` 评估，匹配时忽略 `Range`。
- `upload_artifact` 成功结果的 `structuredContent` 在官方 artifact 字段之外多一个 `replayed`
  布尔值；工具级失败以 HTTP `200` + `isError:true` 返回（`structuredContent.error` 带
  `code`/`message`），不改为 JSON-RPC error。`idempotency_key` 只保证同会话内同定义同内容
  重放；无键的每次上传都会生成新 artifact。
- 内部 MCP 端点 `POST /v1/internal/artifacts/mcp` 不经过部署 Bearer，改用按会话 token
  （`v1.<payload>.<signature>`，HMAC 密钥由部署 API key 派生，TTL 7 天，`scope:"artifact:write"`）；
  部署 API key 本身不能通过校验。Token 以秒为粒度签发，同一秒内重复 attach/resume 得到相同
  token 字符串；会话删除后 token 在过期前仍能通过签名校验，但会话行不存在时工具返回
  `unknown_agent`。默认部署 nginx 对 `/v1/internal/` 一律拒绝
  （`deploy/config/nginx/default.conf`），自建反代需要同样拒绝该路径。
- hosted 会话经沙箱文件桥流式读取，和 `type=none` 一样受 `PERI_SWARM_ARTIFACT_MAX_FILE_BYTES`
  限制（默认 100 MiB）。`type=none` 只读会话 `cwd` 下的普通文件并拒绝路径中的 symlink。
  上传与 REST 都不会解析宿主 `cwd` 来读取 hosted 工作区；hosted 路径的沙箱侧规则（如保留
  目录）由沙箱服务判定。
- `check-config` 会解析并拒绝非法的 `PERI_SWARM_ARTIFACT_*` 配置，但报告字段没有 artifacts
  能力项，`--probe` 不探测 blob 后端连通性（§10）。

## 实现定位

- 路由、门禁、SSE 与错误信封：[`peri-swarm/src/http/mod.rs`](../../peri-swarm/src/http/mod.rs)、
  [`peri-swarm/src/http/auth.rs`](../../peri-swarm/src/http/auth.rs)、
  [`peri-swarm/src/http/sse.rs`](../../peri-swarm/src/http/sse.rs)。
- 请求解析与 MCP 声明：[`peri-swarm/src/http/request.rs`](../../peri-swarm/src/http/request.rs)、
  [`peri-swarm/src/http/request/mcp.rs`](../../peri-swarm/src/http/request/mcp.rs)。
- 会话/turn/用量领域类型：[`peri-swarm/src/domain/session.rs`](../../peri-swarm/src/domain/session.rs)、
  [`peri-swarm/src/domain/official.rs`](../../peri-swarm/src/domain/official.rs)、
  [`peri-swarm/src/domain/usage.rs`](../../peri-swarm/src/domain/usage.rs)。
- turn 预留、终态重试与无主结算：[`peri-swarm/src/actor/service/turns.rs`](../../peri-swarm/src/actor/service/turns.rs)、
  [`peri-swarm/src/actor/service/host.rs`](../../peri-swarm/src/actor/service/host.rs)、
  [`peri-swarm/src/actor/reader/turns.rs`](../../peri-swarm/src/actor/reader/turns.rs)、
  [`peri-swarm/src/service/mod.rs`](../../peri-swarm/src/service/mod.rs)、
  [`peri-swarm/src/bootstrap/modes.rs`](../../peri-swarm/src/bootstrap/modes.rs)。
- 受理提交、执行移交与控制归属：[`peri-swarm/src/actor/service/commit.rs`](../../peri-swarm/src/actor/service/commit.rs)、
  [`peri-swarm/src/actor/service/handoff.rs`](../../peri-swarm/src/actor/service/handoff.rs)、
  [`peri-swarm/src/actor/service/turn_job.rs`](../../peri-swarm/src/actor/service/turn_job.rs)、
  [`peri-swarm/src/actor/service/control.rs`](../../peri-swarm/src/actor/service/control.rs)。
- 事件订阅与 Rivet 转发：[`peri-swarm/src/actor/service/subscription.rs`](../../peri-swarm/src/actor/service/subscription.rs)、
  [`peri-swarm/src/dispatch/cluster/client.rs`](../../peri-swarm/src/dispatch/cluster/client.rs)、
  [`peri-swarm/src/stream.rs`](../../peri-swarm/src/stream.rs)。
- 会话 artifacts：[`peri-swarm/src/artifacts/mod.rs`](../../peri-swarm/src/artifacts/mod.rs)、
  [`peri-swarm/src/artifacts/mcp.rs`](../../peri-swarm/src/artifacts/mcp.rs)、
  [`peri-swarm/src/http/artifacts.rs`](../../peri-swarm/src/http/artifacts.rs)、
  [`peri-swarm/src/http/internal_artifacts.rs`](../../peri-swarm/src/http/internal_artifacts.rs)、
  [`peri-swarm/src/domain/artifact.rs`](../../peri-swarm/src/domain/artifact.rs)、
  [`peri-swarm/src/config_artifacts.rs`](../../peri-swarm/src/config_artifacts.rs)。
- 逐文件入口与测试套件：**[peri-swarm 代码索引](../code-index/peri-swarm.md)**。
