# Peri Swarm 托管宿主

> 状态：现行设计。Rust 网关支持 Mini 本地调度和 Cluster 的 Rivet 会话 actor。两种模式都使用进程内 ACP v2 Host、PostgreSQL 协议的双库与可选的 hosted 沙箱。生产多租户、跨机在途执行接管和千个 Agent 同时推理属于独立的目标与验收范围。

客户端用 OpenAI Managed Agents HTTP 接口操作会话。两种部署都通过进程内 ACP Host 调用同一个 Peri Agent。模型选择、工具策略、子 Agent 和持久消息的语义仍由 Peri 负责。

| 现行入口 | 请求如何到达会话 |
| --- | --- |
| [Mini 本机单人使用](../reference/swarm-mini.md) | [本机入口](../../peri-swarm/src/bootstrap/mini.rs)使用[本地目录](../../peri-swarm/src/dispatch/local/directory.rs)，同一 `logicalId` 在活动代次内共用一个执行者。 |
| [Cluster 正式部署](../../deploy/README.md) | [集群入口](../../peri-swarm/src/dispatch/cluster/client.rs)通过 Rivet 寻址，每个 actor 以同一工厂创建会话执行者。 |

[65 会话调度与共享运行时](65-swarm-session-scheduling.md)规定两种部署的边界和等价条件。两种部署都经[共享服务](../../peri-swarm/src/service/production.rs)和[会话命令端口](../../peri-swarm/src/dispatch/port.rs)进入同一执行逻辑。Mini 用本地定时器发起回收，Cluster 由 Rivet 通知休眠。执行者共同决定是否允许退役。运行入口见 [Swarm 使用说明](../../peri-swarm/README.md)。

## 部署能力

[部署配置](../../peri-swarm/src/actor/runtime/capabilities.rs)决定新建和重新附着会话时的宿主能力上限。HTTP 请求不能选择或扩展该配置。

| 模式 | 本机能力 | 工作区 |
| --- | --- | --- |
| Mini 的 `MiniFull` | 允许内置 MCP、stdio MCP、插件、settings hooks 和内存 cron。会话仍可通过冻结策略关闭其中一部分。 | `type=none` 默认使用宿主的会话目录。普通 hosted 会话使用 Sandbox 提供的工作区。 |
| Cluster 的 `ClusterClosed` | 关闭上述本机能力。调用方声明的 HTTP MCP 仍按会话策略装配。 | `type=none` 不自动获得本机工作区工具。hosted 会话使用 Sandbox 提供的工作区。 |

**Mini 只适用于单一可信操作者。** 网关和 Sandbox 的宿主端口应只发布到回环地址。宿主使用 `Bypass`，声明了审批要求的 MCP 仍走审批通道。本机命令、插件和 hooks 可使用网关进程的系统权限。持有网关密钥的人可能读取或修改本机文件。即使启用 hosted 工作区，宿主侧插件和 hooks 仍需信任。

上表决定内置 MCP 与本地工具的可用范围。配置了 artifact 后端的部署在两种模式下都为会话注入内部 HTTP MCP `swarm_artifacts`（裸名 `upload_artifact` 依赖 ACP 的 system MCP 支持），不受上表内置能力关闭集合影响；未配置时不注入。路由、令牌与配置边界见[外部 Agent 接入指南](../reference/swarm-agent-integration.md) §2.7 与 §8.6。

## 一次请求的归属

| 阶段 | 决定者 | 稳定约定 |
| --- | --- | --- |
| 寻址 | 会话调度器 | 本地目录按 `logicalId` 查找。Cluster 的 actor 名称为 `swarm-session`，key 为 `["agent", logicalId]`。副本共享 engine、namespace 和 pool。 |
| 创建 | 会话执行者（Mini 本地或 Cluster actor） | 先持久化 `logicalId → rootSessionId` 与 `creating`，再用预留的 UUIDv7 调用 ACP `session/new`。成功后写 `idle`。创建中断可用原身份核对。 |
| 执行 | ACP Host 与 Peri Agent | 会话执行者管理准入、在途 turn 和订阅。Peri Agent 可以调度内部 SubAgent。`sessions.subagents` 提供只读子线程树。网关不提供 OpenAI `multi_agent` 外部编排，子线程没有独立的 Rivet actor。 |
| 工作区 | 沙箱服务 | 普通 hosted 会话创建时只预留环境并保存绑定，重新附着只核对原绑定。沙箱服务在首个 MCP 请求到达后启动 worker，并发请求共用一次启动。多会话可显式共享普通环境；挂载 Vault 的会话需要独占环境。 |
| 观察 | 网关 | 客户端断线后执行继续。查询会话、翻页与重连依赖已持久化的身份和游标。 |

首个 MCP 请求包括 `initialize` 和 `tools/list`。ACP 若在会话装配时发起发现，worker 仍可能在创建响应前启动；要把启动推迟到首个工具调用，还需把发现与执行分开。Vault 不走普通沙箱的冷启动路径。

Rivet actor 的活动状态在内存，允许空闲休眠。长会话可以跨多次激活保持相同的逻辑身份与历史。actor 睡眠、数据库事务锁、自动化任务的投递租约分别解决不同的生命周期问题，没有其中任意一项能证明另一个宿主的在途工具已经停止。[会话 actor](../../peri-swarm/src/dispatch/cluster/actor.rs) · [执行环境身份](64-remote-execution-identity.md)

## 持久化与故障

Peri 会话库拥有 thread、消息、执行绑定和持久 MQ。Swarm 状态库拥有会话映射、环境绑定、输入收据、turn/item、注册表、调度、Vault 与会话 artifacts 元数据。网关启动要求两个 PostgreSQL DSN 指向不同数据库；同一实例可承载两库。Cluster 使用 PostgreSQL 18，[Mini](../reference/swarm-mini.md) 使用 PGX（PGBoxDB）。Swarm schema v4 将 Agent 身份与配置快照写入会话行，v5 新增会话 artifacts 表 `swarm_artifacts` 与索引，v6 新增[历史与记忆目录](72-swarm-agent-stores.md)。全新状态库须为空，已有合法 v1、v2、v3、v4 或 v5 库在事务内校验并迁移到 v6，旧会话回填为 root。初始化与迁移使用事务级 advisory lock，未知 schema 或非空无身份库会拒绝启动。每个网关进程共享一份会话存储连接池，部署持有关闭权。[部署资源](../../peri-swarm/src/actor/deployment.rs) · [状态库](../../peri-swarm/src/store/postgres)

内部事件流建立时，执行副本通过 `x-peri-swarm-last-item-seq` 传递注册时的持久尾序号。它仅供心跳报告进度。断线补读、去重与缺口范围仍按客户端实际收到的持久条目计算。旧执行副本缺少该响应头时，初始进度沿用请求的游标。无游标订阅的初始值在这种混合版本下可能为零。

普通同步 turn 失去宿主后，执行者先通过 Peri 的会话资源接口核对工作状态，保留需要处理的持久消息，再按状态分流结算 Swarm 中遗留的 turn：`queued` 置 `failed`，`in_progress` 规范为 `waiting`，`waiting` 保持；恢复续跑归原 Turn。两次写入分属不同数据库，重复恢复仍按该顺序执行。该逻辑不能代替外部工具自身的幂等保护。

宿主重启时，普通会话的只读请求可以从持久视图回答。新输入先查重，再按原 root ID、cwd 与 MCP 配置核对运行状态。对未完成的 `creating`，只有通过身份核对的 create 重试才可走创建恢复：先尝试 `session/resume`，确认会话缺失才按原 ID 创建。普通输入不会补建缺失的根会话。若上次执行的工具结果无法确认，旧 turn 保留等待态，由恢复决定终态；历史命令不重发。已持久化的异步结果由 Peri MQ 按自身契约恢复。Vault 绑定还需独立的旧运行停止证明。[宿主中断验证](../verification/peri-swarm-local-followup-2026-11-23.md) · [异步任务](16-session-async-tasks.md)

失去宿主时按同一分流：`queued` Turn 从未启动，仍按 #731 置 `failed`；已启动的 open Turn（`in_progress`）规范为 `waiting` 并保留 `created_at` / `started_at` / `usage`，已 `waiting` 的保持。`session/resume` 的恢复续跑（`runKind="continuation"`）归原 Turn，作为下一 Attempt；只有恢复失败、执行被阻断或根无可恢复工作才写 `failed`，并保留恢复原因分类。`settle_interrupted_turn`、Mini 启动的 `settle_ownerless_sessions`、`reconcile_ownerless_turns` 与 retirement 关停结算都经 `settle_ownerless_turns` / `TurnTransition` 按此分流，不得把 `waiting` 置 `failed`；等待期不产生新的官方 Turn 事件，终态延后。无 live host 期间只读 `turns.retrieve` 返回 `waiting`，`update` / `delete` / `cancel` 仍返回 `502 session_resume_required`；有 live host 且存在 open Turn 时普通新输入返回 `409 turn_in_progress`，显式 steer 为同 Turn 下一 Attempt。不新增表/列/字段，`SWARM_STATE_CONTRACT` 保持 `peri.swarm.postgres/v1`。

## 专题与验收边界

| 要回答的问题 | 契约与证据 |
| --- | --- |
| 第一次接入从哪里开始（连接、创建、SSE、用量、MCP 声明）？ | [外部 Agent 接入指南](../reference/swarm-agent-integration.md) |
| 收到 202 后如何追问、取消、答复审批或续读？ | [托管 API 与事件](61-swarm-managed-api.md) |
| 远程工具何时加载，环境如何共享，凭据怎样装配？ | [环境、MCP 与 Vault](63-swarm-environments.md) · [67 Sandbox 实例](67-sandbox-instance.md) |
| 已保存的 Agent、模板与定时任务何时生效？ | [注册表与自动化](62-swarm-registry.md) |
| Peri 的宿主 SDK 与模型网关分别对接哪层？ | [宿主 SDK](44-sdk-chat.md) · [模型网关](66-swarm-llm-gateway.md) |
| 多副本与扩容验证到了哪里？ | [副本验证](../verification/peri-swarm-multi-replica-2026-11-21.md) · [共享连接池压测](../verification/peri-swarm-1000-concurrent-sessions-2026-11-27.md) |

连接池压测记录的是两个网关副本、并发度 50、创建 1000 个空会话。真实模型持续推理、跨日运行、在途工具跨机接管各自需要相应负载和故障证据。部署参数、TLS 入口与回退步骤见 [部署手册](../../deploy/README.md)。

[返回设计目录](README.md)

## 可选的长期记忆整理

Mini 按显式配置启动独立的[记忆整理任务](73-swarm-dreaming.md)。任务复用已有状态池，生命周期随网关，不能启动会话、修改 Agent 指令或取得调度权。
