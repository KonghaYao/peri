# Pi Roam 研究与 Peri 对照

> 参考资料，不构成仓库设计或工程规则；冲突时服从代码、[docs/standards](../standards/index.md) 与 [docs/design](../design/README.md)。
>
> 访问日期：2027-01-02。研究快照：`earendil-works/pi` 发布 `v1.12.0`（访问日最新 release；检索到的发布元数据为 2026-12-25），Pi Roam public alpha 随 `v1.11.0` 于 2026-12-21 发布；文档按 GitHub `main` 分支页面读取（未固定 commit SHA，见 §6.3）。文中区分「已核实观察」「推断」「未验证缺口」；所有“候选方向”“启示”均为研究结论，不是已批准设计。

## 1. 结论摘要

**已核实观察：** Pi Roam 是 Earendil 于 2026-12-21 发布的 public alpha，定位为跑在用户自己机器上的多人共享 Agent 工作空间（官方称“small operating system for agents”）。它建立在两个内部库上：`@earendil-works/chord`（跨进程对象运行时：契约、文档、store、链接、热重载插件、HTTP、workers、Web/终端客户端）与 `@earendil-works/pi-durable`（Durable 对话、任务与文档运行时）。产品形态是“一个 Pi”：本机 server 进程 + 每会话一个 worker 进程 + 浏览器页面（桌面 App 是同一页面的薄包装）；内置 coding agent，但包括 coding app 在内的一切都是插件，Agent 可以编写插件并热加载（S1–S6）。

**对本任务最有参考价值的机制：**

1. **三宿主插件 facet + 版本化契约**：同一插件可以声明 `server.ts` / `worker.ts` / `web.tsx` 三面，分别以 server 受信代码、会话 Agent 身份、当前页面用户身份运行；只允许经 `/v1*` API 与内置插件契约导入，跨插件共享身份靠组件 token、registry、namedContext 与按名称/版本绑定的契约，而不是共享模块对象（S8）。
2. **things 层把数据、权限和提交放在同一次事务**：kinds 声明 ticks（读/写/用等动作）与最低角色 rung（Viewer/Participant/Editor/Admin），角色挂在工作区/thing 上并向下继承；写操作在提交的 `tx.check` 内复核权限，拒绝不泄露对象是否存在；每个数据只有一个写入者（S13）。
3. **每会话 worker + Durable + harness parts**：idle 回收、崩溃/失联分类、报告按 worker incarnation 围栏；“acting kind”给工具、“shaping kind”给 prompt/hooks/env；工具默认藏在 Code Mode 后（每脚本 QuickJS VM 限 64 MiB），读工具标 `replay: "safe"`、写工具保持非幂等语义（S9、S10）。
4. **UI 数据流**：页面只把“已提交事实”当真相，流式输出是 live tail；行只在提交变化时重建、不按 token 重建；组件扩展点是可替换 token、按位置贡献的 registry、以及声明即挂载的上下文；Agent 写出的 HTML widget 在独立 origin 的沙箱 iframe 中运行并保留每个版本（S11、S12、S14）。
5. **插件运维**：来源（npm/git/本地目录）先暂存预览、不执行代码；`pi-roam apply` 热重载插件并保留表数据，修改 base 必须重启；设备策略（管理员 `pi.json`）可限制插件来源、必需插件与种类；重启有 `start-check` 防止把 checkout 拉到不可启动状态（S5、S8、S9）。

**与 Peri 的关键错位（推断）：** Pi Roam 的“一个插件贯穿 server/worker/page”把受信服务端代码、Agent 运行时装配与用户界面绑在同一个包内；其 Alpha 明确**没有沙箱**，Agent 以宿主完整权限运行，角色只约束 Roam 内的对象、不约束 shell；多人分享（角色、邀请链接、Radius 中继）是其核心产品承诺。Peri 的现行约束则是：Mini 只面向**单一可信操作者**、回环监听、部署级 Bearer 即全部权限；外部出口走 ACP / Managed Agents HTTP，内部能力走 MCP 与 MetaHarness 冻结策略；不维护第二套 Agent 循环；协议、领域、持久化与视图模型不互相泄漏；Swarm 会话库与状态库已是两套权威存储。**因此 Pi Roam 不能整体照搬**；可迁移的是它的契约化扩展点、以提交为中心的权限与数据流、以及“已提交 + 流式尾部”的 UI 读取模型。

**候选方向（未批准）：** 若给 Peri 增加自定义 UI/GUI 与插件能力，建议把三件事分开：GUI 作为 Managed Agents HTTP/SSE 的独立客户端（不直接读写会话/状态库、不驱动 Agent 循环）；能力插件继续走 MCP + MetaHarness + Swarm 注册表/环境/沙箱；GUI 自身的视图扩展只在客户端 host 内生效，或复用 Peri 已有的 MCP Apps（SEP-1865）ACP facade 由下游 Web Host 渲染。Pi Roam 的 things 协作存储、角色继承与 Radius 分享不应带入 Mini；若未来需要多人协作，应是独立的安全/身份议题，而不是 GUI 功能的附属品。详见 §5。

| 研究问题 | 结论 | 证据 |
| --- | --- | --- |
| Pi Roam 是什么 | Earendil 的 public alpha 自托管多人 Agent 工作空间；基于 Chord + Durable；MIT；Web 优先 | S1、S2、S3、S6 |
| 核心组成 | 一个 Pi（本机 server）；每会话 worker 进程；浏览器页面（桌面薄壳）；插件（含 coding app）；可选 Radius 中继 | S1、S5、S6、S9、S15 |
| UI/GUI 模式 | React on Elanor；token/registry 扩展点；hold 四态；已提交事实 + 流式尾部；独立 origin 的沙箱 HTML widget | S11、S12、S14 |
| 插件/隔离 | 三宿主 facet；受信 server 代码、Agent 身份 worker、用户身份页面；逻辑隔离与热重载，**不是安全沙箱** | S1、S8、S9 |
| 对 Peri 的可用处 | 契约化 UI 扩展、提交时权限、desired/observed 分离、只读列表不启动执行、暂存预览与管理员策略 | S8–S14；§5 |
| 主要冲突 | 插件横跨三信任域；多人角色/邀请；本地 npm/目录分发；热重载工具与 Peri 会话冻结策略；第三套状态存储 | §5.3 |

## 2. 研究对象与版本

### 2.1 身份、时间线与许可

- **对象**：Pi Roam（开发名 “p4”；命令 `pi-roam`，包 `@earendil-works/pi-roam`，位于 `earendil-works/pi` 的 `apps/roam/`）。公开仓库 `earendil-works/pi`，README 自述 “Pi is a minimal, extensible agent harness that you can make your own”，许可 **MIT**（S3、S6）。
- **发布时间**：官方公告《Pi Goes Roaming》写明 “Today we're releasing Pi Roam as a public alpha”；发布日期为 2026-12-21（公告页与检索结果一致；搜索命中 `apps/roam/README.md at v1.11.0`，说明 `v1.11.0` 标签树已包含 Roam，见 S1、S16）。
- **研究版本**：访问日 GitHub Releases 顶部为 `v1.12.0`（S4）；搜索命中的发布元数据与 changelog 摘要显示 `v1.12.0` 日期为 2026-12-25，tag 页在访问日显示距 `main` 已有 52 个提交（S4、S16）。本文的架构细节主要来自 `main` 分支文档，不等同于 `v1.12.0` 的精确快照，具体缺口见 §6.3。
- **产品形态**：本机计算机运行一个 “Pi”（server）；桌面 App（macOS 优先）连接它，也可用任意浏览器（笔记本/手机）访问；可邀请他人加入（Viewer 到 Admin 角色）；可选付费服务 Radius 负责远程访问与分享中继，不用 Radius 也可自行隧道（S1、S2、S7、S15）。
- **Alpha 边界（已核实）**：官方公告明确——暂无沙箱，Agent 以完整机器权限运行（等同于 CLI 的 yolo 模式），**角色只决定人和 Agent 在 Roam 内能对对象做什么，不限制 Agent 在 shell 里做什么**；Windows 构建实验性；Linux 暂无桌面 App（可用 Web）；沙箱、备份、计划任务等仍在待办列表（S1；注：仓库内已有 `backup` 插件等文档，公告属发布时口径，二者不完全同步，见 S5）。

### 2.2 Pi 家族与仓库组成

官方公告把家族分为四个产品（S1，S3 的仓库包表可交叉核实）：

| 名称 | 形态 | 仓库位置 | 与 Pi Roam 的关系 |
| --- | --- | --- | --- |
| Pi AI | 低层 TypeScript 推理库 | `packages/ai` | 被各产品复用 |
| Pi Durable | 可跨崩溃恢复的 Agent harness 库（对话、任务、文档运行时） | `packages/durable` | Pi Roam 的执行与持久运行基础 |
| Pi CLI | 终端 coding agent（本仓库主产品 `@earendil-works/pi-coding-agent`） | `packages/coding-agent` | 与 Roam 共享理念，但产品体验不同；Roam 尚无可用的终端界面 |
| Pi Roam | 自托管多人 Agent 平台 / “agentic OS” | `apps/roam` | 建在 Durable 与 Chord 之上 |

仓库顶层还包含 `packages/chord`（跨进程应用对象运行时）、`packages/agent`（agent-core）、`packages/tui`、`packages/telemetry`。Chord 的官方描述为 “Object runtime for apps across processes: contracts, documents, a store, links, plugins with hot reload, HTTP, workers, web and terminal clients”，Durable 为 “Durable conversation, task, and document runtime”（S3）。

### 2.3 检索过程与候选消歧

- 检索词 `"pi roam" coding agent`、`"pi-roam" OR "piroam" AI agent`、`Pi Roam announcement Earendil blog pi.dev/roam`、`github earendil-works pi roam source code plugins` 均指向同一组对象：Earendil 的 Pi Roam public alpha、`pi.dev/roam` 产品页、`earendil-works/pi` 仓库 `apps/roam/`。
- 易混对象已区分：**Pi CLI**（终端 coding agent，含 `pi.extensions` / `ExtensionAPI` 的扩展体系，文档明确说明它与 Pi Roam 插件是不同系统、不会在 Roam 中加载）、**Pi Durable**（库，非独立产品）、**Pi AI**（推理库）。搜索命中 `badlogic/pi-mono`、`earendil-works/pi-mono` 与当前 `earendil-works/pi` 的路径/发布一致，显示仓库经历过改名/迁移；本文以 `earendil-works/pi` 为准（S3、S4、S16；第三方插件目录 README 也说明 `pi.extensions` 与 Pi Roam 插件不同，见搜索结果，未全文抓取）。
- 未发现证据支持存在其他同名的独立项目；第三方目录、新闻与插件仓库均为围绕同一对象的衍生内容，不单独作为工程结论依据。

## 3. 架构与数据流

### 3.1 总体拓扑

`apps/roam/README.md` 的概括是 “One Pi per person: a server on your machine with a worker per session, and the command `pi-roam` that runs it, built on Chord and Durable” （S5、S6）。`docs/base.md` 给出更具体的进程图（S9）：

```mermaid
flowchart LR
  Page["浏览器页面 / 桌面壳\nweb.tsx facets (React on Elanor)"] -->|"WebSocket /chord + 登录 token"| Server["Server 进程\nServer host: store / HTTP / server facets / 到 worker 的路由"]
  CLI["pi-roam 命令"] -->|"server.sock (信任边界=OS 用户)"| Server
  Server -->|"每 worker 一条 IPC link；转发 holds 与 calls"| Worker["Session worker 进程（每会话一个）\nSession host: 独立锁 / store / worker facets"]
  Worker --> Harness["Durable 运行时（conversation / task）"]
  Worker --> CodeMode["Code mode 线程（QuickJS VM）"]
  Radius["Radius（可选中继）"] -.->|"host link v6 / 远端访问"| Server
```

关键事实（均见 S9，除非另注）：

- **页面/客户端**经 WebSocket `/chord` 与登录 token 连接 server；server 是每个 Pi 唯一的常驻进程（`Server()` host），持有自己的 store、HTTP、全部 server facet，以及通往会话 worker 的路由。
- **会话 worker**按会话 fork 一个独立进程（`Session({ session })` host），持有自己的 `processLock`、store 与 worker facet；server 经 IPC link 转发客户端对 worker 对象的持有与调用。**一个 worker 永远到不了另一个会话的 worker**；人员进入某会话 worker 只能通过 `SessionAccess` 实时准入（S9、S11）。
- **`pi-roam` 命令**经数据目录中的 `server.sock` 与 server 通信，不发 token，信任边界是 OS 用户；默认只监听 `127.0.0.1`，反向代理场景需显式 `--host`/`--public-host` 并处理 Host 与 WebSocket 升级（S5、S9）。
- **supervisor** 在后台 server 崩溃后重启（连续崩溃 1 s 起倍增、最多 30 s），server 主动请求重启时立即执行；`pi-roam restart` 用独立 helper 进程完成新旧构建交接，避免重启杀掉正在执行它的 Agent 会话（S9）。
- **Chord** 负责对象、引用、admission、表、列表、热重载、HTTP/workers 与 React 绑定；**Durable** 是 worker 内的 Agent 运行时，承载 conversation、task、submission 与 document 语义（S6、S9、S10）。
- 磁盘布局按 config / data / state / cache 分目录（macOS 用 `~/Library/...`，Linux 用 XDG；`--dir` 可合并）；数据、状态、缓存目录启动时收紧为 0700，拒绝他人可写或父目录不安全；配置目录由用户拥有、Roam 只读，插件根目录可加载代码（缺失时以 0700 创建）。`pi-roam paths` 可列出具体位置（S5）。

### 3.2 核心概念

`docs/pi-roam.md` 是面向 Agent 的概念导读（S7），配合 `things.md` 与 `plugins.md`（S13、S8）：

- **Pi（安装）**：一个人的 Pi Roam 安装；server 跑在主人的机器（“This device”）并保存数据；主人拥有一切权限并安装插件；其他人通过邀请与登录加入，可归组。
- **放置处（places）与工作区**：工作区是放置处；最顶层是 `Global`（其内容处处适用），下面有各类工作区（例如 Coding app 的 project）与会话（session，叶子放置处）。
- **Thing 与 kind**：一个 thing 是某个插件 kind 的单个条目（文档、指令、SSH 主机、模型提供商登录等），有名字并住在某个放置处。**内容（content）**是被人创建、打开、协作的东西（文档、白板、计数器）；**配置（configuration）**是塑造该放置处及其下方的东西（指令、coding 工具开关、会话默认值、skills、模型提供商、机器）。配置可被更近的放置处 `Override here` 或 `Disable here`。
- **角色与 tick**：人、组和某会话的 Agent 在放置处或 thing 上获得角色（Viewer / Participant / Editor / Admin / None）；放置处角色在 `Private` 之外向下继承。角色能在某种 kind 上做什么，由该 kind 的 **ticks** 决定（如 Read、Write、Use），每个 tick 声明最低角色 rung 及其给出的成员/其他 tick。
- **Agent 是党团（party）**：`{ kind: "agent", session }`；会话自己的 Agent 是所在会话的 Editor，对从上方继承的 thing 最多 Participant；会话内 Agent 之间另有 `pi.agent-to-agent` 插件通路。
- **Session**：有自己 Agent（主对话 + 子 Agent，各自有 conversation）的叶子放置处；Agent 在某台机器（This device / SSH 主机 / Radius 机器）的文件夹上持有 Work，使用 coding 工具与终端；模型来自主人登录的模型提供商。
- **App**：填满页面的应用；内置 Home、Coding，其他 App 由插件添加，通过 App 切换器切换。
- **插件**：带 `plugin.json` 的文件夹及其代码；内置插件名以 `pi.` 开头；其他来自主人添加的来源（npm、git、本地目录）或主人的插件文件夹；同一名字时 Pi 自己的优先于共享文件夹的副本。
- **“p4”**：Pi Roam 的开发名，仅保留在不可改的线上/存储值、代码名与部分历史文档中（S6）。

### 3.3 信任边界与进程角色

- **代码即权限（已核实）**：`plugins.md` 原话为 “`server.ts` runs once per Pi as trusted code, `web.tsx` per tab as the person, `worker.ts` per session as its agent.”（S8）。server facet 是受信代码；web facet 以登录用户身份在浏览器标签运行；worker facet 以该会话 Agent 身份运行。
- **没有安全沙箱**：公告明确 Alpha 无沙箱，Agent 能碰整台机器；角色只约束 Roam 对象，不约束 shell（S1）。插件也不是被隔离在独立进程/容器里：server facet 住在主 server 进程，worker facet 住在会话 worker 进程，web facet 住在页面；失败隔离是“逻辑隔离 + 留出并报告”，不是安全隔离（S8）。
- **本地防线**：默认回环监听；数据目录私有；配置目录与插件根目录拒绝组/他人可写；`server.sock` 只信 OS 用户；反向代理后 Host 准入只承认列入的 host 名；`--host 0.0.0.0` 时指向代理端口的明文跳转包含登录 token，文档要求私有网络或隧道（S5、S9）。
- **插件 HTTP 路由**：插件路由位于 `/x/<plugin>/...`；涉及 thing 的路由把 `request.query` 当作不可信边界，按“该人员”身份持有 thing（受 admission 约束），成员不存在返回 403；`abortWhenLost` 在持有失效时中止响应体（S8）。
- **设备策略（device policy）**：管理员可放置 `pi.json`（POSIX `/etc/pi/`、macOS `/Library/Application Support/Pi/…` + managed preferences `com.earendil.pi`、Windows 注册表策略）。其 `plugins` 段可关闭主人的插件文件夹（`ownFolder: false`）、限定来源（`allowSources`）、按名称要求（`required`）或拒绝（`deny`）插件；策略文件必须归 root（macOS 还可是 admin 组）且他人不可写，启动时读取、下次重启生效（S5、S8、S9）。
- **Radius 边界**：Radius 可选；不装 radius 插件时 Pi 行为与无 Radius 完全一致；基础代码、things 层、sign-in 插件中出现 Radius 的痕迹由门禁测试限制（S15）。文档把 Radius 侧新契约名标为提案，同时注明已建步骤 1–4（见 §6.3）。

### 3.4 插件模型：三宿主 facet、清单与契约

**清单与文件布局（S8）：**

- `plugin.json`：`name`（点分 kebab，`pi.*` / `earendil.*` 仅内置可用）、`version`（内置无版本）、`title`、`description`、可选 `icon`、`requires`（不能缺少的插件名，只影响开关提示与必需集合判定，不阻止加载其他插件）、`default`（`on`/`off`）；上限 16 KiB，未知字段告警，越界拒绝。`$schema` 指向 `https://pi.dev/schemas/pi-roam-plugin.schema.json`。
- 一个插件文件夹包含：`plugin.ts`（用 `plugin("acme.polls")` 生成全插件命名空间）、`contract.ts`（给所有宿主和别的插件用的数据契约：kinds、接口、token、共享 schema）、`contract.server.ts` / `contract.worker.ts` / `contract.web.ts`（仅对应 facet 的 API）、`own*.ts`（只在插件内部 facet 间共享、不对外）、`messages.ts`、`store.ts`、`server.ts` / `worker.ts` / `web.tsx`、`test/`、`README.md`、`docs/`、`CHANGELOG.md`。
- **插件即 facet 集合**：每个 facet 用 `defineFacet((host, self) => …)` 默认导出，按文件名发现，“没有任何东西注册插件”；server facet 用 `thingServer` / `store` / 路由，worker facet 用 `switchedTools` / `thingHarness`，web facet 用 `thingPage` / views 等。
- 生命周期：非必需插件失败会被排除并报告（只写日志与 Plugins 页）；必需插件只有 6 个 base 离不开的内置插件，以及被设备策略或必需插件要求者；缺失/拒绝会导致启动失败。插件可运行时 `off/on`，关闭后任何宿主都不构建/加载它，其对其他插件的服务显示 `not_served`。`requires` 不强迫加载，只是开关时的联动提示。

**导入与身份规则（S8）：**

- 插件只能经 `@earendil-works/pi-roam/v1`（所有 facet；浏览器安全）、`/v1/server`、`/v1/worker`、`/v1/web`（另有 `/v1/web/kit` 给 base 组件实现与替换 token 的插件）、`/v1/testing*` 导入 base API；内置插件契约通过 `@earendil-works/pi-roam/v1/<plugin>` 与 `/v1/<facet>/<plugin>` 以**打包副本**进入每个导入者。
- 第三方插件要在自己的仓库里以 npm 发布契约（`./contract`、`./contract.web` 等），其他插件以固定版本依赖导入；`@earendil-works/pi-roam` 必须只出现在 `peerDependencies`/`devDependencies`，不得在 `dependencies`；React、React DOM、Elanor、Marked 等宿主包不可依赖，web facet 由宿主提供。
- 除宿主包外，**每个插件导入的东西都是自己的一份副本**（内置契约、相对路径文件、打包的 npm 依赖），在构建时冻结；修改被依赖的契约会重建所有导入者。因此跨插件共享的“身份”只能由 base 提供：组件 token（`useComponent`）、registry、命名 React context（`namedContext(name, fallback)`）、按名称与版本绑定的契约；普通对象/Context 跨副本不相等。
- 禁止直接 import Chord（唯一例外是 `pluginFile(path)` 读取插件自带文件，如 `.wasm`，且文档注明尚未批准）、禁止动态 `import()`（base 提供受控懒加载）；越过插件根目录的路径是构建错误。Facet 的源码边界由 `test/api-surface.test.ts`、`test/api.test.ts`、`test/entry-points.test.ts` 等钉住。
- 插件契约按 facet 拆分，避免把服务端代码带进页面包（`contract.ts`/`own.ts` 持所有宿主安全的内容；`contract.<facet>.ts` 仅对应宿主使用）。

**存储、消息与生命周期（S8、S13）：**

- 插件自己的表通过 `store` 声明（表、命名查询、写）；表以 thing id 为键；写在一个事务内；`self.tx` 提供事务；同步 SQLite。数据规则：**每个数据只有一个所有者，只经它写；不复制（用命名查询/join/exists）；不藏上限（列表用带 `more` 的 `self.list`）；索引与排序列不许可选；流式 token/进度等热数据不进被列表读的表**。
- 每个 thing 的单值（计数器/开关/文本）可用 `thingValue` 由 base 保存，事务更新、版本化、随 thing 退役；多人/Agent 同时编辑的文本用 `textServer` + 页面 `useCollabText`；kind 的 store 检查“方法只改它命名的部分”，避免整值读改写丢更新（例：`switchTool` 在事务内读存储行再改单个开关，而非 `setDisabled([...])`）。
- `thingServer` 钩子：`implement`（按调用者和授权生成对象，未授予的成员不存在）、`making`（提交前准备，抛错即不创建）、`made`（提交后，幂等重试）、`deleted`（thing 删除或 make 被拒后重试）、`workspaceGone`（工作区清除后重试）。这些都是**提交内持久化的 job**，崩溃后继续重试，因此必须可重复执行。
- 跨工作区/会话拥有的行由插件在 `SessionRemoved` / `PersonsRemoved` / `WorkspaceChanges` 中清理；归档不等于删除（归档可恢复），归档不触发清理。
- 消息用 `plugin.messages(catalog)`，key 是名字而非英文；面向人的文本按语言目录，prompt、工具描述、日志、错误码保持英文；secrets 不得进入错误、日志或状态。
- **热重载（apply）**：`pi-roam apply`、控制插件与 Agent 的 `pi__control__plugins__apply` 走同一路径。插件文件变化时，server、运行中的 worker、页面全部换新代码；在途调用在旧代码上收尾；表保留；新代码失败的插件保留旧代码。**base（`src/`、`/v1*` 入口、Chord）变化永不热加载**，只报告“restart needed”；页面 base 变化后 worker 会报 `outdated` 并拒绝会话，直到重启或 apply 重试。`hotSwapProbe` 检查 apply 后是否还有闭包/定时器/监听器把旧代际代码留住；要求 `page/ server/worker` 不在模块顶层创建永不停止的副作用，页面重挂载后只剩当前代与上一代。

**来源、安装与配置（S5、S8、S9）：**

- 来源包括：内置插件、设备策略来源（全部视为 required）、主人来源（`pi.json` 与应用批准）、主人的两个插件文件夹（Pi 配置目录下的 `plugins/`，以及机器级 `~/.config/pi/plugins`）；同名时 Pi 自己的加载，另一个作为问题列出（shadowed）。
- 来源支持 `npm:`、`git:`、git URL、本地文件夹；安装先解析目标版本、把包拉入受管 `plugin-copies/` 并**只读检查**（不执行代码、不安装依赖），再由发布流程提交、切换链接，失败可回退到旧副本；npm 以固定 Node 自带 npm-cli 运行、git/tar 来自系统，超时与进程组回收有上限。`chord.external` 依赖只能重启加载；npm 安装由作者在目录中自行执行，`apply` 校验 lockfile 后才接受。
- 配置分层：插件可声明配置文件（如 `mcp.json`、`models.json`、`keybindings.json`、插件自有 `acme.tools.json`），base 负责发现、监听、分层解析（admin 层 / Pi 层 / 应用层）与报告；`pi-roam config check` 等待每个 reporter，错误文本不含值（配置文件可能含凭据）；`//` 注释与尾逗号在列出的 JSON 文件被接受。
- 插件与 base 的测试：`/v1/testing` 提供 `testPlugin`（单 facet + base facet）、`testServer`（真实 server、worker 作为进程）、`testHarness`（测试进程内的会话 worker）、`openPage`/`componentPage`（真实 Chromium 上跑页面组件，带登录与角色）、`hotSwapProbe`、`testModelProvider` 等；插件已安装的发布版还要跑本地 release 测试。

### 3.5 things 层：数据与权限如何合一

`docs/things.md` 是最能体现 Pi Roam 工程取向的部分（S13）：

- **Answer 计算**：从角色行、thing 所在位置与开关，为每个“调用者 × thing × 工作区”计算一个 answer：其 ticks（含蕴含的 tick 与成员）、kind 与契约版本、相对工作区的深度、名称。权限不是散落在业务代码里，而是集中由 World 与规则计算；插件通过 `givesTo` / `answerOf` / admission 读 ticks，而不是直接读角色行。
- **一个 store，一个写入者**：`ThingsStore` 拥有全部 things 表，是唯一写入者，且不像外部导出；每次写走上统一的 `write`：先在提交的 `tx.check` 内检查调用者权限（server 代码无检查），再检查结构；被拒绝的调用者拿不到目标是否存在的信息（**无存在性 oracle**）；同一提交内挂起清理 job；Chord 采纳提交后先经 `World.apply` 发布变化帧，再回答写请求。其他插件通过 `Things`、`People`、`Workspace`、`Group`、`Person` 与列表对象访问。
- **Make**：kind 的 `make.atLeast` 规定谁能创建；`override: true` 的 kind 每个放置处只留一个（第二份创建/移入被拒），否则累加（additive）并可被下方 `Disable here` 隐藏或 `Hide`；`appliesOnlyBelow` 只作用于在它下面创建的工作区（会话默认值）；`seed` 在 Pi 预置一份（无 `make`）；`key`ed make 以 UUIDv5 生成稳定 id，镜像外部对象（如 Radius 模型提供商/机器），删除重建后 id 不变，因此别人存的选择仍能挂上。
- **归档、移除、移动**：归档用一个 `archivedAt` 在一个提交里给整棵子树打标记，World 缓存只保留 live 行，于是整棵子树立即从所有权限与持有中消失，只有归档列表还能看见；恢复精确还原；移除先在提交里切断顶行（立刻不可见），再按工作区逐个后台提交清理；移动工作区在提交时重写路径文本（其他行不存路径），并刷新下方缓存与打开视图。每次移动的预览先跑与移动相同的检查，避免泄露不该知道的节点。
- **两类“持久行”**：thing 行（随 `deleted` 清理）与工作区行（随 `workspaceGone` 清理）；`made` 只能写以本 thing 为键的行，对工作区行只能在它仍存在时更新，否则可能把已清除工作区的行写回来（文档给出反例）。
- **记录（records）与清理**：插件可为 thing 预留自己的行（`ThingRecords`：owner、token、thing），与 thing 的创建在同一事务线提交；thing 退役时按 owner 触发 `ThingCleanups` 步骤，secrets 插件的加密值即此模式。
- **设备策略在层内生效**：被策略屏蔽的 thing 对任何人（包括 server 代码）不给答案；seeded kind 可声明 `policy.restrict`、`policy.value` 与 `lock`，文件值变化按字段推送，锁定在每次 store 写提交的 `checkLocks` 校验，效果动作仅在 `effectsOpen` 时运行；`pi.json` 中某 kind 的条目只有该 kind 声明可被约束才生效。
- **World 的缓存、列表与开放视图**：规则读的表以 Chord cached tables 缓存在内存，只含 live 行；带索引与排序；memo 仅在会被再次查询处（有子节点或有人 watch）保留；watcher 监听 answer 变化，开放视图（Selection、子工作区列表、归档列表、确认弹层、名字解析、presence 路径）按提交增量更新或按 Key 补丁；`Locate` 按深度 O(depth)；删除/移动等变化只触达相关子树与 watcher。
- **引用会消失（References go away）**：任何两步之间 thing 都可能被删除、移走、隐藏、撤权或宿主关闭；读取保留最后状态，调用拒绝（只影响那个 thing，不失败整个渲染/循环/请求），事件停止且无结束标记，`ref.state` 给出原因（`failed/denied`、`ended`，链路断开是 `loading`）。被 flag tick 门控的动作要等引用 `live` 且授予该 tick 才执行。页面/worker/服务端都要自己决定何时放手引用。

### 3.6 会话、Agent 运行时与数据流

**会话与 Agent（S11）：**

- Session 是 `agent: true` 的叶子工作区；创建它的同一提交写出固定的 agent thing。Agent thing 的 ticks：`read`（all，Viewer）给出查看 transcript；`send`（people，Participant）给出所有消息（turn、steer、排队 follow-up、撤回自己排队项）；`stop`（people，Participant）；`configure`（all，Editor）给出模型/位置/压缩设置/主对话选择；`archive`（all，Participant）给出归档/恢复子 Agent；`spawn`（agents，Editor）给出新增 Agent 与设置工具白名单。**Send/Stop 是人专属 tick**；其他会话的 Agent 只能经 agent-to-agent 插件由服务端投影消息。
- **期望态与观察态分离**：`model`、`location`、`settings`（每 conversation）是人/Agent 的选择；`conversations` 是 worker 报告；**报告永远不改写选择**。同一 store 按 thing 键存放 A 的行、每个 conversation 的选择与报告；A 的读取窄投影 `desired` 避免报告写入时重读。会话名称可来自主对话首条输入（`nameFromFirstMessage` 时由 worker 回传命名），一旦有人改名就不再覆盖。
- **worker 报告围栏**：`OwnAgent` 的 `report` 用 `ctx.incarnation`（来自 Chord，绝不取自报告体）加服务端保存的 `seq` 做围栏；worker 被归档/移除后拒绝，恢复后的新 worker 续跑原工作。worker 在 Durable 有可运行任务或有 sleep 时保持存活；runner 变化的启动巡检会清扫无主行并启动 pending 会话，所以重启后无需人工打开会话也能恢复后台压缩等任务。
- **列表/头部不启动 worker**：A 在服务端由 things 层服务，读它从不启动 worker；页面显示模型与运行状态直接来自服务端。搜索索引是派生数据（`server/search.sqlite`，不进 Radius 备份），搜索先查 `SessionAccess` 的 Read tick 再排序返回，不打开 worker、不恢复会话。
- **主对话是选择**：`main` 写在 agent thing 上，由服务端 `setMain` 写入并发布摘要，worker 用 `SessionSettings.main` 跟随，页面用 `useMainConversation`；不能拿 root 来猜“是否主对话”，而用调用 conversation 的 `topLevel` 记录。
- **子 Agent**：A 的行注册子 Agent（名字唯一、`forkedAt`、`reply`、`tools` 白名单、模型、位置），归档是单独列；每个子 Agent 是 A 的一个 conversation，页面由 SubagentsBar / SubagentPane 展示；子 Agent 的 `tools` 白名单变成该 conversation 的 Durable 工具过滤器，`scope: "main"` 的工具永不下发子 Agent，子 Agent 固定可用 `pi__subagents__tools__send/answer/list`（以及 code mode 与其 section）。
- **停止与压缩**：Stop 先等 harness parts 就绪、提交计数、Durable abort，再把被撤回的人输入写进 `ReturnsDoc` 供发送者草稿恢复（三笔在独立上下文中写完，调用取消不会半途而废）；只能发送者本人撤回自己排队的输入；`/compact` 与 `cancelCompaction` 区分自动/手动/阻塞压缩。

**Transcript 与页面数据流（S11）：**

- 页面通过 `AgentConversation`（worker 上的对象）读取：`view`（Durable conversation view，图片为引用，mention 展开被清空）、`entries(query)`（更早页，最多 100 条）、`image(ref)`、`submit`（带 `whenBusy: steer|followUp`、`to: people|agent`、`requestId`）、`withdraw`、`returned`、`take`、`abort`、`compact`、`cancelCompaction`。同一 conversation 在 worker 上只有一份跟随对象，被多个读者共享（一人多设备也只一份）。
- **Entries 是不可变的提交记录**，页面按 conversation 合并进 `ConversationTranscript`（只增，按需加载更早页与 gap）；**流式答案是 live tail**；行只在提交变化时重建，不按 token 重建；有测试断言“新 entry 只渲染它的行”“流式思考只渲染它的 Detail”。读取失败的页/ gap 显示 Retry 且不再自动重试直到按下；丢 Read 不是加载失败，而是显示会话不可用。gap 只有在视口附近才加载；保留最近 30 行、上滚 10 行一步，滚回底部且静止后裁回 30 行，不裁剪选区持有的行。
- **读取范围与渲染成本**：`read` 列表决定组件在哪些成员变化时重渲染；读取却未使用的成员在卸载/隐藏时报告一次告警（测试会失败）。`held.can.<tick>` 是带授权快照的方法集合；页面组件禁止直接 `withTicks`，所有调用走 `useAction`（动作名绑定被持有的对象，策略在服务端按实时授权复核）。hold 有 `loading / unavailable / failed / ready` 四态，重连时 `ready` 保持同一对象不重挂载。
- **ReadAt 已读标记**：每人每会话一个只增的时间标记（最新最终回答的 timestamp）；只有真正显示会话的视图才写它；列表通过父工作区的 children 行携带 marks，不读 A 或 worker。
- **Presence**：页面显示会话即持有 `SessionPresence`（不落盘、不设时，关闭标签/断链/失去 SessionAccess 即离开）；`SessionHere` 是只在有人看时持有的完整名单。
- **聊天模式**：当另一位有 Send 的人也在会话中，主对话可在“对 Agent 说”与“对在场的人说”间切换（按人、会话、设备存偏好）；发给人的消息写为仅展示的 `ChatEntry`（不启动 run）；Agent 下一轮输入会带上一段未听过的聊天摘要（最多 100 条，丢弃数计入摘要）；`@Pi` 可显式叫 Agent。
- **Mention**：一条发送最多 100 个 mention，在 worker 上以 Agent 身份展开（文件、人、thing、模型等）；输入存位置与结果，展开块在窗口中清空文本只保留计数；模型、transcript 与“从首条消息命名会话”都用发送时的原文。

**Harness 与工具装配（S10）：**

- worker 在会话 store 上打开 Durable（`identity.client = "pi-roam"`）；`plugins/harness/` 把 `HeldThings`（会话 Agent 被授予 tick 的 thing）与 session objects（其 Workspace 与 agent thing）交给各类 part。**acting kind**（文档、会话默认值、会话自身、普通/项目工作区等）用 `thingTools` 给工具，每次调用再打开目标、按 tick 复核；**shaping kind**（coding 工具开关、机器、模型提供商）用 `thingHarness` 给 part（tools、prompt sections、hooks、tasks、effect、again、env、providers、ready）。一个 kind 可两者兼具（coding 工具）。
- 工具命名：`pi__<plugin>__<kind>__<verb>`（如 `pi__markdown_documents__document__edit`）；默认在 Code Mode 后（非 `direct`）；`scope: "main"` 仅主对话；工具参数为解析后的 JSON；每个 id 参数在描述里写明来源（列表工具、make 回答等）。成功的代码模式工具需 `structuredOutputSchema` 与 `structuredOutput`（`answered(value)` 同时给文本与值）；只读工具标 `replay: "safe"`，写工具默认不安全，重启时回答 `interrupted` 而非重跑；必须跨重启的写要用 `api.memo` 做幂等。
- **工具开关与 Agent 工具 kind**：给 Agent 的每组工具由 `AgentTools` 接口的 kind 承载，在放置处设置中出现在 “Agent tools” 分组；`switchedTools` 跟随开关，开关翻转后下一次请求就少工具，已在运行的脚本仍保留原工具直到结束；`manage` 开关（“Agents pick their own tools”）决定是否暴露该 kind 自己的配置工具；`switch` 工具与设置页共用 `switchTool` 部分方法，事务内合并。默认工具集、提示词段落、hooks 都随“被持有的 thing 与授权”重新计算；`againWhen` 只在 part 真正关心的值变化时重算。
- **Code Mode**：由 `pi.harness.codemode` 控制是否给 Agent；每个脚本在独立 worker 线程的 QuickJS VM 中运行，堆上限 64 MiB（`CODEMODE_HEAP_BYTES`），超限该脚本失败、worker 继续；除 `timeout_ms` 外无 CPU 限额，Stop 结束线程；从未跑脚本的会话不加载 wasm；脚本跨重启靠重放（已完成调用不再执行）；脚本内无 Node/浏览器 API。`api()` 查命名空间与工具签名；命名空间/工具说明按需读，避免每请求塞满工具描述。
- **Prompt sections**：`{ key, render }`，每次请求前渲染但只发送与上次不同的内容；文本必须只随内容变化（不能用当前时间等），否则破坏 provider 缓存；always-installed extension 放跨场景的 hooks/sections（如身份说明、mentions 读取规则），按约定不放工具（否则放置处无法关闭）。
- **Hooks / 审批 gate**：`beforeTool` 返回 `undefined`（放行）、`{ block: "why" }` 或 `{ sleep: { signals, until } }`（挂起等信号）；每次唤醒都从头重跑全部 gate，所以按参数做 key、对副作用做幂等；gate 可抛出 `notice: false` 的请求（`RequestSettled`）让真人批准，请求卡片显示结果，审批的参数发生变化会拒绝原调用；文档中的 `rc-approvals` 是参考实现。
- **向人请求**：Agent 工具 `ask`（向本会话合适的人提问并等答案）、`ask_elevation`（向会话或其上方的 Admin 请求临时 Admin，批准者选择结束时间，会话外批准会使会话变 Private）、`request`（请人创建 thing，先以 `__request_schema` 拉 JSON Schema）、`requests`/`withdraw`；问题答案回到发起对话，对所有有 transcript Read 的人可见；不要把凭据/登录句柄放进建议字段。
- **服务端代码给会话送输入**：只能通过 `SessionControl { session }`（对 server 开放，调用者身份由服务端决定）：`send`（带 author：插件/人员/其他会话 Agent）、`answer`（读取最新 N 条最终回答，不启动任何东西）、`stop`。人自己的消息/Stop走 `AgentConversation`，以人的身份；`submit` 拒绝没有作者的 server/worker 调用。
- **Secrets 与模型请求**：Secret 的值不进入 worker；登录在内存中为模型请求提供 request auth，仅用于模型调用。
- **文档即工具**：`pi.docs` 插件给 `pi__docs__tools__list/read`，读内置 `pi:` 文档与每个插件的 README/`docs/`（随查看实时读取，不需 apply）；`identity` section 约 110 token 告诉 Agent 它是什么；持有 This device 的 Work 时再给出 Roam 代码路径（约 140–200 token）。插件文档在 Agent 列表中的摘要来自 manifest `description`；只有 Agents 持有 This device 的 Work 时才给文件路径。
- **子 Agent / 后台**：子 Agent 工具（`pi__subagents__tools__*`）与 carrier task 由 subagents 插件拥有；工具白名单、`scope: "main"`、一次性子 Agent 的 `reply` 工具与 `afterTools` 结束 run；睡眠 worker 的唤醒器（ERNDL-1414）在 `harness.md` 中标为待做。

### 3.7 页面、UI 数据流与扩展点

**页面运行时（S12、S14）：**

- 页面是 React on Elanor；每个标签一个页面，`web.tsx` 插件以“当前登录的人”的身份运行。页面 base 由 `src/web/page.tsx` 启动 history 所有者、跟随站内链接、渲染 `PageRoot`；`PageRoot` 由 chrome 插件填充（没有插件填时显示 `no-root.tsx` 修复提示，而不是白屏）。页面运行时错误（渲染错误、未捕获错误/rejection、显式 `reportError`）上报服务器，按插件归因显示给主人与 Agent；插件不需要自己 catch。
- **地址即对象**：每个东西、会话、视图都有地址；链接粘贴给有权限的人即可打开；页面支持 Back/重载/链接与 modal route（`?modal=`）；`pageHold` 是随页面生命周期存在的持有（如始终存在的标题栏项）。
- **Holds**：`useHeld` / `useThing` / `useWorkspace` 等返回 `loading/unavailable/failed/ready`；`read` 列表声明组件渲染的成员，决定重渲染与“读而未用”告警；`held.data` 的成员按 `read` 保证存在；`held.can.<tick>` 是按授权快照的方法集合；`held.plain` 是任何被允许的人都能读的非 tick 成员；所有写走 `useAction(held)`，动作有 pending/error，不抛异常；优化 UI 可以先展示猜测，接受的状态以方法返回/推送为准。
- **扩展三种机制（S14）**：
  1. **替换 token**：组件 token（`plugin(...).component`）由 `Components` registry 解析；`componentOf(Token, Impl, { replaces: true })` 声明的替换无论插件顺序都赢过内置实现（多个替换中按插件顺序第一个赢），拿到的是 token 的 props（模型，或成品 + `BuiltIn`）。例：`TitleBarView`、`CodingScreenTitle`、`ComposerFooterView`、`AnswerFoot`、`Transcript`、`SessionComposer`、`PaneLayout` 等都能单独替换。
  2. **在位置上添加**：位置 registry（`CodingRailSections`、`CodingRailRows`、`CodingRailActions`、`SessionParts`、`ComposerParts`、`HomeParts`、`ProfileRows`、`PiSettings`、`MachineSettingsParts`、`PublicAddressParts`、`ShareParts` 等）按插件顺序组合，条目形如 `{ slot, part, order?, component }`；也有按 kind/动作/地址分键的 registry（`CodingRailRows`、`toolCard`、`entryRenderer`、`fileViewer`、`mentionType`、`ModalRoutes` 等）。
  3. **就地声明**：`TitleBarItem`、`TitleBarTitle` 挂在插件自己的树里，只要挂载就在标题栏显示，并带自己的 context；`useChrome`、`usePhoneNavigation` 同理由宿主触发。
- 页面文本走 `messages.ts` 的 `useMessages` 与 slot（句子中嵌入组件时保持组件不重挂载）；重库（KaTeX、Pele、Shiki）由 base 用字面量 `import()` 拆成懒块，插件没有动态 import，只能经 base 或宿主包获得；Markdown 的公式/图/代码用同一套引擎，加载失败显示源并下次重试。图片、文件、转录都通过专用 provider/token 接入（`FileViewers`、`Transcript` 等）。
- **性能/交互细节（已核实，可直接借鉴）**：流式输出逐字显示用 `TextReveal` 画在 React 渲染之上，每 token 只渲染展示该文本的组件；运行中的行只在其步骤变化时渲染，流式 thought 只有其 Detail 渲染；行用 `content-visibility: auto` 跳过屏外绘制，按浏览器记忆的高度布局，滚动锚定保留读者位置；`keepMounted` 只在重挂代价高（HTML widget 的 iframe、Markdown 编辑器的滚动/光标、白板、终端、Changes）时使用，且隐藏期间成本照算；代码高亮只着色屏幕内块（文档给出 1 MB TypeScript 文件对比：整文件 233k spans / 480 MB DOM vs 可见块约 2k 节点 / 33 MB）；Safari 缺滚动锚定时走不跳行的降级布局。

**扩展点全景（S14 摘要）：**

| 区域 | 主要可替换 token / 可贡献 registry / 钩子 |
| --- | --- |
| 窗口与 chrome | `TitleBarView`、`TitleBarItem`、`TitleBarTitle`、`AppTiles`、`PersonInitial`、`useChrome`、`useTitleRow`、`usePhoneNavigation`、`PageRoot`、宿主能力 registry（`HostKeepsSignIn`、`HostPhoneRail`、`HostNeedsSeparateBar`） |
| 页面/视图 | `thingPage`、`workspacePage`、`workspaceView`、`personView`、`groupView`、`appView`、`modalRouteView`、`pageHold`、`command/useCommand`、`Recommended`、`MakeElsewhere`、`PiSettings`、base 组件 token（`Settings`、`Share`、`Invite`、`MoveDialog`、`PageView`、`HostedView`、`SheetFrame` 等） |
| Coding app / 会话 | `RailView`、`RailRowView`、`RailFootView`、`CodingRailSections/Rows/Actions`、`CodingScreenTitle`、`SessionStripView`、`useSessionTabs`、`useDrawerSwipe`、`StartComposer`、`SessionFrame`、`SessionHere` |
| 面板 | `PaneLayout`、`PaneTabBar`、`PaneTab` |
| Transcript / composer | `AnswerFoot`、`ComposerFooterView`、`Transcript`、`SessionComposer`、`Composer`、`AttachDrop`、`TranscriptColumn`、`TranscriptDock`、`WorkingMark`、`SenderLine`、`PathChip`、`ThingItem`、`MessageMention`、`SessionCommands`、`TranscriptEntryLink`、`entryRenderer`、`toolCard`、`MessageFoot`、`RunHead`、`RunLine`、`SessionParts`/`sidePart`、`composerPart`（controls/footer/below/suggestions/attach）、`useSessionSide`、`useOpenConversation`、`ConversationPicker`、`SubagentsBar`、`SubagentPane` |
| 其他内置插件 | `fileViewer`/文件面板、`homePart`、`preferenceView`/`preferenceSection`/`profileRow`、模型选择与提供商行、`MentionTypes`、`MachineSettingsParts`、`PublicAddressParts`、`ShareParts`、登录/恢复/Radius 表单、侧面板（`SessionInfoPane`、`TerminalsPane`、`ChangesPaneToken`、`StepsPane`） |

**Agent 写出的 HTML widget（S5、S12）：**

- `html-widgets` 插件保存 Agent 写的 HTML，每个版本都保留；每个 widget 经 widget 路由在**独立 origin 的沙箱 iframe** 中显示，HTML 本身只有 Agent 能写；Agent 工具 `frames`（谁打开了哪个 widget）与 `run`（在已打开 frame 中执行代码）；widget 可用 `pi.send` 把消息发给会话 Agent（渲染为 transcript 中的消息），`pi.download` 在用户在 Pi 的问题里确认后保存文件；打开中的 widget 遇到的错误会带报告者进入 Agent 的下一次请求。页面 base 负责提供 head 标签与所需 CSP，widget 的隔离由独立源路由承担。
- 注意：这里的“沙箱”是浏览器同源隔离 + CSP 的展示隔离，不等于宿主侧执行沙箱（Agent 仍在宿主 shell 有完整权限）；文档也提到 Markdown 编辑器以 shadow root 承载 CodeMirror 以处理页面 CSP 约束（S12）。

### 3.8 多人协作与远程访问（Radius）

- **三种进入方式**（S15）：本机地址（任何能到的本机/隧道用户，用 Pi 自己的登录 token）；Radius 身份（Radius 身份 + 角色，Radius view cookie + Pi token）；无账号邀请链接（经 Radius 的 admission guest cookie + Pi token）。邀请链接可设有效期（1 分钟到 90 天）、使用次数、备注；有效期/使用/撤销只由 Pi 管理。
- **两条规则**：Rule 1 “Pi 决定，Radius 镜像”——谁能通过 Radius 到达 Pi 由 Pi 计算并整体上报（`PUT /v1/servers/:serverId/access`，`users` 是有角色的人，`admissions` 是经链接产生的有效登录；每次变化/连接都发，失败由下次变化或连接修复，不自动重试）；Rule 2 “经中继的登录属于它的通道”——host link 中继的请求，Pi 的登录 token 只有在它为该通道的 Radius 主体签发时才生效（主体可映射为 owner / Radius 用户 / admission），防止两人的 cookie/token 串用，也让登出与撤销在两侧一致。
- **可替代性与边界**：Radius 只存在于 radius 插件；没有它时，邀请链接退回 Pi 主机名或页面自身地址（局域网/回环地址时邀请面板会提示只在本机有效）。公网地址、邀请链接、`PiRelays`、`RolePersons`、`RelayedIdentities` 是通用的扩展点；文档把部分新契约名标为提案，同时注明已建步骤 1–4（见 §6.3）。
- **角色与分享的语义**：给某人有角色的那一刻，Pi 上报并让 Radius 列出该 Pi；撤角色立即在 Pi 侧拒绝，下一次上报把人移出 `users`（已发的 view cookie 最多 12 小时内只能到“无权限”页）；End sign-ins/移除人/撤销链接带 `removePeople` 会终止 sign-in 并在下一次上报移除 admission；链接无账号与之后用账号登录会成为两个人（文档列为待决问题）。
- **与 Peri 的直接冲突**：Pi Roam 的多人体系建立在“有账号/身份系统、邀请/角色、外部中继”之上；Peri Mini 没有内置用户体系，部署级 Bearer 即全部权限，且只允许单一可信操作者、回环监听、无 CORS/TLS/限流/多租户隔离（S-P7 §1.2、§11；S-P6）。

### 3.9 生命周期、升级与恢复

- **supervisor 与 start-check**：后台 server 由 supervisor 守护；重启前 `start-check` 检查 checkout 的 lockfile 是否安装、构建产物是否比源码新、各入口能否加载、检查期间文件是否又被改；任一失败就拒绝重启并保持旧 server 运行。`pi-roam restart` 先做同样的检查，再交给 helper 进程完成新旧交接（防止 Agent 在自己 shell 里重启时把 worker 连带杀掉）（S9）。
- **worker 故障语义**：启动 60 s 未就绪被杀；崩溃会话失败；1 分钟内第二次失联（不是崩溃）也判失败；失败会话按 1 s 起倍增、上限 10 分钟的退避自动恢复，或被 `retry`/apply 立即拉起；worker 主动 stop 则暂停到 retry。旧版本 worker 发现契约不匹配会报 `outdated` 退出，runner 将其记入 `WorkerRefusals`，页面对该会话显示需要重启；重启后过期 worker 退出。worker 在重开 store 前先取会话 `processLock`，后继等待前一个退出。server 正常关闭会先结束路由上下文再关 worker link，因此是 stop 而非崩溃/失联（S9）。
- **数据版本与迁移**：store 数据自首个 release 起从 version 1 开始；任何 schema/kind ticks/input/存储文档变化都升版本并带迁移与“打开旧 store”的测试，不允许原地改（`data.md`，S6、S8）。Chord 的 selection store（插件开关与来源）在 server store 中，启动加载插件前直接以 SQL 读取，并按其目录记录校验列语义。
- **备份**：`backup` 插件（备份目标、上传、恢复与恢复后携带项）、`pi-roam restore`、Radius 备份，以及服务器启动时替换 staged 数据（未标记完成的 staged 数据会被丢弃）；搜索索引是派生数据、不进 Radius 备份（S5、S11）。

## 4. 关键工程模式（证据 → 机制 → 可迁移性/代价）

### 4.1 模式对比表

| 模式 | 证据 | 机制要点 | 可迁移性 | 代价/失败边界 |
| --- | --- | --- | --- | --- |
| 三宿主 facet + 版本化契约 + 热重载 | S8、S9；`plugins.md`、`base.md` | `plugin.json` + `plugin.ts` + `contract*.ts`；`server.ts` / `worker.ts` / `web.tsx` 按文件名发现；导入只走 `/v1*` 与契约副本；跨插件身份靠 token/registry/namedContext；`apply` 热换 while 表保留，base 需重启；`hotSwapProbe` 防旧代际泄漏 | 高：契约化扩展点、失败排除并报告、重载边界与代际回收可作为任何插件/UI 扩展的基础设计 | 高复杂度（自研加载器/构建/热重载/代际追踪）；逻辑隔离≠安全隔离；插件可横跨三个信任域；TypeScript/Node 栈绑定 |
| 提交时权限 + 单一写入者 | S13、S8；`things.md`、`plugins.md` | 角色行 + ticks 计算 answer；写与权限在同一 `tx.check`；拒绝无存在性 oracle；一个 store 一个写入者；`made/deleted/workspaceGone` 作为持久 job 幂等重试；部分方法防止丢更新；typed ids 与 key 函数 | 高（原则）：权限与数据变更同一事务、拒绝不泄露存在性、可重试的提交后副作用、部分更新语义 | 需要 things layer 级别的 World/缓存/watcher/迁移与严格纪律；角色只覆盖 Roam 对象，不约束 shell；所有插件必须遵守 |
| 每会话 worker + Durable + harness parts | S9、S10；`base.md`、`harness.md` | 每会话 fork 一进程、独立锁/store；idle 休眠；故障/失联/过期分类；worker 报告按 incarnation+seq 围栏；期望态与观察态分离；acting/shaping part 按 held things 动态装配；switched tools；Code Mode 独立 QuickJS 64 MiB + 读重放/写不重放；hooks 可挂起等真人批准 | 中高：desired/observed、报告围栏、列表不启动 worker、工具按“配置 thing”开关、只读重放与写幂等语义 | 与 Peri 的 Rust RCRA/ACP/Session 所有权重叠，不应引入第二运行时；每会话进程与常驻 worker 的内存/调度成本；脚本超时/重放边界需测试 |
| “已提交事实 + 流式尾部”的 UI 模型 | S11、S12；`sessions.md`、`page.md` | entries 不可变；页面模型只增；streaming 为 live tail；行按提交重建而非 token；`read` 列表追踪渲染成本与未用读取；hold 四态 + `useAction`；乐观 UI 非权威；`keepMounted` 显式声明代价 | 高（设计）：任何 GUI 客户端（Web/TUI）都可复用“已提交状态 + 易失预览 + 显式读取依赖 + 错误/重试”的分层 | 需要客户端有清晰的 committed/preview 模型与性能约束；React 性能手段依赖浏览器能力（content-visibility、滚动锚定）；Pi Roam 的 Web-first 与 Peri Rust TUI 实现不通用 |
| 页面扩展：token/registry/就地声明；沙箱 HTML widget | S14、S12；`ui-extension-points.md`、`page.md` | 组件 token 可整体替换；位置 registry 按插件顺序组合；namedContext 解决跨副本身份；`HtmlWidgets` 用独立 origin iframe + 版本化 + `pi.send`/`pi.download` + 错误回送 Agent | 高（候选）：GUI 自定义可只在呈现层提供有限的 slot/token 与沙箱页面；与 Peri 已有 MCP Apps 边界天然接近 | 需要 UI host 契约与版本管理；插件代码仍在用户页面权限内；独立 iframe 的隔离与 CSP 必须由 GUI host 真正实现；不能把页面 token 当权限边界 |
| 来源暂存预览 + 管理员策略 + 启动/重启保护 | S5、S8、S9；`README.md`、`base.md` | 来源解析→暂存受管副本→只读检查→提交→切换链接→失败回滚；device policy 限制来源/必需/拒绝；`start-check` 阻止坏重启；配置分层与 reporter；私有目录检查 | 中：若 Peri 将来分发 GUI 插件包，可借鉴“先检查后启用、管理员策略、回滚与启动前检查” | 大量文件系统与本地 npm/git 耦合，和 Peri“减少文件系统依赖、推崇网络依赖”冲突；管理员策略与配置权威要避免第二套来源 |
| 文档即工具 + 自扩展闭环 | S5、S7、S10 | 内置 `pi:` 文档与每个插件 README/`docs/` 由 Agent 工具读取；插件 `plugin new`/`check`/`apply`；Agent 可在持有 Work 时编辑插件并热应用 | 中高：插件自带文档并被 Agent 可读、脚手架与检查命令、开发用 checkout 闭环 | Agent 改插件=改受信 server 代码或工具装配，风险高；Peri 必须受 MetaHarness 冻结、审批与信任边界约束，不能默认开放 |

### 4.2 逐项拆解（证据 → 机制 → 代价）

#### 4.2.1 三宿主 facet：边界清楚，但不是安全边界

- **证据**：`plugins.md` §1 的插件清单与 facet 描述；`base.md` 的 `src/` 布局与 API 入口表；`test/api-surface.test.ts` 等边界测试；`hotSwapProbe`（S8、S9）。
- **机制**：把“插件能做什么”拆成三个宿主上的 facet，每个 facet 只能导入对应宿主的 API；所有注册都是数据（thing、tool、view、route、registry 贡献）；跨插件调用通过契约文件与 base 提供的 registry/token；apply 时按代际构建、重载与回收；失败插件留出并报告，只有 required 才阻止启动。
- **可迁移性**：Peri 若做 UI 扩展，可以借“清单 + 分面 + 版本化契约 + 失败隔离/报告 + 代际回收”的结构，但应**按信任域拆成不同的包/系统**：受信服务端扩展（MCP/MetaHarness）、会话内 Agent 能力（MCP 工具/skills/subagents）、呈现层扩展（GUI host）。不要把一个包默认同时拥有三域权限。
- **代价/前提**：需要稳定的契约版本策略、构建管线、热重载与代际回收测试、插件开发工具链；运行时复杂度高；对非 TypeScript 栈只能借鉴契约与 lifecycle 结构，不能直接复用实现。

#### 4.2.2 提交时权限与 things 层：把“非泄漏”落到数据层

- **证据**：`things.md` 全文，尤其 `ThingsStore`、`write`、`tx.check`、`World`、`admission`、`keyed-make`、`archive/removal`、持久 job 的 `made/deleted/workspaceGone`；`plugins.md` 的 “A method changes what it names, nothing else” 与 “References go away”（S8、S13）。
- **机制**：权限从角色行与放置处继承计算成 answer；写请求与权限校验在同一提交；列表/定位不泄露不存在或无权对象；用持久 job 保证提交后的副作用最终执行且可重复；thing 引用随时可能消失，读取保留最后状态、调用拒绝；所有数据只有一个写入者，其他模块用命名查询/事件读取。
- **可迁移性**：对 Peri 的直接对应是“会话/回合/队列是唯一事实源，UI 视图只是投影”：UI 不应写库或复制权威状态；新能力（如 GUI 文档、插件配置）必须明确唯一写入者与事务边界；若引入共享持久数据，先确认它不属于 Swarm 状态库/Peri 会话库的权威范围（数据库表变更须用户批准）。`Partial update`、`no existence oracle`、`idempotent post-commit jobs`、`references can vanish` 都可作为设计检查项。
- **代价**：需要自建或改造权限/缓存/视图层；每个新增 kind 都要声明 ticks、make、override、cleanup；测试成本高（项目里有差分测试、plan test、计数工作测试）。Pi Roam 花了大量篇幅在 World 缓存与增量更新上，Peri 若不需要多人角色继承，不应引入同等体量。

#### 4.2.3 每会话 worker + Durable + harness parts：动态装配但有明确上限

- **证据**：`base.md` 的 runner/worker 生命周期、`harness.md` 的 parts/tools/hooks/code mode/子 Agent/请求、`sessions.md` 的 desired/observed 与报告围栏（S9、S10、S11）。
- **机制**：把“Agent 当前拥有哪些工具/提示/hooks/环境”表达为“会话被授予的 thing 的集合 + 每种 kind 的 part”；改变配置（coding 工具开关、会话默认值、位置）就是改变被持有的 thing 或授权，而不是在 worker 里直接改内存；工具默认在 Code Mode 后发现与调用，读/写有重放语义；审批 gate 可把工具调用挂起为对真人的请求；服务端只能以 `SessionControl` 向会话投递输入并注明作者；列表/搜索不启动 worker。
- **可迁移性**：与 Peri 的 MetaHarness（会话创建冻结能力、中间件按策略装配）方向一致：**能力来自可枚举的配置对象与策略，进入下一轮 Reason 的目录；会话/列表展示不得启动执行**。可借的点：desired vs observed 分开、worker 报告用执行代次围栏、只读重放/写不重放、工具按配置开关且改动在配置提交处合并、列表/搜索先查访问权且不触发执行。
- **代价**：Pi Roam 的 Durable/Chord 是另一套 Agent 与持久运行时；Peri 已拥有 `peri-agent` RCRA、`peri-runtime`、Thread MQ、会话存储与 ACP 投影，**不得引入第二套 agent loop 或第二套执行账本**。Pi Roam 的每会话常驻 worker + Durable 任务也为“跨重启恢复”付出复杂度；Peri 已有自己的恢复/中断规则（无 live host 502、`waiting` 等），应沿用。

#### 4.2.4 UI 数据流与扩展点：可做 GUI 的骨架，不能替代协议

- **证据**：`page.md` 的 holds/useAction/performance/渲染约束、`ui-extension-points.md` 的扩展点索引、`sessions.md` 的 transcript/read marks/presence/chat mode、`html-widgets` 的描述（S11、S12、S14）。
- **机制**：页面由旧到新合并不可变条目；流式输出是易失尾部；读取声明驱动重渲染与成本提示；写通过带授权的 action；错误与不可用有显式状态；插件的视觉扩展通过 token/registry 组合而不是猴子补丁；agent 生成内容以 HTML widget 形式在独立 origin 沙箱里版本化展示，交互经受控消息回到会话。
- **可迁移性**：Peri 的任何新 GUI 都应采用同样的**视图不权威**原则：输入提交经有身份的协议（Managed API 的 `inputId`/`Idempotency-Key`、SSE 游标/`gap`/重连、`turn_id`/item 序号），历史读取与实时 Tail 分开，断线与后端不可达显式呈现；UI 扩展只消费公开 API/事件与自己的本地状态。Pi Roam 的 `html-widgets` 与 Peri 已设计的 MCP Apps（SEP-1865）方向一致：MCP server 提供 `ui://` 资源与工具绑定，下游 Host 负责 iframe/CSP/postMessage，Peri 通过 ACP facade 投影 attachment/请求/结果（S-P9、S-P10）。
- **代价**：浏览器 UI 需要 CORS/同源/代理、认证存储与 CSP 策略（Peri 网关当前无 CORS/TLS/用户体系）；若走 Peri 现有 ACP MCP Apps facade，而 GUI 走 Managed Agents HTTP，还需补上 Apps 在 Managed API 的投影或让 GUI 经 ACP 连接，这是未决设计点（§5.6）；token/registry 体系需要组件测试（真实浏览器）与 API surface 测试，否则边界会腐化。

#### 4.2.5 来源/分发/策略：运营成熟，但前提是本地 Node 插件生态

- **证据**：`README.md` 的 `pi-roam plugin` 命令、目录布局与配置分层；`base.md` 的 plugin-sources/selection/hot reload/restart 细节；`plugins.md` 的 manifest 与设备策略（S5、S8、S9）。
- **机制**：插件来源先进入受管副本并只读检查；profile 版本与 peer 依赖约束；管理员 `pi.json` 可关闭主人目录/限定来源/要求/拒绝；apply 与重启有明确边界；启动前检查防坏重启；落盘数据自 v1 起版本化与迁移。
- **可迁移性**：若 Peri 未来需要“安装第三方 GUI 扩展/插件包”，可借鉴暂存检查、操作者策略、升级回滚与启动前检查；但 Peri 的原则是“减少文件系统依赖，推崇网络依赖”，文件系统依赖应留在 `mcp-packages` 层以下，所以**不宜**把本地 `node_modules`/文件夹热重载作为核心插件机制；更贴合的是网络化 MCP server/制品与 Swarm 注册表，GUI 扩展包则尽量由客户端按其自身模型分发与隔离。
- **代价**：Pi Roam 这套体系依赖 Node 26、npm、git、tar、文件权限、OS 服务管理（supervisor）与本地 SQLite；跨平台碎片（Windows 标记进行中、Socket 路径长度、named pipe 防伪）很明显，Peri 若自建同样复杂度需要谨慎评估投入。

#### 4.2.6 文档即工具与自扩展：对 Peri 的提示

- **证据**：`pi-roam.md` 与 `harness.md` 的 docs 工具、`identity` section、`plugins/control` 的 `new/apply/restart` 工具；`README.md` 的 `pi-roam plugin new/check` 与 `developing.md` 的开发闭环（S5、S7、S10）。
- **机制**：插件文档随包发布并可由 Agent 按需读取；插件创建与检查有脚手架与静态校验；Agent 可以改自己的插件并 `apply`，但这是主人 Work 权限下的受信行为，受设备策略与重启边界约束。
- **可迁移性**：插件自带 README/文档并暴露给 Agent 是低成本高收益的模式；契约/配置的检查命令与失败定位对长期维护有价值。但“Agent 可直接改并热应用服务端插件”在 Peri 必须经过 MetaHarness 冻结策略、审批与边界审查；UI 侧可以让 Agent 生成沙箱化的界面内容，不应让它改动服务端执行逻辑。

## 5. 与 Peri 对照及候选方向（研究性，非批准设计）

### 5.1 Peri 现行约束核对（已核实）

- **主链固定**：`peri-tui → peri-acp → peri-agent::run_react_loop`；NSH 与其他 Managed Agents 客户端连接 Swarm 网关，由 Mini 本地调度或 Cluster 的 Rivet 适配器把请求路由到会话执行者；网关在进程内使用 ACP Host，不另建 Agent 循环（P2、P5、P6）。
- **Swarm 分层**：单一 `swarm-session` actor（Cluster，key `["agent", logicalId]`）→ 进程内 ACP Host → 同一个 Peri Agent；Mini 用本地目录按 `logicalId` 调度，不装 Rivet；两种部署共用共享服务与会话执行逻辑（P5、P6）。
- **双库与权威**：Peri 会话库（thread/消息/MQ/冻结上下文）与 Swarm 状态库（会话映射/环境/turn/注册表/调度/Vault/artifacts 元数据）分离，两 DSN 必须不同库；Mini 用 PGX/PGBoxDB、Cluster 用 PostgreSQL 18；数据库表结构变更须用户明确批准（P1、P5、P6）。
- **Mini 的信任边界**：仅单一可信操作者；网关/Sandbox 宿主端口应只发布到回环；持有部署密钥者可在 `type=none` 会话内读写文件、运行本机命令、触发插件/hooks/stdio MCP；`MiniFull` 允许内置 MCP、stdio MCP、插件、settings hooks、内存 cron；`ClusterClosed` 关闭本机能力；部署能力由启动入口决定，HTTP 不能扩展；宿主使用 `Bypass`，声明了审批要求的 MCP 仍走审批（P1、P5、P6）。
- **外部协议**：对外是 OpenAI Managed Agents HTTP + SSE（契约版本 2，`x-peri-swarm-expect` / `x-peri-swarm-contract`，事件信封、游标、`gap`、审批与 AskUser、items/turns）；对 ACP 客户端是 ACP v2（`peri.eventSchema: 2`，历史窗口 V1/V2）；ACP 是外部出口，MCP 是内部依赖（P1、P3、P5、P7）。
- **无用户体系/多租户**：接入指南明确“没有内置用户体系，部署级 Bearer 即全部权限”；未实现 CORS、TLS、速率限制、配额、多租户隔离（P7 §1.2、§11）。
- **会话生命周期**：同一会话同时只准入一个普通 turn（`409 turn_in_progress`）；无 live host 时 update/delete/cancel 返回 `502 session_resume_required`，只读可从持久视图回答，新输入会重新附着 host；宿主机重启只恢复只读视图，不重建在途 turn、不跨机接管；`on_start` 只在激活时恢复只读视图；睡眠由 Rivet idle + `keep_awake` 决定（P1、P5）。
- **能力冻结与插件**：MetaHarness 在会话创建时把能力来源、工具提供者、提示词覆盖固化为策略；宿主按策略装配，后续配置变化只影响新准入会话；工具目录按 Reason 固定；MCP 连接/刷新有准入与来源边界；Peri 自己的“插件”当前主要作为技能、子代理、命令、MCP 来源等能力来源，输入时选择插件只生成指引，连接地址/请求头/凭据由宿主配置，客户端不能附带，工具仍受会话冻结策略与权限约束（P8）。**未在已读设计文档中发现与 Pi Roam 等价的 GUI 视图插件机制**（观察范围限于已读 docs；不等于代码全量审计）。
- **TUI 数据流**：消息区由 bridge 的单一快照发布（`VIEW_MODELS` 携带 items 与 generation），committed 与 CurrentTurn 及独立 UI 状态分开；业务终态与预览分别结算；视图轮次不是 Swarm 权威 Turn；历史窗口保护视口与阅读位置（P4）。
- **已有交互式 UI 路径**：Peri 已设计 MCP Apps relay——`PERI_MCP_APPS` 在进程启动时冻结 deployment profile，在 MCP 协商中传播 UI capability；下游 Host 通过 ACP 的 `peri/mcp/apps/list|attach|request|cancel|detach|close|rerun` 获取限定作用域的 attachment、查询资源、经同一权限/HITL 分派调用工具；**iframe、CSP、Permissions Policy、postMessage 与页面生命周期由下游 Host 实现**，Peri 不实现；页面不持有 MCP peer 或服务器凭据；`peri-tui` 不参与（P9）。
- **工程原则**：协议模型、领域模型、持久化模型与视图模型不得相互泄漏，边界处校验与转换；同一领域规则一份权威接口 + 多 adapter；异常暴露不吞；面向并发与故障（幂等、竞态、事务边界、超时、取消、重试、背压、资源释放）；减少文件系统依赖、推崇网络依赖（文件系统依赖转移到 `mcp-packages` 层以下）；数据库表结构须用户批准（P1）。

### 5.2 契合点（可以借用的原则与结构）

1. **UI 不拥有事实**：Pi Roam 页面以已提交 entries 为真相、流式输出为易失尾部，乐观 UI 非权威；Peri TUI 同样以 committed 快照 + generation 与独立 UI 状态分层。这可以直接成为未来 GUI 客户端的硬约束：只读历史来自 Managed API items/sessions/turns，实时来自 SSE，断线/缺口/重复显式处理；GUI 不得从数据库或内部状态补写真相。
2. **契约化扩展点**：Pi Roam 的组件 token/registry/namedContext 与版本化 `/v1` API 说明“可自定义 UI”不必暴露内部领域对象；GUI 可以定义小型版本化 slot/token 契约，插件只贡献视图与交互，不接触执行内核。Peri 已有 MCP Apps 作为标准化的“工具绑定 UI”路径，两者可并存：通用界面扩展用 slot/token，工具专属界面用 MCP Apps。
3. **能力来自可枚举配置对象**：Pi Roam 的 Agent 工具由“被授予的配置 thing + kind 的 part/开关”决定；Peri 的 MetaHarness + Middleware + 冻结策略已是同一方向。任何 GUI/插件扩展若声称“增加工具/提示”，必须走 MCP server + MetaHarness 策略/注册表，而不是由 UI 侧直接向 Agent 注入。
4. **只读模型不启动执行**：Pi Roam 明确列表/头部/搜索不启动 worker；Peri 也强调只读历史不启动任务（`ACP` 打开只读历史不启动任务、Swarm 无 live host 的只读从持久视图回答）。GUI 的列表、搜索、状态展示必须沿用此原则，仅在显式输入/恢复意图时触发执行。
5. **操作者策略与失败边界**：Pi Roam 的 device policy、来源暂存预览、start-check、重启/热重载边界，对应 Peri 的部署能力配置（`MiniFull`/`ClusterClosed` + 会话冻结策略）与配置权威面；可借其“先检查后启用、失败保留旧状态、重启前置校验”的运维形态，但权威仍应是 Peri 的部署配置与会话冻结策略。
6. **文档与插件自描述**：Peri 有 `docs/reference`、能力冻结与工具发现；若引入 GUI 扩展，为每个扩展提供机器可读清单与可被 Agent 读取的 README/docs，有助于维护与排错（但 Agent 只读文档，不应因此获得修改执行代码的权限）。

### 5.3 冲突点与不可照搬之处

| 冲突 | Pi Roam 做法 | Peri 约束 | 结论（推断） |
| --- | --- | --- | --- |
| 一个插件横跨三个信任域 | 同一插件可同时有 server（受信代码）、worker（Agent 身份）、web（用户身份）facet，共用 store 与契约 | 协议/领域/持久化/视图模型不互相泄漏；Mini 插件/hooks 以网关进程 OS 权限运行；外部出口 ACP | 不应照搬“单插件三宿主”；至少把**能力插件**（MCP/受信）与**UI 扩展**（呈现层）拆成不同包与不同信任边界 |
| 多人分享是核心 | 角色、组、邀请链接、匿名加入、Radius 中继 | Mini 无内置用户体系；部署密钥即全部权限；单一可信操作者、回环；无 CORS/TLS/限流/多租户隔离 | 不能在 Mini 上叠加分享/多用户；若要做，需要独立身份/授权/传输/威胁模型与验收，不是 GUI 的附属功能 |
| 角色不约束 shell + Alpha 无沙箱 | 角色只管 Roam 对象；Agent 有全机权限；插件是主人代码 | Mini 也允许本机命令/插件/hooks，但明确只面向单一可信操作者、要求回环与可信配置；Cluster 关闭本机能力；hosted 沙箱是独立 `peri-sandbox` 服务 | 不能把 Pi Roam 的权限模型当作沙箱；用户可观察界面运行在浏览器不等于安全隔离；涉及不受信插件/多用户必须另设隔离（MCP 进程/沙箱/独立服务） |
| things 层作为统一数据/权限模型 | 自带 things store、World、角色继承、ticks、跨插件 store | Peri 已有两套权威存储（会话库 + Swarm 状态库）与严格 schema 审批；不引入平行调度或存储；减少文件系统依赖 | 不引入第三套 things/World 存储；可借“提交时权限 + 单写入者 + 部分更新 + 引用会消失”的规则用于 GUI 自己的状态或未来的显式服务，但不得改写 Swarm 状态库权威 |
| 插件直接贡献 Agent 工具/提示/hooks | worker facet 调 `switchedTools`/`thingHarness`/prompt section/hooks，热重载生效 | 工具走 MCP 准入与 MetaHarness 冻结；插件选择只给模型指引；宿主决定连接与凭据；工具目录按 Reason 固定；不可另做控制链 | GUI/UI 插件不得注册 Agent 工具或 prompt；能力扩展走 MCP/注册表/冻结策略；UI 插件重载不得改变运行中会话的能力 |
| 本地 npm/目录热重载插件 | Node 26 + 本地插件文件夹 + npm install + apply + `chord.external` 需重启 | 减少文件系统依赖、推崇网络依赖；文件系统依赖降到 `mcp-packages` 以下 | 对外部能力优先网络化 MCP/制品；UI 扩展由 GUI 自身模型分发；不要把本地插件目录/热重载作为核心架构 |
| 技术栈与规模 | TypeScript/Node 26 + React/Elanor + Chord/Durable；超大规模文档/测试/基准 | Peri 核心 Rust（TUI、Agent、Swarm、Sandbox）；性能与资源回收有自己的验收边界 | 只迁移模式与边界，不迁移代码/运行时；评估实现成本时避免复制整套插件 OS |

### 5.4 候选分工：GUI / 插件 / Mini 三层分离（候选，未批准）

```mermaid
flowchart LR
  subgraph GUI["呈现层（独立进程/仓库，候选）"]
    G["GUI 客户端 / 桌面壳\n会话视图、工具卡片、UI 扩展 host"]
    UIx["UI 扩展（可选）\nslot/token 视图\n或 MCP Apps 渲染"]
    G --- UIx
  end
  subgraph Protocol["协议面"]
    API["Peri Swarm Mini\nManaged Agents HTTP + SSE（契约 v2）"]
    ACPx["ACP MCP Apps facade\n（既有设计，面向下游 Host）"]
  end
  subgraph Core["执行与能力面（权威）"]
    GW["网关 + 进程内 ACP Host"]
    AG["Peri Agent RCRA\nMetaHarness 冻结策略 / Middleware"]
    CAP["MCP servers / Registry / 环境与 Sandbox / Vault"]
    STORE["Peri 会话库 + Swarm 状态库"]
  end
  G -->|"输入/审批/取消/SSE/历史（只经公开协议）"| API
  API --> GW --> AG --> CAP
  AG --> STORE
  G -.->|"候选：经 ACP 消费 Apps attachment"| ACPx
  ACPx -.->|"既有 ACP facade；Managed API 投影待确认"| GW
```

> 图示只表达候选分工；GUI 禁止直连会话库/状态库、直接驱动 Agent 循环或注入工具（这一点用文字约束，不画成数据边）。

**候选边界说明（研究性，不是已批准设计）：**

1. **GUI 是客户端，不是宿主**：GUI 经 Managed Agents HTTP/SSE 获取会话列表/详情、提交输入、审批、取消、读取 items/turns 与用量；身份沿用部署级 Bearer（后续若要做用户体系另立）。会话身份映射遵循 Swarm 既有投影：`logicalId`、`rootSessionId`、item 序号、`turn_id`，不合成新主键（P1、P7）。
2. **UI 扩展只存在于 GUI**：由 GUI 定义版本化的 slot/token 与插件清单；扩展只能渲染/交互客户端已获得的数据，并通过 GUI host 的受控动作调用公开 API（类似 `useAction` + holds）；禁止直接访问网关内部、数据库或宿主文件系统。插件加载失败/渲染异常要隔离并报告给用户（可参考 Pi Roam 的页面错误归因），不能白屏。
3. **工具专属 UI 走 MCP Apps（优先复用既有设计）**：MCP server 发布 `ui://` 资源并用 `_meta.ui.resourceUri` 绑定工具；Peri 继续保管 MCP 连接、权限/HITL 与 ACP facade 的 attachment/请求账本；GUI 作为下游 Host 实现 iframe/CSP/Permissions Policy/postMessage。此路径天然满足“内部依赖走 MCP，外部出口走 ACP”。**缺口**：若 GUI 只接 Managed Agents HTTP，目前文档未定义 Apps 在 Managed API 的投影；需要决定补投影还是提供 ACP 入口（未决）。
4. **能力插件归属不变**：工具/连接器 = MCP servers（`tools`/`agent.tools` 声明、注册表、动态加载、审批与准入）；技能/子代理/命令 = 既有插件来源 + 技能/Agent 定义；模型/provider = 网关 settings；环境 = `peri-sandbox` 与环境绑定；凭据 = Vault。GUI/UI 插件不是这些能力的注册者，只能展示其公开结果（工具卡片、附件、ask/request 卡片等，需 API 投影支持）。
5. **状态归属**：GUI 的布局、偏好、草稿可留在客户端（与 Pi Roam 的 page slot/page state 类似）；若未来需要跨设备同步的 UI 状态或协作文档，必须单独定义所有者与持久服务（如外部 MCP/HTTP 服务或制品），不能写进 Peri 会话库或 Swarm 状态库；如需改表，按原则交用户批准。
6. **生命周期与热更新分离**：GUI/UI 插件更新只影响客户端呈现；能力变更走 MetaHarness/会话冻结策略，新能力对旧会话不生效（或按既有规则只影响新准入会话）；ui 插件热更新不得改动正在运行会话的工具目录。只读列表/搜索不触发执行；提交/恢复遵循 `502 session_resume_required`、`409 turn_in_progress` 等既有状态机。
7. **安全边界显式化**：Mini 维持单一可信操作者与回环，不因 GUI 上线而改变；浏览器直连需要解决 CORS/鉴权存储/代理（当前无 CORS，见 P7 §11），可先以本机代理/同源静态服务承载；任何“像 Pi Roam 一样邀请他人/角色/链接”的诉求，必须另立身份与授权设计。Agent 生成的 UI（HTML widget）只作为不可信内容在独立 origin iframe 中展示，不能持有会话密钥或绕过审批。

### 5.5 候选契约与边界清单（研究性，未批准）

- **GUI ↔ 网关**（只使用现有公开协议）：`POST /v1/agents/sessions` 创建/复用；`POST .../{id}/events` 输入/取消/审批/AskUser 答复；SSE 订阅 `events`（游标、`gap`、重连）；`GET` items/turns/sessions 读历史与状态；输入幂等键；校验请求 `x-peri-swarm-expect` 与响应 `x-peri-swarm-contract`（接入指南 §1.3）；事件 schema 在 ACP 侧以 `peri.eventSchema: 2` 协商，Managed API 侧的等价版本门禁需按接入指南核对。**不要**让 GUI 读内部 DB 或调用 ACP 内部方法。
- **UI 扩展契约（候选，客户端自持）**：清单（id、版本、宿主版本范围、所需数据/动作）→ 注册到 GUI 的 slot/token；调用只经 host 提供的“读已持有视图模型 / 提交输入 / 审批 / 取消”等动作；错误隔离与降级（loading、empty、error、retry）；所有文本可本地化；版本不匹配 fail closed。
- **MCP Apps 契约（既有）**：`PERI_MCP_APPS` 冻结 UI capability；`list/attach/request/cancel/detach/close/rerun`；attachment 只交付已签发快照，不重复调用工具/审批；请求带 attachment、epoch、单调 seq，按 namespace 与请求指纹登记；App 的 `tools/call` 走同一执行分派与权限/HITL；Host 在呈现前执行 origin/MIME/隔离策略；页面不持有 peer/服务器凭据。
- **版本与兼容**：GUI 同时校验网关契约与事件 schema；UI 扩展契约独立版本（不能与 ACP/Apps 官方版本互相推导）；破坏性变更不得静默降级。可借鉴 Peri 既有 `x-peri-swarm-expect` 门禁与 Pi Roam 的 `/v1` 入口/契约副本思路，但 Peri 已有权威版本机制，不另立第二套版本权威。
- **可观测性与测试**：GUI 需要契约测试覆盖加载、空态、错误、重试、断线/`gap`、重复输入、只读与恢复门（`502`/`409`）、审批超时/过期；UI 扩展需要真实浏览器组件测试（类似 Pi Roam `componentPage` 与 `openPage` 的分层），并检查未使用的数据读取与渲染成本；插件/UI 错误要能归因并上报（参考 Pi Roam `web/page-errors` 与 `reportWarning` 思路），但日志不得含凭据。

### 5.6 风险与未决问题

| 编号 | 风险/未决项 | 说明（研究性） | 需要的判断/验证 |
| --- | --- | --- | --- |
| R1 | 浏览器 GUI 的接入方式 | 网关无 CORS、无 TLS、无用户体系，浏览器跨域直连不可用（P7 §11）；若 GUI 走本机代理/静态服务，需要明确鉴权、CSRF/Origin 校验、token 存放位置与回环限制 | 定协议前先定部署形态（同源托管/本地 BFF/桌面壳）；安全评审 |
| R2 | 多人与协作不在 Mini 能力内 | Mini 单一可信操作者、部署密钥即全部权限；Pi Roam 的邀请/角色/Radius 不能直接复用 | 若未来要多人，单独立项做身份/授权/传输与威胁模型，不要混进 GUI v1 |
| R3 | 信任边界是否被 UI 插件突破 | Pi Roam 的 server facet 是受信代码、页 facet 是用户代码；Peri 的 GUI 若允许第三方 UI 插件，必须假设其不可信；Agent 生成的 UI 亦不可信 | 明确 UI 扩展权限模型；禁止 UI 插件拿到网关密钥或直接读宿主文件；优先浏览器沙箱；桌面壳的本地扩展要有单独评审 |
| R4 | 能力冻结 vs 插件热更新 | Peri MetaHarness 冻结会话能力，运行中会话的工具/提示不随配置变化；Pi Roam 则热重载插件并立即影响后续请求 | 明确“UI 插件改动 ≠ 会话能力变更”；能力变更走新会话/既有策略刷新路径，不能绕过冻结 |
| R5 | Apps 投影缺口 | Peri 的 MCP Apps facade 在 ACP 层；Swarm Managed Agents 接入文档未提及 apps 方法/事件（文档扫描未见），若 GUI 走 Managed API，工具专属 UI 缺少公开投影 | 设计评估：补 Managed API 投影、让 GUI 走 ACP、或先不做工具内嵌 UI |
| R6 | 状态与持久化边界 | GUI 插件若需要共享/协作数据，容易新增第三套存储；原则要求业务规则单一权威、数据库表结构经用户批准 | 先限定 GUI 状态为本地；确有共享需求时单独设计服务与协议，不复用 Swarm 状态库语义 |
| R7 | 依赖与分发方向 | Pi Roam 基于本地 npm/目录/Node 热重载；Peri 原则减少文件系统依赖、推崇网络依赖且 MCP 是内部依赖协议 | 能力插件优先 MCP；GUI 扩展由 GUI 侧分发；若引入安装包，需符合网络/制品与安全边界 |
| R8 | 复杂度与范围失控 | Pi Roam 的 Chord/Durable/things/World/插件生命周期是一整套“插件 OS”，远大于 Peri 当前需求；完整搬运会引入第二控制链与第二运行时 | 限定最小切片：GUI 客户端 + UI 扩展 host（可选）+ MCP Apps 复用；每项以可观察行为与验收证据推进 |
| R9 | 研究证据版本漂移 | 文档来自 `main`，访问日距 `v1.12.0` 已有 52 个提交；Alpha 明确在快速变化，部分能力标 planned/提案 | 若进入设计，重新固定 commit/版本并复核关键路径；把 Pi Roam 当参考而非规范 |
| R10 | 未决产品问题 | “自定义 UI/GUI”到底指 TUI 主题/小组件、独立 Web/桌面 GUI，还是可安装应用？是否需要多人协作、Agent 自改界面、离线/移动？ | 需用户先拍板目标形态与不可接受项；不同答案对应完全不同的架构与安全边界 |

## 6. 证据清单与未验证项

### 6.1 外部证据（Pi Roam / Earendil）

| 编号 | 来源 | 用途/核实点 |
| --- | --- | --- |
| S1 | [Pi Goes Roaming（Earendil 公告，2026-12-21）](https://earendil.com/posts/pi-roam) | 定位、Pi 家族、建在 Durable + Chord、插件含 coding app、Web 优先/桌面薄壳、Alpha 无沙箱与平台限制、Radius 可选 |
| S2 | [Pi Roam 产品页](https://pi.dev/roam) | 定位与入口、桌面/浏览器/服务器形态、角色 Viewer–Admin、Radius 可选、alpha 声明 |
| S3 | [earendil-works/pi 仓库主页](https://github.com/earendil-works/pi) | 仓库描述、MIT 许可、monorepo 包表（Chord/Durable/pi-ai/agent-core/coding-agent/tui/telemetry）、无内置权限系统的说明 |
| S4 | [GitHub Releases](https://github.com/earendil-works/pi/releases) / [v1.12.0 tag](https://github.com/earendil-works/pi/releases/tag/v1.12.0) | 访问日最新 release 为 v1.12.0；tag 页显示距 main 52 个提交；v1.11.0 发布说明（含 Roam 同日发布背景） |
| S5 | [`apps/roam/README.md`](https://github.com/earendil-works/pi/blob/main/apps/roam/README.md) | `pi-roam` 命令、进程模型（server/worker/runner）、Worker 生命周期、配置目录与设备策略、插件清单（内置插件清单与职责）、Node 版本要求 |
| S6 | [`apps/roam/docs/README.md`](https://github.com/earendil-works/pi/blob/main/apps/roam/docs/README.md) | 架构总览（Chord + Durable、三宿主 facet、things layer）、文档索引、p4 开发名、Agent 可读文档列表 |
| S7 | [`apps/roam/docs/pi-roam.md`](https://github.com/earendil-works/pi/blob/main/apps/roam/docs/pi-roam.md) | 产品与概念导读：Pi、放置处/things、角色/ticks、会话与 Agent、App、插件、Work、code mode、文档工具 |
| S8 | [`apps/roam/docs/plugins.md`](https://github.com/earendil-works/pi/blob/main/apps/roam/docs/plugins.md) | 插件清单/布局/导入规则、facet 信任模型、契约与副本、kinds/ticks、`thingServer`、store/列表/数据规则、路由、引用消失、热重载、消息、配置与设备策略、清理钩子 |
| S9 | [`apps/roam/docs/base.md`](https://github.com/earendil-works/pi/blob/main/apps/roam/docs/base.md) | 进程拓扑、supervisor、套接字与目录、worker/runner 生命周期与故障语义、apply/restart/start-check、插件来源与 selection、API 入口表、测试工具 |
| S10 | [`apps/roam/docs/harness.md`](https://github.com/earendil-works/pi/blob/main/apps/roam/docs/harness.md) | Durable 集成、acting/shaping part、工具命名与 schema、Code Mode（QuickJS 64 MiB、重放）、switched tools、hooks/审批、请求、SessionControl、子 Agent 工具、docs 工具、模型请求与 secrets |
| S11 | [`apps/roam/docs/sessions.md`](https://github.com/earendil-works/pi/blob/main/apps/roam/docs/sessions.md) | Session/agent thing ticks、desired vs observed、worker 报告围栏、transcript 合并与流式尾部、`AgentConversation`、ReadAt、Presence、Chat mode、mentions、子 Agent、搜索索引、压缩/停止 |
| S12 | [`apps/roam/docs/page.md`](https://github.com/earendil-works/pi/blob/main/apps/roam/docs/page.md) | React on Elanor、PageRoot、holds 四态与 useAction、read 跟踪、token/registry/namedContext、性能约束与测量、CSP、iframe、html-widgets、路由/链接/sheet、页面错误上报 |
| S13 | [`apps/roam/docs/things.md`](https://github.com/earendil-works/pi/blob/main/apps/roam/docs/things.md) | Answer、ThingsStore 单写者、提交时权限、无存在性 oracle、World 缓存/列表/视图、make/keyed/kept、archive/removal/move、持久 job、device policy、records/cleanup、引用会消失 |
| S14 | [`apps/roam/docs/ui-extension-points.md`](https://github.com/earendil-works/pi/blob/main/apps/roam/docs/ui-extension-points.md) | 页面扩展点完整索引：可替换 token、可贡献 registry、可读 hooks（按区域罗列） |
| S15 | [`apps/roam/docs/radius-sharing.md`](https://github.com/earendil-works/pi/blob/main/apps/roam/docs/radius-sharing.md) | Radius 分享：三种进入方式、Rule 1（Pi 决定/Radius 镜像）、Rule 2（中继登录归属通道）、invite/access report、无 radius 插件行为、已建步骤与提案名称 |
| S16 | 检索命中的版本/发布元数据：[GotHub 镜像发布页](https://gothub.dunkelheit.org/earendil-works/pi-mono/releases)（显示 v1.12.0 发布于 25 Dec 2026 18:51 UTC）、[Betterclaw 对比页](https://www.betterclaw.io/blog/pi-vs-opencode)（v1.12.0, 25 December 2026）、[`packages/ai/CHANGELOG.md` at v1.12.0](https://raw.githubusercontent.com/earendil-works/pi/v1.12.0/packages/ai/CHANGELOG.md)（`## [1.12.0] - 2026-12-25`）、[`apps/roam/README.md` at v1.11.0](https://github.com/earendil-works/pi/blob/v1.11.0/apps/roam/README.md) | 版本日期、v1.11.0 含 Roam 的旁证；部分为搜索摘要/镜像，未作为唯一工程依据 |

> 说明：S5–S15 均通过 GitHub `blob/main` 页面读取；WebFetch 抽取可能截断代码块/符号名，本文只引用页面中可见的规则与名称，不推断未展示的实现细节。`docs/writing-plugins.md` 仅在搜索摘要与文档索引中出现，未全文抓取，故正文只在“插件仓库脚手架/检查/测试/配置/分享”这一层引用其索引描述；需要逐条核对时请以原文件为准。

### 6.2 Peri 仓库证据

- 原则与目标：根 `CLAUDE.md`（v5 目标、分层架构、工程原则、ACP/MCP 边界、减少文件系统依赖/推崇网络依赖、数据库表结构须批准）。
- 设计：[01 总体架构](../design/01-architecture.md)、[03 MetaHarness](../design/03-meta-harness.md)、[20 工具系统](../design/20-tool-system.md)、[21 插件选择](../design/21-plugin-selection.md)、[22 MCP 准入](../design/22-mcp-admission.md)、[25 MCP Apps 的 ACP 会话与请求复用](../design/25-mcp-app-relay.md)、[40 ACP 协议](../design/40-acp-protocol.md)、[50 TUI 数据流](../design/50-tui-data-flow.md)、[51 TUI 聊天工作台](../design/51-tui-chat-workbench.md)、[60 Swarm 宿主](../design/60-swarm-host.md)、[61 Swarm 托管会话与事件](../design/61-swarm-managed-api.md)、[63 环境、MCP 与 Vault](../design/63-swarm-environments.md)、[65 会话调度与共享运行时](../design/65-swarm-session-scheduling.md)。
- 参考与标准：[swarm-mini.md](swarm-mini.md)、[swarm-agent-integration.md](swarm-agent-integration.md)（§1.2 鉴权、§1.3 门禁头、§8 MCP 工具声明、§11 限制与未验证项）、[mcp-ecosystem.md](mcp-ecosystem.md) §6（MCP Apps / SEP-1865）、[standards/index.md](../standards/index.md)、[architecture-contracts.md](../standards/architecture-contracts.md)。

### 6.3 未验证缺口与局限

1. **版本/提交未固定**：架构细节读取自 `main` 分支 GitHub 页面（访问 2027-01-02），未记录具体 commit SHA；访问日 `v1.12.0` 之后 `main` 已有 52 个提交（S4），因此文档内容可能晚于 `v1.12.0` 或包含尚未发布的改动。`v1.12.0` 的精确日期来自搜索命中的发布元数据/changelog 摘要，GitHub 发布页抽取未含日期字段。
2. **未运行验证**：未安装、启动或操作 Pi Roam，也未执行其测试/基准；所有行为结论来自官方公告、产品页与仓库文档，不包含运行时复现。插件热重载、权限、worker 生命周期、iframe/CSP 与 Radius 行为均未实测。
3. **Alpha 变动与非最终命名**：Pi Roam 是 public alpha，仓库文档自身标注了多个 planned/待做项（如 sleeping worker 唤醒器 ERNDL-1414、Session Search 的 `/v1/search` 契约提案、Windows 加固 ERNDL-1059、`pluginFile` 等待批准；`target-api.md` 中 “(ERNDL-…, planned)” 标记未建项）；Radius 文档注明部分新契约/registry 名称为提案、仅步骤 1–4 为已建。本文没有逐条核对 `target-api.md`（209k token）与 `things-decisions.md`，只使用区域文档明确给出的规则。
4. **公告与仓库不一致处**：官方公告称沙箱、备份、计划任务等尚待发布，仓库文档已描述 `backup` 插件（可能为 alpha 发布后新增或仅部分可用）；本文不据此断言产品当前可用性，相关结论以仓库文档为线索、以未验证标记。
5. **第三方信息**：星标数、融资、外部评测、社区插件数量等仅出现在搜索摘要，未抓取原始页面逐一核实，也未用于本文工程结论。
6. **Peri 侧未全量审计**：Peri 结论来自已读设计/参考文档与 grep，未检查全部源码或运行行为；特别是（a）Managed Agents API 是否已有 MCP Apps/工具卡片的投影（接入指南与设计文档中未见，仅文档级观察）；（b）是否存在未文档化的 GUI/插件规划；（c）具体前端/桌面技术选型与部署约束未定。
7. **术语边界**：Pi Roam 文档使用 “sandbox” 指浏览器 iframe/CSP（`html-widgets`、Markdown 编辑器 shadow root）与公告中的宿主执行沙箱（未提供），二者不是同一层；Peri 文档中的 Sandbox 是独立 `peri-sandbox` 服务；本文在相应位置分开表述，避免混用。
8. **未来研究建议**：若进入方案设计，建议固定 `earendil-works/pi` 的 commit/tag 重新核对 `apps/roam/docs/base.md`、`plugins.md`、`page.md`、`sessions.md` 与 `target-api.md` 相关章节；同时验证 Peri 侧 Managed API 对 Apps/工具卡片/交互请求的投影现状，并先确定 §5.6 R10 的产品目标。
