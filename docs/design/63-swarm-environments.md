# Swarm 环境、MCP 与 Vault

> `peri-sandbox` 同一 Rust 二进制服务普通 Sandbox API v1 和私有 Vault。此处定义 Swarm 的公开资源与装配契约。[实例隔离](67-sandbox-instance.md) · [Sandbox v1](peri-sandbox-v1.openapi.yaml) · [Vault 运行时](68-sandbox-vault-runtime.md)

## 环境如何附着

`type=none` 的会话无需沙箱。hosted 会话可以预留新环境，也可以引用本部署已经登记的 `environment_id`。独立的 `environments.create` 接受空的 hosted 配置或 `environment_template_id`；模板路径不叠加其他非空 override。预留不启动 SRT。`swarm_bindings` 保存逻辑环境、沙箱身份与工作区，Sandbox 服务保存目录归属和实际运行状态。复用时核对原绑定，缺失或身份改变会显式失败。

| 操作 | 条件与结果 |
| --- | --- |
| 查询独立环境 | 未登记返回 404；有绑定但桥明确不识别，返回状态为 failed 的资源；桥不可达返回 503。预留未运行可为 pending，已回收为 suspended。查询不自行重建环境。 |
| 查询会话 | 单条 retrieve 可补充桥状态，超时保留持久投影。工具操作使用沙箱命名空间里的目录，文件 API 另用逻辑根。 |
| 显式删除环境 | 有 hosted 会话引用返回 409。否则先停止，再核对无引用后删绑定，保留工作区数据；停止无法确认时保留绑定。 |
| 删除会话 | 最后一个引用释放且复核无新绑定后才尽力停止沙箱。错误上报与会话删除收据按各自的事实处理。 |

## 模板冷态预置

模板环境先经私有的 Bun seed v1 冷态放置，再提交绑定。网关对同一版本的 manifest 与对象完整校验 bundle 长度、摘要、文件数、路径与单文件摘要；仅当对象缺失时重读一次模板行并重新校验，仍失败则拒绝。对象校验失败统一 `503 template_storage_unavailable`，不回退普通预留，也不下发部分 seed。Bun 独立复核 50 文件/4 MiB/路径/base64 合同与 seed 摘要，在 sandbox root 的私有 staging 写入后原子发布，回执只含身份、文件数与摘要；请求体上限 6 MiB。只有回执核验通过，才在同一事务写 `swarm_bindings` 与 `swarm_environment_applications`，返回 `201 pending`。

空模板使用同一握手与零文件 seed。已发布环境的 create/get/list `files` 来自不可变快照，每项只含 `type`、UUIDv5 `id`、逻辑 `path` 与 `size_bytes`；修改/删除模板或 `environments.files` 实时写入都不改变它。恢复已发布环境走 `attach`，核对持久绑定、快照与 Bun 回执；丢绑定、快照、卷或回执都不重建空环境。会话与 automation 的模板选择仍返回 `422`。[D1 证据](../verification/swarm-template-application-d1.md) · [应用服务](../../peri-swarm/src/service/environment_application.rs) · [seed 桥](../../npm-packages/peri-sandbox/src/swarm/seed.ts)

会话级 Vault 环境有更严格的独占和停止要求。普通环境的预留、共享与删除契约见 [环境测试](../../peri-swarm/tests/it/openai_environments_test.rs) 与 [删除竞态](../../peri-swarm/tests/it/openai_environments_delete_test.rs)。

## 调用方声明

调用方用 `tools` 或 `agent.tools` 提交 HTTP MCP server；若同时提供，两者必须相同。网关规范化 server 名称、URL 和 headers，保存声明以便重载。首建与 load 均从同一份声明生成 ACP `mcpServers`；网关保留 `require_approval`、`allowed_tools` 等声明，本部署不会据此实施工具过滤；工具调用和实际审批仍走宿主控制链。保存的 Agent 与自动化引用也沿用创建时冻结的 MCP 声明，恢复同一会话不会改读注册表。

`defer_loading` 是 Peri 的 server 级布尔扩展。缺省或 true 维持 deferred，模型通过 ToolSearch/ToolInvoke 发现与执行；false 将该 server 的工具直接列入模型 schema，名称仍为 `mcp__{server}__{tool}`。ACP 显式键 `_meta["peri.openai.defer_loading"]` 是提升依据。非法类型在 HTTP 层拒绝。普通 server 连接可后台完成，direct 不保证第一轮已经看到；内部 workspace 是独立的系统 MCP，其连接按宿主规则等待。[声明装配](../../peri-swarm/src/actor/runtime.rs) · [工具出口](23-mcp-builtin-routing.md)

hosted 的内部 server 名固定为 `workspace`。v1 在装配、重新附着会话和受理新用户输入时显式请求 `start`，等待 Workspace MCP ready。[MCP 注入测试](../../peri-swarm/tests/it/mcp_injection_test.rs)

## Sandbox v1

| 项目 | 契约 |
| --- | --- |
| 身份 | `sandbox_id` 为 `sbx_` 加 32 位小写十六进制，在主控作用域内唯一且退役后不可复用。它固定绑定到执行机的一个工作区。 |
| 备注 | `source` 以首次登记值为准。它只出现在资源投影里。 |
| 执行 | `peri-sandbox serve` 默认用内嵌 SRT。显式的 `--disabled-srt` 以服务账户运行普通 Workspace。工作区的执行模式在登记后固定。 |
| 拓扑 | 一份 `peri-sandbox` 可独立登记与执行，也可以作为统一主控连接多个同二进制的执行实例。Herdr 托管启动命令和 SSH 端口转发。 |
| MCP | ready 时返回固定 `mcp_url`。启停和回收复用同一 URL。在执行端已就绪的实例上转发实际调用。 |
| 保留与删除 | `stop` 回收运行资源并保留数据。显式 DELETE 在确认已停止后清理并退役。Swarm 释放普通环境只调用 `stop`。 |

多机主控用 `PERI_SANDBOX_NODES_FILE` 读取转发端口和执行端 token 的变量名。执行端设置 `PERI_SANDBOX_NODE_ID`，把节点名与状态根独有的身份绑定。主控使用持久存放的分配和命令序号处理重试，执行端独立校验该归属。主控及执行端分别使用本地 SQLite。

切换时停掉原服务，备份 PG 绑定和沙箱目录，离线对账后运行 `peri-sandbox import-bindings`。Vault 独立核对预留日志与 cgroup 归属。[启动命令](../../deploy/peri-swarm-mini/README.md#裸机启动) · [验收记录](../verification/peri-sandbox-native-v1.md)

## 环境文件

`POST /v1/agents/environments/{id}/files` 接受标准 base64 编码的 inline 数据，解码后最多 4 MiB；`file_id` 明确不支持。GET 以 `page` 续读仅包含普通文件的列表，返回 `data, has_more, next`。这两个操作都可以对冷环境执行，不启动模型、沙箱进程或工具调用。没有下载、单文件删除或独立 Files API。

- API 的 `/workspace/…` 始终映射到绑定的沙箱工作区。两端都验证路径，拒绝逃逸、保留目录、符号链接及非法组件；列表可以使用逻辑根过滤。
- 写入在受限子进程中完成，同一目标按序处理；使用同目录临时文件和 rename，替换之前复核目标身份。排队与字节量有上限；删除环境须等待尚未结清的写入。超时后若子进程未被确认停止，保留相应的占用并报告结果未知。
- 列举也有隔离和扫描预算，递归遍历不跟随符号链接。它提供尽力一致的目录观察；并发改动可能跨页可见。预算耗尽显式失败，不给出截断后却标为完整的页。
- 未知环境返回 404，参数或路径冲突映射到公开请求错误，文件过大返回 413，桥不可达或写入结果未知返回 503。客户端应核实状态后再决定重试。

网关契约测试使用桥替身；网关测试与真实文件系统约束的覆盖范围见 [文件验收记录](../verification/swarm-issue-651-2026-12-01.md) 与 [沙箱文件实现](../../npm-packages/peri-sandbox/src/swarm/files.ts)。

## Vault 与凭据

Vault 默认关闭。启用后公开资源仅支持 environment-variable credential，数据请求需要部署鉴权与 Agents beta。Vault 与 credential 可按 ID 游标分页；公开投影返回元数据，secret 只写，nonce、密文和主密钥不会进入列表、详情或 Dashboard。归档恢复与嵌入模板不属于已交付的凭据生命周期。[Vault 路由](../../peri-swarm/src/http/vaults.rs) · [领域实现](../../peri-swarm/src/vaults)

会话创建的 `vault_ids` 冻结本次有效集合；更新省略保留，null 或空数组清除，数组替换。带 Vault 的会话要求专用 hosted 环境并先完成 readiness；网络限制只在创建时接受。凭据和挂载快照使用 AES-256-GCM，各自绑定不同 AAD。删除 Vault 会清除活凭据；已挂载会话的快照仍由该会话持有，删除会话才清理。主密钥轮换需离线排空并在独占维护锁内统一处理活凭据和快照。[装配](../../peri-swarm/src/http/session_vaults.rs) · [换钥实现](../../peri-swarm/src/store/postgres/vault_rekey.rs)

Swarm 经同宿主 Unix socket 把凭据交给 Rust Sandbox，再经继承的 FD 交给内嵌 SRT。Vault 工作区位于独立根目录，执行受 Linux 委派的 cgroup v2 约束。恢复核对持久归属、工作区与进程范围的停止证明。[Vault 运行时](68-sandbox-vault-runtime.md) · [Vault 验收边界](../verification/feature-acceptance.md#历史记录的验收边界)

[返回 60 Swarm 托管宿主](60-swarm-host.md) · [设计目录](README.md)
