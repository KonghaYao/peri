# MCP 客户端响应缓存

状态：现行设计。

响应缓存可加速同一有效来源的重复读取。缓存不可作为系统 MCP 已就绪、任务已恢复或权限仍有效的证据。客户端缓存策略由配置快照确定，连接池在第一次能力请求前安装策略。

## 配置与生效范围

| 来源 | 输入 |
| --- | --- |
| 全局 | 全局 `~/.peri/.mcp.json` 顶层 `mcpCache`，须为布尔值；旧 `~/.peri/settings.json` 的 `mcpCache`/`config.mcpCache` 不再读取。 |
| 工作区 | 工作区 `{cwd}/.mcp.json` 顶层 `mcpCache`；没有 `mcpServers` 的文件也生效。 |
| 环境 | 配置 provider 上的 `PERI_MCP_CACHE`，接受 `true/false`、`1/0`、`on/off`，忽略大小写与首尾空白。 |

全局与工作区沿用 [MCP 准入](22-mcp-admission.md) 的配置面，`mcpCache` 由全局、工作区与环境三个来源共同决定（`false` 优先）；三项默认允许，任一来源明确设为 false 即关闭。JSON 只接受布尔值，非法环境值或配置值使初始化报错。bare 模式忽略全局与工作区文件，仍接收环境选项。缓存开关作用于整个 pool，插件与单个 server 无权放宽。

## 打开、关闭与重新连接

- 允许缓存时，持久化还需满足认证与来源限制、scope、TTL、版本和连接代际条件。动态连接的持久缓存另受来源限制。未安装策略时不允许缓存命中。
- 关闭时，同时绕过持久响应和 rmcp peer 内存响应缓存。工具描述、资源目录/模板/正文、技能列表与旧协议技能正文改走真实请求。RPC 失败向调用方返回，旧响应不作兜底。
- 初连、OAuth 后建连和重连使用相同策略；会话内共用该 pool 的执行者遵守其快照。配置重载后新建 pool 才能采用新策略。没有注入统一快照的独立 pool 仍由配置 core 解析。
- 关闭保留既有文件和失效处理，通知仍可清除过期项或更新 epoch。任务、订阅、技能注册表、输出归档及模型前缀缓存各自维护生命周期。远端 server 的缓存由服务端管理。

[配置权威面](02-configuration-authority.md) · [配置矩阵](../../peri-middlewares/src/mcp/config/cache_policy_test.rs) · [真实请求、错误与失效](../../peri-middlewares/src/mcp/client/cache_policy_test.rs) · [首次初始化约束](../../peri-middlewares/src/mcp/cache_policy_initialize_test.rs)

[返回 20 工具发现与调用](20-tool-system.md) · [设计目录](README.md)
