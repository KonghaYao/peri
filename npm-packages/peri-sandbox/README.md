# peri-sandbox

在调用者进程内启动一个 SRT/Peri 沙箱，并在 `127.0.0.1` 的随机端口提供 HTTP MCP 端点。没有 daemon、control socket 或全局 registry：实例与宿主进程同生命周期，workspace 持久化在磁盘上。

`peri-sandbox` 同时是 `@peri-code/sdk/sandbox` 的官方 adapter 实现。`createPeriSandboxAdapter()` 返回结构化满足 `SandboxAdapter` 契约的对象，由宿主注入 `SandboxManager`；`peri-sandbox` 不 import SDK 类型，兼容性由 SDK 侧测试保证。adapter 是 SDK 与具体 sandbox 实现之间的交界：SDK 只定义契约与按 `sandboxId` 的资源注册表，进程、workspace 与 MCP descriptor 由本包产生。

> 开发预览。macOS 使用 SRT + 进程组；Linux 默认使用 `systemd-run` transient unit 保留 cgroup 的 CPU/内存/进程数限制，也可用 `PERI_SANDBOX_PROVIDER=process-group` 在容器内以进程组运行（无 cgroup 限制）。适用于本机开发隔离，不是生产级多租户安全边界。

Sandbox provider 启动 workspace MCP 时会传入 `--workspace <物理路径> --confine-to-workspace`。
Read（含图片）、Write、Edit、Glob 和 `folder_operations` 应使用 workspace 相对路径（例如 `hello.txt`）；
只有规范化后仍在物理根内的绝对路径才可用。
此开关不改变 Peri session 的 cwd，也不约束 Grep 或 Bash；它们仍受实际部署的 SRT/OS 策略限制。
启动前会执行 `peri mcp-start --help` 探测该开关；不支持的 Peri 以 `unsupported_environment` 快速失败（见下文“要求”）。

## 适合什么场景

| 适合 | 不适合 |
| --- | --- |
| 在宿主进程内嵌入一个隔离的 Peri 执行环境 | 启动常驻 daemon 或控制远端主机 |
| 给 `@peri-code/sdk/sandbox` 的 `SandboxManager` 注入本地 adapter | 生产级多租户安全边界 |
| workspace 落盘、`close()` 后保留、按 id 删除 | 跨实例调度、租约或 fencing |
| 每次启动使用不同的 profile、端口或预算 | 恢复旧实例的在途请求与 Task 状态 |

## 要求

1. Node.js >= 22.12.0，macOS 或 Linux（非 root）。
2. Linux 默认需要可用的 systemd user session（`systemd-run --user`）；容器部署改用 `PERI_SANDBOX_PROVIDER=process-group`（需要 `bwrap`、`socat`、`bash`）且不需要 systemd/cgroup。macOS 需要系统自带的 `sandbox-exec`。
3. **本机 Peri 必须支持 `mcp-start --confine-to-workspace`**（默认 `~/.peri/peri`，可用 `PERI_PATH` 指定）。启动前用下面的命令验证：

   ```bash
   PERI="${PERI_PATH:-$HOME/.peri/peri}"
   "$PERI" mcp-start --help 2>&1 | grep -E '^[[:space:]]+--confine-to-workspace([[:space:]]|$)'
   ```

   输出中出现以 `--confine-to-workspace` 开头的选项行才算满足。Peri 把 clap help 也当作错误返回，
   **该命令即使支持也可能退出 1**；不要用退出码判断，以选项行为准。`startSandbox` 会在校验
   Peri SHA-256 之后执行同一探测；不满足时立即抛 `unsupported_environment`，消息包含探测命令、
   缺失的能力和升级建议，**不会创建** `<sandboxesRoot>/<sandboxId>`、`.lock` 或 `diagnostics/`。

   **发布版 Peri 5.5.0 不满足该要求。** 它的 `mcp-start --help` 只有 `--workspace`，并明确写着 “This is not an OS sandbox”；直接用 5.5.0 启动会得到 `unexpected argument '--confine-to-workspace' found`。不要用剥离该参数的 wrapper 绕过：那会让 Read/Write/Edit/Glob/`folder_operations` 的 workspace 路径约束失效。
4. SRT 随 npm 依赖安装（`@anthropic-ai/sandbox-runtime` 0.0.81），无需单独安装。

## 安装

`peri-sandbox` 是仓库内的 `private` 开发包（`private` 只阻止 `npm publish`，不阻止从 tarball 安装），不从 npm registry 安装。下面分别是独立消费者和仓库内开发的路径。

### 从 tarball 安装（独立消费者）

```bash
cd /path/to/peri/npm-packages/peri-sandbox
npm pack
# 生成 peri-sandbox-0.1.0.tgz

mkdir -p /tmp/peri-consumer && cd /tmp/peri-consumer
npm init -y
npm install /absolute/path/peri-sandbox-0.1.0.tgz --loglevel=info
```

安装日志必须包含 postinstall 成功，而不只是 `added N packages`：

```text
npm info run peri-sandbox@0.1.0 postinstall node scripts/patch-sdk.mjs && node scripts/patch-srt-vault.mjs
npm info run peri-sandbox@0.1.0 postinstall { code: 0, signal: null }
```

npm 11 还可能同时打印：

```text
npm warn allow-scripts 1 package has install scripts not yet covered by allowScripts:
npm warn allow-scripts   peri-sandbox@0.1.0 (postinstall: ...)
```

这是**待审查警告，不是跳过执行**。是否真的落地要看依赖文件，而不是这条警告：

```bash
test -f node_modules/@anthropic-ai/sandbox-runtime/peri-vault-patch.json

cd node_modules/@anthropic-ai/sandbox-runtime
node -e 'const m = require("./peri-vault-patch.json"); for (const [file, hash] of Object.entries(m.files)) console.log(`${hash}  ${file}`)' \
  | shasum -a 256 -c -
```

最后一条命令逐字节校验 8 个被改写的 SRT 文件；全部输出 `OK` 才算补丁落地。SDK 补丁可以再用
`grep -Rq 'rawResultType === void 0' ../../@modelcontextprotocol/server` 抽查（仍在上面的
`node_modules/@anthropic-ai/sandbox-runtime` 目录内执行）。若安装时使用了
`npm ci --ignore-scripts`、企业脚本白名单或只读 `node_modules`，补丁不会执行。回到消费者项目根目录后手动补：

```bash
npm rebuild peri-sandbox --foreground-scripts
# 等价的手动方式
node node_modules/peri-sandbox/scripts/patch-sdk.mjs
node node_modules/peri-sandbox/scripts/patch-srt-vault.mjs
```

**postinstall 会原地改写依赖树**：`@modelcontextprotocol/client@2.4.0`、`@modelcontextprotocol/server@2.4.0` 与 `@anthropic-ai/sandbox-runtime@0.0.81` 的 JS 文件会被修改，SRT 目录下会生成带 8 个文件 SHA-256 与总 fingerprint 的 `peri-vault-patch.json`。脚本幂等，`npm rebuild` 不会重复改变字节；`npm rebuild` 期间 stdout 会出现一行 `{"event":"srt_vault_patch",...}`，这是补丁脚本的输出，不是运行时 MCP 日志。依赖树因此不再等于 registry 字节；需要镜像签名校验或不可变 `node_modules` 的环境必须把这两个脚本纳入安装流程。

### 仓库内开发

`dist/` 不随仓库分发，链接方按 `package.json` 读取 `dist/src/index.js`，因此链接前必须先构建：

```bash
bun install --frozen-lockfile
bun run build
```

需要 SDK 集成时，另行安装公开包 `@peri-code/sdk` 并注入 adapter。

## 快速开始

```ts
import { startSandbox } from "peri-sandbox";

const sandbox = await startSandbox({
  sessionKey: "chat-session-id", // 或显式 sandboxId: "sbx_<32 hex>"
});

sandbox.id;            // sbx_...
sandbox.runId;         // run_...；每次启动不同
sandbox.state;         // "ready"
sandbox.mcpUrl;        // http://127.0.0.1:<port>/mcp
sandbox.workspacePath; // <sandboxesRoot>/<sandboxId>/workspace
sandbox.sandboxRoot;   // <sandboxesRoot>/<sandboxId>
sandbox.token;         // 只用于构造 Authorization: Bearer
sandbox.tokenFile;     // 未传 tokenFile 时为 null
sandbox.runtime;       // { provider, unit, pid }
sandbox.status();      // 生命周期快照；endpointActive=false 时 mcpUrl 不可连

await sandbox.close();                     // 停止实例，保留 workspace
await sandbox.close({ deleteData: true }); // 停止并删除 <sandboxRoot>
```

`status()` 是生命周期快照，不是 workspace 状态。`close()` 后 `state` 为 `closed`、`endpointActive` 为 `false`；`mcpUrl`、`runtime.pid`、`workspacePath`、`sandboxRoot` 仍保留为历史记录，便于诊断，但不能用于重连（旧 URL 会 `ECONNREFUSED`）。判断端点是否可用只看 `endpointActive`（等价于 `state === "ready"`），不要只看 `mcpUrl` 是否非空。

`startSandbox` 在返回前完成 workspace lock、HTTP 绑定、SRT/Peri 启动与 MCP 握手，因此返回时状态已是 `ready`。`SandboxInstance` 用 `workspacePath` 与 `mcpUrl` 表达 workspace 和 MCP 端点；adapter 实例才把它们投影成 `workspace` 与 `mcpServer`。

默认不写 token 文件：token 只在内存中存在。用 `mcpUrl` 和 `token` 组装 MCP 客户端配置，路径固定为 `/mcp`：

```json
{
  "mcpServers": {
    "workspace": {
      "type": "http",
      "url": "http://127.0.0.1:PORT/mcp",
      "headers": {
        "Authorization": "Bearer ${PERI_SANDBOX_TOKEN}"
      }
    }
  }
}
```

完整示例见 [`examples/peri-mcp-client.json`](examples/peri-mcp-client.json)。这个 `mcpServers` 形状只有在客户端支持下一节的 modern 协商时才可用。不要传 `0.0.0.0`：`host` 只接受 `127.0.0.1` 或 `::1`。

### MCP 协议：2026-07-28 modern

本机工作区 MCP 端点只接受 modern `2026-07-28`，legacy `initialize` 会被拒绝。官方 `@modelcontextprotocol/client@2.4.0` 默认走 legacy，直接连接会失败：

```text
SdkHttpError: Error POSTing to endpoint:
{"jsonrpc":"2.0","error":{"code":-32022,
"message":"Unsupported protocol version: 2025-11-25",
"data":{"supported":["2026-07-28"],"requested":"2025-11-25"}},"id":0}
```

最小可运行客户端必须显式打开 auto 协商：

```ts
import { Client, StreamableHTTPClientTransport } from "@modelcontextprotocol/client";

const transport = new StreamableHTTPClientTransport(new URL(sandbox.mcpUrl), {
  requestInit: { headers: { Authorization: `Bearer ${sandbox.token}` } },
});
const client = new Client(
  { name: "my-host", version: "0.0.1" },
  { versionNegotiation: { mode: "auto" } }, // 关键：默认 legacy 会失败
);
await client.connect(transport);
```

不使用 SDK 时，每次请求至少带上 modern 头和 `_meta`。`Mcp-Method` 缺失已实测返回 400；`MCP-Protocol-Version`、`Mcp-Name` 与客户端 `_meta` 由 modern 协议要求，本轮没有逐项做省略对照：

```bash
curl -i -X POST "$MCP_URL" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' \
  -H 'accept: application/json, text/event-stream' \
  -H 'MCP-Protocol-Version: 2026-07-28' \
  -H 'Mcp-Method: tools/call' \
  -H 'Mcp-Name: Bash' \
  -d '{
    "jsonrpc":"2.0","id":1,"method":"tools/call",
    "params":{
      "name":"Bash",
      "arguments":{"command":"pwd"},
      "_meta":{
        "io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientInfo":{"name":"raw-host","version":"0.0.1"},
        "io.modelcontextprotocol/clientCapabilities":{}
      }
    }
  }'
```

不带 token 或 token 错误返回 `401` 和普通 JSON `{"error":"unauthorized"}`（不是 JSON-RPC error）。

运行时每转发一次 MCP 请求，都会向 **stderr** 写一行 `{"event":"mcp_request",...}`；**stdout 不写事件日志**，宿主可以安全地把自己的 JSON 输出到 stdout。该事件行没有关闭开关，需要静默时由宿主重定向 stderr。

## 本地 swarm 服务（dev:swarm）

`peri-sandbox` 自带一个默认 loopback 的 HTTP 服务，把「逻辑环境 → 沙箱」的映射、懒启动、
MCP 反向代理和空闲回收放在一个进程里，供 `peri-swarm` 网关使用。单实例 API 仍是
权威：本服务只加路由与生命周期编排。

```bash
cd npm-packages/peri-sandbox
bun install --frozen-lockfile
PERI_PATH=/path/to/peri bun run dev:swarm   # 默认 127.0.0.1:8081
bun run test:swarm                          # 构建后只跑 tests/swarm/*.test.js
```

需要固定 settings（推荐用于可重复运行）时显式传入由 `init` 生成的文件：

```bash
PERI_SANDBOX_SETTINGS=/absolute/settings.json \
PERI_SWARM_SANDBOXES_ROOT=/absolute/sandboxes \
PERI_SWARM_BUN_TOKEN=<outer token> \
bun run dev:swarm
```

有 settings 文件时，`periPath` 与 `periSha256` 以文件为准（`PERI_PATH` 只用于没有 settings 文件的默认配置）。settings 中 `periSha256` 必须与当前二进制一致，否则首个沙箱启动会以 `unsupported_environment` 拒绝。

| 变量 | 默认 | 说明 |
| --- | --- | --- |
| `PERI_SWARM_BUN_BIND` | `127.0.0.1:8081` | `host:port`；默认只接受 loopback |
| `PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK` | 未设置 | `1/true/yes/on` 时才允许非 loopback；其他值启动失败 |
| `PERI_SWARM_BUN_TOKEN` | 未设置 | 设置后 `/v1/*` 与 `/sandboxes/*` 要求 `Bearer`；非 loopback 绑定时必填 |
| `PERI_SANDBOX_PROVIDER` | `auto` | `auto`（darwin=进程组、linux=systemd）\| `systemd` \| `process-group` |
| `PERI_SWARM_SANDBOXES_ROOT` | `~/.peri-swarm/sandboxes` | 绝对路径，启动时创建/校验 0700 |
| `PERI_SWARM_IDLE_MS` | 1800000（30 分钟） | 空闲回收阈值；`0` 关闭 |
| `PERI_PATH` / `PERI_SANDBOX_SETTINGS` | 沿用既有语义 | 沙箱内 Peri 路径与 settings |

非 loopback 绑定必须同时满足两个条件：显式 opt-in 与非空 token。外层 Bearer 是唯一鉴权，
TLS 由前面的可信 ingress 终止；不要直接把服务暴露到不可信网络。

| 路由 | 行为 |
| --- | --- |
| `GET /healthz` | 存活检查，返回 `{"status":"ok"}`，不鉴权 |
| `POST /v1/sandboxes` | 按 `logicalEnvId` 启动或复用；并发请求只启动一次；`"lazy":true` 只预留 |
| `GET /v1/sandboxes/{logicalEnvId}` | 读取状态；空闲回收后为 `reserved`，显式停止运行实例后为 `stopped`、`mcpUrl: null` |
| `DELETE /v1/sandboxes/{logicalEnvId}` | 停止；默认保留目录和绑定，传 `deleteData=true` 才删除 |
| `POST /v1/sandboxes/{logicalEnvId}/files` | 把内联 base64 写入 `/workspace/...`；冷环境可直接写，不启动沙箱 |
| `GET /v1/sandboxes/{logicalEnvId}/files` | 按 `path`、`order`、`limit`、`page` 列举 `/workspace` 下的普通文件 |
| `POST`、`GET`、`DELETE /sandboxes/{logicalEnvId}/mcp` | 代理到内层 `/mcp`，替换为内层 Bearer 并保留流式响应 |

错误形状为 `{"error":{"code":"...","message":"..."}}`。

- 文件路由：`POST /v1/sandboxes/{logicalEnvId}/files` 请求体是
  `{"path":"/workspace/...","data":"<标准 base64>"}`，成功返回
  `{"file":{"path":"/workspace/...","sizeBytes":1234}}`；`GET` 返回
  `{data:[{path,sizeBytes}],hasMore,next}`。`/workspace` 是逻辑根，实际读写
  `<root>/<sandboxId>/workspace`；逐段拒绝符号链接，写入使用同目录临时文件 +
  `rename` 原子替换。桥的解码后上限是 8 MiB，单次 list 扫描预算 50,000 条目
  （超出 `413 file_too_large`）。冷环境不调用 `ensure`、不启动 SRT。
- `POST /v1/sandboxes` 带 `{"lazy":true}` 时只做预留（分配 `sandboxId` 与绑定，不启动
  SRT）；不带 `lazy` 时立即启动。`peri-swarm` 网关使用懒预留。
- 冷态 MCP 面不需要实例：`initialize`/`server/discover`/`tools/list`/`ping` 由快照
  回答，首个 `tools/call` 才启动实例。
- 回收要求 `ready`、达到空闲阈值、代理请求已结束且后台任务已结算。Bun 在本次运行内将环境恢复为
  `reserved`，保留原 MCP URL、`workspace`、`sandboxId` 与上次 `runId`。后续工具调用自动启动新的
  `runId`，共用环境的会话并发唤醒只启动一次。显式停止已运行环境后仍需管理 API 重新预留或启动。`DELETE ?deleteData=true` 才删除目录与绑定。
- 任务引用按运行保存。MCP `resultType:"task"` 建立引用，状态为 `completed`、`failed` 或
  `cancelled` 时释放；空取消回执不代表进程结束。客户端离开后，空闲检查按原 owner 查询
  `tasks/get`，每实例至多同时查询一次。若 Bash 调用被中断而没有收到任务 ID，检查使用 workspace
  的 `shell_task_list` 核对各 owner。无法确认结果时保留实例；一直无法核对可能阻止
  回收。最后一个任务结算后重新计时。
- 持久布局：`~/.peri-swarm/sandboxes/bindings.json` 只记录 `sandboxId`、
  `workspacePath`、`lastRunId` 与使用时间，**不保存 token**；每个沙箱的
  `workspace/` 与 `home/` 位于 `<root>/<sandboxId>/`，`close()` 后保留。Bun 重启后的
  首次 ensure 可以复用持久目录，不恢复旧的任务引用。

与网关的接线、Peri 会话库与 Swarm 状态库的边界见仓库内 `docs/design/60-swarm-host.md`。模板环境由网关在独立环境创建时调用私有 seed 桥，先预置文件，再按需启动实例；Bun 不访问模板对象存储。冷态 seed 与回执的契约见 `docs/design/67-sandbox-instance.md`（设计正文不在 tarball 内）。

## 容器模式（单镜像）

`dev:swarm` 可以原样打进独立容器：一个容器（单副本、有状态）承载多个 sandbox，每个逻辑环境在
`<PERI_SWARM_SANDBOXES_ROOT>/<sandboxId>/` 下拥有 `workspace/` 与 `home/`，服务重启后复用目录。
容器内没有 systemd user manager 与 cgroup 委派，必须显式选择进程组 provider：

```bash
PERI_SANDBOX_PROVIDER=process-group
PERI_SWARM_BUN_BIND=0.0.0.0:8081
PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK=1
PERI_SWARM_BUN_TOKEN=<outer token>
PERI_SWARM_SANDBOXES_ROOT=/var/lib/peri-sandbox/s
```

- 沙箱根目录越短越好：SRT 把代理 socket 放在 `<sandbox home>/tmp`，AF_UNIX 路径上限
  108 字节；`/var/lib/peri-sandbox/sandboxes` 实测到 111 字节，容器启动即以
  “Failed to create bridge sockets” 失败。

- 入口是 Bun（`Bun.serve`），镜像需要 `bwrap`、`socat`、`bash` 与 Peri 二进制；进程组 provider
  的 `doctor` 会检查这四项。bwrap 需要非 root 用户与可用的 user namespace。建议同时安装
  `ripgrep`：SRT 在 Linux 上用它扫描子目录中的 deny path，缺失时只告警并缩小 deny 覆盖。
- 每个 sandbox 的 `TMPDIR` 为 `<sandbox home>/tmp`，`CLAUDE_CODE_TMPDIR` 为
  `<sandbox home>/tmp/claude`；停止实例时 workspace/home 按既有语义保留。
- 持久卷应覆盖 `PERI_SWARM_SANDBOXES_ROOT` 与 `HOME`；容器重建不丢 workspace。
- MCP 端点仍走服务自身的 `/sandboxes/{logicalEnvId}/mcp` 反向代理；外层 Bearer 由网关持有，
  代理会剥离它并注入该 sandbox 的内层 token。
- 只支持单副本：bindings、进程组与内存中的内层 token 都是进程内状态，多副本会分裂同一逻辑环境。

已知限制：

| 限制 | 说明 |
| --- | --- |
| 无 cgroup 限制 | `profile.memoryMax`、`tasksMax`、`cpuQuota` 在进程组 provider 下不生效；需要硬限制时用 systemd provider 或宿主机外部配额 |
| 共享 `/tmp` 可见性 | Linux policy 仍允许读 `/tmp`、写 `/tmp/claude`；同一容器内的 sandbox 共享该路径的可见性，敏感数据不要放共享 `/tmp` |
| 单服务实例 | 有状态、不可水平扩容；空闲回收只在当前 Bun 进程内保留冷态路由 |

## 与 SDK 集成

`@peri-code/sdk/sandbox` 的 `SandboxManager` 必填 `adapter`，SDK 不提供默认实现，也不动态 import 任何具体 sandbox。manager 只做按 `sandboxId` 的注册表，不感知 session；调用方拿到 `SandboxHandle` 后自行决定绑定到哪个会话。

```ts
import { SandboxManager } from "@peri-code/sdk/sandbox";
import { createPeriSandboxAdapter } from "peri-sandbox";

const manager = new SandboxManager({
  // adapter 必填；省略 settingsPath 时使用默认 settings，
  // 默认文件不存在则回退内存默认值。
  adapter: createPeriSandboxAdapter(),
  // manager 默认值；单次 start 的 adapterOptions 整体替换它，不做字段合并。
  adapterOptions: { profileName: "workspace-default" },
  serverName: "workspace",
});

const handle = await manager.start({
  sandboxId: "sbx_0123456789abcdef0123456789abcdef",
  adapterOptions: {
    profileName: "workspace-default",
    minFreeBytes: 512 * 1024 * 1024,
  },
  startupTimeoutMs: 60_000,
  stopTimeoutMs: 10_000,
});

const mcp = await handle.mcpServer(); // { name, config }；token 只在 config.headers
const workspace = handle.workspace!;  // { id, hostPath, runtimePath }

await manager.closeAll({ deleteData: false });
```

需要固定 settings 路径或 workspace 根时，显式传给 adapter。该文件必须已存在，否则启动报 `invalid_options`。JS 不展开 `~`，用 `homedir()` + `join()` 拼接：

```ts
import { homedir } from "node:os";
import { join } from "node:path";

const adapter = createPeriSandboxAdapter({
  settingsPath: join(homedir(), ".peri-sandbox", "settings.json"),
  sandboxesRoot: join(homedir(), ".peri-sandbox", "sandboxes"),
});
```

### adapter 映射

| adapter 面 | 行为 |
| --- | --- |
| `start({ sandboxId, signal, options })` | 调用 `startSandbox({ sandboxId, signal, ...options })`；`signal` 只作用于本次启动 |
| `options` | 接受 `profileName`、`profile`、`port`、`bashCalls`、`minFreeBytes`、`startupTimeoutMs`、`stopTimeoutMs` |
| 返回 `workspace` | `{ id: sandboxId, hostPath: workspacePath, runtimePath: workspacePath }`；本地 sandbox 两者相同 |
| 返回 `mcpServer` | `{ type: "http", url: mcpUrl, headers: { Authorization: "Bearer <token>" } }` |
| 返回实例的 `close()` | 停止实例，保留 workspace；不删除持久化数据 |
| `deleteData(sandboxId)` | 调用 `deleteSandboxData`；需要显式删除数据时由调用方触发 |

adapter 不持久化 token，也不把它放进 `workspace` 或错误消息。`workspace.id` 与 `sandboxId` 相同；`runtimePath` 是 Agent/session 看到的根，本地 sandbox 与 `hostPath` 相同。

## 核心概念

### 单实例

每次 `startSandbox` 在调用者进程内创建一个实例。没有跨进程发现机制：宿主必须保留返回的实例、`sandboxId` 或稳定的 `sessionKey`，否则无法回到同一 workspace。同一 `sandboxId` 同时只能有一个实例，第二个启动返回 `conflict`；不同 `sandboxId` 可以在同一进程内并存。owner 进程已死的陈旧 lock 会在下次启动时清理。

### sandboxId 与 WorkspaceRef

1. `sandboxId` 必须是 `sbx_[a-f0-9]{32}`；传 `sessionKey` 时按 `sha256("peri-sandbox-session:" + key)` 确定性派生。
2. 两者都不传时随机生成一次。重启后要回到同一 workspace，必须自行保存 `sandboxId` 或重传相同的 `sessionKey`。
3. 默认目录为 `<sandboxesRoot>/<sandboxId>/{workspace,home}`，权限 0700，`close()` 后保留。传 `workspacePath` 时 workspace 使用该显式目录（不拼 root、不 hash URI），`home` 仍位于 `<sandboxRoot>`；显式目录必须是宿主的授权结果并满足上述权限/边界。
4. `sandboxId`/`sessionKey` 只是调用方的运行句柄，用于状态目录、进程与锁；不是 workspace 业务身份，也不用于 workspace 查找、授权或恢复。适配器不得从 workspace URI 派生它们；不需要复用托管状态时应省略二者，让本包生成一次性随机句柄。
4. `policy.json`、`token`、`.lock`、`diagnostics/` 位于 `<sandboxRoot>`，不在 SRT 的 `allowRead` 中。

Workspace 是路径引用，不拥有 sandbox 或 session：

| 字段 | 含义 |
| --- | --- |
| `id` | 与 `sandboxId` 相同 |
| `hostPath` | 宿主文件系统路径；本地 sandbox 等于 `workspacePath` |
| `runtimePath` | Agent/session 看到的根；本地 sandbox 与 `hostPath` 相同 |

`startSandbox` 直接返回 `workspacePath`；SDK 的 `handle.workspace` 返回上述 `{ id, hostPath, runtimePath }`。远程 sandbox 可以省略 `hostPath`，但本包始终提供本地路径。

### MCP server 与 token

1. 端点固定为 `http://<host>:<port>/mcp`；默认 `host` 为 `127.0.0.1`，`port` 为 `0`（随机空闲端口）。只接受 modern `2026-07-28`，见上文“MCP 协议”。
2. 显式端口被占用返回 `conflict`，不会静默换端口；因此每次启动的 URL 可能变化。
3. 默认每次启动随机生成 token（32 字节 hex），只在内存；传 `tokenFile` 时才写入 `<sandboxRoot>` 内的文件（0600，已存在则复用并校验权限）。
4. 运行时 API 中，token 只通过 `instance.token` 与 adapter 的 `mcpServer.headers.Authorization` 暴露；传 `tokenFile` 时同时写入该文件。`status()` 与错误消息都不包含 token。
5. 不要把 token 写入日志、提交到 Git 或交给不可信租户。

### Settings

settings 是可选文件，决定 `sandboxesRoot`、`periPath`、profile allowlist 等默认值。不传 `settingsPath` 且默认文件不存在时，使用内存默认配置直接启动，不需要先做任何初始化。完整规则见下文 `Settings（可选）`。

### 生命周期

```text
ready -> stopping -> closed
  \-> failed
```

1. `startSandbox` 返回时已完成 workspace lock、HTTP 绑定、SRT/Peri 启动与 MCP 握手。
2. `close()` 幂等；只有 provider 确认 unit/进程组停止后才释放 lock。
3. 停止未确认时状态为 `failed` 并抛 `stop_incomplete`，数据保留，可重试。
4. backend 非预期退出后实例转 `failed`，HTTP 返回 503；不会自动重启。
5. `close({ deleteData: true })` 在停止成功后删除 `<sandboxRoot>`；删除失败抛 `delete_incomplete`（校验类错误保留原 code），已停止的实例状态仍为 `closed`。
6. 不恢复旧执行：实例停止或宿主崩溃后，在途 MCP 请求、Task 映射和 Bash 预算全部丢失；workspace 文件保留。
7. `status()` 只描述生命周期，不读取 workspace。`close()` 后 `state === "closed"` 且 `endpointActive === false`；`mcpUrl`/`runtime.pid`/路径字段是历史值，不能用于重连。

`SandboxState` 联合还包含 `starting` 与 `stopped`；当前启动路径不会把未就绪的实例交给调用方。
以上是 `startSandbox()` 管理的单次实例契约，不是 `dev:swarm` 的逻辑预留：后者空闲
回收后保留原 MCP URL 与工作区，下一次调用开启新 run。显式停止、删除或 Bun 宿主
重启不属于同一次运行的保活。`dev:swarm` 的恢复边界见仓库内 `docs/design/60-swarm-host.md`（不在 tarball 内）。

## API

### 导出

| 导出 | 签名 | 返回 |
| --- | --- | --- |
| `startSandbox` | `(options?: StartSandboxOptions) => Promise<SandboxInstance>` | 已就绪的实例 |
| `deleteSandboxData` | `(options: { sandboxId: string; sandboxesRoot?: string; settingsPath?: string }) => Promise<void>` | `void` |
| `defaultSettingsPath` | `() => string` | `PERI_SANDBOX_SETTINGS` 或 `~/.peri-sandbox/settings.json` |
| `initSettings` | `(file?: string) => Promise<string>` | 已创建的 settings 路径 |
| `loadSettings` | `(file?: string) => SandboxSettings` | 解析并校验后的 settings |
| `defaultProfile` | `(periPath: string) => SandboxProfile` | 默认 profile（域名与运行时读路径） |
| `resolveSandboxSettings` | `(options?: { settingsPath?: string; profileName?: string }) => ResolvedSandboxSettings` | 合并后的 settings 与选中 profile |
| `createPeriSandboxAdapter` | `(options?: PeriSandboxAdapterOptions) => SandboxAdapter<PeriSandboxStartOptions>` | 结构化 adapter |
| `SandboxError` | `new SandboxError(code, message, options?)` | 带稳定 `code` 的错误 |

类型导出：`SandboxErrorCode`、`SandboxInstance`、`SandboxProfile`、`SandboxRuntimeInfo`、`SandboxSettings`、`SandboxState`、`SandboxStatus`、`StartSandboxOptions`、`PeriSandboxAdapterOptions`、`PeriSandboxStartOptions`。

### `startSandbox`

```ts
function startSandbox(options?: StartSandboxOptions): Promise<SandboxInstance>;
```

| 选项 | 默认 | 说明 |
| --- | --- | --- |
| `sandboxId` | 随机 `sbx_<32 hex>` | 必须匹配 `sbx_[a-f0-9]{32}` |
| `sessionKey` | — | 与 `sandboxId` 同时存在时以 `sandboxId` 为准；非空且不超过 1024 字节 |
| `workspacePath` | `<sandboxRoot>/workspace` | 显式 workspace；必须存在、0700、真实目录，且与 `sandboxesRoot` 不重叠。`close({deleteData:true})` 只删除托管目录，不删除显式 workspace |
| `sandboxesRoot` | settings 值 | 规范化绝对路径；覆盖 settings |
| `settingsPath` | `defaultSettingsPath()` | 显式传入时文件必须存在 |
| `profileName` | `settings.defaultProfile` 或首个 profile | 未知名称报 `invalid_options` |
| `profile` | — | 内联 profile，优先于 `profileName` |
| `token` | 随机生成 | 16–512 个无空白可打印字符；与 `tokenFile` 互斥 |
| `tokenFile` | — | 必须位于 `<sandboxRoot>` 内；新文件 0600 |
| `host` | `127.0.0.1` | 只接受 `127.0.0.1` 或 `::1` |
| `port` | `0` | 显式占用返回 `conflict` |
| `periPath` | settings 值 | 启动前校验存在且是普通文件；先做 `realpath`，见下 |
| `periSha256` | settings 值 | 必须与 `periPath` 的实际 SHA-256 一致；换自定义二进制时必须显式提供同名新 hash |
| `allowPeriBinaryDirectory` | `false` | 仅显式 `true` 时把 `dirname(periPath)` 并入本次 profile 的 `runtimeReadPaths`（去重、规范化）；公共 policy 默认不放行该目录 |
| `bashCalls` | `10000` | 单实例 Bash 调用预算 |
| `startupTimeoutMs` | `45000` | settings 可提供默认值，per-start 覆盖 |
| `stopTimeoutMs` | `15000` | settings 可提供默认值，per-start 覆盖 |
| `minFreeBytes` | 1 GiB | 启动前检查 `sandboxesRoot` 剩余空间 |
| `signal` | — | 取消启动；触发 `start_cancelled` 并清理半成品 |

#### 自定义 Peri 路径与 hash

`periPath` 必须是规范化绝对路径。macOS 上 SRT 对符号链接路径的匹配与规范路径不同：把
`/tmp/...` 形式的 shim 传给 `periPath` 会得到 `Operation not permitted`，即使 policy 同时列出了
`/tmp/...` 与 `/private/tmp/...`。先 `realpath` 再传入：

```bash
PERI_REAL="$(realpath "${PERI_PATH:-$HOME/.peri/peri}")"
shasum -a 256 "$PERI_REAL"
# 同时确认能力（退出码可能是 1，以选项行为准）
"$PERI_REAL" mcp-start --help 2>&1 | grep -E '^[[:space:]]+--confine-to-workspace([[:space:]]|$)'
```

默认内存配置中的 `periSha256` 是按默认 `periPath` 计算并绑定的；换 wrapper、另一版本或另一
布局时必须显式给出新二进制的 hash：

```ts
const sandbox = await startSandbox({
  periPath: process.env.PERI_REAL!,
  periSha256: process.env.PERI_SHA256, // 上面 shasum 的输出
});
```

只换 `periPath` 不换 `periSha256` 会在启动早期以 `unsupported_environment`
（`Peri executable hash mismatch`）拒绝。注意 shim 的 hash 只覆盖 shim 本身，不能证明它
`exec` 的真实二进制；需要完整性保证时直接使用真实 Peri 路径。

可能抛出的错误：`unsupported_environment`、`invalid_options`、`token_unreadable`、`conflict`、`start_failed`、`start_cancelled`、`stop_incomplete`。

### `deleteSandboxData`

```ts
function deleteSandboxData(options: {
  sandboxId: string;
  sandboxesRoot?: string;
  settingsPath?: string;
}): Promise<void>;
```

删除 `<sandboxesRoot>/<sandboxId>`；目录不存在是 no-op。不会跟随 symlink，也不会越出 `sandboxesRoot`。本函数不检查实例是否仍在运行，应在实例停止后调用。失败抛 `delete_incomplete`；路径或权限校验类错误保留 `conflict` 等原 code。

### `initSettings` / `loadSettings` / `defaultSettingsPath`

```ts
function defaultSettingsPath(): string;
function initSettings(file?: string): Promise<string>;
function loadSettings(file?: string): SandboxSettings;
```

1. `defaultSettingsPath()` 读取 `PERI_SANDBOX_SETTINGS`，否则返回 `~/.peri-sandbox/settings.json`（结果已 resolve）。
2. `initSettings()` 创建 `<settings 目录>/settings.json`（0600）与同目录的 `sandboxes/`（0700），写入 Peri 路径与 SHA-256。已存在时抛 `conflict`；平台或 Peri 不可用抛 `unsupported_environment`。
3. `loadSettings()` 不传参数且默认文件不存在时返回内存默认值；显式路径不存在、文件无法解析、`defaultProfile` 未知，或加载到的 `sandboxesRoot` 已存在但不是私有真实目录时抛 `invalid_options`。

### `createPeriSandboxAdapter`

```ts
function createPeriSandboxAdapter(options?: {
  settingsPath?: string;
  sandboxesRoot?: string;
}): SandboxAdapter<PeriSandboxStartOptions>;
```

| 选项 | 说明 |
| --- | --- |
| `settingsPath` | 使用的 settings 文件；可与 `sandboxesRoot` 同时提供 |
| `sandboxesRoot` | 部署级根目录，覆盖 settings 中的值 |

返回对象满足 `SandboxAdapter`：`start()` 启动一个实例；`deleteData()` 按 id 删除数据。adapter 构造不校验文件；错误在首次 `start()` / `deleteData()` 时以 `SandboxError` 抛出。`SandboxAdapter` 是 `@peri-code/sdk/sandbox` 的契约类型，本包不导出它；本包只导出 `PeriSandboxAdapterOptions` 与 `PeriSandboxStartOptions`。

### `SandboxInstance`

| 成员 | 类型 | 说明 |
| --- | --- | --- |
| `id` | `string` | `sandboxId` |
| `runId` | `string` | 每次启动生成的新 `run_...` |
| `state` | `SandboxState` | 当前生命周期状态 |
| `mcpUrl` | `string` | `http://<host>:<port>/mcp` |
| `token` | `string` | 敏感值；只用于构造 Authorization |
| `tokenFile` | `string \| null` | 未使用 token 文件时为 `null` |
| `workspacePath` | `string` | `<sandboxesRoot>/<sandboxId>/workspace` |
| `sandboxRoot` | `string` | `<sandboxesRoot>/<sandboxId>` |
| `runtime` | `SandboxRuntimeInfo` | `{ provider, unit, pid }`；macOS 的 `unit` 为 `null` |
| `status()` | `() => SandboxStatus` | 生命周期快照；含 `lastError`、`endpointActive`，不含 token |
| `close(options?)` | `(options?: { deleteData?: boolean }) => Promise<void>` | 幂等停止；可保留或删除数据 |

`SandboxStatus` 额外提供 `lastError: { code, message } | null` 与 `endpointActive: boolean`。
`endpointActive` 只在 `state === "ready"` 时为 `true`；`close()` 后 `mcpUrl`、`runtime.pid` 与路径字段
保留为历史记录（便于诊断），但不能再用于连接。`close()` 可能抛 `stop_incomplete`；
`deleteData: true` 时还可能抛 `delete_incomplete` 或校验类 `conflict`。

### 错误码

| code | 触发场景 |
| --- | --- |
| `unsupported_environment` | 平台、Peri、SRT、systemd/cgroup 不可用，Peri 的 `mcp-start --help` 不列出 `--confine-to-workspace`，或 runtime 路径与受管目录重叠 |
| `invalid_options` | id/sessionKey/端口/超时/token 非法，显式 settings 缺失或不可解析，或加载到的 settings 中 `sandboxesRoot` 不是私有真实目录 |
| `token_unreadable` | `tokenFile` 不是普通文件、权限不是 0600、无法读取或内容非法 |
| `conflict` | 同 id 已有实例、残留 unit、显式端口被占用、`sandboxesRoot` 不是私有真实目录、`init` 目标已存在、删除路径不安全 |
| `start_failed` | backend 未在启动预算内就绪、剩余空间不足、缺少必要工具 |
| `start_cancelled` | `signal` 在启动完成前触发 |
| `stop_incomplete` | 停止未被 provider 确认，实例转 `failed` |
| `backend_exited` | backend 非预期退出；也作为 HTTP 请求被中断的内部原因 |
| `delete_incomplete` | 删除持久化数据失败 |
| `limit_exceeded` | stdio 缓冲、并发、Task 映射或 Bash 预算超限 |

`SandboxErrorCode` 联合还包含 `closed`；当前单实例 API 不主动抛出该 code。

## Settings（可选）

不传 `settingsPath` 时启动路径不依赖任何初始化，具体分三种情况：

1. 默认路径 `~/.peri-sandbox/settings.json`（可用 `PERI_SANDBOX_SETTINGS` 覆盖）不存在：回退到内存默认配置，不写磁盘，可直接启动。默认 `sandboxesRoot` 为 `~/.peri-sandbox/sandboxes`，`periPath` 取 `PERI_PATH` 或 `~/.peri/peri`，默认 profile 为 `workspace-default`。
2. 显式传入 `settingsPath` 但文件不存在：抛 `invalid_options`，不会用内存默认值掩盖路径错误。
3. 默认路径存在：加载该文件。文件无法解析，或其中的 `sandboxesRoot` 已存在但不是私有的真实目录（非 symlink、权限 0700）时，抛 `invalid_options`。

以上路径都要求 Peri 可被发现：缺失、不是普通文件，或与 settings 记录的 SHA-256 不一致时报 `unsupported_environment`。

`initSettings()` 只做环境固定：写入 `settings.json`（0600）、创建 `sandboxes/`（0700）、把 `periPath` 与 SHA-256 固化进文件、校验目录私有性。它不生成 token、端口或后台服务，也不覆盖已有文件（已存在时报 `conflict`）。手写 settings 时最容易漏掉 `periSha256`；校验失败会以字段路径报错（例如 `invalid_options` + `periSha256: ...`），不会要求你从 `init` 输出反推字段。推荐直接生成：

```bash
cd npm-packages/peri-sandbox
PERI_PATH=/absolute/path/to/peri \
  bun run src/cli.ts init --settings /absolute/path/to/settings.json
```

`init` 要求 settings 文件所在目录在写入前不存在或已是 0700；它不会收紧已存在目录的权限。父目录是 0755 时，`init` 会在创建空的 `sandboxes/` 后以 `unsupported_environment`（`Managed settings directory must be private`）失败，且不回滚。先 `mkdir -m 700 -p /absolute/path` 再执行。

```ts
import { homedir } from "node:os";
import { join } from "node:path";
import { initSettings } from "peri-sandbox";

const settingsPath = await initSettings(
  join(homedir(), ".peri-sandbox", "settings.json"),
);
```

settings 的最小合法形状（四个顶层字段必填；`profiles` 中这个 profile 的四个资源字段也必填）：

```json
{
  "sandboxesRoot": "/Users/you/.peri-sandbox/sandboxes",
  "periPath": "/Users/you/.peri/peri",
  "periSha256": "<64 位小写 hex>",
  "profiles": {
    "workspace-default": {
      "allowedDomains": ["api.anthropic.com"],
      "runtimeReadPaths": ["/usr", "/bin"],
      "memoryMax": "1G",
      "tasksMax": 128,
      "cpuQuota": "100%"
    }
  }
}
```

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `sandboxesRoot` | 是 | 受管根目录；规范化绝对路径；已存在时必须是 0700 真实目录 |
| `periPath` | 是 | Peri 可执行文件；规范化绝对路径 |
| `periSha256` | 是 | 启动前比对的 64 位小写 SHA-256；缺失或不匹配都会拒绝 |
| `defaultProfile` | 否 | 默认 profile 名；省略时取 `profiles` 的第一个 |
| `unitPrefix` | 否 | Linux transient unit 前缀，默认 `peri-sbx-` |
| `profiles` | 是 | 至少一个 profile；SDK/API 可用 `profileName` 或内联 `profile` 覆盖 |
| `startupTimeoutMs` / `stopTimeoutMs` | 否 | 可选默认预算；per-start 参数优先 |

profile 内必填 `runtimeReadPaths`、`memoryMax`、`tasksMax`、`cpuQuota`；`allowedDomains` 可省略（默认空列表）。`allowedDomains` 只填域名，不支持 URL 或 `*`。`runtimeReadPaths` 必须存在且不能覆盖 `sandboxesRoot`。`memoryMax`、`tasksMax`、`cpuQuota` 只在 Linux 生效。SRT policy 在每次启动时重新生成，因此修改 profile 后需重启实例；同一 workspace 会在新 policy 下启动。

`PERI_PATH`/settings 的 `periPath` 父目录**不会**由公共 policy 自动加入 `allowRead`：默认只放行 profile 的 `runtimeReadPaths`、SRT 包目录与可执行文件本身。若 `sandbox-exec` 需要搜索 `<dir>/peri` 的父目录（macOS 上执行任意布局的二进制都会遇到），调用方必须显式请求：`startSandbox({ allowPeriBinaryDirectory: true })` 会把 `dirname(periPath)` 合并进本次 profile 的 `runtimeReadPaths`（去重、保持规范化），也可以直接把该目录写进 profile 的 `runtimeReadPaths`。默认开发布局 `<repo>/target/debug/peri` 因此需要显式开启该选项或配置 profile 后才能启动；Swarm 链路是显式开启的调用方。

`settings.json` 中的路径必须是规范化绝对路径（示例中的 `/Users/you/...` 是占位符）：加载时不展开 `~`，写 `"~/.peri-sandbox/sandboxes"` 会因不是绝对路径而报 `invalid_options`。

## 安全、隔离与平台支持

### 隔离边界

1. 文件系统：SRT policy 设置 `denyRead: ["/"]`，`allowRead` 仅包含 profile 的 `runtimeReadPaths`、SRT 包目录、Peri 可执行文件本身、workspace/home/tmp；workspace 与 home 可写。
2. 公共 policy 不自动放行 Peri 的父目录。需要 `sandbox-exec` 搜索 `<dir>/peri` 的调用方通过 `StartSandboxOptions.allowPeriBinaryDirectory` 或 profile 的 `runtimeReadPaths` 显式请求；目录级放行会让其中其他文件对沙箱可读，因此只应把二进制放在专用目录：本地开发用 `<repo>/target/debug/peri`，生产部署用专用 bin 目录。开启该选项时，默认布局 `~/.peri/peri` 会使 `~/.peri` 对沙箱可读；若该目录保存 `settings.json` 等配置，请把二进制移到专用目录。
3. `<sandboxRoot>` 下的 `policy.json`、`token`、`.lock`、`diagnostics/` 不在 `allowRead` 中；宿主进程本身仍能读取。
4. 网络：按域名严格 allowlist，`strictAllowlist: true`，不允许 URL 或通配符，Unix socket 默认拒绝。
5. Linux 的 systemd provider 用 cgroup 提供 CPU/内存/进程数硬限制；进程组 provider（容器模式）没有等价硬限制；macOS 同样没有，且 double-fork/setsid 后代可能逃逸进程组。
6. token 默认只在内存；不要写入日志、提交到 Git 或交给不可信租户。
7. 本包提供本机开发隔离，不承诺生产级多租户安全边界；需要强隔离时使用独立 VM 或容器。

### 平台差异

| 平台 | 机制 | 已知限制 |
| --- | --- | --- |
| macOS | SRT + `sandbox-exec` + detached 进程组 | 没有 cgroup 等价的 CPU/内存/进程数硬限制；后代可能逃逸进程组 |
| Linux（默认） | `systemd-run --user` transient unit（`KillMode=control-group`、`PrivateTmp=yes`、`CollectMode=inactive-or-failed`），按 profile 设置 cgroup 限制 | 宿主被 SIGKILL 后 unit 依赖 stdio EOF 退出；若 unit 仍存活，下次启动返回 `conflict`，需人工 `systemctl --user stop` |
| Linux（`process-group`） | SRT CLI + detached 进程组，`HOME`/`TMPDIR` 位于 sandbox 目录内 | 无 cgroup 硬限制；宿主被 SIGKILL 后可能残留进程组，下次启动按 `.lock` 的 pid 校验处理 |

`doctor` 只报告残留 `peri-sbx-*` unit 与陈旧 `.lock`，不自动清理。进程组模式的 `doctor` 检查
Linux 非 root、SRT 版本/seccomp helper、`bwrap`/`socat`/`bash` 可执行、Peri hash 与
`mcp-start --confine-to-workspace` 能力；`supported:false` 时命令退出 1。Windows 不支持。

## CLI（附录）

CLI 是同一套 API 的薄封装；正常集成优先使用编程式 API。

| 命令 | 作用 |
| --- | --- |
| `peri-sandbox --help` / `-h` / `help` | 输出 usage 到 stdout，退出 0；不会抛栈 |
| `peri-sandbox init [--settings /absolute/settings.json]` | 写入 settings（0600）与 `sandboxes/`（0700），固化 Peri 路径与 SHA-256 |
| `peri-sandbox doctor [--settings /absolute/settings.json]` | 检查平台、Peri hash、`mcp-start --confine-to-workspace` 能力、SRT/seccomp、cgroup 或 `sandbox-exec`（进程组模式检查 `bwrap`/`socat`/`bash`）；只报告，不清理 |
| `peri-sandbox run [--settings ...] [--sandbox-id sbx_... \| --session-key key] [--port n] [--profile name]` | 启动一个实例，写 `<sandboxRoot>/token`（0600），打印 `{ id, mcpUrl, workspacePath, tokenFile }`，前台等待 SIGTERM/SIGINT |

`doctor` 总是输出原字段（`supported`、`platform`、`settings`、`periPath`、`residualUnits`、
`staleLocks`），并新增 `checks.environment` 与 `checks.periWorkspaceConfinement`。
`supported` 只有在环境检查和 Peri 能力探测都通过时才为 `true`；否则命令退出 1，但仍打印
JSON 而不是栈。例如 Peri 5.5.0：

```json
{
  "supported": false,
  "platform": "darwin",
  "settings": "/Users/you/.peri-sandbox/settings.json",
  "periPath": "/Users/you/.peri/peri",
  "residualUnits": [],
  "staleLocks": [],
  "checks": {
    "environment": { "ok": true },
    "periWorkspaceConfinement": {
      "supported": false,
      "probe": "/Users/you/.peri/peri mcp-start --help",
      "reason": "Peri does not support workspace confinement: ... did not list --confine-to-workspace. ..."
    }
  }
}
```

`run` 是唯一默认把 token 写入文件的入口；编程式 API 只有显式传 `tokenFile` 才落盘。

## 超出本包范围（由 Peri 发布版决定）

以下行为由后端 Peri 的 MCP 实现决定，`peri-sandbox` 只做透明转发或按实际能力选择协议；本轮**不**在包内改写：

1. **MCP 协议版本集合与 legacy 拒绝**：只支持 `2026-07-28`、`initialize` 返回 `-32022` 等，都是 Peri MCP server 的行为。包的上层端点固定同一版本并把请求/能力/错误原样转发。
2. **工具 schema 文案**：例如 `Read` 的 `file_path` 描述为 “Absolute file path.”，来自 Peri 的工具定义；包不重写工具 schema。
3. **`Bash` 非零退出的 `isError`**：随 Peri 构建而定；Peri 5.5.0 为 `false`，本仓库构建 `0.2.0` 为 `true`（`status:"failed"`）。退出码始终在文本（`[Exit code: n]`）与 `_meta` 的 `exit_code` 中；包保持透明桥语义，调用方应以 `exit_code` 判断而非 `isError`。

需要改变这些语义时，升级 Peri 或在 Peri 侧调整；不要通过修改本包的代理层来伪造。

## 开发与验证

```bash
bun install
bun run format:check && bun run check && bun run build && bun run test
bash scripts/macos-acceptance.sh   # Apple Silicon + OrbStack，Linux VM 验收
```

`bun run test:mac -- /absolute/settings.json` 与 `bun run test:mac:programmatic` 需要真实的 Peri/SRT。每次构建的兼容性记录随 npm 包提供，安装后可离线读取 `dist/sandbox-compatibility.md`。

## 参考

- [兼容性与分平台验收记录](https://github.com/KonghaYao/peri/blob/main/docs/verification/sandbox-compatibility.md) · [MCP 客户端示例](examples/peri-mcp-client.json)
- [单实例设计](https://github.com/KonghaYao/peri/blob/main/docs/design/67-sandbox-instance.md) · [SDK 接入手册](https://github.com/KonghaYao/peri/blob/main/npm-packages/@peri-sdk/README.md) · [Swarm 宿主](https://github.com/KonghaYao/peri/blob/main/docs/design/60-swarm-host.md)
