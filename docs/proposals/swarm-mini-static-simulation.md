# Mini 单机运行静态模拟

> 引用基线：origin/main `96ac607e9`（PR #765 合入后）。本文件已 rebase 到该 commit，并按其代码刷新引用行号。

> 状态：静态模拟记录，未启动任何服务。日期：2026-12-13。
> 口径：本任务未运行任何步骤。除「未验证 / 需改动」外，结论一律写「静态可通 / 未运行」；代码路径不是运行证据。
> 来源：由 explorer 产出并经独立 PASS；本文件只整理，不重写表格结论。
> 说明：`DeploymentCapabilityProfile::MiniFull` 目前只存在于提案，Rust 代码无命中；凡依赖该 profile 的行，证据等级为「静态推断（profile 未实现）」，不能标「代码 / 一致」。文中引用的 `.peri/plans/` 记录是工作区证据，不随本 PR 提交。

### 表 A：启动链路

> 全表统一口径：本任务未运行任何步骤。除「未验证/需改动」外，结论一律写「静态可通 / 未运行」，不把代码路径当成运行证据。

| # | 步骤 | 命令 / 入口 | 依赖 | 当前代码 / 脚本证据 | 失败模式 | 结论 |
|---|---|---|---|---|---|---|
| 1 | 安装 pgx | `cd deploy/peri-swarm-mini && mise install --locked github:usecontextlayer/pgx` | mise、GitHub | `deploy/peri-swarm-mini/mise.toml:1-3`、`mise.lock:5-8`、`README.md:22-24` | 无网络、GitHub 限流、平台无发行资产 | 静态可通 / 未运行 |
| 2 | pgx 首启（有缓存/预置） | `pgx start --data-dir "$PERI_MINI_DATA/pg" --host 127.0.0.1 --port 5432` | 匹配的 PG 安装目录；无匹配缓存时才联网 | `entrypoint.sh:117-141`；核验报告 `verification-report-task-01a26b29-pgx.md:414-420`（预置完整目录可离线） | 无匹配缓存时仍需 GitHub；`GLIBC_2.36 not found`；缺 `libssl.so.3`；复用 PG17 数据目录 | 未验证（macOS arm64 有测试机记录；Linux 目标发行版与 Mini 路径未验收） |
| 3 | pgx 预置（离线） | 预置完整 `~/.theseus/postgresql/18.7.0` 后 `pgx start` | 完整 PG 目录；0.3.0 无 cache-dir/mirror/offline 参数 | 核验报告 `:414-420`、`:137-168` | 目录不完整或不匹配 `=18` 时仍会联网下载 | 未验证（仅测试机缓存复用记录，Mini 路径未验收） |
| 4 | 建两库 | entrypoint 的 psql 循环；或 README 手工 psql | pgx 已 running、psql 二进制 | `entrypoint.sh:160-188`、`README.md:47-55` | `psql not found`、权限不足；两库同名稍后被网关拒绝 | 静态可通 / 未运行 |
| 5 | 启动 Sandbox | `peri-sandbox serve`；裸跑可加 `--disabled-srt` | `PERI_SWARM_BUN_TOKEN`、8081；默认 Linux 走 SRT（内嵌回退，`doctor` 检查 bwrap/socat/bash/rg）；macOS 用 sandbox-exec | `peri-sandbox-service/src/main.rs:229-247`、`config.rs:15-30`、`config.rs:87-103`、`auth.rs:20-28`、`lifecycle/provider.rs:130-132`、`doctor.rs:479` | token 缺失或含空白；默认 SRT 依赖缺失；`--disabled-srt` 走 `direct`，不需要 SRT；端口占用；非 loopback 未 opt-in | 静态可通 / 未运行；Linux 默认 SRT，可 `--disabled-srt` 降级 direct；macOS 用 sandbox-exec |
| 6 | 启动网关 | `peri-swarm --mini`（或 `--no-default-features` 构建） | 两套 PostgreSQL DSN、API key、machine UUID、绝对 workspace root、settings/provider | `peri-swarm/src/bootstrap/cli.rs:66-95`、`bootstrap.rs:395-470`、`bootstrap/launch.rs:101-167` | 缺 env、同库、provider 不可解析、DB 不可达、迁移失败、第二实例进程锁 | 静态可通 / 未运行 |
| 7 | 健康检查 | `GET http://127.0.0.1:8080/healthz` | 监听成功 | `peri-swarm/src/http/mod.rs:408-413`（`/healthz` 在 Bearer 门之外） | 绑定失败、端口占用 | 静态可通 / 未运行 |
| 8 | 创建 `type=none` 会话 | `POST /v1/agents/sessions`，`environment.type=none` | 无 Sandbox；`cwd` 绝对且存在（或自动创建） | `http/request/session.rs:129-166`、`actor/service/host.rs:409-411`、`domain/workspace.rs:26-33` | cwd 非绝对/非 UTF-8/不可创建 | 静态可通 / 未运行（当前无 builtin workspace 工具） |
| 9 | 创建 `openai_hosted` 会话 | `environment.type=openai_hosted` | Sandbox base URL + token、Sandbox ready、MCP URL 对齐 | `actor/service/host.rs:433-444`、`docs/design/63-swarm-environments.md:24`、`docker-compose.yml:68-75` | 未配置/未就绪返回 503；URL 不匹配 | 静态可通 / 未运行 |
| 10 | 一次 turn | 发送输入并读 items/SSE | provider、ACP host 启动 | `host_open.rs:81-110`、`:199-212`、`actor/runtime.rs:335-342` | `ProviderUnavailable`；host 打开失败 | 静态可通 / 未运行（无运行时证据） |
| 11 | 空闲退役 / 回收 | `PERI_SWARM_SESSION_IDLE_SECS`（默认 300） | 单调时钟、状态库 | `peri-swarm/src/config.rs:329-338`、`bootstrap/modes.rs:192-209`、`:241-248`；Sandbox 默认 30 分钟 `peri-sandbox-service/src/config.rs:18-19` | host 关闭后 cron 停摆；重启把 open turn 置 failed | 静态可通 / 未运行 |
| 12 | 一键 supervisor | `mise run mini up/status/logs/down` | 新脚本 + 进程管理 | 根 `mise.toml` 无 `mini` 任务；`deploy/peri-swarm-mini/mise.toml:1-3` 只有 tool | 命令不存在 | 需改动 |

### 表 B：能力一致性

> `DeploymentCapabilityProfile::MiniFull` 目前只存在于提案，Rust 代码无命中。凡依赖该 profile 的行，证据等级为「静态推断（profile 未实现）」，不能标「代码/一致」。
> `host_capabilities.rs:366-368` 是 `assemble_server_config` 的默认能力入口；workspace 的 `SandboxHttpProxy` 声明在 `v5.rs:366-368`。

| 能力 | Peri TUI 默认装配 | MiniFull 方案装配 | 是否一致 | 证据 | 证据等级 |
|---|---|---|---|---|---|
| workspace 文件工具与 shell | builtin local，作用于 TUI cwd | `type=none`：builtin local（每会话 cwd）；hosted：Sandbox `workspace` MCP | 条件一致：hosted 执行位置不同，工具实现同源 | `peri-tui/src/launch.rs:179`、`:194-195`；`host_capabilities.rs:366-368`（默认能力入口）；`dispatch.rs:342`；`v5.rs:322`、`:366-368`；`mcp_start.rs:1-8`（worker 复用 `standalone`）；`builtin_registry.rs:527-555` | 代码（装配）；hosted 运行时未验 |
| web | InProcess，部署门开 | 同 | 静态推断一致 | `v5.rs:381`、`:290`；`host_open.rs:182` | 静态推断（profile 未实现） |
| artifact | InProcess，部署门开 | 同 | 静态推断一致 | `v5.rs:405`；`host_open.rs:182` | 静态推断（profile 未实现） |
| cron | InProcess + `drive_cron_tick=true` | 门开 + `drive_cron_tick=true` | 门静态一致；运行时存在不一致风险：300s 空闲退役会关 host | `launch.rs:201`；`host_open.rs:169`、`:184`；`peri-swarm/src/config.rs:329-338`；`modes.rs:192-209` | 代码（门）；运行时未验 |
| monitor | InProcess，部署门开 | 同 | 静态推断一致 | `v5.rs:448`；`host_open.rs:182` | 静态推断（profile 未实现） |
| workflow | InProcess，部署门开；依赖 sidecar/缓存 | 同 | 静态推断一致；Mini 镜像未带 sidecar，实际可用性未验证 | `v5.rs:472`；`host_open.rs:182`；`deploy/peri-swarm-mini/Dockerfile:77-79` | 静态推断（profile 未实现）+ 未验证 |
| plugins | `plugins=true` | `plugins=true` | 静态推断一致 | `host_capabilities.rs:57-65`、`:81-83`；`session_environment.rs:327-331` | 静态推断（profile 未实现） |
| stdio MCP | `stdio_mcp=true` | `stdio_mcp=true` | 静态推断一致 | `host_capabilities.rs:84-86`；`host_open.rs:183` | 静态推断（profile 未实现） |
| settings hooks | `settings_hooks=true` | `settings_hooks=true` | 静态推断一致 | `host_capabilities.rs:87-89`；`host_open.rs:186` | 静态推断（profile 未实现） |
| skills | `ChainSlot::Skills` + workspace 技能目录 | 同；技能目录由 builtin workspace 的 MCP registry 投影 | 静态推断一致；若裁决 11 关闭 `workspace`，`type=none` 技能目录为空 | `owners.rs:82`；`assembly/mcp.rs:12-15`；`assembly/prompt.rs:24-36`；`host_open.rs:182` | 静态推断（profile 未实现） |
| SubAgent | `ChainSlot::SubAgent` 在 `ALL` | 同 | 装配一致；端到端未验 | `owners.rs:91`；`peri-agent/src/session/factory.rs:26-28` | 代码（链上存在）；运行时未验 |
| Todo / Goal | `ChainSlot::Todo`、`Goal` 在 `ALL`；coordinator flag 决定 Todo/Coordinator | 同 | 装配一致；端到端未验 | `owners.rs:87`、`:96`；`frozen.rs:277-286` | 代码（链上存在）；运行时未验 |
| ToolSearch / 外部 MCP | `ToolSearch` 在 `ALL` + 索引；外部 MCP 来自 `.mcp.json`/stdio | 同；另可经请求 `mcp_tools` 注入 | 装配一致；stdio/外部 MCP 运行时未验 | `host_capabilities.rs:745-746`；`owners.rs:95`；`actor/runtime.rs:335-342` | 代码（装配）；运行时未验 |
| Permission | `Bypass`；Swarm 处理 `session/request_permission` | 同 | 一致 | `peri-tui/src/launch.rs:55-68`；`host_open.rs:146-150`；`actor/runtime.rs:896` | 代码 |
| AskUserQuestion | `ChainSlot::AskUser` 在链上 | 同链位，但 Swarm 无 `elicitation/create` 处理 | 不一致：Swarm 未支持 | `ask_user_tool.rs:147-150`；`transport_broker.rs:331-333`；`actor/runtime.rs:896`、`:936-939`；`peri-swarm/src` 无 `elicitation/create` 命中 | 代码（失败路径可推断）；运行时未验 |
| coordinator / kanban | beta 默认关 → 显式关 kanban；开启时看板根为会话级 `workspace.root` | 同；方案建议默认关 | 默认一致；方案 §3.4 对看板根的描述需修正 | `frozen.rs:283-286`；`session_lifecycle_dispatch.rs:303`；`session_environment.rs:416`；`host_capabilities.rs:575-576`；`discovery.rs:429-437`、`:450-456`；`dispatch.rs:333-334` | 代码 |
| session 持久化与 resume | 默认 SQLite，可用 `--session-store` 指向 PostgreSQL | PostgreSQL 会话库；启动结算 open turn；`session/load` 复用原 session id | 存储后端可配置差异，不改变工具面 | `peri-tui/src/startup.rs:98`、`:101-103`、`:553`；`bootstrap.rs:577-589`；`host_open.rs:118-144`；`actor/runtime.rs:321-333` | 代码（路径）；运行时未验 |
| 模型 / provider 与 API key | provider 由本地配置解析；模型可交互选择；无网关 Bearer | 同一 `LlmProvider`；部署可固定 model；网关 Bearer 鉴权 | 部分一致（模型选择与鉴权不同，不是工具能力差异） | `host_open.rs:81-110`；`actor/service/configuration.rs:24-26`；`bootstrap.rs:464`；`config.rs:86-97` | 代码 |

### 结论

1. 单机条件性静态可通，尚无运行时证据，且不是 MiniFull。三个阻塞：能力 profile 未实现；pgx 宿主兼容与离线路径未验收；一键编排与镜像 smoke 缺失。
2. 方案已覆盖但仅静态推断：web/artifact/monitor/workflow、plugins/settings hooks/stdio MCP、cron 门与 tick、type=none workspace、hosted workspace。
3. 方案需修订：kanban 根（会话级 workspace.root）、skills 与 workspace 耦合、AskUser 未支持、删除「kanban 随 builtin_mcp 自动打开」。
4. 必须运行时验收：pgx 目标发行版启动、完全离线首启、网关镜像 smoke、workflow sidecar、hosted 恢复、type=none 落点、AskUser 失败形状、plugins/settings hooks/stdio MCP、PostgreSQL session/load、cron 与 300s 退役、kanban 跨会话可见性。
