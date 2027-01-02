# Peri 环境变量控制表

本表是 **Peri 主产品及随附运行组件的具名环境变量权威入口**；TUI 专属变量的权威明细独立放在 [TUI 环境变量控制表](tui-environment-variables.md)。现行行为仍以代码和契约测试为准；修改变量的名称、取值、优先级、默认值或作用范围时，须在同一变更中更新对应表。这里不收录测试夹具、构建脚本、`side-projects/`、SDK 示例的专用变量，也不把任意传给子进程的变量误认为 Peri 开关。

### ENV-CATALOG-001

- **Scope**：Peri 主程序、运行时 crate 和随附 MCP 组件中读取的具名环境变量。
- **Rule**：新增、删除或改变环境变量控制行为时，同步更新本表或 TUI 专属表中的作用、有效值、默认/优先级及消费入口；其他文档只保留任务相关说明并链接相应表，不维护第二份完整清单。名称由部署方动态指定的变量按“动态入口”说明，不逐个登记具体名称。
- **Verify**：检索生产代码的 `std::env::var`、`var_os`、`get("...")`、Clap `env =`、`ENVIRONMENT_KEYS` 及相关常量，对照本表；`git diff --check`。

## 配置来源与优先级

`peri-config` 的具名配置变量通过 configuration MCP 数据面按名称读取；本地默认部署读本机进程环境，远端配置部署读该 provider 的环境，不能假定总是计算进程的 OS 环境。TUI 启动时还会从 Peri settings 的 `config.env` 和 Claude settings 的 `env` 向进程注入**尚不存在**的字符串变量；已有进程变量不会被覆盖。以下各行的“环境变量”均指相应消费入口实际读到的值。模型环境组合指定初始 provider 与档位，显式会话模型选择仍由会话配置控制；Langfuse 的环境值覆盖对应 settings 字段；MCP cache 合并全局 `.mcp.json`、工作区 `.mcp.json` 与环境设置，任一处为 false 即关闭，否则任一处为 true 即开启。

## 模型与 Agent

模型凭据与 API 地址来自 settings 中配置的 provider。`ANTHROPIC_*`、`OPENAI_*` 不再控制 Peri 的模型连接；Claude settings 导入和独立 E2E judge 的同名输入不属于 Peri 模型选择。

| 变量 | 控制什么；有效值与缺省行为 | 消费入口 |
| --- | --- | --- |
| `MODEL_PROVIDER` | 与 `MODEL_TYPE` 同时设置；值为 settings 中精确匹配的 provider ID，选中该 provider 的凭据与 endpoint。只设置其中一个或 ID 无效时模型配置不可用。 | `peri-config/src/provider.rs` |
| `MODEL_TYPE` | 与 `MODEL_PROVIDER` 同时设置；值为 `fable`、`opus`、`sonnet` 或 `haiku` 档位，从所选 provider 的 models 映射选模型（`fable` 映射缺失时沿用该 provider 的 `opus`）；该档位无模型时配置不可用。未设置这一对时沿用 active profile。 | 同上 |
| `PERI_MODEL_TRANSPORT_PROXY` | 与 `PERI_REPLAY_RUN` 同时设置；将模型 HTTP 传输显式路由到指定 HTTP(S) origin，仅允许根路径，不允许 URL 凭据、query 或 fragment。保留原 provider endpoint、model、profile、credential identity、请求体与认证流程。显式路由存在时自动会话命名照常发起，模型调用携带 `purpose="session_title"`，由回放侧按该 purpose 提供确定性响应（不消费录制 cassette）；`session/rename` 与已有标题优先的行为不变。缺省不改传输；缺一、空值或非法配置使 TUI/print/stdio ACP 启动失败，不回落直连。 | `peri-acp/src/provider/transport_route.rs`；TUI/print/stdio 部署入口捕获后随 host 注入模型工厂 |
| `PERI_REPLAY_RUN` | 显式录放运行的关联标识，与代理地址配对；非空白且最多 256 bytes。它不决定代理的 record/replay 模式，也不绕过认证。回放测试须使用隔离配置和明确的合成凭据。会话创建、恢复与模型切换继承所属 host 的路由值，不在执行期重读环境。 | 同上 |
| `DISABLE_COMPACT` | **存在即生效**：关闭 Async Compact；`0` 也会触发。 | `peri-acp-types/src/compact.rs` |
| `DISABLE_AUTO_COMPACT` | **存在即生效**：关闭 Async Compact；`0` 也会触发。变量名沿用既有命名以兼容外部脚本。 | `peri-acp-types/src/compact.rs` |
| `COMPACT_THRESHOLD` | 覆盖 Async Compact 触发阈值（默认 `0.65`）；只接受 `0.0` 到 `1.0` 的有限可解析数字，超过硬顶 `0.95` 按 `0.95` 执行；非法值保留配置值。 | `peri-acp-types/src/compact.rs` |

Compact 的环境变量在宿主装配时覆盖 `config.compact`；Agent 执行链只消费装配结果。

## 启动与首次配置

| 变量 | 控制什么；有效值与缺省行为 | 消费入口 |
| --- | --- | --- |
| `PERI_HOME` | 仅此处指 MCP CLI 的全局 settings 路由；非默认显式配置路径优先，其次是去空白后的非空目录下的 `settings.json`，再回到 `~/.peri/settings.json`。全局 MCP 文件固定为该 settings 同目录的 `.mcp.json`。不代表所有存储目录都重定向。 | [MCP CLI](../../peri-tui/src/mcp_cli/context.rs)、[配置 I/O](../../peri-config/src/io.rs) |
| `PERI_INSTALL_DIR` | 安装、更新与回读使用同一目录。未设置或为空时用 `~/.peri`。 | [更新器](../../peri-tui/src/update.rs) |

## MCP、工具与会话

| 变量 | 控制什么；有效值与缺省行为 | 消费入口 |
| --- | --- | --- |
| `PERI_MCP_CACHE` | MCP 响应缓存开关；`true/false`、`1/0`、`on/off`，忽略首尾空白和大小写；非法值报配置错误。环境值不强制覆盖文件中的 false；全部缺省时启用。 | `peri-config/src/mcp.rs` |
| `PERI_MCP_BUILTIN` | 选择内置 MCP 装配：缺省及 `on` / `1` / `v5` 使用单一 `peri` 出口；`legacy` / `v4` 为迁移期独立实例回滚；`off` / `0` 不自动注入内置能力。未知值告警并使用单出口。浏览器 worker（无进程内 builtin）恒为零注入，不读取本变量；显式配置的 remote workspace 仍按 url 注入。关闭 workspace 能力时不再提供内置文件、终端和资源能力；`--bare` 同样受此开关影响。 | `peri-config/src/mcp.rs`、`peri-middlewares/src/mcp/builtin/mod.rs` |
| `PERI_MCP_APPS` | stdio ACP 的 MCP Apps deployment profile；支持 MCP Apps 的客户端启动 Peri 时携带此变量，**存在即启用**，空串或 `0` 也启用；缺省关闭。Peri 提供 ACP relay，客户端负责 Apps UI。 | `peri-acp/src/host/stdio/mod.rs` |
| `PERI_ASK_USER_TIMEOUT_SECS` | AskUser 等待 ACP 客户端回答的超时秒数；无效或缺省为 300 秒，`0` 为无限等待。适用于 TUI 和 stdio 共用 broker。 | `peri-acp/src/broker/transport_broker.rs` |
| `PERI_MACHINE_ID` | 当前机器的 session environment 身份覆盖；必须为 UUID，解析后规范化，首次初始化后进程内缓存；缺省使用本机 `~/.peri/machine-id`。 | `peri-resources/src/sessions/machine.rs` |
| `PERI_DB_PATH` | 宿主启动时向 hooks / 插件 MCP 子进程导出的本机会话 SQLite 绝对路径（默认库或 `--db-path`）；远程 locator 不设置，进程内已有同名变量会被本次解析结果覆盖。**宿主内部设置，不是用户开关**。 | `peri-tui/src/main.rs` |
| `PERI_ARTIFACTS_URL` | Artifact MCP 实例 `env` 中的上传服务地址；缺省使用内置公共服务。Peri 宿主只透传实例环境。 | `mcp-packages/artifact/src/client.rs` |
| `PERI_ARTIFACTS_TOKEN` | Artifact MCP 实例 `env` 中的上传 token；缺省使用公共服务协议标识。宿主不解释、不记录值。 | 同上 |
| `PERI_WEB_SEARCH_URL` | Web MCP 实例 `env` 中的搜索后端地址；缺省使用内置公共服务。Peri 宿主只透传实例环境。 | `mcp-packages/web/src/web_search.rs` |
| `PERI_WEB_SEARCH_TOKEN` | Web MCP 实例 `env` 中搜索请求的可选 Bearer 凭据；缺省或空串时不发送 `Authorization`。宿主不解释、不记录值。 | 同上 |
| `PERI_WEB_FETCH_URL` | Web MCP 实例 `env` 中的抓取后端地址；缺省使用内置公共服务。Peri 宿主只透传实例环境。 | `mcp-packages/web/src/web_fetch.rs` |
| `PERI_WEB_FETCH_TOKEN` | Web MCP 实例 `env` 中抓取请求的可选 Bearer 凭据；缺省或空串时不发送 `Authorization`。宿主不解释、不记录值。 | 同上 |
| `PERI_WORKFLOW_ARTIFACT_DIR` | 显式注入的 Workflow 包目录（`package.json` + `dist/` 入口）；仍按同一包身份、入口越界与入口 SHA-256 校验，通过后直接使用（不写入本机缓存），校验失败告警并回落本机缓存/随包来源。部署与测试的注入点。 | `peri-workflow/src/runner/artifact.rs` |

支持 MCP Apps 的客户端在启动 stdio ACP 子进程时传入 `PERI_MCP_APPS=1`。默认 v5 中，Artifact 与 Web 的后端参数配置在 `mcpServers.peri.env`（全局 `~/.peri/.mcp.json` 或项目 `.mcp.json` 的顶层 `mcpServers`；`~/.peri/settings.json` 的旧 `mcpServers` 字段不再读取）。例如：

```json
{"mcpServers":{"peri":{"env":{"PERI_ARTIFACTS_URL":"${ARTIFACT_ENDPOINT}","PERI_ARTIFACTS_TOKEN":"${ARTIFACT_SECRET}"}}}}
```

`${…}` 由 MCP 配置加载器展开。旧 `mcpServers.artifact.env` 仅在 legacy 装配生效，默认 v5 不迁移它；未配置有效 URL 时会使用公共默认服务。Web 能力启用时，v5 兼容读取旧 `mcpServers.web.env`，同名键优先使用 `peri.env`。外部 Artifact MCP 子进程使用它自己的 `env`。边界见 [v5 装配](../design/23-mcp-builtin-routing.md) 和 [Artifact 操作参考](../reference/artifact-remote-storage.md)。

### 宿主注入，不是用户开关

- [内置 MCP](../../peri-acp-types/src/builtin_mcp/v5.rs) 的 `PERI_MCP_V5_CAPABILITIES` 按注册顺序传递逗号分隔的能力名。宿主 overlay 覆盖该键，手填不能扩大权限。
- [Unix 进程登记](../../peri-process/src/broker.rs) 使用 `PERI_PROCESS_BROKER_SOCKET` 和 `PERI_PROCESS_BROKER_TOKEN` 传递监督端点与临时令牌。由受信启动器提供，不写入项目环境样例或日志。

## Langfuse 与日志

Langfuse 只有 public key 和 secret key **都存在**时才启用。以下环境值覆盖同名 settings 值。旧键（`LANGFUSE_PUBLIC_KEY`…`LANGFUSE_USER_ID`）数值解析失败时保留 settings 或默认值，不报错；新键（`LANGFUSE_SPOOL_ENABLED` 起的 spool/预算键）逐键选择胜出来源（env > `langfuse.*` settings > default），胜出值非法时记录含键名/来源/静态原因的结构化 warn（不回显原值）并使该键回退默认值，其余键与配置快照继续发布，不接受旧 `PERI_` 别名：布尔键只接受 `true/false/1/0/on/off`，压缩键只接受 `gzip/none`，整数键只接受非零十进制（零、负数、浮点、溢出、空白均拒绝）。跨键约束（input/payload 阈值与读写块不超 `LANGFUSE_MEMORY_BUDGET_BYTES`，并发槽与时限非零）在 langfuse-client 构造期校验；队列等容量的最终运行约束还由 Controller/Client 执行。`LANGFUSE_METADATA` 与 `LANGFUSE_TAGS` 只有环境变量入口，settings 不提供同名键；两者非空才写入 trace，未采样错误轮次的合成 trace 优先保留 Peri 内部字段（`synthetic_error`/`error_class`/`error_schema_version`），配置同键不覆盖。

| 变量 | 控制什么；有效值与缺省行为 | 消费入口 |
| --- | --- | --- |
| `LANGFUSE_PUBLIC_KEY` | Langfuse public key；缺省无。 | `peri-config/src/observability.rs` |
| `LANGFUSE_SECRET_KEY` | Langfuse secret key；缺省无。 | 同上 |
| `LANGFUSE_BASE_URL` | Langfuse 服务地址；缺省 `https://cloud.langfuse.com`。 | 同上 |
| `LANGFUSE_TRACE_SAMPLING` | Trace 采样比例；解析后夹到 `[0,1]`，缺省 `1.0`。 | 同上 |
| `LANGFUSE_ERROR_SPAN_ALWAYS` | 错误 span 是否始终保留；仅 `false`（不区分大小写）或 `0` 为 false，其余为 true；缺省 true。 | 同上 |
| `LANGFUSE_BATCH_MAX_EVENTS` | 单批最大事件数；缺省 50。 | 同上 |
| `LANGFUSE_BATCH_QUEUE_CAPACITY` | 事件队列容量；缺省 1024。 | 同上 |
| `LANGFUSE_BATCH_MAX_IN_FLIGHT` | 同时发送的批次数；缺省 2。 | 同上 |
| `LANGFUSE_BATCH_MAX_EVENT_BYTES` | 单事件字节预算；缺省 4 MiB。 | 同上 |
| `LANGFUSE_BATCH_MAX_BYTES` | 单批字节预算；缺省 4 MiB。 | 同上 |
| `LANGFUSE_BATCH_MAX_QUEUE_BYTES` | 整个队列的字节预算；缺省 16 MiB。 | 同上 |
| `LANGFUSE_BATCH_FLUSH_INTERVAL` | 批次定时发送间隔（秒）；缺省 10。 | 同上 |
| `LANGFUSE_USER_ID` | 自定义观测 user 维度；缺省无。 | 同上 |
| `LANGFUSE_METADATA` | trace 级自定义 metadata；JSON 对象文本，原样进入 `TraceBody.metadata`，Peri 不解释键或值。非法 JSON 或非对象时该键回退空 metadata，记录含键名/来源/原因的结构化 warn 且不回显原值，不使快照失败；缺省无。 | `peri-config/src/observability/langfuse_config.rs` |
| `LANGFUSE_TAGS` | trace 级自定义 tags；逗号分隔文本，逐段去空白并丢弃空段，每个元素一个 tag；空串、全空白或全逗号得到空列表；缺省无。 | 同上 |
| `LANGFUSE_SPOOL_ENABLED` | 磁盘暂存开关；`true`/`false`/`1`/`0`/`on`/`off`（去空白、不分大小写），settings 侧须为 JSON bool；缺省 `true`。`false` 时不构造 native spool：不扫描/恢复/清理旧暂存、不新建磁盘文件，只走有界内存路径。 | `peri-config/src/observability_spool.rs` |
| `LANGFUSE_COMPRESSION` | 上报正文内容编码；`gzip` 或 `none`（去空白、不分大小写），缺省 `gzip`；`none` 保持未压缩 OTLP 字节。 | `peri-config/src/observability_spool.rs` |
| `LANGFUSE_INPUT_SPOOL_THRESHOLD_BYTES` | 冻结 input 超过该字节数即转暂存文件；非零十进制整数，缺省 262144。 | `peri-config/src/observability_spool.rs` |
| `LANGFUSE_PAYLOAD_MEMORY_THRESHOLD_BYTES` | 导出正文超过该字节数即转暂存文件；非零十进制整数，缺省 262144。 | `peri-config/src/observability_spool.rs` |
| `LANGFUSE_MEMORY_BUDGET_BYTES` | 遥测 retained、工作区与缓冲的总预算字节数；非零十进制整数，缺省 33554432。 | `peri-config/src/observability_spool.rs` |
| `LANGFUSE_PREPARE_MAX_IN_FLIGHT` | 同时准备的编码任务数；非零十进制整数且不超信号量上限，缺省 1。 | `peri-config/src/observability_spool.rs` |
| `LANGFUSE_STREAM_CHUNK_BYTES` | 编码读写块字节数；非零十进制整数，缺省 65536。 | `peri-config/src/observability_spool.rs` |
| `LANGFUSE_SPOOL_QUOTA_BYTES` | 暂存磁盘配额字节数（含临时数据与终态待删除对象）；非零十进制整数，缺省 1073741824。 | `peri-config/src/observability_spool.rs` |
| `LANGFUSE_SPOOL_TTL_SECS` | 暂存对象存活秒数；非零十进制整数，缺省 86400。 | `peri-config/src/observability_spool.rs` |
| `LANGFUSE_MAX_WIRE_BYTES` | 压缩后 wire 正文字节上限；非零十进制整数，缺省 4194304。 | `peri-config/src/observability_spool.rs` |
| `LANGFUSE_SHUTDOWN_GRACE_SECS` | 关闭时等待遥测移交的宽限秒数；非零十进制整数，缺省 60。 | `peri-config/src/observability_spool.rs` |
| `RUST_LOG` | tracing filter 指令；缺省 `info`，并将 MCP/plugin/rmcp 模块设为 `warn`。 | `peri-agent/src/telemetry/subscriber.rs` |
| `RUST_LOG_FORMAT` | 恰为 `json` 时输出 JSON 日志；其他值使用普通格式。 | 同上 |
| `RUST_LOG_FILE` | 日志文件路径/名前缀；缺省 `~/.peri/logs/<service>`，按天轮转。 | 同上 |

## 操作系统与进程输入

下列是多个组件使用的 OS/进程环境输入，不等同于 Peri 业务开关。

| 变量 | 控制什么；有效值与缺省行为 | 消费入口 |
| --- | --- | --- |
| `HOME` | 用户目录/历史等路径的操作系统输入；影响缓存、插件、主题、历史等目录，具体使用依平台和组件而异。 | `peri-tui/src/kit/input_history.rs` 等 |
| `USERPROFILE` | `HOME` 不可用时 TUI 历史和部分文件路径的回退用户目录；具体使用依平台和组件而异。 | `peri-tui/src/kit/input_history.rs`、`mcp-packages/workspace/src/image.rs` |
| `PATH` | 查找 Node/npm/npx、shell 工具和可执行文件；动态 MCP 子进程按其 allowlist 继承。 | 相关进程启动入口 |
| `MALLOC_CONF` | jemalloc 配置；仅非 macOS/Windows 目标生效（macOS/Windows 使用系统分配器）。已存在时 Peri 不覆盖，缺省时 TUI 启动入口注入自己的配置。 | `peri-tui/src/alloc_config.rs` |

## peri-sandbox 原生执行服务

`peri-sandbox-service/`（package/bin `peri-sandbox`）同时提供 [本地单实例](../design/67-sandbox-instance.md) 与 Swarm 托管服务。以下 `PERI_SWARM_*` 服务变量用于托管模式。本地 `run` 使用独立工作区根与实例凭据。

| 变量 | 控制什么；有效值与缺省行为 | 消费入口 |
| --- | --- | --- |
| `PERI_SANDBOX_LEGACY_HTTP` | 为 `1` 时拒绝启动原生 v1 服务；不是切回旧版的开关。 | [服务配置](../../peri-sandbox-service/src/config.rs) |
| `PERI_SANDBOX_SRT_CLI` | 旧外部 SRT 入口。原生托管 `serve` 和 `doctor` 使用内嵌 SRT，必须未设置或为空；非空即拒绝启动。 | [服务配置](../../peri-sandbox-service/src/config.rs) · [拒绝用例](../../peri-sandbox-service/src/config_test.rs) |
| `PERI_SANDBOX_PROVIDER` | 托管 `serve` 缺省在 macOS 使用进程组，在 Linux 选择 `process-group`。本地 `run` 缺省为 `auto`，在 Linux 选择 `systemd`，在 macOS 使用进程组。裸跑由命令行 `--disabled-srt` 显式选择。`systemd` 提供 cgroup 级 CPU、内存和进程数额度。 | `peri-sandbox-service/src/lifecycle/provider.rs` |
| `PERI_SWARM_SANDBOXES_ROOT` | 沙箱根目录；缺省 `~/.peri-swarm/sandboxes`，必须绝对。`serve` 缺失时按 0700 创建，已存在则必须是真实目录且权限不宽于 0700；非法值报 `invalid_config`。doctor 不创建目录，缺失或权限不符记为失败。 | `peri-sandbox-service/src/config.rs` |
| `PERI_SWARM_BUN_BIND` | 监听地址，缺省 `127.0.0.1:8081`；只接受 loopback 三值（`127.0.0.1`/`::1`/`localhost`）或显式 opt-in 的非 loopback，端口 1..65535；非法值报 `invalid_config`。名字沿用已移除的 Bun 服务。 | `peri-sandbox-service/src/config.rs` |
| `PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK` | 非 loopback 绑定的显式开关；`1/true/yes/on` 或 `0/false/no/off`，其他值报 `invalid_config`。开启后仍要求非空 `PERI_SWARM_BUN_TOKEN`。 | 同上 |
| `PERI_SWARM_BUN_TOKEN` | 外层 Bearer，非空且无空白；Sandbox v1 服务要求此值，名字与网关共享（历史遗留名称）。Worker 环境剔除此值。 | `peri-sandbox-service/src/auth.rs`、`peri-sandbox-service/src/v1/mod.rs` |
| `PERI_SWARM_SANDBOX_BASE_URL` | Swarm 访问 Sandbox v1 的唯一地址；设置后必须同时提供 Bearer（`PERI_SWARM_BUN_TOKEN` 或 `PERI_SWARM_SANDBOX_BEARER_ENV` 指定的变量）。 | `peri-swarm/src/bootstrap.rs`、`peri-swarm/src/config.rs` |
| `PERI_SWARM_SANDBOX_BEARER_ENV` | 变量名（非 token）；与 `PERI_SWARM_BUN_TOKEN` 互斥。 | `peri-swarm/src/bootstrap.rs`、`peri-swarm/src/config.rs` |
| `PERI_SWARM_SANDBOX_ALLOW_NON_LOOPBACK` | 默认关；显式开启后允许非 loopback 沙箱地址（包括 `0.0.0.0`、`::` 与公网/保留/组播字面地址），仍需显式端口、`http`、无 userinfo/query/fragment，非 loopback 仍需外层 Bearer token；默认只接受 loopback；Rivet/engine 端点仍拒绝 unspecified/公网字面地址。 | `peri-swarm/src/bootstrap.rs`、`peri-swarm/src/config.rs` |
| `PERI_SANDBOX_NODES_FILE` | 主控的 YAML 节点清单。每项包含 `id`、herdr-compose 转到本机的回环 `endpoint` 和凭据所在的 `token_env`（无 SSH 字段）。 | `peri-sandbox-service/src/v1/cluster.rs`、`deploy/peri-sandbox-herdr/` |
| `PERI_SANDBOX_NODE_ID` | 执行服务的节点名，内容匹配主控清单，随本地 SQLite 根持久登记。 | `peri-sandbox-service/src/v1/mod.rs` |
| `PERI_SANDBOX_PUBLIC_BASE_URL` | `mcp_url` 使用的 HTTP(S) origin。缺省取服务监听地址。Swarm 配置的 Sandbox 地址须一致。 | `peri-sandbox-service/src/main.rs` |
| `PERI_SWARM_IDLE_MS` | 空闲回收阈值（毫秒），缺省 30 分钟；非负整数，`0` 关闭回收；非法值报 `invalid_config`。 | `peri-sandbox-service/src/config.rs`、`src/idle.rs` |
| `PERI_SANDBOX_SETTINGS` | 本地实例与托管服务共用的 settings 文件，缺省 `~/.peri-sandbox/settings.json`。本地 `--settings` 优先。默认文件缺失时可用内置配置，显式指定的文件必须存在。解析拒绝未知键。旧字段 `periPath` 和 `periSha256` 可省略，若存在仍校验格式。worker 使用当前 Rust 二进制。 | `peri-sandbox-service/src/settings.rs` |

## Swarm Vaults

| 变量 | 用途 | 消费入口 |
| --- | --- | --- |
| `PERI_SANDBOX_VAULT_ROOT` | Sandbox 的独立 Vault 状态根，和普通根、socket 目录分离。设置后启用私有 Vault 服务。 | `peri-sandbox-service/src/vault/socket.rs` |
| `PERI_SANDBOX_VAULT_SOCKET` | Sandbox 与 Swarm 共用的同 UID 私有 Unix socket，默认 `/run/peri-vault/v.sock`。 | `peri-sandbox-service/src/vault/socket.rs`、`peri-swarm/src/bootstrap_vaults.rs` |
| `PERI_SANDBOX_VAULT_CA_ROOT` | Linux 宿主的独立私有 tmpfs，用于每次运行的出站 CA，默认 `/run/user/<uid>/peri-vault-ca`。 | `peri-sandbox-service/src/vault/ca.rs` |


| 变量 | 控制什么；有效值与缺省行为 | 消费入口 |
| --- | --- | --- |
| `PERI_SWARM_VAULTS_ENABLED` | Vaults 启动门控，默认 `false`；接受 `1/true/yes/on`、`0/false/no/off`，非法值拒绝启动。开启时核验非空密文的 key ID、强制现有 gateway listener 使用 TLS，并要求在打开数据库前通过 TLS 配置与上一运行周期停止探针。关闭时不读主密钥值或 TLS 文件、不访问私桥，状态库仍初始化或升级到 schema v5。网关在事务内校验并迁移已有的 v1–v4 库。离线 `vault-rekey` 要求库已是 v5。 | `peri-swarm/src/config_vaults.rs`、`peri-swarm/src/bootstrap_vaults.rs` |
| `PERI_SWARM_VAULT_KEY_ENV` | 当前主密钥的变量**名**，默认 `PERI_SWARM_VAULT_KEY`；目标值仅在启用启动或离线 `vault-rekey` 时读取。 | `peri-swarm/src/config_vaults.rs` |
| `PERI_SWARM_VAULT_NEXT_KEY_ENV` | 下一把主密钥的变量**名**，无默认；仅离线 `vault-rekey` 读取，必须与当前目标不同。 | `peri-swarm/src/config_vaults.rs` |
| `PERI_SWARM_VAULT_TLS_CERT_FILE` | 仅在启用时读取。网关证书链的绝对 PEM 文件路径；部署以只读文件提供，缺失或非法拒绝启动，不退回明文。 | `peri-swarm/src/bootstrap_vaults/tls.rs` |
| `PERI_SWARM_VAULT_TLS_KEY_FILE` | 仅在启用时读取。与证书匹配的私钥绝对 PEM 文件路径；部署以只读 secret 提供，缺失、非法或不匹配拒绝启动。 | `peri-swarm/src/bootstrap_vaults/tls.rs` |
| `PERI_SWARM_VAULT_TLS_DIR` | 仅 Vaults Compose overlay 读取，无默认值。指向镜像构建上下文之外的绝对目录；按 [部署说明](../../deploy/README.md#vaults-https-入口候选未部署) 提供专用 CA 与两跳证书，逐文件只读挂载。 | `deploy/docker-compose.vaults.yml` |

启用网关时配置普通 `PERI_SWARM_SANDBOX_BASE_URL` 和沙箱 Bearer。离线 `vault-drain` 只读取 `PERI_SWARM_STATE_STORE`、上述 socket 路径与直接注入的 `PERI_SWARM_BUN_TOKEN`，不继承网关的 Bearer 变量名选择器。专用会话未获发布许可；停用、满表和跨 owner 排空边界见 [Swarm 运维说明](../../peri-swarm/README.md#vault-专用会话停用与满表恢复尚未开放)。

`PERI_SWARM_VAULT_TEST_*` 仅供 [隔离验收 overlay](../../deploy/docker-compose.vaults-test.yml) 选定项目、入口端口、候选镜像、settings 路径与回收时长，不由生产部署或应用读取。

## Swarm Automations

| 变量 | 控制什么；有效值与缺省行为 | 消费入口 |
| --- | --- | --- |
| `PERI_SWARM_AUTOMATIONS_ENABLED` | 自动化 HTTP 与调度开关，默认 `true`；接受 `1/true/yes/on`、`0/false/no/off`，非法值拒绝启动。关闭时全部 automation 路由先于 body 解析返回 `503 automations_disabled`，且不 spawn 调度任务；Agents 与模板仍可用。 | `peri-swarm/src/config_automations.rs`、`peri-swarm/src/http/automations.rs`、`peri-swarm/src/bootstrap.rs` |
| `PERI_SWARM_AUTOMATION_TICK_MS` | 调度 tick 间隔，默认 `1000`，有效范围 `100..=60000`；非法或越界拒绝启动。 | `peri-swarm/src/config_automations.rs`、`peri-swarm/src/scheduler/mod.rs` |
| `PERI_SWARM_AUTOMATION_BATCH` | 每 tick 领取的到期计划与 invocation 上限，默认 `16`，有效范围 `1..=64`。 | 同上 |
| `PERI_SWARM_AUTOMATION_LEASE_SECS` | 一个副本持有已领取 invocation 的租约秒数，默认 `120`，有效范围 `10..=3600`；过期后可被其他副本重抢。 | 同上 |
| `PERI_SWARM_AUTOMATION_MAX_ATTEMPTS` | 可重试投递失败的最大尝试次数，默认 `5`，有效范围 `1..=20`；超限写 `failed delivery_attempts_exhausted`。 | 同上 |

## Swarm 启动与部署

下表区分直接启动网关和上层启动器。Mini 启动器可代填参数；[本机指南](../reference/swarm-mini.md)给出数据目录与 PGX 的准备方式。不要把开发环境的默认值当作多副本配置。

| 变量 | 作用与默认值 | 消费入口 |
| --- | --- | --- |
| `PERI_SWARM_BIND`、`PERI_SWARM_BIND_ALLOW_NON_LOOPBACK` | 直接启动默认 `127.0.0.1:8080`。非回环必须显式允许，开关默认关，接受 `1/true/yes/on` 或 `0/false/no/off`。 | [启动解析](../../peri-swarm/src/bootstrap.rs) · [地址与开关](../../peri-swarm/src/config.rs) |
| `PERI_SWARM_SESSION_STORE`、`PERI_SWARM_STATE_STORE`、`PERI_SWARM_STORE_ENGINE` | 前两项为会话库与状态库的必需 PostgreSQL DSN，不能指向同库。引擎缺省 `postgres`，也接受 `postgresql`。不要将带凭据的 DSN 写入日志。 | [启动解析](../../peri-swarm/src/bootstrap.rs) |
| `PERI_SWARM_MACHINE_ID`、`PERI_SWARM_WORKSPACE_ROOT` | 直接启动时要求稳定的机器 UUID 与规范化的工作区绝对路径。工作区身份不等于把该路径自动开放给远程会话。 | [启动解析](../../peri-swarm/src/bootstrap.rs) · [宿主边界](../design/60-swarm-host.md) |
| `PERI_SWARM_MODEL`、`PERI_SWARM_SETTINGS_JSON` | 可选非空模型名及可解析的 settings JSON；应用于宿主装配，非会话凭据字段。 | [宿主启动](../../peri-swarm/src/bootstrap.rs) |
| `PERI_SWARM_OPENAI_PASSTHROUGH`、`PERI_SWARM_SETTINGS_PATH` | 直通默认关闭，取值同监听开关。开启后优先读非空文件路径，缺键才读 `PERI_SWARM_SETTINGS_JSON`；无配置或读取失败时报错。 | [OpenAI 直通](../../peri-swarm/src/http/openai.rs) |
| `PERI_SWARM_SSE_HEARTBEAT_MS` | SSE 心跳间隔，整数 1–600000 毫秒，默认 15000。 | [HTTP 配置](../../peri-swarm/src/config.rs) |
| `PERI_SWARM_RIVET_ENDPOINT`、`PERI_SWARM_RIVET_TOKEN_ENV` | Cluster 默认 `http://127.0.0.1:6420`。后者填写令牌的环境变量名而非令牌，非回环引擎必须提供该变量名，且它指向的值不能是空白。 | [Rivet 解析](../../peri-swarm/src/bootstrap.rs) |
| `PERI_SWARM_RIVET_NAMESPACE`、`PERI_SWARM_RIVET_POOL`、`PERI_SWARM_RIVET_ENGINE_SPAWN` | Cluster 缺省分别为 `default`、`peri-swarm`、`always`。第三项接受 `always/auto/never`；非回环引擎必须用 `never`。 | [Rivet 解析](../../peri-swarm/src/bootstrap.rs) |
| `PERI_SWARM_STORE_LOCATOR`、`PERI_SWARM_STORE_CREDENTIAL_ENV`、`PERI_SWARM_MODEL_CREDENTIAL_ENV` | 独立 `SwarmConfig` 解析器的可选 PostgreSQL locator 和凭据变量名，未提供时不设置；不替代直接启动所需的两库 DSN。 | [配置解析器](../../peri-swarm/src/config.rs) |
| `PERI_SWARM_ARTIFACT_BACKEND` | 会话 artifacts 的 blob 后端：`fs` 或 `s3`。未设置且没有任何其它 `PERI_SWARM_ARTIFACT_*` 时 artifacts 关闭（四条会话 artifacts REST 路由 `503 storage_unavailable`，也不注入 `upload_artifact`）；设置了其它 artifact 变量却缺 BACKEND 拒绝启动。`s3` 需要构建含 `artifacts-s3` feature（默认 `full`/`rivet` 包含；`--no-default-features` 仅 `fs`），无法满足时拒绝启动。 | [配置解析](../../peri-swarm/src/config_artifacts.rs) · [启动装配](../../peri-swarm/src/bootstrap.rs) |
| `PERI_SWARM_ARTIFACT_ROOT`、`PERI_SWARM_ARTIFACT_STAGING_DIR` | `fs` 必填 `ROOT`：绝对、专用目录，不能含 NUL 或 `..`，不能是文件系统根。`STAGING_DIR` 在 `fs` 缺省 `<root>/.staging`，在 `s3` 必填；路径校验规则同 `ROOT`。 | 同上 |
| `PERI_SWARM_ARTIFACT_MAX_FILE_BYTES`、`PERI_SWARM_ARTIFACT_READ_CONCURRENCY`、`PERI_SWARM_ARTIFACT_IO_TIMEOUT_MS` | 单次上传上限，默认 100 MiB（`104857600`），有效 `1..=1073741824`；artifact 列表页实时 `stat` 并发，默认 `8`，`1..=64`；单次 blob 操作超时毫秒，默认 `10000`，`1..=120000`。非整数、零或越界拒绝启动。 | 同上 |
| `PERI_SWARM_ARTIFACT_S3_BUCKET`、`PERI_SWARM_ARTIFACT_S3_REGION` | `s3` 后端必填。取值必须非空且不含空白或控制字符；bucket ≤255 字符，region ≤64 字符。 | 同上 |
| `PERI_SWARM_ARTIFACT_S3_ENDPOINT`、`PERI_SWARM_ARTIFACT_S3_PREFIX`、`PERI_SWARM_ARTIFACT_S3_FORCE_PATH_STYLE` | 可选。ENDPOINT 须是带 host 的 `https` URL，不允许内嵌凭据、query 或 fragment；PREFIX 去除首尾 `/` 后各段不能为空、`.` 或 `..`（空串等于未设置）；FORCE_PATH_STYLE 默认 `true`，接受 `1/true/yes/on` 与 `0/false/no/off`，非法值拒绝启动。 | 同上 |
| `PERI_SWARM_ARTIFACT_S3_ACCESS_KEY_ID_ENV`、`PERI_SWARM_ARTIFACT_S3_SECRET_ACCESS_KEY_ENV`、`PERI_SWARM_ARTIFACT_S3_SESSION_TOKEN_ENV` | 凭据**变量名**选择器而非凭据值。缺省分别指向 `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY`（两者必须不同），session token 选择器可选。选择器须是合法环境变量名（`[A-Za-z_][A-Za-z0-9_]*`），不能指向上述任一 `PERI_SWARM_ARTIFACT_*` 配置变量；目标变量必填（token 可选），取值必须非空且不含空白或控制字符。选择器与取值不写入 `Debug` 或错误文本。 | 同上 |

## Swarm 网关维护

| 变量 | 控制什么；有效值与缺省行为 | 消费入口 |
| --- | --- | --- |
| `PERI_SWARM_API_KEY` | 网关 Bearer 密钥，直接启动时必填，至少 16 个可见 ASCII 字节，不允许空白。旧密钥过短时须先轮换并更新调用方。[Mini 本机启动器](../reference/swarm-mini.md)首次启动可生成并保存独立的网关与 Sandbox 凭据。 | `peri-swarm/src/config.rs`、`scripts/mini.py` |
| `PERI_MINI_SANDBOX_URL` | 独立发行入口启动时必填，值为 `http://127.0.0.1:端口`。首次连接需 `PERI_SWARM_BUN_TOKEN`。源码启动器未绑定时缺省自管 Sandbox。已绑定的数据目录不允许切换服务地址。 | [发行入口](../../deploy/peri-mini-native/peri-swarm-mini)、[启动器](../../scripts/mini.py) |
| `PERI_MINI_DATA` | 本机启动器的专用数据目录，默认 `~/.local/state/peri-mini`。自定义值须为绝对路径，不能使用符号链接。 | `scripts/mini.py` |
| `PERI_SWARM_SESSION_IDLE_SECS` | Mini 的会话空闲回收周期，单位为秒，默认 300，设为 `0` 可关闭。到期时仍有活动 cron、在途任务或订阅的宿主保留到后续复核。Cluster 使用 Rivet 休眠机制。 | `peri-swarm/src/config.rs`、`peri-swarm/src/actor/service/retirement.rs` |
| `PERI_SWARM_STATS_INTERVAL_SECS` | 周期运行状态快照的秒数，默认 `60`；非负整数，`0` 关闭周期日志，非法值拒绝启动。关闭周期日志时仍在进程 `host_stop` 之后输出一次 `shutdown` 快照；快照只含计数、枚举与进程事实，不含会话 ID、工具名、URL 或凭据。完整网关变量表见 [peri-swarm 运维说明](../../peri-swarm/README.md#环境变量网关)。 | `peri-swarm/src/config.rs`、`peri-swarm/src/bootstrap/maintenance.rs`、`peri-swarm/src/observability/snapshot.rs` |

NSH 客户端环境变量（含 `PERI_NSH_MINI_URL`）随客户端迁至 [peri-nsh 环境变量控制表](https://github.com/KonghaYao/peri-nsh/blob/main/docs/environment-variables.md)。

Mini 启动器剥离继承的 `PERI_SWARM_ARTIFACT_*` 并固定
`PERI_SWARM_ARTIFACT_BACKEND=fs`、`PERI_SWARM_ARTIFACT_ROOT=<数据目录>/artifacts`、
`PERI_SWARM_ARTIFACT_STAGING_DIR=<数据目录>/artifacts/.staging`；两个目录须属于运行账号且
权限为 `0700`。见[本机指南](../reference/swarm-mini.md#数据与恢复)。

`peri-swarm check-config` **不新增环境变量**。它读取与启动入口相同的网关、Vault、Rivet 与
`OTEL_EXPORTER_OTLP_*` 变量，只做结构校验；`--probe` 额外只读连接状态库（校验当前
`swarm_meta` schema，不迁移）、会话库（单条 `SELECT 1`）、sandbox `/healthz`、Rivet/OTLP
TCP 与 Vault 既有握手。报告只输出变量名、布尔、枚举、库 `target()` 与固定原因，不渲染任何
secret 值。字段和退出码见 [peri-swarm 配置预检](../../peri-swarm/README.md#配置预检check-config)
与 [P5 验证记录](../verification/swarm-65-p5-telemetry-maintenance.md#5-s4配置预检)。

## 动态环境变量入口

以下机制允许配置决定变量**名称**，因此没有可穷举的固定名字；具体名字由部署或用户配置维护：

| 入口 | 语义与边界 | 代码入口 |
| --- | --- | --- |
| Peri `config.env`、Claude settings `env` | TUI 启动时注入字符串值，已存在的进程变量优先。注入后是否控制 Peri 取决于本表中的消费方或外部子进程。 | `peri-tui/src/main.rs` |
| MCP 配置的 `${VAR}`、hook 的 `allowed_env_vars` | 按配置引用或白名单读取变量，用于命令、参数、HTTP header 等；这不会为每个 `VAR` 新增 Peri 全局开关。 | `peri-middlewares/src/mcp/config.rs`、`peri-middlewares/src/hooks/variables.rs` |
| `--session-store-token-env=<NAME>` | 按 CLI 给定名称读取 PostgreSQL 会话库密码并覆盖 DSN 密码；文档只传名称，不登记 secret 值。 | `peri-resources/src/sessions/remote/credentials.rs` |
| `PERI_SWARM_VAULT_KEY_ENV`、`PERI_SWARM_VAULT_NEXT_KEY_ENV` | 指定当前/下一把 Vault 主密钥的专用变量名。当前默认目标为 `PERI_SWARM_VAULT_KEY`；值为 32 个随机字节的规范无填充 base64url，仅注入对应 Swarm 进程，不写入文件、命令参数或日志，也不复用为其他组件的凭据。 | `peri-swarm/src/config_vaults.rs`、`peri-swarm/src/main.rs` |
| `PERI_SWARM_ARTIFACT_S3_ACCESS_KEY_ID_ENV`、`PERI_SWARM_ARTIFACT_S3_SECRET_ACCESS_KEY_ENV`、`PERI_SWARM_ARTIFACT_S3_SESSION_TOKEN_ENV` | 指定 S3 存取凭据的专用变量名。缺省目标为 `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY`（两者必须不同），session token 选择器可选；选择器与取值不写入 `Debug`、错误文本或日志。 | `peri-swarm/src/config_artifacts.rs` |
| 子进程运行环境 | MCP、hook、Workflow 和工具进程各自按配置或 allowlist 接收环境；Peri 注入的 `CLAUDE_*`、`GIT_OPTIONAL_LOCKS`、`TERM` 等是子进程输入，不是启动 Peri 的用户开关。 | 对应进程构造器 |

真实运行密钥值不得主动写入本表或示例；运行时日志不做内容脱敏，按完整运行数据管理访问，见 [ARC-SECRET-001](architecture-contracts.md#arc-secret-001)。
