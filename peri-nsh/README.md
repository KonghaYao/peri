# Peri 工作台

Peri 的 NSH 客户端共用一套桌面与 Web 界面。启动器管理本机 Swarm Mini，Node 服务通过 [OpenAI Managed Agents API](../docs/design/61-swarm-managed-api.md) 创建、恢复和控制会话。模型请求和工具执行归 Mini 管理，客户端无需安装独立的 Peri CLI。

## 第一次使用

1. 安装 [Native Shell 0.9.0](https://github.com/longbridge/nsh/releases/tag/v0.9.0) 和 Node.js 22 或更新版本。
2. 在可信的单用户设备上按 [Mini 本机运行指南](../docs/reference/swarm-mini.md) 准备 Python 3、模型配置、`peri-swarm`、`peri-sandbox` 及平台依赖。在仓库根目录运行 `python3 scripts/mini.py preflight` 检查环境。首次在线启动可下载并校验 PGX（现名 PGBoxDB）。无需提前启动 Mini。
3. 进入 `peri-nsh/`，选择一种启动方式。将示例路径换成已有的本机目录。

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

打开终端显示的回环地址。网页同源连接，关闭标签页不会停止服务。在终端按 Ctrl+C 退出。启动器仅在 Mini 就绪、网关身份和受保护的会话接口通过校验后提供工作台。已有实例继续由原启动者管理。访问密钥只由服务端读取，网页不能指定可执行路径。详见[启动参数、复用策略和本机接口](bridge/README.md)。

**文件与信任范围**　`--cwd` 的规范路径标识工作区，未自动挂载项目目录。每个 `environment.type = "none"` 会话使用 Mini 管理的目录。目录分开不提供操作系统隔离，工具有可能以本机用户权限执行命令。只在可信设备使用，不向公网转发端口。项目说明随该项目每轮消息发送，文件、笔记和链接需手动选中。内容会交给配置的模型提供方。

## 聊天与 TUI 的对应关系

| 操作 | 工作台 |
| --- | --- |
| 起草与输入历史 | Enter 发送，Shift+Enter 换行。空输入框按上下方向键取回本会话最近一页和后续发送的输入。组合输入期间不触发提交。起草建议只填入输入框。 |
| 命令与资料 | 输入 `/` 选择帮助、搜索、导出、模型或工具等当前可用命令。输入 `@` 检索当前项目内保存的来源。支持添加 UTF-8 文件、链接和笔记，单次消息含说明及资料最多 1 MiB。 |
| 流式对话 | 阅读 Markdown、表格与代码，复制回复或代码，查看实际返回的思考摘要、上下文用量和待办。向上滚动时停止跟随，点击向下箭头回到最新消息。 |
| 工具与风险 | 工具卡按调用标识更新。展开核对参数、输出、错误和可用的编辑替换预览。回答单选、多选和文本问题。授权只对当前请求有效，关窗拒绝授权，问答可跳过或取消。 |
| 待发送与停止 | 生成中可显式加入一条待发消息、取回或取消。仅在原会话仍处于前台且本轮正常结束时自动继续。中断、切换会话或重开后需取回再发送。停止按钮请求取消，界面等待网关确认终态。 |
| 搜索与恢复 | Ctrl/⌘+K 检索项目、来源、标题和本次已打开的聊天正文，也可选择搜索其他聊天正文。Ctrl/⌘+F 由本机服务查找整个会话的消息和工具内容。上、下键按钮循环定位，向两侧滚动按需补页。Ctrl/⌘+Shift+O 新建会话。重新打开会话时读取历史并续接仍活动的回合。 |
| 模型与导出 | 创建会话前可指定服务端支持的模型 ID，留空使用默认模型。已有会话保留原模型。分享前可按页预览 Markdown。复制和导出会包含整份内容，注意其中可能包含资料正文。 |

会话和工具历史来自 Mini。项目归属、顺序、来源、偏好、草稿和待发消息存放在本机，Web 按站点分别存储。dot 助手有独立会话。移动会话只改变本机归属，不迁移 Mini 文件。归档、移出项目或移除本地记录不会删除服务端会话。对话恢复只接入当前工作区的 NSH 会话。

### 整理侧栏

- 拖动项目或会话调整顺序，把会话放到项目名上即可移入该项目。边缘可自动滚动，Esc 取消。也可用行尾菜单或 Alt+方向键调整。
- 拖动分隔条调宽，聚焦后可按左右键微调，双击或 Home 恢复默认。窄屏改用抽屉和整理菜单，手指滑动保留给滚动。
- NSH 0.9.0 的 `View.pan` 负责拖动手势，落点与插入提示共用同一套行坐标计算。视觉与交互遵循[前端规范](../docs/standards/nsh.md)。

### 能力边界

当前以会话主流程为范围。模型接收文本，图片输入会明确报错。工具列表展示已调用的工具与服务声明的 MCP，不承担插件安装、凭据管理或配置中心职责。没有将终端专用按键、子 Agent 管理、工作流控制、GenUI、Mermaid 图形渲染和主题切换移植成完整面板。思考力度、会话内切换模型等缺少当前 Mini 契约支持的设置不提供虚假入口。每个本机服务同时读取一个前台回合，生成中可浏览已存在的会话。

## 开发与验收

```sh
npm run check
npm test
npm run build
python3 -m pip install playwright
python3 -m playwright install chromium
npm run dogfood
```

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
