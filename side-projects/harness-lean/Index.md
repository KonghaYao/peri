# Peri Harness 研究索引

当前课题 H07 研究 Agent 循环在任意观察时刻必须保持的安全性质。先读[结论与数据缺口](report.md)，再看[组合证明](H07/report.md)。数学稿可以脱离 Lean 阅读。

| 编号 | 人读证明 | 机器核验 |
|---|---|---|
| H07.1　循环与接收 | [循环不变量](H07/report.md) · [单页前缀](H07/Receive.md) | [Control](H07/Control.lean) · [Receive](H07/Receive.lean) |
| H07.2　外部投递 | [MQ、历史与冷重启](H07/MQ.md) · [回执与保护集](H07/Mailbox.md) | [MQ](H07/MQ.lean) · [Delivery](H07/Delivery.lean) · [Mailbox](H07/Mailbox.lean) · [Replay](H07/Replay.lean) |
| H07.3　工具准入 | [固定本轮调用目录](H07/Dispatch.md) | [Dispatch](H07/Dispatch.lean) |
| 同一执行轨迹 | [三条性质怎样组合](H07/report.md) | [Joint](H07/Joint.lean) |

## 复验

在 Peri 完整工作树中使用 [Lean 4.19.0](lean-toolchain) 自带的 Lake 和 Python 3.12。无外部 Lean 包。

```sh
cd side-projects/harness-lean
lake build
./check.sh
```

[检查入口](check.sh)重建 [H07 根模块](H07.lean)，核对课题目录下所有源文件都在导入图内，审计安全声明的依赖并逐条检查定理的公理输出。允许 `propext`、`Classical.choice`、`Quot.sound`。运行 `python3 scripts/audit.py --verbose` 可查看全部记录，其中包括编译器生成的辅助定理。[审计自测](scripts/test_audit.py)隔离验证漏导入、未用公理、不安全公理、占位证明和私有原生判定依赖均会被拦截。

在 POSIX 及 SQLite 3.37 以上环境，可单独复跑[本地持久化实验](scripts/mq_recovery.py)。它只在临时目录创建测试库和写进程，测试 7 个进程中断点及排除、物理删除的区别。

```sh
python3 scripts/mq_recovery.py
```

## 基线

- Rust 依据为 [main 的 15b6600](https://github.com/KonghaYao/peri/tree/15b6600ab4dbd7c9c8647494e3257447e51156ea)。源码位置按此版本核对，实验直接读取当前工作树的 SQL。
- [#801](https://github.com/KonghaYao/peri/pull/801) 提供了请求目录、回执与保护集的建模起点。本工程按课题重写，没有引入旧模块树。
- [Lean 4 工作流程](../../.claude/skills/lean4/SKILL.md)沿用 [#822](https://github.com/KonghaYao/peri/pull/822) 的基础，补入从上下游共同证明前提、区分持久与热态、检验边界见证和审核导入覆盖等步骤。
