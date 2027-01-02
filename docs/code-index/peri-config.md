# peri-config 代码索引

更新：2026-12-30

容量权威入口为 `provider.rs::effective_context_window` 与 `ResolvedProvider::effective_context_window`：Anthropic/OpenAI 使用显式正数、缺省 200,000，旧 `context_1m` 优先 1,000,000；Responses 的已确认 ChatGPT plan 模型缺窗口时派生 1,000,000，API key、未知模型及显式零仍须正整数。`try_resolve` 与 `try_resolve_snapshot` 共用 policy：仅快照校验未绑定 provider 并容忍生效档位缺容量；两者均容忍辅助档位的容量缺口。账号引用校验复用 `peri-acp-types::model::valid_account_reference`。

> Peri 内部配置权威面。现行设计见 [配置来源与生效边界](../design/02-configuration-authority.md)。

## 数据流与职责

`ConfigurationSource → ConfigurationInputs → assembly::resolve → ConfigurationSnapshot::resolve →
ConfigurationSystem → scoped immutable typed projections`。

source adapter 经选中的配置 MCP provider 读文件正文与具名环境，不读取计算宿主
fallback。纯 resolver 只使用输入值；system 管发布和更新。模块依赖输入/契约能力，
消费者依赖模块，不让核心反向依赖业务消费者。

## 入口

| 要修改的行为 | 文件与符号 | 边界 |
| --- | --- | --- |
| 配置 scope 与稳定 revision | `peri-config/src/system.rs`：`ConfigurationScope`、`ConfigurationInputs`、`ConfigurationRevision` | scope 为绝对 cwd + 全局 settings 路径，revision 覆盖 scope 与输入正文/具名环境；`ConfigurationInputs.global_mcp` 为全局 `.mcp.json` 正文，外部修改使其失效 |
| 统一配置实体装配 | `peri-config/src/assembly.rs`：`DOMAINS`、`resolve`、`resolve_mcp`、`environment_keys`、`explain` | 一处声明领域参与来源、合并规则与敏感性，并装配 settings/MCP/provider/观测/UI/资源投影；MCP 实例来源为 `ConfigurationInputs.global_mcp`（全局 `.mcp.json`）、插件与 `{cwd}/.mcp.json`（`global < plugin < project`），旧 settings `mcpServers`/`mcpCache` 不参与；具名环境采集和来源解释由同一声明驱动，具体合并算法仍由各领域模块持有 |
| 纯 typed 快照 | `system.rs`：`ConfigurationSnapshot::resolve`、`settings`、`mcp`、`provider`、`observability`、`ui` | 多项目隔离，字段只读；Langfuse 使用 global settings，UI 使用合并后的 settings extra |
| 发布、解释与更新 | `system.rs`：`ConfigurationSystem::{resolve,current,explain,update,update_mcp}` | 校验、来源 revision 与目标文件字节 CAS 成功才 publish；失败保留 current。源 I/O 与发布由写闸串行，`current` 只读映射，不等待配置源或目标文件 I/O |
| 来源输入 | `source.rs`：`ConfigurationSource`、`McpConfigurationSource`、`read_environment`、`collect_with_layout` | 独立 bootstrap；可注入其他 adapter，不委托 provider 决定领域规则 |
| settings schema 与合并 | `app.rs`：`PeriConfig`、`AppConfig`、`Profiles`、`ProfileConfig`、`ProviderConfig`、`BetasConfig` | `merge_overrides`、`extract_overrides`；profile 整体替换、MetaHarness 与 beta flag 逐 key 合并。未知 `profiles.*` 槽名由 `unknown_profile_slots_in` / `warn_unknown_profile_slots` 在加载期 warn（只列键名与 `valid_slots`，不返回值）；`Profiles::configured` 提供直通/预检共用的固定槽投影 |
| 固定加载/保存布局 | `settings/config_source.rs`：`ConfigSource::{load_at,load_standalone,load_lenient,snapshot,reload_merged,preview}`、`save(expected_revision, &PeriConfig) -> Result<Arc<ConfigurationSnapshot>>` | 编辑开始捕获 revision 随草稿提交；保存返回 accepted snapshot。`preview` 用同一候选解析将发布的 snapshot 但不写目标文件，供提交前校验 accepted 投影；随后 save 仍核对 revision。正常持有 system、同文件不拆层；lenient 临时可读/不可写 |
| 受信启动器的内存配置 | `settings/config_source.rs`：`ConfigSource::load_injected_at`；`source.rs::collect_with_layout_and_global` | 以内部启动帧提供完整 global settings 正文；不读取或写入 global/workspace settings 文件，仍使用同一 typed snapshot 与 provider/MCP 规则，并仍读取同一用户的 sibling 全局 `.mcp.json`；该来源拒绝持久保存 |
| 单文件 helpers | `settings/config_source.rs`：`load_from`、`save_to` | `save_to` 显式路径也用字节 CAS 保留其他顶层领域；不发布 scoped snapshot，不等同于 system revision 更新。lenient source 无 authority 时临时可读、不可写 |
| 资源配置投影 | `resources/resource_configuration.rs`：`ResourceConfiguration`、`resolve`；`system.rs::resources` | global `config.disableBundledSkills` 优先于旧顶层键，默认 false；workspace 资源 consumer 使用 snapshot 开关 |
| 全局 MCP 文件读取与路径 | `mcp.rs::global_mcp_path`、`io.rs::global_mcp_config_path`、`source.rs::collect_with_layout_and_global` | 全局 MCP 文件固定为选中全局 settings 同目录的 `.mcp.json`（默认 `~/.peri/.mcp.json`，随 `PERI_HOME`/`--config-file`/测试隔离推导）；沿用 `.mcp.json` 的 `mcpServers`/`mcpCache` schema；`~/.peri/settings.json` 顶层与 `config` 下的旧 `mcpServers`/`mcpCache` 不读不写、无自动迁移或兜底，`--settings-stdin` 仍读取同一用户全局 `.mcp.json` |
| 全局 MCP 单项写入与旧键清理 | `mcp_global_write.rs`：`GlobalMcpServerChange`、`validate_global_mcp_instance_name`、`GlobalMcpServerPreview`；`system.rs::{preview_global_mcp_server,apply_global_mcp_server}`、`settings/config_source.rs` | 只改全局 `.mcp.json` 顶层 `mcpServers` 的目标条目并保留未知顶层键、`$schema` 与 `x-registry`，复用写锁与 expected revision；全局 settings 保存移除旧 `mcpServers`/`mcpCache` 并保留 `config.mcpRegistries`、`$schema`、未知顶层键；`mcpRegistries` 事务仍写 settings |
| MCP 输出共享脱敏 | `mcp_redact.rs`：`redact_server_config`、`redact_json_value`、`redact_text` | CLI 输出、错误与日志共用一份脱敏规则；配置按秘密 env/header/URL userinfo/Bearer 脱敏，文本上限 400 字符，不输出 env/header/url/command/oauth 值；`peri-tui::mcp_cli::redact` 仅 re-export |
| Beta flag 投影 | `betas.rs`：`BetaFlags`（re-export 契约层 `peri_acp_types::beta_flags`）、`resolve`、`from_merged`、`HISTORY_WINDOW_V1`、`HISTORY_V2`、`is_known`、`is_retired`；`system.rs::flags`；`settings/config_source.rs::beta_flags` | `config.betas` 稀疏 bool 覆盖表由**合并后 settings** 派生，global→workspace 逐 key 覆盖（workspace 显式 false 可关闭 global true）；未覆盖与未知 id 恒 false；已退役历史键静默剔除不告警，真正未知键解析后剔除并 warn，非 bool 使该来源解析失败；保存沿用 `ConfigSource::save`（CAS），不新增写路径。ACP 注册表目前为空，TUI 本地键 `history-window-v1` / `history-v2` 由 `is_known` 接受；`history-v2` **默认关闭**，只有显式 `true` 才在 initialize 请求 `_meta["peri.history"]`，服务端未选择 V2 时客户端报错并保持旧路径。`peri-tui` 启动读取一次并写 `HISTORY_WINDOW_V1`（未配置视为开启、显式 false 关闭）与 `HISTORY_V2`，均无热重载，history 仍需服务端在 initialize 响应中明确回显；禁止用环境变量作为 beta flag 门控（见 `docs/design/05-beta-flags.md`） |
| Provider 解析 | `provider.rs`：`try_resolve`、`try_resolve_snapshot`、`resolve_for_alias`、`validate_responses_provider`、`ResolvedProvider`、`ResponsesAuthentication`、`ENVIRONMENT_KEYS` | `MODEL_PROVIDER` + `MODEL_TYPE` 选择配置的 provider ID 和档位；缺省用 active profile；`openai_responses` 显式协议选择，未知 type 拒绝。Responses 须有模型与正整数窗口；已确认 ChatGPT plan 模型缺窗口时派生 1M，不写回配置；API key 与未知模型仍须显式窗口。typed `ProviderAuthConfig` 只保存 API key 模式或 ChatGPT 账户/subject/clientId 引用。`validate_responses_provider` 独立校验 endpoint 与认证，供 resolver 和 TUI 编辑共用；消费者负责 Model adapter 构造。快照/保存边界用 `try_resolve_snapshot`：provider 级错误仍拒绝文档，真正未完成的 model/window 绑定只让 provider 不可用，不阻断其它配置保存；运行时 `try_resolve` 对生效档位保持严格。非空且未知的 alias 返回 `ProviderError::UnknownProfileSlot`，`failure_details` 输出 `reason`/`activeAlias`/`validSlots`（不含凭据）；快照策略只 warn 并保持 `None`，运行期严格返回该错误 |
| MCP 基础配置 | `mcp.rs`：`global_mcp_path`、`parse_project`、`resolve_from_files`、`validate_config`、`server_config_hash` | 全局 `.mcp.json` 与 `{cwd}/.mcp.json` 同用 `.mcp.json` schema；global/plugin/project 合并、插件手动去重、typed 准入与 cache 关闭优先；全局文件路径为 settings sibling |
| Builtin 环境策略 | `mcp.rs`：`builtin_enabled` | `PERI_MCP_BUILTIN` 解释规则归 core；builtin adapter 只采集 env，不复制规则 |
| 快照中的插件/普通/bare 投影 | `system.rs`：`mcp_with_plugins`、`bare_mcp`、`cache_policy`、`builtin_mcp_enabled` | 从冻结原始输入派生；插件发现和执行展开留在 middleware |
| Langfuse 基础键 | `observability/langfuse_config.rs`：`LangfuseConfig`、`resolve`、`ENVIRONMENT_KEYS`、`LangfuseCompression`、`ConfigValueSource` | 旧键保持 clamp/忽略非法值语义，`batch_max_event_bytes` 默认 4 MiB；Debug 保留原始配置；`ENVIRONMENT_KEYS` 由本模块与 `observability_spool` 的常量拼入，不在别处维护第二份清单；trace 级 `metadata`/`tags` 只有 `LANGFUSE_METADATA`/`LANGFUSE_TAGS` 两个环境入口（settings 无同名键）：metadata 须为 JSON 对象，非法时回退空 metadata 并记录含键名/来源/原因且不回显原值的结构化 warn，不使快照失败，tags 逗号分隔、去空白、丢空段 |
| Langfuse spool/编码/预算键 | `observability_spool.rs`：`SPOOL_ENABLED`…`SHUTDOWN_GRACE_SECS`、逐键解析与 `resolve` | spool 键逐键选胜出来源（env > `langfuse.*` settings > default），布尔/压缩/非零十进制规则见[环境变量表](../standards/environment-variables.md)；胜出值非法记录键名/来源/静态原因且不回显原值的结构化 warn，并回退默认值（不使快照失败）；跨键约束（阈值、块大小与预算）归客户端构造期校验 |
| Langfuse 配置错误 | `observability/langfuse_config.rs`：`LangfuseConfigError::Invalid { key, origin, reason }`；`assembly.rs::resolve` | 错误只带键名、来源与原因，不带原值；按来源映射为 `ConfigurationError::InvalidInput`（settings→GlobalFile，env→Environment）。类型与映射保留（注释说明当前恒为 `Ok`），langfuse 单键非法值改为告警并回退默认，不再拒绝整份快照 |
| TUI | `ui/tui_config.rs`：`TuiConfig::{from_extra,sync_to_extra}` | UI 默认值、typed 字段和 extra 保存规则；视图状态留在 TUI |

## 更新接纳边界

- 全局 settings 更新硬切移除顶层与 `config` 下的 `mcpServers`/`mcpCache`，保留
  `config.mcpRegistries`、`$schema` 与未知顶层键；workspace 不从 effective global
  导入这些键，已有 workspace `$schema` 优先。提交后使用 accepted snapshot，不能发布候选草稿。
- `~/.peri/settings.json` 旧 `mcpServers`/`mcpCache` 无自动迁移；用户须手工把条目
  搬到 `~/.peri/.mcp.json` 顶层 `mcpServers`。
- `update_mcp` 只接受显式无来源输入或本 cwd `.mcp.json` 的 Project server；
  拒绝 Global / Plugin / Builtin / 其他 cwd.Project，防止 merged 全局凭据落入项目。
  全局单项写入走 `apply_global_mcp_server`，CAS 对比全局 `.mcp.json` 原始字节；
  `mcpRegistries` 事务仍写 `config.mcpRegistries`。
- expected revision 是编辑开始的基线，提交时不能改取最新版。TUI 即时入口 `save_effective` 在提交时取 revision，Login/Model 长草稿使用
  `save_effective_at`；ACP 远程 wire token 接线不在本 crate 的版本保护闭环内。

## Consumer 接线

- ACP `host/requests/config_options.rs` 持久字段按 candidate → 验证 → 保存 →
  accepted snapshot 发布；失败不改 live provider / agent cache、不 notify、不 success。
  回归入口 `host/requests_config_options_test.rs`。
- ACP 的 `provider/{config,store}.rs` re-export core 类型与 `ConfigSource`；
  `provider/mod.rs` 将 `ResolvedProvider` 转成 `LlmProvider` 和具体 Model adapter。
- `peri-acp/src/host/assemble.rs` 将 `ConfigSource::snapshot` 注入新建 MCP pool，
  并从同一 snapshot 获取 host Langfuse 配置。
- `peri-middlewares/src/mcp/client/mcp_client_pool.rs::set_configuration_snapshot` 在初始化前只写一次，
  `configuration_revision` 可核对绑定版本；`initialize.rs` 选择 snapshot loader。
- `peri-middlewares/src/mcp/config.rs` 只做插件采集/执行参数展开/builtin overlay；
  基础合并与校验委托 core。snapshot 目录写法不同时，经 `io::same_file` 核对同目录，
  不重读冻结配置；回归见 `mcp/config/snapshot_test.rs`。未注入 snapshot 的 adapter 仍调用 core 规则。
- Controller `langfuse/config.rs` re-export `LangfuseConfig`；TUI
  `config/tui_config.rs` re-export `TuiConfig`，`kit/entry.rs` 优先从 snapshot 初始化。
- ACP `host/workspace.rs` 用 `snapshot.resources().disable_bundled_skills` 构造
  workspace 资源输入；正常 snapshot 路径不重新读取全局关闭位。技能回归 fixture
  `requests_skill_resources_test.rs::skill_server_config` 使用选中的 global 配置路径。

## 验证入口与限制

- `system_test.rs`：scope/revision、隔离、冻结、失败不 publish、stale revision、
  外部环境/文件变更、CAS/I/O 失败、兄弟域保留、global 失效，以及来源解释省略密钥而 Debug 保留原始输入；
  其 `system_test/concurrency.rs` 验证暂停配置源时读已发布快照不阻塞、并发写仅一个 revision 成功。
- `settings_test.rs`（含 `mcp_global_file` 子模块）：固定布局、同文件身份、差异保存、显式 reload、lenient
  错误禁止写错层、unknown 顶层字段保留；全局 sibling `.mcp.json` 加载、旧 settings MCP
  字段忽略、工作区覆盖全局、全局保存移除旧 MCP 键。
- `settings_revision_test.rs`：全局 `.mcp.json` 外部修改使 revision 冲突，保存不覆盖外部改动。
- `app_test.rs`、`mcp_test.rs`、`observability_test.rs`、`ui_test.rs`、`resources_test.rs`：领域规则；
  `mcp_test.rs` 覆盖 `global_mcp_path` 与 settings 旧字段忽略。
- `mcp_global_write_test.rs`：全局 `.mcp.json` 单项安装/更新/卸载、未知键与 `x-registry` 保留、重复/缺失/损坏/保留名校验；`system_test/mcp_global_write.rs` 覆盖 CAS 与 `mcpRegistries` 事务隔离。
- `mcp_redact_test.rs`：配置环境变量/header/URL userinfo/Bearer 脱敏与文本截断。
- `observability_spool_test.rs`、`assembly_test.rs`：全部键逐项与默认、新键胜出来源与归一化、非法胜出值回退默认并记录键名/来源/原因且不回显原值、禁用 spool 不改动既有文件。
- `mcp-packages/config/src/cas_test.rs`：missing/empty 区分、冲突、并发 CAS 与 wire。

典型命令：`cargo test -p peri-config --lib -- mcp`、`cargo test -p peri-config --lib -- system::tests`。
输入读取非跨文件事务，CAS 不保护不合作编辑器；旧 pool 与 session prefix 不会自动热更新。

## 配置 I/O 适配

`peri-config::io` 是配置读取与写入的部署边界，读写入口转发给 `peri-mcp-config` 的 MCP 数据面；`global_mcp_config_path()` 由当前全局 settings 路径派生同目录 `.mcp.json`。
