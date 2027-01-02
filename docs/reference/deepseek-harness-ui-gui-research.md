# DeepSeek Harness 自定义 UI 与 GUI 工程模式研究

> 参考资料，不构成仓库设计或工程规则；冲突时服从代码、[docs/standards](../standards/index.md) 与 [docs/design](../design/README.md)。权威入口：[设计索引](../design/README.md)、[标准索引](../standards/index.md)。
>
> 研究访问日期：2027-01-02。研究对象：DeepSeek AI 的开源 Agent Harness `dsh`（[deepseek-ai/deepseek-harness](https://github.com/deepseek-ai/deepseek-harness)，官方文档站见[架构文档](https://deepseek-harness.github.io/deepseek-harness/en/reference/index)）。访问日读取的是仓库 `master` 文档与对应文档站页面，未固定 `master` commit SHA；已核实的发布页为 `dsh-v0.3.0-rc.5` Pre-release，并标注距 `master` 有 700 个提交。仓库自述处于 developer preview，明确提示会出现破坏兼容的变更。
>
> 证据标记：**已核实**指访问日实际抓取的官方仓库/文档站页面所见；**推断**指基于证据的分析或向 Peri 的映射；**未验证**指本次未取证的缺口、仅来自搜索摘要或第三方的信息。第三方插件只作生态观察，不等同于官方能力或稳定接口。

## 结论摘要

| # | 结论 | 主要依据 | 对 Peri 的含义（候选，不是已批准设计） |
| --- | --- | --- | --- |
| 1 | DeepSeek Harness 是 DeepSeek AI 开源、MIT 许可的 Agent Harness `dsh`，基于 Cordis 的“一切皆插件”组合，处于 developer preview；不是模型、不是单一聊天页，也不是通用推理中间件。 | [仓库 README](https://github.com/deepseek-ai/deepseek-harness)、[SAFETY.md](https://github.com/deepseek-ai/deepseek-harness/blob/master/SAFETY.md)、[架构文档](https://deepseek-harness.github.io/deepseek-harness/en/reference/index) | 研究对象身份明确；同名泛化文章与社区分支不纳入研究。 |
| 2 | GUI 只是可组合 profile 中的一种执行面：Web UI 是浏览器侧 Cordis 插件应用，Desktop 是复用完整 Web 应用的 Electron 壳；还有 headless、SDK（`sdk`/`sdk-preset`/`sdk-minimal`）、`acp`、`cua-mcp` 等非 GUI/其他组装。`dsh-client-modules` 自述是 Web GUI 栈的可选能力，不属于 agent-loop 主干。 | [official-bundles README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/util/official-bundles/README.md)、[Client Modules](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/client-modules)、[Desktop README](https://github.com/deepseek-ai/deepseek-harness/blob/master/apps/desktop/README.md) | GUI 应是独立客户端/独立组装，不进入 Peri Agent 核心，也不进入 `peri-swarm` Mini 进程；Peri 已有能力插件语义不受影响。 |
| 3 | 自定义 UI 的核心不是“改前端源码”，而是四层分离：Host 权威状态 → 生成的严谨 Remote 契约 → React-free Client model → Conversation 目标快照 → 类型化 Slots 渲染；组件拿不到 `ctx`、传输对象或其他功能插件实现。 | [Web Client 架构](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/web-client)、[Web Client Slots](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/slots)、[Conversation 组装](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/conversation)、[API Gateway](https://deepseek-harness.github.io/deepseek-harness/en/reference/api-gateway) | 与 Peri“协议/领域/持久化/视图模型不互漏”“业务规则单一权威”的方向一致；应借鉴分层与 owner 声明式扩展点，而不是照搬 Cordis/TS 工程栈。 |
| 4 | 流式与恢复分两条事实通道：会话日志是模型可见事实与回放的唯一来源；瞬时 token 流只是进程内直播，重连时由 durable settlement 内嵌的 compact stream 重建。不同数据域各自定义基线/替换/补页语义，没有全局 `resync()`。 | [架构文档](https://deepseek-harness.github.io/deepseek-harness/en/reference/index)、[Web Client 架构](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/web-client)、[Conversation 组装](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/conversation)、[Connection README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/client/connection/README.md) | 与 Peri TUI 的 generation/序号校验、committed/CurrentTurn/UI 状态分离、历史窗口契约同向；GUI 应复用 ACP 历史/事件与 Swarm 持久投影，不另建 UI 账本。 |
| 5 | 扩展模型是“双半区”：Host 侧 Cordis 插件声明 `dsh.bundle.patch`，按 profile 的 bundle 顺序叠加 patch；可选浏览器半区在 `package.json` 声明 `dsh.client`，由 Client Modules 扫描并生成启动图。Host 插件在宿主进程内执行，位于工作区沙箱之外；官方安全声明明确“未经过安全审计”。 | [插件打包教程](https://deepseek-harness.github.io/deepseek-harness/en/develop/basic/publish)、[插件管理器 README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/boot/plugin-manager/README.md)、[设置卡片 Cookbook](https://deepseek-harness.github.io/deepseek-harness/en/reference/cookbook/adding-a-settings-card)、[SAFETY.md](https://github.com/deepseek-ai/deepseek-harness/blob/master/SAFETY.md) | “进程内 Host 插件/一切皆插件/模型可改 profile”与 Peri 的 RCRA 单一循环、MetaHarness 冻结、MCP 边界和 Mini 信任模型冲突；只可把客户端 UI 扩展作为独立层研究，不能把 DSH 插件机制塞进 Mini 或 Peri Agent。 |
| 6 | 可迁移的工程模式集中在：单一权威 Host、生成式契约与配对 Host/Client 面、显式声明的 slot 所有权与 effect 生命周期、fail-closed 交互结果与仅日志审计、按数据域定义恢复语义、真实组合与录制回放测试门禁、Desktop 每 Host 随机凭据与独立运行时 profile。 | 见“关键工程模式”各条及证据清单 | 可形成 GUI 方案的设计约束与验证清单；所有接口与协议改动仍是候选，需另行获批与核对 Peri 现行契约。 |

## 1. 研究对象与版本

### 1.1 身份核实（已核实）

- 官方仓库为 `deepseek-ai/deepseek-harness`，README 自述“DeepSeek Harness (`dsh`) is an open-source agent harness developed by DeepSeek AI”，采用 everything-is-a-plugin 架构并由 Cordis 驱动，引用论文 *A Programming Paradigm for Spatiotemporal Composability*（[仓库 README](https://github.com/deepseek-ai/deepseek-harness)）。
- 入口命令为 `npx @deepseek-ai/dsh web`，默认在 `http://127.0.0.1:3080` 启动 Web UI；本地启动会打开默认浏览器，SSH 启动只打印地址，`--no-open` 可禁止打开。从仓库源码运行使用 `pnpm install && pnpm run build && pnpm dsh web`（[仓库 README](https://github.com/deepseek-ai/deepseek-harness)）。
- 许可与安全姿态：SAFETY 文档写明 experimental developer-preview、未经过安全审计、不得视为安全或生产就绪，并以 MIT License 提供（[SAFETY.md](https://github.com/deepseek-ai/deepseek-harness/blob/master/SAFETY.md)）。
- 已核实的发布页为 `dsh-v0.3.0-rc.5`，标记 Pre-release，并显示距 `master` 有 700 个提交（[release 页面](https://github.com/deepseek-ai/deepseek-harness/releases/tag/dsh-v0.3.0-rc.5)）。发布日期未在该页抓取文本中显示；第三方追踪称 2026-12-23，未独立核实。第三方追踪还提到 0.4.x 预发布，本次未在官方页面核实。

### 1.2 同名与近名候选（辨别）

| 候选 | 证据 | 处理 |
| --- | --- | --- |
| `deepseek-ai/deepseek-harness`（官方，命令 `dsh`） | 官方 GitHub 组织、README、文档站、发布页安全声明均指向同一项目；具备 Web/Desktop/TUI/插件/SDK 等完整组成 | **选为研究对象**；最符合“自定义 UI 与 GUI 能力”的可验证对象 |
| “DeepSeek Harness 是社区对 DeepSeek 模型调用中间件的统称”类文章（如 `12.cycwty.com` 搜索结果） | 仅第三方文章声称，无官方仓库或文档对应；与已核实官方项目定义冲突 | 排除；视为不可靠或 SEO/生成内容的同名混用 |
| 社区 fork / 增强版（如 `hy-sde/deepseek-harness`、`deepseek-harness-plus`、社区桌面构建等） | 搜索结果自述跟踪或复刻上游，非 `deepseek-ai` 组织 | 不作为官方事实；仅说明生态存在衍生版本 |
| `HenryZ838978/deepseek-harness`（“Protocol-layer harness for DeepSeek”） | 第三方同名仓库，自述 Python 探针栈，与官方项目无关 | 排除 |
| `deepseekharness.wiki`、`deepseekharness.dev` 等聚合站 | 搜索摘要包含 DSBench、前缀缓存、人员背景等官方文档未见的营销性断言 | 未验证，不采用为事实 |

### 1.3 版本敏感性与研究方法

- 官方 README 明示 developer preview 且“THERE WILL BE COMPATIBILITY-BREAKING CHANGES”；发布页与 `master` 相差 700 个提交，说明文档站/prose 描述的 `master` 行为可能晚于任何已发布 rc。本文引用的包名、类名、字段名和扩展点都是**版本观察**，不是稳定 API 承诺。
- 本次只读取官方仓库 README/文档与官方文档站页面，未克隆仓库、未逐文件审计源码、未安装运行、未评估性能与安全强度；社区插件只抓取了少量 README 作生态样例。
- 每条关键结论给出处；在“证据清单与未验证项”中集中列出访问日期与缺口。

## 2. 产品组成与职责边界

### 2.1 组装单元：Cordis、profile、bundle

- **Cordis**：底层插件框架。插件向共享 Context 贡献服务、类型化事件和可逆副作用；注册随插件卸载自动撤销。官方称产品每部分都是插件，包括模型适配器、工具注册表、会话日志以及 agent loop 本身，因此都可由配置替换；“不存在需要打补丁的特权内核”（[架构文档](https://deepseek-harness.github.io/deepseek-harness/en/reference/index)、[事件系统](https://deepseek-harness.github.io/deepseek-harness/en/develop/framework/events)）。
- **profile**：位于 `$DSH_HOME/profiles/<name>` 的具名组装，保存 `package.json` 中的 `dsh.profile.bundles` 有序组合、树外插件依赖，以及用户自己的 `cordis.patch.yml`。官方 `PROFILE_TEMPLATES` 列出的随附 profile 模板为 `web`、`headless`、`acp`、`sdk`、`sdk-preset`、`sdk-minimal`、`cua-mcp`，另有 Desktop 保留的 `desktop` profile（[official-bundles README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/util/official-bundles/README.md)、[Desktop README](https://github.com/deepseek-ai/deepseek-harness/blob/master/apps/desktop/README.md)）。
- **bundle**：可分发的 Cordis 配置层与所挂载代码。`package.json` 的 `dsh.bundle.patch` 指向一个或多个 patch 文件，声明“贡献什么”；profile 决定“按何种顺序组合哪些 bundle”（[插件打包教程](https://deepseek-harness.github.io/deepseek-harness/en/develop/basic/publish)）。
- **patch 层顺序**（已核实）：各 bundle patch 按 `dsh.profile.bundles` 顺序应用 → profile 自己的 `cordis.patch.yml` → 机器级 `$DSH_HOME/cordis.patch.yml` → 命令行 `--patch` overlay（按 argv 顺序）。后层按行胜出，patch 替换目标行完整 `config`，不做深合并（[插件打包教程](https://deepseek-harness.github.io/deepseek-harness/en/develop/basic/publish)）。

**观察**：DSH 把“核心能力”和“界面形态”都放进同一组合模型，但官方文档明确区分核心包与 Web GUI 栈：`dsh-client-modules` 自述为 Web GUI 栈的可选能力、不属于 agent-loop 主干，并是 `dsh-host-webserver` 的消费者（[Client Modules](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/client-modules)）。这是“GUI 可插拔但不侵入执行主干”的官方结构依据。

### 2.2 核心职责表（已核实）

| 组成 | 职责与边界 | 关键来源 |
| --- | --- | --- |
| 核心包 `packages/core/*` | `core/session`、`session-store`、`session-data` 拥有 `SessionEvent`、追加日志与数据接缝；`system-prompt` 组装提示词与工具 schema；`tools` 是范围化工具注册表与受保护执行管线；`agent` 是接口与注册表；`agent-loop` 是默认驱动；`scope` 提供按 Agent 范围注册原语；`llm/llm` 是消息/流词汇与适配器接缝 | [架构文档](https://deepseek-harness.github.io/deepseek-harness/en/reference/index) |
| 三类事件域 | **Session events**：追加进日志并通过 `session/event` 广播的持久事实；**Agent events**（`agent/*`）：携带 live `Agent` 的观察/拦截点；**Capability events**（`fs/*`、`tools/*`、`telemetry/*`）：给接缝挂策略和适配器，不导入 loop | [架构文档](https://deepseek-harness.github.io/deepseek-harness/en/reference/index) |
| Turn/Step 执行 | 一个 step = 一次模型请求及其调用的工具；turn = 零个或多个 step，从首个输入被认领前开始，到无欠账时关闭；`turn/*`、`step/*`、消息与 `tool/*` 是持久 Session 事件，其余是 live 扩展点；`agent/assistant-stream` 是进程内 start/chunk/end 帧，Web Session-follow 适配器是其唯一远端消费者 | [架构文档](https://deepseek-harness.github.io/deepseek-harness/en/reference/index) |
| 会话日志 | 模型所见上下文的唯一来源，`deriveMessages()` 从日志投影模型历史；`assistant/message` 内嵌产生其内容的 compact timed stream；`assistant/attempt` 保留失败/重试/取消/流出错结算但不进入模型历史；规则是“Model-visible means logged”；日志有版本化 generation 与相邻迁移链，已提交 generation 路径不可重命名/替换/删除 | [架构文档](https://deepseek-harness.github.io/deepseek-harness/en/reference/index) |
| 能力接缝 | 可替换能力由 Service Definition / Service Provider / Consumer 三角色组成；一处 provider 替换可移动整个产品行为（如文件系统与子进程一起指向远端沙箱，Bash/PTY/LSP 随迁） | [架构文档](https://deepseek-harness.github.io/deepseek-harness/en/reference/index) |
| Web Client | 浏览器侧 Cordis 插件应用；Client Modules 装载插件图，API Gateway 提供类型化 Host 通信，Slots 组合 React UI，Conversation 把 Session 历史窗口变成目标自有视图 | [Web Client 架构](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/web-client) |
| Desktop | Electron 壳，启动私有 Desktop Host 与完整 dsh Web 应用；拥有保留 profile `$DSH_HOME/profiles/desktop` 与独立包/锁文件；与 CLI 共享产品数据但不共享可执行包、插件激活或 `node_modules` | [Desktop README](https://github.com/deepseek-ai/deepseek-harness/blob/master/apps/desktop/README.md) |
| 非 GUI 表面 | `headless` 一次性运行；SDK 用同名 `dsh` CLI 以 `sdk`/`sdk-minimal` profile 启动；`acp` 为随附 profile 模板，且 `acp` 是启动必需条目之一 | [架构文档](https://deepseek-harness.github.io/deepseek-harness/en/reference/index)、[App Boot README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/boot/app-boot/README.md) |

## 3. 自定义 UI 与 GUI 的实现方式

### 3.1 客户端形态、启动与打包（已核实）

- **Web UI**：`dsh web` 提供本地浏览器应用；Web UI 指南描述首次使用需在 Settings → Models 配置密钥、选择 workspace，之后会话中执行读写文件、运行命令、委托工作与计划，并在当前权限策略要求时先请求审批（[Web UI 指南](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/user/guide/index.md)）。Web 客户端是浏览器侧 Cordis 应用，由独立加载的插件组装（[Web Client 架构](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/web-client)）。
- **Desktop**：Electron 主进程用 Electron Node 模式启动共享 profile runner 与完整 Web 应用；窗口立即加载打包 Web 入口 `dsh-app://app/`，等待 Host boot injections 后在同一 document 内激活客户端插件。Web 拥有 RPC 与 streams；桌面载体只把本地页面连接到已认证 Host；Node IPC 负责 boot injections、就绪、致命错误和关闭。Desktop 默认监听 OS 分配端口，可由 profile 配置覆盖（[Desktop README](https://github.com/deepseek-ai/deepseek-harness/blob/master/apps/desktop/README.md)）。
- **宿主/服务器关系**：Web 静态资源、插件 bundle 与 API 由 Host Web server 提供；`/plugins` 路由与 index 注入由 `ClientModuleRegistry` 供给（[Client Modules](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/client-modules)）。Desktop 仍走 Web 的已认证 HTTP API 做插件管理（[Desktop README](https://github.com/deepseek-ai/deepseek-harness/blob/master/apps/desktop/README.md)）。
- **发布形态**：npm 启动包 `@deepseek-ai/dsh` 启动 Web profile；Python/TypeScript SDK 复用同一 `dsh` CLI 与 profile 机制；Desktop 在签名资源内携带完整 dsh 生产运行时、捆绑 pnpm/Node/Python 等，并把 Electron 壳、对应 dsh 运行时和 pnpm 作为同一签名更新单元，版本始终一致（[架构文档](https://deepseek-harness.github.io/deepseek-harness/en/reference/index)、[Desktop README](https://github.com/deepseek-ai/deepseek-harness/blob/master/apps/desktop/README.md)）。

### 3.2 宿主–客户端分层与数据流（已核实）

Web Client 架构文档给出六层所有权（[Web Client 架构](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/web-client)）：

| 层 | 主要 owner | 职责 |
| --- | --- | --- |
| Host 应用 | 业务服务与 `packages/api/*-controller` Host 入口 | 权威状态、持久化、mutation 顺序、访问策略、stream 生产 |
| 传输与 API 组装 | `client/connection`、`api/gateway`、`api/remotes` | 建立 Client generation，暴露生成的 `ctx.remote` 方法与 stream，转发选定 Cordis event，承载取消与结果 |
| Client model | `api/session-controller/client`、`api/workspace-controller/client` | 维护 React-free 的 Host 状态镜像，处理 stream/unary 竞态，拥有对象 identity 与订阅，暴露收窄的 command service |
| UI 适配器 | `client/ui-session`、`client/ui-workspace` | 把 model observable 转成 root 或 Provider 绑定的 Session Slot source，拥有视图级导航与状态策略 |
| Conversation 数据 | `client/ui-conversation`、目标包（`ui-chat`、`ui-trajectory` 等） | 把标准事件与 compact 历史 Assistant run 汇编成各目标独立快照，拥有共享会话壳与输入流 |
| 组合与渲染 | `client/ui-slots`、`client/ui-renderer`、`client/ui-layout`、功能 UI 包 | 声明扩展位置、派生组件 props、把 observable 绑定成 React hook、挂载最终树 |

依赖方向固定为 `Host state → Remote transport → Client model → UI adapter → Conversation/presentation → Slots → React`；用户操作沿闭包了注入 Client service 或生成 Remote 命名空间的回调返回。**展示组件绝不接收 Cordis `ctx`、传输对象或其他功能插件的实现**（[Web Client 架构](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/web-client)）。

#### Remote 通信与 stream（已核实）

- **契约生成**：业务服务用 Typert 的 `@Remote` / `@RemoteScope` 标记暴露给 Client 的方法；构建期从 Host 的 `ts.Program` 严格分析签名、类型图、lookup/context 与源码位置，生成 Host 描述符、运行时编解码器、Client 声明合并和 source map。Client 侧 `api-remotes` 只选择一个子集挂载；功能包依赖生成的 service face，不依赖 Gateway 实现或 Host 运行时入口。复杂对象不能直接过线，需经 `TypertLookupMap` 与默认解析 provider（如 `Agent` 参数在线上成为 `agentId`）（[API Gateway](https://deepseek-harness.github.io/deepseek-harness/en/reference/api-gateway)）。
- **传输**：一元 RPC 走 `POST /api/<namespace>/<method>`（JSON，可带 multipart 字节附件）；flow/stream 走 `@Remote({ mode: 'stream' })`，由 Gateway 通过复用的 `/api/remote.mux` WebSocket（或进程内载体）逐项交付，Client 得到带 `send/end/dispose` 的 `RemoteStreamHandle` 并可向 Host 上行；上行项经生成 codec 校验。业务需要的非 RPC 响应注册精确 Fetch 路由。分层为 `remotes → gateway → connection → webserver`（[API Gateway](https://deepseek-harness.github.io/deepseek-harness/en/reference/api-gateway)）。
- **generation 与重连**：内部 `$events` 逻辑 stream 是 Connection generation 的唯一来源；开头的 `ready` 帧携带 Host home，并在 Host 监听器挂好之后、任何 controller 基线读取之前建立 generation。物理 WebSocket 恢复与逻辑 `RemoteStream` 重开分开：每个 stream 在 Connection 发布可用 generation 时重开自己的逻辑源；载体失败可重试，业务错误/畸形 opening item/协议违例对所属逻辑流是终态。重试采用 50%–100% 抖动，上限从 500 ms 逐级到 10 s；浏览器 offline/online 有独立暂停/恢复规则（[Connection README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/client/connection/README.md)）。
- **按数据域恢复，没有统一 `resync()`**：durable Session journal 校验逻辑序号范围，并在每个 generation 的 opening snapshot 替换窗口，`page()` 供更早历史与缺口修复；Session control 与 Workspace stream 断线时保留最后值，重连后用完整 baseline 原子替换；普通转发通知不重放；有状态域必须自带 baseline、cursor 或显式查询（[Web Client 架构](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/web-client)）。
- **浏览器信任边界**：每个 Host RPC 方法与 WebSocket stream 都要求已认证 Peer（`PeerScope` 含 `principal`、`interactions`、`signal`）。默认 Token 插件通过 `GET /connect?token=...` 换取签名 API Cookie（API 连接默认 `interactions=none`，页面为 `answer`）；HTTP/WS 共用认证。`/api` 与匿名路线在凭据校验前先做来源校验：Host 必须是 loopback、等于监听绑定 IP 或匹配 `trustedHosts`；带 Origin 时必须同 authority；`sec-fetch-site: cross-site` 拒绝。文档明确 `dsh web --host 0.0.0.0` 不支持。plain HTTP 监听器无法给 cookie 标 `Secure`，存在明文传输风险（[Connection README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/client/connection/README.md)）。

#### Client model 与 Conversation 组装（已核实）

- `api/session-controller` 的 Client 侧组织为 `ClientSessions → SessionManager → Session`：`ClientSessions` 提供 `ctx.sessions`、引用、Session scope 与稳定 `SessionBinding`；`SessionManager` 拥有列表基线、实时列表/控制更新、懒加载 Session、投影存储、子 Agent 目录与冲突排序；每个 `Session` 拥有一个连续逻辑事件窗口（`SessionEventLikeEntry`）、分页、follow、prompt/control 状态与可观察快照。`follow()` 首帧包含当前 header、tail page、cursor 与完整投影基线；每个物理 generation 用该快照原子替换保留窗口，之后标准 live event 按序号追加。文档明确“host/client 配对不是第二份业务事实源”（[Web Client 架构](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/web-client)）。
- 每个 `SessionEventLikeEntry` 要么是持久 `SessionEvent`，要么是 Client-only 瞬时 `assistant/live-chunk`。`ui-conversation` 把它们交给每个 Session 一个 `ConversationNodeAssembler`，按注册的 **Event Definition** 逐条匹配持久或瞬时事件，以稳定 `(kind, id)` 关联并折叠确定性 State；**Location** 从持久边界事件派生 Turn/Step 坐标；**View Definition** 为目标（如 Chat、Trajectory）产生增量 builder 与目标自有最终快照；**Group Definition** 派生分组、分段与摘要。Chat 与 Trajectory 可识别同一事件族，但各自保留 Definition State 与最终节点载荷，不共享最终展示模型（[Conversation 组装](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/conversation)）。
- 实时增量与历史回放共用同一事件匹配/更新接口：live chunk 是 Client-only 瞬时事件，重连基线把活动进程内 compact stream 展开为同样的瞬时事件；持久 `assistant/message`、`assistant/attempt` 内嵌完整 compact stream 供历史回放，历史分页不把已结算消息展开成 live delta。窗口更新路径分为 replace、prepend older page、append live event；增量失败时重放完整已加载窗口并替换所有 active target。每来一个标量事件/打包 run，匹配成本是 `O(D)`（D 为已注册 Definition 数），Definition 不得在普通 append 路径扫描完整窗口/Context/节点集合（[Conversation 组装](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/conversation)）。

### 3.3 状态、视图与自定义 UI 组合：Slots（已核实）

- **声明即契约**：`SlotMap` 是编译期注册表，包通过 declaration merging 声明 key、cardinality、scope、owner props、keyed props 与可选 slot 级 inject face；运行时声明是渲染该位置的组件上的 `children` 条目。一个存活 entry 只拥有一个声明；向未声明 slot 注册或重复声明已在别处拥有的子 slot 会在插件激活时报错。`root` 是唯一内建声明，也是唯一由 Cordis service 自身渲染的 key（[Web Client Slots](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/slots)）。
- **基数与作用域**：cardinality 有 `single`（优先级胜者）、`list`（按必需 `id` 与 `order`）、`keyed`（owner 派发 `entryKey`）、`chain`（按优先级选第一个非空 `select(owner)` 并作为 `matched` 渲染）、`hoc`（包裹 owner children 的层）；scope 有 `root`、`session-maybe`（可无 Provider 渲染）、`session`（必须有 Session 绑定）。`priority` 是遮蔽/选举顺序，普通增量贡献应使用新 id/key，避免无意覆盖内置单元（[Web Client Slots](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/slots)）。
- **所有权与生命周期**：注册与声明遵循 Cordis effect 生命周期；释放 entry 会移除贡献并递归折叠其声明的子 slot；想向别的包拥有的 slot 贡献时使用 `ctx.slots.inject(key, callback)`，回调在每次声明存活时运行，owner 折叠时撤销 effect，owner 重新挂载时再次运行（[Web Client Slots](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/slots)）。
- **组件输入受控**：组件可收到 owner 值与标准 scope 值（`PropsRuntime`）、授权的子渲染器（`PropsRenderSlots`）、声明 store 的 selector/action（`PropsStore`）、注册 `inject` 工厂的私有数据/回调/observable hooks（`InjectFace`）、locale `t`、chain 选中值、hoc children。标准 hook（`useSessions`、`useSession`、`useSessionStatus`、`useWorkspaces`、`useTheme`、`useConversation`、`useInput`、`inputActions` 等）由适配器按 scope 提供。`inject` 工厂在插件的 `apply` 世界运行，可闭包注入 Cordis service，但只向组件返回其所需 JSON 兼容数据/回调和 `hooks` 隔间；**组件不接收 `ctx`，也不直接调用 `useSyncExternalStore`**（[Web Client Slots](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/slots)）。
- **样式归属与范围**：`data-slot` 标识位置，`data-plugin` 标识提供内容的包；不同包名会结束外层包的样式作用域，供 scoped styles 使用。`ui-renderer` 才是唯一把裸 observable 经 `useSyncExternalStore` 绑成 hook、拥有 React context 并渲染根树的包（[Web Client Slots](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/slots)、[Web Client 架构](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/web-client)）。
- **内置扩展位置示例**（已核实）：`conversation.session.header.actions`、`conversation.chat.node`（按 keyed `kind`）、`conversation.chat.markdown.fence`（hoc，按 fence language keyed）、`conversation.chat.user.before`（chain）、`conversation.composer`（chain）、`conversation.approval.detail`、`conversation.plan-review.actions`、`conversation.input.*`、`settings.general.group`、`plugins.detail.actions/badge/section`、`sidebar.panellist.actions` 等；完整层级见文档（[Web Client Slots](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/slots)）。Slots 文档还明确功能包之间只能 `import type` 其他功能包的声明，不能运行时 import/re-export 彼此的值；跨包行为用注入服务，跨包 UI 用 Slots（[Web Client 架构](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/web-client)）。

### 3.4 主题、布局与自定义项（已核实）

- **主题模型**：`ui-theme` 支持 `light`/`dark`/`system`，以及文本、代码、终端分别设置字体与字号；选择持久化在 `ui-theme` 设置命名空间（本地 provider 默认写 `$DSH_HOME/cordis.patch.yml`）。插件发布不可变 `ThemeSnapshot`，`ui-layout` 把快照应用到 document；组件在 CSS 中读取 `--dsw-*` token，通过全局 `useTheme(selector)` 读当前快照，不自行管理主题状态（[ui-theme README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/client/ui-theme/README.md)）。
- **第三方主题**：组合方可通过 `ctx.theme` 注册主题 id 与 alias-token overrides，按注册顺序折入当前快照；`ThemeDefinition.icons` 可按 `ICON_SYMBOLS` id 替换整套 SVG 图标。文档明示替换标记的可信级别等同注册插件代码（[ui-theme README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/client/ui-theme/README.md)）。
- **布局与设置页**：侧栏面板列表、Session 面板、设置导航、通用设置分组都通过声明的 slot 列表扩展；设置卡片 Cookbook 说明用 `Config` schema 的 `.volatile()` 字段声明实时配置，表单由插件页 owner 提供 `form.state` 与 `form.mutate(operations, expectedRevision)`，Host 校验完整 Config 并经 ConfigEditor/volatile HMR 应用（[Web Client Slots](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/slots)、[设置卡片 Cookbook](https://deepseek-harness.github.io/deepseek-harness/en/reference/cookbook/adding-a-settings-card)）。
- **交互接管**：`conversation.composer` 是 generic chain；业务包可在某个 Remote waterfall 请求 pending 期间临时安装一个 takeover 条目，selector 必须是 owner 值的纯函数，`matched` 传给组件；请求状态、监听器、回复编码与专属子 slot 归业务包自己，不塞进 `SessionSnapshot` 或核心包。普通交互（提问/计划审阅）继续使用原有渲染，CUA 审批通过该 chain 呈现固定审批（[ui-conversation README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/client/ui-conversation/README.md)、[用户交互](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/user-questions)）。

### 3.5 审批与用户问答：交互接缝（已核实）

- **用户审批**（`dsh-user-approval`）：`ApprovalOutcome` 是封闭集合 `allowed-once | rejected | cancelled | unavailable`，调用方 fail-closed，只有 `allowed-once` 是授权；缺失、非拥有、抛错或返回不符合词汇的 answerer 都归一为 `unavailable`。每个请求获得新的 `ApprovalRequestId`，在 `ctx.approval.request()` 中要求请求会话处于打开的 turn 内，追加 `approval/asked` 与匹配的 `approval/decided` 审计事件对；这对事件只进日志，不进入模型 transcript（[User Approval](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/approval)）。
- **按会话策略**：`ApprovalPolicy` 为 `ask` 或 `never`；`ask` 委托给组合的 `approval/request` answerer waterfall（无答案默认 `unavailable`），`never` 在分发任何 answerer 前确定性返回 `rejected`，后注册的 `prepend` 也无法绕过。生效值是会话日志最后一条 `approval/policy` 事件，回退到服务配置；`setApprovalPolicy(session, policy)` 是唯一写路径，因此回放能重建覆盖值。策略完整含义进入 cache-safe 运行时上下文快照；策略变化会在保留历史后追加一份新完整快照，不触碰承载渲染后系统提示词的 `system/message` 节点（[User Approval](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/approval)）。
- **请求形状**：`ApprovalRequest` 省略工具参数，只用 `callId` 关联已流式呈现的工具调用，避免第二份参数漂移；`displayReason` 承载请求方拥有的本地化展示文本，`reason` 保留审计文本；`signal` 中止会把问题结算为 `cancelled` 并丢弃迟到答案。UI answerer 只为它拥有的 agent 作答；调用方（如 `dsh-tools`、`dsh-tool-bash`）消费封闭结果并 fail-closed。审计对写入失败时请求仍拒绝，避免未记录的决策（[User Approval](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/approval)）。
- **用户问题**（`dsh-user-questions`）：提供与 provider 无关的问题词汇（`AskUserQuestionRequest`、`AskUserQuestionItem`、`AskUserQuestionOption`、`AskUserQuestionAnswer`）与 agent-scoped `user-questions/request` waterfall。`AskUserQuestionIntent` 的 `plan-review` / `approval` 只改变呈现方式，不改变选项标签与调用方决策规则，**不认识的 tag 由 UI 退回通用流程，答案编码完全相同**；`approval` intent 要求单个阻塞问题、互异的拒绝/批准/可选成对记住标签，拒绝多选与定时等待（[用户交互](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/user-questions)）。
- **定时问答与迟到回复**：`askTimed` 的前台等待以工具调用卡为键；Client 通过 Remote stream `attachWait` 认领等待，超时后返回 `{ pending: true, callId }` 而不取消 Turn。Session 投影 `userQuestions` 只从已有事件折叠 `active`/`settled`，不记录等待、焦点或截止状态；`continued` 问题只能经 `answer` Remote 回答，回复以 `user-question-reply` 来源进入用户消息队列。关闭面板不发送任何内容。文档特别写明：共享读者不得回答审批问题，未来审批面必须保持无 `wait`/`timeout` 或另设 owner-only 门（[用户交互](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/user-questions)）。

### 3.6 插件与扩展模型（已核实）

#### 声明与加载

- **插件形态**：Cordis 插件是导出 `apply(ctx, config?)` 的 TypeScript/JavaScript 模块（也支持对象或 `Service` 类形态）；`inject` 声明依赖，框架等依赖就绪后加载；通过 `ctx` 注册的事件、工具、定时器等在卸载时清理，需显式清理的资源用 `ctx.effect()` 返回 disposer（[第一个插件](https://deepseek-harness.github.io/deepseek-harness/en/develop/basic)）。
- **Host 插件包与 profile**：可安装分发物是声明 `dsh.bundle.patch` 的 npm 包；`dsh plugin --profile <name> add` 把包操作转发给 profile 目录的 pnpm，并在成功后将 bundle 追加到 `dsh.profile.bundles`。没有 `dsh.bundle` 的包只作为普通依赖安装，不激活层。`engines.dsh` 或 `@deepseek-ai/dsh*` peer 范围在安装与 profile 启动/重组时校验；不满足的 bundle 被拒绝或跳过，精确版本豁免记录在 profile 自己的 `compatibility.json`（[插件打包教程](https://deepseek-harness.github.io/deepseek-harness/en/develop/basic/publish)、[App Boot README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/boot/app-boot/README.md)）。bundle 还可声明 `dsh.bundle.platforms`，不支持的 Host 跳过整个层并保留选择状态（[App Boot README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/boot/app-boot/README.md)）。
- **Web 插件双半区**：包在 `package.json` 声明 `dsh.client`（`platform: 'web'`，可选 `inject` 边与 `immediately`）并导出构建好的 `./client`。Client Modules 的 Node 半扫描 Host Loader entry 中声明 `dsh.client` 的包，组合 `window.__DSH_BOOT__` 的 `WebBootGraph`（entries、bootstrap/application 批量 combo、release 版本/commit），在 `/plugins` 提供按 revision 的单资源或多资源组合脚本并注入 index；浏览器半 `ctx.modules` 是 lazy CommonJS 表，先注册 bundle factory，再按 Cordis service 注入决定激活顺序，全部 roster 稳定后由 `ui-renderer` hydrate 启动 DOM 并调用 `renderSlot('root')`（[Client Modules](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/client-modules)）。
- **浏览器半区挂载约束**：Client Modules 只把包的浏览器半挂在说明符恰为裸包名的 Loader 行上；从子路径导出的行永远不带半区，所以拆成多行的 bundle 要把浏览器半留在根行，它注册的页面随根行关闭而消失。`./client` 必须是 lazy-CJS 工厂格式（仓库内 `clientBundle` 预设生成，仓外需自行复现该构建）（[设置卡片 Cookbook](https://deepseek-harness.github.io/deepseek-harness/en/reference/cookbook/adding-a-settings-card)）。
- **HMR 与版本**：`dsh-hmr` 可监视 profile manifest、patch 文件、bundle 层与 `--patch` overlay，并在配置启用时热重组合；Client 侧 `dsh-client-hmr` 推送 graph 快照，bundle 重建按 mtime/ctime/size 派发 rev。页面仅在 Host 仍服务同 boot release 时应用新 graph，release 变化等页面刷新；首次 GET 缓存组合脚本，source map 不影响启动（[Client Modules](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/client-modules)、[App Boot README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/boot/app-boot/README.md)）。

#### 插件管理器、隔离与信任边界

- **管理能力**：Web 侧栏 Plugins 页面与 `plugin_manager` 工具可启停单个插件行、选择/安装/移除 bundle、查看详情与版本。插件开关只写 profile 的 `cordis.patch.yml` 最后匹配 override（仅当偏离 bundle 层时才记录）；bundle 开关修改 `dsh.profile.bundles` 顺序（启用追加到末尾，会改变配置优先级）；安装失败恢复 `package.json`/`pnpm-lock.yaml` 快照；更新/回滚有失败恢复与 `restart-required` 原因（[插件管理器 README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/boot/plugin-manager/README.md)）。
- **安全性关键事实**：profile 变更跨会话持久，**已安装 Host 代码在进程内执行，位于工作区沙箱之外**；依赖构建脚本批准是另一道独立门（pnpm `allowBuilds`）。文档明确 Git 安装的 build-script allowance 等于允许包代码在安装时以本机权限执行，应只信任并 pin commit。`plugin_manager` 工具每一步都要求 `danger-full-access` 或对该次调用审批；在更低沙箱模式下 `ask` 请求审批，`never`/拒绝/取消/不可用审批通道会阻止执行；该工具默认不在多数 Web preset 启用，只对 Agent Mode/Legacy 等特定 preset 开启（[插件管理器 README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/boot/plugin-manager/README.md)、[插件打包教程](https://deepseek-harness.github.io/deepseek-harness/en/develop/basic/publish)）。
- **隔离现实**：Host 插件是同一 Node/Electron 进程内的 Cordis 插件，没有进程级隔离；兼容性检查是防误装/防版本错配，不是恶意代码沙箱（App Boot README 明言“These checks are not a sandbox against malicious package code”）。Client Modules 有可选的 script isolation 与样式生命周期，但这是启动/资源作用域机制，不是浏览器安全沙箱；页面仍与主应用同源运行，主题图标替换与自定义 CSS 被官方描述为“可信如注册插件代码”（[App Boot README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/boot/app-boot/README.md)、[Client Modules](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/client-modules)、[ui-theme README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/client/ui-theme/README.md)）。SAFETY 声明项目未经安全审计，第三方插件与配置应由用户审查（[SAFETY.md](https://github.com/deepseek-ai/deepseek-harness/blob/master/SAFETY.md)）。

#### 生态观察（第三方，非官方，仅作参照）

- `cyk1009/dsh-plugin-custom-ui`（已抓取 README）：通过 `cordis.patch.yml` 插入一行 Host 插件（`lib/index.js` 提供 `Config` schema 与 settings 命名空间）加浏览器半区 `lib/client.js` lazy-CJS bundle；浏览器侧使用 `ctx.configForms.get("custom-ui")`、`ctx.theme.overrideTokens(...)`、设置页 slot 与 `<style>` 注入自定义 CSS。README 明确是独立社区插件、适配 `0.2.1-rc.2`，并提醒 settings/slot/theme 属于客户端插件面，升级 DSH 需回归（[仓库](https://github.com/cyk1009/dsh-plugin-custom-ui)）。
- `deepseek-harness-genui`（第三方插件聚合页的 README 摘录，未直接审计源码）：宣称 Agent 生成普通 React + TypeScript 交互界面，经构建/检查后以 Inline/Canvas/fullscreen 或 TUI localhost 链接呈现；生成的代码在沙箱运行，工具调用与外部 HTTPS 路由须预先声明、未声明调用被阻断，任务状态/临时链接授权 7 天过期；仅支持 Web 完整能力与 TUI 链接降级（[聚合页](https://dshplugin.me/plugins/deepseek-harness-genui)）。这是社区对“Agent 生成 UI”的探索，不是官方核心能力。
- 其他搜索结果摘要提到：同时提供 Host `src/` 与浏览器 `src/client/`、通过官方 slot 注入的便利套件；三列/元素尺寸编辑插件；只把 Web GUI 放进原生窗口、不实现第二套聊天或 RPC 桥的桌面壳插件。本次未逐页抓取，仅记录生态方向：**社区自定义 UI 的主路径是官方 Slot/Theme/ConfigForms 接口 + 双半区包，但依赖的是高频变化的预览接口**。

## 4. 关键工程模式提炼

以下每条按“证据 → 机制 → 可迁移性/代价”组织。“可迁移”是研究判断（推断），不表示 Peri 当前已具备或已批准实现。

### 4.1 UI 是可组合的 profile/客户端，不是执行主干

- **证据**：`PROFILE_TEMPLATES` 把 `web`、`headless`、`acp`、`sdk`、`sdk-preset`、`sdk-minimal`、`cua-mcp` 列为随附 profile 模板；Desktop 拥有独立 `desktop` profile；`dsh-client-modules` 自述为 Web GUI 栈可选能力、不属于 agent-loop 主干且是 webserver 消费者（[official-bundles README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/util/official-bundles/README.md)、[Client Modules](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/client-modules)、[Desktop README](https://github.com/deepseek-ai/deepseek-harness/blob/master/apps/desktop/README.md)）。
- **机制**：执行能力（模型、工具、会话、审批、沙箱）留在 Host 核心；界面只是读取事件、发送命令的另一种客户端组装。同一核心可被 Web、Desktop、headless、SDK、ACP 等表面驱动，GUI 栈的装载失败不影响非 GUI profile。
- **可迁移性/代价**：与 Peri“GUI 与 `peri-swarm` Mini 分离”“外部出口走 ACP”高度同向（推断）。迁移的是**边界**而非 Cordis/profile 架构本身；若 Peri 采用多客户端，应复用 ACP/Managed API 契约而不是在 Mini 内增加 UI profile。代价是每个客户端面都要维护协议适配与会话视图，但避免了核心分叉。

### 4.2 Host 权威 + 生成式严格契约 + 配对 Host/Client 面

- **证据**：API Gateway 文档描述 `@Remote` 装饰器、构建期严格分析并生成 Host 描述符、schema、Client 声明与运行时 codec；Client 只通过 `ctx.remote` 调用，业务组件依赖生成 face 而不依赖 Gateway 实现；Host 控制器决定持久状态与 mutation 结果，Client model 维护最新可用投影（[API Gateway](https://deepseek-harness.github.io/deepseek-harness/en/reference/api-gateway)、[Web Client 架构](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/web-client)）。
- **机制**：把“可以跨线的业务调用”显式标记并由编译器/生成器校验签名、lookup 与 codec；Host 与 Client 分属不同 `ts.Program`，不共享运行时入口；未标记方法不进入生成的 Client 类型与运行贡献。调用时 Gateway 从当前注册表解析 descriptor 与 live service，不缓存业务对象；非 owner Peer 还要过 `remoteAccess.decide()`，被拒前不解析 lookup、不激活 Agent（[API Gateway](https://deepseek-harness.github.io/deepseek-harness/en/reference/api-gateway)）。
- **可迁移性/代价**：直接对应 Peri 的“协议/领域/持久化/视图模型不互漏”和“同一规则一份接口 + adapter”（推断）。Peri 已有 `peri-acp-types` 与 ACP 线类型，不需要引入 Typert/TypeScript 生成链；可借鉴的是**显式白名单式导出、生成/共享线契约、Host 与客户端类型面隔离、调用前鉴权与参数校验**。代价是生成链与严格签名限制会增加开发摩擦，但把跨层漂移变成构建错误。

### 4.3 React-free Client model + 目标中立的 Conversation 汇编 + 类型化 Slots

- **证据**：Web Client 的六层所有权明确把 UI 适配、Conversation 数据、Slots 组合分开；组件不接收 `ctx`/transport/其他功能插件实现；Conversation 的 Event/Location/View/Group Definition 各自拥有 State 与目标快照；Slots 的声明、cardinality、scope、effect 生命周期与 `Context` 隔离（[Web Client 架构](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/web-client)、[Conversation 组装](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/conversation)、[Web Client Slots](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/slots)）。
- **机制**：把“传输状态、业务投影、视图状态、React 渲染”按所有者拆开；扩展点由渲染位置的拥有者声明，贡献者不能凭空挂钩；所有 UI 扩展以声明与 effect 为生命周期单位，卸载即撤销。Conversation 把持久事件与瞬时事件统一为可重放的定义匹配，但每个 view target 只读自己的 snapshots。
- **可迁移性/代价**：高度契合 Peri“视图模型不得泄漏协议/领域模型”和 TUI 单一快照发布（推断）。迁移到 GUI 时可取：owner 声明式扩展位、组件零 `ctx`/零 transport、独立于框架的查询模型、每个渲染目标自有 projection。代价是抽象层数与类型纪律较高；Slots 文档的扩展规则、字段所有权和 HMR/卸载测试是必要配套。若直接照搬 React 实现细节则会与 Peri 的 Rust/TUI 及 Web 技术选择耦合（推断/需改造）。

### 4.4 持久日志与瞬时流分离，模型可见即已记录

- **证据**：架构文档规定 `SessionEvent` 持久日志是模型上下文唯一来源，`deriveMessages()` 从日志投影模型历史；“Model-visible means logged”；`assistant/message` 内嵌完整 compact timed stream，`assistant/attempt` 保留失败/重试但不进模型历史；`agent/assistant-stream` 只是进程内 start/chunk/end，其唯一远端消费者是 Web Session-follow 适配器；Conversation 文档说明重连基线展开活动 compact stream、历史分页不展开已结算消息；审批审计对 `approval/asked`/`approval/decided` 只进日志不进模型 transcript（[架构文档](https://deepseek-harness.github.io/deepseek-harness/en/reference/index)、[Conversation 组装](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/conversation)、[User Approval](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/approval)）。
- **机制**：把“可重建事实”和“实时展示增量”拆成两种承诺；流式 token 不需要逐条落库，持久结算保留足够紧凑证据（含时间边界）以在重连/分页后重建同一 Assistant 视图；失败尝试也有持久结算但不污染模型历史。日志 generation 采用只增不覆盖的方式迁移。
- **可迁移性/代价**：与 Peri TUI 的 committed/CurrentTurn/UI 状态、`step_committed`/`attempt_suspended`、history window 与 generation 校验同向（推断；参见 [TUI 数据流](../design/50-tui-data-flow.md)）。迁移原则：GUI 视图必须能由持久事实 + 规定的瞬时事件重放得到同一结果，重连/翻页与实时追加产出相同语义；不可持久化的状态（阅读提醒、焦点、等待认领）应明确留在 Host 内存或客户端，不进对话日志。**需改造点**：DSH 把 Client-only 瞬时事件放进同一个 `SessionEventLikeEntry` 联合类型；Peri 现有 ACP 事件 schema 对持久与瞬时已有严格区分，不能直接把“UI 瞬时事件进线缆”引入 ACP，应先核对 `peri.eventSchema: 2` 与历史窗口契约（推断，见 [ACP 协议](../design/40-acp-protocol.md)）。

### 4.5 每个数据域定义恢复语义，generation 握手先于基线

- **证据**：Connection 的 `$events` 在 Host 监听器挂好之后、controller baseline 读取之前用 `ready` 帧建立 generation；物理 socket 恢复与逻辑流重开分离；durable journal 用 opening snapshot 替换并用 `page()` 补洞；control/workspace stream 以完整基线替换；普通通知不重放；不存在万能 `Runtime`/`HostFrame`/`resync()`（[Connection README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/client/connection/README.md)、[Web Client 架构](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/web-client)）。
- **机制**：把“连接是否活着”和“每个业务数据如何恢复”分开；每个 Client model 明确自己属于 replace、resume 还是重新查询；generation 使迟到的旧流结果不能覆盖新基线。
- **可迁移性/代价**：Peri TUI 已有 generation/epoch 校验、快照发布、history window 游标与 gap 修复（[TUI 数据流](../design/50-tui-data-flow.md)）；GUI 客户端应沿用同类纪律，而不是建立全局“重载一切”的同步器（推断）。代价是每个流/查询都要写清恢复矩阵与竞态测试，客户端状态机复杂度上升；收益是重连、取消、乱序有明确可测语义。

### 4.6 交互接缝：封闭结果、fail-closed、呈现意图与协议解耦、owner 限定

- **证据**：`ApprovalOutcome` 封闭且 fail-closed；`ask`/`never` 策略在分发前生效并有唯一写入路径；每次审批写只进日志的审计对且要求打开 turn；请求省略工具参数只用 `callId` 关联；`AskUserQuestionIntent` 只改呈现，未知 tag 回退通用流程且答案编码不变；定时问题只适用于 `ask_user_question` 投影，审批/计划审阅不得定时或被共享读者回答（[User Approval](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/approval)、[用户交互](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/user-questions)）。
- **机制**：把“谁可以决策、决策结果是什么、如何审计、如何呈现”拆成不同层；核心只认封闭结果，UI 通过 answerer waterfall 参与，呈现意图是可忽略的 tag，安全关键决策不允许被通用定时/共享路径捎带。
- **可迁移性/代价**：Peri 现行[交互 Broker](../design/43-interaction-brokers.md) 已有可信 owner、一次结算、`Unanswered`/`Failed`/`Rejected` 区分及会话/执行代次绑定；DSH 值得对照的是**封闭词汇、单一策略写路径、仅日志审计对、呈现意图与答案编码解耦**。若为 GUI 增加结构化呈现或计划审阅卡片，可研究 tag 式意图与未知降级，但审批/提问协议与 ACP 方法变更需单独评估，不能绕过 Peri 现有 `session/request_permission` 与 `elicitation/create` 的会话路由和安全不变量（推断，未决）。

### 4.7 声明式 UI 扩展：owner 拥有位置，贡献者拥有 effect

- **证据**：Slots 的 `SlotMap` 声明拥有 cardinality/scope/owner props/inject；未声明或重复声明激活期失败；`ctx.slots.inject` 随 owner 声明存活；组件只收到派生 props；`data-plugin` 支持按提供包的作用域样式；每个 registry 在测试中要求 HMR-safety（卸载贡献 fiber 并断言清理）（[Web Client Slots](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/slots)、[docs/testing.md](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/testing.md)）。
- **机制**：扩展点不是全局事件字符串或任意 DOM 注入，而是由 UI 位置拥有者声明的类型化契约；每个贡献绑定 effect 生命周期，能被安全卸载/重载。
- **可迁移性/代价**：适合 GUI 自定义布局/面板/设置/节点渲染（推断）。可借鉴“声明 + 所有权 + 生命周期 + 样式归属”四件套；不一定需要 React/Cordis。代价是必须为核心 UI 维护稳定的 slot 契约与兼容性策略，否则扩展生态会锁死内部重构；DSH 自身仍处于预览且只给了历史例外说明，说明契约维护成本真实存在（[Web Client 架构](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/web-client)）。

### 4.8 双半区插件 + 组合层管理：能力很强，信任代价也最高

- **证据**：bundle patch + profile 层序；`dsh plugin --profile add` 由 pnpm 管理树外依赖；`engines.dsh`/peer 兼容检查与 `compatibility.json` 豁免；平台声明；插件管理器快照恢复、build-script `allowBuilds`、操作锁、更新回滚；Host 代码**进程内、沙箱外**；启用该工具的 preset 中 `plugin_manager` 可由模型调用且跨会话持久修改 profile；SAFETY 未审计声明（[插件打包教程](https://deepseek-harness.github.io/deepseek-harness/en/develop/basic/publish)、[插件管理器 README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/boot/plugin-manager/README.md)、[App Boot README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/boot/app-boot/README.md)、[SAFETY.md](https://github.com/deepseek-ai/deepseek-harness/blob/master/SAFETY.md)）。
- **机制**：用组合层而不是 fork 核心来定制产品；用版本/平台门禁与快照恢复约束生态；把安装期代码执行单独列为用户批准项。但它也让插件获得与宿主同等的代码执行与全局配置权。
- **可迁移性/代价**：**整体不适合 Peri**（推断）：Peri 的能力扩展已由 MCP + 会话冻结的插件选择/MetaHarness 管理，且 `04-middleware` 明示宿主不加载用户、项目或插件提供的回调，[21-plugin-selection](../design/21-plugin-selection.md) 明示不自动注册外部市场、不执行插件清单或设置文件中的 Hook；再引入 in-process Host 插件会形成第二套控制面并绕过会话冻结（[04 Middleware](../design/04-middleware-system.md)、[21 插件选择](../design/21-plugin-selection.md)）。可迁移的只有**客户端 UI 扩展的清单/兼容/启停/失败恢复设计**，且应保持客户端侧，不进 Mini、不进宿主进程。代价/风险见 5.3。

### 4.9 Desktop 作为薄壳复用 Web 应用：独立 profile、独立运行时与宿主凭据桥

- **证据**：Desktop 启动私有 Desktop Host 与完整 Web 应用；Electron 每个自有 Host 生成新随机凭据，经私有 IPC `desktop-auth` 交付，Host 创建 owner Peer 与 Desktop 认证 Provider，renderer 只收 boot data 不收凭据；原生 Host 请求带 `dsh-desktop-session` Cookie，不存 Electron session；没有 renderer 获得文件系统访问、裸 Electron IPC、shell 或任意 pnpm 参数；`$DSH_HOME/profiles/desktop` 与 CLI 共享产品数据但不共享可执行包/锁文件/`node_modules`；发布时壳、dsh 运行时与 pnpm 是同一签名版本单元（[Desktop README](https://github.com/deepseek-ai/deepseek-harness/blob/master/apps/desktop/README.md)）。
- **机制**：把桌面能力收在壳与私有 Host，不在页面里开通用 Node 权限；Web 与 Desktop 复用同一客户端代码但隔离可执行依赖与激活状态；版本绑定避免未测试组合。
- **可迁移性/代价**：若 Peri 做桌面 GUI，可借鉴凭据桥、渲染器最小权限、壳与执行运行时分离、版本统一发布（推断）。代价是 Electron 打包体积、签名/公证/更新/恢复链条与多平台测试成本很高；初版是否值得需用户裁决。

### 4.10 验证门禁：把“人可见变更”绑定到会话回放与浏览器快照

- **证据**：测试政策列出单元测试（每个 registry 必须有 HMR-safety 测试：销毁贡献 fiber 并断言清理）、逐文件 100% 覆盖率门禁（`packages/*/*/src`）、真实 API e2e、期望输出、基准、录制会话 snapshot（headless/SDK/ACP/Web 各自场景）、Web 浏览器 snapshot（Chromium，模型选择器另跑 WebKit，CI 只允许 replay）、真实 API 冒烟；强调“只 mock 昂贵或非确定边界（LLM adapter、网络、时钟），下游保持真实”；产品可见插件必须有非单测的真实组合测试；断言要外部复读文件/重跑命令，不能只探测 Agent 自述；门禁必须在引入回归时真的变红（[docs/testing.md](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/testing.md)）。
- **机制**：会话回放是持久事实与 UI 投影的共同测试向量；浏览器快照验证最终可观察 UI；真实组合和构建产物冒烟防止“单测绿、产品坏”；生成文档/Cordis 目录/slot 目录有 `doc-sync` 校验（[架构文档](https://deepseek-harness.github.io/deepseek-harness/en/reference/index)、[Web Client Slots](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/slots)）。
- **可迁移性/代价**：与 Peri 测试标准先局部后全局、契约测试与功能验收方向一致（推断；见 [测试标准](../standards/testing.md)、[功能分级标准](../standards/features.md)）。GUI 可候选增加：同一会话日志驱动的视图投影回放测试（replace/prepend/append/live chunk/重连结果一致）、slot/扩展注册的卸载清理测试、浏览器或渲染层快照、真实入口冒烟。代价是 CI 时间、浏览器依赖与快照 flake 治理；100% 逐文件行覆盖是 DSH 的选择，不必直接照搬（Peri 以行为与风险分级为准）。

## 5. 对 Peri 的启示（研究/候选，不是已批准设计）

> 以下“候选/建议”均为研究判断与未决问题，未经批准，不构成目标设计或实施范围。Peri 侧依据为根 [CLAUDE.md](../../CLAUDE.md) 的 v5 目标与核心工程原则、[docs/design](../design/README.md) 与 [docs/standards](../standards/index.md)，以及评估前提“GUI 与插件体系同 `peri-swarm` Mini 清晰分离”。

### 5.1 与 Peri 原则的逐项对照

| DSH 观察 | Peri 约束或现行契约 | 判断 | 候选处理 |
| --- | --- | --- | --- |
| GUI 是 profile 中的一种客户端组装；`dsh-client-modules` 不属于 agent-loop 主干 | 主链路 `peri-tui → peri-acp → peri-agent::run_react_loop`；TUI 经 ACP 驱动，不得直接驱动 Agent 运行时（[01 架构](../design/01-architecture.md)、[ARC-BOUNDARY-001](../standards/architecture-contracts.md#arc-boundary-001)）；v5 要求 GUI/插件与 Mini 分离 | **契合** | GUI 作为独立进程/客户端：本地经 ACP v2，连接 Mini/Cluster 时走现有 Managed Agents HTTP（类似 NSH 的定位，见[设计索引](../design/README.md)）；不把 GUI 资源、插件或 UI 状态放进 `peri-swarm` |
| Host 权威状态 + React-free Client model + 目标快照 + 组件无 `ctx`/transport | “协议模型、领域模型、持久化模型和视图模型不得相互泄漏”；业务规则单一权威（[CLAUDE.md](../../CLAUDE.md)） | **契合** | GUI 自己拥有视图投影与本地 UI 状态；会话事实只来自 ACP/Managed API；不复用 Peri 内部 Rust 模型作为浏览器视图模型 |
| 生成式 Typert 契约 + Host/Client 分属不同编译面 + 调用前鉴权/校验 | “同一领域规则只维护一份设计 interface，使用多个 adapter”；`peri-acp-types` 是共享协议与端口（[01 架构](../design/01-architecture.md)） | **契合原则，技术需改造** | 保持 ACP v2 / Managed API 为线契约单一来源；GUI 客户端生成/共享线类型，不引入第二套 RPC 层或 Typert 生成链 |
| 持久会话日志 + 瞬时 live chunk + 重连由 settlement 重建；不同域各自恢复 | TUI committed/CurrentTurn/UI 分离、generation 校验、history window/gap 修复；ACP 仅 v2 且 `peri.eventSchema: 2`（[50 TUI 数据流](../design/50-tui-data-flow.md)、[40 ACP 协议](../design/40-acp-protocol.md)） | **契合但需改造** | 复用 ACP 事件与历史窗口/Managed API 条目；不要照搬 DSH 把 Client-only 瞬时事件混入同一线缆事件联合的做法；为 GUI 定义自己的本地投影，不新增平行事实源 |
| 审批封闭结果、fail-closed、单一策略写路径、仅日志审计对；问题呈现意图只改呈现 | Peri 已有 `UserInteractionBroker`：可信 owner、`session/request_permission` 与 `elicitation/create`、一次结算、`Unanswered`/`Failed`/`Rejected`、会话/代次绑定（[43 交互 Broker](../design/43-interaction-brokers.md)） | **部分契合/需改造** | 借鉴封闭结果与呈现意图 tag、未知回退；不合并或绕过现有审批/问答方法和结算不变量；审批不得定时化或开放给只读/共享查看者 |
| 一切皆插件，包括 agent loop、工具注册表、会话日志 | 单一 RCRA 循环；MetaHarness 冻结会话策略；宿主不加载用户/项目/插件提供的回调；能力扩展走 MCP 与冻结节流（[03 MetaHarness](../design/03-meta-harness.md)、[04 Middleware](../design/04-middleware-system.md)、[21 插件选择](../design/21-plugin-selection.md)） | **冲突** | 不把 Cordis/everything-is-a-plugin 引入 Peri 核心或 Mini；不维护第二套 agent loop 或第二套扩展权威 |
| Host 插件在宿主进程内、沙箱外执行；profile 修改跨会话持久；启用该工具的 preset 中 `plugin_manager` 可由模型调用 | Mini 仅单一可信操作者、回环监听，本机插件/hooks 使用网关进程系统权限；会话策略仍需可冻结关闭（[60 Swarm 宿主](../design/60-swarm-host.md)、[swarm-mini](swarm-mini.md)）；Peri 不自动注册外部市场、不执行插件清单/设置 Hook | **冲突/高风险的边界** | 禁止 GUI 及其扩展向 Mini 安装/加载 Host 代码或全局 profile；如做 UI 扩展，仅客户端侧、无工具/模型/策略权限；能力需求走现有 MCP/会话配置 |
| 双半区 Web 插件：`dsh.bundle.patch` + `dsh.client`，Slot/Theme/ConfigForms 扩展 | Peri 现有“插件”指能力来源（技能、子代理、命令、MCP 来源，受冻结策略约束），与“UI 扩展”不是同一概念（[21 插件选择](../design/21-plugin-selection.md)） | **需隔离并改名** | 明确区分“能力插件（现有）”与“UI 扩展（候选）”；UI 扩展清单不携带工具/MCP/模型/回调字段，不进入 `~/.peri/plugins` 或 MetaHarness 冻结流程 |
| Desktop 每 Host 随机凭据、renderer 无文件系统/裸 IPC/shell、独立 profile 与运行时 | Mini 使用部署级 Bearer 密钥、回环信任；持有网关密钥者可读写本机文件；`logicalId`/双库/持久 Turn 契约不可绕过（[swarm-mini](swarm-mini.md)、[61 Swarm 托管 API](../design/61-swarm-managed-api.md)） | **契合安全方向** | 若做桌面壳，浏览器不持有 Mini Bearer 密钥，改由受控本地后端持有并走既有鉴权；不得把网关密钥或任意 pnpm/fs 能力暴露给页面或 UI 扩展 |
| 测试：会话回放、真实组合、浏览器快照、HMR/清理断言、门禁需真能变红 | Peri 测试先快后慢、契约回归、功能分级与验收映射（[测试标准](../standards/testing.md)、[功能分级](../standards/features.md)） | **契合方向，需按 Peri 风险分级裁剪** | 候选：GUI 投影的会话回放等价测试、扩展卸载清理、真实入口冒烟；浏览器快照与 100% 行覆盖按维护成本另行裁决 |

### 5.2 候选边界：GUI 客户端、UI 扩展、能力插件与 Mini 分离

```mermaid
flowchart LR
    gui["GUI 客户端（Web/桌面壳）"] -->|本地 ACP v2| acp["ACP Host"]
    gui -.->|远程 Managed Agents HTTP（候选）| swarm["peri-swarm Mini / Cluster"]
    ui["UI 扩展（仅客户端，候选）"] -.-> gui
    acp --> agent["Peri Agent：唯一 RCRA"]
    swarm -->|进程内 ACP Host| agent
    cap["能力插件 / MCP（现有，受 MetaHarness 冻结）"] --> agent
```

上图是候选关系示意，不是已批准架构；虚线表示待裁决路径。要点：

1. **GUI 客户端独立**：拥有主题、布局、草稿、折叠/阅读状态等 UI 状态；本地通过 ACP v2 连接 ACP Host，远程遵循 [Managed Agents HTTP](../design/61-swarm-managed-api.md)（NSH 已复用 Mini 的该接口，不替代 ACP 宿主，见[设计索引](../design/README.md)）。不直接操作会话库/状态库、不直接调用 `peri-agent`/`peri-runtime` 内部接口，延续 ARC-BOUNDARY-001 的边界方向。
2. **UI 扩展只在客户端**：若提供自定义主题/面板/节点渲染/设置卡，采用“声明式清单 + owner 声明扩展点 + 客户端组件/样式 + effect 卸载”的模型；不提供 Host 进程内代码加载、工具注册、模型/提示词/MCP 修改、profile 级全局配置修改。需要后端动作时，要么是 GUI 客户端自身的受控本地能力，要么经既有 MCP/外部服务由会话策略决定。
3. **能力插件语义不变**：`~/.peri/plugins/`、MCP Loader、Dynamic/Deferred、MetaHarness 冻结与审批全部留在 Peri 现有链路；UI 扩展不进入插件选择面板，不改变工具目录与会话冻结代次。名称上建议避免与既有“插件”混用具名（最终命名待定）。
4. **Mini 服务面不扩权**：`peri-swarm` 不提供 GUI 静态资源、UI 扩展包管理、主题/布局接口或 GUI 专用数据库字段；`logicalId`、双库（会话库/状态库）、持久 Turn、输入收据/幂等、SSE/items、审批 `requires_action` 与无 live host 时 `session_resume_required` 等契约不变（[60 Swarm 宿主](../design/60-swarm-host.md)、[61 Swarm 托管 API](../design/61-swarm-managed-api.md)）。若 GUI 作为 Managed Agents 客户端，应按外部客户端同等对待（鉴权、回环、幂等键、游标、错误投影），不能因“本机 GUI”获得旁路。
5. **状态与恢复分层**：持久事实走现有会话/事件/历史窗口或 Swarm 条目；客户端本地状态（选中、折叠、输入草稿、主题）只属于 GUI；瞬时模型输出按现有 ACP/SSE 流消费并在结算后以持久记录为准，重连后能够由基线/游标/历史窗口重建同一视图（候选对照 DSH 4.4/4.5）。
6. **交互协议复用**：审批与提问继续经 Peri 现有 broker/ACP 方法；若 GUI 需要更丰富的呈现（计划审阅、选择卡片等），先评估现有 `elicitation/create` 与展示数据是否足够；如确需扩展，应作为 ACP 能力协商下的**呈现提示**（未知可降级、答案语义不变、不携带可执行内容），并保持 owner/代次/一次结算约束（[43 交互 Broker](../design/43-interaction-brokers.md)、[40 ACP 协议](../design/40-acp-protocol.md)）。是否允许“模型生成的交互界面（GenUI）”属于独立安全议题，DSH 官方核心未提供该能力，仅有社区插件探索；若考虑，必须另行定义渲染沙箱、外部请求声明、工具/权限白名单与过期授权，不应进入首期。
7. **凭证与信任边界**：浏览器/页面不直接持有 Mini 部署 Bearer 密钥；远程接入选沿用既有网关鉴权与回环/代理部署约束；本地 GUI 与本地 ACP Host 的连接鉴权方式待定（可参考 DSH Desktop 的每 Host 随机凭据 + 私有 IPC，而不是复用网关密钥）。任何情况下都保留 Mini“单一可信操作者、仅回环”的警告，不把 GUI 变成对公网暴露的执行入口（[swarm-mini](swarm-mini.md)）。
8. **打包与版本**：GUI 自身版本与其 UI 扩展 API 版本分开管理；扩展清单声明兼容范围并在加载前检查（可借鉴 DSH 的 `engines`/平台门禁与失败不激活，但不要引入 pnpm 任意脚本安装进 Mini）；桌面壳若做，壳/运行时/更新作为一个版本单元（研究判断）。

### 5.3 风险与缓解候选

| 风险 | 触发点 | 缓解候选（研究） | 证据依据 |
| --- | --- | --- | --- |
| 形成第二套控制面/第二套 agent loop | 为自定义 UI 开放注册工具、改提示词、替换 loop 或直接访问 Agent 内部 | UI 扩展清单禁止能力字段；能力扩展只走 MCP/冻结策略；GUI 只经 ACP/Managed API | Peri [CLAUDE.md](../../CLAUDE.md)、[04 Middleware](../design/04-middleware-system.md)、DSH everything-is-a-plugin 对照 |
| 本机代码执行与凭据外泄 | UI 扩展可加载 Host 代码或在页面注入任意脚本/自定义 CSS；页面持有网关密钥 | 仅客户端受控扩展面；不加载 Host 代码；页面不持有 Mini 密钥；严格渲染消毒与 CSP 候选 | DSH 插件管理器“进程内、沙箱外”、SAFETY 未审计；Connection 明文 HTTP cookie 注意项 |
| 协议与 UI 耦合、版本碎片化 | 把 UI 状态/组件模型/GenUI 内容写进 ACP 核心方法或线类型 | 保持线契约领域/呈现中立；呈现提示可忽略/降级；所有扩展走能力协商与版本门禁 | DSH `AskUserQuestionIntent` 设计；Peri [40 ACP 协议](../design/40-acp-protocol.md) |
| 状态重复与竞态 | 客户端缓存成为第二事实源；重连/翻页与实时事件混合；旧 generation 覆盖新窗口 | 明确每个数据域的 replace/resume 语义、序号/generation 校验、单快照发布；视图可从持久事实重放 | DSH Connection/Conversation 文档；Peri [50 TUI 数据流](../design/50-tui-data-flow.md) |
| 预览接口与生态兼容性 | 直接按 DSH 某 rc 的槽位/字段设计，或跟随社区插件假定 API | 只提炼可验证的原则；Peri 侧契约独立版本化；不把 DSH 包名/API 当稳定承诺 | README developer preview 警告；rc.5 距 master 700 提交；社区插件适配 `0.2.1-rc.2` 提示 |
| GUI 性能与历史规模 | 全量重放、组件树反复重建、浏览器内存增长 | 增量 projection + 窗口分页/预算 + 慢路径全量重建兜底；大型会话压测纳入验收 | DSH Conversation 增量路径/失败重放、history window；Peri history budget |
| 范围蔓延与交付成本 | 首期同时做 Web+Desktop+插件市场+GenUI+远程 | 先裁决定位与最小表面；UI 扩展与 GenUI 分阶段；桌面壳作为独立目标 | DSH 自身把 headless/SDK/ACP 与 Web 分开，Desktop 有大量平台专项成本 |

### 5.4 未决问题（需用户/进一步证据裁决）

1. **GUI 首发定位**：仅本机 ACP 客户端、仅 Mini/Cluster 的 Managed Agents 客户端，还是同时支持两条通道？两条通道会带来两套历史/事件/审批适配，需先决定是否首期同时做。
2. **“自定义 UI”范围**：是主题/布局/面板/设置等静态 UI 扩展，还是也包括 Agent 生成的交互界面（DSH 核心无 GenUI，仅有社区插件）？后者牵涉生成代码沙箱、外部请求白名单、工具授权与数据持久化。
3. **UI 扩展的命名与归属**：如何与 Peri 既有“插件”（`~/.peri/plugins` 能力来源）区分？是否由 GUI 客户端独立管理、独立版本，是否有第三方分发与信任审查流程？
4. **桌面壳取舍**：先 Web 优先，还是一开始就做 Electron/其他壳？壳的鉴权、更新、签名、平台范围由谁维护？
5. **本地 GUI 鉴权模型**：沿用 ACP 本地传输/宿主现有方式，还是引入每 Host 随机凭据与受控本地桥（参考 DSH Desktop）？浏览器如何在不暴露 Mini 密钥的前提下访问远程网关？
6. **交互协议扩展边界**：现有 ACP `session/request_permission` / `elicitation/create` 是否已满足 GUI 的审批/问答/计划审阅呈现？若需呈现意图或结构化卡片，扩展需要多少能力协商与 TUI/Swarm/SDK 兼容工作？
7. **验证投入**：是否值得为 GUI 引入浏览器快照与录制会话回放门禁？在 Peri 现有测试标准下如何分级，哪些属于首期契约测试？
8. **DSH 版本后续跟踪**：是否需要在后续任务中固定一次官方 release/commit 复核本文的包名、扩展点与安全结论？当前文档站与 `master` 无固定 SHA，结论有时效性。

## 6. 证据清单与未验证项

### 6.1 已抓取核实的官方来源（访问日期 2027-01-02）

| 来源 | 性质/版本 | 核实到的关键内容 |
| --- | --- | --- |
| [deepseek-ai/deepseek-harness README](https://github.com/deepseek-ai/deepseek-harness) | 官方仓库 `master` README | 项目身份、Cordis、文档站、developer preview 警告、`npx @deepseek-ai/dsh web` 默认 `127.0.0.1:3080`、源码构建命令、插件 topic `dsh-plugin` |
| [SAFETY.md](https://github.com/deepseek-ai/deepseek-harness/blob/master/SAFETY.md) | 官方仓库 | 未安全审计、实验性、执行模型代码/命令、加载第三方插件、沙箱不保证隔离、MIT、风险建议 |
| [架构文档（英）](https://deepseek-harness.github.io/deepseek-harness/en/reference/index) / [架构页（中）](https://deepseek-harness.github.io/deepseek-harness/reference) | 官方文档站 | Cordis、profile/bundle 概念、应用启动、Desktop 概述、核心包表、事件三域、Turn flow、会话日志/投影/迁移、能力接缝、扩展位置表 |
| [official-bundles README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/util/official-bundles/README.md) | 官方仓库包 README | `PROFILE_TEMPLATES` 随附 profile 名单（`web`、`headless`、`acp`、`sdk`、`sdk-preset`、`sdk-minimal`、`cua-mcp`）、默认/可选/按需/退役 bundle 列表与受保护插件列表 |
| [Web Client 架构](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/web-client) | 官方文档站 | 六层所有权、依赖方向、组件约束、浏览器启动、Remote 生成、Client models、Workspace、Conversation、数据路径、重连语义、包边界 |
| [Web Client Slots](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/slots) | 官方文档站 | SlotMap、声明/生命周期、cardinality/scope、data-slot/data-plugin、组件输入、标准 hooks、inject/store/locale、Conversation 层级、扩展规则 |
| [Conversation 组装](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/conversation) | 官方文档站 | 持久/瞬时事件、Context/Location/View/Group Definition、目标激活、回放、窗口更新路径、复杂度约束、验证义务 |
| [Client Modules](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/client-modules) | 官方文档站 | `dsh.client` 扫描、`WebBootGraph`/`window.__DSH_BOOT__`、`/plugins` combo、rev/release、扫描/重建、HMR、可选能力定位、Cordis API |
| [API Gateway](https://deepseek-harness.github.io/deepseek-harness/en/reference/api-gateway) | 官方文档站 | `@Remote`/`@RemoteScope`、Typert 生成管线、Host/Client 编译面、`/api` 与 `/api/remote.mux`、lookup/context、SRC fallback、边界 |
| [Connection README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/client/connection/README.md) | 官方仓库包 README | HTTP/WS 载体、multipart、generation/`$events`、重试与离线策略、认证 Provider、PeerScope、token/cookie、浏览器信任边界、限制 |
| [ui-theme README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/client/ui-theme/README.md) | 官方仓库包 README | light/dark/system、字体字号、`--dsw-*` token、`ThemeSnapshot`、`useTheme`、持久化位置、第三方主题 override/icons |
| [ui-conversation README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/client/ui-conversation/README.md) | 官方仓库包 README | 事件/视图 registry、Session binding、输入流与草稿、队列/steer、composer chain takeover、工具/审批槽位、限制 |
| [User Approval](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/approval) | 官方文档站 | `ApprovalOutcome` 封闭集合、fail-closed、`ask`/`never`、日志最后策略、单一写路径、审计对、answerer waterfall、请求形状 |
| [用户交互](https://deepseek-harness.github.io/deepseek-harness/en/reference/subsystems/user-questions) | 官方文档站 | 问题/答案词汇、`AskUserQuestionIntent`、定时等待/`attachWait`、投影/迟到回复、错误分类、owner 限制与共享读者安全说明 |
| [插件管理教程：打包与安装](https://deepseek-harness.github.io/deepseek-harness/en/develop/basic/publish) | 官方文档站 | bundle/profile 两套 manifest、`dsh.bundle.patch`、层顺序、`dsh plugin --profile add`、兼容范围、Git build-script 批准、npm/tarball 分发 |
| [第一个插件](https://deepseek-harness.github.io/deepseek-harness/en/develop/basic) | 官方文档站 | 插件模块 `apply(ctx)`、对象/类形态、`inject`、`ctx.effect` 清理、`cordis.yml` patch 加载 |
| [事件系统](https://deepseek-harness.github.io/deepseek-harness/en/develop/framework/events) | 官方文档站 | Cordis 事件 dispatch 模式（emit/bail/serial/waterfall）、类型化事件、`session/event` 与持久事件类型区分、listener 作为 effect |
| [插件管理器 README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/boot/plugin-manager/README.md) | 官方仓库包 README | 启停/安装/移除/更新、profile 持久化、兼容/平台检查、`compatibility.json`、build-script 批准、恢复与失败表、Host 代码沙箱外、`plugin_manager` 工具审批 |
| [App Boot README](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/boot/app-boot/README.md) | 官方仓库包 README | profile/runtime 解析、必需条目、兼容预检、`bundle` 平台、启动失败矩阵、HMR 重组合、sanitize、配置投影/限制 |
| [设置卡片 Cookbook](https://deepseek-harness.github.io/deepseek-harness/en/reference/cookbook/adding-a-settings-card) | 官方文档站 | volatile Config、ConfigEditor/`form.state`/`form.mutate`、插件页扩展 slot、`dsh.client` 浏览器半区挂载规则、lazy-CJS 约束 |
| [Desktop README](https://github.com/deepseek-ai/deepseek-harness/blob/master/apps/desktop/README.md) | 官方仓库 app README | Electron 壳、完整 Web 应用复用、私有 Host、随机凭据 + IPC、`dsh-desktop-session`、renderer 权限、独立 profile/运行时、更新单元、恢复/签名/平台细节 |
| [Web UI 指南](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/user/guide/index.md) | 官方仓库用户指南 | 启动后基本配置（Settings → Models、选择 workspace）、会话基础能力与审批 |
| [adding-a-package Cookbook](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/cookbook/adding-a-package.md) | 官方仓库 Cookbook | 包结构/命名约束、`dsh.client` 包约定、locale/icon 元数据、README 模型体验与限制章节、验证命令 |
| [docs/testing.md](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/testing.md) | 官方仓库文档 | 测试层级、逐文件 100% 覆盖率门禁、HMR-safety 测试、真实 API e2e、录制会话 snapshot、Web 浏览器 snapshot、真实组合测试、构建产物冒烟、flake/资源规则 |
| [release dsh-v0.3.0-rc.5](https://github.com/deepseek-ai/deepseek-harness/releases/tag/dsh-v0.3.0-rc.5) | 官方 GitHub Release | Pre-release、700 commits to master since release、发布说明存在 |

### 6.2 第三方来源（仅生态观察，未作为官方事实）

| 来源 | 核实程度 | 用途 |
| --- | --- | --- |
| [cyk1009/dsh-plugin-custom-ui](https://github.com/cyk1009/dsh-plugin-custom-ui) | 已抓取 README | 社区自定义主题插件如何使用 Host Config/settings、`ctx.configForms`、`ctx.theme.overrideTokens` 与 CSS；自述非官方、适配 `0.2.1-rc.2` |
| [deepseek-harness-genui 聚合页](https://dshplugin.me/plugins/deepseek-harness-genui) | 已抓取聚合页（摘录 README，未审计源码） | 社区 Agent 生成交互界面方向；沙箱、工具/路由声明、7 天过期等宣称仅为第三方说明 |
| 搜索结果中的 `dsh-custom-plugin`、`dsh-ui-custom`、`deepseek-harness-gui`、`deepseek-harness-tui` 等 | 仅搜索摘要 | 说明存在双半区 UI 套件、布局编辑、原生窗口壳、独立 TUI 等生态方向；未逐一抓取或验证 |

### 6.3 未验证缺口

- **版本精确锚点**：未取得 2027-01-02 访问日 `master` 的 commit SHA；文档站 `master` 内容与任何已发布 tag 的差异未逐项核对（发布页已显示 rc.5 之后有 700 个提交）。第三方提及的 0.4.x 预发布未在官方 release 页面核实，本文不引用其功能差异。
- **发布日期与仓库元数据**：官方 release 抓取文本未显示发布日期；仓库创建日期、star/fork 数、首发日期（第三方称 2026-08-13 与 V4 Pro 同日）未独立核实，不写入事实。
- **官方 ACP/TUI/SDK 细节**：仅核实 `acp` 为随附 profile 且在 App Boot 必需条目中、审批文档提到“ACP automation bridge 为其自己的 agent 提供一次性机器决策”；官方 `@deepseek-ai/dsh-acp` 是 automation-only 还是编辑器完整交互、其他 GUI/TUI profile 行为未完整核实。
- **DSH 服务端与插件实现细节**：本文基于文档/README，未逐文件读源码；例如 `WebBootGraph` 的脚本隔离具体能力边界、HMR 细节、browser token 交换的完整实现、Desktop 平台打包测试只作为文档自述，不是独立复现结果。
- **性能与安全**：未运行 DSH，未验证大 session/大量插件/多客户端下的性能、Electron 启动开销、浏览器快照稳定性；未做安全测试。SAFETY 已声明项目未经安全审计。
- **社区插件**：GenUI 仅来自聚合页 README 摘录，未审计其沙箱是否足以抵御恶意界面、工具声明阻断是否完整；其他 UI 插件只看到搜索摘要；社区兼容性声明仅针对特定旧 rc，不证明与当前 `master` 兼容。
- **“Agent = Model + Harness”等口号**：出现在第三方介绍与聚合页，官方抓取页面未以其为正式定义；不作为研究结论。
- **Peri 侧**：本文未提出或验证任何 Peri 代码/协议/数据库改动；所有 Peri 映射均为研究判断。若进入设计，需按 Peri 标准重新核对现行契约（尤其 ACP 方法、历史窗口、审批 broker、Swarm 双库 schema 与 `eventSchema: 2`）。

### 6.4 复核建议

- 复核时先确认官方 release tag/commit（当前仅能从 release 页看到 tag 与 commit 差），再对照 `docs/architecture.md`、`docs/subsystems/web-client.md`、`docs/subsystems/slots.md`、`docs/subsystems/conversation.md`、`docs/subsystems/client-modules.md`、`docs/subsystems/approval.md`、`docs/subsystems/user-questions.md` 与相关包 README 的变更；本文的包名、扩展点与默认值均需随版本重新核对。
- 对 Peri 的任何落地候选（GUI 通道选择、UI 扩展清单、呈现意图扩展、桌面凭据桥、回放测试）应先完成独立设计评审与契约核对，不能直接把本文的候选结论当作已批准设计。
