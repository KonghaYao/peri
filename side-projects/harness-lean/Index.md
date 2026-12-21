# Peri Harness 研究索引

当前课题 H07 研究 Agent 循环在任意观察时刻必须保持的安全性质。先读[结论与数据缺口](report.md)，再看[循环组合证明](H07/report.md)或[终端中断后的八项结论](H07/Durable/report.md)。数学稿可以脱离 Lean 阅读。

| 编号 | 人读证明 | 机器核验 |
|---|---|---|
| H07.1　循环与接收 | [循环不变量](H07/report.md) · [单页前缀](H07/Receive.md) | [Control](H07/Control.lean) · [Receive](H07/Receive.lean) |
| H07.2　外部投递 | [MQ、历史与冷重启](H07/MQ.md) · [回执与保护集](H07/Mailbox.md) | [MQ](H07/MQ.lean) · [Delivery](H07/Delivery.lean) · [Mailbox](H07/Mailbox.lean) · [Replay](H07/Replay.lean) |
| H07.3　工具准入 | [固定本轮调用目录](H07/Dispatch.md) | [Dispatch](H07/Dispatch.lean) |
| H07.5.1　恢复资格 | [准入与原始反例](H07/Durable/Admission.md) | [Admission](H07/Durable/Admission.lean) |
| H07.5.2　恢复唯一性 | [本机互斥与接管](H07/Durable/Host.md) · [异机恢复资格](H07/Durable/Remote.md) | [Host](H07/Durable/Host.lean) · [Remote](H07/Durable/Remote.lean) |
| H07.5.3、.7　工作责任与幂等性 | [守恒与重复请求上界](H07/Durable/Work.md) | [Work](H07/Durable/Work.lean) |
| H07.5.4　Stop 优先 | [停止保护与重新授权](H07/Durable/Stop.md) | [Stop](H07/Durable/Stop.lean) |
| H07.5.5　外部写入 | [缺失回执与业务去重](H07/Durable/Effects.md) | [Effects](H07/Durable/Effects.lean) |
| H07.5.6　父子恢复 | [结算地址](H07/Durable/Routing.md) · [强杀实测](H07/Durable/Family.md) · [首次结算与迟到回调](H07/Durable/FamilyRepair.md) | [Routing](H07/Durable/Routing.lean) · [Family](H07/Durable/Family.lean) · [取值](H07/Durable/FamilyResult.lean) · [重试](H07/Durable/FamilyRetry.lean) · [组合](H07/Durable/FamilyRepair.lean) · [唤醒](H07/Durable/FamilyWake.lean) |
| H07.5.8　恢复上下文 | [快照、标记和投影](H07/Durable/Context.md) | [Context](H07/Durable/Context.lean) |
| H07.1 至 H07.3 同一执行轨迹 | [三条性质怎样组合](H07/report.md) | [Joint](H07/Joint.lean) |

## 复验

在 Peri 完整工作树中使用 [Lean 4.19.0](lean-toolchain) 自带的 Lake 和 Python 3.12。无外部 Lean 包。

```sh
cd side-projects/harness-lean
lake build
./check.sh
```

[检查入口](check.sh)重建 [H07 根模块](H07.lean)，核对课题目录下所有源文件都在导入图内，审计安全声明的依赖并逐条检查定理的公理输出。允许 `propext`、`Classical.choice`、`Quot.sound`。运行 `python3 scripts/audit.py --verbose` 可查看全部记录，其中包括编译器生成的辅助定理。[审计自测](scripts/test_audit.py)隔离验证顶层及嵌套目录漏导入、未用公理、不安全公理、占位证明和私有原生判定依赖均会被拦截。

在 POSIX 及 SQLite 3.37 以上环境，可单独复跑[本地持久化实验](scripts/mq_recovery.py)。它只在临时目录创建测试库和写进程，测试 7 个进程中断点及排除、物理删除的区别。

```sh
python3 scripts/mq_recovery.py
```

[Peri 5.9.1 终端与 ACP 实验](H07/Durable/Experiments.md)需要 Linux、Python、SQLite 和 Peri 发行程序。分别验证终端挂断、重复进入、双宿主、提交前故障和父子路由。参见[一轮运行记录](H07/Durable/observations.txt)。这些实验需启动进程和受控工具，单独运行。

[H07.5.2 与 H07.5.4 修复对照](H07/Durable/Fixes.md)列出源码、进程强杀步骤与[三平台日志摘录](H07/Durable/ci-826.txt)。[双进程 SQL 对照](scripts/durable_stop_sql.py)可独立运行，见[本次输出](H07/Durable/stop-sql.txt)。本地缺少修复提交时先执行 `git fetch origin refs/pull/826/head`，随后在本目录运行 `python3 -B scripts/durable_stop_sql.py`。

本轮追加的两项实证按恢复场景独立运行。[父子 Agent 对照](H07/Durable/Family.md)比较五条轨迹，[双机实验](H07/Durable/Remote.md)使用两个独立的原生 ACP 宿主和同一个专用 PostgreSQL 会话库。外部资源以 MCP 为界，服务内部状态恢复由服务自行定义。

## 基线

- 循环和原准入研究基于 [main 的 15b6600](https://github.com/KonghaYao/peri/tree/15b6600ab4dbd7c9c8647494e3257447e51156ea)。MQ 文件实验直接读取当前工作树的 SQL。H07.5 首轮进程实验使用 Peri 5.9.1，差异与校验值见实验记录。
- [#826 的 9ca8745](https://github.com/KonghaYao/peri/commit/9ca8745a7e8d775beed063aba878216aac25eb9d)提供修复版 Rust 和两份新增证明。Host、Stop 的源文件与该提交逐字节一致，生产代码由 #826 单独交付。
- [#827 的 8513566](https://github.com/KonghaYao/peri/commit/8513566dbe1b022fef4f3f20586178a15979a9a5)提供父子冷恢复的 Rust 修复。FamilyResult 与该提交的 Result 逐字节一致。研究分支另证每次提议正文可变时的首次结算、请求次数和在线唤醒边界。
- [#801](https://github.com/KonghaYao/peri/pull/801) 提供了请求目录、回执与保护集的建模起点。本工程按课题重写，没有引入旧模块树。
- [Lean 4 工作流程](../../.claude/skills/lean4/SKILL.md)沿用 [#822](https://github.com/KonghaYao/peri/pull/822) 的基础，补入从上下游共同证明前提、区分持久与热态、检验边界见证和审核导入覆盖等步骤。
