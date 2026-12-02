# Swarm 环境、MCP 与 Vault

> 状态：现行设计。托管环境、文件子资源与 Vault 均有实现，各自的证据范围不同。沙箱进程及平台隔离由 [Sandbox 设计](../../npm-packages/peri-sandbox/peri-sandbox-design.md) 维护，Swarm 定义公开资源和装配契约。

## 环境如何附着

`type=none` 的会话无需沙箱。hosted 会话可以预留新环境，也可以引用本部署已经登记的 `environment_id`。独立的 `environments.create` 只接受空的 hosted 配置；模板或初始文件等非空设置会被拒绝。预留不启动 SRT；`swarm_bindings` 保存逻辑环境、沙箱身份与工作区，桥保存实际运行状态。每次启动产生新的 run ID。复用时核对原绑定，缺失或身份改变会显式失败。

| 操作 | 条件与结果 |
| --- | --- |
| 查询独立环境 | 未登记返回 404；有绑定但桥明确不识别，返回状态为 failed 的资源；桥不可达返回 503。预留未运行可为 pending，已回收为 suspended。查询不自行重建环境。 |
| 查询会话 | 单条 retrieve 可补充桥状态，超时保留持久投影。工具操作使用沙箱命名空间里的目录，文件 API 另用逻辑根。 |
| 显式删除环境 | 有 hosted 会话引用返回 409。否则先停止，再核对无引用后删绑定，保留工作区数据；停止无法确认时保留绑定。 |
| 删除会话 | 最后一个引用释放且复核无新绑定后才尽力停止沙箱。错误上报与会话删除收据按各自的事实处理。 |

会话级 Vault 环境有更严格的独占和停止要求。普通环境的预留、共享与删除契约见 [环境测试](../../peri-swarm/tests/it/openai_environments_test.rs) 与 [删除竞态](../../peri-swarm/tests/it/openai_environments_delete_test.rs)。

## 调用方声明

调用方用 `tools` 或 `agent.tools` 提交 HTTP MCP server；若同时提供，两者必须相同。网关规范化 server 名称、URL 和 headers，保存声明以便重载。首建与 load 均从同一份声明生成 ACP `mcpServers`；网关保留 `require_approval`、`allowed_tools` 等声明，本部署不会据此实施工具过滤；工具调用和实际审批仍走宿主控制链。保存的 Agent 与自动化引用也沿用创建时冻结的 MCP 声明，恢复同一会话不会改读注册表。

`defer_loading` 是 Peri 的 server 级布尔扩展。缺省或 true 维持 deferred，模型通过 ToolSearch/ToolInvoke 发现与执行；false 将该 server 的工具直接列入模型 schema，名称仍为 `mcp__{server}__{tool}`。ACP 显式键 `_meta["peri.openai.defer_loading"]` 是提升依据。非法类型在 HTTP 层拒绝。普通 server 连接可后台完成，direct 不保证第一轮已经看到；内部 workspace 是独立的系统 MCP，其连接按宿主规则等待。[声明装配](../../peri-swarm/src/actor/runtime.rs) · [工具出口](23-mcp-builtin-routing.md)

hosted 的内部 server 名固定为 `workspace`。桥使用冷快照回答握手和工具清单，首次真正的 `tools/call` 合并并发启动。宿主显式启用 `lazy_workspace` 时跳过冷启动的指令、资源与任务探测，首个真实调用之后再尝试一次资源发现；发现失败记录诊断，不把已工作的会话标为失败。已缓存的 client 资源快照不会在此处被覆盖。[MCP 注入测试](../../peri-swarm/tests/it/mcp_injection_test.rs)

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

材料只在同宿主私有 Unix socket 与已验证的 SRT provider 间交接。普通 MCP/HTTP 桥拒绝 Vault 专用 namespace。关开关、actor 休眠或桥重启都不构成旧进程停止证明；恢复需核对持久 reservation、workspace 和 provider 确认旧范围全部退出。Linux 委派的 cgroup v2 是当前 Vault 执行边界，macOS 和跨主机接管没有该保证。Vault 本地契约、真实库、TLS、真实模型与部署验证分别登记于 [Vault 验收边界](../verification/feature-acceptance.md#历史记录的验收边界)。

[返回 60 Swarm 托管宿主](60-swarm-host.md) · [设计目录](README.md)
