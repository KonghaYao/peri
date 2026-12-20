# MCP package 代码索引

更新：2026-12-18

Builtin MCP 的工具与 server handler 由独立 crate 持有；配置来源 I/O 由独立 `peri-mcp-config` 数据面持有，session MCP 实例注册、配置投影、transport、宿主 context、policy 与生命周期仍由 `peri-middlewares` 装配。每个 crate 的依赖方向面向 `peri-mcp-common`、`peri-agent` / `peri-acp-types` / `peri-resources` 等稳定能力接口，不依赖 `peri-middlewares`。

Workspace 后台任务的资源结算以 `workspace/src/shell_tasks.rs` 为准：owner 在进程退出、管道回收和终态通知完成后结算；会话释放只取消 TaskManager 已知 external task 并等待 settled。Workspace 自身没有 scope close barrier、旧 owner 扫描、连接重建或跨进程恢复；generic 模式无 owner，不参与 session 隔离。宿主恢复时按 owner 调用 `shell_task_list` 重新发现仍存活的 Shell 并建立当前订阅（见 [peri-middlewares](peri-middlewares.md) 的 `client/workspace_watch.rs`），这不是 Workspace 进程的自我恢复。

宿主侧入口见 [`peri-middlewares` 代码索引](peri-middlewares.md)。本文是插件包的当前路径索引；设计契约见 [`architecture-contracts.md`](../standards/architecture-contracts.md) 与 [`MCP 适配目标设计（v4-part-1）`](../design/22-mcp-admission.md)。v5 单出口 `peri` 与 capability router 已实现于 `peri-middlewares`（`mcp/builtin/router.rs`），宿主默认装配为单出口，`PERI_MCP_BUILTIN=legacy` 保留七实例回滚（M4 截止）；见 [`MCP v5 单出口目标设计`](../design/23-mcp-builtin-routing.md)。

Workspace git ref 更新由 `workspace/src/workspace/workspace_mcp_server.rs` 在 MCP 通知
`_meta["peri/messageKind"]` 中逐条声明 `info`；其他 MCP server 可按同一字段声明
`info` 或 `defer`。类型字面量与键在 `peri-acp-types/src/mcp.rs` 统一定义。

## Package 路由

配置数据面以 `ConfigurationClient` 为入口（`local` 进程内 duplex、`connect_tcp`
远程），在专用线程上同步转发；`install_client` 允许宿主注入实现。本地部署使用跨进程写锁及现有 server。

配置数据面还提供 `ConfigurationClient::read_environment`（`ReadEnvironment`）：
只按名称读取 provider 环境，缺省与非法名称/编码区分，不回落计算宿主。
该数据面还提供 `write_text_if_unchanged`：expected 正文字节 CAS，进程与按目标路径
协调的跨进程锁覆盖比较和 atomic replacement；不合作编辑器与跨文件事务不在保证内。
[`peri-config`](peri-config.md) 已持有核心 settings/provider/MCP/Langfuse/UI 的纯 typed
规则与资源开关 projection、scoped snapshot/revision/explain/updateCAS；输入 provider 不获得组装权威。

Workspace Shell Tasks 的归属只有一个身份：`_meta["peri/taskOwner"]`，值 = 直接发起会话的
session id。Peri 宿主只为 builtin workspace 与 `WorkspaceRemote` 注入该字段；通用 MCP 客户端
不发送任何 `peri/*` 元数据时走 generic 模式，7 个基础工具照常可用，后台任务不做 session 隔离。
owner 只是身份，不是秘密或 capability：没有 token 表、签发/解析或调用一致性校验，远程部署
依赖连接级认证。wire 契约见 `mcp-packages/workspace/src/workspace_tasks_wire_test.rs`（含 `workspace_tasks_wire_test/tasks_update.rs` 的 `tasks/update` 用例）；`input_required` 的待答请求状态与答复原子校验在 `workspace/src/shell_tasks/input_requests.rs`，未知 task/key、空批次或重复 key 返回 `-32602`，全部答完后任务回到 `Working`。owner
随会话/thread 身份存在，宿主重启后可按同一 owner 重新查询仍存活的 Shell，但不会重建旧进程、
旧连接或补播停机事件；Workspace 自身不扫描旧任务恢复归属。
插件生命周期、hook 格式、OS 执行环境与存储 locator/credentials 仍按专属边界维护。

| 能力 | crate 与入口 | 主要实现 | 说明 |
| --- | --- | --- | --- |
| ChatGPT plan 模型认证 | `peri-mcp-credentials`：`credentials/src/model_auth/client/chat_gpt_auth_manager.rs`、`credentials/src/model_auth/server.rs`、`credentials/src/model_auth/callback.rs`、`credentials/src/model_auth/oauth.rs`、`credentials/src/model_auth/jwt.rs`、`credentials/src/model_auth/store.rs` | `ChatGptAuthManager::{begin_login,status,finish_login,logout}`、`peri/chatgpt_auth`；Unix 文件锁与原子存储 | 宿主专用 MCP 控制面，不进工具目录；验证身份、PKCE/OIDC、刷新与注销。刷新开始前的锁等待可取消；开始后由独立 task 持账户锁完成接收、身份校验与原子保存，调用方取消只结束等待，同账户注销串行清理；网络超时仍可能留下未知结果，进程或 runtime 退出不保证任务完成。`begin_login`/`status` 与 finish/logout 一样接收 `CancellationToken` 并传入在途 MCP 请求；取消只停止等待，不宣称远端授权已撤销。TUI 与 `peri auth chatgpt` 都在宿主进程内调用同一 manager，不解析 CLI stdout。与 MCP server OAuth 的 `mcp_oauth_credentials` 存储分开，无数据库结构变更。操作见 [Responses 指南](../reference/openai-responses.md)，相邻测试含真实 MCP、模拟 issuer、跨进程轮转和成功令牌日志隔离。 |
| 配置数据面 | `peri-mcp-config`：`mcp-packages/config/src/lib.rs`、`mcp-packages/config/src/client/configuration_client.rs`、`mcp-packages/config/src/server/configuration_mcp_server.rs`；契约 `peri-acp-types/src/configuration.rs` | `ConfigurationClient`、`ConfigurationMcpServer`、`config/execute`、`write_text_if_unchanged` | 独立 bootstrap byte/env/path I/O 与字节 CAS，合作写者共享跨进程锁；不决定 typed 规则或发布 snapshot。默认 duplex，可首次访问前选 TCP provider，不新增 daemon/model 工具，不回落本机；core 权威见 [peri-config](peri-config.md) |
| MCP 通用映射 | `peri-mcp-common`：`mcp-packages/common/src/lib.rs` | `server_info`、`rmcp_tool_from_base`、`list_tools_of`、`invoke_tool_call`、`parse_optional_u64`；`failure.rs`、`result_mapping.rs`、`process_env.rs` | 多个实例共用的 server metadata、schema 映射、IF-D14 结果映射、保留实际原因的失败类型和 process environment lock；不依赖宿主 middleware。 |
| 只读上下文归档服务 | `peri-mcp-common`：`mcp-packages/common/src/context_archive/context_archive_mcp_server.rs` | `ContextArchiveMcpServer` | 仅注入会话绑定的 `ContextArchiveReadPort`，公开 ReadContextArchive 的 schema 与 tools/call；模型请求不含 session ID，不持有可写 transcript；客户端与生命周期位于 `peri-middlewares/src/mcp/context_archive/read_context_archive_tool.rs`，端到端回归 `context_archive_test.rs`。 |
| Agent 定义格式 | `peri-mcp-core`：`peri-mcp-core/src/agent_definition/` | `ClaudeAgent`、`ClaudeAgentFrontmatter`、`ToolsValue`、`parse_agent_file`、`frontmatter`（`split_frontmatter` / `frontmatter_json` / `frontmatter_summary`） | 本地与远端 MCP Agent 共用的纯数据与 Markdown/YAML 解析，不扫描目录、不读取文件、不签发授权；保留 omitted / explicit zero / allowlist 三态。`frontmatter` 纯函数同时供 workspace 技能/本地 agent 与 web 实例的 builtin agent 资源面使用。workspace 提供扫描与原始资源，宿主 registry 消费定义并按来源实施信任、批准和执行策略；不向计算核心添加 YAML 依赖。 |
| Workspace 宿主读取与回退 | `peri-mcp-workspace`：`mcp-packages/workspace/src/{image,file_observation,file_rewind}.rs` | custom request `image/read` / `workspace/readText` / `workspace/readMention` / `workspace/rewindFiles`，由 `workspace.rs::on_custom_request` 分派 | 图片附件、归因正文和 `@path` 内容由工具环境读取，关闭/不可得不回落宿主磁盘；模型面 `Read` 对 `.png`/`.jpg`/`.jpeg`/`.gif`/`.webp` 复用 `image/read` 的 magic 判定与 10 MiB 上限（低于 transcript 16 MiB 单次持久化预算），返回 MCP image content（文本投影保留路径与 mime），Agent 工具消息再把 raw 图片块附加给多模态协议；`workspace/readMention` 按含端点行范围（起止相同仍读该行，回归见 `file_observation_test.rs::mention_equal_range_endpoints_returns_requested_line`）+ 行数上限 + 模型可见正文的 UTF-8 字节预算读取（按行跳读，不整文件进内存），截断返回 `truncated` 与可继续读取行号；项目指令 `@import` 展开共享累计读取预算，最终文本另有字节预算与有界截断说明，`scan_local` / `read_bounded_text` 区分「正常不存在」与读取/编码/超预算错误。Rewind 的 Write/Edit pre-image 由 Workspace 在成功调用时按 `{owner, toolCallId}` 记录；`workspace/rewindFiles` 用同一键恢复并校验调用后的内容，缺少镜像或内容已被外部修改即拒绝（不删文件、不回退 HEAD），Edit 无镜像时退回 old/new 自包含反转；owner 可选，存在 `_meta["peri/taskOwner"]` 时按 owner 准入；ACP 只编排历史。 |
| Workspace 输出与分支 | `mcp-packages/workspace/src/{output_store,git_branch}.rs`；契约 `peri-acp-types/src/workspace_output.rs` | `output/store`、`workspace/gitBranch`；`resources/read` 的 `peri-output://` URI | 输出仅在工具环境持久化；URI 绑定实例，路径供同一环境的 Read 分页；不增加模型工具。宿主适配 `peri-middlewares/src/mcp/client/output_store.rs` 与 `peri-middlewares/src/workspace_io.rs` 门控会话可见性、关闭与换代，不可得不回落本机；git 超时与进程树清理归 provider。 |
| Web | `peri-mcp-web`：`mcp-packages/web/src/lib.rs` | `WebMcpServer`、`web_fetch.rs`、`web_search.rs`、`web_common.rs`、`agents.rs`、共享的 `../common/src/agents/explorer.md` | 公共工具面为 `WebMcpServer`、`WebFetchTool`、`WebSearchTool`；工具描述位于 `src/descriptions/`；后端地址与可选 Bearer 凭据经 MCP 实例 env（`WebMcpServer::with_instance_env` → 各工具的 `from_instance_env`，变量名见 `docs/standards/environment-variables.md`）。独立 web MCP 由 `agents.rs` 发布 `agent://builtin/explorer/agent.md`（scope = builtin、`io.peri/frontmatter` 投影），能力位声明 `resources`；定义随 web 实例可用性开闭，宿主 Agent registry 只信任宿主绑定的 builtin 实例来源。 |
| Artifact | `peri-mcp-artifact`：`mcp-packages/artifact/src/lib.rs` | `ArtifactMcpServer`、`ArtifactTool`、`ArtifactClient` | 上传协议与 Markdown 转 HTML 归该 crate；模板位于 `src/descriptions/md_to_html_template.html`。 |
| Cron | `peri-mcp-cron`：`mcp-packages/cron/src/lib.rs` | `CronMcpServer`、`scheduler.rs`、`tools.rs` | `CronScheduler`、`CronSchedulerPortHandle`、scheduler types 与任务管理工具由该 crate 导出。`cron://jobs` / `cron://triggers` 由标准资源读取；`cron_toggle` 与宿主专用 `cron_acknowledge` 走工具调用。宿主 tick task 的 spawn、join 与 reconnect 仍归 `peri-middlewares` runtime。 |
| Monitor | `peri-mcp-monitor`：`mcp-packages/monitor/src/lib.rs`、`mcp-packages/monitor/src/server/monitor_mcp_server.rs`、`mcp-packages/monitor/src/state/monitor_state.rs`、`mcp-packages/monitor/src/buffer/event_buffer.rs`、`mcp-packages/monitor/src/tools.rs` | `MonitorMcpServer`、`MonitorState`、`EventBuffer` | command source：`monitor_start` 返回标准 MCP Tasks 句柄，`monitor_read` / `monitor_stop` / `monitor_list` 为模型工具（共 4 个，无 host-only 工具）。任务与事件纯内存、按 `_meta["peri/taskOwner"]` 过滤；`alert` 命中累计为 `alertMatched` 并更新 `lastAlertSeq`，经 `tasks/get` 顶层 `_meta["peri/monitor"]`（camelCase，含 `label`，不含事件正文）投影；宿主任务订阅每 2 秒轮询并投递 Defer（运行中 alert 30 秒合并；任务终态投递一条终态提醒并合并未报告命中）。ring buffer 固定 16 KiB/事件与读取上限，active/terminal 环共享 32 MiB 实际存储预算（超压淘汰计 `dropped`）；终态 5 分钟到期、每 30 秒主动回收，`stop` 保留分页；过小 `max_bytes` 仍返回一条完整事件并置页级 `truncated`（该标志表示触达读取上限，不承诺还有剩余事件，也不是事件正文被截断）。设计见 [Monitor 任务](../design/26-monitor-mcp.md)；宿主订阅见 [peri-middlewares 索引](peri-middlewares.md)。 |
| Board | `peri-mcp-board` | `BoardInstanceInput`、`BoardMcpServer`、`Domain` 与 `Factory` 管理内嵌项目、执行租约、成员与投递。 |
| Workflow | `peri-mcp-workflow`：`mcp-packages/workflow/src/lib.rs`、`mcp-packages/workflow/src/server/workflow_mcp_server.rs`、`mcp-packages/workflow/src/resources.rs`、`mcp-packages/workflow/src/input.rs` | `WorkflowMcpServer`、`WorkflowInstanceInput`、`resources.rs`（`RUNS_URI`/`TASKS_URI`/`read_payload`/`update_uri`） | 9 个工具（3 个模型工具，`WorkflowAgentResult`/`WorkflowTaskObserved`/`WorkflowAgentClaim`/`WorkflowConsumerReady`/`WorkflowCompletionAck`/`WorkflowClose` 为鉴权的宿主工具）与 6 个资源 URI（含 `workflow://background-tasks`） 归该 crate；行为委托 `peri-workflow` 的 `WorkflowRuntime`；宿主接线（池消费、`WorkflowTaskConsumer`、关闭集不 spawn）在 `peri-middlewares`/`peri-acp`，见各自索引 |
| Workspace | `peri-mcp-workspace`：`mcp-packages/workspace/src/lib.rs` | `WorkspaceMcpServer`、`workspace.rs`、`git_watch.rs`、`resources/`、`filesystem/`、`terminal.rs`、`fuzzy.rs`、`shell_hints.rs`、`filesystem/path_hints.rs`、`filesystem/glob_patterns.rs` | 文件、目录、搜索和 Bash 工具的 handler 与实现归该 crate；`git_watch.rs` 持有 `workspace://git/ref` 资源的采样状态机与正文，订阅面（`list_resources` / `read_resource` / `accepted_subscription_filter` / `listen`）在 `workspace.rs`，只在成功的 `tools/call` 后采样且**无订阅者不采样**；输出持久化使用 `peri-mcp-common::shell`，纯截断复用 `mcp-packages/common/src/shell.rs` 的 `persist_truncated_output`；common 的 `shell_executor.rs` 承载本地后台执行，`shell_output.rs` 承载两路 tee 输出，Agent 仅通过 `ShellExecutor` 注入端口消费。Grep 的 `glob` 与 Glob 的 `pattern` 共用 `filesystem/glob_patterns.rs` 的编译点：`{a,b}` 交替在那里展开，非法语法在遍历前报错（不再静默丢弃过滤器）。失败点的可行动诊断（路径 did-you-mean、glob 语法、命令未找到的 PATH 候选）也归该 crate，见下节。builtin Agent 静态表 `resources/builtin.rs::BUILTIN_AGENTS` 发布 coder / explorer / general-purpose / lead / plan / verification；explorer 与独立 web 实例共用一份定义。 |
| Workspace 资源面 | `peri-mcp-workspace`：`mcp-packages/workspace/src/resources/workspace_resources.rs` | `resources/{mod,skills,agents,instructions,builtin,scan,path,frontmatter}.rs`；URI/`_meta`/DTO 契约在 `peri-acp-types/src/workspace_resources.rs`，skills 扩展键在 `peri-acp-types/src/skills.rs` | skills / agents / 项目指令的扫描与只读提供（`resources/list\|read\|templates/list`、`skills/list\|get`）。`skills/*` 在 rmcp 3.9.0 起是类型化请求（`list_skills` / `get_skill`，结果带 `resources[].size`，provider 侧不再经 `on_custom_request`）。`WorkspaceResourcesInput` 构造期注入：skill 根为 User/Project/Plugin（带 `plugin_name`），builtin 静态资产唯一副本在 provider，由 core `snapshot.resources().disable_bundled_skills` 经资源输入控制，正常 consumer 不重读全局关闭位；`skillsDir` 全局根装配已删除。会话装配也注入 Agent 项目/插件根、指令与 meta 面；未装 provider 不声明 skills 扩展。未知 URI `-32602`、不存在 `-32002`；不注册技能工具，宿主 `SkillTool`/`DiscoverSkillsTool` 仍聚合来源。 |

## 宿主与插件边界

Workspace 后台 Bash 当前运行时入口：`workspace/src/shell_tasks.rs`（含 `shell_tasks/input_requests.rs` 的 `tasks/update` 答复消费）持有任务状态并通过 `workspace.rs` 实现 `tasks/get|update|cancel`、`subscriptions/listen` 的 `taskIds` 通知；`peri mcp-start peri --capability workspace --stdio|--http`（进程内；通用 serve 在 `common/src/standalone.rs`，能力工厂在 `peri-middlewares/src/mcp/builtin/standalone.rs`）与 builtin dispatch 都构造 `WorkspaceMcpServer::standalone`，独立 worker 二进制已删除。Peri 的客户端能力声明在 `peri-middlewares/src/mcp/client/service.rs`，工具回执与订阅消费在 `peri-middlewares/src/mcp/tool_bridge.rs`、`mcp/client/subscription.rs`。ACP 会话装配不再向 Workspace 注入 TaskManager/完成回调。`WorkspaceInstanceInput` 只保留在直接构造器供旧工具测试使用，尚非编译依赖清理。后台 shell 启动失败在模型面只投影分类（launch worker panic/取消、注册表并发上限背压、未分类兜底），模型响应与该错误映射处的 tracing 均不输出底层 boxed error / JoinError 自由文本，tracing 保留稳定 failure_class；并发上限是独立背压，不因该投影改变。

会话任务 owner 的入口在 `peri-mcp-core/src/task_owner.rs`（`TASK_OWNER_META_KEY` / `THREAD_OWNER_META_KEY`、`task_owner_from_meta` / `thread_owner_from_meta`）与 `workspace/src/shell_tasks.rs`、`workspace/src/workspace/workspace_mcp_server.rs`：`WorkspaceMcpServer` 不持有 authority，每次请求从 `_meta["peri/taskOwner"]` 读取可选 owner，并从 `_meta["peri/threadOwner"]` 读取可选 thread owner（与 taskOwner 并列；宿主对会话作用域请求同时注入两者，当前 ACP 会话身份即 thread 身份）；后台 Bash、`tasks/get|cancel` 与 `subscriptions/listen` 的任务事件在 owner 存在时按 owner 过滤，模型不能通过工具参数伪造身份。恢复查询面 `shell_task_list`（入参可选 `owner`，出参 `{unknown,detail,tasks:[{taskId,owner,threadOwner,state,startedAt}]}`）只走 `tools/call`、不进 `tools/list`（模型面仍是七工具）；`owner` 同时匹配 `peri/taskOwner`（session id）与 `peri/threadOwner`（thread id），两种直接身份任一相等即命中，不扫描子树（恢复提醒按 thread id 查询，恢复监听与工具面按 session id 查询）。内部状态不可用时返回 `unknown:true` + `detail`，不返回空列表或 MCP 错误。没有 owner 的 generic 模式不参与 session 隔离。已无 per-session token、`TaskScopeAuthority`、`validate_current_invocation` 或 `workspace/taskFence` 执行代际协议；也不再提供 `workspace/taskSnapshot|taskChanges|taskClose|taskOpen` 自定义生命周期（epoch、close barrier、连接重建恢复一并删除），旧客户端得到标准 method-not-found。终态 transition 由 owner 固定；`tasks/cancel` 只置 cancellation requested，executor 清理完成才发布 Cancelled。终态记录、结果对象与 owner/thread 索引在完成后保留 5 分钟，`tasks/get` 的 `ttlMs` 为有限值（创建至完成耗时 + 保留窗），到期后由空闲扫描或下一次读写释放，过期任务返回 unknown task 而不是陈旧结果；活动任务、取消与终态通知交接不受影响。独立 CLI 缺省即通用 MCP 服务，不要求任何 `peri/*` 元数据，也已删除 `--trusted-task-scope`；显式 owner 只能经请求 `_meta` 传入。`workspace/rewindFiles` 保留非标准能力：客户端计算变更集，服务端校验并应用（Write 需要本次调用记录的 pre-image，缺失即拒绝；Edit 可用 old/new 自包含回退），owner 可选。会话释放只取消 TaskManager 已知 external task 并等待 settled，不做 snapshot/close barrier。无认证独立 HTTP CLI 缺省只绑 loopback；显式 `--host` 允许非 loopback（无认证），跨主机只能在隔离网络或受信传输下使用。目标语义见 [Session 异步任务架构](../design/16-session-async-tasks.md)。

- `peri-middlewares/src/mcp/builtin/builtin_registry.rs` 持有 builtin 配置 overlay、实例关闭策略与名称映射；`dispatch.rs` 构造新 crate 导出的 handler。
- `context.rs` 持有注入给 server 的宿主上下文，`runtime.rs` 持有内存 transport、server task 与有界关闭；Cron tick 监督也在这里。
- `peri mcp-start peri --stdio|--http [--host HOST] [--port PORT] [--workspace DIR] [--capability <name[,name...]|all|none>]`：七项能力全部进程内服务（HTTP 为 `/mcp` 的 Streamable HTTP）；`workflow` 无 ACP Host 时是 slot-only，运行时未绑定即返回 typed error。选择也可来自 `<workspace>/.mcp.json` 的 `mcpServers.peri.x-peri.capabilities`（键名待生态复核），由 `peri-config/src/mcp_capabilities.rs` 解析，优先级 CLI > `.mcp.json` > 默认（全开）；旧六条目映射到能力开关，旧 `*Middleware` 键保留为确定性映射 adapter（M4 删除）。选择结果由 `peri-middlewares::mcp::builtin::router` 的单出口聚合；旧的 `mcp-start <instance>` 只是 CLI adapter，映射为单能力，不启动独立实例。
- `peri-acp-types` 持有 builtin 实例与工具声明、名称及 direct/deferred 策略。插件 crate 不复制这些策略表。
- 各插件 crate 内测试覆盖工具行为、handler 路由和 RMCP wire；host transport、dispatch、bridge、policy、tick 与 pool lifecycle 测试留在对应宿主 crate。
- 内置派发技能位于 `resources/builtin/skills/{multitask,ultracode}/SKILL.md`。`multitask` 要求主线程先登记契约、读取目标定义，再把项目准备和实际探针交给执行者。见[协调行为回归](../verification/multitask-coordination.md)。
- 只有 `ultracode` 列出内置 Agent 的命令能力表。`resources/builtin_skill_capability_test.rs` 按 workspace 和 web 两份 `BUILTIN_AGENTS` 核对表格，并检查工具收窄与缺失。实际可用工具仍受宿主限制。`explorer` 继承工具，只读由提示词约束。
- 失败恢复指引由工具在失败点生成（`ToolFailure { recovery, detail }`），宿主不做事后文本匹配：路径候选在 `workspace/src/filesystem/path_hints.rs`（Read / Edit / Glob / Grep / folder_operations 的"目标不存在"分支；Edit 的 `old_string not found` 文本失败除外），命令候选在 `workspace/src/shell_hints.rs`（exit 127 + command-not-found 文案，或 exit 1 + PowerShell `FullyQualifiedErrorId: CommandNotFoundException`），两者共用 `workspace/src/fuzzy.rs` 的 Skim 排序。原 `peri-agent` / `peri-middlewares` 的 error_suggest 框架已删除。
- Bash 完成路径的执行证据描述**整个进程组**，不是前台 shell：组内仍有成员时状态为 `running`（有 task_manager，已登记并带 `task_id`）或 `unknown`（无 task_manager，无法登记），两种情况都不声明退出码；只有组已结束才声明退出码。判断来自 `ShellExecutionGuard` 的进程组观测，不用 `command.contains('&')` 之类的命令文本启发式（`&&`、`2>&1` 不产生脱离进程）。回归在 `workspace/src/terminal_process_group_test.rs`。

## 验证

文件工具测试位于 `workspace/src/filesystem/{read,edit,write,mod}_test.rs`：Read/Edit 的 Unix 权限失败保留实际诊断与原文件；Write 的提交失败不得创建目标目录；路径解析 fixture 使用独立临时目录。行为回归：`./scripts/cargo-rmcp-patched.sh test --locked -p peri-mcp-workspace --lib -- filesystem::`。Unix 权限用例需要非特权执行用户，不以非 Unix 空分支冒充通过。

```bash
cargo test -p peri-mcp-config --lib
cargo test -p peri-mcp-web --lib
cargo test -p peri-mcp-artifact --lib
cargo test -p peri-mcp-cron --lib
cargo test -p peri-mcp-workspace --lib
cargo test -p peri-mcp-workspace --lib -- git_watch
cargo test -p peri-mcp-workspace --lib -- resources
cargo test -p peri-middlewares --lib -- mcp::builtin::dispatch
cargo check -p peri-mcp-common
cargo clippy -p peri-mcp-common -p peri-mcp-web -p peri-mcp-artifact -p peri-mcp-cron -p peri-mcp-monitor -p peri-mcp-workspace --all-targets -- -D warnings
```

Agent 定义与任务 scope 的规则及测试归 `peri-mcp-core`，`peri-mcp-common` 只 re-export；运行 `cargo test -p peri-mcp-core --lib`。`peri-mcp-common` 的 shell/输出契约测试仍运行 `cargo test -p peri-mcp-common --lib`。宿主 runtime/dispatch 回归用 `cargo test -p peri-middlewares --lib -- <module_filter>`；筛选器应指向宿主测试模块，不再指向已迁入 package 的 handler 或工具模块。当前模块名见 `peri-middlewares/src/mcp/mod.rs`。

## Board 包

- `mcp-packages/board/src/input.rs` 使用宿主绑定的工作区和会话，`server.rs` 区分模型、宿主消费者和人类操作，`schema.rs` 声明模型工具。`domain/query.rs` 的 `summary` 视图返回各状态完整计数与最多 `SUMMARY_TASK_LIMIT`（6）条 failed、blocked、claimed 任务，顺序与 `tasks sort=state` 一致；其余状态只计入 counts，完整列表仍使用 `tasks`。
- `domain.rs` 与 `domain/` 封装 rs-board，`factory.rs` 处理成员和投递。项目数据的读写只在包内发生。调度只约束同演员、非空同名 `resource`、员工单任务与外包上限，不按 `kind` 判定读写并发；`actors_conflict` 是宿主与包共用的演员冲突裁决。
- `mcp-packages/board/src/storage.rs` 实现共享 SQLite 主文件的 `Backend`/`BoardTx`：每个 Peri 进程直接打开 `~/.peri/board.sqlite`，按 `board_id` 逻辑隔离快照、事件、计划、认领凭证、成员、订阅游标、投递回执与长结果；无项目 owner 租约与本地 readiness，任务认领由租约、epoch 与 `peri_attempt` 唯一部分索引 `peri_live_attempt` 围栏；写事务只在获取 `BEGIN IMMEDIATE` 阶段做 3 次有界退避并返回 `board_busy`，回调与已提交结果不重放；同一数据库路径与项目在进程内共用一个工作实例。
- `mcp-packages/board/src/storage/database.rs` 定义 schema v2（`application_id=0x5045_5242`（`PERB`）、`user_version=2`、`boards(board_id TEXT PRIMARY KEY) STRICT`，无 owner 列或过渡对象，其余 8 表与既有索引不变）与 v1→v2 迁移：精确校验旧形状、写私有可恢复备份 `board.sqlite.v1.bak`（SQLite Backup，DELETE 日志模式），在单个 IMMEDIATE 事务中重建 `boards` 并校验 v2 形状、9 表行数、事件一致性、外键与 `integrity_check` 后写 `user_version=2`；失败回滚保留 v1/备份，并发 opener 仅迁移一次，拒绝形状/格式不匹配（`incomplete Peri Board database schema` / `unsupported Peri Board database format`），旧二进制对 v2 返回不支持。回归 `storage/database_test.rs`（6 个迁移/备份/回滚/拒绝/并发用例）、`storage/storage_test.rs`（共享文件、无 owner 租约、busy 重试、`data_version`）、`input_test.rs`（跨连接提交唤醒 `updates` 且无重复）与 `server_process_test.rs`（`multi_process_direct_board_acceptance`，以及 30 秒真实租约的 `#[ignore]` `multi_process_lease_expiry_requires_reconciliation`）；跨进程变更由 `domain.rs` 以 100ms `PRAGMA data_version` 短轮询转成 `server.rs` 的 `board://changes` 失效信号。
- `domain/results.rs` 保存自由长度结果：任务结果与线程证据记录完整 trim 文本，不生成截断摘要标记；超过 1000 UTF-16 单位时另将未裁剪的原始 UTF-8 字节写入 `peri_result`；`BoardStatus(view=result)` 按 `taskId`/`epoch` 校验所属会话与已结算尝试，以固定 8192 字节页与游标在 UTF-8 字符边界分页（分页只是读取/传输方式），旧版截断摘要记录仍可读取且不删除旧数据。超过 64 KiB 的投递在提醒侧改用 `BoardStatus view=result` 指针，避免超过 SystemReminder 正文上限（见 `domain.rs` 的 `MAX_DELIVERY_TEXT_BYTES`、`domain/routing.rs` 与 `factory.rs`）。
- 运行 `scripts/check-mcp-data-boundary.sh` 与 `cargo test -p peri-mcp-board`。真实模型和界面检查见 [Board 验收](../verification/board-dogfood.md)。
