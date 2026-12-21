# H07.5.1、H07.5.2、H07.5.4　恢复资格、并发执行与 Stop

固定一条 thread。把“准备一条恢复提醒”“取得启动资格”“进入一次执行”和“写入持久工作意图”分开观察。每项计数单位都是一次事件。以下结论由[有限轨迹模型](Admission.lean)证明，Rust 实现与模型的对应仍需验证。

| 课题 | 在什么范围成立 | 超出范围的结论 |
|---|---|---|
| .1 恢复资格 | 新准入必须通过范围查询与元数据复核，最后读到的工作意图为 working，且未终态 | 复核后数据库仍可变化，无法推出发请求时数据库仍为 working |
| .2 重复进入 | 同一协调器的一段稳定期内，新增提醒、登记、启动认领各至多一次。同一会话共用一把执行锁时，任意时刻至多一个在执行的区间 | 累计次数能超过一，两个独立协调器或两把锁可各自放行 |
| .4 持久 Stop | 冷启动读到 stopped 且没有早先已获准的迟到写入时，重复进入、被动入队、收尾和重启均不能恢复 | 若准入与工作意图写入分离，无条件版本在模型中有反例。生产竞态待实测 |

## .1　在哪个时刻必须具备工作意图

记 $w_s$ 为取得根锁之后重读的范围中的意图，$w_m$ 为逐线程最后一次元数据读取，$t_m$ 表示是否已有终态。定义

$$
W(m) = [w_m=\mathrm{working}]\land\neg t_m.
$$

终态覆盖残留的 working。即使上次进程没有完成收尾，已完成、取消或出错的线程也不能据此自动执行。

令 $E$ 表示成功的 `session/resume`、身份已发布、可执行视图、非 Vault、目标在根树内。根线程取 $C=\top$。冷子线程的 $C$ 要求排除 Board 托管和运行中实例，装配前已满足 $W$，装配前后结果接收者均符合预期。已运行的线程可能被复用，复用不计新增实例。则进入新准入检查的资格恰为

$$
Q=E\land [w_s=\mathrm{working}]\land W(m)\land C.
$$

**证明。** 依次展开入口方法、视图与范围过滤。根路径只剩最后一次元数据复核。冷子线程路径还要通过 $C$ 中的检查。任一失败会退出新准入路径，各项都通过则到达协调器检查。范围读取和会话装配出错不提供成功证据。

在同一会话与代次 $k$ 下，记 $R_i$ 为第 $i$ 次观察到实例已发布、键仍为 $k$、没有关闭且没有正在执行的 turn。从空状态出发，假设没有用户 Stop，且查询、提醒构造、入队及必要的父任务登记均成功。第一次新增提醒并登记的条件为

$$
\mathrm{Prepared}_{\rm new}\iff Q\land R_0\land R_1\land R_2\land R_3.
$$

四次观察分别在初读、外围查询前、外围查询后、入队后。最后一次代次变化会拒绝登记。新提醒仍可能留在 MQ 中，因为撤销接口仅支持用户输入。下一次进入可采纳已有提醒。这个双向命题排除了“拒绝所有恢复”也通过检查的情形。

机器核验见 `candidate_iff`、`working_required`、`prepared_eligible`、`first_prepare_iff`、`post_generation_changed`。入口与复核见 [server_loop.rs 第 556–584、792–796 行](../../../../peri-acp/src/host/server_loop/server_loop.rs)、[wiring.rs 第 22–75 行](../../../../peri-acp/src/host/recovery/wiring.rs)、[SQLite 范围查询第 502–556 行](../../../../peri-resources/src/sessions/sqlite_store/session_data/port.rs)和[协调器第 98–107、176–214、277–441 行](../../../../peri-acp/src/host/recovery/coordinator/host_session_recovery.rs)。

## .2　为什么两次进入通常只产生一次认领

**先看准备阶段。** 同根的进入者共享根锁，获得锁后重读范围。假设同一 thread 的根、会话和代次稳定，查询能观察已提交的待消费记录。待消费记录必须是 `Defer`、`SessionRecovery` 且正文内部种类为 `entry` 的系统提醒。查询错误不会当成缺失。已有 Prepared 会阻止新登记。上一次已启动且提醒仍在时，除非遇到早失败，后续进入也被合并。

取一段没有消费、丢弃登记、启动回滚、早失败重试或转入活跃实例复用的时间。将每次同根准备按获锁顺序排列，将响应后的原子认领按修改登记表的次序插入。用一个布尔量记录是否有匹配行，另从事件序列独立计算实际插入次数。用三个指示量表示存量

$$
F(s)=\big([\mathrm{pending}],\ [\mathrm{phase}\ne\mathrm{vacant}],\ [\mathrm{phase}=\mathrm{launched}]\big).
$$

对标签序列分别数新增提醒、成功登记、启动认领，得到 $N=(N_I,N_P,N_L)$。对任意有限前缀 $x$ 有

$$
F(s_0)+N(x)=F(s_x)\le (1,1,1).
$$

**证明。** 初始无登记或登记有相应待消费提醒。新插入并登记时前两项各加一。插入后复核失败仅首项加一，后续采纳只增加第二项。认领只能将 Prepared 原子改为 Launched，第三项加一。其余操作不改变这三个量。按事件相加即得，且每一步都维持“有登记则有待消费提醒”。

| 可达轨迹 | 结果 |
|---|---|
| 空状态连续两次进入、两次认领、再进入 | 插入、登记、认领各一次 |
| 插入后复核失败，随后重新进入并认领 | 留下一条提醒，下一次采纳同一条 |
| 登记后 Stop，再尝试认领 | 表项仍可能推进到 Launched，但启动时的权限复核失败 |
| 两个独立协调器在消费前各进入并认领 | 即使只有一条待消费提醒，也可能产生两次认领 |

早失败后，下次显式进入允许复用旧提醒，计数窗口重新开始。旧响应的丢弃动作按会话、代次、Prepared 三者匹配，不会删掉新代次。启动入口按报告中的 thread 查当前表项，随后核对的是取得的表项与运行实例，不能据此断言“旧报告永远不能认领新表项”。

**再看执行阶段。** 设 $A(x)$ 是最终调度准入次数，$B(x)$ 是这些区间释放执行锁的次数。对同一会话，假设所有进入路径使用同一个互斥对象，调度器在持锁时校验续跑 epoch，守卫覆盖整个执行区间。令 $L$ 表示持锁者已通过最终准入。每一步满足

$$
L_i+\Delta A_i=L_{i+1}+\Delta B_i.
$$

拿锁时还没开始执行，校验通过才增加 $A$。已运行的持锁者释放时增加 $B$，其他持锁者结束准备只释放锁。初始空闲，求和得到 $0\le A(x)-B(x)\le1$。此式对任意前缀成立，即使上层重试多次也成立。先执行、释放、再执行时 $A=2$；两个独立进程各使用本地锁时可同时出现 $A-B=2$。因此必须核对锁对象的共享范围，单进程内若创建两个独立服务循环也不能直接套用。跨进程是否有外部租约保护需另证。

机器核验见 `account`、`window_bound`、`single_flight`、`coalesced`、`stale_discard`、`failed_retry_adopts`、`independent_coordinators` 和 `Dispatch` 下的 `intervals`、`active_unique`、`cumulative_not_unique`、`independent_locks`。对照[根锁与重读第 595–680 行](../../../../peri-acp/src/host/recovery/coordinator/host_session_recovery.rs)、[待消费查询第 139–171 行](../../../../peri-acp/src/host/recovery/reminder.rs)、[提醒准入第 36–219 行](../../../../peri-acp/src/host/recovery/coordinator/admission.rs)、[启动认领第 18–122 行](../../../../peri-acp/src/host/recovery/coordinator/launch.rs)、[共享对象创建第 439–502 行](../../../../peri-acp/src/host/acp_server_config.rs)和[执行锁与最终准入第 182–193、429–462 行](../../../../peri-acp/src/host/prompt_dispatch.rs)。

## .4　Stop 生效后什么条件阻止重新准入

**热态。** 同一个激活对象的 `suppress` 与 `try_allow` 共用一把锁。先 Stop，后者读到停止标记后拒绝。先恢复放行，Stop 随后清除执行许可。在没有新主动输入、对象替换或重启的条件下，再多恢复尝试也不能重新授权。后续启动复核要求权限仍在。Stop 推进续跑 epoch，已排队、尚未通过最终复核的旧票据会被拦截。此处假设代次不回绕。复核与通道发送之间仍有时间差，这些结论没有覆盖已授权执行的撤销时刻。

**持久态。** 考察普通非终态根线程，设 $w$ 是已提交的意图，$b$ 表示有一个已通过最终准入但尚未写入 working 的续跑。令 $g=1$ 表示假设写入时原子检查不得覆盖 stopped，当前所考察的 SQLite 单列写入取 $g=0$。不考虑主动新输入、独立管理端写入或线程 ID 复用。考虑不变量

$$
P_g(s)=[w=\mathrm{stopped}]\land(g=1\lor b=0).
$$

**证明。** 工作意图为 stopped 时，不论有无旧提醒，新的恢复入口都无法取得资格。被动入队只提升 idle，条件收尾只收敛 working。Stop 保持停止意图，崩溃清空内存与未提交的写入。旧写入只有 $b=1$ 才可能发生，此时 $P_g$ 要求 $g=1$，所以它也不能覆盖 stopped。逐步归纳，任意有限后缀仍满足 $P_g$ 且新增恢复准入数为零。冷启动对应 $b=0$，因此不依赖假设的写保护。

**无条件命题的反例。** 若一次续跑已经通过最终复核，后续无条件工作意图写入可以使停止事实丢失。以下每步都由模型从同一初态计算。

| 顺序 | 事件 | 持久意图 | 待写 $b$ |
|---|---|---|---|
| 0 | 非终态根线程待恢复 | working | 0 |
| 1 | 进入、插入提醒、启动并通过调度准入 | working | 1 |
| 2 | Stop 已取消令牌并写库成功 | stopped | 1 |
| 3 | 上一步之前已获准的续跑写入工作意图 | working | 0 |
| 4 | 在取消收尾前进程中断，内存标记丢失 | working | 0 |
| 5 | 冷启动后显式进入，采纳旧提醒并重新准入 | working | 1 |

第 3 步是待验证的风险点。续跑路径在发布令牌后写入 working，写后撤回分支仅适用于无 continuation epoch 的请求。模型允许进程在迟到写入与取消收尾之间退出。这个反例说明只证明冷热态分别通过检查不足以支持无条件命题。若只为自动续跑加入存储层原子保护，模型给出更强结论。本研究未改 Rust 代码。

机器核验见 `stop_wins`、`stopped_gate`、`stopped_claim`、`Dispatch.stale_epoch` 和 `DurableStop` 下的 `authorized_iff`、`stop_prefix`、`cold_stop`、`overwrite_window`、`unguarded_stop_false`、`guarded_stop`。对照[激活锁第 26–66 行](../../../../peri-acp/src/session/session_activation.rs)、[Stop 通知第 104–118、277–296 行](../../../../peri-acp/src/host/notify.rs)、[准入与写入第 433–455、565–618 行](../../../../peri-acp/src/host/prompt_dispatch.rs)、[SQLite 单列写入第 158–169 行](../../../../peri-resources/src/sessions/sqlite_store/session_rows.rs)和[被动入队与收尾第 145–203 行](../../../../peri-resources/src/sessions/sqlite_store/session_data/mq.rs)。

## 实证缺口与复验

[实际进程记录](Experiments.md)覆盖单宿主重复进入、双宿主请求重叠和持久 Stop 后的冷启动。独立对照中，所有宿主退出后人工执行同一条工作意图 SQL，确实能覆盖 stopped 并触发下一次续跑。真实调度中的迟写窗口仍待复现。

| 要验证的对应关系 | 应当记录的证据与推翻条件 |
|---|---|
| 候选资格与回读 | 记录 scope、末次元数据、会话代次、终态、每次检查及原因。若同一次新登记最后读到 stopped 或终态，应回查映射 |
| 并发合并与互斥 | 同根并发进入，记录根锁与执行锁对象、提醒 ID、登记、撤销、认领、实际区间起止。任一稳定期出现两次登记，或同一锁的两个区间重叠，都会推翻对应假设 |
| Stop 写后崩溃 | 对带 epoch 的恢复续跑，在 `before_work_intent` 暂停，等待 Stop 落库，放行至 `after_work_intent` 后读取数据库并中断进程。冷启动复核工作意图、提醒 ID 和实际准入。若存储拒绝覆盖或另有准入门，应修订模型 |

现有[协调器测试](../../../../peri-acp/src/host/recovery_behavior_test.rs)覆盖三方进入、代次变更、停止与失败重试。[准入测试](../../../../peri-acp/src/host/prompt_admission_test.rs)包含普通用户请求的写入前后暂停点。本节没有运行这些 Rust 单元测试，不能由单次 SQL 结果推断生产路径一定能到达反例。

在 `side-projects/harness-lean` 中运行 `lake build H07.Durable.Admission` 核验本章。
