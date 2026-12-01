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

表中参数接在 `./scripts/cargo-rmcp-patched.sh test --locked` 后。客户端和 Swarm 测试目标的类型检查使用 `./scripts/cargo-rmcp-patched.sh check --locked -p peri-tui -p peri-swarm --tests`。Swarm 的模拟模型按独立指令区分交互与后台请求，原有消息、投递和建会话用例按职责拆到 `tests/it/actor_runtime/`。

本次运行中，存储单元测试默认启用的 623 项全部通过，另有 116 项默认忽略。上表列出的 PostgreSQL 条件写入用例单独启用并通过。7 项存储集成契约、4 项会话标题 Host 用例和 7 项按 rename 筛选的用例均通过，后两组包含同一项改名竞态测试。TUI 与 Swarm 的测试目标均通过类型检查。

## 标题文字评读

使用 Qwen2.5-1.5B-Instruct Q4_K_M 和 llama.cpp b12887，温度 0，seed 42。输入、提示词构造、协议解析和补充工单号走本补丁的 Rust 实现。每条输入取第一次输出。32 条中英文构造样例里，25 条有明确任务，24 条得到标题。7 条问候或指代不明的样例全部留空。最后 6 条在定稿后首次运行，按任务、动作和辨识细节评读，5 条通过。模型把“重连后重复投递”写成了泛化的 webhook 去重。没有测量线上模型效果或用户找回会话的成功率。
