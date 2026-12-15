# Changelog

[GitHub Releases](https://github.com/KonghaYao/peri/releases) 记录各 `agent-v*` 发布版本的变更和下载资产。主分支的改动不等于已经发布。

## 主线与已发布版本

以下按产品区分发布记录；日期按 GitHub Release 的 UTC 日期，提交用于固定源码。发布资产、版本间完整变更与校验值以对应 Release 为准。仓库 `Cargo.toml` 的 workspace 版本、npm 包版本和镜像标签不能互相推导。

### Agent

| 基线 | 用户能观察到的变化 |
| --- | --- |
| [主线 e20e4c2](https://github.com/KonghaYao/peri/commit/e20e4c2ad9d2dcc713bc6895c15b766e8e7007fc) · 2026-12-15（UTC+8 提交） | [#776](https://github.com/KonghaYao/peri/pull/776)：修复无标题会话、Herdr 图片宽度、查看器按钮与看板截断。晚于下面的 5.8.1，不属于该版本。 |
| [5.8.1](https://github.com/KonghaYao/peri/releases/tag/agent-v5.8.1) · 2026-12-14 · `d398967` | Managed Agents 与共享会话服务更新，ACP 统一为 v2，Mini 接入 PGX，新增 NSH 工作台源码，需单独启动。Workflow 计入后台工作。Coordinator 以普通消息委派 lead，再由 lead 拆给 worker；也可直派执行与独立验收；工作区看板最终为 task → item 两层，旧 goal 文件不读、不迁移、不删除。 |
| [5.8.0](https://github.com/KonghaYao/peri/releases/tag/agent-v5.8.0) · 2026-12-11 · `80d26a2` | Mini 双架构镜像、会话调度与回收，Compact Skill、会话 Cron、配置写锁。 |
| [5.7.1](https://github.com/KonghaYao/peri/releases/tag/agent-v5.7.1) · 2026-12-09 · `008fd90` | Mini 与 Cluster 共享执行逻辑；长会话重绘优化。 |
| [5.7.0](https://github.com/KonghaYao/peri/releases/tag/agent-v5.7.0) · 2026-12-07 · `1525d21` | Interview 可在访谈期间后台探索；托管沙箱按需启动，修正回合终态处理。 |

### 独立分发

- [Sandbox 0.2.1](https://github.com/KonghaYao/peri/releases/tag/peri-sandbox-v0.2.1)（2026-12-04，`12b31f0`）由[独立工作流](.github/workflows/peri-sandbox.yml)构建。安装 Agent 不会同时安装 `peri-sandbox`。后续主线的服务能力请与所用标签核对。
- [Agent 归档](.github/workflows/release-agent.yml)携带 [Workflow sidecar](.github/workflows/workflow-sidecar.yml)；runner 包与协议单独定版，见 [package.json](npm-packages/@peri-workflow/package.json)。[Mini 镜像](.github/workflows/release-mini-image.yml)与 [Cluster 镜像](.github/workflows/deploy-images.yml)走不同工作流，不是 Agent 压缩包内的程序。镜像构建记录不代表部署或验收。

文档和外置补丁不构成发布。查阅[设计](docs/design/README.md)、[功能与验收映射](docs/verification/feature-acceptance.md)时，请区分已实现、已验证和已发布。

以下保留早期 Perihelion Agent 的历史记录。

---

## v0.99.14 — 2026-06-02

### Performance

- 全局分配器从 mimalloc 切换到 jemalloc，碎片管理更优
- tokio worker_threads 限制为 4，18 核机器节省约 56 MB 栈空间
- list_threads 排除 cached_context 大字段，每线程内存从约 1 MB 降至约 1 KB
- LlmCallStart.messages 改为 Arc\<Vec\>，消除每次 LLM 调用的全量 clone
- history_for_cancel 用 Option\<MessageId\> 替代完整消息 clone

### Features

- **Rewind 对话回滚**：双击 ESC 弹窗选择回滚点，支持 /rewind 命令
- **/gc 命令**：手动内存回收 + RSS/jemalloc breakdown 诊断

### Bug Fixes

- PermissionRequest hook 在 Bypass/AutoMode 下不应触发
- 从 ~/.claude/settings.json 加载全局 hooks + TUI 退出时 fire SessionEnd
- /clear 时关闭旧 session 防内存泄漏
- 过滤 ACP 下发命令中与本地注册表重复的条目
- AgentResult invoke 消息优化，防止 LLM 轮询循环

### Refactoring

- CLAUDE.md 拆分为子模块文件
- 提取 ACP 共享逻辑，消除 TUI/Stdio 重复代码
- 移除 /split 命令
