# Sandbox 兼容性与分平台验证记录

> 状态：历史验收记录。以下结论适用于各节注明的构建、日期及平台。来自旧版 daemon、registry 和 control socket 的结果已作废。现行生命周期与限制见[单实例设计](https://github.com/KonghaYao/peri/blob/main/docs/design/67-sandbox-instance.md)，接入和复跑入口见 [Sandbox README](https://github.com/KonghaYao/peri/blob/main/npm-packages/peri-sandbox/README.md)。
> 除显式从仓库根运行的 Rust 命令外，下文使用 `npm-packages/peri-sandbox/` 作为原测试工作目录。
>
> Bun Swarm 服务已在本变更中移除（2026-12）；本文中的 `bun run test:swarm`、Bun 桥与相关 TypeScript 条目只作历史基线，当前实现是 Rust `peri-sandbox-service`（`peri-sandbox serve`）。

## Workspace MCP 路径约束

三个 sandbox provider 都要求支持 `peri mcp-start --confine-to-workspace` 的 Peri 二进制；
旧版不识别此开关，无法启动，不会退回非隔离模式。`startSandbox` 在 SHA-256 校验之后执行
`peri mcp-start --help` 探测；不支持时以 `unsupported_environment` 在创建目录/锁之前失败。
该开关约束 Read（含图片）、Write、Edit、Glob 和 `folder_operations` 的路径。Grep 和 Bash 不经过该解析器，仍取决于实际部署的 SRT/OS 策略。

验证基线：`a5170b1c4` 加本次改动，macOS 本地执行，未运行容器或真实 SRT provider。

| 命令 | 结果 |
| --- | --- |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-mcp-workspace` | 500 通过、0 失败、2 忽略；含默认兼容、越界拒绝与文件工具回归 |
| `bun test tests/linux-process-group-provider.test.ts tests/provider-selection.test.ts` | 10 通过、0 失败；覆盖启动参数与 provider 选择 |
| `bun run snapshot:workspace-tools:check --peri ../../target/debug/peri` | 真实 Peri 二进制列出 7 个工具；快照一致，工具 schema 未变 |

## 2026-11-28：dogfood R1 修复（Peri 能力预检、doctor、CLI、日志与状态语义）

环境：macOS 26.6.2 arm64，Node v24.18.0，Bun 1.4.3；Peri 5.5.0（`~/.peri/peri`，不支持
`--confine-to-workspace`）与仓库构建 `target/debug/peri`（支持）。发布物由包目录 `npm pack`
生成，在全新的 `/tmp` 消费者目录安装；未修改仓库其它 crate。

| 命令 | 结果 |
| --- | --- |
| `bun run check` | 通过（`tsc --noEmit`，退出 0） |
| `bun run test:vault` | **87 passed，0 failed**；随后 `vault_uds_checks_passed` |
| `bun run test:swarm` | **47 passed，0 failed** |
| `bun run test` | **102 passed，0 failed，0 skipped**（16.6 s） |
| `npm pack` + `npm install <tgz> --loglevel=info` | postinstall `{ code: 0, signal: null }`；`added 20 packages`；npm 11 同时打印 `allow-scripts` 待审查警告，但脚本实际执行 |
| `node -e '<遍历 peri-vault-patch.json>' \| shasum -a 256 -c -` | 8/8 `OK`；manifest `patchVersion: 2`，fingerprint `ab043c09...` |
| `npm install <tgz> --ignore-scripts` 后 `npm rebuild peri-sandbox --foreground-scripts` | 安装后 manifest 不存在；rebuild 打印 `{"event":"srt_vault_patch",...}`，随后 8/8 `OK` |
| `peri-sandbox --help` | 退出 0；stdout 5 行 usage，stderr 为空，无栈 |
| `peri-sandbox doctor`（Peri 5.5.0） | 退出 1；`supported:false`、`checks.environment.ok:true`、`checks.periWorkspaceConfinement.supported:false`；原字段均在 |
| `PERI_PATH=<repo>/target/debug/peri peri-sandbox doctor` | 退出 0；`supported:true`、能力探测 `true` |
| `startSandbox({ sessionKey, sandboxesRoot })`（Peri 5.5.0） | `SandboxError code=unsupported_environment`，消息含探测命令与 `--confine-to-workspace`；`sandboxes/` 事后为空，无 `.lock`/目录 |
| `startSandbox` + 官方客户端 `versionNegotiation:{mode:"auto"}`（`target/debug/peri`） | `state:"ready"`；协商 `2026-07-28`；列出 Read/Write/Edit/Glob/Grep/`folder_operations`/Bash；`Bash pwd` 位于 workspace；stdout 只有宿主 JSON，stderr 有 2 行 `mcp_request` |
| README 的原始 HTTP `tools/call`（同上构建） | 200；带 `MCP-Protocol-Version`/`Mcp-Method`/`Mcp-Name`/`_meta` 时 `Bash` 返回 `raw-mcp-ok` 且 `pwd` 位于 workspace；stderr 有 1 行 `mcp_request` |
| 同一实例 `close()` 后 `status()` | `state:"closed"`、`endpointActive:false`，`mcpUrl` 保留为历史值；再次 `close({deleteData:true})` 后目录为空 |
| `probePeriCapabilities(<repo>/target/debug/peri)` | `supported:true`；该 Peri 的 `mcp-start --help` 同样退出 1，但帮助中确有 `--confine-to-workspace` 选项行 |
| README 的能力验证 grep | 5.5.0 无输出、退出 1；`target/debug/peri` 输出选项行、退出 0 |

新增回归覆盖：

- 能力探测：帮助退出 0/1 都接受选项行；拒绝仅在其他选项描述中出现该 flag 的假阳性；clap 拒绝与缺失二进制都有可操作原因。
- 启动：不支持能力的 Peri 在创建 `<sandboxRoot>` 之前失败，provider 从未启动。
- CLI：`--help`/`-h`/`help` 退出 0 且无栈；未知命令清晰报错；`doctor` 对同一不兼容 Peri 输出 `supported:false` 并保留旧 JSON 字段。
- 日志：MCP 请求事件只写 stderr，stdout 不出现 `mcp_request`。
- 状态：`close()` 后 `status()` 的 `state:closed`、`endpointActive:false`，旧 `mcpUrl`/pid/路径仅作历史值。

## 2026-12-01：dogfood R2 复验（发布 tarball）

环境同上（macOS 26.6.2 arm64，Node v24.18.0，Bun 1.4.3）；全新临时项目安装
`peri-sandbox-0.1.0.tgz`（SHA-256 `443a21d9...`），由独立 agent 用同一份 README 复验。
Peri 使用仓库构建 `target/debug/peri`（`0.2.0`，SHA-256 `2a857d27...`，支持
`--confine-to-workspace`），失败路径使用 Peri 5.5.0。

| 重放项 | 结果 |
| --- | --- |
| 安装 + postinstall | PASS：`added 20 packages in 787ms`；postinstall `{code:0}`；8/8 补丁 hash `OK`；`--ignore-scripts` 后 `npm rebuild` 可恢复且幂等 |
| 启动与字段 | PASS：`ready` 389ms；`status()` 在 ready 时 `endpointActive:true`、closed 时 `false`；workspace/sandboxRoot 均 0700；settings 路线可启动 |
| 鉴权与 MCP | PASS：无/错 token 401；正确 token 原始 HTTP `Bash pwd` 200；官方客户端 auto 协商列出 7 工具并完成 Write/Read；legacy `initialize` 被拒 |
| 持久化与删除 | PASS：同 `sessionKey` 重启同 id、新 runId/URL，文件保留；`deleteData` 后目录消失、`status()` closed/false |
| Peri 5.5.0 失败路径 | PASS：`unsupported_environment` 含探测命令与升级建议；`sb55/` 为空，无 `.lock`/进程残留 |
| `doctor` / `--help` | PASS：`--help` 退出 0、5 行、stderr 空；5.5.0 `doctor` 退出 1 且 JSON 完整；支持构建退出 0 |

复验新增的两个文档缺口（已更新 README，未再开第三轮 persona）：

- `initSettings()`/`init` 要求 settings 父目录为 0700；父目录 0755 时以
  `unsupported_environment` 失败，并已创建空的 `sandboxes/`（不回滚）。
- `Bash` 非零退出的 `isError` 随 Peri 构建而定：5.5.0 为 `false`，
  `target/debug/peri` `0.2.0` 为 `true`（`status:"failed"`）；`exit_code` 始终在文本与 `_meta`。

## 2026-10-27：MCP 透明代理（capabilities / resources / skills / 通知）

环境：Apple Silicon macOS，Node `v24.18.0`，Bun `1.4.3`，`@anthropic-ai/sandbox-runtime` `0.0.81`，真实 Peri `~/.peri/peri`（4.4.1）。

| 命令 | 结果 |
| --- | --- |
| `bun install` | 成功；SDK patch 重新应用到 `SubscriptionFilterSchema.passthrough()` 与自定义方法缺省 `resultType` 容错 |
| `bun run format:check` | 通过 |
| `bun run check` | 通过 |
| `bun run test` | **61/61 passed，0 failed** |
| `npm run test:mac:programmatic` | 通过：start、同 id `conflict`、占用端口 `conflict`、重复 close、`deleteData` |
| `node dist/tests/integration/mac.js <tmp-settings>` | 通过：7 个工具；外层 discover 镜像 `resources`/`resources.subscribe`/skills/tasks 扩展；`skills/list` 看到项目技能；`resources/list\|read` 可读技能；宿主 `$HOME/.claude/skills` 的 host-only 技能不可见；宿主临时文件 `Read`/`Bash cat` 均被 SRT 拒绝；token 401、同 workspace 重启保留 |

真实 macOS 验收的负向补充：默认 profile 的 `runtimeReadPaths` 包含 `/etc`，因此 `/etc/passwd` **可读**（已断言为可读事实）；越界负向改用 `tmpdir()` 下的宿主专用文件。这与旧计划中「`/etc/passwd` 读取失败」的预期不同，未修改默认 profile。

### 宿主 Rust

| 命令 | 结果 |
| --- | --- |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-middlewares --lib` | 1839 passed；3 failed（`plugin::marketplace::tests::test_fetch_url_cache_fallback`、`subagent::tool::tests::invoke_test::test_skill_preload_registered`、`subagent::tool::tests::integration_v2_test::test_p0_2_background_defined_skill_preload_once_after_parent_cancel`）。三者已在**同 HEAD 的 stash 基线**复现，与本轮改动无关 |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-acp --lib` | **1086 passed，0 failed，1 ignored** |
| `bash scripts/check-changed.sh` | 通过（changed-crate `cargo check --locked`） |
| `bash scripts/verify-async.sh start && read` | 通过：全量 `check --workspace --all-targets` + `clippy -D warnings`；最终回执见 `target/verify-receipts/latest.json` |

## 2026-10-27：单实例迁移基线

环境：Apple Silicon macOS，Node `v24.18.0`，Bun `1.4.3`，`@anthropic-ai/sandbox-runtime` `0.0.81`。

| 命令 | 结果 |
| --- | --- |
| `bun install` | 成功；`better-sqlite3` 已从依赖树移除 |
| `bun run format:check` | 通过 |
| `bun run check` | 通过 |
| `bun run build` | 通过 |
| `bun run test`（`node --test dist/tests/*.test.js`） | **43/43 passed，0 failed，0 skipped** |

单元测试覆盖：settings init/load/hash、workspace 目录与锁、token 内存/文件、deleteData 与 symlink 拒绝、policy/transient unit 属性、cgroup 探针、diagnostics 轮转、PeriBackend 限流/Tasks 映射、HTTP codec，以及用 fake provider/backend 的实例生命周期（start/close 幂等、deleteData、同 id conflict、backend 退出、启动超时、abort、端口冲突、`stop_incomplete` 重试、symlinked root canonicalization）。

### macOS 真实 SRT/MCP（已执行）

使用真实 Peri 4.3.2 + SRT 0.0.81，全部写入临时目录（不使用 `~/.peri-sandbox`）：

| 命令 | 结果 |
| --- | --- |
| `npm run test:mac:programmatic` | 通过：start、同 id `conflict`、占用端口 `conflict`、重复 close、`deleteData` |
| `node dist/src/cli.js init --settings <tmp>` + `node dist/tests/integration/mac.js <tmp>` | 通过：7 个工具、Write/Read/Bash、未授权 401、关闭后同 workspace 重启 |
| 自定义程序化脚本（临时 settings） | 通过：Bearer MCP、`Bash pwd` 位于 workspace、文件跨重启保留、新 runId/新 URL、`deleteData` 删除目录与 `/private/tmp/peri-*` |

补充验证：以未 realpath 的 `/var/folders/...` 作为 `sandboxesRoot` 时，实例路径被 canonicalize 为 `/private/var/...`，启动与 MCP 调用成功。运行后未发现残留 Peri/SRT 进程。

未验证：进程组逃逸、宿主 SIGKILL 后的 macOS 残留、真实 ChatManager 端到端会话。

### 未在本机执行

| 项目 | 原因 | 状态 |
| --- | --- | --- |
| `scripts/macos-acceptance.sh`（OrbStack Ubuntu 24.04 VM） | 本轮未启动 VM | **未验证**：Linux cgroup、`systemd-run`、真实 SRT/seccomp、SIGKILL 清理、resources 验收均需在 VM 内重跑 |
| npm pack / 独立消费者安装 | 当时未重跑 | **未验证（已于 2026-11-28 补验，见上）** |

Linux 侧需要手工确认：`run` 前台启动后 Ctrl+C 无残留；`kill -9` 宿主后 `systemctl --user list-units 'peri-sbx-*'` 无 active unit 且 cgroup 为空；同 sandboxId 第二实例 `conflict`；不同 id 可并行；显式端口占用 `conflict`；`close({deleteData:true})` 后目录不存在。

## 单实例迁移当时核对的保证

| 能力 | 说明 |
| --- | --- |
| workspace/home 持久 | `close()` 保留；只有 `deleteData` 删除 |
| SRT 路径/网络策略 | 每次启动重新生成 `policy.json`；`denyRead: ["/"]`，allowRead 仅运行时路径（`runtimeReadPaths`、SRT 包目录、Peri 可执行文件本身）+ workspace/home/tmp；Peri 父目录只由调用方显式 opt-in 进入本次 profile |
| 单 workspace 单写者 | `<sandboxRoot>/.lock`（O_EXCL + pid 存活校验） |
| HTTP 鉴权 | 每实例 token；`timingSafeEqual`；Host/Origin 校验；该迁移基线记录的请求 1 MiB / 响应 8 MiB（现行上限见单实例设计） |
| Linux cgroup 限制 | transient unit 保留 `MemoryMax`/`TasksMax`/`CPUQuota`/`PrivateTmp` |
| PeriBackend Tasks 映射与限流 | 每个实例独立 runId；旧 task 在新实例中不可用 |
| 停止确认 | Linux 等 cgroup 空；macOS 等进程组消失 |

## 单实例迁移当时移除的行为

| 旧能力 | 现状 |
| --- | --- |
| 稳定 MCP URL | 默认 ephemeral port；重启后重新取 `mcpUrl` |
| 崩溃后自动恢复/对账 | 无 daemon、无 registry、无 tombstone |
| 请求幂等回执 | 无 requestId 去重；由宿主负责 |
| 全局 `list` / `maxSandboxes` | 无 API；由宿主控制并发 |
| token 文件共享 | 默认内存 token；`tokenFile` 必须位于 `<sandboxRoot>` |

## 超出本包范围（由 Peri 发布版决定）

以下行为不属于 `peri-sandbox` 的验收或修复范围；包只做透明转发或按实际能力选择协议：

| 行为 | 证据与理由 |
| --- | --- |
| MCP 只接受 `2026-07-28`、legacy `initialize` 返回 `-32022` | 由 Peri MCP server 决定；包固定同一版本并转发能力/错误，不模拟 legacy |
| `Read` 的 `file_path` schema 写 “Absolute file path.” | 来自 Peri 的工具定义；包不改写工具 schema |
| `Bash` 非零退出的 `isError` | 随 Peri 构建而定：5.5.0 为 `false`，本仓库构建 `0.2.0` 为 `true`（`status:"failed"`）；包保持透明桥语义，退出码在文本/`_meta`，调用方应以 `exit_code` 为准 |

需要改变这些语义时应在 Peri 侧升级或调整，不能通过修改代理层伪造。
