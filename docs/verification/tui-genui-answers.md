# TUI 回答的选择与可读性

这是 [F-TUI-021](../reference/feature-catalog.md) 的复核记录。行为以[展示契约](../design/53-tui-streaming-markdown.md)为准，模型实际收到的正文见 [tui.md](../../peri-tui/prompts/tui.md)。

## 选择依据

一个有用的视图应该让读者少做一次具体的工作。例如，判断一项优化能否上线，需要同时看见耗时和内存。两张各自完整的卡会让读者来回找相同指标。把同一指标的前值和后值放在一起，第一句单独指出内存越线，读者就能直接判断是否接受这个取舍。

| 资料 | 借鉴的行为 | Peri 的实现选择 |
| --- | --- | --- |
| [OpenAI · How we built Intelligent UI](https://openai.com/index/how-we-built-intelligent-ui/) | 两地天气放在一起比较。组件提供默认排版，回答还在生成时就能读 | 同一个 `Stack` 组合必要视图。先展示结论、已到达的行和真实分母。没有为此引入 JS 运行时 |
| [Google · A2UI 1.0](https://developers.googleblog.com/a2ui-10-build-delightful-fast-reliable-agentic-experiences/) | 模型描述要展示的内容，客户端用已注册组件绘制 | 复用 Peri 已有的 OpenUI 解析器和终端主题。窗口改变时由宿主重排，无须重新请求模型 |
| [Claude · Custom visuals](https://support.claude.com/en/articles/13979539-custom-visuals-in-chat-and-cowork) 与 [Claude Code · Output styles](https://code.claude.com/docs/en/output-styles) | 数据、流程和选项适合不同视图。内联解释与持久交付物分开，简洁回答先给结果 | 可复制的命令和链接留在正文。只把可选证据折叠起来。用户要求单行命令时不加组件 |

这些是设计取舍。Peri 使用现有的终端协议和动作分发，不实现上述产品的完整协议或沙箱。

## 可复查的对照

基线为 `1c70498e27811c16fcfacfb5d0edb219affebc1b`。在 Linux 隔离 HOME 中启动两版真实 `peri`，向 PTY 粘贴同一问题，通过本机回环地址向模型适配器返回固定的 Anthropic SSE。两版使用以下同一回答，终端 40 × 32，深色主题。记录原始 ANSI，由 xterm.js 回放并截图。画面中的模型名、数据、任务和工作目录均为测试输入，不代表真实的性能测量。

````markdown
**暂缓上线。** 内存超过 320 MiB 上限，需要先排查增长原因。

```gen-ui
root = Stack([
  Table(["方案", "p95 (ms)", "峰值 (MiB)"], [["基线版本", 156, 312], ["开启缓存", 103, 338]], "同机回放 · 200 次请求"),
  Progress("验证用例", 36, 48),
  Sparkline([48, 45, 39, 29, 24, 18, 5], "本周每天结束时的队列深度（个任务）"),
  Button("查看失败用例", @ToAssistant("请列出失败用例。"))
])
```
````

| 基线 | 修改后 |
| --- | --- |
| ![基线中表头折断，趋势图提示宽度不足](genui/before.webp) | ![修改后按记录展示，保留单位、分数、趋势和末值](genui/after.webp) |

在第二行只到 `["开启缓存",` 时取一次中间帧，再等到回合完成。检查前一条记录是否保留、后续文字和按钮是否可见。最终画面应同时看见 156、103、312、338 及对应单位，进度 36/48，七点趋势和末值 5。对照中固定了回答，差异可归于渲染。该例为覆盖多种组件而组合，日常回答不必一次使用这么多种视图。

## 流式和交互

分片可以落在任意字节解码后的字符边界。OpenUI 会临时补全引号和括号，便于预览文字。数值一旦提前显示，读者很容易把它理解为已确认的结果。TUI 在解析预览前用[已闭合的数据边界](../../peri-tui-components/src/genui/preview.rs)截取直接传入组件的字面量。完整围栏仍按原文解析。

| 截图时已收到的末尾 | 这一帧应当可读 | 补齐之后 |
| --- | --- | --- |
| `["开启缓存", 103, 33` | 上一条方案的 156 ms 和 312 MiB | 当前方案的 103 ms 和 338 MiB |
| `Progress("验证用例", 36` 或 `36, 4` | 两条方案仍在，进度等待分母 | 75% 与 36/48 一起出现 |
| `after: "62` | 正文中的上线判断，未完成的冷启动行暂缓 | 940 ms → 620 ms |

下图来自两个独立的交互会话。左侧三个指标保留原始数值和单位。右侧只折叠失败项，进度和风险一直在正文中。

| 前后值对照 · 92 列 | 展开明细后 · 90 列 |
| --- | --- |
| ![峰值内存超过上线门槛，冷启动与 p95 同时改善](genui/decision.webp) | ![点击后显示两个失败项，仍可直接读到影响](genui/expanded.webp) |

## 其他检查

- 从交互式请求中检查提示词完整正文只出现一次。相同配置用 `-p` 运行时不出现。恢复旧会话的边界由传输测试覆盖。
- 让三位独立的 Sol 评审仅看当时的候选提示词和所给事实，分别生成上线判断、回归进度与明细、趋势与构成，附加一题只要命令。保留各自原始输出，作为固定回复在最终版本回放。这是四个定性样例，不能据此估计日常选择正确率。
- 检查回归明细默认折叠，点击后能看到两个失败项，再次点击收回。核对本轮主模型请求计数。对另一条追问按钮检查输入区草稿和请求计数。
- 宽窄、浅色、深色、无色和流式检查独立进行。组件测试还覆盖非法范围、组合字符、越限、状态切换和重排后按钮位置。

```bash
./scripts/cargo-rmcp-patched.sh test --locked -p peri-tui-components
./scripts/cargo-rmcp-patched.sh test --locked -p peri-tui --lib -- --test-threads=1
./dev-tui.sh --story openui --variant release --dump --width 92 --height 24
./dev-tui.sh --story openui --variant checks --dump --width 60 --height 28
```

以上为本地组件和交互路径，未覆盖真实供应商的生成分布、全部终端模拟器或外置 E2E 全量矩阵。
