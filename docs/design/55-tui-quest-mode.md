# Quest Mode（beta）

Quest 使用 beta `quest-mode` 开启，默认关闭，启动仍显示 Chat。该键已登记 ACP beta 注册表，可在 `/config` 面板的 Beta 区块中开启或关闭（行内标注需重启），也可手动编辑 settings（全局 `~/.peri/settings.json` 或工作区 `.peri/settings.json`）：

```json
{"config":{"betas":{"quest-mode":true}}}
```

该开关在客户端启动时读取一次，作为**新会话**的默认模式：在 `/config` 切换或修改 settings 后，需重启客户端并新建会话才会采用新的默认；首次使用请新建会话。工作区显式 `false` 可覆盖全局 `true`，未配置或 `false` 时新会话默认 Chat。会话模式由该会话首个经 consumer 确认受理的普通用户请求是否实际生成 Quest 信封固定（远程命令不参与判定；以实际生成的 `wire` 为准，不按输入文本是否以 `[Q…]` 开头粗判），并在进程内状态与本地标记 `~/.peri/quest-sessions/<会话 ID 的 SHA-256>.json`（仅含 `{"quest":true|false}`）中记录。固定与落盘发生在 consumer 确认受理之后（submit consumer 在 prompt RPC 成功后、steer consumer 在入队确认后）；本地拒绝、空 prompt、准入取消或 RPC 失败都不固定也不写标记。首个被受理请求前的新会话沿用启动 beta，`mode=None` 未判定时临时按启动 beta 显示。此后这个会话的消息区选择、输入信封、排队与错误提示都跟随会话模式，不再随 beta 变化；UI 与 composer 订阅会话模式，模式从临时 beta 变为历史推断值时会重渲染并清理/恢复对应草稿与 reply target。会话边界在发布新 session/epoch 前先预读本地标记并撤下旧历史与视图，避免旧会话历史参与新会话推断；`session_active()` 是纯读取，固定与落盘的写入只发生在非渲染同步路径（`sync_session_mode` 或 consumer 受理）。恢复旧会话先读本地标记，缺失且历史尚未权威到达（或 `SESSION_RESTORING`）时先沿用启动 beta，但不把该回退值固定或落盘；实时提交气泡记入 `pending_live`，历史推断跳过它们以免提前固定。V1 默认（非窗口）路径的历史由 host 在全部回放通知之后、`session/resume` 响应之前发送 `peri/history_load_completed`（携带 `sessionId` 与 `loadGeneration`），客户端按同一通知 FIFO 在回放之后消费并由桥接确认完成；V1 窗口路径只在 bridge 接纳并发布 `history.open`/分页之后确认完成，被拒绝的页不完成且只进入 partial，重试需等待后续滚动/fill 触发；V2 只有非 Seek/局部窗口到达历史起点（`beforeCursor=null`、`gaps` 为空且 `afterCursor=null`）才算完整，首屏有更早分页时只进入 partial 并允许可纠正的临时 pin，不能判定为无可见用户历史（空历史与无可见用户消息同理）：有判定时由非渲染同步路径按首个可见普通用户消息（普通用户消息为 Chat，`[Q…]` 或孤立 `[replay:…]` 为 Quest）推断并固定、补写标记；确无判定时解除等待：恢复期间已受理的首个请求在身份匹配当前 `(session, epoch)` 且会话未权威时先记入 `pending_request`，此时以其实测 wire 模式权威固定并补写标记；尚无已受理请求则保持未判定、沿用启动 beta，待首个经受理请求固定。若历史推断出可见用户消息模式，则历史优先并丢弃 `pending_request`；已有 provisional（超时/partial）仍按既有规则处理，不被 `pending_request` 覆盖。启动恢复的 3 秒超时只解除界面等待，不代表历史权威为空：迟到的历史仍会推断、固定、补写标记并触发界面重渲染；超时窗口内被受理的请求先按实际 wire 临时固定（可先写标记），迟到历史到达后以其推断结果纠正模式并重写标记，历史始终不到时该临时固定继续生效。临时 pin 会立即写 marker；若进程在迟到历史纠正前退出，该临时 marker 会在下次启动被当作权威读取（已知残余风险）。待到达期间首个请求的 wire 仍可能使用临时 beta，历史到达后会话模式会纠正，但已发请求的 wire 不改。因此切换 beta 后恢复旧 Chat 仍按 Chat 显示与发送，旧 Quest 仍保持 Quest 界面与信封。点击顶部「Chat」或「Quest」只是同一会话的视图切换，不改变会话模式。标记不跨设备同步；升级前创建的混合会话按首个可见用户消息归类。要得到新的普通 Chat 会话，可在 `/config` 关闭 `quest-mode` 或将其删除/设为 `false`，重启客户端后新建会话；已有 Quest 会话不受影响。

服务端只在 `session/new` 接收并冻结 `_meta["peri.instructions"]`（按当时的启动 beta 在 `prompts/tui.md` 后追加 `prompts/quest.md`）；`session/resume` 不补注入，首次 prompt 也不能改写服务端指令。因此会话模式不在首次请求时改指令，而由客户端在请求被确认受理后按实际生成的信封固定并写入本地标记（恢复历史尚未权威到达时不固定也不落盘，仅保留 `pending_request` 待历史确认无用户消息后再固定；启动等待超时后可按实际 wire 临时固定，迟到历史到达时纠正并重写标记），再让 UI 与信封跟随该模式：恢复旧会话后提示词仍是创建时冻结的版本，修改 `prompts/quest.md` 也只影响之后新建的会话。

点击顶部「Chat」可查看同一会话的原始消息、标记和工具记录。点击「Quest」切回任务列表或阅读位置。切到 Chat 会取消当前回复目标；筛选和阅读位置保留，未发出的追问作为该任务的暂存草稿保留，底部输入框恢复新任务草稿。在 Quest 会话中，从 Chat 提交普通消息也会创建 Quest。

## 使用

没有回复目标时，在底部输入问题并按 Enter 创建任务。任务按创建顺序排列，默认展开最新一项。提交被接收后，输入框自动绑定到这个新 Quest：上边框显示「回复 · 原问题」，占位符变为「输入回复…」，之后按 Enter 作为同一 Quest 的追问发送；新任务行尚未到达列表时保持绑定。被阻断、拒绝、队列满或通道断开等未成功提交不会建立绑定，输入框保持新任务状态。新建成功时还没有回答，引用只包含原问，不写入 `> Peri:` 答复行；之后回答到达也不会自动改写已绑定的引用。点击另一项的标题时，原项收起，所选项直接显示完整原问、历次追问和全部回答。再次点击标题可收起；展开、折叠、切换筛选等浏览操作不清除仍可见的回复目标。只有没有回复目标时提交新任务才会回到「全部」并跟随最新一项。

标题使用整行的用户消息底色。收起时，原问最多显示两行，窄屏下按钮移到下一行。展开后正文沿用 Chat 的边线、缩进、留白、Markdown 样式和既有转场规则，每两个相邻回复（包括追问后的回复）之间有一条无标签横线。相邻渲染帖子（Answer → Answer、Answer → FollowUp、FollowUp → Answer 等）之间的无标签回复分隔线对转场透明，`├` 接续上一帖结束所在的轨道：上一帖是短回复（过程区）时画在过程区基准列，其余画在文本区基准列；包括短 Answer → FollowUp 在内，分隔线不因下一帖是追问而退回文本区列，下一帖的既有转场台阶留在其自身首行，从分隔线所在列接住并转到自身的起始轨道。带标签分隔线不参与透明判定，仍由既有转场台阶在分隔线处连接文本区基准列。该透明与列对齐判定由 Chat 与 Quest 共用，Chat 的回复间无标签分隔线同样按上一帖结束轨道对齐，常规轮次与 turn 边界保持原有布局。无标签横线直接以 `─` 铺满可用宽度，窄屏不截成省略号。标题下与末条后不加。相邻两个可见任务之间恰好保留一行分隔空行：没有点击目标、任务归属或用户底色，使用默认底色；首个任务之前、末个任务之后、单个任务和空列表都不添加。展开、折叠、窄屏控制行换行、筛选、归档以及历史分页或流式追加沿用同一规则，任务内回复分隔线不受影响。空行参与阅读位置锚定：视口顶行停在空行时，前一任务增长仍保持该空行与后一任务标题的位置。隐藏路由 ID 和作者列。整个列表共用一个滚动区域，长回答不限制行数，滚动时标题固定在顶部。手动滚动可以停止跟随。

点击「回复」后，同一个底部输入框的上边框显示「回复 · 原问题」。新建任务成功后的自动绑定与点击「回复」共用这一输入框状态；原来的新任务草稿暂存起来。追问沿用原有的换行、粘贴、附件、历史、@、命令和插件入口。按 Enter 发送成功后，回复目标保持不变：上边框仍显示「回复 · 原问题」，编辑区清空，列表跟随该任务的新回答，再次输入并按 Enter 仍发送到同一任务并携带引用。引用取自开始回复（或新建绑定）时的原问和当时最近一条可见回答，发送成功后不自动刷新，只随请求发送，界面不再复述。回复目标和暂存草稿只保存在当前进程内，不写入会话历史或 ACP Host，重启或会话边界后清空。

按 Esc（输入区有焦点时）或点击输入框上边框的「× 取消」会取消回复目标（包括新建任务后的自动绑定），保留未发的追问并恢复新任务草稿；新任务草稿为空时编辑区保持为空。取消后上边框恢复普通新任务状态，占位符回到「新建 Quest」，下一次 Enter 创建新 Quest 而不是追问。提交成功后仍可用同样方式取消；已发送的追问不会随草稿恢复，之后输入按新任务发送。切换任务后，点「继续回复」也能找回该任务的草稿，恢复时保留原引用；点击另一任务的「回复」会切换目标。折叠、展开、切换筛选等浏览操作不会清除仍可见的回复目标；切到 Chat、会话切换/新建/恢复等会话边界、归档目标、在「已星标」下取消目标星标，以及目标被 rewind/删除、被筛选排除或离开已加载历史窗口时，回复目标会被取消。各草稿单独保存编辑历史、光标、附件和插件选择，只在当前进程内保留，重启后自然清空。

标签栏与任务列表之间保留一行空白间距。Quest 不显示工具汇总，完整工具记录可在 Chat 中查看。Quest tab 运行中在任务区底部（输入区上方）固定显示一行 loading 状态条，仅在 `ACP_STATE.is_loading` 为真时出现：从快照尾部向前扫描当前 turn（遇到最近一条用户消息即停，旧历史残留的 running 工具或子 Agent 不参与），当前 turn 内有运行中的工具卡（含折叠组与子 Agent 内；子 Agent 自身 running 且无嵌套工具时显示其名称）时显示 `执行工具 · <工具名>`，有流式回答段（含运行中的 reasoning）时显示 `正在生成回复…`，否则显示 `思考中…`；扫描结果按 `snapshot.generation` 缓存，spinner 随现有重绘节拍动画，窄屏按可用宽度截断。footer 与任务列表共享视口高度，极小窗口在显示 footer 时仍保留工具栏；`TurnDone`、`TurnInterrupted`、`TurnSuspended` 等结束 loading 后整行消失并恢复列表高度；不显示历史工具列表、工具汇总、耗时、总结或 idle 占位。排队输入不改变 loading，已排队任务仍显示「等待中」。切到 Chat tab 时仍由 Chat 的 MessageArea footer 显示完整状态与工具记录。

点击星形标记重点任务，在顶部「已星标」筛选查看。点击「归档」会从「全部」与「已星标」隐藏，后续回复不会自动取消归档。进入「已归档」可浏览历史或恢复，恢复后保留原星标。归档只影响这一条 Quest 的展示，执行仍可继续。整个会话的归档仍由原来的会话浏览器管理。

星标和归档按本地用户及会话保存，位置为 `~/.peri/quest-marks/<会话 ID 的 SHA-256>.json`。文件仅含 Quest ID 和两个布尔值。筛选范围限于当前加载的历史窗口，滚到顶部继续向前加载；恢复会话时若当前窗口只有回答而没有可解析的 `[Q…]` 原问，Quest 会自动向前补页直到找到任务根或页游标耗尽，同一窗口最多自动补 `MAX_EMPTY_VIEW_FILL_PAGES`（4）页，会话切换或窗口重置时计数清零，达到上限后保留当前空视图，仍可手动滚到顶部继续加载。没有跨设备同步。历史中只剩系统占位的超大消息无法分组。纯图片任务在缺少附件元数据时显示「暂无可显示的文字」。

## 数据流

- `SessionColumn` 按当前会话模式（首个请求被消费者确认受理后固定，或恢复时从标记/历史推断）在 `QuestArea` 与 `MessageArea` 之间选择；`QUEST_MODE` 启动 beta 只是新会话默认值。两者消费同一个 ACP 快照，保留原有输入队列、底部任务区、权限弹窗和 AskUser 面板。
- 普通用户输入由客户端写入 `[Q…] 正文`，每次新建都分配独立的 Quest ID。同一 Quest 内每条追问复用该 ID，附带单行原问和可选的 Peri 答复引用。原始草稿、附件和投递用的 input ID 保持独立。新建提交被接收后，输入框立即绑定到刚生成的同一 Quest ID（尚无回答时引用不带答复）；投递被本地拒绝、退回或回滚时释放该绑定并恢复新任务状态。
- 运行中提交沿用 Chat 的 steer，队列显示「等待中」。任务交付后由已有用户消息生成 Quest。
- 主 Agent 消息必须以 `[replay:Q…]` 开头。一次输出可以包含多条回答，后续回答的标记须在行首。行内标记和围栏代码块中的示例保留为正文。前缀不完整、无标记、未知 ID、空回复都不显示。前缀齐全即按现有流式节奏显示正文。
- Star 和 Archive 均为本地视图操作。不会向模型发消息、停止运行、修改会话历史或创建新 Thread。模型仍共享各项任务的上下文，若模型输出了另一个已存在的 ID，视图会按该 ID 分组。
- 新建和追问共用 InputArea 的编辑器和提交流程。新建成功后的目标绑定、Esc/「× 取消」回到新任务输入共用现有输入框状态与取消路径；新任务行到达前保持临时绑定，行被观察到后仍按原有规则在目标消失时硬取消。新建提交会先把「已星标/已归档」筛选切回「全部」并跟随最新项，再判定新任务行是否可见；重置后仍被归档等标记隐藏时立即取消。图片附件显示数量，纯图片新建的绑定引用与列表共用同一附件数量文案（追问的引用线也携带该文案），富文本中的图表和 GenUI 暂以只读形式展示。需要完整工具记录时可回到 Chat。

## 默认指令与 multitask

`session/new` 在交互模式下且启动 beta 开启时，把 `prompts/quest.md` 追加在 `prompts/tui.md` 后经 `_meta["peri.instructions"]` 发送并随会话冻结；`session/resume` 不补注入，因此修改 `quest.md` 只影响之后新建的会话。`quest.md` 保留 `## Quest mode` 标记协议，并追加 `## Task handling`：需要项目工作的 Quest 视为独立交付，开始前用 `DiscoverSkillsTool` 与 `SkillTool("multitask")` 加载并遵守 `multitask` skill，不等待 `/multitask` 命令；Skill 不可用时使用最小 fallback（先为每个独立结果用 `TodoWrite` 记录精简契约，派发给 `Agent` 或 `Workflow`，按 Quest ID 追踪并在回答前核对证据）；纯问答可直接回答，同一 Quest ID 的追问延续原任务，同一 turn 内多个 Quest 按各自 ID 与记录处理、不合并回答。Skill 加载失败不改变 `[replay:Q…]` 标记协议。

对齐 `multitask` 的部分：独立结果先记录契约再派发；项目工作优先经 `Agent`/`Workflow` 派发并由 Main 协调、核对证据；按 Quest ID 维护各自记录与状态；证据不足时说明缺口而不是把启动或收到当作完成；只对需要项目工作的 Quest 要求执行这些步骤。刻意不对齐的部分：Quest 的 `[replay:Q…]` 前缀、列首与多回复格式优先，任何 skill 规则不得改变标记格式；Quest 是会话级模式，不采用「直到用户显式退出」的技能激活语义；不把所有问题都要求委派；不复制 `multitask/SKILL.md` 的长篇角色、资源与验证策略，正文仍以该 skill 为单一权威；不要求用户手动触发 `/multitask`。`13_skills`、技能目录摘要与工具描述同样默认要求主动使用技能：在非平凡任务前按描述匹配、再用 `SkillTool` 加载并遵守，不等待用户输入 `/skill-name`，`/skill-name` 是次要入口。`13_skills` 段落、摘要、discovery 协议与冻结摘要重渲染按有效 `SkillToolAccess` 选择并只引用实际装配的工具：Full 同时提 `DiscoverSkillsTool` 与 `SkillTool`，LoadOnly 只提 `SkillTool`，DiscoverOnly 只提 `DiscoverSkillsTool` 且不要求加载正文，None 不发摘要与引导；两个技能工具的 description / prompt_declaration 不互相点名。Quest 的 fallback 只在该 skill 不可用或加载失败时使用。

## 试用检查

1. 连续新建两个问题，分别询问两种导出格式、两个启动性能指标。等待两个回答，展开第一项，点击「回复」，在底部输入「第二个，举个例子」。核对引用与返回位置。
2. 在底部留一份新任务草稿，分别在两项中输入追问后取消。逐项点击「继续回复」，检查三份草稿互不覆盖。折叠后接收新回复，检查未读数。
3. 星标第一项并归档。在「全部」与「已星标」中确认隐藏。重启并恢复原会话，从「已归档」恢复，确认星标仍在。
4. 用默认 Chat 启动新会话，对照输入、流式回复和命令，确认不自动加前缀。
5. 在 Quest 会话发起需要工具的项目任务：思考与工具调用期间检查 Quest tab 底部出现单行 loading（`思考中…`、`执行工具 · <工具名>` 或 `正在生成回复…`），不出现工具汇总、最近工具列表或总结；turn 结束、中断或挂起后 loading 行消失且列表高度恢复。切到 Chat tab 确认仍显示完整 footer 与工具折叠记录。该行为由组件测试 `kit/message_area/quest/loading_test.rs` 覆盖，终端画面可人工观察；Linux PTY `--tools` 只检查无工具汇总，不依赖中途帧。
6. 在同一 Quest 会话提交两个都需要项目工作的问题（或让一个 turn 交付两项）：核对模型先加载并遵守 `multitask`，每个独立结果先记录契约、经 `Agent`/`Workflow` 派发，最终按各自 Quest ID 分别回复 `[replay:…]`，不把两个 ID 的答案合并；证据不足时说明缺口。纯问答不强行派发。模型是否遵循提示词与 skill 可用性无法自动化，概率只能人工或线上观察，PTY 的模拟模型不能证明。
7. 关闭 `quest-mode` 新建 Chat 会话并发送普通消息，再开启 beta 重启并恢复该会话：界面仍为 Chat，发送消息不带 `[Q…]`。开启 beta 新建 Quest 会话，再关闭 beta 重启恢复：仍显示 Quest 且发送带 `[Q…]`，但冻结的 `peri.instructions` 保持创建时内容。模式固定（consumer 确认受理后）、标记读写与表面选择由 `kit/quest/session_test.rs`、`kit/input_area/quest_submit_test.rs`、`kit/submit_consumer_test/quest_mode.rs` 与 `kit/steer_consumer_quest_test.rs` 覆盖，跨重启的完整恢复需人工观察或在 Linux PTY 环境验证。

本地定向回归可运行 `mise run cargo -- test --locked -p peri-tui --lib -- quest`、`mise run cargo -- test --locked -p peri-tui --lib -- input_area`、`mise run cargo -- test --locked -p peri-tui --lib -- session_boundary` 与 `mise run cargo -- test --locked -p peri-tui --lib -- acp_client::client::session::instructions`。默认关闭时不改变 Chat 行为。

### 复现终端截图

Linux 下先安装 `pyte==0.8.2`。保存 PNG 还需要 Pillow、DejaVu 和 Noto Sans CJK 字体。执行第一条命令后，将日志中 `Executable` 后括号里的测试程序路径作为第二条命令的第一个参数。

```bash
mise run cargo -- test --locked -p peri-tui --lib --no-run
python3 scripts/test-quest-pty.py "target/debug/deps/peri_tui-<hash>" target/quest-pty
python3 scripts/test-quest-pty.py --queue "target/debug/deps/peri_tui-<hash>" target/quest-queue-pty
python3 scripts/test-quest-pty.py --tools "target/debug/deps/peri_tui-<hash>" target/quest-tools-pty
python3 scripts/test-quest-pty.py --long "target/debug/deps/peri_tui-<hash>" target/quest-long-pty
python3 scripts/test-quest-pty.py --stack "target/debug/deps/peri_tui-<hash>" target/quest-stack-pty
```

脚本在临时 HOME 中启动完整 AppShell，向 Linux 伪终端发送按键和鼠标事件。默认用例中，测试替身接收真实提交，检查追问的 ID 和引用，并向 ACP 事件处理器输入固定分片。脚本检查终端画面并保留 ANSI 原始输出、文本和逐格样式。该测试不连接模型，也不验证模型遵循标记的概率。

`--queue` 使用 Python 3.11 以上版本，在临时工作目录中启动真实 ACP Host 和仅监听本机的模拟模型。空闲用例先输入第二项草稿，转到第一项追问，验证命令和文件补全菜单优先响应 Esc，取消后继续追问并发送；提交后确认回复目标仍保留、编辑区已清空，再点击取消恢复第二项草稿并提交。运行中用例通过真实 Glob 调用触发 steer，分片返回两项回答，检查等待、归组和 Chat 往返。脚本只验证输入投递与渲染，无法衡量线上模型遵循标记的概率。

`--tools` 同样使用真实 ACP Host 和本地模拟模型。分批执行 23 次只读调用，检查 Quest 标签栏下方保留空行且不显示工具汇总，同时核对 Chat 中仍保留工具折叠组（如 Glob、Grep），覆盖筛选、任务切换与 38 列窄屏。

`--long` 分别在 Chat 和 Quest 中载入同一段对话，含四次追问和六条回答，其中两条回答连续出现。脚本在展开的任务中对比长段落、表格和代码块的正文单元格与样式，再发送第五次追问，不按跳转键检查第七条回答是否自动进入视口。还会检查 Quest 的标题、星标和折叠，并在两种模式下将窗口从 96 列缩到 54 列。截图按相同序号存入 `chat/` 和 `quest/`。最后一帧 `10-full` 将终端调到 96 列、120 行，直接截取全部七条回答；任务之间的空行位于正文对照范围之外。

`--stack` 一次载入五个长短不一的任务，检查任务间空行、同一时间只展开一项、标题和正文底色、长文滚动、切换任务、底部追问和窄屏折叠。
