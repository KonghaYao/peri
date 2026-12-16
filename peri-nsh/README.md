# Peri 工作台

Linux 推荐先[安装 Mini 和 Sandbox 原生包](../deploy/peri-mini-native/README.md)，再使用[外接 Mini 模式](bridge/README.md#接入独立运行的-mini)连接已部署的服务。

Peri 的 NSH 客户端共用一套桌面与 Web 界面。启动器管理本机 Swarm Mini，Node 服务通过 [OpenAI Managed Agents API](../docs/design/61-swarm-managed-api.md) 创建、恢复和控制会话。模型请求和工具执行归 Mini 管理，客户端无需安装独立的 Peri CLI。

## 第一次使用

1. 安装 [Native Shell 0.9.0](https://github.com/longbridge/nsh/releases/tag/v0.9.0) 和 Node.js 22 或更新版本。
2. 需要托管 Mini 时，在可信的单用户设备上按 [Mini 本机运行指南](../docs/reference/swarm-mini.md) 准备模型配置、`peri-swarm` 和平台依赖。在仓库根目录执行 `mise -E mini install --locked` 安装 PGBoxDB 和 Sandbox，再执行 `mise -E mini run mini preflight`。无需提前启动 Mini。Windows 请按[外接说明](bridge/README.md#接入独立运行的-mini)连接独立运行的 Mini，跳过托管预检。
3. 进入 `peri-nsh/`，选择一种启动方式。将示例路径换成已有的本机目录。托管模式下给启动命令加上 `mise -E mini exec --`，例如 `mise -E mini exec -- npm run desktop -- --cwd /path/to/project`，让工作台继承已安装的工具路径。

### 桌面

```sh
npm run desktop -- --cwd /path/to/project
```

从交互终端启动，保持终端打开。在窗口中输入本次配对码和服务端口。配对码只在本次启动有效。关闭启动器打开的窗口后，启动器等待自己创建的 Mini 退出。源码运行使用 NSH 本机开发宿主。macOS 14 以上的 Apple Silicon 机器可以用 `bash scripts/package-macos.sh` 构建签名应用，从生成的 `Peri.command` 启动。完整桌面发行目录使用随包提供的程序，临时签名包在目标 Mac 上按需执行 `bash scripts/sign-macos.sh`。Windows 需要[接入独立运行的 Mini](bridge/README.md#接入独立运行的-mini)。

### Web

```sh
npm run build
npm start -- --cwd /path/to/project
```

在交互终端启动，打开终端显示的回环地址，输入本次配对码。同一标签页刷新可自动恢复连接，若浏览器禁用临时存储、独立打开新标签页或服务重启，需重新配对。关闭标签页不会停止服务。在终端按 Ctrl+C 退出。启动器仅在 Mini 就绪、网关身份和受保护的会话接口通过校验后提供工作台。已有实例继续由原启动者管理。访问密钥只由服务端读取，网页不能指定可执行路径。详见[启动参数、复用策略和本机接口](bridge/README.md)。

**文件与信任范围**　`--cwd` 的规范路径标识工作区，未自动挂载项目目录。每个 `environment.type = "none"` 会话使用 Mini 管理的目录。目录分开不提供操作系统隔离，工具有可能以本机用户权限执行命令。只在可信设备使用，不向公网转发端口。项目说明随该项目每轮消息发送，文件、笔记和链接需手动选中。内容会交给配置的模型提供方。

## 聊天与 TUI 的对应关系

工作台的 `/` 菜单是客户端操作，不是 TUI 命令列表。选定会话前可用 `/model`；进入会话后可用 `/tools` 和 `/export`。要查看本地工作区的 Coordinator 看板，请在对应的 Peri TUI 会话打开 `/kanban`。工作台没有 `/config` 或 `/kanban` 面板，聊天中的待办也不是工作区看板。

| 操作 | 工作台 |
| --- | --- |
| 起草与输入历史 | Enter 发送，Shift+Enter 换行。空输入框按上下方向键取回本会话最近一页和后续发送的输入。组合输入期间不触发提交。起草建议只填入输入框。 |
| 命令与资料 | 输入 `/` 选择帮助、搜索、导出、模型或工具等当前可用命令。输入 `@` 检索当前项目内保存的来源。支持添加 UTF-8 文件、链接和笔记。单次消息含说明及资料，按 Mini 保存的 JSON 编码计算，最多 1 MiB。 |
| 流式对话 | 阅读 Markdown、表格与代码，复制回复或代码，查看实际返回的思考摘要、上下文用量和待办。向上滚动时停止跟随，点击向下箭头回到最新消息。 |
| 工具与风险 | 工具卡按调用标识更新。展开核对参数、输出、错误和可用的编辑替换预览。回答单选、多选和文本问题。授权只对当前请求有效，关窗拒绝授权，问答可跳过或取消。 |
| 待发送与停止 | 生成中可显式加入一条待发消息、取回或取消。仅在原会话仍处于前台且本轮正常结束时自动继续。中断、切换会话或重开后需取回再发送。停止按钮请求取消，界面等待网关确认终态。 |
| 搜索与恢复 | Ctrl/⌘+K 检索项目、来源、标题和本次已打开的聊天正文，也可选择搜索其他聊天正文。Ctrl/⌘+F 由本机服务查找整个会话的消息和工具内容。上、下键按钮循环定位，向两侧滚动按需补页。Ctrl/⌘+Shift+O 新建会话。重新打开会话时读取历史并续接仍活动的回合。 |
| 模型与导出 | 创建会话前可指定服务端支持的模型 ID，留空使用默认模型。已有会话保留原模型。分享前可按页预览 Markdown。复制和导出会包含整份内容，注意其中可能包含资料正文。 |

会话和工具历史来自 Mini。项目归属、顺序、来源、偏好、草稿和待发消息存放在本机，Web 按站点分别存储，用 Web Locks 协调同源窗口。桌面首次保存时从原有存储继承内容，后续在应用私有的 `workspaces/` 目录按版本写入。另一窗口已更新工作区时，当前窗口保留未保存的草稿，请先备份再重开。dot 助手有独立会话。移动会话只改变本机归属，不迁移 Mini 文件。归档、移出项目或移除本地记录不会删除服务端会话。对话恢复只接入当前工作区的 NSH 会话。

### 整理侧栏

- 拖动项目或会话调整顺序，把会话放到项目名上即可移入该项目。边缘可自动滚动，Esc 取消。也可用行尾菜单或 Alt+方向键调整。
- 拖动分隔条调宽，聚焦后可按左右键微调，双击或 Home 恢复默认。窄屏改用抽屉和整理菜单，手指滑动保留给滚动。
- NSH 0.9.0 的 `View.pan` 负责拖动手势，落点与插入提示共用同一套行坐标计算。视觉与交互遵循[前端规范](../docs/standards/nsh.md)。

### 能力边界

当前以会话主流程为范围。模型接收文本，图片输入会明确报错。工具列表展示已调用的工具与服务声明的 MCP，不承担插件安装、凭据管理或配置中心职责。没有将终端专用按键、子 Agent 管理、工作流控制、GenUI、Mermaid 图形渲染和主题切换移植成完整面板。思考力度、会话内切换模型等缺少当前 Mini 契约支持的设置不提供虚假入口。每个本机服务同时读取一个前台回合，生成中可浏览已存在的会话。

## 代码组织

NSH 从根目录的 [App.tsx](App.tsx) 挂载窗口。[Workbench](src/ui/shell/Workbench.tsx) 组合各区域、绑定快捷键，并在启动时恢复连接偏好。

| 修改内容 | 代码位置 |
| --- | --- |
| 会话、消息、工作区的数据类型及默认值 | [src/domain.ts](src/domain.ts) |
| 会话导航、历史、回合、搜索与导出内容 | [src/chat/](src/chat/) |
| 项目管理、会话归属操作、来源导入 | [src/workspace/](src/workspace/) |
| 工作区切换与保存时序、会话列表、草稿、实时回复、窗口与连接状态 | [src/state/](src/state/) |
| 快照校验、存储读写、导出文件 | [src/storage/](src/storage/) |
| 本地服务请求、剪贴板与外部链接 | [src/client/](src/client/) |
| 视图与交互 | [src/ui/](src/ui/) 按 shell、chat、sidebar、workspace、connection 分组。通用控件在 [shared/](src/ui/shared/) |
| Mini 生命周期、HTTP 路由与 Managed Agents 协议 | [bridge/](bridge/README.md) |
| 界面与服务共用的输入大小校验 | [shared/input-size.mjs](shared/input-size.mjs) |

界面调用业务模块并读取状态。业务模块不导入视图。例如打开会话时，[navigation.ts](src/chat/navigation.ts) 选择会话，[turn.ts](src/chat/turn.ts) 将恢复回合的回调传给 [history.ts](src/chat/history.ts)。历史模块负责合并请求、校验归属并更新尾页。[historyWindow.ts](src/ui/chat/historyWindow.ts) 只管理当前阅读窗口。

客户端通过回环 HTTP 调用 Node 服务。`src/` 与 `bridge/` 互不导入。跨运行时共用的纯函数放在根目录 `shared/`，避免引入 NSH 或 Node 专用依赖。

## 开发与验收

```sh
npm run check
npm test
npm run test:gateway
npm run build
python3 -m pip install playwright
python3 -m playwright install chromium
npm run dogfood
```

`npm test` 依次运行 [NSH 界面测试](tests/ui/) 和 [Node 测试](tests/node/)，可用 `npm run test:ui` 或 `npm run test:node` 单独运行。浏览器场景和模拟网关放在 [tests/e2e/](tests/e2e/)。`npm run test:gateway` 用 Python 标准库单独测试网关重试。

Dogfood 用隔离的 HOME、临时模型配置和数据目录，需将本机发行版的 `pgboxdb`、`peri-swarm`、`peri-sandbox` 放到 PATH，保留 Mini 默认端口空闲。离线启动不读取个人模型密钥。测试走实际 Web 构建、Node 服务、Mini、PGBoxDB 和工具链，上游模型由确定性的回环服务扮演。默认将截图写入 `.nsh/dogfood/`。也可指定 `npm run dogfood -- --chromium /path/to/chromium --screens /path/to/output`。详见[验证步骤及环境差异](../docs/verification/nsh-mini.md)。

### 长会话性能测试

装好上述 Playwright、Chromium 后，在本目录执行以下命令。可追加 `--chromium /path/to/chromium` 选择现有的 Chromium。

```sh
npm run build
npm run perf:history -- --messages 12000 --runs 3
npm run perf:heap -- --jumps 256
```

每轮使用独立的浏览器、临时工作区和真实 Node 服务。测试网关模拟 Managed Agents 的分页和事件流，默认单会话包含 6,000 对问答，另有 600 对工具调用与结果。脚本核对网关投递顺序、页面内实际可见的记录、搜索和一次后续发送。默认在 `.nsh/long-history/` 输出截图和 `metrics.json`，每次重跑请指定不同的 `--out` 目录以保留旧结果。

打开会话只取最新一页。每页按约 64 个上游条目分组，工具输入输出也占条目，单个超长回合保持完整。前端保留最多三页阅读窗口，另留尾页接收新回合。切换会话会取消旧请求。搜索只返回命中数、当前命中所在的一页和页内位置。首次查找需要本机 Node 服务扫描会话，缓存超出预算或失效后会重新扫描。完整导出仅在主动分享时读取，预览按页展示。

固定数据和 1440×960 视口下，脚本检查首屏上游读取量、往返翻页边界、查找目标、可见记录连续性、挂载行数和后续发送。帧间隔与耗时供同机对照。内存测试先预热，再交替换词、循环跳转、关窗重开，比较强制回收后的 JS 堆、后备存储、DOM 和监听器数量。默认输出 `.nsh/heap-history/heap.json`。真实 Mini 与模拟网关的测量条件见[验证记录](../docs/verification/nsh-mini.md)。
