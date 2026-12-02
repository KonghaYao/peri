# peri-sandbox 设计（单实例）

> 适用版本：`feat/sandbox-manager` 单实例迁移之后。旧的多 sandbox daemon、control socket、SQLite registry、request receipt、崩溃 recovery、tombstone 与全局 `list` 均已删除，不再出现在本设计中。

## 1. 目标与非目标

**目标**

1. `startSandbox(options)` 在调用者进程内启动一个 SRT/Peri backend，返回一个 `SandboxInstance`。
2. 每个实例提供 `127.0.0.1` 随机端口的 `/mcp` HTTP MCP 端点；token 每实例独立，默认只在内存。
3. workspace 默认固定为 `<sandboxesRoot>/<sandboxId>/{workspace,home}`；显式 `workspacePath` 只替换工作目录（host 授权的 0700 真实目录，与 `sandboxesRoot` 不重叠），`home` 仍在 `<sandboxRoot>`。`close()` 后保留，`close({deleteData:true})` 只删除托管目录。
4. Linux 默认保留 `systemd-run` transient unit（cgroup 隔离）；也可用 `PERI_SANDBOX_PROVIDER=process-group` 在容器内以 detached 进程组运行（无 cgroup 限制）；macOS 保留 SRT + detached 进程组。
5. 与 Agent 的唯一交界是 `ChatSessionInit.mcpServers`（HTTP descriptor + Bearer）；不改 ACP/Rust。

**非目标**

- 不做多实例协调、崩溃后自动拉起、执行状态恢复、请求去重/回执、全局清单。
- 不保证稳定 URL；默认 ephemeral port。
- 不提供多租户隔离；HTTP 端点与宿主同信任边界。

## 2. 架构与数据流

```
Host process (SDK / CLI / 测试)
  SandboxManager (host resource registry, one per host)
    └─ SandboxAdapter.start()          ← createPeriSandboxAdapter()
         └─ startSandbox()
              ├─ settings/profile → random token → workspace lock
              ├─ Provider.start() ──> SRT CLI ──> peri mcp-start peri --capability workspace --stdio --confine-to-workspace
              ├─ PeriBackend (MCP stdio client; capability mirror, request/notification relay, Bash limits, runId)
              └─ HTTP MCP server 127.0.0.1:<ephemeral>/mcp (Bearer, Host/Origin)
                   └─ ChatSessionInit.mcpServers
                        └─ session/new|load { cwd, mcpServers }
```

1. HTTP server 运行在宿主进程内；sandbox 内只有 SRT 包裹的 Peri backend。
2. 每实例独立端口，`mcpUrl = http://127.0.0.1:<port>/mcp`，不带 sandboxId 路径。
3. 所有 provider 都传 `--workspace <物理路径> --confine-to-workspace`。Read（含图片）、Write、Edit、Glob 和 `folder_operations` 按规范化后的物理根判断路径；越界请求返回相对路径建议，写入不会创建外部目录。本地 `ChatSessionInit.path` 仍是宿主可见的 `<sandboxRoot>/workspace`；Peri Swarm 的 session cwd 仍是网关路径，文件工具应优先用相对路径。Grep 和 Bash 不经过该解析器，仍取决于实际部署的 SRT/OS 策略。
4. `SandboxManager` 是宿主级资源注册表，不按会话划分；宿主决定哪个 chat 绑定哪个 handle。SDK 只定义 adapter 契约，`peri-sandbox` 不反向依赖 SDK 类型。
5. Adapter 的 token 只出现在 `mcpServer.headers.Authorization`；`close()` 停止实例，`deleteData(sandboxId)` 单独删除数据。

## 3. 模块职责

| 模块 | 职责 |
| --- | --- |
| `src/instance/types.ts` | `SandboxInstance`/`SandboxError`/options/status 类型；`McpBackendPort` |
| `src/instance/options.ts` | zod settings/profile schema、sandboxId 派生、option 归一化 |
| `src/instance/settings.ts` | settings 加载/初始化、默认 profile、Peri SHA-256 校验 |
| `src/instance/workspace.ts` | 目录、`.lock`、tokenFile、`deleteSandboxData`、free-space 检查 |
| `src/instance/instance.ts` | 状态机、`status()`、`close()`/`deleteData` |
| `src/instance/start.ts` | 启动编排、失败回卷、测试缝 `startSandboxWith` |
| `src/adapter.ts` | `createPeriSandboxAdapter()`：结构化实现 SDK `SandboxAdapter` 契约，映射 options、`workspace`（`{ id: sandboxId, hostPath, runtimePath }`，本地两者相同）、token 与 `deleteData`；不 import SDK |
| `src/server/http.ts` | 单实例 HTTP server、鉴权、大小/超时限制、`subscriptions/listen` SSE relay |
| `src/server/mcp-handler.ts` | MCP `Server`、能力/identity/instructions 镜像、全部请求与通知透明转发，pinned `2026-07-28` |
| `src/swarm/manager.ts` | 本地 swarm 的 logicalEnvId→实例表、并发 `ensure` 单飞、默认持久根与 0700 校验 |
| `src/swarm/bindings.ts` | `<root>/bindings.json` 原子写（0600），只存路由元数据，不存内层 token |
| `src/swarm/forward.ts` | `/sandboxes/{id}/mcp` 反向代理：剥离外层鉴权、注入内层 Bearer、流式透传 |
| `src/swarm/server.ts` | swarm HTTP 路由、稳定 JSON 错误；seed 路由必须配置并核对内部 Bearer，其它路由沿用原策略 |
| `src/swarm/seed.ts` | 模板 seed v1：有界正文、跨端摘要、冷态 staging 发布和私有回执 |
| `src/swarm/main.ts` | `Bun.serve` 入口、env 解析、SIGINT/SIGTERM 关闭 |
| `src/runtime/provider.ts` | Provider 接口 + `providerFor(platform, selection)`（`PERI_SANDBOX_PROVIDER`） |
| `src/runtime/systemd-provider.ts` | Linux transient unit 的 start/stop/inspect |
| `src/runtime/linux-process-group-provider.ts` | 容器模式的 Linux detached 进程组 start/stop/leader 校验 |
| `src/runtime/mac-provider.ts` | macOS 进程组 start/stop/leader 校验 |
| `src/runtime/policy.ts` | SRT `policy.json` 生成、路径/symlink 校验 |
| `src/runtime/doctor.ts` | cgroup/seccomp/SRT 探针、transient unit 属性 |
| `src/runtime/backend.ts` | MCP stdio transport、能力/请求/通知/subscription 转发、Bash 预算/并发限制 |
| `src/runtime/diagnostics.ts` | `<sandboxRoot>/diagnostics` 有界轮转日志 |
| `src/cli.ts` | `init`/`doctor`/`run` |

Provider 只负责**单个 unit/handle** 的 start/stop/inspect，不持有 registry、不枚举/认领旧进程。`doctor` 的残留 unit 列表只用于报告。

## 4. 公开 API 与 CLI

```ts
startSandbox(options?: StartSandboxOptions): Promise<SandboxInstance>;
deleteSandboxData(options: { sandboxId: string; sandboxesRoot?: string; settingsPath?: string }): Promise<void>;
initSettings(file?: string): Promise<string>;
loadSettings(file?: string): SandboxSettings;
defaultSettingsPath(): string;
```

`SandboxInstance`：`id`、`runId`、`state`、`mcpUrl`、`token`、`tokenFile`、`workspacePath`、`sandboxRoot`、`runtime`、`status()`、`close(options?)`。`status()`/错误/日志不含 token。

CLI：`init`、`doctor`、`run`。`run` 打印 `{id, mcpUrl, workspacePath, tokenFile}`，等待 SIGTERM/SIGINT 后 `close()`，不自动删除数据。旧 `up/serve/create/start/stop/destroy/inspect/list` 已删除。

## 5. 生命周期

```
starting -> ready -> stopping -> closed
     \-> failed (startup/backend exit) -> stopping -> closed
```

1. 解析 settings/options，校验 id/profile/路径/Peri hash。
2. 创建/校验 `<sandboxesRoot>/<sandboxId>/{workspace,home}`（0700），检查 symlink 与 root containment，检查剩余空间。
3. 获取 `<sandboxRoot>/.lock`（`wx`，0600）；写入 owner pid，backend spawn 后补写 backend pid。任一 pid 仍存活 → `conflict`；都确认死亡 → 清理陈旧 lock 后重试。
4. 解析 token：默认 32 字节随机 hex（仅内存）；`tokenFile` 必须在 `<sandboxRoot>` 内，`O_EXCL` 创建、0600、拒绝 symlink。
5. 写 `<sandboxRoot>/policy.json`（0600）。
6. 绑定 HTTP server（`port: 0` 默认），此阶段请求返回 503。
7. `Provider.start()` → SRT → Peri backend；backend 在 `startupTimeoutMs` 内完成 MCP 握手。
8. 返回 `ready` 实例。

失败回卷：HTTP close → backend close（stdin EOF）→ provider stop → 释放 lock。主错误与清理错误同时出现时抛 `stop_incomplete`，`cause` 为 `AggregateError`。

`close()` 语义：

| 场景 | 行为 |
| --- | --- |
| 正常 close | 关闭 HTTP/backend，provider stop 并确认退出，释放 lock，保留数据 |
| 重复 close | 直接 resolve；带 `deleteData` 时补删数据 |
| `deleteData:true` | 停止确认后删除 `<sandboxesRoot>/<sandboxId>`；失败 `delete_incomplete` |
| backend 已异常退出 | 跳过重复 kill，仍清理 HTTP/lock 并确认 provider 停止 |
| 停止未确认 | 状态 `failed`，抛 `stop_incomplete`，不删数据、不释放 lock，可重试 |
| `signal` abort | 与失败回卷相同，抛 `start_cancelled` |

## 6. 路径、锁与 token

```
<sandboxesRoot>/
  <sandboxId>/
    .lock               # ownerPid/backendPid，0600
    policy.json         # 0600；sandbox 不可读
    token               # 可选 tokenFile，0600
    diagnostics/        # 轮转日志，0700
    workspace/          # 持久工作目录，0700
    home/               # 持久 HOME/XDG，0700
```

- `sandboxId`：显式 `sbx_[a-f0-9]{32}`；或 `sessionKey` 经 `sha256("peri-sandbox-session:" + key)` 取前 32 hex；否则随机生成一次。它只是状态目录/进程/锁的运行句柄，不是 workspace 业务身份；适配器不得从 workspace URI 派生，也不得用它做 workspace 查找、授权或恢复。
- macOS 临时目录 `/private/tmp/peri-<id前16位>`；Linux systemd provider 由 `PrivateTmp=yes` 提供；Linux 进程组 provider 使用 `<sandboxRoot>/home/tmp`（`TMPDIR`）与 `home/tmp/claude`（`CLAUDE_CODE_TMPDIR`）。
- lock 不写在 workspace 内，避免 Agent 误删；删除数据时在停止确认后、持锁状态下进行。

## 7. HTTP MCP（透明代理）

- 只监听 `127.0.0.1` 或 `::1`；Host 必须匹配绑定端口，Origin 为空或本机来源。
- 401（token 不匹配）、403（Host/Origin）、404（非 `/mcp`）、405（方法不允许）、413（请求 >8 MiB）、503（starting/stopping/failed）、500（内部）。
- 响应上限 33 MiB；`maxConnections=32`；`server.timeout=0`（长工具调用/长流不被 15s 空闲掐断），`headersTimeout=10s`、`requestTimeout=15s` 仍限制慢请求头/体。
- token 比较使用 `timingSafeEqual`；401 只返回 `{error:"unauthorized"}`。
- MCP handler 固定协议 `2026-07-28`，`legacy: "reject"`。外层 `capabilities`、`serverInfo`、`instructions` 从内层已连接 `Client` 镜像，不合并、不裁剪。
- 所有请求走 `fallbackRequestHandler` 原样转发；`tasks/get|update|cancel` 仅为通过 SDK custom-method 注册而显式声明 schema，仍原样转发。没有 tools 缓存、方法/参数白名单或任务 ID 改写。
- `subscriptions/listen` 在 HTTP 入口拦截，转为内层 `Client.listen()`：ack 的 `honoredFilter`、通知、任务 ID 均原样回传；只有写给宿主的 subscription id 使用宿主请求 id，内层 id 不外泄。
- Swarm 在启用空闲回收时按运行观察 `tools/call` 的任务回执、`tasks/get` 和任务状态通知。非终态任务或在途代理请求使实例保持运行；调用方停止轮询后，Swarm 在空闲扫描时使用原 owner 查询内层 provider，取消回执要等终态。任务全部结算后重新计算空闲时间。空闲回收保留同一 Bun 进程内的冷态路由，下次工具调用复用目录并创建新的 `runId`。
- 大小边界：stdio 单条 32 MiB（写侧 pendingBytes 2×）；HTTP 请求 8 MiB、响应 33 MiB；listen 单条通知 1 MiB（超限关闭订阅并记录，不截断）。
- 失败语义：内层进程退出 ⇒ pending 请求失败、实例 `failed`、新请求 503，不自动重启；内层 JSON-RPC 错误按 `code/message/data` 原样回传；`SandboxError` 映射为 `-32602/-32603`，`data.sandbox` 保留桥接错误码。

### Swarm 模板冷态 seed

私有 Bearer 路由 `POST /v1/sandboxes/{logicalEnvId}/seed` 只处理 `env_tpl_` 命名空间。v1 分 `create`、`attach`、`abort`，只有 `create` 接收文件正文与计数。网关把已校验的文件序列与 seed 摘要交给 Bun；Bun 不读对象存储，也不接收其凭据。流式 body 上限 6 MiB（不信任 `Content-Length`），重新检查 50 文件、单文件/整批各 4 MiB、ASCII 逻辑路径、canonical base64、布局和摘要。冷态预算暂定 30 秒，待实机测量。

一个管理进程独占沙箱根。受限 writer 在同根私有 staging 中写普通文件，目录 `0700`、文件 `0600`，不跟随 symlink。文件和回执全部成功后同卷 rename，再登记普通路由，不启动 SRT。`.seed-receipt.json` 位于沙箱根而非 workspace/home，不进入 SRT `allowRead`。无法确认 writer 已退出时只保留私有 staging，不发布，不从 HTTP 递归清理。

重启后 `attach` 核对预期身份和原回执，再恢复 lazy 路由，不读取或重写初始文件；丢卷或回执时显式失败。`abort` 只清理本进程确认的本次发布、目录 inode 仍一致且从未附着/启动/接收普通写入的冷态沙箱；活动、已启动或 owner 不明均拒绝。普通 DELETE 不承担预置回滚，也不删除已公开数据。

## 8. Provider

| 选择 | 平台 | 解析到的 provider | 资源限制 |
| --- | --- | --- | --- |
| `auto`（默认） | darwin | `macos-process-group` | 无 cgroup 等价硬限制 |
| `auto`（默认） | linux | `systemd-user-unit` | cgroup `MemoryMax`/`TasksMax`/`CPUQuota` |
| `systemd` | linux | `systemd-user-unit` | 同上 |
| `process-group` | linux | `linux-process-group` | 无 cgroup 硬限制（已批准取舍） |

`PERI_SANDBOX_PROVIDER` 选择 provider：`auto`（默认；darwin → `macos-process-group`，linux →
`systemd-user-unit`）、`systemd`、`process-group`。显式选择与平台不匹配、或取值未知时启动失败，
不静默回退到平台默认。

### Linux（`systemd-user-unit`）

- `systemd-run --user --pipe --wait --quiet --unit=<prefix><id>-<runId>.service`。
- Properties：`Type=exec`、`Restart=no`、`KillMode=control-group`、`OOMPolicy=continue`、`PrivateTmp=yes`、`ExecStartPre=/usr/bin/mkdir -p /tmp/claude`、`CollectMode=inactive-or-failed`、`MemoryMax`、`TasksMax`、`CPUQuota`。
- 不再有 `BindsTo=/After=` API unit；没有 daemon 可绑定。
- `stop`：`systemctl --user stop` → 等 unit inactive + cgroup `populated 0` → 超时后 `kill --signal=SIGKILL` → 再等；失败 `stop_incomplete`。
- `findActiveUnit` 只用 `systemctl list-units` 做同 id 冲突/doctor 报告，不自动 stop。

### Linux（`linux-process-group`，容器模式）

- `spawn(node|bun, [srt.cli, '--settings', policy, '--', peri, 'mcp-start', 'peri', '--capability', 'workspace', ...], { detached: true })`；不经过 systemd。
- 子进程环境不继承宿主：固定 `PATH`，只设置 `HOME`、`XDG_CONFIG_HOME`、`GIT_TEMPLATE_DIR`、`TMPDIR=<home>/tmp`、`CLAUDE_CODE_TMPDIR=<home>/tmp/claude`、`LANG=C.UTF-8`。
- `stop`：`/proc` 校验 leader 的 pgrp/启动时间/argv（含 SRT CLI 与 policy 路径）后，对进程组 SIGTERM/SIGKILL，等待组消失；没有 unit，也不依赖 procps。
- `doctor`：Linux 非 root、`srtRuntime()`、seccomp helper、`bwrap`/`socat`/`bash` 可执行、Peri hash；不检查 systemd 或 cgroup。
- 已批准的取舍：该 provider 不提供 `MemoryMax`/`TasksMax`/`CPUQuota` 等 cgroup 硬限制；它面向“一个容器承载多个 sandbox”的部署，单副本、有状态。
- 容器模式是受支持的部署方式；容器需要可用的 user namespace（实测 OrbStack 上需 `seccomp=unconfined`，不需要 `SYS_ADMIN`）。

### macOS（`macos-process-group`）

- `spawn(node, [srt.cli, '--settings', policy, '--', peri, 'mcp-start', 'peri', '--capability', 'workspace', ...], { detached: true })`。
- `stop`：`ps` 校验 leader 命令行含 SRT CLI 与 policy 路径、启动时间一致后，对进程组 SIGTERM/SIGKILL，等待组消失；随后清理 `/private/tmp/peri-*`。
- 不写 process record 文件，不做 `listOwned`/`pruneStopped`。

## 9. 崩溃与父进程退出

1. 正常 `close()`：见 §5。
2. SIGINT/SIGTERM：CLI `run` 捕获并 `close()`；库本身不劫持全局信号。
3. SIGKILL/宿主崩溃：
   - macOS / Linux 进程组：stdin 管道关闭 → Peri EOF 退出 → SRT wrapper 退出；逃逸进程组可能残留（旧限制）。
   - Linux systemd：`systemd-run --pipe` 连接 stdio；宿主死亡 → Peri EOF → unit 主进程退出 → `--collect` 卸载。若 unit 仍活，没有 registry 可对账。
4. 下次启动：陈旧 lock 按 pid 清理；Linux 发现同 id active unit → `conflict`，由人工处理；`doctor` 只报告。

不提供：`recover()`、receipt 重放、tombstone、PID 自动认领。

## 10. 风险与限制

| 风险 | 缓解 |
| --- | --- |
| 端口冲突 | 默认 port 0；显式端口 EADDRINUSE → `conflict`，不 fallback |
| 同 workspace 双写 | `.lock`（O_EXCL + pid 校验）；同 id 第二实例 conflict |
| token 泄露 | 内存/0600；日志、status、错误不含 token；Host/Origin 校验 |
| symlink/越界删除 | id 正则、realpath containment、逐级 symlink 检查、只删除受管路径 |
| backend 静默死亡 | transport close + process exit → `backend_exited`，HTTP 503；不自动重启 |
| macOS 进程组逃逸 | 文档标注为未验证，不承诺生产隔离 |
| Linux unit 残留 | `CollectMode`、`KillMode=control-group`、停后 cgroup 空确认、doctor 报告 |
| Linux 进程组无资源上限 | 已知取舍：容器模式不提供 memory/CPU/pid 硬限制；需要时改用 systemd provider 或外部配额 |

## 11. 文件布局

```
src/
  cli.ts
  index.ts
  instance/{types,options,settings,workspace,instance,start}.ts
  server/{http,mcp-handler}.ts
  swarm/{main,manager,bindings,forward,server,errors}.ts
  runtime/{provider,systemd-provider,linux-process-group-provider,mac-provider,policy,doctor,diagnostics,backend,srt}.ts
  util/timeout.ts
tests/
  *.test.ts               # 不启动真实 SRT 的单元测试
  swarm/*.test.ts         # 本地 swarm 服务（fake startSandbox）
  integration/{mac,programmatic-mac,linux,resources}.ts  # 真实环境验收
```
