# TUI 与 ACP 数据流

> 状态：现行设计。TUI 管输入、视图和交互，ACP Host 与 Agent 管执行和会话状态。

用户提交输入后，TUI 等待有身份的受理与执行事件；打开历史、浏览子任务或关闭面板都不能凭展示状态改变运行结果。消息区由 bridge 的单一快照发布。布局和细节按[聊天工作台](51-tui-chat-workbench.md)、[面板](52-tui-panels.md)、[流式渲染](53-tui-streaming-markdown.md)和[子 Agent 展示](54-tui-subagent-activity.md)分别维护。

## 一次输入如何变成可见结果

| 阶段 | 行为与所有者 |
| --- | --- |
| 输入 | 协商用户输入队列后，composer 将普通输入交给 steer consumer，使用同一个 inputId 入队、交接。用户气泡由 UserInputDelivered 生成。未协商时经 submit consumer 发送 `_peri/attempt`。 |
| 执行 | Host/Agent 发布带身份的开始、输出和终态。新输入回滚记录绑定原提交请求，不能被其他执行的开始或取消取走。 |
| 解码 | ACP 投影后，客户端通知泵与 notifier 解码 wire，保留 session、message、request 与来源身份。 |
| 归约 | bridge 检查当前 session 和 generation 后更新 committed、CurrentTurn 及独立的 UI 状态；业务终态和预览分别结算。 |
| 发布 | VIEW_MODELS 携带 items 与 generation。消息区按 slot 与视口绘制，用户折叠等操作和新发布冲突时重建，避免覆盖已经发生的点击。 |

相邻 chunk 增长同一语义段；新消息或交错的工具、推理、子任务保留各自身份与顺序。真实终态才归档或结束对应运行。暂停保留可见内容并停止 loading；失败留下诊断；reset、加载和 rewind 使旧代次的迟到通知与发布失效。[输入消费](../../peri-tui/src/kit/steer_consumer.rs) · [通知解码](../../peri-tui/src/kit/acp_notifier.rs) · [状态桥](../../peri-tui/src/kit/acp_bridge.rs)

消息视图的轮次与回复分隔线共用 `kit/acp_events/render/publication.rs` 的分隔线投影：Chat 只在后续用户 prompt 与直接相邻的有正文回复之间加线，常规 User → Assistant 轮次不加。分隔线只属于展示层。TUI 的“轮次”是客户端视图，不是 Swarm 的权威 Turn；一次 Attempt 的结束、暂停与提交在视图中仍称 `TurnDone` / `TurnInterrupted` / `TurnSuspended`，视图 key `suspendedTurnId` 保留。

**现行**（D2/D4）：TUI 握手声明并校验 `peri.eventSchema: 2`；线缆解码消费 `step_committed` 与 `attempt_suspended`（`attempt_id` 为真实 AttemptId，`suspendedTurnId` 的值随之改为该 AttemptId），`runKind` 白名单含 `continuation` 并作为一次新的视图执行处理；未协商输入队列时提交使用 `_peri/attempt`；旧解码分支与旧方法名同窗口删除（无兼容别名）。视图名 `TurnDone` / `TurnInterrupted` / `TurnSuspended` 与 `suspendedTurnId` key 保留。

主聊天与子任务详情只为收到的推理内容显示思考行。纯正文在流式输出和归档后都直接显示。首个正文片段、下一段消息、工具启动或运行结束会冻结当前推理耗时，后续正文和工具用时独立计算。子任务预览按段分配本地折叠身份，ACP 消息标识缺失、迟到或复用时，用户展开的段仍可独立操作。

## 历史首屏、翻页和内存

读历史的协议由[ACP 协议](40-acp-protocol.md)定义。下表描述客户端的选择及其后果。

| TUI 启动设置 | 首屏与后续读取 |
| --- | --- |
| 缺省 `history-window-v1`，或显式 true | 服务端回显能力后，初次 load 后发 open。滚动按游标读取或回填 gap，seek 用稳定条目身份找回锚点。 |
| `history-window-v1=false`，且 V2 关闭 | 使用既有历史分页/回放路径；窗口淘汰规则不适用。 |
| `history-v2=true` | 只请求 V2，服务端未选中会显式失败。load 内嵌 initial；后续只读请求经 `_peri/history`。同视图代次分页替换历史前缀并保留 live 尾部，seek/reopen 换代时按新窗口重建。 |

V1 页面在发送前预留解码与并页预算；返回时校验 session、generation、snapshot 与请求身份，迟到页整页丢弃并退还预留。条目正文由 committed 持有，窗口记录段身份、预算、边界游标、pins 与阅读锚点。只有确认持久化且可释放的段参与淘汰；保护视口邻近内容，留下可逆向回填的 gap。位于轮次或回复分隔线时，用紧邻用户消息或含正文的助手回复及其视觉偏移保持阅读位置。

释放包含 committed、索引、折叠、选择与渲染缓存。bridge 发布结构代次，渲染器确认清除旧引用后才归还预算。TurnDone 或 CompactCompleted 自身不足以证明正文可淘汰。工具卡按真实消息身份归属，子任务预览另有上限。结构代次当前可能失效整个渲染缓存，因此单页预算不能推导出进程 RSS 上限。回归要检查旧强引用释放及阅读位置，而不仅是元素数。[窗口接纳](../../peri-tui/src/kit/acp_events/history_window/) · [V2 投影](../../peri-tui/src/kit/acp_events/history_v2.rs) · [恢复与滚动验证](../verification/history-restore-scroll.md)

超大正文先给 descriptor，打开详情时按票据、偏移与预算分块读取；关闭或切会话释放详情缓存。V1 有界 chunk 和 V2 body 的 wire 编码各自校验。V2 连续更新按 live boundary 匹配 stream、delivery 与序号，存在缺口要提示重新同步。只读展示不能通过完整 load 隐式启动恢复。[V2 客户端](../../peri-tui/src/kit/history_v2/) · [V2 验收记录](../verification/history-v2-acceptance.md)

## 交互、后台与终端恢复

AskUser 和权限请求的面板、弹窗与消息行共享同一个 owner。回复、取消、切换会话与断线竞争同一 owner。响应先认领，再交给 transport；写出成功或失败都只结算该 owner。写失败记为 `ResponseTransportFailed`，面板清理对应 pending，同一 owner 不能再次提交。未声明或过期的会话身份不会生成可提交表单。[审批响应](../../peri-tui/src/kit/hitl_response.rs) · [AskUser 响应](../../peri-tui/src/kit/ask_user_action.rs)

后台任务、Cron、插件和 workflow 列表由各自投影维护。计划与执行的展示边界，见[会话 Cron 与后台任务](34-session-cron.md)。toast 只作提示，不能用作完成证据。[交互 Broker](43-interaction-brokers.md)

支持 Program Resume 的终端可通过 OSC 7577 记住当前会话。TUI 启动时取走令牌，stdout 为 TTY 时按活动会话上报恢复命令；显式正常退出清除记录。终端恢复命令仍需经过通常的会话进入检查。[终端上报实现](../../peri-tui/src/kit/program_resume.rs)

后台任务栏按稳定身份路由点击。子 Agent 打开其执行详情，Workflow 打开对应 run 的阶段和 Agent 面板。会话切换时重置选择并重新读取快照。

## 后台终端与重新接入

Unix 上的 `peri-daemon` 让同一台机器、同一用户从不同目录或 SSH 终端看到同一个全屏工作台。首次启动固定工作目录和环境。后台进程持有伪终端，子进程在其中运行原版 Peri TUI 和 Swarm Mini 的进程内 ACP 宿主。交互入口与 Mini 共享宿主装配，保留 TUI 的本地会话库、审批、通知和历史协商。它不开放托管 HTTP 接口，也不需要启动网关双库。

| 操作 | 对工作台的影响 |
| --- | --- |
| `peri-daemon` | 首次创建并进入，已有工作台时直接接回 |
| `peri-daemon start` | 在后台启动，已有实例时保留当前连接 |
| `peri-daemon resume` | 接入现有进程并取得键盘控制，原终端自动脱离。没有实例时报错 |
| 关闭终端或按 `Ctrl+]` | 断开当前终端。正在运行的任务、未提交的草稿和等待审批的请求留在原进程 |
| `peri-daemon status` | 查看进程、原工作目录和连接状态 |
| `peri-daemon stop` 或在 TUI 内退出 | 结束工作台和宿主。此后无法用 `resume` 接回已退出的进程 |

同一时刻只允许一个终端输入。终端断开后不自动批准请求，也不补发用户输入。重连恢复当前字符屏幕，再转发实时输出。临时屏幕只保留在内存中，不能替代会话历史。跨主机直连、机器重启后继续原进程和恢复已显示的图形协议数据不在此契约内。

### 构建与连接范围

在仓库根目录执行 `./scripts/cargo-rmcp-patched.sh build --locked -p peri-daemon`。把 `target/debug/peri-daemon` 放到 PATH 后，在目标项目里首次启动。只需分发这一个可执行文件。普通 `peri` 命令仍使用原有的本地生命周期。Rust 调用方可以通过 [Daemon](../../peri-daemon/src/lib.rs) 启动、查询、接入和停止同一个工作台。

后台进程持有用户目录下的独占锁。出现 TUI 首个全屏画面后，它才原子发布 `~/.peri/daemon/endpoint.v1`。目录仅限所有者访问，文件权限为 0600。连接固定走 `127.0.0.1` 的随机端口，双方用每次启动生成的密钥和新的随机数相互验证。不要转发该端口或复制连接文件。异地使用时，先用 SSH 登录同一主机，再运行 `peri-daemon resume`。

重连会同步行列数，沿用启动时的终端能力和项目配置。等待输入期间保持原有权限模式。终端长时间无法读取时，后台断开该终端并继续处理输出。若后台进程已经退出，`status` 输出 `null`，重新运行 `peri-daemon` 会启动新的工作台。需要旧对话时，在 TUI 内选择已保存的会话。

## 本章专题

- [51 对话工作台](51-tui-chat-workbench.md)
- [52 面板与交互](52-tui-panels.md)
- [53 流式 Markdown](53-tui-streaming-markdown.md)
- [54 子 Agent 活动](54-tui-subagent-activity.md)

[返回设计目录](README.md)
