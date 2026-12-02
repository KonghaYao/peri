# Rust Sandbox v1 与 Mini 验收

基线为主线 `36384db33` 与 PR #660 `6dd64160d` 的本地合并 `2b2ce67f4`。本次 patch 以该合并后的树为起点。

| 场景 | 本地结果 |
| --- | --- |
| #660 兼容回归 | `cargo test --locked -p peri-sandbox` 经仓库的 rmcp patch 构建脚本运行，覆盖旧 HTTP、生命周期、文件写入取消和实际 stdio MCP。 |
| 单机普通 v1 | 实际二进制完成预留、首个 `source` 保留、上传与下载、Workspace Bash 读回、显式停止、服务重启和 ID 退役。 |
| 主控与两个执行端 | 三个回环进程使用独立持久根。两个 ID 分配到两个执行端，MCP Bash 的 `pwd` 匹配 Swarm 接收的工作区路径。旧 stop 序号被拒绝，转发地址错配返回 503。原节点恢复后读到原文件。 |
| 默认 SRT | 调用进入内嵌 SRT。此环境拒绝创建 Unix socket，SRT 本地代理返回 `EPERM`，启动 API 返回 `sandbox-start-failed`。宿主隔离、网络策略与进程范围退出需要真机复验。 |
| Mini 装配 | Rust 编译检查覆盖完整构建与 `--no-default-features`。Mini 的 Cargo 图去掉 Rivet 与 OTLP 导出依赖。 |
| OpenAPI | YAML 可解析，10 个 operation ID 唯一，所有本地引用可解析。 |

普通 v1 的测试包含部署内的两执行端拓扑。Herdr 管理的两台真机、`pgx` 与 OpenAI SDK 的完整会话恢复仍需验收。Workspace 空闲唤醒接在新用户输入入口，同一已接收 turn 内的按工具唤醒仍待实现。

Vault 私桥与凭据交接见更新后的 [Rust Vault 验收](peri-sandbox-native-vault.md)。普通导入命令对登记和目录做离线检查，迁移前仍需核对 PG 绑定。Swarm 的新环境目前沿用现有的先预留、后写绑定顺序。

[Sandbox v1 契约](../design/peri-sandbox-v1.openapi.yaml) · [裸机启动](../../deploy/peri-swarm-mini/README.md#裸机启动)
