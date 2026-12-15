# Sandbox 本地实例与工作区

> 状态：现行设计。Rust `peri-sandbox` 负责工作区、隔离策略、worker 和 MCP 转发。TypeScript SDK 负责启动这个程序并把就绪的工作区交给宿主。[CLI](../../peri-sandbox-service/README.md) · [SDK 用法](../../npm-packages/@peri-sdk/README.md) · [验收记录](../verification/peri-sandbox-native-v1.md)

## 选择入口

| 场景 | 入口 | 实例由谁持有 |
| --- | --- | --- |
| 在终端使用一个本地工作区 | `peri-sandbox run` | 前台 Rust 进程，收到退出信号后停止 |
| Node 或 Bun 宿主为 Chat 提供工作区 | `@peri-code/sdk/sandbox` 中的 `createPeriSandboxAdapter()` | 每个实例一个 `peri-sandbox run --stdio` 子进程，宿主持有其输入管道 |
| Swarm 管理多个环境、文件与空闲回收 | `peri-sandbox serve` | 持有登记库的常驻服务，通过 [Sandbox v1](peri-sandbox-v1.openapi.yaml) 管理 |
| 挂载 Vault | [Swarm 与 Vault 私桥](68-sandbox-vault-runtime.md) | Linux 宿主上的 Rust 服务 |

本地实例与托管服务使用独立的数据根。两者复用 Rust [启动器](../../peri-sandbox-service/src/lifecycle/)、[Workspace worker](../../peri-sandbox-service/src/mcp_start.rs) 与 [MCP 代理](../../peri-sandbox-service/src/mcp/)。本地实例只开放自己的回环 MCP 端点，无需部署 Swarm、PostgreSQL 或主控。托管环境的登记、停止与永久退役语义见 [Swarm 环境契约](63-swarm-environments.md)。

## 启动与配置

1. `run` 接受 `--sandbox-id sbx_<32 位小写十六进制>`，也可用 `--session-key` 经[共享算法](../../peri-sandbox-protocol/src/lib.rs)派生 ID。两者都省略时生成新 ID。需要复用数据的宿主应保存 ID 与根目录。
2. 设置文件按 `--settings`、`PERI_SANDBOX_SETTINGS`、`~/.peri-sandbox/settings.json` 的优先级解析。只有默认路径可以缺省。可用 `init` 在私有目录中创建文件，已有文件不会被覆盖。默认会在文件旁创建 `sandboxes/` 并写入 `sandboxesRoot`，也可显式传 `--sandboxes-root`。旧配置中的 `periPath` 与 `periSha256` 只做格式检查，worker 始终来自同一个 Rust 二进制。
3. 数据根按 `--sandboxes-root`、settings 的 `sandboxesRoot`、`~/.peri-sandbox/sandboxes` 解析。实例默认使用 `<根>/<id>/workspace`，并在 `<根>/<id>/home` 持久化运行目录。显式 `--workspace` 可使用既有的私有绝对目录。外部目录与托管根必须分离。
4. `--profile` 选择 settings 中的命名配置，`--profile-json` 传入单次配置，二者互斥。若文件包含多个配置且未指定 `defaultProfile`，必须显式选择。启动器统一处理策略和资源额度。可按实例指定端口、启动与停止预算、Bash 调用预算和最低可用空间。设置字段以 [Rust 解析器](../../peri-sandbox-service/src/settings.rs) 为准。
5. 本地 Linux 默认使用 systemd 用户单元。若宿主采用进程组，可显式设置 `PERI_SANDBOX_PROVIDER=process-group`。macOS 使用进程组。只有 systemd 模式有相应的 cgroup 资源额度。普通实例默认使用内嵌 SRT，启动失败直接报错。显式 `--disabled-srt` 的直连模式仅适合受信环境中的联测，无法验证隔离。平台依赖见 [provider 说明](../../peri-sandbox-service/README.md)。本地检查用 `doctor --local`。给 `doctor` 传入 `--settings` 或 `--sandboxes-root` 时同样检查本地配置。无参数 `doctor` 检查托管服务。

| 实例参数 | SDK 字段 | 含义 |
| --- | --- | --- |
| `--workspace` | `workspacePath` | 使用宿主提供的外部工作区 |
| `--profile` / `--profile-json` | `profileName` / `profile` | 选择命名配置或提供单次配置 |
| `--port` | `port` | 回环端口，默认 0 由系统分配 |
| `--startup-timeout-ms` / `--stop-timeout-ms` | `startupTimeoutMs` / `stopTimeoutMs` | worker 启停预算，单位为毫秒 |
| `--bash-calls` | `bashCalls` | 每次运行的 Bash 调用上限，默认 10,000 |
| `--min-free-bytes` | `minFreeBytes` | 启动时检查托管根可用空间，默认 1 GiB，0 跳过 |

## 就绪与停止

[Rust 本地命令](../../peri-sandbox-service/src/local/)在工作区中拉起 worker，完成 MCP 握手后才交付连接信息。默认地址为 `127.0.0.1` 上系统分配的端口，路径为 `/mcp`。[本地路由](../../peri-sandbox-service/src/local/http.rs)注册 POST、GET 和 DELETE；[托管 v1](../../peri-sandbox-service/src/v1/mod.rs) 的 `/v1/sandboxes/{id}/mcp` 只注册 POST。每次本地启动获得独立凭据。不要记录就绪消息的完整内容。

| 模式 | 就绪消息 | 停止 |
| --- | --- | --- |
| 前台 `run` | 输出 `id`、`workspacePath`、`mcpUrl` 和本次运行专用的凭据文件路径 `tokenFile`。文件仅属主可读，正常退出时清理 | SIGINT 或 SIGTERM |
| `run --stdio` | stdout 输出一行 JSON，包含 `sandboxId`、`workspacePath`、`mcpUrl` 和 `token`。宿主独占管道 | stdin EOF、SIGINT 或 SIGTERM |

这里的 stdio 管道负责就绪与退出。实际工具调用经回环 HTTP MCP 到达 Rust 代理，再转发给 worker。文件工具按工作区边界处理路径。Bash 和 Grep 的运行范围还取决于 SRT 与操作系统策略。本地宿主与沙箱控制面在同一信任范围内。

同一根目录可并行运行不同 ID。实例按 ID 持锁。停止时等待 worker 退出并保留工作区。遇到未清理的旧占用标记或无法确认停止时，先核对原宿主与进程状态，避免并发接管或删除。仅在明确需要清除数据时调用 `delete --sandbox-id <id>` 或 `delete --session-key <key>` 并使用原数据根。该命令拒绝删除运行中的实例，仅删除该 ID 的托管数据，允许重复执行。显式外部工作区始终由宿主管理。重新打开时须再次提供外部路径。

## SDK 迁移

从独立 npm 实现迁移时，先停止旧实例、保存工作区与设置，确认旧 CLI 已从命令搜索路径中移除，再安装 Rust 二进制。宿主可用 `binaryPath` 固定可执行文件。删除对旧 npm 包的依赖。直接调用旧 `startSandbox` 的代码需要迁移。

| 旧接口或选项 | 迁移操作 |
| --- | --- |
| `startSandbox()`、`deleteSandboxData()` | 用 SDK manager 启动和关闭实例，或运行 Rust 的 `run`、`delete`。只清除已停止的工作区时，也可以直接调用适配器的 `deleteData(id)`。 |
| `sessionKey` | CLI 继续支持 `--session-key`。SDK 调用 `start({ sandboxId })` 时使用原 ID，未指定时会创建新实例。 |
| `vault` | 本地适配器不接收 Vault 启动材料。需要挂载凭据的工作负载迁往 [Swarm 与 Rust Vault 私桥](68-sandbox-vault-runtime.md)。普通 profile 中的主机声明本身不会开启 Vault。 |
| `token`、`tokenFile`、`host` | 本地适配器不接受这些覆盖项。实例固定使用 IPv4 回环地址并生成独立凭据，连接时读取本次的 MCP 描述符。交互式 CLI 自行管理凭据文件。 |
| `periPath`、`periSha256`、`allowPeriBinaryDirectory` | 从启动选项移除。由部署方选择 Rust 二进制，按需检查配置中的运行时可读目录。 |
| `initSettings()`、设置读取工具 | 用 `peri-sandbox init` 创建设置，用 `doctor --local` 检查。旧文件有多个 profile 时，显式指定要沿用的配置。 |

```ts
import { SandboxManager, createPeriSandboxAdapter } from "@peri-code/sdk/sandbox";

const manager = new SandboxManager({ adapter: createPeriSandboxAdapter() });
const handle = await manager.start();
try {
  const workspace = handle.workspace;
  const server = await handle.mcpServer();
  // Supply workspace and { [server.name]: server.config } to the host's chat.
} finally {
  await handle.close();
}
```

[SDK 的 manager 和 handle](../../npm-packages/@peri-sdk/src/sandbox/) 仍支持宿主显式注入其他适配器。[官方适配器](../../npm-packages/@peri-sdk/src/sandbox/native.ts)负责子进程交接、取消与结果映射。SDK 主入口、浏览器视图与观测入口无需安装或启动沙箱。原生二进制由部署方提供，缺失时启动失败。

- `workspace` 返回工作区引用，本地的 `hostPath` 与 `runtimePath` 相同。宿主负责将引用和 `mcpServer()` 生成的带鉴权信息的描述符绑定到 [Chat](44-sdk-chat.md)。不要向浏览器转发描述符。
- 已就绪实例意外退出时，适配器通过 `exited` 通知 handle，使旧端点失效。
- `stop()` 保留 handle 以便再次启动。每次启动后重新取得描述符，旧 URL、凭据和在途工具状态均不可复用。
- `close()` 关闭实例并释放 handle。需要删除数据时显式传入 `{ deleteData: true }`，由 Rust 完成删除。宿主等待期限可能早于 worker 退出。关闭超时时保留 handle，待原进程退出后重试关闭。
- 旧 TypeScript 的[历史验收](../verification/sandbox-compatibility.md)只适用于当时版本。现行测试分开记录 SDK、真实子进程、平台隔离和托管服务结果。
