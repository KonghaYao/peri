# Swarm 历史库与记忆库

**现行设计。** 历史库把已有的[托管会话](61-swarm-managed-api.md)组织成集合。记忆库保存可独立编辑的文本笔记。应用可以让多个会话共用一个库，也可以把同一会话登记到多个历史库。建库本身不会复制对话、启动模型或授予模型访问权限。

Mini 与 Cluster 通过同一个 [AgentStoreCatalog](../../peri-swarm/src/store/catalog.rs) 读写 Swarm 状态库。HTTP 层负责鉴权后的请求校验和分页，存储层在读写时校验库类型、归属和版本。历史库成员复用会话服务的公开投影，避免会话更新或删除后仍能读到另一份旧副本。笔记直接持久化在状态库中，与工作目录和沙箱的生命周期无关。

## 数据模型

图中只列出关联键。`swarm_sessions` 是已有的会话表，另外三张表由[状态库 v6](../../peri-swarm/src/store/postgres/swarm_v6_schema.sql) 引入。

```mermaid
erDiagram
    swarm_stores ||--o{ swarm_history_sessions : "history"
    swarm_sessions ||--o{ swarm_history_sessions : "membership"
    swarm_stores ||--o{ swarm_memory_notes : "memory"
    swarm_stores {
        text store_id PK
        text kind
    }
    swarm_sessions {
        text logical_id PK
        text root_session_id UK
    }
    swarm_history_sessions {
        text store_id PK, FK
        text logical_id PK, FK
    }
    swarm_memory_notes {
        text note_id PK
        text store_id FK
        text path
    }
```

所有时间均为非负 Unix 秒。新表只有 `name` 与 `metadata` 允许 SQL NULL。库 ID 和笔记 ID 由服务端分配，前缀后接无连字符的 UUIDv7。

| 表 | 字段 | 类型 | 含义与约束 |
| --- | --- | --- | --- |
| `swarm_stores` | `store_id` | `TEXT` | 主键，对外为 `id`。历史库使用 `histstore_` 前缀，记忆库使用 `memstore_` 前缀。 |
| `swarm_stores` | `kind` | `TEXT` | 库类型，由路由选定。数据库检查 `history`、`memory` 与相应 ID 前缀一致。 |
| `swarm_stores` | `name` | `TEXT` | 可选显示名称，不参与定位。网关上限为 256 个 UTF-8 字节。 |
| `swarm_stores` | `metadata` | `JSONB` | 可选字符串映射。网关最多接受 16 对，键长 1–64 字符，值最长 512 字符。 |
| `swarm_stores` | `created_at` | `BIGINT` | 建库时间，更新名称或元数据时保持不变。 |
| `swarm_history_sessions` | `store_id` | `TEXT` | 指向历史库的外键，联合主键第一列。 |
| `swarm_history_sessions` | `logical_id` | `TEXT` | 指向 `swarm_sessions.logical_id` 的外键，联合主键第二列，对应公开会话 ID。 |
| `swarm_history_sessions` | `enrolled_at` | `BIGINT` | 会话首次登记到该库的时间，重复登记不改变顺序。 |
| `swarm_memory_notes` | `note_id` | `TEXT` | 主键，对外为 `id`，前缀为 `note_`。 |
| `swarm_memory_notes` | `store_id` | `TEXT` | 指向记忆库的外键，和 `path` 组成唯一键。 |
| `swarm_memory_notes` | `path` | `TEXT` | 库内区分大小写的逻辑名称，不解析为文件路径。为限制唯一索引键大小，网关最多接受 2048 个 UTF-8 字节。 |
| `swarm_memory_notes` | `content` | `TEXT` | 笔记正文，允许空串，最多 1,048,576 个 Unicode 字符。 |
| `swarm_memory_notes` | `revision` | `BIGINT` | 初始值 1。每次成功替换正文后加 1。 |
| `swarm_memory_notes` | `created_at` | `BIGINT` | 创建时间，终身不变。 |
| `swarm_memory_notes` | `updated_at` | `BIGINT` | 最近一次写入时间，初值等于创建时间，更新时保持单调不减。 |

## 成员归属、删除与并发

- **登记会话。** 服务先取得当前会话的 `root_session_id`。[PostgreSQL 适配器](../../peri-swarm/src/store/postgres/catalog.rs) 在同一条语句中锁定历史库和匹配该根身份的会话，再插入成员关系。并发重复登记只保留一行。若旧会话已被删除且公开 ID 已复用，旧请求不能把新会话登记入库。
- **列出会话。** 存储查询同时取得成员的公开 ID 和根身份。服务按页序读取会话，每次列表请求最多并发读取 8 个会话。期间被删除或更换根身份的成员从结果中跳过，其他错误使整页失败。分页位置取自本次已扫描的成员，避免成员消失后卡在同一页。
- **删除。** 删除历史库只级联移除其成员关系，原会话仍可按 ID 访问。删除会话会清除它在所有历史库中的登记，重新使用该 ID 需要重新登记。笔记外键也定义了随库删除的级联规则，但 HTTP 仅开放删除单篇笔记，不开放删除记忆库。
- **改写笔记。** 创建时由 `(store_id, path)` 唯一约束处理同名竞争。更新和删除同时匹配库、笔记 ID 和 `expected_revision`。同一版的竞争写入最多成功一次。同秒写入也会改变版本，因此时间戳不能用作写入条件。版本冲突后要重读并比较正文，再决定是否重试。写入超时也应先核对结果，避免覆盖已提交的修改。

## 管理接口

下表路径均相对于 `/v1/agents`，共用部署的 Bearer 鉴权和请求体上限 8 MiB。接口按库类型与父库 ID 限定访问范围。库 ID 与翻页令牌都不能替代鉴权。请求中的文本和元数据键值禁止 NUL。

| 路径 | 方法 | 行为 |
| --- | --- | --- |
| `/history_stores` | GET、POST | 列出或创建历史库。 |
| `/history_stores/{store_id}` | GET、POST、DELETE | 读取、更新或删除历史库。 |
| `/history_stores/{store_id}/sessions` | GET | 仅列出已登记到该库的会话。 |
| `/history_stores/{store_id}/sessions` | POST | Peri 扩展。提交 `{"session_id":"…"}` 显式登记已有会话，重复登记仍返回 200 和该会话。 |
| `/memory_stores` | GET、POST | 列出或创建记忆库。 |
| `/memory_stores/{store_id}` | GET、POST | 读取或更新记忆库，DELETE 返回 405。 |
| `/memory_stores/{store_id}/notes` | GET、POST | 列表只返回笔记元数据。创建同时要求 `path` 与 `content`，返回完整笔记。 |
| `/memory_stores/{store_id}/notes/{note_id}` | GET、POST、DELETE | 读取完整笔记。更新在 JSON 中提交 `content` 和 `expected_revision`，路径不可改。删除从查询参数读取 `expected_revision`。 |

库只接受可选的 `name` 和 `metadata`。创建时省略的字段返回 `null`，更新时省略的字段保留原值。显式传入 `null` 会被拒绝。元数据整体替换，传 `{}` 可清空映射。创建库和笔记返回 201，读取、更新及删除返回 200。删除响应只有 `id` 和 `deleted: true`。

### 分页行为

所有列表默认每页 20 条，`limit` 支持 1–100。存储层最多多取一条判断 `has_more`。每次读取均从游标之后开始，不承诺多页共用一次快照。

| 资源 | 降序键 | 请求与续读规则 |
| --- | --- | --- |
| 同类型的库 | `(created_at, store_id)` | 返回 `object: "page"`。把 `next` 原样传给同类型列表的 `page`。 |
| 同一历史库的会话 | `(enrolled_at, logical_id)` | 同样使用 `page`。即使 `data` 为空，只要 `next` 非空仍要继续，令牌只适用于该历史库。 |
| 同一记忆库的笔记 | `note_id` | 返回 `object: "list"`、`first_id` 和 `last_id`。当 `has_more` 为真，把 `last_id` 传给 `after`。 |

四个辅助索引分别支持按类型列库、按库列成员、按会话清理登记和按库列笔记。笔记列表无需读取正文。非法字段、重复查询参数、无效令牌和负版本号返回 400。资源缺失、类型不匹配或笔记不属于指定库返回 404。路径重复或版本冲突返回 409。没有挂载注册表返回 503，客户端不能把服务失效当作空页。

## 状态库升级与验证

[状态库初始化](../../peri-swarm/src/store/postgres/schema.rs) 在同一事务内获取当前 schema 的 advisory lock。空 schema 直接安装 v6。已识别的 v1–v5 状态库先校验原有结构，依次补齐缺失的升级步骤，再创建上述三张表与四个辅助索引。验证新结构后只更新一次 `swarm_meta.version`。已有会话保留原身份，新历史库没有默认成员，迁移不会从会话内容自动生成笔记。

非空且缺少身份记录的 schema、未知版本、预留名称冲突及约束不符均拒绝启动，避免接管其他应用的数据。已有 v6 库只可自动补建缺失的辅助索引。数据表、主外键或唯一约束缺失时需要先修复数据库。迁移不支持降级，升级前应备份状态库。

[管理接口测试](../../peri-swarm/tests/it/agent_stores_test.rs)覆盖库类型和成员隔离、删除后复用会话 ID、翻页和笔记版本冲突。[迁移测试](../../peri-swarm/src/store/postgres/schema_test_v6.rs)覆盖旧库升级、同名对象冲突、索引修复与外键校验。

[官方 SDK 验收脚本](../../peri-swarm/scripts/sdk_stores_e2e.py)使用 Python SDK 3.76.1 严格校验 15 个操作的响应和分页。仅在配有本地模型、两套可丢弃数据库的隔离 Mini 中运行。设置 `PERI_SWARM_BASE_URL`（本机地址含 `/v1`）、`PERI_SWARM_API_KEY` 和 `PERI_SWARM_MODEL` 后，从仓库根执行 `python3 peri-swarm/scripts/sdk_stores_e2e.py`。测试后随临时数据库清理记忆库，官方接口不支持删除记忆库。

[返回 Swarm 托管宿主](60-swarm-host.md) · [设计目录](README.md)

## 独立整理

[Dreaming](73-swarm-dreaming.md)使用一条带修订号的记忆笔记，保存每个配对的进度与偏好。手写笔记和原始会话保持各自的所有权。
