# 用 Lean 检查 Peri 的架构边界

本页说明证明的适用范围，架构以 [总体架构](../../docs/design/01-architecture.md) 和 [跨模块契约](../../docs/standards/architecture-contracts.md) 为准。模型对照 Peri `e3ad0c1`。从 [Turn.lean](Peri/Turn.lean) 看一次请求，从 [Peri.lean](Peri.lean) 看完整证明入口。

**两类证据的强度不同。** 工作区声明图从 Cargo 提取，Lean 在这张具体图上证明路径性质。运行时部分手工抽象 Rust 的交接与状态转换，证明覆盖符合这些规则的任意有限轨迹。Rust 分支、锁、数据库事务、远端服务与模型输出仍需独立验收。

## 一次请求

以 Swarm 的 `_peri/turn` 新执行为例。Mini 查本地目录，Cluster 经 Rivet，两者按逻辑 ID 进入会话执行者，由根绑定选中 ACP 会话。TUI 从 ACP transport 进入同一后半段。Host 交出上下文，Controller 通过 Runtime 查到 PromptHandle，再进入 Agent。

[调度与共享运行时](../../docs/design/65-swarm-session-scheduling.md)有个容易误读的结论。两种部署复用执行代码，在相同输入和已确认的历史变更下，`routed_context` 给出相同的有效上下文来源。但即使两个目录都列出内置 Read，Cluster 的部署策略仍会移除它。`cluster_closed` 证明任意一批调用中，所有准入目标都符合冻结上限，且不依赖被关闭的本地来源。这个结论假设宿主正确识别来源，见[模式装配](../../peri-swarm/src/actor/runtime/capabilities.rs)与[冻结策略裁剪](../../peri-acp/src/host/assemble/capability_policy.rs)。

## 代码模块

| 证明入口 | 结论与边界 | 对照位置 |
| --- | --- | --- |
| [Workspace](Peri/Modules/Workspace.lean) · [Dependencies](Peri/Modules/Dependencies.lean) | `acyclic` 逐边验证高度下降，再归纳到任意长路径。`kernel_closed` 检查 Agent 及其依赖的闭包。`runtime_port` 和 `swarm_via_acp` 分别检查 Runtime 经 ACP Types、Swarm 到 Agent 必经 ACP。 | [Cargo](../../Cargo.toml) · [生成器](scripts/workspace.py) · [源码分层检查](../../scripts/check-layer-imports.sh) |
| [Routing](Peri/Modules/Routing.lean) | `route_iff` 从相邻交接规则推出整条路径和目标会话，反向构造合法轨迹。`unbound_blocked` 排除缺少根绑定的执行。只覆盖成功注册和查找本轮句柄的路径，省略软注入、取消与历史查询。 | [TUI](../../peri-tui/src/acp_client/client/requests.rs) · [Swarm](../../peri-swarm/src/actor/runtime.rs) · [Host](../../peri-acp/src/host/prompt/prompt_turn.rs) · [Controller](../../peri-controller/src/controller.rs) · [Runtime](../../peri-runtime/src/runtime.rs) · [PromptHandle](../../peri-acp/src/host/prompt_handle.rs) |

该基线包含 31 个工作区成员和 112 条非 dev 本地依赖边。独立的 [rs-board](../../docs/design/35-coordinator-board.md) 由宿主以 stdio MCP 连接，工作区图里不再包含内嵌 Board crate。

实际声明图有 `tui → middlewares → agent` 这条路径，见 `tui_assembly`。依赖某个 crate 不代表交互时直接驱动它。路由模型另外验证 [ARC-BOUNDARY-001](../../docs/standards/architecture-contracts.md#arc-boundary-001)，直接从 TUI 跳到 Agent 或绕开 Controller 的轨迹都被拒绝。

## Agent Harness 的上下文和资源

| 证明入口 | 保证 | 前提与源码 |
| --- | --- | --- |
| [Context](Peri/Harness/Context.lean) | `history`、`frozen`、`linked_history` 保持持久原文、顺序、继承区和摘要引用。`micro_projected` 核对计划命中和旧投影保留，`compaction_residency` 核对热态保留的 System 条目。`replay` 证明热态收缩后重建的有效条目与冷读一致。 | [Transcript](../../peri-agent/src/session/transcript/message_transcript.rs) · [压缩](../../docs/design/18-context-compaction.md)。假定 ID 唯一、输入已准入，只计确认提交的追加、Micro 和同步 Full。跳过压缩对应零步。截断摘要而保留旧标记的反例解释了 rewind 需要另证。 |
| [AsyncCompact](Peri/Harness/AsyncCompact.lean) | `invisible`、`cancelled` 证明占位和取消不改变有效视图。`reject_stale`、`reject_rewrite`、`reject_blank` 和 `single_use` 排除失配、旧前缀、空白摘要及重复激活。`links_after_publish` 保持替代链接有效。 | [后台任务](../../peri-agent/src/agent/stages/compact/pending.rs) · [原位写入](../../peri-resources/src/sessions/sqlite_store/session_data/compact_slot.rs)。从已准入的单任务开始，假定快照无受保护结果或暂存消息、工具交换闭合、回放边界合法、ID 唯一且代次不回绕。 |
| [Ownership](Peri/Harness/Ownership.lean) | `request_consistent` 将冷读等价扩展到任意次正文移交、归还、失活与重载。`reload_before_use` 禁止把不确定的热态直接交给执行器。 | [持有权](../../peri-acp/src/host/ownership.rs) · [装载屏障](../../peri-acp/src/host/prompt/effective_context.rs)。用类型表达一个逻辑持有者。失活时允许任意最终存储内容，恢复前须能成功重读。 |
| [Loop](Peri/Harness/Loop.lean) | `batch_authorized` 确保 Act 中每个准入目标都来自本次 Reason 的绑定，调用完整且 ID 非空、在本批完整调用中唯一，符合冻结策略、派生限制、可见性及目标审批。任意穿插的目录发布都不能改变本批绑定。 | [工具目录](../../peri-agent/src/session/tool_catalog.rs) · [RCRA](../../peri-agent/src/agent/stages/react_loop.rs) · [调用 ID](../../peri-agent/src/agent/stages/tool_dispatch/tool_dispatcher.rs) · [目标解析](../../peri-agent/src/tools/invocation.rs)。模型使用规范目标与外部提供的审批结果，止于执行准入。 |
| [Mailbox](Peri/Harness/Mailbox.lean) | `survives` 证明未确认的结果经过多轮接纳与 Full 后仍受保护。`valid_iff` 允许跳过已结清的 ID。`stale_preserves_all` 排除过期回执引发的部分确认。 | [Reason](../../peri-agent/src/agent/stages/reason.rs) · [回执](../../peri-agent/src/session/async_result_mailbox.rs)。使用同一进程内已入历史的 delivery ID、实际投影、在途身份与响应提交证据。 |
| [Resources](Peri/Harness/Resources.lean) | `release_iff` 要求当前票据结算、收到停止确认且没有待投递和取消清理责任。`stale_inert` 排除旧票据干扰。`trim_longest` 证明 FIFO 淘汰保留符合条数和字节预算的最长后缀。 | [注册表](../../peri-agent/src/agent/async_tasks/registration.rs) · [展示窗口](../../peri-agent/src/agent/async_tasks/task_projection.rs)。限已启动、使用 Kill 句柄的 Shell，假设票据唯一、记账准确且无溢出。未证明最终回收、进程实际退出或 RSS 上限。 |

在[异步压缩](sources/Peri.md)的成功路径上，`publish` 与 `next_request` 将原位激活归约为在快照上同步 Full，随后按序追加任意多批新消息，最后追加发布时采样的可选硬记忆。`active_order` 刻画自有区的有效顺序，旧普通摘要不会重放。`memory_after_tail` 给出提前插入硬记忆时顺序不同的反例。证明只涉及已确认事务的抽象消息和标记，未验证 SQLite 原子性、崩溃恢复或硬记忆投影。`Context.history` 的原文不变性不能直接用于被填入正文的空行，`request_consistent` 和 `routed_context` 也未纳入在途任务。

后台任务注册票据表示生产者结算资格。Mailbox 回执表示哪些结果已进入有效模型请求。即使任务注册已经释放，遗漏投影的结果仍可能需要后续请求处理。两种身份不可互换。

## 复验和维护

以下命令都在 `side-projects/harness-lean` 目录运行。使用仓库 [Rust 工具链](../../rust-toolchain.toml) 中的 Cargo、Python 3.9+ 和 [lean-toolchain](lean-toolchain) 指定的 Lean 与 Lake。Lean 部分只依赖随工具链发布的库。运行 [`./check.sh`](check.sh) 执行项目检查。

1. [离线测试](scripts/test_workspace.py)用临时 Cargo 工作区检查别名、自动成员、条件与构建依赖、dev 排除、Lean 名称冲突及清单漂移。
2. `python3 scripts/workspace.py` 从 `cargo metadata --no-deps --locked --offline` 读取工作区内部的本地依赖，合并所有目标与可选声明，去重并排除 dev。此图不代表某次构建实际开启的功能组合。单独核对声明图无需安装 Lean。
3. `lake build` 检查导入的证明与示例，警告按错误处理。`./check.sh` 在构建后再次执行 `#audit_peri`，即使 Lake 命中缓存也会检查 `Peri/` 下每个文件是否已导入。审计覆盖导入的 Peri 模块中所有非 `unsafe` 声明，包括入口和未被引用的私有定理。拒绝自设公理，只允许依赖 `propext`、`Quot.sound` 和 `Classical.choice`。单跑 Lake 不会重读 Cargo 清单。
4. 单独运行 `python3 scripts/test_audit.py`，在临时副本中验证遗漏导入、未引用的公理、`sorry` 与 `native_decide` 会触发失败。匿名 `example` 不会保留在模块环境中，回归示例统一写为具名 `private theorem`，便于审计。

工作区边变化时，运行 `python3 scripts/workspace.py --write`，检查生成差异后重跑完整验证。若出现新的跨层路径，先核对设计与源码。改变运行期行为时需人工同步相应转换规则和反例，Cargo 图不能发现这类变化。新增证明文件在 [Peri.lean](Peri.lean) 显式导入。
