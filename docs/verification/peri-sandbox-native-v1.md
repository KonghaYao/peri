# Rust Sandbox v1 与 Mini 验收

## 2026-12-03 Swarm 原生链路

基于主线 `81b672f` 验证清理和 Swarm 对接。运行对象是 `--no-default-features` 构建的 Mini、Rust `peri-sandbox`、本地 PostgreSQL 17.12 的独立状态库和会话库，以及只监听回环的合成模型。客户端使用 OpenAI Node SDK 7.60.0。

| 场景 | 本地结果 |
| --- | --- |
| Agents API | SDK 以结构化 `input` 创建 hosted 会话，复用已登记的环境，发送后续输入。 |
| 文件与 Workspace MCP | SDK 上传和列目录。原生 MCP 读取同一文件，实际 Bash 调用读取上传数据、写入新文件并读回。 |
| Mini 冷重启 | 会话和 items 与重启前一致，`afterSeq=0` 返回 SSE 200，模型调用保持 4 次。 |
| 重启后继续追问 | 打开尾游标订阅后提交 SDK 追问，附着原沙箱并收到实时 SSE。持久游标从 9 增至 11，模型调用从 4 增至 5。 |
| 统一入口 | 同一二进制启动一个回环主控和两个执行端。两个沙箱落在各自执行根，预留态完成文件读写与列表，显式启动后由主控代理实际 MCP Read。两个 URL 均指向主控。 |
| 配置与契约 | `serve` 和 `doctor` 拒绝缺 token、旧 HTTP 开关和外置 SRT。原生 settings 自检通过。OpenAPI 的 10 个 operation ID 唯一，本地引用和工作区响应头校验通过。 |
| Sandbox 测试 | `test --locked -p peri-sandbox -p peri-sandbox-protocol` 通过 182 项，覆盖 v1 路由、旧登记离线导入、MCP 转发、启动器与文件删除屏障。 |
| Mini 单元回归 | `test --locked -p peri-swarm --no-default-features --lib -- --skip sandbox::vault::tests` 通过 696 项，44 项原有 ignore。7 项依赖真实 Unix socket 的 Vault 客户端测试从该次运行排除。 |
| 独立 npm SDK | TypeScript 构建及 65 项 SDK、设置和 Vault 适配单元测试通过。 |

实际 worker 使用普通 `--disabled-srt`。本地环境的 AF_UNIX 探针返回 `EPERM`。本轮的真实进程联测覆盖普通工作区、网关持久化和 SDK，默认 SRT 隔离、Vault 私桥、pgx 发行包、Herdr 跨物理机及 TLS 仍属独立验收场景。

## 初版 Sandbox v1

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
