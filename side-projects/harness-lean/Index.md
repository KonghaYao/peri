# Peri Harness 研究索引

第一批研究一次 Agent 循环能保证什么，以及这些保证怎样与 Rust 执行对应。先看[总报告](report.md)的七条结论与数据缺口。下表的数学稿可以独立阅读，无需 Lean 环境。

| 课题 | 人读报告与专项证明 | 形式化入口 |
|---|---|---|
| H07　Agent 循环的安全与终止 | [控制、组合和终止](H07/report.md) · [Receive 单页切分](H07/Receive.md) · [投递确认与 Full](H07/Mailbox.md) · [工具准入](H07/Dispatch.md) | [H07.lean](H07.lean) |
| H25　Rust 分支与规范的对应 | [映射与结论](H25/report.md) · [分支模拟证明](H25/Simulation.md) · [初态与分支差分](H25/Gates.md) · [工具与回执差分](H25/Probe.md) | [H25.lean](H25.lean) |

## 依赖关系

实线表示数学依赖，虚线表示有限输入上的对照。局部测试不能替代模拟证明。

```mermaid
flowchart TD
    C["H07 控制规则"] --> B["预算与终止界"]
    C --> J["同轮回答与行动"]
    M["收件箱"] --> J
    T["工具准入"] --> J
    C --> S["H25 初态与分支模拟"]
    S --> P["分支预算安全性"]
    B --> P
    R["Rust 生产片段"] -.-> S
    R -.-> D["局部差分"]
    F["Receive 切分"] --> D
    M --> D
    T --> D
```

## 版本与范围

- Rust 基线为 [main 的 15b6600](https://github.com/KonghaYao/peri/tree/15b6600ab4dbd7c9c8647494e3257447e51156ea)。文中的行号按这一版核对。运行测试时从当前工作树读取代码。
- [#801](https://github.com/KonghaYao/peri/pull/801) 的[原型](https://github.com/KonghaYao/peri/tree/5c67af16cb8944261456564a328275e6740b79b4/side-projects/harness-lean/Peri/Harness)提供了请求目录固定、回执与保护集等建模起点。本批按课题重写，加入预算、分支、整批校验、轨迹守恒和实现对照。基线没有已合入的 Lean 文件。新树不包含旧 `Peri.lean` 或 `Peri/` 模块，也没有把旧比较实验算作本批成果。
- [#822](https://github.com/KonghaYao/peri/pull/822) 的 [Lean 4 工作流程](../../.claude/skills/lean4/SKILL.md)在这批研究中补入分层见证、非空性、实现对照、变异测试和导入审计。新课题沿用 `H编号/` 目录，将人读结论、假设、反例、源码和复验方法一同索引。

## 复验

在完整 Peri 工作树中运行。使用 [Lean 4.19.0](lean-toolchain) 自带的 Lake，无外部 Lean 包。差分实验需要 [Rust 1.99.0](../../rust-toolchain.toml)、Python 3.12 和系统链接器。首次使用工具链管理器时需先取得对应版本。

```sh
cd side-projects/harness-lean
lake build
./check.sh
```

[检查入口](check.sh)重建两个根模块，核对课题目录中每个源文件是否进入导入图，审计安全声明的公理依赖，并逐一检查定理的 `#print axioms` 输出。允许依赖 `propext`、`Classical.choice`、`Quot.sound`。如需查看每条记录，运行 `python3 scripts/audit.py --verbose`。输出包含编译器生成的辅助定理，不能当成研究命题数。

[审计自测](scripts/test_audit.py)在隔离目录注入漏导入、未用公理、不安全公理、占位证明及私有原生判定依赖。随后 [compare.py](H25/compare.py)、[gates.py](H25/gates.py) 和 [receive.py](H25/receive.py) 在临时目录编译选取的 Rust 代码与变异副本。源码提取不唯一、编译失败、结果缺行、基线差异或变异未检出都会使检查失败。检查不调用模型服务，不连接真实数据库。
