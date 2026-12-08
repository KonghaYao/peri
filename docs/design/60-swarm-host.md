# Peri Swarm 托管宿主

> 状态：现行设计。Rust 网关、Rivet 会话 actor、进程内 ACP Host、PostgreSQL 与 hosted 沙箱均有实现。生产多租户、跨机在途执行接管和千个 Agent 同时推理属于独立的目标与验收范围。

客户端用 OpenAI Managed Agents HTTP 接口操作会话。两种部署都通过进程内 ACP Host 调用同一个 Peri Agent。模型选择、工具策略、子 Agent 和持久消息的语义仍由 Peri 负责。

| 现行入口 | 请求如何到达会话 |
| --- | --- |
| [Mini 单机开发](../../deploy/peri-swarm-mini/README.md) | [本机入口](../../peri-swarm/src/bootstrap/mini.rs)直接使用进程共享的 `AcpSwarmService`，按 ID 保存活动会话。跳过 Rivet。 |
| [Cluster 正式部署](../../deploy/README.md) | [完整入口](../../peri-swarm/src/bootstrap.rs)通过 Rivet 定位会话，每个 actor 持有自己的 `AcpSwarmService`。完整 Compose 可在单机演练。 |

[65 会话调度与共享运行时](65-swarm-session-scheduling.md)规定两种部署的目标边界和等价条件。下文的 Rivet 寻址、保活和休眠描述 Cluster 的现行机制。当前 Mini 的并发与回收仍有差异。运行入口见 [Swarm 使用说明](../../peri-swarm/README.md)。

## 一次请求的归属

| 阶段 | 决定者 | 稳定约定 |
| --- | --- | --- |
| 寻址 | HTTP 网关与 Rivet | 客户端用 `logicalId`；actor 名称为 `swarm-session`，key 为 `["agent", logicalId]`。副本共享 engine、namespace 和 pool。 |
| 创建 | 会话 actor | 先持久化 `logicalId → rootSessionId` 与 `creating`，再用预留的 UUIDv7 调用 ACP `session/new`。成功后写 `idle`。创建中断可用原身份核对。 |
| 执行 | ACP Host 与 Peri Agent | actor 管一次会话的准入、在途 turn 和事件订阅；Agent 内部处理 subagent。一个子线程不会另占一个供外部调度的 Rivet actor。 |
| 工作区 | 沙箱服务 | 普通 hosted 会话创建时只预留环境并保存绑定，重新附着只核对原绑定。沙箱服务在首个 MCP 请求到达后启动 worker，并发请求共用一次启动。多会话可显式共享普通环境；挂载 Vault 的会话需要独占环境。 |
| 观察 | 网关 | 客户端断线后执行继续。查询会话、翻页与重连依赖已持久化的身份和游标。 |

首个 MCP 请求包括 `initialize` 和 `tools/list`。ACP 若在会话装配时发起发现，worker 仍可能在创建响应前启动；要把启动推迟到首个工具调用，还需把发现与执行分开。Vault 不走普通沙箱的冷启动路径。

Rivet actor 的活动状态在内存，允许空闲休眠。长会话可以跨多次激活保持相同的逻辑身份与历史。actor 睡眠、数据库事务锁、自动化任务的投递租约分别解决不同的生命周期问题，没有其中任意一项能证明另一个宿主的在途工具已经停止。[会话 actor](../../peri-swarm/src/actor/swarm.rs) · [执行环境身份](64-remote-execution-identity.md)

## 持久化与故障

Peri 会话库拥有 thread、消息、执行绑定和持久 MQ。Swarm 状态库拥有会话映射、环境绑定、输入收据、turn/item、注册表、调度和 Vault。网关启动要求两个 PostgreSQL DSN 指向不同数据库；同一实例可承载两库。当前 Swarm schema v4 将 Agent 身份与配置快照写入会话行，旧行在迁移时回填为 root。初始化与迁移使用事务级 advisory lock，未知 schema 或非空无身份库会拒绝启动。每个网关进程共享一份会话存储连接池，部署持有关闭权。[部署资源](../../peri-swarm/src/actor/deployment.rs) · [状态库](../../peri-swarm/src/store/postgres)

宿主重启时，普通会话的只读请求可以从持久视图回答。新输入先查重，再按原 root ID、cwd 与 MCP 配置核对运行状态。遇到未完成的 `creating`，先尝试 load，确认会话缺失才按原 ID 创建。若上次执行的工具结果无法确认，旧 turn 记为中断；历史命令不重发。已持久化的异步结果由 Peri MQ 按自身契约恢复。Vault 绑定还需独立的旧运行停止证明。[宿主中断验证](../verification/peri-swarm-local-followup-2026-11-23.md) · [异步任务](16-session-async-tasks.md)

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
