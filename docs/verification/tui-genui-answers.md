# TUI 回答的选择与可读性

这是 [F-TUI-021](../reference/feature-catalog.md) 的复核记录。行为以[展示契约](../design/53-tui-streaming-markdown.md)为准，模型实际收到的正文见 [tui.md](../../peri-tui/prompts/tui.md)。

## 选择依据

选择表达方式先看读者下一步要做什么。逐项查数需要稳定的行列坐标。问“两个任务是否重叠”时，共用时间轴可以免去在四个端点之间心算。问“何时重试最集中”时，深浅标记让目光先落到峰值，旁边的数字再给出确切次数。风险、结论和可复制内容直接写在正文。只有读者可以跳过的证据才需要展开。

| 资料 | 借鉴的行为 | Peri 的实现选择 |
| --- | --- | --- |
| [OpenAI · How we built Intelligent UI](https://openai.com/index/how-we-built-intelligent-ui/) | 两地天气放在一起比较。组件提供默认排版，回答还在生成时就能读 | 同一个 `Stack` 组合必要视图。先展示结论、已到达的行和真实分母。没有为此引入 JS 运行时 |
| [Google · A2UI 1.0](https://developers.googleblog.com/a2ui-10-build-delightful-fast-reliable-agentic-experiences/) | 模型描述要展示的内容，客户端用已注册组件绘制 | 复用 Peri 已有的 OpenUI 解析器和终端主题。窗口改变时由宿主重排，无须重新请求模型 |
| [Claude · Custom visuals](https://support.claude.com/en/articles/13979539-custom-visuals-in-chat-and-cowork) 与 [Claude Code · Output styles](https://code.claude.com/docs/en/output-styles) | 数据、流程和选项适合不同视图。内联解释与持久交付物分开，简洁回答先给结果 | 可复制的命令和链接留在正文。只把可选证据折叠起来。用户要求单行命令时不加组件 |

这些是设计取舍。Peri 使用现有的终端协议和动作分发，不实现上述产品的完整协议或沙箱。

## 查数留给表格

对同一个查数问题，三位 Sol 子代理只拿到候选提示词与数值，独立给出 Markdown 管道表格。两份按方案排行，一份按指标排行。最后对提示词内的 CI 示例做了文字修订，展开项对应并发工人数。上述三份样例用定稿版本回放。它们用于展示选择逻辑，不能推算线上模型的使用率。

基线为修复后的 #800（`03b49756892795116b8fa91fc42195ee9cdcfcea`）。两版在隔离 HOME 中启动真实的 `peri`，本机回环地址向模型适配器返回相同的 Anthropic SSE。保存 PTY 原始 ANSI，在 xterm.js 中回放并截图。画面中的数据、请求和目录均为测试输入。

```markdown
| 方案 | p95（ms） | 峰值内存（MiB） |
| --- | ---: | ---: |
| 基线 | 156 | 312 |
| 缓存 | 103 | 338 |
```

| #800 · 40 × 28 | 本次修改 · 40 × 28 |
| --- | --- |
| ![原表格的毫秒单位左括号留在上一行](genui/before.webp) | ![原生表格保留行列，单位整体换行](genui/after.webp) |

旧消息中的 `Table` 仍走网格。另一次 40 × 32 回放在表格下方组合进度、七点趋势图和追问按钮。基线只能显示百分比，趋势图报宽度不足。修改后在同一屏显示 36/48、七个采样点和末值 5。组合字符无法由网格逐字绘制或最小列宽仍超过预算时，旧组件才用带字段名的明细保留内容。

## 什么时候使用 GenUI

| 问题 | 由图形直接呈现的关系 | 用数字复核 |
| --- | --- | --- |
| 哪些 CI 任务并行 | `Timeline` 共用时间轴 | 编译 0–12 秒，静态检查 4–9 秒。测试 12–24 秒，打包 20–27 秒 |
| 重试集中在哪里 | `Heatmap` 在同一矩阵上用字符密度标记强度 | 15 点三项分别为 12、4、1，网关占 12/17 |
| 两版延迟走势是否相同 | `Trends` 的七个点在同一标尺下对齐 | 旧版末值 153，新版 108，相差 45 ms |
| 哪些证据可以稍后看 | `Progress`、`Callout` 常显，失败明细可展开 | 34 项通过、2 项失败、12 项待跑，已跑 36/48 |

| 时间线与同尺度趋势 | 热图与展开明细 |
| --- | --- |
| ![时间轴和四个任务的精确起止时间](genui/timeline.webp) | ![15 点网关重试 12 次](genui/heatmap.webp) |
| ![无色终端按同一尺度显示两组 p95](genui/decision.webp) | ![点击后同时看到风险和两个失败项](genui/expanded.webp) |

上排分别为 40 列无色与 64 列浅色终端，下排分别为 60 列无色与 90 列深色终端。两组环境卡片在 96 列并排，40 列纵排。单行命令 `git branch --list` 保留为普通文本。相同事实不再用另一套视图重复一遍。

## 流式和交互

聊天和 Storybook 使用相同的[数据边界](../../peri-tui-components/src/genui/preview.rs)。分片可能出现在字符、数字、嵌套索引或小数点之间。以下暂停点均来自真实流式会话，完整围栏仍以原文解析。

| 暂停点 | 此时能看到什么 | 到齐后 |
| --- | --- | --- |
| 第二条表格行刚到 `103, 33` | 第一行保留 156 和 312 | 第二行出现 103 和 338 |
| 分母刚到 `36, 4` | 前两行保留，等待分母 | 75% 和 36/48 |
| 分母引用后置变量，刚到 `total = 4` | 保留“正在验证”，不发布 3/4 | 分母确认为 48，显示 6% 和 3/48 |
| 后置数组只到 `samples = [17, 3` | `Sparkline(samples)` 仍以 17 为末值 | 关闭数组后末值为 34 |
| 柱图上限刚到 `0` | 两项 0.25 和 0.75 保留，无临时报错 | 上限 0.8 |
| 新值刚到 `after: "62` | 只保留正文的上线判断 | 940 ms → 620 ms |
| 热图第二行只到第三个数 | 保留网关的四个单元格 | 三行完整 |
| 时间线第三项只到 `end: 2` | 保留编译和静态检查 | 四段完整 |

分别点击 `@Set` 展开、再次点击收起，另测 `@Reset` 恢复初始状态和 `@ToAssistant` 填入草稿。各次回放仅有一次主请求，辅助请求单独计数。交互式新会话的提示词正文恰好出现一次，`-p` 为零，恢复旧会话由传输测试覆盖。

## Storybook 矩阵

深色、浅色、NO_COLOR 各跑 40 × 10、60 × 20、100 × 32、140 × 44。全量跑首屏 dump，另对 charts、openui、markdown 三组独立启动 PTY，与 xterm.js 逐行比对。

| 范围 | 修复后的 #800 | 本次修改 |
| --- | ---: | ---: |
| 示例总数 | 122 | 130 |
| OpenUI 示例（包括原生表格对照） | 14 | 22 |
| 全部首屏 | 1,464 | 1,560 |
| 独立 PTY 首屏 | 684 | 780 |
| PTY 与 dump 的文字差异 | 0 | 0 |
| 40 × 10 的 Sparkline 可见点数 | 4/10 | 10/10 |
| 40 × 10 每种配色的图库空框 | 17/35 | 0/35 |
| 流式 OpenUI 首屏出现临时诊断 | 9/12 | 0/12 |

35 个图库示例和 17 种注册组件分开计数。40 × 10 的图库预览区仅有 18 × 5，17 个图显示图形、1 个只显示文字、17 个明确提示放大窗口。其余三种尺寸每个图例都能检测到图形标记。检测到标记只能证明有图形输出。热图额外检查了 60 × 20 下的 7 × 24 样本和无色终端密度，并在预览宽度 26 到 140 逐列验证 00 与 23 点刻度。首屏存在滚动提示时不代表全部内容同时可见。

```bash
./scripts/cargo-rmcp-patched.sh nextest run --locked -p peri-tui -p peri-tui-components -p peri-theme --lib --bin storybook --profile ci --no-tests=fail --no-fail-fast -j 5
./dev-tui.sh --story openui --variant native-table --dump --width 60 --height 20
./dev-tui.sh --story openui --variant timeline --dump --width 100 --height 32
./dev-tui.sh --story openui --variant trends --dump --width 100 --height 32
NO_COLOR=1 ./dev-tui.sh --story charts --variant heatmap --width 60 --height 20 --dump
```

这是本地回放，未覆盖真实供应商的生成分布、全部终端模拟器或外置 E2E 全量矩阵。
