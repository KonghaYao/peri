# Mini 单机统一运行模式实施方案

> 引用基线：origin/main `96ac607e9`（PR #765 合入后）。本提案已 rebase 到该 commit，并按其代码刷新引用行号与现状判断。

> 状态：提案，待裁决。日期：2026-12-13。
> 范围：`peri-swarm` 的 Mini 部署形态、`deploy/peri-swarm-mini/`、mise 编排、能力 profile、PostgreSQL 与 Sandbox 依赖、验收口径。
> 交付边界：本提案 PR 只新增 `docs/proposals/` 下的提案与审计整理，不修改代码、不修改现有权威文档、不实现功能。文中标「设计判断」的结论没有直接代码证据，需要裁决或后续运行时验证。
> 标注约定：正文引用 `path:line` 的现状事实有代码或文档依据；profile 形状、编排方式、推荐与验收门槛属于设计判断，不冒充已实现。
> 路径：本文放在 `docs/proposals/`，因为 `docs/design/` 只接受顶层 `NN-slug.md` 且必须从 `docs/design/README.md` 可达（`scripts/check-feature-catalog.py:316-341`）。本修订已运行 `mise run check:docs`，通过。
> 配套材料：`swarm-mini-static-simulation.md`（启动链路与能力一致性静态模拟）、`swarm-mini-doc-conflicts.md`（P0/P1/P2 冲突总表）。
> 审计输入：`.peri/plans/audit-swarm-mini-docs.md`；pgx 核验：`.peri/plans/verification-report-task-01a26b29-pgx.md`；独立核验报告：`.peri/plans/verification-swarm-mini-unified-mode.md`（工作区记录，未提交）。本文只引用编号与仓库证据，不复制全文。

## 0. 结论

1. 本方案建议 Mini 定位为 Swarm 的单机部署形态，而不是裁剪版开发环境。统一的是同一 Peri Agent、同一能力注册表、同一会话与工具语义；不同的是调度器、环境绑定和部署编排。该定位本身是待裁决项 1，正文不把它当作已裁决事实。
2. 本方案建议能力差异只放在一个 `DeploymentCapabilityProfile` 装配点：Mini 的部署能力门全开，Cluster 保持严格闭包。不改 `HostCapabilities::default()`，不新增环境变量，不做会话级能力开关。
3. builtin workspace 使用会话 `cwd`（`peri-middlewares/src/mcp/builtin/dispatch.rs:342`）；kanban 看板根是**会话级** `workspace.root`（`peri-acp/src/host/assemble/host_capabilities.rs:213-214` 的注释），由 `prepared.workspace_root = Some(workspace.root)`（`peri-acp/src/host/requests/session_lifecycle/session_lifecycle_dispatch.rs:303`）经 `peri-acp/src/host/workspace/session_environment.rs:416` 注入 `BuiltinInstanceContext`（`peri-acp/src/host/assemble/host_capabilities.rs:575-576`）。`workspace.root` 来自 discovery：Git 顶层，否则 `cwd`（`peri-resources/src/sessions/discovery.rs:429-437`、`:450-456`）；顶层 `peri-swarm/src/actor/runtime/host_open.rs:165` 与 `peri-tui/src/launch.rs:195` 的 `None` 只表示无会话默认。默认 `type=none` 会话的 `cwd` 是 `<PERI_SWARM_WORKSPACE_ROOT>/<logicalId>`（`peri-swarm/src/http/request/session.rs:155-166`），因此 builtin workspace 默认按会话隔离，不需要新绑定。Hosted 会话由 Sandbox `workspace` MCP 提供；存在远端 workspace 时 builtin overlay 会剔除 builtin workspace（`peri-middlewares/src/mcp/builtin/builtin_registry.rs:539-556`）。
4. 部署编排补一个 mise 前台 supervisor：pgx → 建两库 → sandbox → gateway → 健康检查。在线首启与离线预置分别声明，不把未验证路径写成已支持。
5. 文档先修 P0/P1，再进入实现。本轮只新增/移动本文；P0/P1/P2 的改法见 §8，不在本 PR 执行。

## 1. 目标与边界

### 1.1 统一运行模式的定义

统一运行模式指：Mini 与 Cluster 运行同一份会话执行代码，能力集合、工具语义、持久化契约和错误口径相同。唯一可替换的运行时组件是会话调度器；Mini 用进程内本地目录，Cluster 用 Rivet actor。这个边界已由 `docs/design/65-swarm-session-scheduling.md:5` 和 `:9-19` 规定。本方案把它作为目标定义；Mini 是否定位为单机生产形态，见待裁决项 1。

Mini 自己负责：

1. 单进程、单机、进程内并发；不安装或启动 Rivet（`docs/design/65-swarm-session-scheduling.md:17`）。
2. 本机 ACP Host 与本地空闲退役；Mini 的退出和启动扫描见 `deploy/peri-swarm-mini/README.md:76-92`。
3. pgx 提供的本机 PostgreSQL 双库；默认本机 `peri-sandbox`。
4. 单实例进程锁，拒绝两个 Mini 共用同一状态库（`peri-swarm/src/store/postgres/process_lock.rs:76-83`）。

仍然由 Cluster/Rivet 负责：

1. actor 放置、按 `logicalId` 路由、`keep_awake`、休眠和唤醒。
2. 多副本、跨机在途接管、生产入口 TLS/LB、多租户隔离。
3. `queued` / `waiting` 排队；网关不提供 OpenAI `multi_agent` 外部编排。

Mini 不实现上述能力，也不应把它们写成 Mini 的验收项。

### 1.2 Mini 属于什么

在本方案中，Mini 属于 Swarm 的部署形态，与 TUI 形态无关。Mini 和 Cluster 都通过进程内 ACP Host 调用同一个 Peri Agent（`docs/design/60-swarm-host.md:5`）；Mini 入口见 `peri-swarm/src/bootstrap/mini.rs:1-10`，两种模式共用 `peri-swarm/src/actor/runtime/host_open.rs:1` 的宿主装配。

因此本方案不设计 TUI 改造，也不新增第二套 Agent 规则、能力注册表或工具路由。

现行文档把 Mini 定位为「单机开发和本地验证」（`deploy/peri-swarm-mini/README.md:3`；`docs/design/65-swarm-session-scheduling.md:3`；`docs/design/60-swarm-host.md:9-10`），与本方向不同。是否把 Mini 改成单机生产形态，是第 9 节待裁决项 1；本文不先改这些文档。

### 1.3 明确不做

1. 不修改 `HostCapabilities::default()` 的「全开」语义；Cluster 仍显式传全闭。
2. 不新增按能力拆分的环境变量或会话级开关；Mini/Cluster 的差异只由部署模式决定。
3. 不在本阶段恢复内嵌 pgx，不在 Mini Compose 中新增 Vault，不引入 `pg_search`/BM25。
4. 不把 Mini 做成多进程、选主或水平扩容形态。
5. 不建议改写历史验收文档的正文；加横幅、回填或归档见待裁决项 8。
6. 不在本提案 PR 中修改任何现有文档或代码。

## 2. 现状取证

### 2.1 宿主装配

| 事实 | 证据 |
| --- | --- |
| Mini 与 Cluster 共用同一个 in-process ACP Host 装配，能力位目前固定全闭 | `peri-swarm/src/actor/runtime/host_open.rs:181-187`；模块说明见 `peri-swarm/src/actor/runtime.rs:9-12` |
| `bare` 固定 `false`，`workspace_root` 为 `None`（顶层无会话默认；会话级 root 由 `session/new` 注入），`drive_cron_tick` 为 `false` | `peri-swarm/src/actor/runtime/host_open.rs:164-169`；`peri-acp/src/host/requests/session_lifecycle/session_lifecycle_dispatch.rs:303`；`peri-acp/src/host/workspace/session_environment.rs:416` |
| 会话权限模式已是 `Bypass`；只有声明过的 MCP 绑定进入审批通道 | `peri-swarm/src/actor/runtime/host_open.rs:146-150` |
| `HostCapabilities` 默认全开，TUI 使用默认值 | `peri-acp/src/host/assemble/host_capabilities.rs:49-67`；`peri-acp/src/host/assemble/host_capabilities.rs:366-368` |
| `frozen_closures` 把部署关闭位转成 v5 能力名；stdio/settings hooks/插件有独立关闭键 | `peri-acp/src/host/assemble/host_capabilities.rs:74-91` |
| 部署能力在会话准备期与冻结策略取交集 | `peri-acp/src/host/prepared_session_inputs.rs:212-219`；`peri-acp/src/host/workspace/session_environment.rs:323-325` |
| v5 能力声明与执行绑定是唯一注册表 | `peri-acp-types/src/builtin_mcp/v5.rs:59-75`；能力表从 `:320` 开始 |
| Workspace 声明为 `SandboxHttpProxy`；上游代理模块存在但未接入默认装配 | `peri-acp-types/src/builtin_mcp/v5.rs:366-369`；`peri-middlewares/src/mcp/upstream_proxy.rs:1-15`；`peri-middlewares/src/mcp/builtin/router.rs:219-228` |
| builtin workspace 用会话 `cwd`；kanban 看板根是会话级 `workspace.root`（Git 顶层或 cwd） | `peri-middlewares/src/mcp/builtin/dispatch.rs:342`；`peri-acp/src/host/assemble/host_capabilities.rs:213-214`；`peri-resources/src/sessions/discovery.rs:429-437`、`:450-456` |

### 2.2 部署与依赖

| 事实 | 证据 |
| --- | --- |
| Mini 需要两个不同 PostgreSQL 库；同实例允许，同库拒绝 | `peri-swarm/src/bootstrap.rs:415-427`；`peri-swarm/src/config.rs:455-490` |
| 测试确认「同实例不同库」是支持路径 | `peri-swarm/src/bootstrap_test.rs:48-50`、`:581-591` |
| 状态库 schema 当前为 v4 | `peri-swarm/src/store/postgres/schema.rs:25`、`:359`、`:414-417` |
| pgx 固定为 0.3.0，二进制不含 PostgreSQL | `deploy/peri-swarm-mini/mise.lock:5-8`；`deploy/peri-swarm-mini/README.md:22-29` |
| 首次启动由 pgx 下载 PostgreSQL 18；两库由 entrypoint 的 psql 循环创建 | `deploy/peri-swarm-mini/entrypoint.sh:117-188` |
| 当前没有 Mini 一键 mise task | 根 `mise.toml` 的任务清单；`deploy/peri-swarm-mini/mise.toml:1-3` 只有 tool |
| Compose 需要预先准备 `.env` 和 `config/settings.json` secret | `deploy/peri-swarm-mini/docker-compose.yml:21-42`；`deploy/peri-swarm-mini/entrypoint.sh:23-37` |
| 网关镜像只构建 amd64，且没有网关启动 smoke | `.github/workflows/release-mini-image.yml:10-12`、`:83-100`、`:166-173` |
| API key 代码只拒绝空串，文档声称至少 16 字节 | `peri-swarm/src/config.rs:86-97`；`deploy/peri-swarm-mini/.env.example:6` |
| Sandbox token 要求非空且无空白 | `peri-sandbox-service/src/auth.rs:20-28` |
| pgx 0.3.0 的 npm 元数据声明 `glibcMinimum = 2.35`；PG 18.7 完整栈实测曾报 `GLIBC_2.36 not found`（`.peri/plans/verification-report-task-01a26b29-pgx.md:255-261`） | 外部事实与核验记录；目标发行版仍需实际 `pgx start` 验证 |

### 2.3 Sandbox 与环境

| 事实 | 证据 |
| --- | --- |
| `type=none` 从不联系 Sandbox；`openai_hosted` 要求 Sandbox 服务 | `peri-swarm/src/actor/service/host.rs:397-411`、`:433-444` |
| 当前 `type=none` 没有 builtin workspace，来源是部署位 `builtin_mcp=false`，不是权威设计条文 | `peri-swarm/src/actor/runtime/host_open.rs:182`；`docs/reference/swarm-agent-integration.md:829-831` |
| Hosted 的内部 server 名固定为 `workspace`；ready 条件要求 MCP URL 与配置地址吻合 | `docs/design/63-swarm-environments.md:24` |
| Sandbox 登记的工作区固定在 `<sandboxesRoot>/<sandboxId>/workspace`，v1 没有外部路径字段 | `peri-sandbox-service/src/v1/registry.rs:146-183` |
| Vault 只在 Linux cgroup v2 裸机范围验证；生产开关未开放 | `docs/design/68-sandbox-vault-runtime.md:3`、`:14-20`；`peri-swarm/README.md:337`、`:341` |
| 当前 Mini Compose 没有 Vault 配置 | `deploy/peri-swarm-mini/docker-compose.yml:16-101` |

## 3. 能力 profile

### 3.1 只复用现有 seam

能力 profile 不是新控制链，它只做三件事：

1. 决定 `HostCapabilities` 的五个部署位。
2. 决定 `HostAssemblyInput::drive_cron_tick`。
3. 提供一个只读的部署级 `closed_builtin` 静态集合，只在 `frozen_closures` 合并一次。

现有 seam 已经覆盖其余全部语义：

- v5 注册表是能力、工具、资源、执行绑定的唯一声明源（`peri-acp-types/src/builtin_mcp/v5.rs:1-24`）。
- `HostCapabilities` 是部署能力位；`frozen_closures` 把它转成 v5 能力名（`peri-acp/src/host/assemble/host_capabilities.rs:74-91`）。
- `limit_session_sources` 只允许会话策略继续收窄，不能重新打开部署关闭位（同文件 `:95-106`）。
- 部署关闭集在 `build_frozen_data_with_deployment_closure` 并入 `disabled_middlewares`（`peri-acp/src/session/frozen.rs:125-129`）；`HostAssemblyInput.builtin_closed` 是随后从冻结策略派生（`peri-acp/src/host/workspace/session_environment.rs:373-374`）的**会话级投影**，不是第二份部署输入。
- `skills_face_closed` 是会话装配从 `AssemblyPlan.contains(ChainSlot::Skills)` 派生的投影（`peri-acp/src/host/workspace/session_environment.rs:384`、`:429`），不属于五个部署能力位；`peri-swarm/src/actor/runtime/host_open.rs:175` 的 `false` 只是顶层无会话默认值。
- `MetaHarness` 在会话创建时冻结策略；关闭一项能力只影响该会话（`docs/design/03-meta-harness.md:5`、`:34-38`）。
- `CapabilityExecutionBinding` 已区分 `InProcess` 与 `SandboxHttpProxy`（`peri-acp-types/src/builtin_mcp/v5.rs:59-75`）。

### 3.2 单一装配点

新增一个部署侧枚举（名称可调整）：

```rust
enum DeploymentCapabilityProfile {
    MiniFull,
    ClusterClosed,
}
```

它只在 `peri-swarm` 的两个模式装配函数中显式选择：

- Mini：`peri-swarm/src/bootstrap/modes.rs:165-235`。
- Cluster：`peri-swarm/src/bootstrap/modes.rs:258-336`。

选择结果放进 `ActorServiceConfig`（`peri-swarm/src/actor/service/configuration.rs:7-33`），经 `ChildConfig`（`peri-swarm/src/actor/runtime.rs:92-125`；构造函数 `peri-swarm/src/actor/service.rs:666-689`）传到 `host_open`。`host_open` 只在 `peri-swarm/src/actor/runtime/host_open.rs:152-187` 消费一次。

```mermaid
flowchart LR
  M["Mini 模式"] --> P["DeploymentCapabilityProfile::MiniFull"]
  C["Cluster 模式"] --> Q["DeploymentCapabilityProfile::ClusterClosed"]
  P --> H["host_open 单点装配"]
  Q --> H
  H --> A["HostCapabilities + drive_cron_tick + closed_builtin"]
  A --> S["MetaHarness / Middleware 既有装配"]
```

约束：

1. 不新增环境变量。模式由 `ServeMode` 决定；`--mini` 在任何构建中都选 Mini，没有 `rivet` feature 时裸写 `peri-swarm` 也是 Mini（`peri-swarm/src/bootstrap/cli.rs:66-75`）。
2. **默认值权威**：`HostCapabilities::default()` 的全开只服务 TUI/独立宿主；`ActorServiceConfig` 不应用一个静默默认决定部署能力。建议移除 `ActorServiceConfig` 的 `Default`，把 `capability_profile` 设为必填，并在测试里用命名明确的 helper（例如 `cluster_closed_config()`）。若保留 `Default`，它只能返回 `ClusterClosed` 且不得被 Mini 生产路径使用。
   - 受影响的显式构造点：`peri-swarm/src/bootstrap.rs:573-589`；测试 `peri-swarm/src/actor/service/factory_test.rs:11-15`、`peri-swarm/src/actor/service_test_steer.rs:691-697`、`peri-swarm/src/service/environments_cleanup_test.rs:183-185`、`:234-236`。
   - `peri-swarm/src` 内 31 处 `ActorServiceConfig::default()`；全仓 49 处（tests 另 18）。实现时必须逐个改成显式 profile，不能靠默认值推断 Mini。
   - 给 `HostCapabilities` 加字段后，8 处 `HostCapabilities {` 字面量需同步补字段。
3. **`closed_builtin` 的单一合并点**：建议给 `HostCapabilities` 增加 `closed_builtin: &'static [&'static str]` 字段，并且只在 `HostCapabilities::frozen_closures` 合并，顺序固定、单调收窄：
   - `builtin_mcp == false` ⇒ 加入全部 v5 能力名；
   - `cron == false` ⇒ 加入 `cron`；
   - 最后加入 `closed_builtin` 中的名字。
   - 三个来源只做并集，任何来源都不能重新打开已被关闭的能力；会话冻结策略再在其上继续收窄。
   - 未知名称必须在 profile 构造/启动时显式失败（用 `peri_acp_types::builtin_mcp::capability(name)` 校验），不能静默忽略。
   - `HostAssemblyInput.builtin_closed` 不参与这个合并；它是冻结后从 `disabled_middlewares` 派生的会话级值（`peri-acp/src/host/workspace/session_environment.rs:373-374`），避免部署关闭集被重复计算。
4. **`skills_face_closed` 不纳入五能力位**：它不是部署开关，而是会话装配从 `ChainSlot::Skills` 派生的结果。Mini 打开 skills 时保持 `false`；Cluster 若要求连技能面一起关闭，必须新增明确的部署位或把 `"SkillsMiddleware"` 放进部署关闭集，单独裁决，不能假设现有五能力位已经覆盖。
5. 不修改 `HostCapabilities::default()`。TUI 继续走全开默认值（`peri-acp/src/host/assemble/host_capabilities.rs:366-368`）。`closed_builtin` 默认空切片，保持 `Copy`。

建议的两个 profile 值：

| profile | builtin_mcp | stdio_mcp | cron | plugins | settings_hooks | closed_builtin | drive_cron_tick |
| --- | --- | --- | --- | --- | --- | --- | --- |
| MiniFull | true | true | true | true | true | `[]`（kanban 仍由 `coordinator-v1` 控制，默认关闭；仅当裁决 13 选部署级关闭时再加 `"kanban"`） | true |
| ClusterClosed | false | false | false | false | false | `[]`（五门已全闭） | false |

`closed_builtin` 为空是默认；它只用于将来需要单项关闭、又不想把该名字写进五能力位的情况。kanban 不受 `builtin_mcp` 自动打开：它由 `coordinator-v1` beta flag 控制，默认关闭（`peri-acp/src/session/frozen.rs:283-286`）；MiniFull 是否再叠加部署级关闭由待裁决 13 决定，不能写死在 profile 名称里。若裁决 11 选择关闭 `type=none` 的 builtin workspace，则 MiniFull 的 `closed_builtin` 加 `"workspace"`；hosted 仍由 Sandbox 的 `workspace` MCP 提供。

### 3.3 Mini 能力表

「全能力」指部署不新增 Mini 专属裁剪；具体是否关闭 builtin workspace、kanban 等，由第 9 节裁决并在 profile 中显式列出。会话最终可见能力仍由环境绑定、MetaHarness、beta flag 决定。

绑定盘点：

| 类别 | 能力 | 是否需要新增绑定 |
| --- | --- | --- |
| 进程内 builtin | web、artifact、cron、monitor、workflow、kanban | 不需要；v5 已声明 `InProcess`，装配路径已存在 |
| Sandbox workspace | workspace（hosted） | 不需要新增能力声明；当前实现是外部 ACP `workspace` MCP + overlay 排除。单出口 `SandboxHttpProxy` 是后续接线目标，不是 Mini 的前置 |
| 宿主本地 workspace | workspace（`type=none`） | 不需要新绑定：builtin workspace 已使用每会话 `cwd`（`peri-middlewares/src/mcp/builtin/dispatch.rs:342`）。是否允许 HTTP 调用者使用宿主文件工具，是产品/安全裁决 |
| 宿主来源门 | plugins、settings hooks、stdio MCP | 不需要；`HostCapabilities` 已有独立位与关闭键 |

| 能力 | v5 绑定 | Mini 部署门 | 运行前置 | 与 TUI 对照 | 结论/缺口 |
| --- | --- | --- | --- | --- | --- |
| workspace（hosted） | `SandboxHttpProxy`（`peri-acp-types/src/builtin_mcp/v5.rs:366-369`） | 开；由 Sandbox MCP 提供 | `openai_hosted` + Sandbox ready | TUI 用 builtin 本地 workspace | 存在远端 workspace 时 overlay 剔除 builtin（`peri-middlewares/src/mcp/builtin/builtin_registry.rs:539-556`）；单出口代理待接入，见 §3.4 |
| workspace（`type=none`） | builtin 本地实现 | 开（建议；待裁决 11） | 无 Sandbox | TUI 同一 builtin | 默认 cwd 为 `<PERI_SWARM_WORKSPACE_ROOT>/<logicalId>`；是否允许宿主文件工具待裁决 11 |
| web | `InProcess`（`peri-acp-types/src/builtin_mcp/v5.rs:388`） | 开 | 可选 `PERI_WEB_SEARCH_URL/TOKEN`、`PERI_WEB_FETCH_URL/TOKEN` | 同一实现 | 等价；无凭据时按内置公共服务/现有失败语义 |
| artifact | `InProcess`（`peri-acp-types/src/builtin_mcp/v5.rs:412`） | 开 | `PERI_ARTIFACTS_URL/TOKEN` | 同一实现 | 有凭据时等价 |
| cron | `InProcess`（`peri-acp-types/src/builtin_mcp/v5.rs:436`） | 开；`drive_cron_tick=true` | 宿主进程存活 | TUI `drive_cron_tick=true`（`peri-tui/src/launch.rs:199-201`） | 门已开；Mini 空闲退役可能杀掉 cron，见 §7.2 与第 9 节 |
| monitor | `InProcess`（`peri-acp-types/src/builtin_mcp/v5.rs:460`） | 开 | 无外部依赖 | 同一实现 | 等价 |
| workflow | `InProcess`（`peri-acp-types/src/builtin_mcp/v5.rs:497`） | 开 | 随包 sidecar 或本地缓存 | TUI 同一前置 | 有 sidecar 时等价；Mini 发布物必须带 sidecar 或显式报缺失 |
| kanban | `InProcess`（`peri-acp-types/src/builtin_mcp/v5.rs:521`），依赖 workspace（`:512`） | 建议默认关闭；待裁决 13 | beta 开启 + 会话级 `workspace.root` | TUI 本地可用 | `coordinator-v1` 关闭时默认不可用（`peri-acp/src/session/frozen.rs:283-286`）；看板根是会话级 `workspace.root`（Git 顶层或 cwd），同一 Git 仓库的多个会话会共享一块板，待裁决 13 |
| skills（技能面） | 随 workspace 资源 / `ChainSlot::Skills` | 开（Mini） | 技能源；由 builtin workspace 的 MCP registry 投影 | TUI 同一链 | 技能目录只由 workspace 实例的 MCP registry 投影（`peri-middlewares/src/assembly/mcp.rs:12-15`、`peri-middlewares/src/assembly/prompt.rs:29-32`）；关闭 `type=none` 的 builtin workspace 会同时清空技能目录，不能作为「只关 workspace」的独立开关。`skills_face_closed` 是会话派生位（`peri-acp/src/host/workspace/session_environment.rs:384`、`:429`），不在五能力位；Cluster 严格闭包是否覆盖它待裁决 17 |
| AskUserQuestion | 不在 v5 能力表；`ChainSlot::AskUser` 在 production blueprint | 链位存在；Swarm 未支持/未验证 | 无 | TUI 有 `elicitation/create` 通道 | Swarm 只处理 `session/request_permission`（`peri-swarm/src/actor/runtime.rs:896`），其它请求返回 `-32601`（`:936-939`）；`peri-swarm/src` 无 `elicitation/create` 处理。工具会以 `MethodUnsupported` 显式失败，不是用户拒绝。列为验收缺口与后续任务，不计入 19 项待裁决 |
| 插件 | `HostCapabilities.plugins` | 开 | 本地插件目录 | 同一装配 | 等价；高风险，见 §3.5 |
| settings hooks | `HostCapabilities.settings_hooks` | 开 | `settings.json` hooks | 同一装配 | 等价；高风险，见 §3.5 |
| stdio MCP | `HostCapabilities.stdio_mcp` | 开 | 本地 `.mcp.json` | 同一装配 | 等价；高风险，见 §3.5 |
| 内部 SubAgent | 不在 v5 能力表 | 始终在 production blueprint | 无 | 同一链 | 网关不提供 OpenAI `multi_agent` 外部编排；内部 SubAgent 可用 |

`Bypass` 已经是 Mini/Cluster 的共同现状（`peri-swarm/src/actor/runtime/host_open.rs:146-150`），不属于新增 profile 的差异。声明 `require_approval` 的 MCP server 仍进入审批通道。

### 3.4 Workspace 绑定与 kanban

当前实现有两条 workspace 路径：

1. Hosted 会话：`ChildConfig.workspace` 生成 `session/new.mcpServers` 的 `workspace` 入口，指向 Sandbox MCP（`peri-swarm/src/actor/runtime.rs:300-312`、`:335-342`）。
2. builtin workspace：`WorkspaceMcpServer::standalone(ctx.cwd.clone())`（`peri-middlewares/src/mcp/builtin/dispatch.rs:342`）。它使用会话 `cwd`，不是 `HostAssemblyInput.workspace_root`；后者是**会话级** kanban 看板根（`peri-acp/src/host/assemble/host_capabilities.rs:213-214`）。在 Swarm 路径上，`prepared.workspace_root = Some(workspace.root)`（`peri-acp/src/host/requests/session_lifecycle/session_lifecycle_dispatch.rs:303`）经 `session_environment.rs:416` 传给 `BuiltinInstanceContext`（`peri-acp/src/host/assemble/host_capabilities.rs:575-576`）。`workspace.root` 不是部署配置：discovery 取 Git 顶层，非 Git 目录回退到 `cwd`（`peri-resources/src/sessions/discovery.rs:429-437`、`:450-456`）；顶层 `host_open.rs:165` 与 `launch.rs:195` 的 `None` 只表示无会话默认，不是 Mini 部署值。

`type=none` 的实际情况：

1. 没有远端 workspace 时，单出口会包含 builtin workspace。
2. 默认创建会话的 `cwd` 是 `<PERI_SWARM_WORKSPACE_ROOT>/<logicalId>`（`peri-swarm/src/http/request/session.rs:155-166`；`peri-swarm/src/domain/workspace.rs:24-34`）。
3. 远程虚拟环境的 `cwd` 是 `root/relative_cwd`（`peri-resources/src/sessions/remote/remote_execution.rs:252-276`）。
4. 因此 builtin workspace 默认按会话隔离；只有调用方显式传同一个 `cwd` 才会共享，这与 TUI 的显式共享语义一致。当前 `type=none` 没有 builtin workspace，来源是部署位 `builtin_mcp=false`（`peri-swarm/src/actor/runtime/host_open.rs:182`），不是 Swarm 契约。

结论：

- MiniFull 打开 `builtin_mcp` 且不关闭 workspace 时，`type=none` 自动获得 per-session cwd 的 builtin workspace，不需要新绑定；是否允许 HTTP 调用者使用宿主文件工具是产品/安全裁决（待裁决 11）。关闭这个 builtin workspace 会同时移除 `skill://` 资源面，技能目录随之为空（`peri-acp-types/src/builtin_mcp/v5.rs:327-352`；`peri-middlewares/src/assembly/mcp.rs:12-15`；`peri-middlewares/src/assembly/prompt.rs:29-32`）。
- Hosted 会话存在远端 workspace 时，builtin overlay 会把 workspace 从单出口 `peri` 中剔除（`peri-middlewares/src/mcp/builtin/builtin_registry.rs:539-556`），只保留 Sandbox 的 `workspace` MCP。
- kanban 的看板根是**会话级** `workspace.root`（`peri-middlewares/src/mcp/builtin/dispatch.rs:334`），由 discovery 的 Git 顶层或 cwd 决定，不是部署级配置。`coordinator-v1` 关闭时 kanban 默认关闭（`peri-acp/src/session/frozen.rs:283-286`）；开启 beta 后，同一 Git 顶层下的多个会话会共享一块板，是否接受待裁决 13。
- 单出口 `SandboxHttpProxy` 仍是 hosted 能力身份归一的目标（`peri-middlewares/src/mcp/upstream_proxy.rs:1-15`；`peri-middlewares/src/mcp/builtin/router.rs:219-228` 未接入），但它不是 `type=none` 使用 builtin workspace 的前置条件。

### 3.5 安全边界

监听要区分两层：

1. 二进制默认是 `127.0.0.1:8080`（`peri-swarm/src/bootstrap.rs:117`、`:409-410`）；非回环绑定必须显式开启 `PERI_SWARM_BIND_ALLOW_NON_LOOPBACK`，Bearer 是唯一鉴权（`peri-swarm/README.md:47-48`；`peri-swarm/src/config.rs:20-23`）。
2. 仓库自带 Mini Compose 在容器内设 `PERI_SWARM_BIND=0.0.0.0:8080` 且 `PERI_SWARM_BIND_ALLOW_NON_LOOPBACK=1`，但宿主发布端口默认绑 `127.0.0.1`（`deploy/peri-swarm-mini/docker-compose.yml:25-33`）。这是受控例外，不是“默认监听回环”。

开启 builtin workspace、插件、settings hooks、stdio MCP 后，持有 API key 的调用者可以读写每会话宿主 `cwd` 下的文件，并可能让网关进程执行本机命令或加载本机配置。Mini 的定位因此必须是「单操作者、单租户、可信调用方」；若需要面向不可信多租户，应使用 Cluster，而不是给 Mini 增加更多开关。

建议在非回环绑定时打印一次启动警告，列出已启用的高风险来源（builtin workspace、plugins、settings hooks、stdio MCP）。警告不改变能力，不引入第二个 profile。

## 4. 部署编排

### 4.1 命令面

建议新增一个 mise 文件任务和一个脚本（后续任务实现，本 PR 不建文件）：

```text
mise run mini up       # 前台 supervisor：pgx、sandbox、gateway、健康检查
mise run mini status   # 只读检查三个组件
mise run mini logs     # 查看日志
mise run mini down     # 有界停止，保留数据
mise run mini reset --yes  # 显式销毁状态目录，默认不存在
```

选择前台 supervisor 的理由：失败可见、不会留下无人管理的后台子进程；需要常驻时用 Mini Compose。第一版不提供 `--detach`，避免多一种生命周期状态。任务命名与 `mise-tasks/dev`、`mise-tasks/dev-tui` 的现有文件任务风格一致。

不新增端口或路径开关；沿用 Mini README 已出现的 `PERI_MINI_DATA`（`deploy/peri-swarm-mini/README.md:34`）和 5432/8081/8080。

### 4.2 启动顺序

```mermaid
sequenceDiagram
  participant U as "mise mini up"
  participant P as pgx
  participant S as peri-sandbox
  participant G as peri-swarm
  U->>U: preflight: 工具/设置/端口/状态目录
  U->>P: pgx start
  P-->>U: status=running
  U->>P: psql 创建 peri_session / peri_swarm_state
  U->>S: peri-sandbox serve
  S-->>U: GET /healthz 200
  U->>G: check-config --mini（结构）
  U->>G: peri-swarm --mini
  G-->>U: GET /healthz 200
  U->>G: check-config --mini --probe
  U-->>U: 打印端点，保持前台
```

顺序理由：

1. PostgreSQL 必须先于网关，因为两个 store 在启动时就要打开。
2. Sandbox 先于网关，因为 Mini 的 hosted 能力需要它；网关本身可以在没有 Sandbox 时启动，但 hosted 创建会返回 503。
3. `check-config --probe` 放在网关首次启动之后。空状态库在迁移前不满足当前 schema，首次部署直接 probe 会失败（`deploy/peri-swarm-mini/README.md:20`）。
4. 首次 pgx 下载可能很慢；沿用 entrypoint 的 600s 等待上限（`deploy/peri-swarm-mini/entrypoint.sh:129-141`），supervisor 打印下载进度，不静默卡住。

### 4.3 配置与秘密

1. 模型设置：本机默认读 `~/.peri/settings.json`，与 Mini README 的「模型配置沿用 `~/.peri/settings.json`」一致（`deploy/peri-swarm-mini/README.md:31`）。缺失时直接失败，打印示例路径；不自动复制带占位符的 example。
2. Compose 路径继续用 `config/settings.json` secret；`deploy/peri-swarm-mini/entrypoint.sh:29-37` 已经会在不可读时退出。
3. 网关 API key 与 Sandbox token：首次 `up` 用 `openssl rand -hex 32` 生成，写入 `$PERI_MINI_DATA/env`（0600）；之后复用。调用方显式设置不同值时失败并提示 `mini reset` 或删除对应文件，避免两个事实源。
   - 裸机两边进程使用同一个 `PERI_SWARM_BUN_TOKEN`。
   - Mini Compose 的 `.env` 使用 `PERI_SANDBOX_TOKEN`，由 Compose 映射成两个容器内的 `PERI_SWARM_BUN_TOKEN`（`deploy/peri-swarm-mini/docker-compose.yml:30`、`:75`；`deploy/peri-swarm-mini/.env.example:13`）。文档和脚本必须写 Compose 面的变量名，不能让用户在 `.env` 里写容器内变量名。
4. machine id：首次生成 UUID，原子写入 `$PERI_MINI_DATA/machine-id`；已有合法值永不覆盖。格式检查沿用 entrypoint（`deploy/peri-swarm-mini/entrypoint.sh:39-69`）。
5. DSN：由 pgx URL 派生，固定库名 `peri_session`、`peri_swarm_state`；一键任务不接收外部 DSN。需要外部 PostgreSQL 的部署直接运行二进制或 Compose，不混入同一入口。
6. 可选能力凭据：`PERI_WEB_*`、`PERI_ARTIFACTS_*` 原样从调用环境透传；缺失不是启动失败，但对应工具会按各自契约失败。

### 4.4 幂等与退出

1. 状态目录 `mkdir -p`；machine id 与 secrets 只在缺失时生成。
2. `pgx status` 已 running 就复用；数据库用 `SELECT 1 FROM pg_database` 判断后再建。
3. 端口占用先检查，不杀无关进程；报出 `lsof -nP -iTCP:<port> -sTCP:LISTEN`。
4. 写 PID 文件并记录启动命令；`down` 只停止自己启动且命令行匹配的进程。
5. `up` 发现三个组件都健康时打印现状并退出 0，不重复启动。
6. `down` 先给网关 SIGINT（走 drain 和两个库关闭路径），再有界等待 Sandbox 和 pgx；超时保留现状并报告，不删数据。
7. 同一状态库的第二个 Mini 会被进程锁拒绝（`peri-swarm/src/store/postgres/process_lock.rs:76-83`、`:179-233`）；脚本原样展示错误，不绕过。

### 4.5 失败提示

| 现象 | 可能原因 | 建议动作 |
| --- | --- | --- |
| pgx 下载失败 / `GLIBC_2.36 not found` / `libssl.so.3` 缺失 | 目标发行版的 libc/OpenSSL 与完整栈不兼容。pgx 0.3.0 元数据声明 `glibcMinimum = 2.35`，但当前解析到 18.7 的 PG 自带 libstdc++ 的实测曾报 `GLIBC_2.36 not found`（`.peri/plans/verification-report-task-01a26b29-pgx.md:255-261`）；Ubuntu 22.04 默认有 glibc 2.35 与 `libssl.so.3`，不能只凭元数据或一次报错下结论 | 在目标发行版实际运行 `pgx start` 验证；保留完整错误；必要时换宿主或预置完整 PG 目录 |
| `pgx status` 不是 running | 数据目录版本不匹配或 pgx 启动失败 | 看 `$PERI_MINI_DATA/pgx.log`；旧 PG 17.12 数据卷不能复用（`deploy/peri-swarm-mini/README.md:29`） |
| `psql not found` | pgx 尚未完成 PostgreSQL 解压 | 检查 `~/.theseus/postgresql`；重跑首次启动 |
| 设置缺失 | `~/.peri/settings.json` 不存在 | 按 `deploy/peri-swarm-mini/config/settings.example.json` 填写；不要提交密钥 |
| 同一个库 | 两个 DSN 指向同一个 database | provision 第二个库；网关会报 `must not resolve to the same database`（`peri-swarm/src/config.rs:479-489`） |
| Sandbox `healthz` 失败 | bwrap/socat/rg 缺失、平台不支持或端口占用 | 看 sandbox 日志；运行 `peri-sandbox doctor`；macOS 走 `sandbox-exec` |
| 网关 `healthz` 失败 | 配置/DB/provider 错误 | 先跑 `check-config --mini`；再看网关日志 |
| hosted 创建 503 | Sandbox 未就绪或地址不匹配 | 检查 `PERI_SWARM_SANDBOX_BASE_URL` 与 `PERI_SANDBOX_PUBLIC_BASE_URL` 一致 |
| 退出很慢 | 状态库阻塞，drain 受 store 写预算约束 | 等待；下一次启动会结算残留 open turn，不要手改库（`deploy/peri-swarm-mini/README.md:86-92`） |

### 4.6 在线/离线矩阵

| 组件 | 在线首启 | 离线预置 | 证据状态 |
| --- | --- | --- | --- |
| mise 工具 | `mise install --locked` 下载 | 预装 mise 工具缓存 | 仓库无离线包 |
| pgx | 从 GitHub 下载 PG 18.x 到 `~/.theseus/postgresql` | 预置解压后的完整 PG 目录；0.3.0 无 cache-dir/mirror/offline/external-pg | 路径未运行时验收 |
| 宿主 libc/OpenSSL | pgx 元数据 glibc 2.35；完整栈有 2.36 报错记录 | 目标发行版需实际 `pgx start` 验证 | 待验证矩阵 |
| PostgreSQL 运行 | pgx 启动 | 同一份目录 | 同上 |
| Sandbox | 本地二进制，无网络 | 同一二进制 | 现有 sandbox 镜像有 smoke |
| Gateway | 本地二进制，无网络 | 同一二进制 | 网关镜像无启动 smoke |
| Workflow | sidecar 随包或缓存 | 预置 sidecar/缓存 | TUI 同前置；Mini 未验收 |
| 模型 | 外部 provider | 本地模型网关 | 部署侧决定 |
| Compose 镜像 | 构建时拉 base/apt，运行期 pgx 下载 | 预构建镜像 + 预置 PG 卷 | 未验收 |

离线结论：目前唯一已知路径是「pgx 二进制可用 + `~/.theseus/postgresql` 已有完整 PG 18 目录」。pgx 0.3.0 没有受支持的离线开关；这条路径必须由运行时验收确认，不能只靠静态推断。

### 4.7 Compose 路径

Mini Compose 与裸机共用同一 `--mini`/Mini 构建能力和同一个 profile；区别只在进程边界和 pgx 的运行位置。

1. 补 README 的最小流程：`cp .env.example .env`、填 `PERI_SWARM_API_KEY` 与 `PERI_SANDBOX_TOKEN`、`cp config/settings.example.json config/settings.json`、填 provider、`docker compose up -d --build`（审计 P1-05）。
2. Compose 在容器内监听 `0.0.0.0:8080` 且显式开启非回环 opt-in，但宿主发布端口默认绑 `127.0.0.1`（`deploy/peri-swarm-mini/docker-compose.yml:25-33`）；5432 与 8081 不发布（同文件 `:85-87`）。文档必须把这两层分开写。
3. Compose 当前不配置 Vault；若需要，另立设计与验收。
4. 发布前补网关镜像启动 smoke：至少 `check-config --mini` + `/healthz`；完整 smoke 见 §7.3。

## 5. PostgreSQL

### 5.1 Mini 默认 pgx，Cluster 用官方 PostgreSQL

Mini 默认使用 pgx 0.3.0 + PostgreSQL 18；Cluster Compose 使用官方 `postgres` 镜像（`deploy/docker-compose.yml:19`）。两者都要求两个不同数据库；同实例允许。这里按部署形态拆开：Mini 的裸机与 Mini Compose 都走 pgx；官方 PostgreSQL 是 Cluster Compose 的路径。

Mini 不内置 PostgreSQL。pgx 二进制由 mise 安装（`deploy/peri-swarm-mini/mise.lock:5-8`），PostgreSQL 首次启动下载。宿主依赖不能只看 npm 元数据：pgx 0.3.0 声明 `glibcMinimum = 2.35`，Ubuntu 22.04 默认有 glibc 2.35 与 `libssl.so.3`；但 PG 18.7 自带 libstdc++ 的完整栈实测曾报 `GLIBC_2.36 not found`。因此要在目标发行版实际运行 `pgx start` 验证，并把它列入宿主兼容矩阵（待裁决 18）。

### 5.2 两库校验

1. 网关启动时校验状态库与会话库不是同一个 database（`peri-swarm/src/config.rs:455-490`）。
2. `check-config` 也有同一检查项（`peri-swarm/src/config_check/mod.rs:254-260`）。
3. 一键任务只负责创建两个固定库，不复制校验规则；以网关和 `check-config` 为唯一权威。
4. 状态库为空或已有 v1/v2/v3 时，启动会迁移到 v4；`docs/standards/environment-variables.md:141` 仍把当前版本写成 v3，这是 P0-01 的剩余部分（README 已由 #765 更新为 v4）。

### 5.3 内嵌 pgx 待裁决

历史事实：`84e535eb6`（PR #628）曾用 `postgresql_embedded 0.22.0` bundled 把 PG 17.12 编进 pgx，运行期离线；`81b672fac`（PR #678）的提交信息写明「Mini 的 pgx 改为 mise 外部安装（PostgreSQL 18），删除内嵌 pgx-mini」。这是配套外部安装的决策，但缺少体积、许可、安全和构建时长的独立论证；是否恢复应重新评估。

| 选项 | 收益 | 代价 | 触发条件 |
| --- | --- | --- | --- |
| A. 保持外部 pgx（推荐本阶段） | 不增加镜像体积；pgx 上游维护 PG | 目标发行版需验证 glibc/OpenSSL；首启联网；下载失败是外部原因 | 当前唯一可交付路径 |
| B. 恢复内嵌 pgx | 首启离线、宿主依赖少、CI 更可控 | 镜像与构建增量待实测；自维护 runner；构建期下载与校验；PG 版本升级要跟 | Mini 要支持目标发行版 glibc/OpenSSL 不满足、真离线首启或 hermetic CI |

推荐：本阶段不恢复内嵌。若 Mini 被定位为单机生产部署且离线首启是硬要求，再按 B 单独立项；不要把 B 混进统一模式 PR。B 的镜像体积、许可、安全面和构建时长必须先测量并记录，不能写成已知数字。

### 5.4 版本矩阵

| 场景 | 当前版本 | 证据 |
| --- | --- | --- |
| Mini pgx | 18 | `deploy/peri-swarm-mini/mise.lock:5-8`；`deploy/peri-swarm-mini/README.md:29` |
| Cluster Compose 示例 | 16 | `deploy/docker-compose.yml:19` |
| CI 当前契约 | 17 | `.github/workflows/ci.yml:248` |
| Mini 原生 e2e | 17.12 | `docs/verification/peri-sandbox-native-v1.md:39` |
| pgx 0.3.0 + PG18 + entrypoint + Compose | 无运行时证据 | 审计 P1-06；发布工作流只有 sandbox smoke |
| 宿主 glibc/OpenSSL | 元数据 2.35；完整栈有 2.36 报错记录 | 目标发行版待实测；见待裁决 18 |

不能把这些版本混成「已支持 16–18」。详见第 9 节待裁决项 3。

## 6. Sandbox

### 6.1 本地绑定与 MCP URL

1. Mini 启动 `peri-sandbox serve`，默认 `127.0.0.1:8081`；`PERI_SWARM_SANDBOXES_ROOT` 指向 `$PERI_MINI_DATA/sandboxes`（`deploy/peri-swarm-mini/README.md:40-45`；`peri-sandbox-service/src/config.rs:22-36`）。
2. 裸机两边进程使用同一个 `PERI_SWARM_BUN_TOKEN`；Compose 的 `.env` 写 `PERI_SANDBOX_TOKEN`，由 Compose 映射成两个容器内的 `PERI_SWARM_BUN_TOKEN`，并把两个 URL 对齐（`deploy/peri-swarm-mini/docker-compose.yml:30`、`:68-75`；`deploy/peri-swarm-mini/.env.example:13`）。
3. hosted 会话的 workspace MCP URL 由 Sandbox 返回；网关要求 `status=ready` 且 MCP URL 与配置地址吻合（`docs/design/63-swarm-environments.md:24`）。
4. 工作区固定在 `<sandboxesRoot>/<sandboxId>/workspace`；当前 v1 没有外部路径字段（`peri-sandbox-service/src/v1/registry.rs:146-183`）。

### 6.2 token、启动与回收

1. 外层 Bearer 必须非空且无空白（`peri-sandbox-service/src/auth.rs:20-28`）；网关与 Sandbox 进程里的值必须相同。裸机用 `PERI_SWARM_BUN_TOKEN`；Compose 用户在 `.env` 填 `PERI_SANDBOX_TOKEN`。
2. 不把 8081 发布到宿主机；Compose 只 `expose`（`deploy/peri-swarm-mini/docker-compose.yml:85-87`）。
3. 默认空闲 30 分钟回收 worker，工作区与绑定保留；`PERI_SWARM_IDLE_MS=0` 关闭回收（`docs/standards/environment-variables.md:127`；`deploy/peri-swarm-mini/docker-compose.yml:80-81`）。
4. 普通 Sandbox 在首个 MCP 请求后启动 worker，冷启动可能发生在首个 turn；Vault 不走这条冷启动路径（`docs/design/60-swarm-host.md:21`、`:24`）。
5. `--disabled-srt` 只用于受信环境的联测，不能作为 Mini 默认；默认应保留 SRT（`docs/design/67-sandbox-instance.md:22`）。

### 6.3 `type=none` 语义

`type=none` 不联系 Sandbox（`peri-swarm/src/actor/service/host.rs:397-411`），没有外部 `workspace` MCP，`mcpServers` 键整体省略；会话 cwd 是 `<PERI_SWARM_WORKSPACE_ROOT>/<logicalId>`（`peri-swarm/src/domain/workspace.rs:12-45`）。生产链中的 SubAgent、AskUser 等内部 middleware 工具仍在（`peri-agent/src/session/factory.rs:26-27`），不能写成「工具集为空」；准确说法是「调用方声明的 MCP 工具集为空；内部 middleware 工具仍在；builtin 是否开启取决于部署」（审计 P1-03）。

如果 `builtin_mcp=true`，`type=none` 会得到 builtin workspace，根是每个会话自己的 `cwd`（`peri-middlewares/src/mcp/builtin/dispatch.rs:342`），不是部署配置项。当前 `type=none` 没有宿主文件工具，来源是部署位 `builtin_mcp=false`（`peri-swarm/src/actor/runtime/host_open.rs:182`），不是 Swarm 契约。是否打开它是产品/安全裁决（待裁决 11）；如果打开，HTTP 调用者可以读写该会话目录，必须与单机可信部署的前提一起评估。kanban 使用会话级 `workspace.root`（discovery 的 Git 顶层或 cwd），与 builtin workspace 分开裁决（待裁决 13）。

### 6.4 Vault

1. Vault 只在 Linux cgroup v2 的宿主机上验证，且需要独立 Vault root、私有 Unix socket、TLS 和主密钥（`docs/design/68-sandbox-vault-runtime.md:3-19`）。
2. 生产开关未开放；`peri-swarm/README.md:337`、`:341` 已明确「勿在生产启用 `PERI_SWARM_VAULTS_ENABLED`」。
3. Mini Compose 当前没有 Vault 配置；Mini README 的「Vault 使用同一份 Rust Sandbox」不能推出 Compose 生产可用（审计 P2-06）。
4. Vault 会话要求专用 `openai_hosted` 环境且不带应用工具（`peri-swarm/src/vaults/session.rs:102`）。

### 6.5 本地仓库挂载

当前 Sandbox v1 只登记托管工作区，没有「把宿主仓库路径挂进 hosted 环境」的字段（`peri-sandbox-service/src/v1/registry.rs:146-183`）。如果 Mini 的主要用途是对本地仓库编码，需要单独决策：新增显式外部路径绑定、只读/读写策略、清理与归属校验；不能把它伪装成现有 `workspacePath` 的自然扩展。见第 9 节待裁决项 9。

## 7. 验收

### 7.1 单机端到端闭环

1. 干净宿主在线首启：一条 `mise run mini up` 完成 pgx、两库、Sandbox、gateway、`/healthz`、`check-config --probe`。
2. `type=none`：创建会话、发送一轮输入、读取 items/SSE、重启后恢复；确认没有外部 `workspace` MCP、内部 middleware 工具仍在；若 profile 打开 builtin workspace，确认 `Read`/`Write`/`Bash` 作用于该会话自己的 `cwd`，不是另一个会话的目录。
3. `openai_hosted`：创建会话、Sandbox worker 启动、`workspace` MCP 的 `Read`/`Write`/`Bash` 可用、重启后按原绑定恢复（按设计，待验收）。
4. 幂等：连续两次 `up` 不重复启动；`down` 后再 `up` 保留会话与 workspace；machine id 不变；状态库 schema 为 v4。
5. 离线预置：在没有网络的宿主上，用预置 PG 目录完成首启；失败时明确报告缺什么，不静默改走别的路径。
6. 失败路径：缺 settings、缺 API key、同库、Sandbox 不可达、端口占用、pgx 下载失败、状态库阻塞退出，各自给出可执行的下一步。
7. 安全：二进制默认回环；Compose 容器内非回环、宿主发布默认回环；非回环宿主发布需要显式 opt-in 和警告；日志不出现 API key、DSN 密码、Sandbox token。

以上均为验收设计，不代表已经运行通过。

### 7.2 逐能力一致性表

| 能力 | 与 Peri TUI 使用同一 Peri Agent | Mini 验收条件 | 仍需确认 |
| --- | --- | --- | --- |
| workspace | 是；执行绑定不同 | hosted：Sandbox MCP 读写/终端；`type=none`：builtin workspace 作用于每会话 `cwd` | `type=none` 是否允许宿主文件工具待裁决 11；单出口 `SandboxHttpProxy` 未接入 |
| web | 是 | 搜索与抓取各一次；无凭据时按现有失败语义 | 默认公共服务可达性 |
| artifact | 是 | 配置 `PERI_ARTIFACTS_URL/TOKEN` 后创建/读取 | 无凭据时的错误形状 |
| cron | 是 | 创建 job，等 tick 触发；宿主存活期间 | Mini 空闲退役是否会先关闭 host |
| monitor | 是 | 启动监控、读取状态、停止 | 无外部依赖 |
| workflow | 是 | 有 sidecar/缓存时提交一次 workflow 并回填 | Mini 发布物是否带 sidecar |
| kanban | 是 | beta 开启时使用会话级 `workspace.root`（Git 顶层或 cwd）；默认 beta 关闭 | 同一 Git 顶层下多会话共享看板是否接受，待裁决 13 |
| skills | 是 | 技能源与 `ChainSlot::Skills` 按会话装配；技能目录由 workspace MCP registry 投影 | 关闭 `type=none` 的 builtin workspace 会同时清空技能目录；`skills_face_closed` 是否需纳入 Cluster 严格闭包，待裁决 17 |
| AskUserQuestion | 链位在 production blueprint，但 Swarm 未支持 | 不支持时工具应显式返回 `MethodUnsupported`，不得挂起或伪造答案 | `elicitation/create` 的管理面/持久化；见 §10.2 与 §11 后续任务 |
| plugins | 是 | 加载一个本地插件并调用其工具 | 插件目录来自哪个 cwd |
| settings hooks | 是 | 触发一个 hook 并观察结果 | HTTP 宿主执行本机命令的风险 |
| stdio MCP | 是 | 用 `.mcp.json` 启动一个 stdio server | 高风险来源的默认值 |
| SubAgent | 是 | 委派一次子任务并读回结果 | 网关不提供 OpenAI `multi_agent` 外部编排 |

### 7.3 镜像 smoke

1. `peri-sandbox-mini` 已有真实 worker smoke（`.github/workflows/release-mini-image.yml:166-173`）。
2. `peri-swarm-mini` 当前没有启动 smoke；发布前必须补。最低门槛：镜像启动 → `check-config --mini` → `/healthz` 200。完整门槛：pgx 起库、建两库、`check-config --probe`、一次 `type=none` 创建/读取。
3. 若 Mini 网关补 arm64，smoke 必须在 arm64 runner 上执行，不能只靠 amd64 模拟。

### 7.4 失败与重试

1. PostgreSQL 未就绪：网关启动失败，错误包含 store 与操作名；脚本有界等待后退出，不无限重试。
2. Sandbox 未就绪：网关可启动，但 hosted 创建返回 503；脚本在正常路径先等 Sandbox 健康。
3. Gateway 健康失败：停止本次启动的子进程，打印脱敏后的最后日志；保留 PG/Sandbox 便于排查。
4. 退出慢：drain 受 store 预算约束，可能超过 2s；脚本按 100s 上限等待并报告残留，不手改库。
5. `check-config --probe` 在首次迁移前失败是预期；不要把它当成部署失败。

### 7.5 观测口径

1. `/healthz` 是唯一不经 Bearer 的路由（`peri-swarm/src/http/mod.rs:217`），只用于存活探测。
2. `check-config --json` 作为部署基线；`--compare` 只看 check id/status 与 capabilities，能力消失才算 regression。
3. `PERI_SWARM_STATS_INTERVAL_SECS` 控制周期快照；`0` 关闭周期日志，最终关闭快照仍输出（`peri-swarm/src/config.rs:43-59`）。
4. 事件字段沿用 `session_id / session_epoch / turn_id / attempt_id`；Mini 和 Cluster 不合成第二套主键。
5. Mini 日志至少包含组件、端口、模式、失败原因；不包含秘密值。
6. `check-config` 当前报告 10 项部署能力（`peri-swarm/src/config_check/report.rs:160-190`），不包含 v5 builtin/plugins/stdio/settings hooks。profile 选择至少要在启动日志或状态输出中可见；若要把 profile 纳入 report，属于契约扩展，单独决定。

## 8. 文档清理计划

审计结论：P0 1 条、P1 6 条、P2 9 条、撤回 3 条。完整记录在 `.peri/plans/audit-swarm-mini-docs.md`；一页总表见 `docs/proposals/swarm-mini-doc-conflicts.md`；下表只列去向与顺序。

路径说明：本文放在 `docs/proposals/`。`docs/design/` 只接受顶层 `NN-slug.md` 且必须从 `docs/design/README.md` 可达（`scripts/check-feature-catalog.py:316-341`）；放在 `docs/design/proposals/` 会让 `mise run check:docs` 失败。本修订已实际运行 `mise run check:docs`，结果为 PASS。若后续要求所有提案回到 `docs/design/`，需要改用 `NN-slug.md` 并同步 README 索引；该选择见待裁决 14。

| 编号 | 一句话 | 主要证据 | 建议动作 |
| --- | --- | --- | --- |
| P0-01 | 状态库当前是 v4，环境变量文档仍写 v3，`vault-rekey` 文案仍写 v2（`peri-swarm/README.md` 已由 #765 更新为 v4） | `docs/standards/environment-variables.md:141`；`peri-swarm/src/store/postgres/vault_rekey.rs:26`；`peri-swarm/src/store/postgres/schema.rs:25`、`:295-322` | 只改 `environment-variables.md` 的当前版本 v3 为 v4；`vault_rekey.rs:26` 错误文案单独改 v4；README 已修，无需再改 |
| P1-01 | `pg_search` 不属于 pgx 0.3.0，应用也不消费 | `deploy/peri-swarm-mini/README.md:29`、`:122`；`deploy/peri-swarm-mini/Dockerfile:6`；`deploy/peri-swarm-mini/docker-compose.yml:6`、`:36`；`deploy/peri-swarm-mini/entrypoint.sh:6`；`peri-sandbox-service/README.md:326` | 删除全部 `pg_search` 表述，只留 pgx 0.3.0 + PG18 |
| P1-02 | `PERI_PATH` 是 Bun 时代残留 | `peri-swarm/README.md:25`、`:36`、`:112`、`:249`；`peri-sandbox-service/src/lifecycle/worker.rs:242-247`、`:674-684` | 只删 `peri-swarm/README.md` 的当前步骤；历史验收文档保留；注明 `mcp-start peri` 的 `peri` 是实例名 |
| P1-03 | `type=none` 的「工具集为空」过宽 | `docs/reference/swarm-agent-integration.md:829-831`；`deploy/README.md:603` | 改为「调用方声明的 MCP 工具集为空；内部 middleware 工具仍在；builtin 是否开启取决于部署」 |
| P1-04 | SubAgent 表述应限定为网关外部调度 | `peri-swarm/README.md:507`、`:631-637`；`peri-swarm/tests/it/subagents_test.rs:541-575` | 改为「内部 SubAgent 可用；不提供 OpenAI `multi_agent` 外部编排」 |
| P1-05 | Mini Compose README 容器段落不完整 | `deploy/peri-swarm-mini/README.md:120-130`；`deploy/peri-swarm-mini/docker-compose.yml:21-42` | 补 `.env`、settings、`docker compose up` 最小流程 |
| P1-06 | pgx/Compose 缺运行时证据，PG 版本是矩阵 | `docs/verification/peri-sandbox-native-v1.md:39`、`:53`；`.github/workflows/ci.yml:248`；`deploy/docker-compose.yml:19`；`.github/workflows/release-mini-image.yml:166-173` | 补 smoke；README 写版本矩阵并标注未验收 |
| P2-01 | 索引 8 vs 9（README 的 8 个索引表述已由 #765 移除；`deploy/README.md` 已写 9） | `peri-swarm/src/store/postgres/schema_test.rs:174-190`；`deploy/README.md:486-488` | 冲突已消除；保留 v4 的 9 个显式索引说明即可 |
| P2-02 | 「单机 Compose」命名歧义 | `deploy/README.md:1`、`:3`；`docs/design/65-swarm-session-scheduling.md:187` | 标题改「Cluster 单机演练 Compose」；等价条件限定为启动/遥测 |
| P2-03 | `agent-v*` 资产与 OCI 镜像混写 | `CLAUDE.md:10`；`.github/workflows/release-mini-image.yml:11-18` | 区分 Release 二进制资产与同 tag OCI 镜像 |
| P2-05 | API key 长度文档与代码不一致 | `deploy/peri-swarm-mini/.env.example:6`；`peri-swarm/src/config.rs:90-97` | 代码强制 16 字节，或把文档改成建议 |
| P2-06 | Vault 生产警告缺失 | `deploy/peri-swarm-mini/README.md:118`；`docs/design/68-sandbox-vault-runtime.md:1-3` | 加「仅 Linux cgroup v2 裸机验证；Mini Compose 无 Vault」 |
| P2-07 | 「裸机」与 `--bare` 术语混淆 | `deploy/peri-swarm-mini/README.md:5`、`:66`；`peri-swarm/src/actor/runtime/host_open.rs:164`；`peri-tui/src/startup.rs:44-45` | 改「本机启动（bare metal）」，注明不是 `--bare` |
| P2-08 | 历史验收文档缺横幅 | `docs/verification/peri-swarm-postgres-state-2026-11-24.md:1`；`docs/verification/peri-swarm-local-2026-11-20.md:1` | 若裁决 8 选 A：顶部加「历史基线，不代表当前」；不改正文 |
| P2-09 | pgx「下载自身」措辞 | `deploy/peri-swarm-mini/README.md:26`、`:29`；`deploy/peri-swarm-mini/Dockerfile:78` | 改为「pgx 由 mise 安装；首次启动下载 PostgreSQL」 |
| P2-11 | 状态库「首次必须为空」与迁移支持 | `deploy/README.md:849`；`peri-swarm/src/store/postgres/schema.rs:295-322` | 改为「全新部署必须为空；已有 v1/v2/v3 会迁移到 v4」 |

撤回项：P2-04（gateway amd64 与 sandbox 多架构是不同对象）、P2-10（`doctor --local` 一致）、P2-12（`--mini` 构建方式已说明）。不要按撤回项改文档。

建议顺序：

1. P0-01 + `peri-swarm/src/store/postgres/vault_rekey.rs:26` 错误文案。先阻止用户按错误版本迁移。
2. P1-01、P1-02、P1-05。先消除假能力和过期步骤。
3. P1-06 + P1-03、P1-04。先补版本矩阵/未验收标签，再修语义措辞。
4. P2 批量。每批保持一个主题，避免大杂烩。
5. 本提案批准后，再根据裁决更新 `design/60`、`design/65`、Mini README 与 `deploy/README`。

本轮只新增/移动本文件；不改上述文档，也不改 `docs/design/README.md` 索引。`docs/proposals/` 不在 design layout 检查范围内。

## 9. 待裁决项

以下每项都保留选项，不替用户裁决。推荐只代表本方案的判断。

| 编号 | 问题 | 选项 | 推荐 | 影响/代价 |
| --- | --- | --- | --- | --- |
| 1 | Mini 是否定位为单机生产部署 | A. 维持「开发/本地验证」；B. 单操作者、单租户的单机生产；C. 多租户生产 | B | 改文档定位、安全声明、备份/升级和验收；C 应直接用 Cluster |
| 2 | 是否需要 BM25/`pg_search` | A. 不需要，删除全部表述；B. 作为可选依赖加入 | A | 应用代码无消费者；B 需要扩展、索引、迁移、镜像与验收 |
| 3 | PG 支持矩阵 | A. 统一 18；B. 声明 16–18 并做矩阵；C. Mini 18、Cluster 17、16 不支持 | A；若要保留现有 CI/Compose 版本则 C | A 要改 CI/Compose 并复验；B 测试成本最高；C 最贴近现有证据但需改 Compose 示例 |
| 4 | Mini 网关镜像是否补 arm64 | A. 补 arm64 + smoke；B. 只发 amd64 并明示 | A（若 Mini 要在 Apple Silicon 生产） | 两个 runner、构建时间；不补则只能模拟运行 |
| 5 | API key 最小长度是否代码强制 | A. 强制 16 字节；B. 文档改成建议 | A | 短 key 启动失败；需迁移提示与单测；B 保持现状但文档不能写「至少」 |
| 6 | Mini Compose 是否支持 Vault | A. 不支持，保持裸机 Linux 专用；B. 加 Compose Vault | A | B 需要 cgroup v2、TLS、socket、同 UID 和生产验收 |
| 7 | 「裸机」是否改名 | A. 改「本机启动（bare metal）」；B. 保留并加一句说明 | A | 锚点/链接可能变化；B 改动最小 |
| 8 | 历史验收文档加横幅还是回填 | A. 加横幅；B. 回填当前状态；C. 移入归档 | A | B 会改写历史事实；A 保持可追溯 |
| 9 | Mini sandbox 是否挂载本地仓库 | A. 不挂载，使用托管 workspace；B. 显式外部路径绑定；C. Compose bind mount | A（首版） | B/C 需要路径白名单、读写策略、清理与安全验收；影响编码体验 |
| 10 | 安全放宽是否包含 host shell 与插件命令 | A. 全开能力门（builtin workspace 使用 per-session cwd；plugins/settings hooks/stdio + Bypass）；B. 开 builtin/plugins，关 stdio/hooks；C. 加显式 trusted 开关 | A（仅单操作者、回环）；否则 B/C | A 下 API key 泄露可读写会话目录并可能执行本机命令；C 会新增状态组合 |
| 11 | `type=none` 是否启用 builtin workspace（使用现有 per-session `cwd`） | A. 开（符合全能力目标，风险同 10）；B. 关（保留当前部署选择）；C. 只让 hosted 走单出口 `SandboxHttpProxy`，`type=none` 不开 | A（若 1 选 B 且单操作者/回环）；否则 B | A 让 HTTP 调用者获得宿主会话目录的文件/终端工具；B 保持当前行为；C 工作量大且不解决 `type=none`。注意：技能目录由 workspace MCP registry 投影，关闭 `type=none` 的 builtin workspace 会同时清空 skills 目录，不能作为「只关 workspace」的独立开关 |
| 12 | Cron 与 Mini 空闲退役如何共存 | A. 全能力 profile 下默认 `PERI_SWARM_SESSION_IDLE_SECS=0`；B. cron job 成为退役 blocker；C. 文档声明只在 host 存活期间可用 | B（cron 必须可靠时）；A（cron 不是必需时） | B 需要新的退役查询；A 增加常驻内存；C 最省事但 cron 不可靠 |
| 13 | kanban 的看板根如何处理 | A. 默认关闭（`coordinator-v1` 关闭；推荐）；B. 看板根改用每会话 `cwd`；C. 保留会话级 `workspace.root`（Git 顶层或 cwd） | A；B 若确认需要看板且要求严格按目录隔离 | 看板根不是部署级：`prepared.workspace_root = Some(workspace.root)` 经 `session_environment.rs:416` 注入；顶层 `host_open.rs:165`/`launch.rs:195` 的 `None` 只表示无会话默认。C 会让同一 Git 仓库的多个会话看到同一块板 |
| 14 | 提案文件如何通过 `check:docs` | A. 放 `docs/proposals/`（本修订已实施，PASS）；B. 放 `docs/design/NN-slug.md` 并改 README 索引；C. 修改检查脚本给 `docs/design/proposals/` 例外 | A | B 会对现有索引产生一行改动；C 扩大检查脚本范围，长期维护成本高 |
| 15 | `closed_builtin` 放在哪里、谁有权威 | A. `HostCapabilities.closed_builtin`，只在 `frozen_closures` 合并；B. 只用 `HostAssemblyInput.builtin_closed`；C. 放在 `DeploymentCapabilityProfile` 内生成 | A | 必须定义与 `builtin_mcp`/`cron` 的并集优先级、与会话冻结集的先后、未知名称显式失败；B 会让部署集和会话集混成一层；C 需要另一份输入通道 |
| 16 | `ActorServiceConfig::default()` 与 `HostCapabilities::default()` 的权威默认值 | A. 移除 `ActorServiceConfig` 的静默默认，profile 必填；B. 保留 `Default = ClusterClosed`，Mini 显式覆盖；C. 让 `HostCapabilities::default()` 改为全闭 | A；B 作为最小改动备选；C 不推荐 | A 要改 src 内 31 处 default + 12 处字面量；全仓 49 + 38（tests 18 + 26）；B 仍可能让遗漏构造点得到全闭；C 会改变 TUI/独立宿主 |
| 17 | `skills_face_closed` 是否纳入部署 profile | A. 保持会话派生，不纳入；B. 新增部署位；C. 把 `"SkillsMiddleware"` 放进部署关闭集 | A；若 Cluster 必须连技能面一起关闭，选 B | A 保持现状但 Cluster 严格闭包不覆盖技能面；B 需要新位与测试；C 复用关闭集但会把部署集和会话策略混在一起 |
| 18 | Mini 宿主 glibc/OpenSSL 支持矩阵 | A. 按目标发行版实际 `pgx start` 建矩阵；B. 只按 pgx 元数据声明 glibc 2.35；C. 统一要求 glibc 2.36 | A | 元数据 2.35 与 PG18.7 完整栈 2.36 报错记录冲突；B 可能放过实际失败；C 可能错误排除 Ubuntu 22.04 |
| 19 | Compose 非回环监听与 token 命名如何写 | A. 明确“容器内 0.0.0.0 + 宿主发布回环”，并写 `.env` 的 `PERI_SANDBOX_TOKEN` 到容器 `PERI_SWARM_BUN_TOKEN` 的映射；B. 改成容器内也只监听回环；C. 保持现状不写 | A | B 需改 Compose 并重验网络；C 会让部署者写错变量、误判监听面 |

## 10. 风险与未验证

### 10.1 已有静态证据

1. Mini/Cluster 共用宿主装配，Cluster 当前固定全闭（`peri-swarm/src/actor/runtime/host_open.rs:181-187`）。
2. Mini/Cluster 权限模式已是 Bypass；MCP 声明绑定才进审批（`peri-swarm/src/actor/runtime/host_open.rs:146-150`）。
3. `HostCapabilities::default()` 全开，TUI 使用默认值（`peri-acp/src/host/assemble/host_capabilities.rs:57-67`、`:366-368`）；`ActorServiceConfig::default()` 的语义与它相反，当前没有 profile 字段，必须显式处理。
4. Workspace 远端绑定会被 builtin overlay 排除；builtin workspace 使用会话 `cwd`；kanban 看板根是会话级 `workspace.root`（Git 顶层或 cwd），不是部署级配置（`peri-middlewares/src/mcp/builtin/builtin_registry.rs:539-556`；`peri-middlewares/src/mcp/builtin/dispatch.rs:334`、`:342`；`peri-acp/src/host/assemble/host_capabilities.rs:213-214`；`peri-acp/src/host/requests/session_lifecycle/session_lifecycle_dispatch.rs:303`；`peri-acp/src/host/workspace/session_environment.rs:416`；`peri-resources/src/sessions/discovery.rs:429-437`、`:450-456`）。
5. v5 单出口上游代理尚未接入默认装配（`peri-middlewares/src/mcp/upstream_proxy.rs:1-15`）。
6. 两库必须不同 database（`peri-swarm/src/config.rs:455-490`）。
7. `type=none` 不接触 Sandbox（`peri-swarm/src/actor/service/host.rs:397-411`）；其 cwd 默认是 `<PERI_SWARM_WORKSPACE_ROOT>/<logicalId>`。
8. Compose 在容器内监听 `0.0.0.0:8080`，宿主发布默认 `127.0.0.1`；`.env` 的 token 名是 `PERI_SANDBOX_TOKEN`（`deploy/peri-swarm-mini/docker-compose.yml:25-33`、`:30`、`:75`）。

### 10.2 仍需运行时验收

1. 打开全部 `HostCapabilities` 后，plugins、settings hooks、stdio MCP、builtin 单出口在 Swarm 宿主中的实际装配与资源获取。
2. `type=none` 打开 builtin workspace 后，文件/终端工具是否真的只作用于该会话 `cwd`，以及多会话并发时的边界。
3. cron tick 在 Swarm 会话中运行，以及它与 Mini 空闲退役的交互。
4. workflow sidecar 在 Mini 裸机/镜像中的解析与真实执行。
5. workspace 单出口代理接入前，hosted 外部 `workspace` MCP 与 builtin overlay 的实际工具面。
6. kanban 在 beta 开启后，同一 Git 顶层下多会话共享看板根的行为。
7. pgx 0.3.0 + PG18 + `entrypoint.sh` + Compose 的完整启动、双库、probe、`/healthz`、一次 create/turn。
8. `peri-swarm-mini` 网关镜像的启动 smoke。
9. Vault 生产路径；Mini Compose 未配置 Vault。
10. `vault-rekey` 在 v4 上通过、在 v3 上拒绝，错误文案已改为 v4。
11. `type=none` 内部 middleware 工具仍在（文档修正后的行为验证）。
12. arm64 网关镜像。
13. API key 长度改为代码强制后的启动/迁移行为。
14. PG 版本矩阵若选择 16–18，需要逐版本测试。
15. 宿主 glibc/OpenSSL 矩阵：目标发行版实际 `pgx start`，记录完整错误。
16. Compose 非回环监听、宿主发布和 `PERI_SANDBOX_TOKEN` 映射的实际部署验证。
17. AskUserQuestion 在 Swarm 的失败形状：`elicitation/create` 应稳定返回 `MethodUnsupported`，不挂起 turn、不伪造答案；若后续支持，需定义请求路由、审批语义与持久化。
18. 关闭 `type=none` 的 builtin workspace 后，`skill://` 资源面与技能目录确实为空；打开时技能目录确实由该 workspace 实例投影。

### 10.3 主要风险

1. 安全风险：Mini 是 HTTP 服务；全能力 + Bypass + builtin workspace/plugins/hooks/stdio 让 API key 泄露升级为读写会话目录并可能执行本机命令。二进制默认回环；Compose 容器内非回环、宿主发布默认回环；不能把 Mini 暴露给不可信调用方。
2. 隔离风险：builtin workspace 默认按会话 `cwd` 隔离；kanban 使用会话级 `workspace.root`，同一 Git 顶层下的多个会话会共享一块板。不要把两者混成同一个关闭集，也不要再写成部署级 root。
3. 生命周期风险：Mini 空闲退役会在 cron 触发前关闭 host；不解决就等于 cron 不可靠。
4. 默认值风险：`ActorServiceConfig` 与 `HostCapabilities` 的默认语义相反；如果 profile 靠默认值推断，测试或遗漏构造点会得到全闭/全开错误结果。
5. 资源风险：每个会话 host 启用更多能力后，MCP 连接、插件、hooks 和 scheduler 的内存/句柄开销上升。
6. 运维风险：裸机 pgx 与 Compose pgx 是两条路径；文档、脚本和 smoke 必须分别覆盖，否则会再次出现「文档说支持、运行时没证据」。
7. 维护风险：若恢复内嵌 pgx，需要自维护 runner 和构建期校验；不恢复则要长期承担宿主 glibc/OpenSSL 约束。
8. 观测风险：`check-config` 不报告 v5 builtin/plugins/stdio/settings hooks 的开关；若启动日志也不打印 profile，运维无法从现有报告判断 Mini 与 Cluster 的能力差异。

## 11. 建议实施顺序

1. 先裁决第 9 节的 1、3、5、10、11、12、13、15、16、17、18、19；这些决定 profile、默认值、文档定位和验收范围。
2. 单独 PR 修 P0-01 与 `peri-swarm/src/store/postgres/vault_rekey.rs:26` 文案；不与实现混合。
3. 实现 `DeploymentCapabilityProfile`：Mini 显式选择 `MiniFull`，打开 `builtin_mcp`（若裁决 11 允许，builtin workspace 用 per-session cwd）、plugins、settings hooks、stdio MCP、`drive_cron_tick`；Cluster 行为不变。先解决 `ActorServiceConfig` 默认值权威问题，再补 profile 映射、Cluster 闭包、未知关闭名失败测试。
4. 处理 cron/空闲退役、kanban 看板根、`type=none` 宿主文件工具与安全边界；按第 9 节裁决落地。
5. 实现 mise supervisor 与失败提示；先在本机在线路径验收，再补离线预置。
6. 补网关镜像 smoke；再补 Compose README 最小流程。
7. 按 §8 顺序清理 P1/P2 文档；最后把本提案的裁决回写到 `design/60`、`design/65` 和部署 README。
8. 补 AskUserQuestion 在 Swarm 的请求处理（`elicitation/create` 或等价审批通道）与验收；支持前保持 `MethodUnsupported` 显式失败，不把失败当用户拒绝。

## 12. 参考

1. `docs/design/60-swarm-host.md`
2. `docs/design/63-swarm-environments.md`
3. `docs/design/65-swarm-session-scheduling.md`
4. `docs/design/67-sandbox-instance.md`
5. `docs/design/68-sandbox-vault-runtime.md`
6. `docs/design/03-meta-harness.md`
7. `docs/reference/swarm-agent-integration.md`
8. `docs/standards/environment-variables.md`
9. `peri-swarm/src/actor/runtime/host_open.rs`
10. `peri-acp/src/host/assemble/host_capabilities.rs`
11. `peri-acp-types/src/builtin_mcp/v5.rs`
12. `peri-middlewares/src/mcp/builtin/builtin_registry.rs`
13. `peri-middlewares/src/mcp/builtin/router.rs`
14. `peri-middlewares/src/mcp/upstream_proxy.rs`
15. `peri-middlewares/src/mcp/builtin/dispatch.rs`
16. `peri-acp/src/session/frozen.rs`
17. `peri-resources/src/sessions/remote/remote_execution.rs`
18. `deploy/peri-swarm-mini/`
19. `.github/workflows/release-mini-image.yml`
20. `docs/proposals/swarm-mini-static-simulation.md`
21. `docs/proposals/swarm-mini-doc-conflicts.md`
