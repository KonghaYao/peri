# Peri · NSH 0.1.0

一个本地优先的 Peri 客户端。Web 与桌面应用共用 Native Shell 0.9.0 的 TSX 界面。支持中文项目工作台、聊天与搜索、项目来源、附件、MCP 服务器列表、模型和思考力度选择、工具卡片与 Bypass 审批、流式生成和停止。

## 打开工作台

预构建包需要 **Node.js 22+**。在解压后的客户端目录启动服务，工作目录请换成你自己的可信项目。直接从 Git 源码使用时请先按下文构建网页。

```sh
node bridge/server.mjs --cwd /path/to/project
```

1. 打开终端打印的本机网址。默认是 [127.0.0.1:49168](http://127.0.0.1:49168/)。网页与同源 Peri 服务自动连接，成功后直接进入真实工作区；失败时显示欢迎卡片、错误和重试按钮。
2. 桌面应用或远程配对需手动连接：安装并配置好 [Peri](https://github.com/KonghaYao/peri)，确保终端可以执行 `peri`，在欢迎卡片点击 **连接 Peri**，输入终端打印的配对码。连接使用当前服务的目录。服务重启后重新连接。
3. 未连接时的欢迎卡片包含静态工作模式预览，不写入本地存储，也不会冒充连接成功。打开 **更多 → Peri 会话** 查看已归属项目的 Peri 会话；无有效归属或所属项目已删除的会话不会列出。打开会话时按需读取历史，不写入本地。对已断开的会话，发送时直接恢复同一会话，不创建分支；恢复失败会显示错误，历史仍由 Peri 提供。关闭服务按 Ctrl+C。请勿转发本机端口。

已构建的 Linux x86_64 可执行文件可直接运行。要让网页的“打开桌面应用”生效，启动服务时加上 `--desktop /absolute/path/to/Peri`。网页和桌面各自保存本地数据。详见[参数与本机接口](bridge/README.md)。

## 预构建桌面包

完整桌面包包含网页、服务、源码和三个平台的运行文件。网页精简包只带 Web 预构建与客户端源码。**解压后再启动**，请保留目录结构。

| 主机 | 操作 | 已验证范围 |
| --- | --- | --- |
| Linux x86_64 | 在有 GTK 4 的桌面环境运行下方命令 | 已在 Linux GTK 启动，验证本地配对、对话、审批、导出和窗口显示 |
| Windows x64 | 用 PowerShell 运行下方命令，建议将 Peri 的可执行路径以 `--peri` 传入 | 交叉构建便携程序，未在 Windows 运行。使用 NSH 默认图标。 |
| Apple Silicon，macOS 14+ | 首次使用前在终端运行 `bash scripts/sign-macos.sh`，然后运行下方命令 | 提供待本机签名的应用文件。未在 Mac 运行或公证。 |

```sh
node scripts/desktop.mjs --cwd /path/to/project
```

该命令从完整桌面包启动本机服务和桌面窗口。请保留终端以便查看配对码。也可用浏览器打开同一个终端打印的地址。Mac 脚本检查包内文件摘要后使用 Apple 自带的 codesign 进行本地临时签名和验签。摘要只用于核对完整性，不能证明发布者身份。如需使用自有签名证书，请从源码构建。

## 工作台

- **工作模式** 直接进入当前项目。可以新建、改名、归档、迁移聊天，编辑项目说明和移除项目。移除项目后，项目内聊天不再显示（Peri 中的会话仍保留），来源保留为未分组。
- **工具调用** 实时与历史会话都显示工具卡片：状态、名称、参数摘要、可折叠输出、错误、耗时、Edit/Write 变更摘要与 TodoWrite 待办。子 agent 与后台任务工具流暂不展示。
- **审批** 默认 Bypass，自动批准工具调用；连接或重连时 Peri 必须确认 Bypass，否则客户端拒绝发送。
- **来源** 支持笔记、网页地址、本地 UTF-8 文件和 PNG、JPEG、GIF、WebP。链接仅传地址。上传与粘贴单文件上限 1 MiB，每批 8 件且合计不超过 2 MiB。本地资料序列化后合计不超过 3 MiB。仅选中的来源、项目说明和本轮消息会发给 Peri。模型和思考力度的修改会写入本地 Peri 配置。
- **MCP 服务器** 侧栏打开只读列表，数据来自 Peri 当前活动会话的 `mcp/list`：每个服务器展示名称、传输、连接与授权状态、版本、协议、连接时间、URL、错误摘要；工具、资源、订阅、控制和 Registry 按结构化行展示，未知扩展字段收进「更多信息」，不按来源分组，也不提供重启或关闭操作。没有活动会话时显示明确状态并允许重试，不会自动新建会话。URL 可能包含凭据，只显示在界面，不写入日志或错误信息。
- **分享** 会展示导出预览。可以复制、保存 Markdown，或在支持的浏览器打开系统分享。不会生成公开链接。**dot** 是独立会话：侧栏打开后从 Peri 读取历史，可发送消息并显示工具卡片；同一工作目录复用同一会话，标识保存在本机服务的配置文件中，会话内的模板可快速起草任务。头像编辑的是本机资料。浏览器听写依赖系统支持。Linux 上可用系统输入法。
- **存储** 使用 NSH Storage，工作区按服务实际路径分开。本地只保存项目、来源、草稿、显示名和会话归属；聊天消息、工具记录和会话标题不写入本地，刷新或重开后从 Peri 重新拉取。dot 的会话标识由本机服务保存在 `$XDG_CONFIG_HOME/peri-nsh/workspaces.json`（未设置时 `~/.config/peri-nsh/workspaces.json`），不进入本机快照。旧版 v1 快照会显式迁移，丢弃消息与工具并保留非历史字段。可从个人设置进入本地数据，导出非历史设置与草稿的 JSON 备份。备份用于留存，暂不支持一键导入。桌面导出目录是应用数据目录下的 `exports`。可单独移除本地归属，该会话随即从列表隐藏，不影响 Peri 会话。配对码仅驻留内存。建议同一工作区只在一个窗口编辑。
- **快捷键** Ctrl / ⌘ + K 搜索，Enter 发送，Shift + Enter 换行，Esc 关闭面板。生成时可切换项目。单个服务一次只运行一轮前台对话。

## 从源码运行

准备好 [NSH 0.9.0](https://nsh.dev/) 和 Node.js 22+，在本目录运行。网页与本机服务无需 npm 依赖。桌面构建请在目标平台执行。

```sh
nsh check
nsh test
node --test --test-concurrency=1 tests/*.test.mjs
nsh package --target web
node bridge/server.mjs --cwd /path/to/project
```

| 平台 | 构建方式 |
| --- | --- |
| Linux x86_64 | `nsh package --target linux -o ./out-linux`。需要 GTK 桌面环境。 |
| Apple Silicon | `bash scripts/package-macos.sh`。在 macOS 14+ 打包并校验临时签名，也可以传入签名身份。 |
| Windows | 在目标系统运行 `nsh package --target windows`，请按 NSH 官方要求准备本机工具链。 |

网页和桌面应用请输出到不同目录，避免覆盖 Web 资源。应用源码与 Peri 使用相同许可。NSH 运行时及图标的授权见发行包附带许可与 [Lucide 许可](LUCIDE-LICENSE)。

## 联调与回归

[真实 Peri 联调](tests/live/README.md) 使用临时 HOME、隔离工作目录和回环模拟模型。以下命令需准备可信的 Peri、Python 3、Playwright 及 Chromium。请在完成 Web 打包后运行。

```sh
export PERI_NSH_TEST_BIN="$(command -v peri)"
node --test --test-concurrency=1 tests/live/adapter.mjs tests/live/bridge.mjs
python3 tests/browser_local.py --chromium /path/to/chromium --screens /tmp/peri-nsh-local
python3 tests/browser.py --chromium /path/to/chromium --screens /tmp/peri-nsh-screens
```

## 可选系统听写

在客户端根目录运行 `node scripts/package-speech.mjs`。该命令生成独立的 `.nsh/speech-XXXXXX`，然后打包当前平台。加 `--prepare` 只生成源码，便于检查与测试。默认客户端不加载此依赖。每次构建都使用新目录。

| 目标 | 条件 |
|---|---|
| Apple Silicon | macOS 14+，Node.js 22+。默认复用 NSH 0.9.0 官方 ARM64 runner 与链接组件，缺失工具链时会访问公开下载站。Mac 脚本执行临时签名和严格验签。 |
| Windows | Node.js 22+、NSH 0.9.0、Rust MSVC 工具链和 Windows SDK。系统需有可用麦克风、中文听写语言及联机语音识别权限。 |
| Linux | NSH 0.9.0 的系统识别器在 Linux 不可用。可使用默认客户端的系统输入法或支持语音识别的浏览器。 |

进入生成目录后，配置好 Rust 的机器可运行 `nsh test Voice.test.tsx`。此命令链接 nsh-extra 并使用官方模拟识别器，不需要接入麦克风。构建 Mac App 的预编译捷径仅限开发宿主及 Apple Silicon 打包，不适用于此无头测试。

### 真机验收

1. 打开有文字的草稿，进入语音输入。确认未主动请求权限，按下开始中文听写后才看到系统提示。
2. 拒绝权限。确认读到原因、可以继续打字，草稿保持原样。调整系统权限后重开弹窗。
3. 允许权限，连续说两句，停止听写。确认临时转写没有重复追加。编辑结果，点击插入草稿，确认消息没有自动发出。
4. 重开弹窗并再次听写，点击取消本段或关闭窗口。确认麦克风停止，之后没有迟到的转写。
5. Mac 在终端检查 `codesign --verify --deep --strict --verbose=2 Peri.app`，并核对 `plutil -p Peri.app/Contents/Info.plist` 包含 `NSMicrophoneUsageDescription`、`NSSpeechRecognitionUsageDescription`，使用 `codesign -d --entitlements :- Peri.app` 核对音频输入授权。
