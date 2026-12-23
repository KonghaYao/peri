# H07.3　一次 Reason 授予了哪些调用资格

**结论。** 对同一次模型请求的完整调用批次，在规范解析和审批结果已给定、审批收集正常返回的模型中，每项准入都能追溯到本次 Reason 固定的目标。批内重号的所有调用都被挡下，即使其中一条根本找不到工具。准入列表中每个 ID 至多出现一次。目录随后换绑不改变本批结果。

形式证明见 [Dispatch.lean](../AgentKernel/Dispatch.lean)。这里的“准入”对应进入 `ready_calls`。工具可能尚未开始执行，也可能在执行前取消。本节只处理模型发起的调用。

## 1　一次准入的必要充分条件

把完整调用序列记为 $B=(c_1,\ldots,c_n)$。原始调用 $c$ 包含 ID、原名和参数。即使工具解析会失败，调用仍参与计数。令

$$
N_B(i)=\sum_{j=1}^n \mathbf{1}[c_j.\mathrm{id}=i].
$$

记 $P(c)$ 为在本轮快照上完成别名、代理、目标绑定及可见性处理后的解析结果，$t$ 同时记录来源身份和规范策略名。给定原始调用和该目标，$A(c,t)$ 记录本次中间件审批的实际返回。解析失败或审批拒绝分别取 $\bot$。中间件可以修改参数，审批结果用 $a$ 表示。

对待准入记录 $g=(c,t,a)$，有

$$
\begin{aligned}
g\in D(B,P,A)\iff {}& c\in B \land c.\mathrm{id}\ne\varepsilon \land N_B(c.\mathrm{id})=1 \\
&\land P(c)=t \land A(c,t)=a \\
&\land a.\mathrm{id}=c.\mathrm{id} \land a.\mathrm{name}=t.\mathrm{policyName}.
\end{aligned}
$$

**证明。** 正向从输出找到产生该记录的输入位置。ID 检查通过给出非空与恰好一次。若解析或审批任一处返回空，当前项不会产生记录。余下两个相等式由审批后检查得到。反向取右边保证存在的输入位置，依次代入计数、解析、审批和身份等式，所有关卡都通过，所以它必然贡献记录 $g$。反向排除了“拒绝全部调用”这种空泛的安全保证。对应 `idGate_iff`、`check_sound`、`dispatch_iff`、`batch_authorized`。

若 $P$ 由原解析结果再依次应用冻结上限、全部派生限制与模型可见性构造，则 $P(c)=t$ 蕴含所有过滤条件均通过。任何一个过滤条件失败，结果都会变成 $\bot$，与等式矛盾。这一推论见 `visible_authorized`，只适用于按该规则构造的目录。

## 2　为什么重号不会穿过审批

对任意 ID $i$，取输入和准入列表中该 ID 的出现次数。对输入序列归纳。空序列不产生准入。归纳步中，拒绝首项就跳过该 ID，接受首项则保留完全相同的 ID，尾部仍使用**完整批次**的计数。故输出 ID 序列是输入 ID 序列的子序列。

$$
N_D(i)\le N_B(i),\qquad
N_D(i)>0\implies N_B(i)=1,\qquad
N_D(i)\le 1.
$$

第二式来自第 1 节。若输入有两个位置使用 $i$，则 $N_B(i)\ge 2$，第二式的逆否命题给出 $N_D(i)=0$。对应 `ready_sublist`、`ready_count`、`duplicate_rejected`。这个界限只针对同一批次。

**反例。** 原批次仅有 ID 为 `id` 的合法代理调用。再追加同 ID、无法解析的 `Missing`，原先的调用也不再通过。故“追加无法解析的调用总能保留原有准入”是假的。见 `duplicate_witness` 和 `append_preserves_readiness_false`。

## 3　换绑与改参

给定任意穿插发布新目录的事件序列 $E$，要求删去发布事件后恰好得到调用序列 $B$。执行期间只更新供下一轮使用的当前目录 $L$，本次快照 $P$ 和审批记录 $A$ 固定。则

$$
\mathrm{ready}(E,P,L,A)=D(B,P,A).
$$

**证明。** 对事件序列归纳，并允许任意初始 $L$。空序列结果为空。发布事件只更新 $L$，对余下事件应用归纳假设。调用事件用相同的 $P$、$A$ 和完整批次计数计算首项，无论得到空还是一个准入，拼接归纳假设给出的尾部即可。见 `publications_inert`。如果换绑同时改变了审批返回，这个前提便不成立。

**可达例及反例。** 先将 `ToolInvoke` 解析为 `builtin@1/Read`，仅批准该目标。当前目录随后把同名工具换到 `server@2`。本批仍准入旧目标，换用新目录再批则不准入。即使初始目录与快照完全相同，“准入目标必定等于最终目录中的目标”仍为假。另一个例子分别修改 ID、规范名和参数，前两者被拒，最后一种允许通过。见 `rebind_witness`、`latest_lookup_false`、`middleware_witness`。

## 4　Rust 对照与待验数据

以下位置按 Peri `15b6600` 标注。

| 边界 | 源码 | 需要核对的事实 |
|---|---|---|
| 固定工具视图 | [reason.rs](../../../peri-agent/src/agent/stages/reason.rs#L48-L70)、[react_loop.rs](../../../peri-agent/src/agent/stages/react_loop.rs#L809-L819)、[act.rs](../../../peri-agent/src/agent/stages/act.rs#L138-L145) | 将同一份快照从 Reason 交给本批 Act。 |
| 完整批次 | [tool_dispatcher.rs](../../../peri-agent/src/agent/stages/tool_dispatch/tool_dispatcher.rs#L121-L168) | 解析前统计空串和重号。模型的 $N_B(i)=1$ 针对列表中的 ID。若独立传入不存在的 ID，Rust 内部集合的“未标坏”并不表示它可调用。 |
| 目标解析 | [execute_tool.rs](../../../peri-middlewares/src/tool_search/execute_tool.rs#L99-L122)、[invocation.rs](../../../peri-agent/src/tools/invocation.rs#L31-L92) | 代理按参数选目标，工具还可返回绑定后的实现。模型要求按快照上的规范解析结果判断，单看原名无法恢复目标身份。 |
| 审批与准入 | [tool_dispatcher.rs](../../../peri-agent/src/agent/stages/tool_dispatch/tool_dispatcher.rs#L195-L232)、[execution.rs](../../../peri-agent/src/agent/stages/tool_dispatch/execution.rs#L367-L475) | 核对审批返回是否一一对应原项，是否维持 ID 和规范名。拒绝路径也能发出 `ToolStarted`，只看 UI 会误判。 |
| 执行入口 | [execution.rs](../../../peri-agent/src/agent/stages/tool_dispatch/execution.rs#L540-L555) | 实际执行按 ID 取已绑定目标，参数还可能再做归一化。本节不声称字节相等或外部效果恰好发生一次。 |

**证据缺口。** 还需同一次请求的快照身份、完整批次、规范解析结果及目标实例、按位置对应的审批返回、准入列表及取消点，尤其要覆盖代理、热更新、重号和拒绝路径。模型把解析器和审批链视作已给定的本批观测，未证明它们实现了项目的全部权限规则。即使 ID 检查的 Rust 样本与模型一致，也不能据此推断完整分发链已经形式化验证。
