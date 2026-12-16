# Machine、Workspace 与 Session 存储

状态：现行设计。Session Store 持久保存机器、工作区、会话、消息和会话需要的凭证。原生运行可选本地 SQLite 或远程 PostgreSQL；Peri Swarm 的控制面状态另有归属。[Swarm 设计](60-swarm-host.md)

## 归属关系

| 实体 | 关系与约束 |
| --- | --- |
| Machine | 稳定 ID 是主键，名称仅供展示。迁移时来源未知的占位身份与已验证机器区分 |
| Workspace | 以 `(machine_id, path)` 唯一。Git worktree 取本树根，非 Git 工作区取启动目录。不同机器同名路径各自登记 |
| Session | 使用 `threads.id`；`threads.workspace_id` 指向唯一工作区。子会话另存父 ID。创建时的 cwd 可位于工作区子目录 |
| 执行绑定 | `session_bindings.workspace_id` 与会话归属指向同一工作区；保存项目、相对 cwd、版本和执行根快照。工作区最新发现资料用于登记和诊断 |
| 历史与待发消息 | `messages` 记录已提交的有序消息和投影标记，`thread_mq` 保管尚未移交的消息。交接规则见 [Thread MQ](14-thread-mq.md) |
| MCP OAuth 凭证 | 按 principal、Workspace 与 server key 保存。受信绑定取得工作区专属端口，同一工作区的会话可共用，兄弟 worktree 各自隔离 |

新建会话、写绑定、冻结配置与发布有明确的初始化边界；尚未发布或失败的初始化不进入会话列表。列表列出已发布、有消息、未隐藏的根会话，并按普通或已归档筛选。归档由用户单独设置，不改变工作意图、历史、权限或原内容活动时间。子会话留在父会话树中。详细的工作区判定见[会话身份](11-session-identity.md)。

## 后端选择

| 组合 | 读写发生在哪里 | 环境如何验证 |
| --- | --- | --- |
| 本地 SQLite | 选择的本地会话库，事务内保持归属、外键和消息一致性 | machine ID、所属工作区与原 cwd |
| PostgreSQL + Native | 会话、历史、执行绑定和凭证皆在 PostgreSQL，无需本地 SQLite | 使用本机 machine ID、目录和新建时的 Git 观测；恢复用已保存的 root 与实际 cwd |
| PostgreSQL + Virtual | 相同远端存储契约；部署给出稳定机器与虚拟工作区 | 验证虚拟 root 和项目身份，无本机 Git 发现要求 |

连接使用 `postgres://` 或 `postgresql://`。只读打开需要可识别的已存在 schema。创建、迁移和多项原子写入由相应后端的资源端口完成；超时或失联时先核对提交结论。跨主机共同访问数据库并不自动保证单个 Agent 只执行一次。[本地数据定义](../../peri-resources/src/sessions/canonical.rs) · [远端实现](../../peri-resources/src/sessions/remote/native_postgres.rs)

## 旧库、归属与兼容

打开时检查版本与表形状；只读方式不产生数据迁移。支持的旧形状通过写打开升级，先核验完整性，再在可回滚边界内追加或重建所需的表、索引和归属。未知或无法保留的形状显式失败；本地 SQLite 与 PostgreSQL 的实现独立核验后端的存储契约。

迁移保留 thread ID、父子、历史、消息顺序和冻结上下文；hidden 与 archived 各自保留。可确定的旧归属使用保存的路径证据；来源未知显式标记。缺失的旧远端快照不凭本地同名目录补造；在尚可读取历史的情况下，执行仍需独立准入。远程 SQLite 到 PostgreSQL 需要显式数据迁移。[共享表形状](../../peri-resources/src/sessions/schema_shape.rs) · [归属迁移](../../peri-resources/src/sessions/storage_v2_plan.rs) · [远端迁移](../../peri-resources/src/sessions/remote/schema.rs)

## 导出会话树

在终端运行 `peri session export`，指定完整会话 UUID。命令直接只读打开指定存储，无需启动模型或恢复工作。

```sh
peri session export <SESSION_ID> -o ./case.jsonl
peri --db-path ./threads.db session export <SESSION_ID> --include-inherited
```

默认保存到 `~/.peri/exports/`，名称带起点 ID 和时间。指定文件时父目录需要存在。CLI 的 Ctrl+C 在取消成功后以 130 退出。写入使用目标目录内的临时文件，检查消息计数、读事务和文件写入都成功后才发布，不覆盖同名文件。Unix 下新文件默认仅属主可读写。消息可能包含源码、工具输出、内部提示和密钥，分享前请检查。

**范围**　读取起点与沿 `parent_thread_id` 到达的所有后代，包括隐藏、已终止和空的子会话。选择子会话不向上或向同级扩展，独立 fork 不属于原树。整棵树共享一个只读快照，包括所有已提交的自有消息和保留的压缩前正文。读取期间的新提交、已撤销的历史、草稿与待发队列均不补入。该文件供离线分析，不能导入续跑。

**继承**　默认只带父关系和可空的快照截止 ID。可在导出命令后添加 `--include-inherited`。此时每个节点单独写出已存的继承信封，可能包含所选子树之外的祖先正文。缺失的旧快照写为 null，不根据当前父历史推断。两种模式都不读取凭证表、运行配置或磁盘附件，已内嵌的图片随消息保留。

### JSONL v1

每行一个 UTF-8 JSON 对象。消费者应检查开头、版本和结尾计数。大字段在写入时分块，读取者仍需注意单行可能很大。

| `type` | 语义 |
| --- | --- |
| `header` | `version` 为 1，`root_id` 指定起点，`include_inherited` 指定范围，`started_at` 为导出开始时间 |
| `thread` | `id`、`parent_thread_id`、`snapshot_at_message_id`、标题、时间、隐藏标记、持久状态及消息数。一个节点对应一个连续记录组 |
| `inherited` | 可选。与 `thread_id` 对应的 `content` 是冻结继承信封的原文字符串或 null |
| `message` | `thread_id`、从 1 开始的线程内 `seq`、`message_id`、`role`、`truncated`、`excluded`、`content`、`projection`。正文与非空投影保留存储中的 JSON 文本，解析外层后可单独解码 |
| `end` | `threads` 含起点，`messages` 只统计自有消息，`counts` 逐线程给出 `id` 与 `messages` |

[只读接口](../../peri-acp-types/src/session_export.rs) 按 ID 查树并检查工作区归属与环。SQLite 在读事务中增量读取大型列，PostgreSQL 用只读 REPEATABLE READ 事务按块传输。消息按线程内存储顺序输出。应用层只保留树元数据、有界队列和写缓冲，取消或失败时停止读取并清理临时文件。旧库缺少所需列时显式失败，导出不执行迁移。

## 能力边界与验证

`SessionResources` 暴露行为接口，尤其区分加载历史、有效上下文、历史窗口和执行准入。具体后端需明确支持某个可选协议；本地 SQLite 与 PostgreSQL 可共同支持 Session 存储，同时拥有不同的窗口读取能力。远端测试应使用独立 PostgreSQL 实例，核对不存在本地库时仍可写、只读打开无迁移副作用，以及相同路径、不同机器的会话与凭证保持隔离。[资源端口](../../peri-acp-types/src/session_resources/session_resources.rs) · [部署边界测试](../../peri-resources/src/sessions/remote/cloud_deployment_test.rs)

[返回 10 Agent 执行循环](10-agent-loop.md) · [设计目录](README.md)
