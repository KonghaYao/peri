# Peri · NSH 0.1.0

一个本地优先的 Peri 客户端。Web 与桌面应用共用 Native Shell 0.9.0 的 TSX 界面。支持中文项目工作台、聊天与搜索、项目来源、附件、插件、模型和思考力度选择、逐次审批、流式生成和停止。

## 打开工作台

预构建包需要 **Node.js 22+**。在解压后的客户端目录启动服务，工作目录请换成你自己的可信项目。直接从 Git 源码使用时请先按下文构建网页。

```sh
node bridge/server.mjs --cwd /path/to/project
```

1. 打开终端打印的本机网址。默认是 [127.0.0.1:49168](http://127.0.0.1:49168/)。初次打开是演示项目，可以直接试用。示例对话、账号名、模型名称和回复保存在本地，演示模式没有模型调用。
2. 使用真实会话前，安装并配置好 [Peri](https://github.com/KonghaYao/peri)，确保终端可以执行 `peri`。点击左上角 **Peri → 连接本机 Peri**。连接使用当前服务的目录。桌面应用还需输入终端打印的配对码。服务重启后重新连接。
3. 打开 **更多 → Peri 会话** 可导入历史文字。对已断开的会话，继续前会要求确认创建分支，原记录留在 Peri。关闭服务按 Ctrl+C。请勿转发本机端口。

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

- **聊天** 打开个人对话。**工作** 返回上一个项目。可以新建、改名、归档、迁移聊天，编辑项目说明和移除项目。移除项目后聊天和来源保留在个人空间。
- **来源** 支持笔记、网页地址、本地 UTF-8 文件和 PNG、JPEG、GIF、WebP。链接仅传地址。上传与粘贴单文件上限 1 MiB，每批 8 件且合计不超过 2 MiB。本地资料序列化后合计不超过 3 MiB。仅选中的来源、项目说明和本轮消息会发给 Peri。插件按轮选择。管理已安装插件时需要确认写入的作用范围。Peri 5.8.0 仅返回当前加载的插件，停用并重启后可能需通过 Peri 本机设置重新开启。模型和思考力度的修改会写入本地 Peri 配置。
- **分享** 会展示导出预览。可以复制、保存 Markdown，或在支持的浏览器打开系统分享。不会生成公开链接。**dot** 提供本地任务模板。头像编辑的是本机资料。浏览器听写依赖系统支持。Linux 上可用系统输入法。
- **存储** 使用 NSH Storage，工作区按服务实际路径分开。聊天副本、草稿与附件以明文保存在本机，各工作区共用有限存储空间。可从个人设置进入本地数据，导出 JSON 备份。备份用于留存，暂不支持一键导入。桌面导出目录是应用数据目录下的 `exports`。可单独移除本地记录，不影响 Peri 会话。配对码仅驻留内存。建议同一工作区只在一个窗口编辑。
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
