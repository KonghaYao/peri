# Peri GUI 与插件体系综合架构研究

> 参考资料，不构成仓库设计或工程规则；与其他文档冲突时，服从代码、[docs/standards](../standards/index.md) 与 [docs/design](../design/README.md)。权威入口：[设计索引](../design/README.md)、[标准索引](../standards/index.md)、[功能目录](./feature-catalog.md)。
>
> 研究日期：2027-01-02。本文综合三份专题研究：[DeepSeek Harness 自定义 UI 与 GUI 工程模式研究](./deepseek-harness-ui-gui-research.md)、[Pi Roam 研究与 Peri 对照](./pi-roam-research.md)、[Swarm Mini、GUI 与插件体系边界研究](./swarm-mini-gui-plugin-boundary.md)。外部研究的证据标记沿用原文（已核实 / 推断 / 未验证）；Mini 现状以 T3 的源码核对为准。文中所有“候选 / 建议 / 路线”均为研究判断，**不是已批准设计**。

## 1. 目标与约束

### 1.1 用户诉求

1. 在 Peri 上增加类似 DeepSeek Harness 的自定义 UI / GUI 能力，以及配套的插件能力。
2. 以内部 `peri-swarm` Mini 为基础（本机部署、单进程、Managed Agents HTTP/SSE 接口）。
3. GUI 与插件体系要同 Mini 清晰分离：Mini 保持会话执行与持久事实权威，不吞并界面或插件运行时。

### 1.2 Peri 现行原则与硬约束

| 约束 | 含义 | 权威依据 |
| --- | --- | --- |
| 外部出口走 ACP，内部依赖走 MCP | 客户端与宿主交互经 ACP；外部能力进入 Agent 经 MCP 与工具准入。ACP 是本地宿主协议，不是 Mini 的公开网络接口 | [CLAUDE.md](../../CLAUDE.md)、[01 总体架构](../design/01-architecture.md)、[40 ACP 协议](../design/40-acp-protocol.md) |
| 单一 Agent 循环与单一事实源 | 执行语义只在 `peri-agent` RCRA；会话库保存 thread / 消息 / 冻结上下文，Swarm 状态库保存映射 / turn / item / 输入收据 / 注册表 / 审批 / artifacts 元数据；不维护第二套循环或第二本账 | [01 总体架构](../design/01-architecture.md)、[60 Swarm 宿主](../design/60-swarm-host.md)、[61 托管 API](../design/61-swarm-managed-api.md) |
| 模型不互漏 | 协议、领域、持久化、视图模型在边界处校验与转换，不跨层共享可变状态 | [CLAUDE.md](../../CLAUDE.md)、[架构契约](../standards/architecture-contracts.md) |
| 能力冻结 | MetaHarness 在会话创建时冻结能力与提示词，Middleware 按策略装配；宿主不加载用户 / 项目 / 插件提供的回调 | [03 MetaHarness](../design/03-meta-harness.md)、[04 Middleware](../design/04-middleware-system.md)、[21 插件选择](../design/21-plugin-selection.md) |
| 减少文件系统依赖 | 文件系统依赖下沉到 `mcp-packages` 层以下；能力分发优先网络化 MCP / 制品 | [CLAUDE.md](../../CLAUDE.md) |
| 数据库表结构须用户批准 | 任何新表、列、索引或 schema 版本变化都需说明理由并交用户裁决；禁止过渡设计 | [CLAUDE.md](../../CLAUDE.md)、[Swarm 宿主](../design/60-swarm-host.md) |
| 研究不越权 | 本轮只做文档研究：不改代码、设计、标准，不提交 git | 本任务约束 |

### 1.3 本文范围

本文只回答“GUI 与插件体系应该放在哪里、依赖什么契约、还缺什么、如何最小验证”。不提出已批准的数据模型，不设计新表，不预设 Web/桌面技术栈。

## 2. 外部模式提炼

### 2.1 DeepSeek Harness

**定位观察（已核实）**：`deepseek-ai/deepseek-harness`（命令 `dsh`）是 Cordis 驱动的“一切皆插件”Agent Harness，处于 developer preview；Web UI 是浏览器侧 Cordis 插件应用，Desktop 是复用完整 Web 应用的 Electron 壳；Host 持有权威状态，构建期生成严格 Remote 契约（一元 RPC HTTP POST + stream `/api/remote.mux` WebSocket）；持久会话日志与瞬时 live chunk 分离；审批结果是封闭集合且 fail-closed；Host 插件在宿主进程内执行，官方声明未安全审计。

| 可迁移模式 | 为什么适合 Peri | 落地位置（候选） |
| --- | --- | --- |
| GUI 是可组合客户端，不是执行主干 | 与 Peri“GUI 独立客户端、复用 ACP / Managed API”同向；GUI 装载失败不影响 Agent | 独立 GUI / BFF，不进入 Mini 或 `peri-agent` |
| Host 权威 + 显式线契约 + Client model 与渲染分离 | 契合“协议 / 视图模型不互漏”和单一权威；组件拿不到传输对象与内部实现 | GUI 侧引用公开线类型，不引入第二套 RPC 协议栈 |
| 持久事实与瞬时流分离，每个数据域定义恢复语义 | 与 TUI 的 committed / CurrentTurn / UI 状态、generation 与 history window 同向；避免全局 `resync()` 与第二事实源 | GUI 只从公开 API / SSE 重建；视图可重放 |
| owner 声明式扩展点 + 组件零内部上下文 + 生命周期回收 | 扩展点有明确所有者，卸载可撤销，UI 扩展不获得工具 / 模型 / 策略权限 | GUI 客户端内部 host（候选）；不放进 Mini |
| 审批封闭结果、fail-closed、单一策略写路径、呈现意图与答案解耦 | 可对照 Peri 交互 broker 的 `Unanswered` / `Failed` / `Rejected` 与一次结算；GUI 卡片只改呈现，不改答案语义 | 复用现有审批 / AskUser；扩展需走能力协商 |
| Desktop 每 Host 随机凭据、renderer 不见网关密钥 | 浏览器 / 页面不持有部署 Bearer，由受控后端持有凭据 | BFF 或桌面壳；Mini 仍保持回环信任 |
| 会话回放、真实组合、扩展卸载测试 | 与 Peri 先局部后全局、契约回归方向一致 | GUI 投影与扩展 host 的验收门禁 |

| 不可照搬模式 | 原因（对照 Peri 原则） |
| --- | --- |
| “一切皆插件”，包括 agent loop、工具注册表、会话日志 | 与单一 RCRA 循环、MetaHarness 冻结、MCP 准入冲突；会形成第二套控制面与扩展权威 |
| Host 插件在网关 / 宿主进程内执行、跨会话修改 profile、`plugin_manager` 可由模型调用 | Mini 以系统账号运行、权限为 `Bypass`、部署 Bearer 即全部权限；进程内第三方代码可获得网关权限与环境秘密；违反“宿主不加载外部回调” |
| 双半区包写进 Host 与浏览器，Slot / Theme / ConfigForms 直接耦合宿主内部服务 | Peri 现有“插件”是声明式能力包；UI 扩展必须与能力插件分开命名、分开权限、分开分发 |
| 把 Client-only 瞬时事件混入统一线缆事件联合 | Peri 已有 ACP 事件 schema 与历史窗口契约，持久与瞬时边界不同，不能照搬后污染 ACP |
| 直接复用 Cordis / Typert / pnpm 脚本安装链 | 技术栈与部署模型不同；生成链增加复杂度，且 pnpm 安装脚本等于本机代码执行 |

### 2.2 Pi Roam

**定位观察（已核实）**：Pi Roam 是 Earendil 于 2026-12-21 发布的 public alpha，位于 `earendil-works/pi` 的 `apps/roam/`，建在 `@earendil-works/chord` 与 `@earendil-works/pi-durable` 上，是自托管多人 Agent 工作空间；形态为本机 server + 每会话 worker 进程 + 浏览器页面；插件有 `server.ts` / `worker.ts` / `web.tsx` 三宿主 facet 与版本化契约；things 层把权限检查放在写提交同一事务、单写入者；UI 以已提交事实 + 流式尾部驱动；Agent 生成的 HTML widget 在独立 origin 沙箱 iframe 中展示；Alpha 明确无沙箱，角色不约束 shell，多人分享是核心产品承诺。

| 可迁移模式 | 为什么适合 Peri | 落地位置（候选） |
| --- | --- | --- |
| 以提交为中心的权限与数据：权限与写同事务、拒绝不泄露存在性、单一写入者、幂等提交后副作用、引用会消失 | 可直接作为 GUI / 插件持久数据的评审检查项；对应“会话 / turn 是唯一事实源，UI 只是投影” | 仅作为规则检查；Peri 不引入第三套 things / World 存储 |
| 已提交事实 + 流式尾部；行只在提交变化时重建 | 与 TUI committed/CurrentTurn 分层一致；GUI 不应按 token 重建权威模型 | GUI 客户端投影层 |
| 契约化 UI 扩展点：可替换 token、按位置 registry、按版本绑定契约 | UI 自定义不需要暴露内部领域对象；与 Peri MCP Apps 可并存 | GUI 客户端 host；版本与兼容独立管理 |
| 期望态与观察态分离、报告按执行代次围栏、列表 / 搜索不启动执行 | 与 MetaHarness 冻结、Swarm 无 live host 的只读视图语义一致；GUI 只读操作不得触发执行 | GUI 只读投影与 BFF 缓存约定 |
| 契约分面、导入边界测试、失败隔离并报告、代际回收 | 可借“清单 + 分面 + 版本 + 失败报告”的结构，但按信任域拆成不同系统 | GUI 扩展包与插件宿主各自的边界 |
| 工具专属 UI 用沙箱 iframe + host bridge + 受控消息 | 与 Peri 既有 MCP Apps（ACP facade、下游 Host 负责 iframe/CSP）方向一致 | GUI Host 或独立插件服务；不在 Mini 网关 |
| 暂存检查后启用、管理员策略、启动前检查、回滚 | 若未来有插件控制面可参考；但权威仍应是 Peri 部署配置与会话冻结策略 | 独立控制面（若获批） |

| 不可照搬模式 | 原因（对照 Peri 原则） |
| --- | --- |
| 同一插件横跨 server / worker / web 三信任域 | 受信服务端代码、Agent 能力装配、用户页面混在一个包，模糊权限与生命周期；Peri 要求协议 / 领域 / 持久化 / 视图模型隔离 |
| 多人角色、邀请链接、Radius 中继作为架构中心 | Mini 没有用户体系，部署级 Bearer 即全部权限，单一可信操作者、回环运行；多人协作是独立身份 / 授权 / 传输 / 威胁模型议题 |
| 角色权限模型当作沙箱，Alpha 无沙箱 | 角色只约束 Roam 对象，不约束 shell；浏览器界面隔离不等于执行隔离；Peri 的 hosted 沙箱是独立 `peri-sandbox` 服务 |
| things 层 / World 作为统一数据与权限模型 | Peri 已有两套权威存储与严格 schema 审批；引入第三套存储会造成权威分裂 |
| 每会话常驻 worker + Durable 作为第二运行时 | Peri 已有 RCRA、`peri-runtime`、Thread MQ、Swarm Turn 与恢复语义；不得引入第二套 Agent 循环或执行账本 |
| 本地 npm / 目录热重载与文件系统权限作为核心插件机制 | 与“减少文件系统依赖，推崇网络依赖”冲突；能力分发优先网络化 MCP / 制品 |
| Agent 直接改并热应用受信服务端插件 | 会绕过 MetaHarness 冻结、审批与信任边界；Agent 可生成沙箱化界面内容，不可改服务端执行逻辑 |

### 2.3 共同结论

1. **两者都把“UI 可组合”做成客户端层能力**，但 DeepSeek Harness 把插件扩展做到了 Host 进程内，Pi Roam 把插件绑成三宿主单包。Peri 只取“客户端侧声明式扩展 + 提交驱动视图”的部分。
2. **能力来源必须是可枚举、可冻结的配置与策略**。Peri 的 MCP + MetaHarness + 会话冻结已经是这条路线；GUI 或 UI 插件不能成为第二个能力权威。
3. **界面运行在浏览器不等于安全隔离**。第三方 UI 必须受控、可沙箱化、可撤销；执行侧的不受信代码必须离开网关与宿主进程。

## 3. Mini 现状与边界事实（以 T3 为准）

| 主题 | 已核实事实 | 对本文的含义 |
| --- | --- | --- |
| 调度模型 | Mini 不使用 `swarm-session` Rivet actor；单进程内 `LocalSessionDirectory` 按 `logicalId` 调度 `AcpSwarmService`，共用 `SessionFactory` 与进程内 ACP Host。Rivet 适配器属于 Cluster | 不能把 actor 寻址、`keep_awake`、`on_sleep`、跨副本在途接管当作 Mini 前提；GUI / 插件只依赖公开 HTTP 契约 |
| 网络面 | 公开面是 OpenAI Managed Agents HTTP/SSE 子集（契约头 `x-peri-swarm-contract: 2`）；ACP 是宿主内协议：TUI 用进程内 mpsc，外部编辑器可用 `peri acp` stdio，Mini 不暴露 ACP 网络端点 | GUI 接入 Mini 的合理候选是 Managed HTTP/SSE 客户端（可加 BFF），不是把 raw ACP 隧道塞进网关 |
| SDK 定位 | `@peri-code/sdk` 是宿主侧 ACP / Chat SDK，由宿主提供 transport 与 store，不是 Mini HTTP 客户端 | GUI 不能把 SDK 当作 Mini 后端客户端；它对应“本地 Peri 宿主 GUI”另一条产品线 |
| 存储与 schema | Peri 会话库与 Swarm 状态库为两套 PostgreSQL 协议库且 DSN 必须不同库；源码 `SWARM_STATE_SCHEMA_VERSION = 6`。Swarm 状态库没有 UI 面板状态表，也没有插件包 / 插件运行时表 | GUI / 插件状态不得顺手写入 `swarm_*`；需要新表 / 字段时另行获批 |
| 执行与恢复 | 公开身份 `logicalId`；同一会话同时只准入一个普通 turn（冲突返回 `409 turn_in_progress`）；无 live host 时只读投影可读，新输入重新附着，`update` / `delete` / `cancel` 返回 `502 session_resume_required`；`202` 仅表示受理 | GUI 必须显式呈现受理、执行、恢复、失败、取消等状态，不能把 `202` 或心跳当完成 |
| 现有插件 | 当前“插件”是 `~/.peri/plugins` 下的声明式能力包：manifest 提供 commands、agents、skills、MCP servers；`PluginMiddleware` 控制来源准入；无外部插件 runtime、无外部 hook 执行器；插件命令目前是路由占位透传 | 现有包可作能力声明 / 分发基础，但不是可执行插件平台；不能默认它能挂进网关 actor |
| 插件接口缺口 | Mini HTTP 没有插件列表 / 安装 / 启停 / 分配接口；`environment.plugins` 非空返回 `422`；Swarm 注册表无插件字段；`pluginSelections` 只能走原生 `POST /events`，官方 `events` 信封不支持 | GUI 的插件选择器 / 管理页没有现成公开契约；不能靠读取网关 `~/.peri` 目录冒充 API |
| 信任边界 | Mini 面向单一可信操作者，要求回环监听；部署 Bearer 即全部权限；无 CORS、TLS、用户鉴权、租户隔离、限流；`MiniFull` 打开 builtin MCP、stdio MCP、cron、plugins，会话权限为 `Bypass`（声明审批的 MCP 例外） | 浏览器不能直接持有部署 Bearer；GUI 之上若有多用户 / 公网需求必须另立安全设计 |
| 能力不对称 | ACP 独有或更丰富：配置项、输入队列、命令、`session/fork`、rewind、历史窗口、插件管理、MCP 控制等；Managed API 仅文本输入，无图片 / 文件附件，无计划 / 配置项 / 命令 / 队列 / 插件管理 / MCP Apps 投影 | GUI MVP 必须显式声明的能力缺口见第 5 节 |
| MCP Apps 现状 | 有 ACP facade 与协议实现，但 stock stdio 生产装配未注入 `SessionAuthorizationPort`，受控操作默认 `entitlement_denied`；仓库无 Web Host / iframe 实现，无 Mini HTTP 投影，TUI / SDK 不消费 | MCP Apps 只能算候选协议基础，不能声称已有可用的插件 UI 平台 |

## 4. 候选分层与边界（研究候选，不是已批准设计）

### 4.1 总体候选分工

```mermaid
flowchart LR
  Browser["浏览器 / 桌面壳"] -->|"同源或本地 HTTP"| BFF["GUI 前端 + 可选 BFF"]
  BFF -->|"Managed Agents HTTP/SSE（唯一公开协议）"| Mini["peri-swarm --mini"]
  Ext["UI 扩展（仅客户端 host）"] -.-> Browser
  Mini --> GW["网关 + 进程内 ACP Host"]
  GW --> Agent["Peri Agent RCRA：MetaHarness 冻结 / Middleware"]
  Agent --> Cap["MCP servers / Registry / 环境与 Sandbox / Vault"]
  Plugin["独立插件服务 / 宿主（候选，若需要）"] -->|"MCP 能力 + 明确 UI 协议"| Agent
  Plugin -.->|"UI 描述 / 资源"| BFF
```

> 虚线表示可选或待裁决关系。此图是研究示意，不是已批准架构。

### 4.2 GUI 候选边界

1. **独立 GUI / BFF 客户端**：GUI 经 Managed Agents HTTP/SSE 接入 Mini，读 `sessions` / `items` / `turns` / `subagents` / `artifacts`，经 `events` 提交输入、审批、AskUser 与取消；不直接读写 Swarm 状态库或 Peri 会话库，不调用 `peri-agent` 内部接口，不另建 Agent 循环。
2. **BFF 承担浏览器不宜承担的能力**：TLS 终止、CORS / 同源策略、用户鉴权、会话级访问控制、CSRF / Origin 校验、密钥隔离与日志脱敏；部署 Bearer 只保存在 BFF 服务端，不进入浏览器 Bundle、localStorage 或页面可读配置。
3. **UI 扩展仅限客户端 host**：若提供主题 / 布局 / 面板 / 节点渲染 / 设置卡等扩展，采用“声明式清单 + 版本范围 + owner 声明扩展点 + 客户端加载与 effect 卸载”的模型；UI 扩展不携带工具、MCP、模型、提示词或回调字段，不进入 `~/.peri/plugins` 与 MetaHarness 冻结流程，不获得网关密钥或宿主文件系统。
4. **状态归属**：视图投影、草稿、选中项、折叠 / 阅读状态、本地表单与 GenUI `$state` 归客户端 / BFF 本地状态；BFF 缓存必须可丢弃，不能成为第二事实源。持久会话事实只来自 Mini 的公开投影，恢复使用最后处理的持久 `item` `seq` 与 `gap` 重连。
5. **Mini 不加多人分享**：不在 Mini 上叠加账号、角色、邀请、租户；需要多人 / 公网时按独立身份、授权、传输与威胁模型另立项目。浏览器接入不能把部署 Bearer 当终端用户身份。
6. **远程 / 桌面鉴权候选**：本地 GUI 与本地 ACP Host 的连接鉴权可参考“每 Host 随机凭据 + 受控本地桥”；远程 GUI 经 BFF 持有网关凭据并实施用户认证。两者都不能把网关密钥暴露给页面或 UI 扩展。

### 4.3 插件体系候选边界

先把四类“插件相关物”拆开，避免术语与存储混用：

| 类别 | 回答的问题 | 当前 Peri 载体 |
| --- | --- | --- |
| 能力包（package） | 装了什么、来自哪里、版本与依赖 | 现有声明式插件包、MCP 声明、技能 / Agent / 命令资源 |
| 能力运行时（runtime） | 谁真正执行工具、后台任务、事件或 UI | 当前主要是 MCP server（stdio / HTTP）与独立进程范例（如 `@peri/memory-plugin`） |
| 能力接入（capability boundary） | Agent 如何发现、准入、调用能力 | MCP 连接、ToolSearch / ToolInvoke、审批、会话冻结 |
| 管理与分发（control plane） | 安装、启停、版本、来源、信任、分配、审计 | CLI / ACP / TUI 插件管理与 MCP Registry 客户端；Mini HTTP 尚无 |

候选边界：

1. **能力插件继续走 MCP + MetaHarness + Swarm 注册表 / 环境 / 沙箱**：工具、资源、订阅与外部能力经 MCP 准入，能力来源与提示词在会话创建时冻结；环境模板、Sandbox、Vault 各按既有职责使用；GUI 不是这些能力的注册者。
2. **可执行 runtime / 独立存储 / UI 作为独立插件服务或宿主**：若插件需要后台任务、事件、独立数据库、凭据或界面，应作为独立服务 / 进程 / 容器，通过 MCP 向 Peri 发布能力，通过明确的 UI 协议（GenUI / OpenUI 固定组件或 MCP Apps 类 iframe）向 GUI 发布界面；**不放入网关 actor 或 Swarm 状态库**，不直接读写 PostgreSQL，不持有网关 Bearer。
3. **不合并“插件注册表”概念**：MCP Registry（外部 MCP 目录安装）、插件 marketplace（安装到 `~/.peri/plugins`）、Swarm 注册表（Agent 定义 / 环境模板 / Automation）、Vault（沙箱出站凭据）、`@peri/memory-plugin`（独立 MCP 进程）、Dreaming（Swarm 内置规则整理）持久位置、权威与生命周期各不相同，保持各自职责。
4. **能力变更遵守冻结**：安装 / 启用 / 升级 / 回滚只影响新会话或下一次显式刷新 / 新宿主装配；不得在运行中的 turn 或 Reason 中偷偷改变工具目录与审批边界。UI 扩展热更新不得改变正在运行的会话能力。
5. **运行时隔离与最小环境**：第三方代码不进入网关 / ACP Host 进程；stdio MCP 子进程应使用最小环境，不继承网关部署密钥与数据库 DSN。当前 `spawn_stdio_transport` 的环境继承问题见第 6 节。

### 4.4 状态归属表

| 状态 / 数据 | 唯一权威 | 持久位置 | GUI / 插件权限 |
| --- | --- | --- | --- |
| 消息、工具调用、最终回答、冻结上下文、会话内 MQ | Peri Agent / Session Store | Peri 会话库 | 只经公开 API / 事件读取；不得直写 |
| 会话映射、输入收据、turn、审批事实、items、环境绑定、artifacts 元数据 | Swarm Mini | Swarm 状态库 | 只经 Managed API；不得直写 |
| 实时 token / delta | 当前宿主 / 网关内存流 | 不持久，重连由持久记录与基线重建 | GUI 作为易失尾部显示，不作为事实 |
| 会话列表 / 历史 / turn 终态 | Swarm 持久投影 | Swarm 状态库 + 只读视图 | GUI 只读消费，`seq` 为恢复游标 |
| 视图投影、草稿、选中、折叠、滚动、本地表单 | GUI 客户端 | 客户端 / BFF 本地 | GUI 拥有；不进 Swarm 表 |
| 跨设备 UI 偏好 / 协作文档（若未来需要） | 待定的独立服务 | 独立存储（非 Swarm / Peri 库） | 需单独立项与用户批准 |
| UI 扩展清单、版本、兼容范围 | GUI 客户端 host | 客户端分发 / 独立控制面 | 仅客户端；不进入能力冻结 |
| 插件包、安装记录、来源、版本 | 插件控制面（若存在） | 独立控制面存储 | GUI 仅展示；不读写网关本地目录冒充 API |
| 插件运行数据、索引、日志 | 插件服务 / 宿主 | 插件自有存储 | 不写 Swarm / Peri 库 |
| 插件凭据 / secret | 插件控制面或 secret manager | 独立凭据存储 | 不复用网关 Bearer 或前端；不默认假设 Vault 是通用插件密钥库 |
| 审批展示状态（弹窗是否打开） | GUI 客户端 | 客户端内存 | 以服务端 `required_actions` 为准；不得自行推断批准结果 |
| 模型可见能力、工具目录、提示词 | Peri Agent / MetaHarness | 会话冻结快照 | GUI / UI 插件不得注册工具或注入提示词 |

### 4.5 反模式清单

| 反模式 | 为什么应避免 |
| --- | --- |
| GUI / 插件另起 Agent 循环或直接持有会话执行权 | 第二执行者、双重写历史、工具 / 审批 / 取消语义漂移 |
| GUI / 插件直接读写 Swarm 或 Peri PostgreSQL | 绕过事务、幂等、turn 状态机、恢复证明与双库隔离 |
| 把 UI 状态、插件数据库或插件调度写进 `swarm_*` 表 | 混淆会话事实与展示 / 插件生命周期；需要未批准的 schema 变更 |
| 在网关 / ACP Host 进程内加载第三方插件或外部 hooks | 获得网关系统权限与环境秘密；违反“不加载外部回调” |
| 把插件来源 / 插件选择当作授权 | 选择只产生模型指引；`allowed_tools` 只能收窄，不能扩权 |
| 浏览器直接持有部署 Bearer 或直连 Mini | Mini 无 CORS / TLS / 用户授权；Bearer 可执行本机命令 |
| 把 `logicalId`、`request_id` 或会话 URL 当作认证凭证 | `logicalId` 是路由身份；审批必须校验当前会话与 request 绑定 |
| 依赖 `202` 或 SSE 心跳判断完成 / 存活 | `202` 只表示受理；死会话也发心跳；终态读 `turns` |
| 同位重试恢复旧执行或用正文去重 | 同键只重放收据不补执行；正文相同的新键会重复调用模型 |
| 把 MCP Registry、marketplace、Swarm 注册表、Vault 混为“插件注册表” | 持久位置、权威与生命周期完全不同 |
| 把 MCP Apps 直接嵌入网关或主 GUI 上下文 | 仓库不实现 iframe / CSP / Host；stock stdio 默认拒绝；隔离责任必须由 Host 承担 |
| UI 插件持有网关密钥、读写宿主文件或注册工具 | 突破信任边界，形成第二能力权威 |

## 5. 契约与缺口

### 5.1 GUI 所需但 Managed API 当前缺的能力

| 能力 | 当前 Managed API | 缺口与候选处理 | 是否需改 DB |
| --- | --- | --- | --- |
| 文本输入 / 幂等 / 取消 | 支持 `POST .../events`、`inputId` / `Idempotency-Key`、cancel；官方信封无键时每次生成一次性 ID | 客户端必须显式带键；恢复用新键并理解旧 Turn 结算 | 否 |
| 附件 / 多模态 | `ContentBlock` 仅 `Text`，官方 `input` 仅 `input_text` | 若要图片 / 文件附件，先扩公开输入契约与 Swarm 存储 / MCP 桥接；UI 不得伪造 | 扩输入契约可能需要；须先设计 |
| 配置项 | ACP 有 `session/set_config_option` / `update_config`；Managed API 无对应公开端点，`AgentDefinition` 部分属性只接受默认值 | 需要新增公开配置投影 / 更新契约，或首期不接受配置 UI | 视设计；可能仅需 API 投影 |
| 输入队列 / 命令 / 技能目录 | ACP 有 `session/input/*`、命令系统；Managed API 无公开入口 | GUI MVP 不假设具备；需新增投影或由 BFF 以公开 API 组合，不能读内部表 | 视设计；API 优先 |
| 计划 / 任务投影 | `ItemKind` 无独立 plan/todo；官方事件为子集 | GUI 计划面板需评估 raw item 是否足够，或提出新公开投影契约 | 可能无需新表 |
| MCP Apps | 仅 ACP facade，stock stdio 缺授权端口；无 Mini HTTP 路由、无 Web Host / iframe | 决定补 Managed API 投影、GUI 走 ACP，或首期不做工具内嵌 UI；不在网关直接塞 Apps facade | 否；新增公开契约与 Host |
| 插件管理 / 选择 | 无列表 / 安装 / 启停 / 分配 API；`pluginSelections` 仅原生 `POST /events`，官方信封不支持 | GUI 选择器需插件目录契约或独立控制面；不能读网关目录冒充 API | 否；控制面独立存储 |
| 审批 / AskUser | 支持当前 `request_id` 绑定、原生 AskUser 表单（1–4 题）；外部 MCP 表单 / URL 被拒 | 过期 / 已结算 / 送达失败分别建模；不得伪造答案 | 否 |
| 历史 / 恢复 | `items` / `turns` / `turns/{id}/items`、SSE 持久 `seq` + `gap`；无 live host 502 | GUI 按最后持久 `seq` 续读，终态以 `turns` 复核，502 提示恢复 | 否 |
| 子 Agent | 只读 REST 查询 | GUI 只观察，不据此创建 / 接管 | 否 |
| Artifacts | 列表 / 单读 / 删除 / 内容 Range / ETag；无上传、无 TTL/GC | GUI 只读与按契约删除；上传仅模型工具 | 否 |
| 鉴权 / CORS / TLS / 多用户 | 无 CORS、无 TLS、无用户体系、部署 Bearer 即全部权限 | BFF 承担 TLS / CORS / 用户鉴权 / 密钥隔离；Mini 保持回环 | 否 |
| 可观测 / 健康 | `/healthz` 只证明进程存在 | GUI 不把健康检查当模型 / DB / 沙箱就绪证明 | 否 |

原则：**能用公开 API 投影或客户端适配解决的，不靠改表**；确需新增 / 扩展公开契约的，先写清兼容与版本门禁，再谈存储。任何 schema 变更另交用户批准。

### 5.2 插件宿主契约要素与信任边界（候选检查清单）

1. **身份与声明**：插件 ID、版本、来源、作者 / 签名、依赖、支持的能力类型；与 MCP server 名、工具名、技能名、agent 名的命名空间和冲突规则分离。
2. **准入与选择**：安装 ≠ 准入，选择 ≠ 授权；工具可见性、审批与执行权限分别校验；`allowed_tools` 只收窄。
3. **生命周期与冻结**：安装 / 启停 / 升级 / 回滚对已有会话的影响明确；运行中 turn 的工具与审批边界不变；新能力只在新会话或允许的刷新点生效。
4. **运行时隔离**：第三方代码在独立进程 / 容器 / 沙箱；明确文件系统、网络、环境变量、CPU / 内存与退出清理；stdio MCP 最小环境。
5. **存储归属**：插件数据、索引、缓存、日志归插件宿主 / 独立存储；不写 Swarm / Peri 库，不拿 `metadata` 当插件数据库。
6. **凭据**：插件 secret 由控制面 / secret manager / 插件运行时管理；不复用网关 Bearer，不进入模型可见投影或前端。
7. **UI 扩展**：优先固定 GenUI / OpenUI 组件或 MCP Apps 类 iframe；不在主 GUI 上下文执行任意 JS；动作映射为正常用户输入或受控 API，不绕过 Agent / 审批。
8. **观测与失败语义**：调用、错误、版本变化可定位但不复制执行账本；版本不兼容、连接失败、授权缺失时显式失败并保持旧状态，不静默降权 / 扩权，不自动重试有副作用的工具。

## 6. 风险与已知不一致（待核验 / 单独立项，本轮不修复）

| 事项 | 证据状态 | 处理建议 |
| --- | --- | --- |
| Swarm 状态库 schema 文档写 v5，源码为 `SWARM_STATE_SCHEMA_VERSION = 6` | 已定位：源码 v6；`swarm-mini.md`、`deploy/peri-swarm-mini/README.md`、`swarm-agent-integration.md` 部分仍写 v5 | 按 `STD-INDEX-002` 分类，后续任务统一参考文档；设计文档以源码为准 |
| 多处文档称 Mini 允许 “settings hooks”，源码无对应 loader / capability，测试明确插件 hook 数据被忽略 | 已定位：文档与代码冲突；不能当作已有能力 | 单独立项裁决：删改表述或补实现；插件体系设计不得假设已有 hooks |
| stdio MCP `spawn_stdio_transport` 调 `envs(env)` 未 `env_clear`，可能把网关环境中的 `PERI_SWARM_API_KEY`、带密码 DSN、模型配置路径传给 MCP 子进程 | 静态推断，未运行验证；`scripts/mini.py` 注入这些变量 | 优先运行时验证；若确认，单独立安全修复与回归测试；不作为插件平台前置已解决项 |
| 插件命令仅路由占位透传；插件 manifest 部分字段（如 `outputStyles` / `options` / `settings`）无运行消费者 | 已核实 | 插件平台设计前先明确现状；不要把未消费字段当作已支持能力 |
| MCP Apps：有 ACP facade，但 stock stdio 默认拒绝，无 Web Host / iframe，无 Mini HTTP 投影，TUI / SDK 不消费 | 已核实 | 作为候选协议基础单独验证；补投影或走 ACP 需先设计 |
| `pluginSelections` 仅原生 `POST /events` 支持，官方 `events` 信封不支持；无插件目录查询；插件选择指引不进入公开 API 事件 | 已核实 | GUI 插件选择器需新契约或控制面；当前只能降级或不提供 |
| TUI GenUI 与 SDK OpenUI 两套围栏 / 组件库 / 提示词独立维护 | 已核实 | GUI 需要先选定一套渲染契约或明确双支持 |
| 插件安装无签名验证、marketplace 非自动后台刷新、插件 MCP pool 是装配期快照 | 已核实 | 不受信插件分发前必须补信任与刷新边界；不要默认已有插件市场安全 |
| Mini 无多用户 / 多租户 / CORS / TLS / 限流；生产多租户与真推理吞吐无验收 | 已核实 | GUI 首期按单操作者 + BFF；多人 / 公网另立安全与部署项目 |

## 7. 分阶段验证路线（候选，最小证明优先）

| 阶段 | 目标 | 可观察验收 | 明确不做 |
| --- | --- | --- | --- |
| P0 事实收敛 | 核对文档与源码差异，避免在错误前提上设计 | schema v5/v6、settings hooks、stdio MCP 环境继承、插件命令占位均有明确记录 / 复现步骤；需要修复的转独立任务 | 不在本轮改代码、参考文档或 schema |
| P1 GUI/BFF 垂直切片 | 只经公开 Managed API 打通“BFF → Mini HTTP/SSE → GUI” | 创建会话、流式首轮、追问、取消、审批、原生 AskUser、artifacts 列表 / 读取、子 Agent 只读查询可用；浏览器无部署 Bearer；Loading / 空态 / 错误 / 重试齐全 | 不改 Mini / schema；不做附件、配置项、命令、输入队列、插件管理、MCP Apps、多人 |
| P2 只读投影与恢复 | 验证“事实 + 游标”可重建同一视图 | 重启 Mini 后历史仍可读；SSE 用最后持久 `seq` 续读不重复 / 不丢 item；`gap` 后重连；`202` 不显示为完成；`409` / `502` 有独立 UI 状态；无 live host 只读不触发执行；终态以 `turns` 复核 | 不新增平行账本；不把 UI 轮次当权威 Turn；不写库 |
| P3 客户端 UI 扩展 host 最小契约 | 验证声明式 UI 扩展与固定 GenUI 渲染边界 | 扩展清单声明版本范围与所需数据 / 动作；版本不匹配 fail closed；卸载 / 重挂无残留；错误隔离可归因；组件拿不到网关密钥与内部上下文；GenUI 流式未闭合、链接校验、按钮只产生输入 / 受控前端动作；流式期间禁用动作 | 不加载 Host 代码；不注册工具 / 提示词 / MCP；不在主上下文执行任意第三方 JS；不做插件市场 |
| P4 外部 MCP 插件边界原型 | 不改 Mini、不改 schema 验证能力插件路径 | 独立 HTTP MCP server 经会话声明接入：工具发现、ToolSearch / ToolInvoke、`allowed_tools` 收窄、`require_approval`、重连 / 关闭 / 故障可观察；插件生命周期不依赖 Swarm 表；验证 stdio MCP 最小环境（拿不到 API key / DSN） | 不把插件塞进网关 / 状态库；不做 hooks；不做插件控制面与签名分发 |
| P5 条件阶段：插件服务 / 控制面 / MCP Apps | 仅在用户批准边界与存储模型后推进 | 独立控制面提供只读目录 / 版本 / 来源 / 安装启停最小契约，幂等、权限、审计与失败语义明确；插件服务自有存储与凭据；MCP Apps 在独立 GUI Host 验证 iframe / CSP / 授权拒绝 / 工具回调 / 审批；若走 Mini HTTP，先有公开投影设计 | 未获批不新增表 / 列 / 索引；不把插件定义塞进 `swarm_agents` / 环境模板；不把 Apps facade 直接塞进网关 |

## 8. 需要用户裁决的开放问题

1. **GUI 定位**：单用户本机桌面 / Web 应用，还是浏览器多用户服务？只接 Swarm Mini（HTTP/SSE），还是同时支持“本地 Peri + ACP / SDK”的另一条产品线？两条通道意味着两套历史 / 事件 / 审批适配。
2. **MVP 契约范围**：是否接受 Managed API 当前限制（仅文本、官方事件子集、无配置项 / 输入队列 / 计划投影 / MCP Apps / 插件管理）？必须新增哪些公开接口，归入 `docs/design/61` 扩展还是独立 GUI 适配层？
3. **认证与部署边界**：是否采用 BFF 持部署 Bearer？用户认证、会话级授权、CSRF / CORS、TLS、日志与密钥管理由谁负责？是否仍保持 Mini 回环监听？
4. **自定义 UI 范围**：主题 / 布局 / 面板 / 设置等静态扩展，还是包括 Agent 生成的 GenUI 或第三方页面？工具专属 UI 是否采用 MCP Apps？先选定 GenUI / OpenUI 还是双支持？
5. **插件定义**：目标只是现有声明式能力包（skills / agents / commands / MCP），还是需要第三方可执行 runtime、后台任务、事件、独立存储与 UI？是否需要 hooks（若需要，必须面对“不加载外部回调”与 Mini `Bypass` 的冲突）？
6. **插件控制面与存储归属**：插件目录、安装记录、版本 / 来源、签名与信任由谁管理？独立插件服务的数据库 / 对象存储 / 凭据 store 是否独立？是否允许在 Swarm 状态库新增表 / 列（须明确批准）？
7. **插件分配与生效时机**：全局 / 项目 / 用户 / 会话级？升级是否只影响新会话？跨设备 UI 偏好或草稿归 GUI 服务、插件服务还是独立服务？
8. **插件运行时隔离**：stdio MCP / 插件进程继续由 Peri Host / Mini 拉起，还是独立 OS 账号 / 容器 / 沙箱？网关环境是否在子进程前清除敏感变量？最低安全契约是什么？
9. **文档不一致与安全问题优先级**：schema v5/v6 文档修订、settings hooks 裁决、stdio MCP 环境继承验证、MCP Apps 授权端口，哪些先做、由谁做？

## 9. 证据索引

### 9.1 专题研究

- [DeepSeek Harness 自定义 UI 与 GUI 工程模式研究](./deepseek-harness-ui-gui-research.md)：Cordis 插件应用、Web Client 分层、Slots、Remote 契约、审批与验证门禁；developer preview 版本时效说明。
- [Pi Roam 研究与 Peri 对照](./pi-roam-research.md)：三宿主 facet、things 层、每会话 worker、已提交 + 流式尾部、沙箱 HTML widget、多人分享边界。
- [Swarm Mini、GUI 与插件体系边界研究](./swarm-mini-gui-plugin-boundary.md)：Mini 源码核对、网络与存储边界、现有插件机制、GUI 候选方案、能力缺口、反模式与风险（本文 Mini 事实的主要依据）。

### 9.2 权威设计、标准与参考

- [设计索引](../design/README.md) · [标准索引](../standards/index.md) · [架构契约](../standards/architecture-contracts.md) · [文档规则](../standards/documentation.md)
- [总体架构](../design/01-architecture.md) · [配置来源](../design/02-configuration-authority.md) · [MetaHarness](../design/03-meta-harness.md) · [Middleware](../design/04-middleware-system.md)
- [工具系统](../design/20-tool-system.md) · [插件选择](../design/21-plugin-selection.md) · [MCP 准入](../design/22-mcp-admission.md) · [MCP Apps](../design/25-mcp-app-relay.md) · [MCP Registry 客户端](../design/32-mcp-registry-client.md)
- [ACP 协议](../design/40-acp-protocol.md) · [ACP stdio](../design/41-acp-stdio.md) · [交互 Broker](../design/43-interaction-brokers.md) · [宿主 SDK Chat](../design/44-sdk-chat.md) · [SDK 执行归属](../design/45-sdk-ownership.md) · [TUI 数据流](../design/50-tui-data-flow.md)
- [Swarm 宿主](../design/60-swarm-host.md) · [Managed API](../design/61-swarm-managed-api.md) · [Swarm 注册表](../design/62-swarm-registry.md) · [环境 / MCP / Vault](../design/63-swarm-environments.md) · [会话调度](../design/65-swarm-session-scheduling.md) · [Sandbox 实例](../design/67-sandbox-instance.md) · [Vault 运行时](../design/68-sandbox-vault-runtime.md)
- [Memory plugin](../design/70-memory-plugin.md) · [Swarm 历史 / 记忆库](../design/72-swarm-agent-stores.md) · [Swarm Dreaming](../design/73-swarm-dreaming.md)
- [Swarm Mini 本机运行](./swarm-mini.md) · [外部 Agent 接入](./swarm-agent-integration.md) · [MCP 生态](./mcp-ecosystem.md) · [功能目录](./feature-catalog.md)

### 9.3 未验证项

- 三份专题研究的运行时验证均有限：DeepSeek Harness 与 Pi Roam 基于官方文档 / README 阅读，未安装运行、未审计源码；Mini 结论为静态源码与设计核对，未启动真实 PostgreSQL / 模型 / GUI。
- stdio MCP 子进程环境继承为静态推断，需真实 Mini 运行时验证。
- 本文所有候选分层、契约与阶段路线均需后续设计评审、契约核对与用户批准；不构成现行设计或实施范围。
