# MCP Registry 客户端（Phase 1）

**现行设计**　用户可在 MCP 面板或 `peri mcp` CLI 浏览官方 Registry（匿名 `/v0.1`），把 npm（`npx` stdio）或 Streamable HTTP 服务安装到全局 `~/.peri/.mcp.json` 顶层 `mcpServers.<实例>`，并用条目上的 `x-registry` 追踪来源；`mcpRegistries` 仍保存在全局 settings 的 `config.mcpRegistries`。当前会话经 MCP control `reconcile` 立即应用；缺依赖时 Doctor 诊断并由准入跳过，不写 `disabled`。`~/.peri/settings.json` 中旧的 `mcpServers`/`mcpCache` 不再读取或写回，没有自动迁移（手工把条目搬到 `.mcp.json` 顶层；见 [配置权威面](02-configuration-authority.md)）。

## 责任边界

| 部件 | 位置 | 职责 |
|---|---|---|
| 纯解析 / 转换 | `peri-mcp-core::registry` | 目录 JSON、路径编码、候选选择、InstallPlan；不联网、不写盘 |
| HTTP 客户端 / 来源 | `peri-middlewares::mcp::registry` | 匿名 GET、限流/错误分型、`mcpRegistries` 解析；浏览不做转换 |
| 全局写入 | `peri-config` `mcp_global_write` / `mcp_registries` | 对全局 `.mcp.json` 顶层 `mcpServers` 做单项 CAS（安装/更新/卸载），保留未知顶层键、`$schema` 与条目 `x-registry`；`config.mcpRegistries` 仍写全局 settings |
| Doctor / 准入 | `peri-middlewares::mcp::doctor` | 展开前依赖树；普通实例缺必需项 → `Skipped` |
| 会话协调 | `McpControlRequest::Reconcile` | 按已提交快照 upsert/remove；代次隔离 |
| TUI / CLI | `peri-tui` MCP 三页签与 `peri mcp` | 共用上述逻辑；默认打开 Installed 不联网 |

## 不变量

1. 默认可安装范围只有 npm+stdio 与 `streamable-http`；其余只读并给原因。
2. 版本检查与更新必须由用户触发；禁止后台 Registry 查新或自动升级。
3. 安装成功判据是全局 `.mcp.json` 已提交；连接与工具发现另行判定。
4. `x-registry` 与 `mcpRegistries` 只参与管理/诊断，不进入握手或模型工具描述。
5. 测试与 CLI 可用 `PERI_HOME` / `--config-file` 隔离全局 settings 及同目录 `.mcp.json`，不得触碰开发者日常 `~/.peri`。

## 相关章节

- 配置权威与写锁：[02-configuration-authority.md](02-configuration-authority.md)
- 启动准入：[22-mcp-admission.md](22-mcp-admission.md)
- 缓存：[24-mcp-cache.md](24-mcp-cache.md)
- ACP 控制（含 reconcile）：[42-acp-mcp-control.md](42-acp-mcp-control.md)

Phase 1 验收矩阵与排除项以项目设计文档为准；仓库内本页只固定实现落点与不变量。
