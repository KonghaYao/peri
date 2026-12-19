# 用 Lean 检查 Peri 的架构边界

依据 [总体架构](../design/01-architecture.md) 和 [跨模块契约](../standards/architecture-contracts.md)，对照基线 `9e8dfd17`。从 [Turn.lean](../../formal/Peri/Turn.lean) 看一次请求，从 [Peri.lean](../../formal/Peri.lean) 看完整证明入口。

**两类证据的强度不同。** 工作区声明图从 Cargo 提取，Lean 在这张具体图上证明路径性质。运行时部分手工抽象 Rust 的交接与状态转换，证明覆盖符合这些规则的任意有限轨迹。Rust 分支、锁、数据库事务、远端服务与模型输出仍需独立验收。

## 一次请求

以 Swarm 的 `_peri/turn` 新执行为例。Mini 查本地目录，Cluster 经 Rivet，两者按逻辑 ID 进入会话执行者，由根绑定选中 ACP 会话。TUI 从 ACP transport 进入同一后半段。Host 交出上下文，Controller 通过 Runtime 查到 PromptHandle，再进入 Agent。

[调度与共享运行时](../design/65-swarm-session-scheduling.md)有个容易误读的结论。两种部署复用执行代码，在相同输入和已确认的历史变更下，`routed_context` 给出相同的有效上下文来源。但即使两个目录都列出内置 Read，Cluster 的部署策略仍会移除它。`cluster_closed` 证明任意一批调用中，所有准入目标都符合冻结上限，且不依赖被关闭的本地来源。这个结论假设宿主正确识别来源，见[模式装配](../../peri-swarm/src/actor/runtime/capabilities.rs)与[冻结策略裁剪](../../peri-acp/src/host/assemble/capability_policy.rs)。

## 代码模块

| 证明入口 | 结论与边界 | 对照位置 |
| --- | --- | --- |
| [Workspace](../../formal/Peri/Modules/Workspace.lean) · [Dependencies](../../formal/Peri/Modules/Dependencies.lean) | `acyclic` 逐边验证高度下降，再归纳到任意长路径。`kernel_closed` 检查 Agent 及其依赖的闭包。`runtime_port` 和 `swarm_via_acp` 分别检查 Runtime 经 ACP Types、Swarm 到 Agent 必经 ACP。 | [Cargo](../../Cargo.toml) · [生成器](../../formal/scripts/workspace.py) · [源码分层检查](../../scripts/check-layer-imports.sh) |
| [Routing](../../formal/Peri/Modules/Routing.lean) | `route_iff` 从相邻交接规则推出整条路径和目标会话，反向构造合法轨迹。`unbound_blocked` 排除缺少根绑定的执行。只覆盖成功注册和查找本轮句柄的路径，省略软注入、取消与历史查询。 | [TUI](../../peri-tui/src/acp_client/client/requests.rs) · [Swarm](../../peri-swarm/src/actor/runtime.rs) · [Host](../../peri-acp/src/host/prompt/prompt_turn.rs) · [Controller](../../peri-controller/src/controller.rs) · [Runtime](../../peri-runtime/src/runtime.rs) · [PromptHandle](../../peri-acp/src/host/prompt_handle.rs) |

实际声明图有 `tui → middlewares → agent` 这条路径，见 `tui_assembly`。依赖某个 crate 不代表交互时直接驱动它。路由模型另外验证 [ARC-BOUNDARY-001](../standards/architecture-contracts.md#arc-boundary-001)，直接从 TUI 跳到 Agent 或绕开 Controller 的轨迹都被拒绝。

## Agent Harness 的上下文和资源

| 证明入口 | 保证 | 前提与源码 |
| --- | --- | --- |
| [Context](../../formal/Peri/Harness/Context.lean) | `history`、`frozen`、`linked_history` 保持持久原文、顺序、继承区和摘要引用。`replay` 证明热态收缩后重建的有效条目与冷读一致。 | [Transcript](../../peri-agent/src/session/transcript/message_transcript.rs) · [压缩](../design/18-context-compaction.md)。假定 ID 唯一、输入已准入，只计确认提交的追加、Micro 和 Full。跳过压缩对应零步。截断摘要而保留旧标记的反例解释了 rewind 需要另证。 |
| [Ownership](../../formal/Peri/Harness/Ownership.lean) | `request_consistent` 将冷读等价扩展到任意次正文移交、归还、失活与重载。`reload_before_use` 禁止把不确定的热态直接交给执行器。 | [持有权](../../peri-acp/src/host/ownership.rs) · [装载屏障](../../peri-acp/src/host/prompt/effective_context.rs)。用类型表达一个逻辑持有者。失活时允许任意最终存储内容，恢复前须能成功重读。 |
| [Loop](../../formal/Peri/Harness/Loop.lean) | `batch_authorized` 确保 Act 中每个准入目标都来自本次 Reason 的绑定，调用完整，符合冻结策略、派生限制、可见性及目标审批。任意穿插的目录发布都不能改变本批绑定。 | [工具目录](../../peri-agent/src/session/tool_catalog.rs) · [RCRA](../../peri-agent/src/agent/stages/react_loop.rs) · [目标解析](../../peri-agent/src/tools/invocation.rs)。模型使用规范目标与外部提供的审批结果，止于执行准入。 |
| [Mailbox](../../formal/Peri/Harness/Mailbox.lean) | `survives` 证明未确认的结果经过多轮接纳与 Full 后仍受保护。`stale_preserves_all` 排除过期回执引发的部分确认。 | [Reason](../../peri-agent/src/agent/stages/reason.rs) · [回执](../../peri-agent/src/session/async_result_mailbox.rs)。使用同一进程内已入历史的 delivery ID、实际投影、在途身份与响应提交证据。 |
| [Resources](../../formal/Peri/Harness/Resources.lean) | `release_iff` 要求当前票据结算、收到停止确认且没有待投递和取消清理责任。`stale_inert` 排除旧票据干扰。`trim_longest` 证明 FIFO 淘汰保留符合条数和字节预算的最长后缀。 | [注册表](../../peri-agent/src/agent/async_tasks/registration.rs) · [展示窗口](../../peri-agent/src/agent/async_tasks/task_projection.rs)。限已启动、使用 Kill 句柄的 Shell，假设票据唯一、记账准确且无溢出。未证明最终回收、进程实际退出或 RSS 上限。 |

后台任务注册票据表示生产者结算资格，Mailbox 回执表示哪些结果已进入有效模型请求。即使任务注册已经释放，遗漏投影的结果仍可能需要后续请求处理。两种身份不可互换。

## 复验和维护

在仓库根目录运行 `mise run check:formal`。需要项目 Cargo、Python 和 Elan 提供的 Lake，或直接使用 [lean-toolchain](../../formal/lean-toolchain) 指定版本的 Lean 与 Lake。Lean 部分只依赖随工具链发布的库。

1. [离线测试](../../formal/scripts/test_workspace.py)用临时 Cargo 工作区检查别名、自动成员、条件与构建依赖、dev 排除及清单漂移。
2. `python3 formal/scripts/workspace.py` 从 `cargo metadata --no-deps --locked --offline` 读取工作区内部的本地依赖，合并所有目标与可选声明，去重并排除 dev。此图不代表某次构建实际开启的功能组合。普通 `mise run check:layers` 也执行这一步，无需安装 Lean。
3. `cd formal && lake build` 检查导入的证明与示例，警告按错误处理。入口逐个审计模型模块中的定理，只允许依赖 `propext`、`Quot.sound` 和 `Classical.choice`。单跑 Lake 不会重读 Cargo 清单。

工作区边变化时，运行 `python3 formal/scripts/workspace.py --write`，检查生成差异后重跑完整验证。若出现新的跨层路径，先核对设计与源码。改变运行期行为时需人工同步相应转换规则和反例，Cargo 图不能发现这类变化。新增证明文件在 [Peri.lean](../../formal/Peri.lean) 显式导入。
