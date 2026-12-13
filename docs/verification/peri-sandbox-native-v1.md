# Rust Sandbox 本地实例、v1 与 Mini 验收

> **历史基线**　本文的 Mini 联测使用 PostgreSQL 17.12。当前 [Mini 启动指南](../reference/swarm-mini.md) 使用 PGX（PGBoxDB），本文的结果仅适用于记录的环境，不覆盖新版 pgx、容器入口或 Compose 启动链路。

## 2026-12-03 本地 CLI 与 TypeScript SDK

本节针对 `2dbf7cbb2` 上的[本地实例迁移](../design/67-sandbox-instance.md)。旧 npm 实现的测试仅保留为[历史记录](sandbox-compatibility.md)。下方 Swarm、Mini 和 Vault 的早期记录各有自己的基线。

从仓库根目录复跑。Linux CI 为 SDK 指定本次构建的 Rust 二进制。macOS 也可手工运行同一任务。

```bash
./scripts/cargo-rmcp-patched.sh test --locked -p peri-sandbox -p peri-sandbox-protocol
mise run test:sandbox-sdk
```

[SDK 联测任务](../../scripts/test-sandbox-sdk.sh) 默认构建原生程序，也可使用环境变量 `PERI_SANDBOX_TEST_BIN` 指向已有构建。脚本按锁文件安装 SDK 依赖，检查类型，构建 SDK，再运行沙箱测试。单独运行 SDK 测试时需确认传入了二进制并实际执行了[进程联测](../../npm-packages/@peri-sdk/tests/sandbox-native.integration.test.ts)。该用例从构建后的 SDK 导入适配器，要求 MCP 可列工具，运行中拒绝删除，重启后可读回工作区文件，凭据更新，并且显式删除可重复执行。

Linux x86_64 本地验证使用 Node 24.22.3、Bun 1.4.5 和 TypeScript 7.0.2。

| 范围 | 结果 |
| --- | --- |
| Rust 沙箱与协议 | 两轮各 199 项通过，其中 [本地 CLI](../../peri-sandbox-service/tests/local_cli.rs) 6 项直连测试覆盖前台停止、管道关闭、工作区复用、冲突、显式删除和本地自检。全仓格式检查与沙箱相关 crate 的全目标 Clippy 通过，外部依赖 `srt-proxy` 仍有警告。 |
| SDK 沙箱 | `mise run test:sandbox-sdk` 通过，含类型检查、构建和 54 项测试。Bun 经真实 MCP 读回文件，Node 确认删除实例保留调用方提供的外部工作区。超时用例确认宿主等待先到期时保留 handle，可在子进程退出后重试关闭。 |
| 独立项目安装 | 按 [SDK README](../../npm-packages/@peri-sdk/README.md) 构建并执行 `npm pack`，新建 ESM 项目用 npm 安装 tarball。严格类型检查在 bundler 和 NodeNext 解析模式下均通过。Node 并发启动两个实例，均可列工具。运行中删除被拒绝，重启后数据仍在，显式清除后外部文件仍在。 |
| 旧配置迁移 | 从基线取旧 `settings.example.json`，仅将数据根换为临时目录。按原算法用含中文的会话键预建工作区与标记文件。Rust CLI 通过 `--session-key` 打开，结束后再由独立安装的 SDK 通过相同 ID 打开。两次路径一致，标记文件和原设置内容均保留。 |
| Node 并发复跑 | 同时运行 6 个工作区，各停止再启动 5 次。各工作区的内容互不混淆，显式清理后对应的托管目录均已移除。 |
| SDK 全量测试 | 591 项通过、2 项失败。两项均在原基线复现。`chat-document.test.ts` 引用了不存在的 `session-docs`，`chat-action.test.ts` 预期拒绝一条实际被接受的 elicitation 答案。 |
| Swarm 沙箱相关单元测试 | 18 项通过。7 项 Vault 用例因测试夹具要求的 `/tmp` 目录不存在，在创建临时目录时失败，未执行到私桥协议断言。排除这 7 项后重跑，18 项通过。独立环境检查也观察到创建 Unix socket 返回 `EPERM`。 |
| 文档 | 功能目录、历史清单、仓内 Markdown 链接检查通过。检查器自身 28 项测试通过。 |

本轮成功的进程联测使用直连 worker，覆盖普通实例的协议和生命周期。平台隔离还需单独验收。

- Linux systemd 本地自检报告 cgroup v2 不可用。
- Linux 进程组本地自检通过，但实际内嵌 SRT 在 MCP 握手前报告 `Failed to start local proxy`。尚未确定底层原因。
- 本机没有 macOS 环境。

要在具备平台依赖的宿主上复跑内嵌 SRT，执行 `PERI_SANDBOX_TEST_SRT=1 mise run test:sandbox-sdk`。按所选 provider 分别记录 Linux systemd、Linux 进程组与 macOS 的结果。该任务不覆盖 Vault 私桥、Swarm 部署或镜像。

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

[Sandbox v1 契约](../design/peri-sandbox-v1.openapi.yaml) · [Mini 本机启动](../reference/swarm-mini.md)
