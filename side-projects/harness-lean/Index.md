# Peri Harness 研究索引

先读[结论与数据缺口](report.md)。六个课题共享一个模型，可分别构建，互不导入。每份数学稿都可以脱离 Lean 阅读。

## AgentKernel　RCRA 与 MQ 公共基础

从[公共模型与复用示例](AgentKernel/report.md)开始。使用[独立入口](AgentKernel.lean)可以直接取得阶段、队列、事务、回执和批次定义。原 H07 模块保留对迁移声明的兼容导出。

| 建模对象 | 入口 |
|---|---|
| 选页、单 ID 事务、移交与确认 | [Receive](AgentKernel/Receive.lean) · [MQ](AgentKernel/MQ.lean) · [接收页证明](AgentKernel/Intake.md) · [Delivery](AgentKernel/Delivery.lean) · [Mailbox](AgentKernel/Mailbox.lean) |
| RCRA 阶段与多工具批次 | [Control](AgentKernel/Control.lean) · [Dispatch](AgentKernel/Dispatch.lean) · [Joint](AgentKernel/Joint.lean) |
| 合格消息、逐 ID 准入与按序移交 | [Queue](AgentKernel/Queue.lean) · [Lane](AgentKernel/Lane.lean) · [存储与容量证明](H31/report.md) |
| 从单轮构造到多段重启 | [Round](AgentKernel/Round.lean) · [Core](AgentKernel/Core.lean) |

## H07　单 Agent、多工具的稳定性与恢复

[阶段结论](H07/Core.md)汇总五项保证与反例。[终端中断后的八项结论](H07/Durable/report.md)保留既有恢复专题，父子交接只研究中断后的结果一致性。

| 编号 | 人读证明 | 机器核验 |
|---|---|---|
| H07.1　循环与接收 | [循环不变量](H07/report.md) · [单页前缀](H07/Receive.md) | [Control](AgentKernel/Control.lean) · [Receive](AgentKernel/Receive.lean) |
| H07.2　外部投递 | [MQ、历史与冷重启](H07/MQ.md) · [回执与保护集](H07/Mailbox.md) | [MQ](AgentKernel/MQ.lean) · [Delivery](AgentKernel/Delivery.lean) · [Mailbox](AgentKernel/Mailbox.lean) · [Replay](H07/Replay.lean) |
| H07.3　工具准入 | [固定本轮调用目录](H07/Dispatch.md) | [Dispatch](AgentKernel/Dispatch.lean) |
| H07.5.1　恢复资格 | [准入与原始反例](H07/Durable/Admission.md) | [Admission](H07/Durable/Admission.lean) |
| H07.5.2　恢复唯一性 | [本机互斥与接管](H07/Durable/Host.md) · [异机恢复资格](H07/Durable/Remote.md) | [Host](H07/Durable/Host.lean) · [Remote](H07/Durable/Remote.lean) |
| H07.5.3、.7　工作责任与幂等性 | [守恒与重复请求上界](H07/Durable/Work.md) | [Work](H07/Durable/Work.lean) |
| H07.5.4　Stop 优先 | [停止保护与重新授权](H07/Durable/Stop.md) | [Stop](H07/Durable/Stop.lean) |
| H07.5.5　外部写入 | [缺失回执与业务去重](H07/Durable/Effects.md) | [Effects](H07/Durable/Effects.lean) |
| H07.5.6　父子恢复 | [结算地址](H07/Durable/Routing.md) · [强杀实测](H07/Durable/Family.md) · [首次结算与迟到回调](H07/Durable/FamilyRepair.md) | [Routing](H07/Durable/Routing.lean) · [Family](H07/Durable/Family.lean) · [取值](H07/Durable/FamilyResult.lean) · [重试](H07/Durable/FamilyRetry.lean) · [组合](H07/Durable/FamilyRepair.lean) · [唤醒](H07/Durable/FamilyWake.lean) |
| H07.5.8　恢复上下文 | [快照、标记和投影](H07/Durable/Context.md) | [Context](H07/Durable/Context.lean) |
| H07.1 至 H07.3 同一执行轨迹 | [三条性质怎样组合](H07/report.md) | [Joint](AgentKernel/Joint.lean) |
| 全阶段　单 Agent、多工具 | [阶段结论与组合证明](H07/Core.md) | [Core](H07/Core.lean) · [接收与确认](H07/Pages.lean) |
| 任意长历史 | [分段续读与跨页状态](H07/LongContext.md) | [LongContext](H07/LongContext.lean) |
| 前缀稳定性 | [有效历史、规范请求和缓存标记](H07/Prefix.md) | [Prefix](H07/Prefix.lean) |

## H26　信息保真、成本与任务效果

[研究结论与验证顺序](H26/report.md)给出五个子题的数学边界和所需观测。H26.1 与 H26.5 共享视图与目标定义。从公共轨迹推导的结论分别见[请求、信息与费用](H26/Requests.md)、[批量审批](H26/Tools.md)、[移交与协作时间](H26/Results.md)。

| 编号 | 人读证明 | 机器核验 |
|---|---|---|
| H26.1　Compact 信息损失 | [精确恢复的充要条件](H26/Information.md) | [Information](H26/Information.lean) |
| H26.2　Token 与缓存成本 | [净节省与回本次数](H26/Cost.md) | [Cost](H26/Cost.lean) |
| H26.3　提示词与架构解耦 | [授权上限与替换条件](H26/Prompt.md) | [Prompt](H26/Prompt.lean) |
| H26.4　多 Agent 协作效率 | [最短交付时间与总工作量](H26/Team.md) | [Team](H26/Team.lean) |
| H26.5　推理与完成质量 | [过程义务、终答与误判下界](H26/Information.md) | [Information](H26/Information.lean) |

## H27　持续推进与饥饿

[阶段报告](H27/report.md)区分被调度、移交到历史和收到有效确认的条件。

| 编号 | 人读证明 | 机器核验 |
|---|---|---|
| H27.1、.3、.5、.6 | [退出竞态、失败栅栏、空转与合并](H27/Wake.md) | [Wake](H27/Wake.lean) |
| H27.2 | [FIFO 等待上界与插队反例](H27/Fair.md) | [Fair](H27/Fair.lean) |
| H27.4 | [冷启动与确认责任](H27/Rebuild.md) | [Rebuild](H27/Rebuild.lean) |

## H30　长时间运行的资源上界

[阶段报告](H30/report.md)区分已记账载荷的数学上界和进程 RSS 的测量。

| 编号 | 人读证明 | 机器核验 |
|---|---|---|
| H30.1 | [分配代次、排队与释放](H30/WorkingSet.md) | [WorkingSet](H30/WorkingSet.lean) |
| H30.2、.3 | [切页峰值、多池与未确认原文](H30/Retention.md) | [Retention](H30/Retention.lean) |

## H31　队列安全、积压与背压

[阶段报告](H31/report.md)从单 ID 账推到有界 FIFO，另有[源码片段与 SQLite 对照](H31/Experiments.md)。

| 编号 | 人读证明 | 机器核验 |
|---|---|---|
| H31.1 | [任意选择下的待发守恒](H31/report.md) | [Accounting](H31/Accounting.lean) |
| H31.2 | [保留重试语义的候选容量限制](H31/report.md) | [Admission](H31/Admission.lean) |
| H31.3 | [积压充要条件、峰值和平均值反例](H31/Backlog.md) | [Backlog](H31/Backlog.lean) |

## H32　编辑方法、长流程回读与代价

[方法与长流程结论](H32/report.md) · [15 种编辑的最优分界](H32/Optimal.md) · [公共证明](H32/Proofs.md) · [协议与对照实验](H32/Experiments.md)

| H32 编号 | 问题 | Lean 模块 |
|---|---|---|
| 23 | 六种请求的定位、提交、回执与拒绝条件 | [Methods](H32/Methods.lean) |
| 24 | 缓存与真实文件分离，任意长回读、工具错误与免读判据 | [Flow](H32/Flow.lean) · [场景见证](H32/Scenarios.lean) |
| 25 | 四类方法的免读条件、错写反例、重读及重试费用 | [Flow](H32/Flow.lean) · [LongRun](H32/LongRun.lean) |
| 26 | [Hashline 的 13 个场景](H32/report.md)，含区间删除扩展、错写传播与费用分界 | [Hashline](H32/Hashline.lean) |
| 27、28 | 最小唯一字面替换与双向上下文 | [Literal](H32/Literal.lean) |
| 29、30、31 | 调度、窗口合并、全替换与等长单调路径最优性 | [Literal](H32/Literal.lean) · [Duel](H32/Duel.lean) |
| 33 | 按需锚点、组内校验、两种独立策略的[13 个场景](H32/report.md)和[费用](H32/Optimal.md) | [Duel](H32/Duel.lean) |
| 34 | [批量失效、整段平移与 13 个场景复核](H32/report.md) | [旧锚点](H32/AnchorShift.lean) · [整段](H32/BlockShift.lean) · [恢复费用](H32/Shift.lean) |
| 1、2、4 | 精确定位、分段替换、Peri 的匹配与文件流量 | [Model](H32/Model.lean) |
| 3、10、12、16 | 写后读取、前写影响与下一笔最小代价 | [History](H32/History.lean) |
| 5–9、13 | 跨写调度、计量、累计输入与误差 | [Cost](H32/Cost.lean) · [Tokens](H32/Tokens.lean) |
| 11、14、15 | 字段分解、可行候选与最优区间 | [Optimal](H32/Optimal.lean) |
| 17–21 | 严格批次、发布、重传与三场景对照 | [Batch](H32/Batch.lean) · [BatchCost](H32/BatchCost.lean) · [Scenarios](H32/Scenarios.lean) |
| 22 | 逐项拒绝、成功子集发布、补写条件与成本 | [Partial](H32/Partial.lean) · [BatchCost](H32/BatchCost.lean) |

## 复验

在 Peri 完整工作树中使用 [Lean 4.19.0](lean-toolchain) 自带的 Lake 和 Python 3.12。无外部 Lean 包。

```sh
cd side-projects/harness-lean
lake build AgentKernel
lake build H07
lake build H26
lake build H27 H30 H31 H32
./check.sh
```

[检查入口](check.sh)重建 [AgentKernel](AgentKernel.lean)、[H07](H07.lean)、[H26](H26.lean)、[H27](H27.lean)、[H30](H30.lean)、[H31](H31.lean) 和 [H32](H32.lean)，按根分别检查文件覆盖与传递依赖，禁止公共库反向引用和课题间互相引用，检查六个课题都实际调用了公共定理，审计安全声明的依赖并逐条检查定理的公理输出。允许 `propext`、`Classical.choice`、`Quot.sound`。运行 `python3 scripts/audit.py --verbose` 可查看全部记录，其中包括编译器生成的辅助定理。[审计自测](scripts/test_audit.py)用 26 个负对照检验漏导入、经中间层绕行、只导入不调用、伪造同名命名空间、未用公理、不安全公理、占位证明和私有原生判定依赖。

在 POSIX 及 SQLite 3.37 以上环境，可单独复跑[本地持久化实验](scripts/mq_recovery.py)。它只在临时目录创建测试库和写进程，测试 7 个进程中断点及排除、物理删除的区别。[分段历史实验](scripts/long_context.py)另在内存库中核对 101 个续读锚点和尾位置复用，运行前先构建 H07。

```sh
python3 -B scripts/mq_recovery.py
python3 -B scripts/long_context.py
```

[接收页决策对照](scripts/intake.py)和[前缀位置对照](scripts/prefix.py)另需 rustc。构建 AgentKernel 后运行 `python3 -B scripts/intake.py`，比较 625 组 Rust 与 Lean 决策。构建 H07 后执行 `python3 -B scripts/prefix.py`，检查 Anthropic 目标位置选择片段与 Lean 结果，以及一个故意选择错误下标的负对照。

[Peri 5.9.1 终端与 ACP 实验](H07/Durable/Experiments.md)需要 Linux、Python、SQLite 和 Peri 发行程序。分别验证终端挂断、重复进入、双宿主、提交前故障和父子路由。参见[一轮运行记录](H07/Durable/observations.txt)。这些实验需启动进程和受控工具，单独运行。

[H07.5.2 与 H07.5.4 修复对照](H07/Durable/Fixes.md)列出源码、进程强杀步骤与[三平台日志摘录](H07/Durable/ci-826.txt)。[双进程 SQL 对照](scripts/durable_stop_sql.py)可独立运行，见[本次输出](H07/Durable/stop-sql.txt)。本地缺少修复提交时先执行 `git fetch origin refs/pull/826/head`，随后在本目录运行 `python3 -B scripts/durable_stop_sql.py`。

本轮追加的两项实证按恢复场景独立运行。[父子 Agent 对照](H07/Durable/Family.md)比较五条轨迹，[双机实验](H07/Durable/Remote.md)使用两个独立的原生 ACP 宿主和同一个专用 PostgreSQL 会话库。外部资源以 MCP 为界，服务内部状态恢复由服务自行定义。

## 基线

- 循环和原准入研究基于 [main 的 15b6600](https://github.com/KonghaYao/peri/tree/15b6600ab4dbd7c9c8647494e3257447e51156ea)。MQ 文件实验直接读取当前工作树的 SQL。H07.5 首轮进程实验使用 Peri 5.9.1，差异与校验值见实验记录。
- [#826 的 9ca8745](https://github.com/KonghaYao/peri/commit/9ca8745a7e8d775beed063aba878216aac25eb9d)提供修复版 Rust 和两份新增证明。Host、Stop 的源文件与该提交逐字节一致，生产代码由 #826 单独交付。
- [#827 的 8513566](https://github.com/KonghaYao/peri/commit/8513566dbe1b022fef4f3f20586178a15979a9a5)提供父子冷恢复的 Rust 修复。FamilyResult 与该提交的 Result 逐字节一致。研究分支另证每次提议正文可变时的首次结算、请求次数和在线唤醒边界。
- [#801](https://github.com/KonghaYao/peri/pull/801) 提供了请求目录、回执与保护集的建模起点。本工程按课题重写，没有引入旧模块树。
- [Lean 4 工作流程](../../.claude/skills/lean4/SKILL.md)沿用 [#822](https://github.com/KonghaYao/peri/pull/822) 的基础，补入从上下游共同证明前提、区分持久与热态、检验边界见证和审核导入覆盖等步骤。

[队列实验](scripts/queue_safety.py)也需要 rustc。在完整工作树构建 AgentKernel 后运行 `python3 -B scripts/queue_safety.py`，检查 Rust 选择片段、SQLite 事务和 14 项 Lean 输出，含错误准入与同水位复用的反例。

先用 `lake build H32.Flow` 单独构建编辑方法与读写流程，用 [python3 -B scripts/edit_methods.py](scripts/edit_methods.py) 核对跨轮状态和回执。构建 H32 后，用 [python3 -B scripts/edit_batch.py](scripts/edit_batch.py) 核对严格和部分成功两种语义，用 [python3 -B scripts/edit_matrix.py](scripts/edit_matrix.py) 核对定位和计量。运行 [python3 -B scripts/edit_duel.py](scripts/edit_duel.py) 独立验证字面请求、顺序、观察点和标签费用。用 [python3 -B scripts/edit_shift.py](scripts/edit_shift.py) 对照前写后的对象、坐标、整段匹配与分段计价。另见[可选的 Rust 与其他编辑协议对照](H32/Experiments.md)。
