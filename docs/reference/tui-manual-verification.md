# peri-tui 手工验证 Checklist

> 本文是可重复执行的手工验证参考，不记录某次验证进度。交互与视觉以
> [TUI 工作台设计](../design/51-tui-chat-workbench.md) 为准，自动化测试规则见
> [测试标准](../standards/testing.md)。

---

## 1. InputArea 编辑交互

- [ ] 正常中英文输入
- [ ] Enter 提交消息
- [ ] Shift+Enter / Alt+Enter 插入换行（多行编辑）
- [ ] Delete 删除字符
- [ ] alt+Backspace 删除前一个词（等价 Ctrl+W）
- [ ] Ctrl+Delete / Alt+Delete 删除光标后一个词
- [ ] Alt+←/→ 按词跳转光标
- [ ] Home / End 跳转到行首/行尾
- [ ] 输入框多行时上下移动光标
- [ ] 超长文本自动换行
- [ ] IME 显示正常（macOS）
- [ ] Ctrl+U：清空整个输入；不作为消息区翻页键
- [ ] Ctrl+D：无补全时向前删除，不作为消息区翻页键
- [ ] Ctrl+C：无模态弹窗时，运行中发出取消请求；空闲时再次按下可退出（窗口 1 秒，200 毫秒内防重入）。不要把有草稿视为清空快捷键
- [ ] Esc：关闭 @mention/slash 补全
  - [ ] 无补全、面板或弹窗时，间隔少于 500 毫秒连按两次打开 Rewind 选择器
- [ ] Ctrl+T 高亮状态栏模型段，不切换模型
- [ ] Ctrl+Shift+T 高亮模型段，不切换 Provider
- [ ] Shift+Tab 循环切换权限模式

## 2. Slash / Mention 补全

- [ ] 输入 `/` 弹出 slash completion，显示可用命令和 skills
- [ ] 输入 `//` 不导致 CPU 飙高、卡死或持续重绘
- [ ] 以下命令能打开对应 panel：

| 命令 | Panel |
|------|-------|
| `/model` | Model |
| `/config` | Config |
| `/status` | Status |
| `/tasks` | Tasks |
| `/agent` | Agent |
| `/memory` | Memory |
| `/mcp` | MCP |
| `/hooks` | Hooks |
| `/plugin` | Plugin |
| `/cron-list` | Cron |
| `/kanban` | Kanban |
| `/workflows` | Workflow |
| `/theme` | Theme |
| `/login` | Login |
| `/threads` | Threads |

- [ ] 在能访问本地工作区的 TUI 中，通过 `/config` 启用 `coordinator-v1`。留在原会话确认模式不热切换，再新建会话核对状态栏与 `/kanban` 只读面板；新建或更新卡片后核对同工作区另一会话的轮询刷新。
- [ ] 区分工作区卡片、`/tasks` 后台任务和 `/workflows` 运行记录；派发登记不等于验收。分别检查空板、不可用、加载失败、切换工作区与窄屏下的展开/折叠。见 [Coordinator 设计](../design/35-coordinator-kanban.md)。

- [ ] 输入 `@` 弹出文件 mention
- [ ] 模糊关键词能匹配非前缀命中的文件（如 `@ipua` → `input_area.rs`）
- [ ] 结果按相关度降序排列
- [ ] 空 prefix 时显示前 20 个文件
- [ ] ↑/↓ 选择，Enter 插入
- [ ] mention popup 关闭后焦点回到输入区

## 3. 消息区显示与滚动

### 键盘滚动

- [ ] Ctrl+Up 向上滚动
- [ ] Ctrl+Down 向下滚动
- [ ] Ctrl+Home 跳到顶部
- [ ] Ctrl+End 跳到底部
- [ ] 普通 Up/Down 不被消息区抢走（用于输入区光标/历史 fallback）

### 鼠标滚动

- [ ] 鼠标滚轮能滚动消息区
- [ ] 滚动条样式正常
- [ ] 滚动条拖拽可用
- [ ] 滚动条上/下端点点击可快速跳转

### 消息类型渲染

跑一个真实 agent turn，覆盖以下类型：

- [ ] user message
- [ ] assistant message
- [ ] reasoning
- [ ] tool running
- [ ] tool success
- [ ] tool error
- [ ] Edit 工具的 diff 显示（show/hide）
- [ ] subagent running
- [ ] subagent done
- [ ] subagent 层级显示（展开/折叠正常）
- [ ] system note

验收标准：

- [ ] 颜色符合预期
- [ ] 中文/emoji 文案可接受
- [ ] 终端窄宽度下不明显错位
- [ ] tool card 仍可读
- [ ] diff card 仍可读

### Mermaid 与内联图片

- [ ] 流式 Mermaid 已有可用预览时，暂时无效的尾部不破坏上一帧；不可渲染时仍可读原文
- [ ] 大图可以进入 Mermaid 详情面板，退出后恢复消息区操作
- [ ] 有 Kitty 或支持真实单元格像素尺寸的 Sixel 时，合法本地图片可内联显示；图片仅部分落入视口时不绘制
- [ ] 无可用图像协议时，本地图片保留文本链接；远程图片即使有可用协议也保留文本链接，不请求图像

## 4. Panel 显示

逐个打开以下 panel，确认能正常显示：

- [ ] Model
- [ ] Config
- [ ] Status
- [ ] Tasks
- [ ] Agents
- [ ] Memory
- [ ] MCP
- [ ] Hooks
- [ ] Plugins
- [ ] Cron
- [ ] Kanban（只读工作区看板）
- [ ] Workflow
- [ ] Theme
- [ ] Login
- [ ] Threads

每个 panel 检查：

- [ ] 输入区仍固定在底部
- [ ] 消息区不白屏
- [ ] panel 没有被明显裁切
- [ ] panel 宽度/居中效果符合预期
- [ ] panel 关闭后主界面恢复正常

## 5. Popup 场景

触发并检查以下 popup：

- [ ] HITL approval popup
- [ ] OAuth popup
- [ ] Rewind popup

每个 popup 检查：

- [ ] popup 不白屏
- [ ] popup 打开时 panel/input 焦点不乱
- [ ] Esc 能关闭 popup
- [ ] Enter 行为符合预期
- [ ] popup 关闭后主界面恢复正常

### Esc 优先级

- [ ] 有 popup 时，Esc 优先关闭 popup
- [ ] 无 popup 但有 panel 时，Esc 关闭 panel
- [ ] 无 popup / panel 时，Esc 不触发异常状态

### AskUser 面板特别检查

AskUser 是 Panel（由 agent 提问被动触发，不在上面的 panel 清单里）：

- [ ] 显示的问题与 agent 实际问题一致
- [ ] 选择选项后 UI 状态正确更新
- [ ] 按 Enter 后是否真的把答案提交回 agent
- [ ] 如果只关闭面板、不提交答案，记录为独立问题跟进

## 6. StatusBar

- [ ] 状态栏第一行显示 `alias model effort` 三段格式（如 `opus claude-sonnet-4-20250514 high`），而非 provider 前缀
- [ ] 模型段中 effort 使用独立 effort 色，模型名使用 model_info 色
- [ ] SetupWizard 页面的 provider 信息也显示完整模型名
- [ ] 通过 `/model` 切换后，状态栏实时更新
- [ ] 点击状态栏模型段弹出**小弹出层**（锚定在模型段上方，非居中大弹窗）
- [ ] 小弹窗 hover 行高亮、点击行即切换并关闭；↑/↓ 选择 + Enter 切换 + Esc 关闭（键盘全程可用）
- [ ] 弹窗内切换 alias 后状态栏实时更新且模型段闪烁

## 7. 输入历史

- [ ] 提交消息后关闭重启 Peri，之前的历史依然存在（`~/.peri/input-history.json` 持久化）
- [ ] ↑ 浏览历史，首次进入历史模式时当前输入文本被保存为草稿
- [ ] 浏览到最旧位置后 ↓ 返回编辑态，草稿自动恢复
- [ ] 纯空白文本（仅空格）不保存为草稿
- [ ] 连续输入相同文本不入栈（去重）
- [ ] [单条输入](../../peri-tui/src/kit/input_history.rs)超过 64 KiB 时不写入历史，消息仍照常提交。
- [ ] 历史最多保留 1000 条且 UTF-8 文本总量不超过 4 MiB；触及任一上限时淘汰最旧记录

## 8. 预测输入

- [ ] Agent 回复完成后，输入区下方出现灰色预测文本
- [ ] 输入区为空 + 有预测文本时，Tab 接受预测并注入到输入框
- [ ] 打印任意字符后预测文本消失
- [ ] Enter 提交消息后预测文本消失

## 9. macOS Option 键兼容层

- [ ] macOS 终端：Option+M 发送 µ 时高亮模型段（等价 Ctrl+T）
- [ ] macOS 终端：Option+Shift+M 发送 Â 时高亮模型段（等价 Ctrl+Shift+T）
- [ ] 标准终端：Ctrl+T / Ctrl+Shift+T 行为不变

## 10. 极小终端 / 重绘稳定性

把终端窗口缩小后反复操作：

- [ ] 开关 panel
- [ ] 开关 popup
- [ ] 触发 redraw
- [ ] 切 session（如果可用）
- [ ] 切 thread（如果可用）

观察是否出现：

- [ ] 整屏白屏
- [ ] 主界面被挤没
- [ ] 输入区消失
- [ ] panel/popup 残影
- [ ] 内容高度异常抖动

---

## 自动验证（辅助，不替代手工清单）

```bash
cargo check -p peri-tui
cargo clippy -p peri-tui --lib
cargo test -p peri-tui --lib
lefthook run pre-commit
```

结果以当次运行输出为准，不在本文记录。
