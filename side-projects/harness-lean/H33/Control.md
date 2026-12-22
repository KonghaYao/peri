# H33　单轮控制与工具准入

在 Peri `8dc93c5` 上，H07 的预算上界和工具 ID、审批身份守卫通过了选定样本。旧模型额外允许部分延期和空闲路径。组合模型与 Rust 记录回执的时间不同，影响请求在途时的观测。

| 观察点 | 原模型与 Rust 片段 | 解释 |
|---|---|---|
| 语义预算 | 31 组一致 | 耗尽时新轮被拒，已预付的延期不再扣费 |
| 上一轮没有工具结果 | 4 组差异 | 首轮或无工具 Act 后，旧模型都可在 Compact 准备或 Reason 延期，Rust 不进入延期分支 |
| 上一轮有工具结果 | 2 组差异 | 普通 Receive 和延期后 Receive 都可在旧模型进入空闲。Rust 要处理工具结果，跳过整个空闲分支，包括该分支内的队列重试 |
| 其余控制对照 | 4 组一致 | 前轮有工具时可在两处延期，首轮和前轮无工具时可进入空闲判断 |
| 工具准入 | 2,807 批一致 | 在给定规范解析和审批输出下比较无效 ID、重号、审批改 ID、改名、改参与准入顺序 |

**控制差异。** [旧模型](../AgentKernel/Control.lean) 不记前次 Act 是否产出工具调用。Rust 每次进入 [run_react_loop](../../../peri-agent/src/agent/stages/react_loop.rs#L311-L317) 都以零次、无工具、无待延期指令开始，即使恢复的历史中有旧工具结果。工具位由 [Act 结果](../../../peri-agent/src/agent/stages/react_loop.rs#L831-L836) 更新。[空闲](../../../peri-agent/src/agent/stages/react_loop.rs#L411-L421) 要求该位为假，[Compact 前延期](../../../peri-agent/src/agent/stages/react_loop.rs#L722-L739) 和 [Reason 延期](../../../peri-agent/src/agent/stages/reason.rs#L220-L232) 则要求为真，并且[仍有被选中的指令](../../../peri-agent/src/session/user_input_mailbox/mailbox.rs#L242-L264)。

最短差异是预算 1 下从初态执行 `admit → defer`。旧模型接受，Rust 首轮不会延期。相反，预算 2 下首次 Act 产出工具调用，第二轮扣费后延期，仍可按同一额度继续。两个样本均由 [Lean](Control.lean) 核验。把工具位加进守卫后，10 个控制样本全部相符。令 $T'$ 为带该位的合法轨迹，$π$ 擦除工具位。每个获准事件依旧执行原转移，对序列归纳得 $π(T')$ 也是旧模型的合法轨迹。于是成功 Act 数 $a$、扣费数 $u$、预算 $b$ 仍有 $a≤u≤b$。证明见 `project`、`budget`。这里没有证明整个 Rust 调度器到 $T'$ 的模拟关系。

**回执时间。** [Joint.Trace.answer](../AgentKernel/Joint.lean) 在获得回答时插入捕获，未停止时捕获事件数恒等于完成行数加待处理包数。除回答外，完成 Act 只把待处理包转为完成行，其他非停止转移不影响等式。故首次 Reason 尚无回答时捕获数为 0。Rust 在[准备好模型请求时](../../../peri-agent/src/agent/stages/reason.rs#L233-L267) 就执行 [capture_request](../../../peri-agent/src/session/async_result_mailbox.rs#L556-L579)。从空库入队并移交 ID 1，使其进入 Ready。若被请求纳入，模型调用返回前 Rust 已将它改为 InFlight，旧组合模型还在 Ready。捕获动作本身保持保护位和原文位，不能据此推出任意并发时序下都等价。见 `capture_clock`、`first_reason`、`first_inflight`、`capture_projection`。这项来自调用顺序审查和模型证明，未驱动真实 LLM。

**工具。** [Reason 固定目录](../../../peri-agent/src/agent/stages/reason.rs#L47-L70)，[主循环传递](../../../peri-agent/src/agent/stages/react_loop.rs#L812-L820) 给 [Act](../../../peri-agent/src/agent/stages/act.rs#L137-L146)。[批内 ID](../../../peri-agent/src/agent/stages/tool_dispatch/tool_dispatcher.rs#L121-L157) 在解析前检查。[审批链](../../../peri-agent/src/middleware/chain.rs#L166-L220) 按位置回写，长度不符会生成错误。若审批正常返回，则[身份检查](../../../peri-agent/src/agent/stages/tool_dispatch/execution.rs#L378-L424) 对照规范调用，而非代理原名。脚本只运行 ID 与审批身份两处判断，给定解析和审批返回值，未执行代理解析、目录热更新、真实权限链、取消及工具副作用。

**复验。** 研究目录运行 `lake build H33.Control` 和 `python3 scripts/h33_control.py`。脚本从 5 个 Rust 源文件按唯一边界和联合摘要提取判断，替代外部对象、日志、错误处理及异步环境。预算枚举 0 到 5，普通状态取所有已用额度，预付状态要求至少两次额度。延期探针固定存在待选指令，空闲探针令其余空闲条件成立。组合输入用于检验分支条件，不声称每种状态都由真实进程到达。工具样本含 7 种 ID 和 6 种处理结果，穷举长度 0 至 2，另用种子 33 生成 1,000 批长度 3 至 8 的输入。比较每批的准入位置和改参标记。9 个临时变异分别改变预算边界、预付、两处延期、空闲、空 ID、重号、改 ID 和改名检查，全部与原 Rust 输出产生差异。已知差异逐行固定，新增或消失都会报错。
