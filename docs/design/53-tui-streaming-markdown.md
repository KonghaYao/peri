# TUI 流式渲染与内存预算

> 状态：现行设计。负责 ACP 事件进入 TUI 后的视觉发布、Markdown 布局与视口缓存。[数据流](50-tui-data-flow.md)定义正文和执行状态的所有者。

渲染可以合帧，接收不能跳过 chunk。每个在途文本段按事件顺序写入 CurrentTurn，只在需要发布、冻结或读取时构造 ViewModel。终态与一次性完整解析的结果应一致；每秒帧数和单项缓存上限都不能充当整进程性能结论。

## 发布时序

| 模式或事件 | 可见行为 |
| --- | --- |
| Streaming | 每个主/子文本或推理段的首个非空 chunk 立即发布，之后共用 50 ms deadline。新 chunk 不延迟已有 deadline。 |
| Block | 主流等待既有 Markdown 块边界；子流按 cadence 合帧。 |
| None | 中间 chunk 只积累，回合终态、交互和其他必要边界仍发布。 |
| reset、终态、断流 | 旧 pending 不得覆盖新状态；接收端关闭可发布已接收尾部，shutdown 不再向 UI 写入。 |

scheduler 和 bridge 共用串行 owner。工具边界、冻结、开始交互等可能需要先发布再产生其他副作用；已经同步发布的事件结清 pending，避免重复一帧。折叠点击和 bridge 都从同一份已发布 generation 前进，前驱不匹配即重建。[调度](../../peri-tui/src/kit/acp_bridge.rs) · [模式判定](../../peri-tui/src/kit/acp_events/streaming.rs) · [快照发布](../../peri-tui/src/kit/acp_events/render/publication.rs)

## Markdown 和视口

缓存仅冻结已闭合、后续追加不会改义的前缀。表格、图片引用、列表和未闭合代码围栏等保留在可变尾部；源替换、布局宽度和主题变化分别使相关层失效。冻结或 turn 结束要以完整输入解析一次，与一次性解析比较结构，覆盖中文、长行、围栏和语法高亮。Mermaid 中间帧是预览，最终图使用相应的完整状态；按可视宽度裁剪不能修改源内容。[Markdown 组件](../../peri-tui-components/src/markdown/) · [Mermaid 预览](../../peri-tui-components/src/mermaid/preview.rs)

[Mermaid 写图指引](../../peri-tui/prompts/tui.md) 提醒 Agent 区分调用、依赖和数据流的箭头方向。窄屏概览不是原图：省略路径只引用该路径最后一条边的标签，分支和非主路径的边显示来源及目标，详情仍保留全图和原文。

消息区使用 logical/visual slot index 定位条目，再用条目局部行高换算视口坐标。选择、语义复制、点击、滚动、图片与阅读锚点共用这套坐标。连续 generation 可只更新变化后缀，遇到 reset、版本断层或全局布局变化时完整重建。稳定历史可以共享正文与布局片段，已结束活动的耗时在归档时冻结。[slot index](../../peri-tui/src/kit/message_area/slot_index.rs) · [视口测试](../../peri-tui/src/kit/message_area/viewport_anchor_e2e_test.rs)

## 回答怎样选择视图

交互式 TUI 只有一份[回答指引](../../peri-tui/prompts/tui.md)。新建会话在 `session/new` 冻结这份指令。恢复会话沿用旧值，`-p` 不注入。选择格式属于模型判断，用户要求的语言和格式优先。组件签名由 [TUI 组件库](../../peri-tui-components/src/genui/library.rs)注册，模型不传颜色、列宽或终端控制序列。此处的 `gen-ui` 面向终端，不承诺与 Web SDK 共用组件目录。

先让读者看到可以独立理解的结论，再决定哪个关系值得占用一块屏幕。视图应减少读者自己配对、计算或翻找的工作。去掉视图后依然需要能知道该做什么、有哪些风险。指令与代码片段留在 Markdown，GenUI 的装饰和按钮不进入语义复制。

| 读者要做什么 | 首选表达 | 窄屏或信息不完整时 |
| --- | --- | --- |
| 获取一句回答、复制命令、依次执行 | 短句、代码、编号列表 | 保留正文，不为凑布局补卡片 |
| 逐项查数、横向比较同一组属性、明确要求表格 | 原生 Markdown 管道表格。表头标单位，数字列右对齐 | 标题过长时把能容纳的括号单位整体移到下一行。行列仍可对照 |
| 看同一指标怎样变化 | `Changes` 对齐标签、前值和后值，保留字符串里的单位和精度 | 整组一起换行。箭头只表示先后，改善与否由正文结合目标说明 |
| 比较同单位的大小、读一个序列、检查完成量 | `BarChart`、`Sparkline`、已知分母的 `Progress` | 柱图可退为数值，趋势图同尺度折行，进度优先保留分数。未知总量用文字 |
| 比较多条曲线的走势 | `Trends` 的每行使用同一数值范围和采样时刻，标出末值 | 所有行按相同时间段一起换行。采样点不齐时不补零 |
| 找出集中出现的问题 | `Heatmap` 使用统一峰值、字符密度和每格原值 | 分组重复列名，极窄时保留坐标及数值。不开颜色也能读 |
| 辨认哪些阶段重叠 | `Timeline` 同一原点上的数值区间，甘特式排列 | 保留每项的起止值。图形按终端单元格取整，临界点以数字为准 |
| 阅读两段各自完整的摘要 | `Stack` 的行布局容纳两个 `Card`。内部可用标题、短文、列表、分隔线和键值 | 每张卡不足 24 列时改为上下排列。带按钮时纵排，避免热区重叠 |
| 了解限制、决定下一步 | `Callout` 保留标题与影响。可选证据用 `Button` 和本地状态展开 | 风险始终可读。不能把授权、阻塞原因或必要操作藏在点击之后 |

完整表格优先以 Markdown 表达。历史消息中的 `Table` 仍可渲染，复用 Markdown 的列宽分配、换行和网格。只有最小列宽也放不下或按字符绘制会破坏组合字形时，才逐行保留带字段名的值。图库中的 35 个演示用于检查不同图形的表现，模型只能选择已在组件库注册的视图。

组件在宿主提供的显示列预算内排版，主题决定样式。流式预览只接受已定界的字面量数据项，进度等待调用闭合，避免用默认分母代替尚未到达的总量。聊天区和 Storybook 对未完成的表达式以省略号提示等待。闭合后按完整语法展示错误。局部 `@Set` 和 `@Reset` 复用现有会话视图状态，未闭合时不可修改。完全相同的源码块仍共享视图状态。`@ToAssistant` 只写入待确认的输入草稿，正式提问与审批继续通过[宿主交互](43-interaction-brokers.md)。

[提示词样例测试](../../peri-tui/src/acp_client/client/session/instructions_test.rs) · [视图与按钮布局](../../peri-tui-components/src/genui/render.rs) · [流式分片测试](../../peri-tui-components/src/genui/preview_test.rs)

## 缓存的所有权和验证

主消息与子 Agent 详情复用 EntryRenderCache。缓存按内容、网格、主题、语言、展示位置及转场区分；离开视口可淘汰重型派生条目，保留高度索引以支持重新定位。主消息的派生缓存高水位 8 MiB、回落至 6 MiB；详情缓存有独立 8 MiB 预算。预算覆盖估算的 retained capacity，历史原文、索引、过大可见项、旧帧引用及复制暂态另行计量。[共享缓存](../../peri-tui/src/kit/entry_render_cache.rs) · [渲染 slot](../../peri-tui/src/kit/message_area/vm_cache_slot.rs)

验证看三种结果：事件流与终态正文一致，重排后阅读锚点和复制语义稳定，缓存释放后旧派生对象不可再达。需要比较运行时开销时使用 release 构建、相同输入和相同终端宽度，分别记录流式、终态与恢复。仅凭条目计数不能证明内存回收。[发布测试](../../peri-tui/src/kit/publication_test.rs) · [内存持有者测试](../../peri-tui/src/kit/acp_events_test/memory_retention_audit_test.rs)

[返回 50 TUI 事件与视图](50-tui-data-flow.md) · [设计目录](README.md)
