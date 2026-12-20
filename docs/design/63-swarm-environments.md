# Swarm 环境、MCP 与 Vault

> 状态：现行设计。`peri-sandbox` 同一 Rust 二进制服务普通 Sandbox API v1 和私有 Vault。此处定义 Swarm 的公开资源与装配契约。[实例隔离](67-sandbox-instance.md) · [Sandbox v1](peri-sandbox-v1.openapi.yaml) · [Vault 运行时](68-sandbox-vault-runtime.md)

## 环境如何附着

`type=none` 不连接 Sandbox。[Mini](../reference/swarm-mini.md) 默认允许内置 workspace 使用宿主的会话目录，Cluster 关闭本机内置工具。省略 `tools` 和 `agent.tools` 时，调用方声明的 MCP 工具集为空。内部中间件仍可提供 SubAgent、AskUser 等工具，最终可用范围取决于部署和会话策略。

hosted 会话可以预留新环境，也可以引用本部署已经登记的 `environment_id`。独立的 `environments.create` 只接受空的 hosted 配置。预留不启动 SRT。`swarm_bindings` 保存逻辑环境、沙箱身份与工作区，Sandbox 服务保存目录归属和实际运行状态。复用时核对原绑定，缺失或身份改变会显式失败。

| 操作 | 条件与结果 |
| --- | --- |
| 查询独立环境 | 未登记返回 404；有绑定但沙箱服务明确不识别，返回状态为 failed 的资源；沙箱服务不可达返回 503。预留未运行可为 pending，已回收为 suspended。查询不自行重建环境。 |
| 查询会话 | 单条 retrieve 在 1.5 秒内尽力补充沙箱状态。收到的工作区须与持久绑定一致；超时或路径不符时保留持久投影。工具操作使用沙箱命名空间里的目录，文件 API 另用逻辑根。 |
| 显式删除环境 | 有 hosted 会话引用返回 409。否则先停止，再核对无引用后删绑定，保留工作区数据；停止无法确认时保留绑定。 |
| 删除会话 | 最后一个引用释放且复核无新绑定后才尽力停止沙箱。错误上报与会话删除收据按各自的事实处理。 |

会话级 Vault 环境有更严格的独占和停止要求。普通环境的预留、共享与删除契约见 [环境测试](../../peri-swarm/tests/it/openai_environments_test.rs) 与 [删除竞态](../../peri-swarm/tests/it/openai_environments_delete_test.rs)。

## 调用方声明

调用方用 `tools` 或 `agent.tools` 提交 HTTP MCP server；若同时提供，两者必须相同。网关规范化 server 名称、URL 和 headers，保存声明以便重载。首建与恢复均从同一份声明生成 ACP `mcpServers`；`require_approval` 经宿主审批通道强制执行。`allowed_tools` 经 `_meta` 转发并由宿主在桥接构建时强制执行：它只收窄该 server 的**工具**面（不含 resources/prompts），与审批正交，也不能重新打开被部署关闭的能力；内部 workspace 条目不携带该策略。支持 `null`/省略、`[]`（该 server 工具全不可达，仍连接、仍发现）、字符串数组与 `{tool_names, read_only:false}`；`{read_only:true}` 返回 `422 unsupported_contract`（rmcp 明确工具注解不得驱动客户端的使用决策），未知键、非字符串元素、空串与其他形状返回 `400 invalid_input`，`details.field` 精确到层。重复 `server_label` 在 HTTP 层 `400`。调用方不得声明保留名 `workspace`、`peri`、`swarm_artifacts`（ASCII 大小写不敏感）：HTTP 解析、Agent 适用性检查与 `bind_environment` 统一返回 `409 identity_conflict`，`none` 与 `openai_hosted` 均在任何预留前拒绝，仅相似名称仍可用。声明会话冻结：`POST /v1/agents/sessions/{id}` 更新 `agent.tools` 会重启 host，下一次交互按新声明重建策略。旧行里无法解释的对象形状（含 `{"mode":"filter"}`、`read_only:true`）在转发时降级为 `[]` 并打 `mcp.tool_policy` 警告，行本身不改写。`.mcp.json` 不提供该字段。保存的 Agent 与自动化引用也沿用创建时冻结的 MCP 声明，恢复同一会话不会改读注册表。

`defer_loading` 是 Peri 的 server 级布尔扩展。缺省或 true 维持 deferred，模型通过 ToolSearch/ToolInvoke 发现与执行；false 将该 server 的工具直接列入模型 schema，名称仍为 `mcp__{server}__{tool}`。ACP 显式键 `_meta["peri.openai.defer_loading"]` 是提升依据。非法类型在 HTTP 层拒绝。普通 server 连接可后台完成，direct 不保证第一轮已经看到；内部 workspace 是独立的系统 MCP，其连接按宿主规则等待。[声明装配](../../peri-swarm/src/actor/runtime.rs) · [工具出口](23-mcp-builtin-routing.md)

hosted 的内部 server 名固定为 `workspace`。普通环境的[预留与绑定读取](../../peri-swarm/src/sandbox/client/native.rs)不主动调用 `/start`。Swarm 从受信的服务地址和沙箱 ID 派生 MCP URL；资源若返回 URL，必须与之相符。首次 MCP 请求可触发[执行端按需启动](../../peri-sandbox-service/src/v1/mod.rs)，[并发请求共用一次启动](../../peri-sandbox-service/tests/mcp_proxy.rs)。会话装配期间的 `initialize` 或 `tools/list` 也可能触发启动，不保证延迟到首次工具调用。[MCP 注入测试](../../peri-swarm/tests/it/mcp_injection_test/mod.rs)

## Sandbox v1

| 项目 | 契约 |
| --- | --- |
| 身份 | `sandbox_id` 为 `sbx_` 加 32 位小写十六进制，在主控作用域内唯一且退役后不可复用。它固定绑定到执行机的一个工作区。Swarm 使用 `peri-sandbox-protocol` 中的共享函数，从 `environment_id` 派生 ID。 |
| 工作区 | 登记、查询和同步启动的资源响应返回 `x-peri-sandbox-workspace`。值是去填充的 Base64URL 绝对路径。Swarm 校验路径与沙箱 ID，对已绑定环境还核对原路径。 |
| 备注 | `source` 以首次登记值为准。它只出现在资源投影里。 |
| 执行 | `peri-sandbox serve` 默认用内嵌 SRT。显式的 `--disabled-srt` 以服务账户运行普通 Workspace。工作区的执行模式在登记后固定。 |
| 拓扑 | 一份 `peri-sandbox` 可独立登记与执行，也可以作为统一主控连接多个同二进制的执行实例。[KonghaYao/herdr-compose](https://github.com/KonghaYao/herdr-compose) 托管启动命令和 SSH 端口转发；主控只读 loopback 清单。 |
| MCP | ready 时返回固定 `mcp_url`。启停和回收复用同一 URL。普通已登记工作区可由 `POST .../mcp` 按需启动或复用 worker，显式 `POST .../start` 可用于预热。 |
| 保留与删除 | `stop` 回收运行资源并保留数据。显式 DELETE 在确认已停止后清理并退役。Swarm 释放普通环境只调用 `stop`。 |

多机主控用 `PERI_SANDBOX_NODES_FILE` 读取 herdr-compose 转到本机的 loopback 端口和执行端 token 的变量名（可用 `peri-sandbox compose-nodes` 或 `deploy/peri-sandbox-herdr/generate-nodes-file.py` 从 compose manifest 生成）。执行端设置 `PERI_SANDBOX_NODE_ID`，把节点名与状态根独有的身份绑定。主控使用持久存放的分配和命令序号处理重试，执行端独立校验该归属。主控及执行端分别使用本地 SQLite。Swarm 仍只配置单一 `PERI_SWARM_SANDBOX_BASE_URL` 指向主控。

切换时停掉原服务，备份 PG 绑定和沙箱目录，离线对账后运行 `peri-sandbox import-bindings`。Vault 独立核对预留日志与 cgroup 归属。[Mini 本机启动](../reference/swarm-mini.md) · [验收记录](../verification/peri-sandbox-native-v1.md)

## 环境文件

`POST /v1/agents/environments/{id}/files` 接受标准 base64 编码的 inline 数据，解码后最多 4 MiB；`file_id` 明确不支持。GET 以 `page` 续读仅包含普通文件的列表，返回 `data, has_more, next`。这两个操作都可以对冷环境执行，不启动模型、沙箱进程或工具调用。没有下载、单文件删除或独立 Files API。

- API 的 `/workspace/…` 始终映射到绑定的沙箱工作区。两端都验证路径，拒绝逃逸、保留目录、符号链接及非法组件；列表可以使用逻辑根过滤。
- [Rust 文件桥](../../peri-sandbox-service/src/files/write.rs)在进程内的阻塞任务中写入，同一目标按序处理。以目录文件描述符为锚，使用同目录临时文件和 `renameat`，提交前后复核目录身份。排队与字节量有上限；关闭或删除须等待在途写入。超时不能中断系统调用，占用保留到实际 I/O 返回；结果不明时先核对再重试。
- [列举](../../peri-sandbox-service/src/files/walk.rs)同样以目录文件描述符为锚，受扫描预算约束，递归遍历不跟随符号链接。它提供尽力一致的目录观察；并发改动可能跨页可见。预算耗尽显式失败，不给出截断后却标为完整的页。
- 未知环境返回 404，参数或路径冲突映射到公开请求错误，文件过大返回 413，沙箱服务不可达或写入结果未知返回 503。客户端应核实状态后再决定重试。

网关契约测试使用 [`sandbox_stub`](../../peri-swarm/tests/it/sandbox_stub.rs) 替身；网关测试与真实文件系统约束的覆盖范围见 [文件验收记录](../verification/swarm-issue-651-2026-12-01.md)（历史，Bun 桥时代）与 [Rust 文件实现](../../peri-sandbox-service/src/files/)。

## Vault 与凭据

Vault 默认关闭。启用后公开资源仅支持 environment-variable credential，数据请求需要部署鉴权与 Agents beta。Vault 与 credential 可按 ID 游标分页；公开投影返回元数据，secret 只写，nonce、密文和主密钥不会进入列表或详情。归档恢复与嵌入模板不属于已交付的凭据生命周期。[Vault 路由](../../peri-swarm/src/http/vaults.rs) · [领域实现](../../peri-swarm/src/vaults)

会话创建的 `vault_ids` 冻结本次有效集合；更新省略保留，null 或空数组清除，数组替换。带 Vault 的会话要求专用 hosted 环境并先完成 readiness；网络限制只在创建时接受。凭据和挂载快照使用 AES-256-GCM，各自绑定不同 AAD。删除 Vault 会清除活凭据；已挂载会话的快照仍由该会话持有，删除会话才清理。主密钥轮换需离线排空并在独占维护锁内统一处理活凭据和快照。[装配](../../peri-swarm/src/http/session_vaults.rs) · [换钥实现](../../peri-swarm/src/store/postgres/vault_rekey.rs)

Swarm 经同宿主 Unix socket 把凭据交给 Rust Sandbox，再经继承的 FD 交给内嵌 SRT。Vault 工作区位于独立根目录，执行受 Linux 委派的 cgroup v2 约束。恢复核对持久归属、工作区与进程范围的停止证明。[Vault 运行时](68-sandbox-vault-runtime.md) · [Vault 验收边界](../verification/feature-acceptance.md#历史记录的验收边界)

[返回 60 Swarm 托管宿主](60-swarm-host.md) · [设计目录](README.md)
