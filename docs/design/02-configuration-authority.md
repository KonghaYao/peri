# 配置如何解析、发布与生效

> 状态：现行设计。

`peri-config` 把一组输入解析为带版本的只读配置快照。宿主从同一快照为新会话选择模型、基础 MCP 配置与资源开关。工作区有各自的作用域；同一进程可同时持有多份配置及其旧版本。[核心实现](../../peri-config/src/system.rs)

## 输入与选择

作用域由绝对 cwd 和选中的全局 settings 路径确定。全局 MCP 文件固定为该 settings 同目录的 `.mcp.json`（`global_mcp_path`：默认 `~/.peri/.mcp.json`，随 `PERI_HOME`、`--config-file` 与测试隔离路径推导），由 `ConfigurationInputs.global_mcp` 独立采集；工作区 `{cwd}/.mcp.json` 仍由 `project` 输入承载。来源层还包含 `{cwd}/.peri/settings.json`、工作区 `.mcp.json`、全局 `.mcp.json` 和具名环境变量。同一物理文件只采一次。配置 MCP 独立引导，提供文本、环境和按字节比较写入，先于待装配工具池。选择远程来源时环境值来自该 provider。

| 领域 | 有效值如何得出 |
| --- | --- |
| Settings | 工作区按领域覆盖全局。profiles 整体替换，MetaHarness 和 beta 开关逐键合并。 |
| Provider | `MODEL_PROVIDER`、`MODEL_TYPE` 齐备时选择指定 provider 和档位；两者都缺省时使用 active profile，仅给一个时无有效绑定。保存可接受缺模型容量的未完成绑定，执行须满足所选档位的要求。 |
| MCP | 实例配置只来自工作区 `{cwd}/.mcp.json` 与全局 `.mcp.json`，按 global、plugin、project 的顺序合并，工作区覆盖全局，手工条目参与插件去重。全局文件沿用 `.mcp.json` 的 `mcpServers`/`mcpCache` schema。参与 cache 开关的来源任一为 false 即关闭。 |
| 观测、界面与资源 | Langfuse 在全局设置上应用具名环境覆盖；UI 消费合并设置；[资源开关](../../peri-config/src/resources/resource_configuration.rs)只读全局：先取 `config.disableBundledSkills`，缺键才取顶层 `disableBundledSkills`。选中值非布尔或两处均缺省时为 `false`。 |

`~/.peri/settings.json` 顶层与 `config` 下的 `mcpServers`/`mcpCache` 不再读取，也不再写回；没有自动迁移或低优先级兜底。全局 settings 保存会移除这些旧键，保留 `config.mcpRegistries`、`$schema` 与未知顶层键；`mcpRegistries` 仍留在 settings。迁移说明：用户需手工把 `settings.json` 中的 `mcpServers` 条目搬到 `~/.peri/.mcp.json` 顶层 `mcpServers`（与项目 `.mcp.json` 同形状），不提供自动迁移命令；旧字段仅被忽略。`--settings-stdin` 只替换 settings 文档，仍读取同一用户的全局 `.mcp.json`。

`resolve` 校验已采集输入并生成不可变快照。revision 由作用域和内容决定；多文件按序采集，全局 `.mcp.json` 的外部修改同样使保存冲突。领域解释返回 `field`、`revision`、`contributors`、`rule`，说明参加计算的来源，不逐字段报告胜者或原值。[来源规则](../../peri-config/src/assembly.rs) · [Provider 解析](../../peri-config/src/provider.rs)

排查 provider 选择时以实际绑定为准。`assembly.rs` 中 `Provider` 的 `merge_rule` 仍将环境变量描述为后备来源；`provider.rs` 在两项环境变量齐备时直接用该组合解析，不会在组合无效时改用 active profile。

独立运行 `peri mcp-start` 时只解析命令参数和项目 MCP 配置。命令参数优先于 `mcpServers.peri.x-peri.capabilities` 和内置默认值。嵌入式宿主从快照与部署策略选择能力，二者共用声明表。模式及旧键的兼容范围见 [内置 MCP 单出口](23-mcp-builtin-routing.md)。

## 更新协议

1. 编辑开始时保留当前快照的 revision。`preview` 允许用同一个候选验证配置，例如 setup 是否仍有可用 provider。
2. `update` 或 `update_mcp` 核对 expected revision，重采输入，按负责领域生成候选并纯解析。工作区只写相对全局的差异。
3. 比较目标文件的原始字节后原子替换，成功才发布新快照。缺文件与空文件有不同的预期值。竞争写者得到冲突，失败不会提前更新 UI 或 pool。
4. 更新全局来源会使共享该路径的其他 scope 失效，下一次显式 resolve 才生成其新值。已有快照仍可读取原值。

全局 settings 保存保留 Langfuse 等兄弟域与 `config.mcpRegistries`，并移除旧 `mcpServers`/`mcpCache`；仅在 provider 的 ID、端点、协议和认证上下文兼容时复用继承的凭据。写项目 MCP 配置只接受属于本项目的输入，避免把全局凭据复制到项目文件。Registry 安装/更新/卸载以及 CLI/TUI 全局写入走全局单项事务（`preview_global_mcp_server` / `apply_global_mcp_server`）：在全局 `.mcp.json` 的原始 JSON 树中只改顶层 `mcpServers` 的目标条目，保留未知顶层键、`$schema` 与条目上的 `x-registry`，并复用同一写锁与 expected revision；`config.mcpRegistries` 仍写全局 settings，见 [Registry 客户端](32-mcp-registry-client.md)。底层锁协调对同一路径使用该协议的写者；这个保证只覆盖单文件。单文件便捷方法也不发布 scope 的快照。

## 消费端生效时机

ACP 宿主给新 MCP pool 绑定快照，再附加已发现插件和运行时配置。已有 pool 和会话的冻结前缀在同一冻结代次内继续用原版本（已提交 Async Compact 的整份刷新形成新代次，见 [System Prompt](07-system-prompt.md)）。独立 pool 若未注入快照，使用自己的配置解析入口。客户端保存或 reload 后按对应宿主的生效时机读取新值；`.mcp.json` 编辑不自动热更新当前会话，已有会话只有显式 `DiscoverMCP update` 才按最新磁盘配置刷新指定 Global/Project 实例（见 [MCP 准入](22-mcp-admission.md)）。

TUI Login 和 Model 的长编辑流程捕获草稿 revision，发生冲突后显式重载；即时编辑在提交时读取当前 revision。ACP 的 `update_config` 目前未向远程草稿传递 revision，核心 CAS 不能发现所有远程旧草稿。缺少有效 authority 的宽容读取只提供临时视图。设置保存失败时，调用方须保留旧的有效 provider 并报告错误。

插件安装、存储 locator 与凭据、工具进程的执行环境仍由各自领域管理。[Beta 开关](05-beta-flags.md) · [MetaHarness](03-meta-harness.md) · [配置代码索引](../code-index/peri-config.md)

[返回 01 总体架构](01-architecture.md) · [设计目录](README.md)
