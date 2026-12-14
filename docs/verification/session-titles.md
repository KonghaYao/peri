# 会话标题验收

基线 `cb24f882ed2801d54f5c93c6499332a43b024d6b`，2026-12-01。以下回归使用独立工作区。SQLite 和 PostgreSQL 使用真实数据库。ACP 集成使用本地模型协议替身，它覆盖用户投递到列表、人工改名和通知时序。标题措辞另用本地真实模型抽样评读。

| 行为 | 可复验入口 |
| --- | --- |
| 长日志的首尾截取、纯附件与客套语、语言和工单号、计划与执行、格式上限 | `-p peri-agent --lib session::title` |
| 预测继续输出输入建议、标签和摘要，旧改名动作不再进入界面或存储 | `-p peri-agent --lib prediction`、`-p peri-acp-types --lib prediction` |
| ACP 直接提交和 TUI 队列投递都能起名，列表和通知一致，只调用一次。人工改名后返回的生成结果被丢弃。 | `-p peri-acp --lib session_title` |
| 手工改名的协议和错误返回 | `-p peri-acp --lib rename` |
| SQLite 会话存储、消息追加与重开、条件写入和手工名字优先 | `-p peri-resources --test session_resources_contract` |
| PostgreSQL 16.4 队列提交、条件写入、第二次生成及手工改名后的写入均被拒绝 | `-p peri-resources --lib receive_classifies_from_batch_counts -- --ignored`，使用独立的 `PERI_TEST_POSTGRES_URL` |
| 模型错误/超时/非 EndTurn（`InvalidResponse`）/parse 拒绝/槽位取消/seed 拒绝写入确定性兜底；兜底后第二次 LLM 成功仅按值升级，手工改名及改名取消均不被覆盖；fallback 提交后标志未置位窗口内并发有效 seed 不会被跳过（`generation_waits_for_fallback_publication_before_checking_replaceability`）；重复文本不重复调用 | `-p peri-acp --lib session_title` |
| 带参数与嵌套斜杠命令不进入生成；三反引号与单反引号包裹的 JSON 可解析且标题内反引号仍拒绝；兜底标题规范化、非空与长度截断 | `-p peri-agent --lib session::title` |
| idle-suspended 注入的输入仍进入同一命名入口 | `-p peri-acp --lib idle_suspended_input` |
| SQLite 条件写入与兜底按值升级，已手工命名时升级被拒绝 | `-p peri-resources --test session_resources_contract` |

表中参数接在 `./scripts/cargo-rmcp-patched.sh test --locked` 后。客户端和 Swarm 测试目标的类型检查使用 `./scripts/cargo-rmcp-patched.sh check --locked -p peri-tui -p peri-swarm --tests`。Swarm 的模拟模型按独立指令区分交互与后台请求，原有消息、投递和建会话用例按职责拆到 `tests/it/actor_runtime/`。

2026-12-01 基线记录的存储单测 623 项通过 / 116 项忽略与 4 项会话标题 Host 用例是旧提交结果，不代表当前数量。2026-12-14 路线 B 在独立 worktree 复验：`session::title` 6 项、`session_title` 20 项（含取消路径、反引号 JSON、`stop_reason != EndTurn` 与 fallback 提交竞态回归）、`rename` 6 项、`idle_suspended_input` 1 项、`session_resources_contract` 7 项均通过；`./scripts/check-changed.sh` 在 clean worktree 无 diff 时会按脚本设计跳过 cargo check，随后以 `CHANGED_DIFF_FILES` 注入分支改动文件运行受影响 crate 闭包检查并通过；格式与受影响 crate 的 clippy 通过。PostgreSQL 条件写入 ignored 用例本次未启用（缺少独立的 `PERI_TEST_POSTGRES_URL`）。

## 标题文字评读

使用 Qwen2.5-1.5B-Instruct Q4_K_M 和 llama.cpp b12887，温度 0，seed 42。输入、提示词构造、协议解析和补充工单号走本补丁的 Rust 实现。每条输入取第一次输出。32 条中英文构造样例里，25 条有明确任务，24 条得到标题。7 条问候或指代不明的样例全部留空。最后 6 条在定稿后首次运行，按任务、动作和辨识细节评读，5 条通过。模型把“重连后重复投递”写成了泛化的 webhook 去重。没有测量线上模型效果或用户找回会话的成功率。

## 确定性兜底（2026-12-14 路线 B）

异步 LLM 标题保留 2 次机会且不阻塞用户输入。仅当冻结策略启用 `SessionTitle`、会话非 hidden、宿主未 shutdown、元数据可读写且写入成功时，模型错误、超时、非 EndTurn 响应（`InvalidResponse`）、parse 拒绝、槽位取消或首条输入被 seed 拒绝才会用首条用户消息规范化并截断到 48 字符内的非空文本写入兜底标题；问候与斜杠命令也有非空标题，纯附件或无文本输入兜底为 `新会话`。`SessionTitle=false`、shutdown 中断、元数据读取或写入失败、worker spawn 失败等情况可保持空标题。存量 NULL 标题不回填。

兜底标题只在会话尚无标题时写入。后续 LLM 尝试成功时，仅当当前标题仍等于该会话自身写入的兜底值才按值条件升级；手工改名始终优先，元数据可替换性与兜底提交共用 `publication` 锁，避免提交后标志未置位的窗口误判为不可升级。`SessionTitle=false` 同时关闭自动生成与兜底写入。hidden 子会话不写入；标题生成失败与兜底日志只含 `session_id`、`attempt` 与失败分类，不记录正文。

解析前剥离三反引号 markdown json 代码围栏与单反引号包裹的 JSON（允许首尾空白）；只剥外层一对反引号，标题内的反引号仍被拒绝，标题内容校验没有放宽。

槽位取消（`stop.cancelled`，含会话脱离、rewind 与 `session/rename` 的在途取消）同样经 `publication` 锁与 `set_title_if_absent` 写入兜底；`session/rename` 在持有同一把锁时先提交手工标题再取消槽位，因此取消路径随后看到已有标题会放弃，不覆盖手工改名。宿主 shutdown（`shutdown.cancelled`）只记录 `session_id`、`attempt`、`failure=shutdown` 并退出，不等待兜底写入，不阻塞进程收尾，可保持空标题。
