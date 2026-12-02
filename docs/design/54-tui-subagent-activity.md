# TUI 子 Agent 活动与详情

> 状态：现行设计。此页定义父时间轴上的活动概览、临时预览和只读历史；执行及取消见[会话异步任务](16-session-async-tasks.md)。

子 Agent 是 Agent 内部的委派机制。TUI 投影其活动，让用户在父会话看到最近操作，需要时进入子会话详情。子工具失败、预览被淘汰、关闭详情以及子任务业务完成是四种不同事实。

## 时间轴与状态

| 情形 | 用户看到什么 |
| --- | --- |
| 尚无工具 | 一个可聚焦的 Agent 身份行。仅产生文本输出的子会话也可以打开详情。 |
| 已有工具 | 最近至多三条工具行，最新在前。行共用过程区前缀，显示本地化动词、裁剪摘要及空间允许时的持续时间。 |
| 工具失败 | 保留错误符号和错误词。运行中的子 Agent 可显示最近工具错误原因；最终是否失败以子 Agent 自己的终态为准。 |
| 子 Agent 结束 | 冻结显示耗时。父任务报告失败时优先显示其原因；成功完成仍可保留局部工具失败记录，不能把整个任务改标失败。 |

正常运行和完成符号使用较弱样式，错误状态同时借助符号与文本；窄屏发生退化时普通符号可以省略，失败符号保留。有效点击和键盘进入动作属于整个子活动，嵌套工具行无独立折叠。语义复制提取动词、摘要或错误正文，不含竖线、动画和耗时列。[分组渲染](../../peri-tui/src/kit/message_area/render/group.rs) · [渲染契约测试](../../peri-tui/src/kit/message_area/render_subagent_groups_test.rs)

## 预览、历史和运行身份

实时事件保留 child、执行身份及序号。新运行使用独立累加器，迟到或未知来源不改写父消息。停止后仅保留有界预览并释放累加器，超额时标记已有片段被省略。单字段 16 KiB、单子任务 256 KiB、当前 turn 池 2 MiB；后台预览另有 4 MiB 池，终态目录还受数量和字节限制。裁剪前先确定保留片段，避免先复制大块原文。业务控制身份由任务 owner 保留，淘汰展示数据不表示结束或已交付。[共享预览限额](../../peri-tui/src/kit/subagent_preview.rs) · [回合预览](../../peri-tui/src/kit/acp_types/subagent_preview.rs) · [后台预览](../../peri-tui/src/kit/bg_task_live_preview.rs)

## 详情与主时间线

主消息区和子任务详情各自持有阅读状态。两处在同一套时间线槽位、行高索引和缓存预算上渲染，并按可见范围收集动作与绘制图片。条目从宿主接收主题、语言、终端能力和会话身份。已完成帧的内容身份与坐标决定鼠标命中。两处使用相同的 Markdown 复制、语义选区、GenUI、Mermaid 横向浏览和图片查看器交互。[时间线](../../peri-tui/src/kit/message_area/timeline_store.rs) · [条目渲染](../../peri-tui/src/kit/entry_render_cache.rs)

详情沿用主消息区的居中内容带和宽度断点，身份头标出当前所选运行。打开运行中任务时跟随末尾，打开已完成任务时从头阅读。离开末尾后保留阅读位置，并提示其后到达的新内容。面板临时折叠和选区归当前详情所有。打开嵌套 Agent 或图表后，Esc 返回上一层的阅读位置。后台子任务在没有新事件时仍由界面时钟更新运行指示。[详情面板](../../peri-tui/src/kit/panels/subagent_detail/sub_agent_detail_panel.rs)

按 `h` 打开只读子会话历史，从已有持久记录读取本 child 跨多次运行的可见消息。Host 校验已知 child 与当前父树、snapshot 和读票，按预算分页，大正文分块；读取不会加载 child runtime。无法安全投影的内容给出不支持提示。这个入口不能保证重启后重新发现所有 child，也无法还原从未持久化的旧预览。[详情面板](../../peri-tui/src/kit/panels/subagent_detail/sub_agent_detail_panel.rs) · [只读请求](../../peri-acp/src/host/history_window/child.rs)

验证从用户可见路径开始：纯文本 child 能打开，子工具失败不会误改父状态，切换会话后迟到输出不串到父时间轴，打开持久历史不重新运行任务。宽窄屏、复制格式与内存限额交给对应组件契约测试。[终端交互复验](../verification/591-terminal-acceptance.md) · [子任务交互验收](../verification/tui-integration-cases/04-subagent.md) · [来源隔离测试](../../peri-tui/src/kit/acp_bridge_child_origin_test.rs)

[返回 50 TUI 事件与视图](50-tui-data-flow.md) · [设计目录](README.md)
