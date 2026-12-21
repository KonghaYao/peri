# H07.5.2　同一线程在几个宿主里同时运行

**结论。** 在本地 SQLite 上，若所有参与者对同一数据库和线程使用同一个排他锁对象，派发时重新获取该锁，并持有到执行结束或进程退出，则任意时刻至多有一个活跃执行区间。两个宿主各自使用进程内锁时，这条结论有反例。锁只覆盖准备阶段也不够。

[形式化模型](Host.lean)从 [单锁执行区间](Admission.md)扩展到任意多个宿主、线程与中断。所有结论针对模型。[四进程实验](Fixes.md)检验实际请求是否重叠，以及持锁者死亡后能否接管。

## 一　身份、事件与边界

逻辑键 $k=(d,t)$ 表示一份本地数据库和其中的持久线程。$h$ 表示发起尝试的宿主。旧方案的锁对象由 $(d,t,h)$ 决定，跨宿主方案由 $(d,t)$ 决定。两者对同一事件序列使用相同转移规则，观察时都按 $k$ 计数。这使得两把本地锁各自正确、总体互斥却失效的情况可以直接检验。

| 事件 | 宿主应具备的条件 | 观察结果 |
|---|---|---|
| 非阻塞获取 | 能打开并锁定标识此键的对象 | 空闲时取得准备或执行句柄。锁忙或出错时不取得句柄，不改变当前持有者 |
| 准备 | 持有本次准备句柄且最新资格检查通过 | 可以登记待派发请求。这里包含复用已有提醒，不按 MQ 新行计数 |
| 派发 | 持有本次执行句柄且最新资格检查通过 | 进入运行态并记录一次启动。只有准备句柄或排队票据不能派发 |
| 最后释放 | 持有匹配的句柄 | 放弃准备或启动失败时直接释放。正在运行的区间以正常收尾或宿主死亡结束，记录一次结束 |

资格检查是环境提供的**当前**结果。恢复工作要在锁内复读有效工作意图和终态，不能沿用排队前的观察。存储端如何处理迟到的工作意图写入见 [Stop 模型](Stop.lean)。

为区分文件描述符或进程号复用，模型将同一锁对象每次最后释放后的代次加一。句柄由宿主与本次代次共同标记，操作还需命中对应的逻辑键。代次只表达对象身份，Rust 无需新增数据库字段。代次单调，因此一旦释放，任意长的后续事件序列都无法让旧句柄重新具有派发或释放新锁的权限。推论要求句柄身份不可伪造，按路径删除锁文件来解锁会破坏该前提。

## 二　互斥证明

固定任意键 $k$。在任意有限事件序列 $x$ 中，从实际转移标签分别统计启动数 $A_k(x)$ 和结束数 $B_k(x)$。令 $L_i$ 表示第 $i$ 步后该键的锁处于运行态，取值为 0 或 1。锁被占用但尚未派发时 $L_i=0$。

对每一步检查

$$
L_i+\Delta A_k=L_{i+1}+\Delta B_k.
$$

**证明。** 取得句柄时还没有启动。准备、复核失败、锁忙和过期操作都不会改变运行位。只有本次执行句柄能让运行位从 0 变成 1，此时恰好新增一次启动。只有运行中的最后释放会把该位从 1 变回 0，并新增一次结束。其他线程的事件更新另一把锁，当前键的状态与计数都不变。所有宿主解析到同一锁对象时，以上等式可对每个事件相加。空闲初态得到

$$
A_k(x)-B_k(x)=L_{\mathrm{end}}\in\{0,1\}.
$$

该式对每个前缀都成立。即使持续运行，也不需要等待全部任务结束才能判断互斥。这里允许先后多次运行同一线程。

**接管条件。** 持有者最后释放后，锁回到空闲，旧句柄失效。若下一次获取成功、未被其他宿主抢先且新的资格检查通过，任一宿主都能派发。这个见证排除了“一律拒绝恢复”的实现。它不承诺调度公平、等待时间上界或崩溃后自动发起重试。

## 三　反例与对照

| 情形 | 事件顺序 | 模型结果 |
|---|---|---|
| 旧方案 | A 恢复并运行。A 尚未结束时，B 使用本地锁恢复同一线程 | 启动 2，结束 0，推翻全局互斥 |
| 共享锁 | 同一组操作，B 遇到 A 占用的锁 | 启动 1，结束 0 |
| 两张排队票据 | A、B 各自完成准备并释放短期句柄，随后同时希望派发 | 准备 2，启动 1，执行时的第二次获取必不可少 |
| 无关线程 | 同一数据库的两个不同线程，各自准备和执行 | 各启动 1，均未结束，允许并行 |

如果在运行途中提前释放句柄，模型会把这一步记为执行结束，而真实执行可能仍在进行。若把锁文件删除再创建，两个进程拿到的也可能是不同锁对象。这两种行为均超出证明范围。

## 四　与 #826 的 Rust 对照

[文件锁实现](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/dispatch_lock.rs)将规范化后的可写 SQLite 库与线程映射到同目录的锁文件。准备与派发各取一次非阻塞锁，持锁者不删除文件。竞争、打开失败、成功分别处理。

| 观察点 | 实现复核 |
|---|---|
| 准备和认领 | [进入并重读范围](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/recovery/coordinator/host_session_recovery.rs)、[提醒准入](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/recovery/coordinator/admission.rs)、[按登记启动](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/recovery/coordinator/launch.rs)。复用提醒、写入 MQ、建立内存登记分别观察 |
| 派发与释放 | [共享派发入口](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/prompt_dispatch.rs)和[运行与收尾](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/prompt/prompt_turn.rs)。除了恢复请求，还要检查同一提醒经监听器触发的续跑。任何绕过共享锁的执行路径都不能套用结论 |
| 对抗验证 | [进程用例](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-tui/tests/session_recovery_process.rs)先杀初始进程，B 恢复时 C 打开同一会话。B 被强杀后 D 重新进入。另有[独立句柄和异常路径](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/dispatch_lock_test.rs)与[准备后抢锁](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/recovery_durability_test.rs)测试 |

本节假设本机文件系统提供互斥，所有参与者对同一键解析到稳定、相同的锁对象，且运行期间没有绕过锁的旧版程序。不同的数据库硬链接路径、数据库替换、非协作进程和远端数据库需要额外的身份或所有权机制。请求被对端接收后，即使本地进程已死，外部服务仍可能继续执行，本地互斥不能保证外部副作用恰好一次。

独立 ACP 连接同一 PostgreSQL 时，执行准入先检查工作区的机器归属，参见[异机恢复资格](Remote.md)。本页的本机文件锁证明不适用于这条路径。

## 五　复验

在本目录使用 Lean 4.19.0。主要定理为 `old_not_unique`、`intervals`、`shared_unique`、`stale`、`takeover` 和 `two_prepared`。

```sh
lean -DwarningAsError=true Host.lean
{ cat Host.lean; awk '/^theorem / {print "#print axioms DurableRecovery.Host." $2}' Host.lean; } | lean -DwarningAsError=true --stdin
```

[修复与运行证据](Fixes.md) · [八项结论与待验证问题](report.md)
