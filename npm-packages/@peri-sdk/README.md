# @peri-code/sdk

SDK 仅使用 ACP v2。宿主在 `initialize` 中选择协议版本 2，并在 `capabilities._meta` 回显 `"peri.extensions": true`，SDK 才会创建或恢复会话。

- 会话恢复使用 `session/resume` 和 `replayFrom: { type: "start" }`，更早的历史页通过 `_peri/history/read` 读取。
- 输入队列和 Peri 事件使用上述扩展。`peri/agent_event` 在 `params.event` 中直接传递事件对象，包含 `type` 和可选的 `value`。回退、压缩及其他快照事件的 `value.messages` 是消息数组，只有 `rewind_completed` 会重建当前历史窗口。
- 带 `peri.runKind`（`queued` 或 `execution`）、`peri.requestId` 和 `peri.generation` 的 `running` 通知标识一次执行，普通 `running` 不会创建新回合。
- 取消通过 `session/cancel` 发送。排队输入携带请求 ID 和代次，其他执行按会话取消。回合结束由带有 `stopReason` 的 `state_update` 空闲通知确认，已登记执行还要匹配请求 ID。

SDK 主入口不启动或停止 Peri CLI、Workspace 进程，也不提供本地 SQLite 后端。可选的 `@peri-code/sdk/sandbox` server-side 子入口按宿主显式注入的 adapter 管理 sandbox 生命周期。宿主负责提供 transport、持久化 Store，并在路由层保证同一 Session 只落在一个实例上。

下面的接入代码展示宿主侧的真实装配顺序，而不是抽象伪代码。

## 适合什么场景

| 适合 | 不适合 |
| --- | --- |
| 在 Bun/Node/浏览器宿主里嵌入 Peri | 用 SDK 启动/停止 Peri CLI |
| 多个 Chat 句柄、历史加载、取消、交互回答 | 多实例调度、租约或 fencing |
| 服务端事实流 + 浏览器只读视图 | 由 SDK 管理 Workspace 文件系统 |

## 安装

`@peri-code/sdk` 是宿主侧 ACP / Chat SDK；它不实现 Swarm 的 OpenAI HTTP 客户端。
调用 [Peri Swarm](https://github.com/KonghaYao/peri/blob/main/peri-swarm/README.md#node-sdk-同会话追问与续读) 时使用 npm
`openai`。两者与 Agent CLI 独立版本化。Emscripten/WASM 构建链移除后，`sdk-v*`
发布工作流已删除，`@peri-code/sdk` 不再产生新的 npm 版本；仓库内用 `bun run build`
构建本地产物，`package.json` 的版本占位不是已发布版本。

使用本分支的沙箱适配器时，请从同一检出构建 SDK。以下命令在仓库根运行，最后一行输出供宿主安装的本地包路径。

```bash
cd npm-packages/@peri-sdk
bun install --frozen-lockfile
bun run build
pack_dir=$(mktemp -d)
npm pack --pack-destination "$pack_dir"
ls "$pack_dir"/*.tgz
```

在宿主项目执行 `bun add /实际路径/包名.tgz` 或 `npm install /实际路径/包名.tgz`。下面的 Store 示例另需安装 `unstorage`，宿主也可自行选择实现。

## 快速开始

按接入顺序展开：Store → Manager → Chat。`store.storage` 与 `machineId` 最容易混淆。

```ts
import { createStorage } from "unstorage";
import {
  BareHarnessConfig, ChatManager, ChatUserAction, ChatViewRegistry, PostgresStorage,
  type PeriConfig, type KvStorage,
} from "@peri-code/sdk";

// 1. 默认走 PostgreSQL 线协议；需要 SQL-over-HTTP 时提供可信的 Neon/代理端点。
// 托管 Neon 的端点可自动推导；自托管代理请设置 PERI_STORAGE_HTTP_ENDPOINT。
const storeConnection = {
  url: process.env.PERI_STORAGE_URL!,
  httpEndpoint: process.env.PERI_STORAGE_HTTP_ENDPOINT,
};

// 2. SDK 会话目录（只读）；store.storage 复用同一连接配置，写入仍由 Peri 完成。
const database = new PostgresStorage(storeConnection);

// 3. Session ownership：只需 getItem/setItem/removeItem；多实例必须换共享 driver。
const kv: KvStorage = createStorage();

// 4. machineId：宿主持久化的逻辑执行环境 UUID，不是 session/workspace id。
const machineId = process.env.PERI_MACHINE_ID ?? "00000000-0000-4000-8000-000000000001";

// 5. 模型与 Store 凭据只存在于服务端进程。
const settings: PeriConfig = {
  config: {
    active_alias: "sonnet",
    providers: [{
      id: "model",
      type: "openai",
      apiKey: process.env.PERI_MODEL_API_KEY!,
      baseUrl: process.env.PERI_MODEL_BASE_URL!,
    }],
    profiles: {
      sonnet: {
        provider: "model",
        model: process.env.PERI_MODEL_ID!,
      },
    },
    // 按部署开启需要的 harness，这里只保留最小对话能力。
    meta_harness: {
      ...BareHarnessConfig,
      TodoMiddleware: true,
      McpMiddleware: true,
      ToolSearch: true,
    },
  },
};

const manager = new ChatManager({
  // Manager 共享 Store 与机器身份。
  store: {
    storage: database.storageConfig, // 纯 JSON；Peri 写侧使用同一 Store
    machineId,
  },
  database,
  kv,
  chatConfig: {
    runtime: {
      kind: "transport",
      // 宿主提供 ACP transport：factory 收到 path、signal、chatId 与 per-chat agentConfig。
      // openAcpTransport 由部署方实现（stdio、WebSocket 或云函数均可），SDK 只消费 Transport 接口。
      factory: (path, options) => openAcpTransport(path, options),
    },
  },
});

// 6. 每个 Chat 一个共享 View；同 Chat 的所有同步连接复用它。
const views = new ChatViewRegistry();
const chat = manager.createChat({
  // workspace = 该 Chat 的边界；hostPath 是宿主路径，runtimePath 是 Agent/Session 的根。
  workspace: {
    id: "ws-local",
    hostPath: "/srv/peri/workspaces/ws-local",
    runtimePath: "/workspace",
  },
  // 可选：相对 runtimePath 的会话 cwd；越界以 workspace_mismatch 拒绝。
  sessionPath: "",
  // per-chat 运行配置；cwd 由 SDK 注入为 workspace.runtimePath。
  agent: { settings },
  session: {
    instructions: "Help with this workspace.",
    mcpServers: {},
  },
});

// 首次 execute 才绑定 Session。
const ready = await chat.execute(ChatUserAction.createNewSession({}));
console.log(ready.sessionId);

// accepted 表示输入已入队，不表示 Peri 已执行完成。
const receipt = chat.execute(ChatUserAction.send({ text: "Inspect the repository" }));
await receipt.accepted;
console.log(receipt.inputId);

// 加载历史会话。
await chat.execute(ChatUserAction.changeSessionTo(ready.sessionId));

// 服务端把 Yjs 同步帧写到 WebSocket 或其它二进制通道。
const view = views.attach(chat);
view.sync(channel); // channel: ChatYjsChannel

// 关闭：先关 Chat，再释放 View。
await manager.closeChat(chat.id);
await views.dispose(chat.id);

// 进程退出：先释放所有 View，再让 Manager 聚合关闭，最后关闭宿主持有的数据库。
await views.disposeAll();
await manager.shutdown();
await database.close(); // Manager 不关闭注入的 database
```

### 必填与可选

| 构造 | 必填 | 可选 |
| --- | --- | --- |
| `ChatManager` | `store`、`database`、`kv`、`chatConfig.runtime` | `chatConfig.session`、`chatConfig.lifecycle` |
| `createChat` | `workspace`、`agent` | `sessionPath`、`session`、`lifecycle`、`payloadBudgets` |

- `store.storage` 是 Peri 写侧 Store，`database` 是 SDK 只读会话目录；`PostgresStorage` 同时提供（实例给 `database`，`storageConfig` 给 `store.storage`）。
- `database` 的连接归宿主所有：`manager.shutdown()` 只结算 Chat，不关闭注入实例；同一进程内重建 Manager 前必须调用 `database.close()`（如 `PostgresStorage.close()`），否则旧连接会一直保留。
- `kv` 只需 `getItem`/`setItem`/`removeItem`；`unstorage` 的 `Storage` 直接满足。进程内 memory 只适合单进程，多实例必须换共享 driver 并由路由层串行化。
- `machineId` 是宿主持久化的执行环境身份，不是 session/workspace id；每个 Chat 实例只使用一个 `machineId`。
- per-chat `agent.cwd` 由 `workspace.runtimePath` 派生；`agent` 顶层不能声明 `storage`/`machineId`（由 Manager 注入）；每个 Chat 独立深拷贝。
- `session` 整体覆盖 Manager 默认值，不做字段合并；cwd 越出 `workspace.runtimePath` 以 `workspace_mismatch` 拒绝。
- 生命周期默认 `shutdownChatTimeoutMs`：15s。

## 核心概念

1. **Chat 句柄**：`createChat` 同步登记，不启动 ACP、不取得 ownership、不读历史；首次 `execute` 才绑定 Session。
2. **Session 与绑定**：新建会话用 `sessionPath` 派生的 cwd，加载历史用 Store 中的持久 cwd；两者都必须位于 `workspace.runtimePath` 下，否则以 `workspace_mismatch` 拒绝。
3. **ownership**：同一 Session 同时至多一个执行所有者；只在清理确认后释放，关闭超时或失败时保留。
4. **事实与 View**：`ChatService` 发布 `ChatFact`；`ChatView` 重放事实并维护只读 Y.Doc。View 不执行动作、不决定权限、不取消任务。

## 常用操作

`execute` 只接受 `ChatUserAction` 的九类动作；推荐用工厂方法构造：

| 动作 | 工厂方法 | 用途 |
| --- | --- | --- |
| `create_new_session` | `ChatUserAction.createNewSession({ title? })` | 创建并绑定新 Session |
| `change_session` | `ChatUserAction.changeSessionTo(sessionId)` | 加载已有 Session |
| `send` | `ChatUserAction.send({ text })` | 发送输入；`accepted` 只表示已入队 |
| `force_send` | `ChatUserAction.forceSend(inputId)` | 立即派发队列中的输入 |
| `take_back` | `ChatUserAction.takeBack(inputId)` | 撤回队列中的输入 |
| `load_earlier_history` | `ChatUserAction.loadEarlierHistory({ limit? })` | 向前加载历史 |
| `cancel` | `ChatUserAction.cancel()` | 取消当前执行 |
| `answer` | `ChatUserAction.answer({ interactionId, answer })` | 回答待决交互 |
| `set_config_option` | `ChatUserAction.setConfigOption({ configId, value })` | 写入模型/模式/推理强度等会话配置 |

`ChatUserAction.send()` 返回 `SendReceipt`（`accepted`、`inputId`）；`create_new_session` 与 `change_session` 返回 `SessionReadyResult`，包含 `chatId`、`sessionId`、`bindingRevision`。单条发送文本上限由 `CHAT_SEND_TEXT_MAX_LENGTH` 导出，调用方不要另写数字。

输入队列由服务端 generation 标识。SDK 会随 `user_input_queue_changed` 通知与队列回执同步 generation；若服务端在持久化不一致后重建 mailbox，`send` 的 `receipt.accepted` 直接抛出 `SessionQueueStaleError`（`requiresRuntimeRestart: true`），`force_send` / `take_back` 则以 `ChatActionError` 失败并在 `cause` 中携带该错误。当前运行实例会被标记为需要重载，后续动作以 `not_ready` 拒绝。SDK 不会自动重放用户输入；宿主应销毁并重建 runtime 后重新加载 Session。`Session.refreshInputQueue()` 可重新读取 generation，但不能修复已关闭的持久化 writer。

传入普通 wire 对象时先经 `parseChatUserAction` 校验。Manager 不接收 `execute`；执行调度属于 Peri。宿主路由层还应使用 `chat.binding` 与 `bindingRevision` 拒绝过期连接的动作。

## 展示与同步

```ts
import { ChatReplica } from "@peri-code/sdk/view";

// 浏览器：ChatReplica 收 HELLO/SNAPSHOT/UPDATE/ACK，提供只读 SessionView。
const replica = new ChatReplica();
replica.connect(channel); // channel: ChatYjsChannel
const unsubscribe = replica.subscribe(() => render(replica.read()));
await replica.dispose();
```

`ChatYjsChannel` 只约定帧收发与关闭，不创建物理连接；鉴权与传输由应用负责。`ChatReplica.read()` 返回 `SessionView`，包含 readiness、entries/blocks/tools/turns/tasks/plans、session info、输入队列、交互记录与 `pendingInteractions`。未知块与孤立工具引用显式标记为 `unknown`/`unavailable`，不静默丢弃。

`readSessionView` 与 `readPayload` 从 `/view` 导出。`readPayload(ref, reader, { signal, maxBytes })` 校验 id、UTF-8 字节数与 JSON；`ChatService.readPayload({id, bytes})` 读取当前激活的载荷仓库。默认单次 1 MiB、并发 2，错误码见 `PayloadReadErrorCode`。

## MCP over ACP

`session.mcpServers`（来自 `chatConfig.session` 默认值或 `createChat({ session })`）支持 `http`、`stdio` 与 `acp` 声明。每个 Chat 复制 `mcpServers` 容器、http `headers` 与 stdio `args`/`env`；`acp` 只复制描述对象，`server` 实例/工厂保持原引用。`acp` 声明只序列化 `{type:"acp", name, serverId}`，Peri 的反向 `mcp/message` 由 SDK 桥接到官方 server 实例；`serverId` 缺省使用 Record key。

### 配合官方 McpServer

`acp` 声明把应用进程内已有的官方 MCP Server 通过 ACP 反向 `mcp/message` 暴露给 Peri：

```ts
import { McpServer } from "@modelcontextprotocol/server";

// 每次激活创建新实例；SDK 负责 connect/close，不要自己连接 stdio/HTTP。
const createMyMcpServer = () => {
  const server = new McpServer({ name: "my-tools", version: "1.0.0" });
  server.registerTool("echo", { description: "Echo text" }, async () => ({
    content: [{ type: "text", text: "ok" }],
  }));
  return server;
};

const workspace = {
  id: "workspace-default",
  hostPath: "/workspace",
  runtimePath: "/workspace",
};
const chat = manager.createChat({
  workspace,
  agent: {}, // agent.cwd 由 workspace.runtimePath 派生
  session: {
    mcpServers: {
      "my-tools": {
        type: "acp",
        server: createMyMcpServer,
      },
    },
  },
});
```

1. 官方 `McpServer` 负责 tools/resources/prompts；桥接只依赖实例的 `connect(transport)`，把实例或工厂放进 `type:"acp"` 的 `server` 即可，不需要适配层。
2. 不要手动 `connect()`：SDK 在 `session/new|resume` 前连接。工厂实例由激活拥有并在结束时 `close()`；直接传入的实例由调用方持有、SDK 不关闭，且 bridge 关闭后不能安全重连，跨 reload 或多个 Chat 必须用工厂。
3. 边界：ACP 只承载 `{serverId, requestId, method, params}`，不重新定义 MCP；sampling/roots 等 server→client 请求返回 `-32601`。

`@peri-code/sdk` 不自带官方 MCP 包，使用方自行安装：v2 用 `bun add @modelcontextprotocol/server`；v1 单包路径为 `@modelcontextprotocol/sdk/server/mcp.js`，两版都可直接传入。

## 沙箱生命周期（可选，宿主侧）

`@peri-code/sdk/sandbox` 在 Node 22.12+ 或 Bun 宿主中提供 `SandboxManager`、`SandboxHandle`、`SandboxAdapter` 契约与官方适配器工厂。宿主显式注入适配器。官方实现为每个实例启动 Rust `peri-sandbox`，由 Rust 管理工作区、worker、MCP 转发和数据删除。主入口、`/portable`、`/view` 无需加载沙箱。

### 安装与迁移

1. 将原来从独立 npm 包导入的 `createPeriSandboxAdapter` 改为从 `@peri-code/sdk/sandbox` 导入，删除旧包依赖。升级前停止旧实例，保留所需的数据根和 ID。
2. 在 Linux 或 macOS 上安装 Rust `peri-sandbox`。SDK 不打包二进制。默认从 PATH 查找，也可传 `binaryPath`。从仓库源码构建时，在仓库根运行下方命令。确保 PATH 中没有同名旧 npm 命令。
3. `doctor --local` 检查本机配置。Linux 本地默认需要 systemd 用户会话。显式使用进程组时无需 systemd，但没有相应的 cgroup 硬额度。平台依赖与部署见 [Rust CLI 手册](https://github.com/KonghaYao/peri/blob/main/peri-sandbox-service/README.md)。

```bash
./scripts/cargo-rmcp-patched.sh build --locked -p peri-sandbox
export PATH="${CARGO_TARGET_DIR:-$PWD/target}/debug:$PATH"
peri-sandbox doctor --local
```

可选的 `peri-sandbox init` 创建设置文件。默认路径 `~/.peri-sandbox/settings.json` 缺失时可用内置配置。显式指定 `settingsPath` 或 `PERI_SANDBOX_SETTINGS` 时文件必须存在。适配器的 `sandboxesRoot` 覆盖文件中的数据根。单次 `adapterOptions` 整体替换 manager 默认值。

| 配置位置 | 可选字段 |
| --- | --- |
| `createPeriSandboxAdapter(...)` | `binaryPath`、`settingsPath`、`sandboxesRoot`、`disabledSrt` |
| `adapterOptions` | `workspacePath`、`profileName` 或 `profile`、`port`、`bashCalls`、`minFreeBytes`、`startupTimeoutMs`、`stopTimeoutMs` |

`workspacePath` 必须是已存在、与托管根分离的私有绝对目录。删除实例时 Rust 保留该外部目录。旧 `startSandbox()` 的 `token`、`tokenFile`、`host` 和 `vault` 不能传入新适配器。每次连接使用当前实例的 MCP 描述符。需要挂载 Vault 的工作负载请使用 [Swarm 与原生 Vault 私桥](https://github.com/KonghaYao/peri/blob/main/docs/design/68-sandbox-vault-runtime.md)。详见[本地实例契约](https://github.com/KonghaYao/peri/blob/main/docs/design/67-sandbox-instance.md)。

### 用法

先在宿主项目中单独验证沙箱。下例可保存为 `sandbox.mjs` 并用 Node 或 Bun 运行。它不需要 Chat、模型或数据库。停止后会保留工作区，记录输出的 ID 后可用 `start({ sandboxId })` 再次打开。

```js
import { SandboxManager, createPeriSandboxAdapter } from "@peri-code/sdk/sandbox";

const sandboxes = new SandboxManager({ adapter: createPeriSandboxAdapter() });
try {
  const handle = await sandboxes.start();
  const server = await handle.mcpServer();
  console.log(handle.sandboxId, handle.workspace.runtimePath, server.name);
  // server.config contains the bearer. Keep it in the host process.
} finally {
  await sandboxes.closeAll();
}
```

接入 Chat 时，把下面这段放进上面的 `try` 块内。它复用快速开始中的 `manager` 和 `settings`。由宿主选择会话绑定，并在关闭沙箱前完成会话操作和关闭 Chat。

```js
if (!handle.workspace) throw new Error("Missing sandbox workspace");
const chat = manager.createChat({
  workspace: handle.workspace,
  agent: { settings },
  session: {
    instructions: "Use the sandbox workspace.",
    mcpServers: { [server.name]: server.config },
  },
});
```

需要固定 settings 路径时，在 adapter 选项中显式传入（文件必须已存在或先 `init`；JS 不展开 `~`）：

```ts
import { homedir } from "node:os";
import { join } from "node:path";
import { createPeriSandboxAdapter } from "@peri-code/sdk/sandbox";

const adapter = createPeriSandboxAdapter({
  binaryPath: "/opt/peri/bin/peri-sandbox", // 可选，改为本机二进制路径
  settingsPath: join(homedir(), ".peri-sandbox", "settings.json"),
  sandboxesRoot: join(homedir(), ".peri-sandbox", "sandboxes"), // 可选：覆盖 settings 中的部署根
});
```

### API

**`SandboxManager`**

| 方法/属性 | 说明 |
| --- | --- |
| `start({ sandboxId?, ...overrides })` | 启动 sandbox 并返回 `SandboxHandle`；同一 `sandboxId` 且显式字段与 handle 创建值一致时复用已有 handle 并再次 `start`，省略字段继承原值；任意显式 `serverName`、`adapterOptions`（稳定 JSON 比较）、`startupTimeoutMs`、`stopTimeoutMs` 不同会抛 `conflict`；`signal` 只作用于本次 start，不参与冲突。新建失败会从 manager 移除；不传 id 时生成新 id，因此每次调用是不同 sandbox。 |
| `get(sandboxId)` | 返回当前未 `close` 的 handle，或 `undefined`。 |
| `list()` | 当前未 `close` 的 handle 快照。 |
| `closeAll({ deleteData? })` | 并发关闭全部 handle；成功的移除，失败的保留并抛 `AggregateError`，可重试。 |
| `size` | 当前跟踪的 handle 数量。 |

Manager 选项：`adapter`（必填，缺失时构造抛 `invalid_options`）、`adapterOptions`（默认值，per-start 整体替换）、`serverName`（默认 `workspace`，不能使用 `web` / `artifact` / `cron` / `workflow`）、`startupTimeoutMs`、`stopTimeoutMs`、`signal`。`signal` 只作为 `start` 的默认取消信号，`closeAll` 不继承。manager 独立限制调用等待时间，启动默认 45 秒，停止默认 15 秒。Rust worker 依次采用 `adapterOptions`、单次管理调用显式值、manager 显式值、Rust 设置或内置默认值。延长 worker 预算时应同时核对外层等待时间。若宿主先超时，保留 handle，待原生进程退出后重试关闭。

**`SandboxAdapter`**

```ts
interface SandboxAdapter<TOptions = unknown> {
  start(options: { sandboxId: string; signal?: AbortSignal; startupTimeoutMs?: number; stopTimeoutMs?: number; options?: TOptions }): Promise<SandboxAdapterInstance>;
  deleteData?(sandboxId: string, stopTimeoutMs?: number): Promise<void>;
}

interface SandboxAdapterInstance {
  readonly sandboxId: string;
  readonly workspace: {
    id: string;
    hostPath?: string;   // 远程 sandbox 可省略
    runtimePath: string; // Agent/session 看到的根，必须是绝对路径
  };
  readonly mcpServer: { type: "http"; url: string; headers: Record<string, string> }; // token 只在这里
  readonly exited?: Promise<void>;
  close(): Promise<void>;
}
```

manager 向适配器传递显式提供的 `startupTimeoutMs` 和 `stopTimeoutMs`。进程型适配器可用 `exited` 报告子进程结束。若当前实例在就绪期间意外退出，handle 会清除旧端点并转入 `failed`。

官方适配器启动 `peri-sandbox run --stdio`，收到就绪消息后将实例的工作区映射为 `{ id: sandboxId, hostPath: workspacePath, runtimePath: workspacePath }`；本地 sandbox 两个路径相同，远程 sandbox 可让两者不同，由 adapter 自己决定。Adapter 返回的 `sandboxId` 必须与请求一致，`workspace.runtimePath` 必须是绝对路径，`mcpServer` 必须是 loopback HTTP descriptor；否则 `start()` 失败并关闭已返回的实例。

**`SandboxHandle`**

| 方法/属性 | 说明 |
| --- | --- |
| `sandboxId` / `serverName` | 该 sandbox 的稳定 id 与 MCP server key。 |
| `state` | `idle` / `starting` / `ready` / `stopping` / `stopped` / `failed` / `closed`。 |
| `workspace` | adapter 报告的 `{ id, hostPath?, runtimePath }`（冻结、已归一化）；首次 `start()` 前为 `null`，停止或关闭后仍保留。 |
| `start()` | 启动或复用该实例，返回 `{ sandboxId, serverName, mcpUrl, workspace }`；并发调用共享同一个 Promise，失败可重试，`close()` 后拒绝。 |
| `status()` | 同步快照 `{ sandboxId, state, mcpUrl, workspace, lastError }`；不返回 token。 |
| `mcpServer()` | 仅在 `ready` 时返回 `{ name, config }`；`config` 是 adapter 提供的 loopback HTTP descriptor。非 ready 抛 `not_ready`，`close()` 后抛 `closed`。token 只在这里出现。 |
| `endpoint()` | 当前 endpoint 或 `null`；不返回 token。 |
| `stop()` | 关闭 adapter 实例，保留 handle 与 workspace，可再次 `start()`；不从 manager 移除。 |
| `close({ deleteData? })` | 先调用 `instance.close()`；`deleteData:true` 且 adapter 提供 `deleteData()` 时再删除持久化数据。终止操作幂等；成功后从 manager 移除，之后不能再 `start()`。 |

每次 `start` 可覆盖：`sandboxId`、`adapterOptions`、`serverName`、`startupTimeoutMs`、`stopTimeoutMs`、`signal`；其余值来自 manager。`adapterOptions` 整体替换 manager 默认值。`signal` 只作用于本次调用，不会被 handle 保留；对已有 `sandboxId` 传入不同 `signal` 不构成冲突。

### 生命周期与边界

1. `handle.workspace` 是可移植的 `{ id, hostPath?, runtimePath }`；`hostPath` 是宿主路径，`runtimePath` 是 Agent/session 看到的根，两者不能互相替代。`mcpServer()` 返回的 `config` 是带 Bearer token 的 loopback HTTP descriptor；descriptor 只应留在服务端进程，不要交给浏览器或不可信租户。
2. manager 与 session 解耦：同一个 handle 由调用方决定绑定到哪个会话、何时解除绑定；manager 不保存这种关系，也不提供 session 目录。
3. 需要跨宿主重启复用 workspace 时，调用方应持久化 `sandboxId` 并再次传给 `start`。同一 `sandboxId` 的 workspace 在 `stop()` 和 `close()` 后保留；重新 `start()` 会得到 adapter 的新实例（token、`mcpUrl` 可能变化），已有 `ChatManager` 仍持有旧 descriptor，需要重新建立会话。再次 `start` 时显式传入的创建参数必须与 handle 原值一致，否则以 `conflict` 拒绝。
4. `stop()` 只关闭实例，handle 仍可再次 `start()`；`close()` 成功后才从 `get`/`list` 消失。`closeAll()` 部分失败时，失败 handle 保留以便重试。
5. 生命周期不持久：宿主/实例退出后在途请求、Task 映射与 Bash 预算都会丢失；workspace 文件保留。不要依赖旧实例的 URL 或 token。
6. `SandboxManager` 构造时缺少 `adapter` 抛 `invalid_options`；环境/配置错误、id 冲突、启动或停止失败分别使用稳定的 `SandboxManagerError.code`。Adapter 抛出的稳定 `code`（如 `conflict`、`start_cancelled`、`limit_exceeded`）会被映射。
7. 沙箱隔离由 adapter 实现决定；官方适配器把 `profile` 或 `profileName` 交给 Rust，默认使用内嵌 SRT。具体额度取决于 provider。显式 `disabledSrt: true` 只适合受信环境中的直连测试。
8. 同一 `sandboxId` 的创建参数不可静默改写：显式冲突返回 `conflict`，需先 `close()` 再用新参数创建。`adapterOptions` 按 key 排序的稳定 JSON 比较；不可序列化且不是同一引用时同样按冲突处理。

## 观测快照（只读轮询）

`@peri-code/sdk/observe` 把 `ChatManager.observe()` 与可选的 `SandboxManager.snapshot()` 组合成一次纯数据快照。读取不启动 ACP/sandbox、不改变绑定或队列；SDK 不提供 SSE/WebSocket 订阅，调用方按自己的节奏轮询。

```ts
import { observeBackend } from "@peri-code/sdk/observe";

const snapshot = observeBackend({ chats, sandboxes });
// snapshot.observedAt: ISO 8601
// snapshot.agents: [{ agentId, chat, sandbox }]，按 agentId 稳定排序
// snapshot.orphanSandboxes: 未被任何 chat 的 MCP endpoint 引用的 sandbox（含未 ready、无 endpoint 的实例）
// snapshot.totals: { agents, chats, activeInstances, mcpServers, sandboxMcpServers, sandboxes }
```

- 一个 Agent 节点对应一个 Chat，当前 `agentId` 即 `chatId`；sandbox 通过 MCP endpoint（origin + pathname）匹配，每个 Chat 最多关联一个，同一 sandbox 可被多个 Chat 共享引用。
- `chat.phase` 是有限派生值 `empty | bound | closing | blocked`；`phaseLimited: true` 表示它不是内部绑定状态机的完整投影。
- `bindExisting` 后 SDK 不持有既有 Session 的 MCP 配置：`chat.mcp.source === "unknown"` 且 `servers` 为空；未创建/绑定会话的 Chat 同样是 `unknown`。此时实际被使用的 sandbox 可能显示为 orphan 或未关联。
- HTTP endpoint 去掉 userinfo/query/hash；只输出 header 名称；stdio 只给 `type`/`name`，不输出 command/args/env。
- `lastError.message` 由共享脱敏函数处理：`Authorization`/`Proxy-Authorization` 与常见敏感 header（`X-Api-Key`、`Cookie`、`Set-Cookie`、`X-Auth-Token`、`Credential`、`Password`、`Secret` 等）的值、独立 `Bearer`/`Basic` 片段、URL 的 userinfo/query/hash，以及非 URL 的 `token=`/`access_token=`/`api_key=`/`secret=` 都替换为 `[redacted]`；文本中的 URL 收敛为 origin + pathname。`SandboxManager.snapshot()` 与 `observeBackend()` 会在输出边界再次脱敏，自定义 `SandboxObservationSource` 也不能绕过。
- 未 ready（没有 endpoint）的 sandbox 也会被列为 `orphanSandboxes`，快照不含 token。脱敏是纵深防御，不保证任意自由文本绝对无敏感信息。
- 配置模型、持久化与后端存储归宿主应用；SDK 不新增存储。

### 活动投影

`ChatActivityTracker`（主入口导出）把 `ChatService.observe()` 与事实流合并为绝对快照，供宿主编排 sleep/保活，不启动实例、不持有租约：

```ts
import { ChatActivityTracker } from "@peri-code/sdk";

const tracker = new ChatActivityTracker({ source }); // source 可选
tracker.applyObservation(chat.observe());
tracker.applyFact(fact);
tracker.snapshot(); // revision / complete / rootRunning / activeInternalTasks / ...
```

- `task-snapshot` 只统计非终态任务；`unobserved:*` 视为非终态。
- 公开观测是相位受限的，仅靠观测时 `complete` 保持 `false`。宿主能提供 `activeInternalTasks` 与 `pendingDeliveries` 的权威计数时注入 `ChatActivitySource`，`complete` 才可能为 `true`。
- 相同快照不提升 `revision`；本地操作在 release 前计入 `localOperations`。

## 公开入口

| 入口 | 内容 |
| --- | --- |
| `@peri-code/sdk` | Chat 控制面、展示契约、活动投影、config/storage 读取工具 |
| `@peri-code/sdk/view` | 浏览器安全展示出口；需要打包包内 Yjs 依赖 |
| `@peri-code/sdk/portable` | 不装配 Bun/stdio 进程或本地 SQLite；Chat 控制面 + 执行准入核心 |
| `@peri-code/sdk/sandbox` | server-side（Node 22.12+ / Bun）；`SandboxAdapter` 契约 + `SandboxManager` 多实例注册表 + `SandboxHandle`；宿主可注入同一入口的 `createPeriSandboxAdapter()` 调用本地 Rust 二进制，session 由调用方组装并在 `createChat` 传入 |
| `@peri-code/sdk/observe` | 只读观测快照：`observeBackend({ chats, sandboxes? })`；组合 Chat/Sandbox 状态与安全 endpoint，不启动实例、不新增存储 |
| `@peri-code/sdk/openui` | 轻量门面：围栏切分、主题桥与共享类型 |
| `@peri-code/sdk/openui/renderer` | `OpenUIProgram`；重出口，消费端应懒加载 |
| `@peri-code/sdk/openui/error-boundary` | `OpenUIErrorBoundary`；同步兜底，不牵入 Renderer |
| `@peri-code/sdk/openui/prompt` | 服务端提示词；只读 `spec.json`，不引入 React |
| `@peri-code/sdk/openui/spec.json` | `{ spec, promptOptions }` |

`ChatViewRegistry` 只在主入口与 `/portable` 导出，`/view` 保持纯浏览器视图面。

## OpenUI

下文假设 Streamdown 已安装，并能流式渲染 Markdown；这里只讲 OpenUI 如何接上它。模型默认输出 Markdown，只有结构化界面明显更好时，才在一条回复里额外输出**一个** `openui` 围栏。OpenUI 不接管 Markdown：它只切出围栏、渲染围栏内的程序；把 `renderText` 指给宿主已有的 Markdown 渲染器后，围栏前后的文字与失败回退都走同一个渲染器。已闭合围栏解析、校验或渲染失败时整条消息回退原文；未闭合围栏在流式中显示骨架或上一版界面，用户始终能看到模型输出。

`@peri-code/sdk/openui*` 发布 TS/TSX 源码，需要能编译它的打包器（Vite、Bun），不支持 Node 原生 ESM；`react` / `react-dom` 是可选 peer（≥18）。SDK 不依赖 Streamdown，也不导入它的样式；正文 Markdown 渲染器由宿主注入。

OpenUI 自身只有一步初始化（与正文 Markdown 渲染器无关）：在入口调用一次主题桥，让 canvas 跟随宿主主题。

```tsx
// app entry：CSS 加载后调用一次；不调用则 canvas 使用内置 palette。
import { installOpenUITheme } from "@peri-code/sdk/openui";
installOpenUITheme();
```

### 1. 切分围栏并渲染 OpenUI

`splitOpenUI(text, streaming)` 只做围栏切分，不解析 DSL：`program` 为 `null` 时不挂载 Renderer（普通 Markdown 或多围栏）；流式未闭合时 `status` 为 `open`，`program` 是已到达的片段；闭合后为 `complete`。
示例假定宿主已有 `Markdown({ text, streaming })` 组件：`streaming` 用于补全未闭合的 Markdown 块；`renderMarkdown` 就是它，`before`/`after` 与失败回退都走同一渲染器。

```tsx
// OpenUIMessage.tsx
import { lazy, Suspense, useMemo, type ReactNode } from "react";
import { splitOpenUI, type OpenUIActionEvent } from "@peri-code/sdk/openui";
import { OpenUIErrorBoundary } from "@peri-code/sdk/openui/error-boundary";

// 重量级 chunk：解析器、图表与 canvas 只在出现围栏时加载。
const OpenUIProgram = lazy(() => import("@peri-code/sdk/openui/renderer").then((m) => ({ default: m.OpenUIProgram })));

function Skeleton({ label }: { label: string }) {
  return <div data-slot="peri-openui-skeleton" role="status" aria-live="polite">{label}</div>;
}

export function OpenUIMessage({
  text, streaming, renderMarkdown, onOpenUIAction, actionsEnabled = true,
}: {
  text: string;
  streaming: boolean;
  renderMarkdown: (text: string) => ReactNode;
  onOpenUIAction?: (event: OpenUIActionEvent) => void;
  actionsEnabled?: boolean;
}) {
  const doc = useMemo(() => splitOpenUI(text, streaming), [text, streaming]);

  // 无围栏、多围栏：整条消息按 Markdown 渲染。
  if (doc.program === null) return <>{renderMarkdown(text)}</>;
  // 流结束仍未闭合：半截程序不可解析，回退原文并标记原因。
  if (doc.status === "open" && !streaming) {
    return <div data-openui-fallback="incomplete-fence">{renderMarkdown(text)}</div>;
  }

  const pending = doc.status === "open";
  const before = doc.before ? renderMarkdown(doc.before) : null;
  const skeleton = <Skeleton label={doc.program ? "正在渲染界面…" : "正在生成界面…"} />;
  if (pending && !doc.program) return <>{before}{skeleton}</>;

  return (
    <OpenUIErrorBoundary
      resetKey={doc.program}
      fallback={pending ? skeleton : renderMarkdown(text)}
    >
      <Suspense fallback={<>{before}{skeleton}{doc.after ? renderMarkdown(doc.after) : null}</>}>
        <OpenUIProgram
          program={doc.program}
          isStreaming={pending}
          actionsEnabled={actionsEnabled}
          before={doc.before}
          after={pending ? "" : doc.after}
          fallbackText={text}
          renderText={renderMarkdown}
          onAction={onOpenUIAction}
        />
      </Suspense>
    </OpenUIErrorBoundary>
  );
}
```

### 2. 按钮动作

`SessionView` 的 assistant 条目给出 text block；`streaming` 由宿主按当前 turn 是否完成决定。把消息交给 `OpenUIMessage`，并把 action 路由到发送或开链接（`send` 即宿主已有的发送函数，最终落到 `ChatUserAction.send`）：

```tsx
import type { OpenUIActionEvent } from "@peri-code/sdk/openui";

// 在消息列表里这样接；OpenUIMessage 来自步骤 1，Markdown 是宿主已有组件，text/streaming 来自 SessionView，busy/send 由宿主提供。
<OpenUIMessage
  text={text}
  streaming={streaming}
  renderMarkdown={(value) => <Markdown text={value} streaming={streaming} />}
  onOpenUIAction={(event) => handleOpenUIAction(event, send)}
  actionsEnabled={!busy && !streaming}
/>

// 只放行无 userinfo、长度 ≤2048 的 http(s)。
function safeHttpUrl(value: unknown): string | undefined {
  if (typeof value !== "string" || value.length > 2048) return undefined;
  try {
    const url = new URL(value.trim());
    if (url.protocol !== "http:" && url.protocol !== "https:") return undefined;
    if (url.username || url.password) return undefined;
    const normalized = url.toString();
    return normalized.length <= 2048 ? normalized : undefined;
  } catch {
    return undefined;
  }
}

function handleOpenUIAction(event: OpenUIActionEvent, send: (text: string) => void) {
  if (event.type === "continue_conversation") {
    // 空消息回退 params.message；消息截断 8k，表单摘要超过 2k 时省略。
    const raw = event.humanFriendlyMessage.trim() || (typeof event.params.message === "string" ? event.params.message.trim() : "");
    if (!raw) return;
    // formState 字段形如 {value, componentType}；只保留顶层 primitive。
    const form = JSON.stringify(Object.fromEntries(Object.entries(event.formState ?? {})
      .filter(([key]) => key !== "componentType" && !key.startsWith("$"))
      .map(([key, field]) => [key, field && typeof field === "object" && "value" in field ? (field as { value: unknown }).value : field] as const)
      .filter(([, value]) => typeof value === "string" || typeof value === "boolean" || (typeof value === "number" && Number.isFinite(value)))));
    const formText = form === "{}" ? "" : form.length <= 2000 ? `\n\n表单数据：${form}` : "\n\n（表单数据过长，已省略）";
    send(`${raw.slice(0, 8000)}${raw.length > 8000 ? "\n\n（消息过长，已截断）" : ""}${formText}`);
    return;
  }
  if (event.type === "open_url") {
    const url = safeHttpUrl(event.params.url);
    if (url) window.open(url, "_blank", "noopener,noreferrer");
  }
}
```

### 3. 服务端提示词

```tsx
import { generateOpenUISystemPrompt } from "@peri-code/sdk/openui/prompt";

// baseSystemPrompt 是宿主已有的系统提示词。
const instructions = [baseSystemPrompt, generateOpenUISystemPrompt()]
  .filter(Boolean)
  .join("\n\n");
```

把 `instructions` 传给 `createChat({ session: { instructions } })`。提示词只读 `spec.json`，不引入 React，也不含云端配置；它在 `session/new` 时冻结，已有会话需要新建才会带上 OpenUI 段。

### 4. 模型输出长什么样

````text
本周交付如下。

```openui
root = Stack([title, metrics, next])
title = H2("本周交付")
metrics = Grid(2, [done, blocked])
done = Stat("12", "已完成", "success")
blocked = Stat("3", "阻塞", "danger")
next = Button("展开阻塞项", @ToAssistant("展开阻塞项并给出处理建议"))
```

需要我展开阻塞项吗？
````

1. 每行 `name = Expression`，必须定义 `root = Stack([...])`；参数按位置传，可选参数只能从末尾省略。
2. 一条回复最多一个顶层围栏；普通代码块、列表项或引用块里的 `openui` 不算。
3. 动作按钮用 `@ToAssistant("...")` 或 `@OpenUrl("...")`。

### 边界与限制

- `OpenUIProgram` 必须懒加载；主 chunk 不应引入解析器、图表与 canvas。
- 未闭合围栏在流式中：解析失败或暂无可渲染程序时显示骨架；已有可渲染程序时保留上一版，渲染异常回退骨架，不使用 `fallbackText`。
- 未闭合围栏在流结束后，或已闭合围栏（含裸 DSL）解析、校验、引用解析或渲染失败时：整条消息回退原文（`renderText(fallbackText)`；宿主传 Markdown 渲染器时保持 Markdown，缺省纯文本）。
- 流式解析按 120 ms 节流：首个片段立即解析，窗口内的更新合并为最后一次；流式期间不跑严格校验，非法值可能短暂空白。
- 表单值不持久化；按钮的校验、发送、消息截断（8k）与表单摘要上限（2k）由宿主负责。聊天忙或流式时传 `actionsEnabled={false}`。
- 主题：`installOpenUITheme()`（`@peri-code/sdk/openui`）从 `--chat-code-bg` / `--chat-fg` / `--chat-link` 读取 hex 并推给 canvas；`oklch()` 等非 hex 值会被忽略并沿用内置 palette；不调用同样用内置 palette。
- 组件与参数的公开契约是 `@peri-code/sdk/openui/spec.json`（`{ spec, promptOptions }`）；`generateOpenUISystemPrompt()` 已把同一份 spec 交给模型。常用组件：`Stack`、`Row`、`Grid`、`Card`、`Table`、`Stat`、`BarChart`/`LineChart`/`PieChart`、表单控件与 `Button`。

## 进阶

`/portable` 额外公开可自行驱动的 durable execution admission，SDK Chat 不使用它；`KvExecutionRegistry` 包装 `AtomicExecutionKv` 提供 durable read/CAS apply/resolve。票据绑定 session、instance/generation、lifecycle/control generation 与 `{turnId, attemptId}`，预算跨实例替换保留。Machine/workspace 绑定与 SDK 执行所有权是两件独立职责。

## 限制

1. SDK 不管理 Peri 或 Workspace 进程；Workspace 文件工具必须由外部 MCP 提供。
2. 没有 TTL、续租或心跳；崩溃遗留记录由路由层在旧实例停止后调用 `clearSessionOwnership(storage, sessionId)` 清理。
3. 没有共享 KV 与路由亲和时，不保证多实例安全。
4. `store` 在 Manager 构造时校验并深拷贝（`machineId` 非空、`storage` JSON 安全）；`createChat` 必填 `workspace` 与 `agent`，`cwd` 由 `workspace.runtimePath` 派生；含 `storage`/`machineId` 或与 workspace 冲突的 `cwd` 直接报错。
5. `/view` 依赖 Yjs，浏览器使用需要打包；`/portable` 的准入摘要仍用 `node:crypto`。
6. 错误码：加载路径 ownership 冲突为 409 `binding_conflict`；加载路径 KV 故障为 500 `claim_failed`；新会话 claim 失败为 500 `session_creation_failed`。

## 示例

- [Chat 架构设计](https://github.com/KonghaYao/peri/blob/main/docs/design/44-sdk-chat.md)
- [SDK 执行归属](https://github.com/KonghaYao/peri/blob/main/docs/design/45-sdk-ownership.md)
- [代码索引](https://github.com/KonghaYao/peri/blob/main/docs/code-index/peri-ts-sdk.md)
- [demo.ts](https://github.com/KonghaYao/peri/blob/main/npm-packages/@peri-sdk/examples/demo/demo.ts) 使用 `runtime.kind="transport"`，由 `PERI_ACP_TRANSPORT_MODULE` 注入宿主 transport。

示例通过 `ChatView` + 二进制同步帧驱动浏览器 `ChatReplica`；示例用 SSE 适配器承载逻辑帧，生产消费端使用 WebSocket。
