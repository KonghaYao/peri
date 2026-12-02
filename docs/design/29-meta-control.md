# Peri 持久元数据查询

> 状态：现行设计。

`peri meta` 给普通 shell 提供只读的数据入口。命令直接打开所选会话存储，适合确认某条会话最后保存的信息，或查看 Machine 与 Workspace 目录。Agent、ACP 和 TUI 可以处于离线状态。

## 命令与数据来源

| 命令 | 输入 | 结果 |
| --- | --- | --- |
| `peri meta session <SESSION_ID> [--json]` | 完整 UUID。CLI 先验证语法，再按原始拼写查找持久 ID | 一条 thread 的基本元数据 |
| `peri meta machines [--json]` | 当前部署的存储选择 | 当前机器 ID，以及机器列表和各自的 workspace |

默认使用部署的本地数据库。顶层 `--db-path` 可选既有 SQLite 文件，`--session-store` 可选部署 locator，两种选择互斥。具体存储寻址见 [Machine / Workspace / Session](12-session-storage.md)。同一个查询只使用选定数据库。命令不会查找最近会话；需要查询自己的 Agent 显式传入 session ID。

## 输出与一致性

Session 查询调用 Resources 的只读接口和 `load_session_meta`。输出 DTO 从 `ThreadMeta` 逐字段构造，成功的 JSON 写入 stdout，错误写入 stderr。下表字段属于 session DTO v1；机器目录另用 `currentMachineId` 与 `machines` 表达层级。

| 字段 | 语义 |
| --- | --- |
| `schemaVersion`、`id`、`parentThreadId` | 版本、持久会话 ID 和可空父 ID |
| `title`、`cwd` | 可空标题与记录的工作目录 |
| `createdAt`、`updatedAt`、`messageCount` | 已提交记录中的 RFC 3339 时间和消息数 |
| `persistedAgentStatus` | 最后写入的状态。`active` 不足以证明仍有进程在运行。 |

查询以已提交数据回答。只读打开不迁移 schema、不新建空库、不登记运行 owner，且不导出消息、提示词、配置或快照。机器身份变更使用单独的 `peri machine adopt` 命令。

## 失败与可验证行为

| 退出码 | 语义 |
| --- | --- |
| 0 | 输出查询结果 |
| 1 | 内部错误 |
| 2 | 参数、UUID 或存储配置错误 |
| 3 | 本地数据库或指定会话不存在 |
| 4 | 库不可读、远程后端不可用、schema 不兼容或持久数据损坏 |

JSON 错误的 `error.kind` 区分上述具体原因。SQLite 锁竞争、I/O 故障与 WAL 瞬时不可用按读取失败上报；缺少所需表列或确认镜像损坏才判为 schema 问题。机器目录按机器逐项读取 workspace，不提供整个目录的一次事务快照保证。

实现与输出回归见 [CLI 查询](../../peri-tui/src/cli_meta.rs) 和 [相邻测试](../../peri-tui/src/cli_meta_test.rs)。

[返回 20 工具发现与调用](20-tool-system.md) · [设计目录](README.md)
