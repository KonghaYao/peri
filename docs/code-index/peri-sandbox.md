# peri-sandbox 代码索引

`peri-sandbox-service` 构建 `peri-sandbox`。同一 Rust 二进制负责本地单实例、执行端、可选的多机主控、Workspace worker 和 Linux Vault 私桥。[操作说明](../../peri-sandbox-service/README.md) · [Sandbox v1](../design/peri-sandbox-v1.openapi.yaml) · [Swarm 对接](../design/63-swarm-environments.md)

| 关注点 | 代码入口 | 职责 |
| --- | --- | --- |
| 本地单实例 | [本地命令](../../peri-sandbox-service/src/local/)、[SDK 适配器](../../npm-packages/@peri-sdk/src/sandbox/native.ts) | `run` 管理单个工作区。SDK 显式注入 `createPeriSandboxAdapter()`，通过子进程取得 MCP 端点。关闭保留数据，显式删除交给 Rust。 |
| 服务启动、自检 | [main.rs](../../peri-sandbox-service/src/main.rs)、[config.rs](../../peri-sandbox-service/src/config.rs)、[doctor.rs](../../peri-sandbox-service/src/doctor.rs) | `serve` 与 `doctor` 共用启动配置。默认回环和内嵌 SRT，要求 Bearer。普通工作区可以显式 `--disabled-srt`。 |
| 原生 API | [v1/mod.rs](../../peri-sandbox-service/src/v1/mod.rs) | 登记、观察、启动、停止与退役。资源返回工作区头。管理和文件失败使用 HTTP Problem。 |
| 持久身份 | [v1/registry.rs](../../peri-sandbox-service/src/v1/registry.rs)、[bindings.rs](../../peri-sandbox-service/src/bindings.rs)、[protocol](../../peri-sandbox-protocol/src/lib.rs) | SQLite 保存登记和运行绑定。协议 crate 持有 ID 格式、派生函数与工作区响应头。旧普通 `bindings.json` 可离线导入。 |
| 启停和回收 | [lifecycle](../../peri-sandbox-service/src/lifecycle/)、[idle.rs](../../peri-sandbox-service/src/idle.rs) | 按环境串行提交身份变更。worker 完成 MCP 握手与工具列表后才可用。停止先结算在途请求和后台任务，再确认退出。 |
| Worker 和设置 | [mcp_start.rs](../../peri-sandbox-service/src/mcp_start.rs)、[launcher](../../peri-sandbox-service/src/lifecycle/launch.rs)、[settings.rs](../../peri-sandbox-service/src/settings.rs) | 同一二进制提供 stdio Workspace worker。设置提供默认和命名 profile。旧文件的 `periPath` 与 `periSha256` 可保留并校验格式。 |
| MCP | [mcp](../../peri-sandbox-service/src/mcp/) | [v1 路由](../../peri-sandbox-service/src/v1/mod.rs)按需启动或复用普通工作区的 worker，再转发请求。响应体 guard 持有在途占用，订阅 relay 和任务记账参与回收判定。 |
| 文件 | [files](../../peri-sandbox-service/src/files/) | v1 分页列表和原始字节读写。路径锚定在 workspace；写入使用原子提交、准入限额和删除屏障。 |
| 多机主控 | [v1/cluster.rs](../../peri-sandbox-service/src/v1/cluster.rs)、[compose_inventory.rs](../../peri-sandbox-service/src/v1/compose_inventory.rs)、[deploy/peri-sandbox-herdr](../../deploy/peri-sandbox-herdr/) | 经 herdr-compose loopback 连接各执行端；`compose-nodes` 从 compose ports 生成清单；持久化分配与操作序号。 |
| Vault | [vault](../../peri-sandbox-service/src/vault/) | 私有 Unix socket 和继承 FD 交接凭据。Vault 独立根和 cgroup 归属，使用内嵌 SRT。 |
| Swarm 客户端 | [sandbox/client.rs](../../peri-swarm/src/sandbox/client.rs)、[sandbox/client/native.rs](../../peri-swarm/src/sandbox/client/native.rs) | 核对身份、持久工作区和可信 MCP URL。Swarm 持有逻辑环境与会话，客户端通过 v1 装配 hosted 工作区。 |

测试入口见 [原生 v1 验收](../verification/peri-sandbox-native-v1.md) 与 [Vault 验收](../verification/peri-sandbox-native-vault.md)。本地 CLI 与 SDK 适配器见 [单实例工作区](../design/67-sandbox-instance.md)。
