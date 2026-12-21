# H07.5.2 与 H07.5.4　从真实反例到修复验证

[#826](https://github.com/KonghaYao/peri/pull/826)用两个不变的回归测试比较修复前后的 Rust。**双宿主重叠从 2 个在途请求降到 1 个，Stop 后强杀重开的恢复准入从 1 次降到 0 次。** 前者数服务端挂起的 HTTP 请求，后者数恢复报告中的获准线程。两项都没有用请求数推算实际账单。

本页的 Rust 链接固定到 #826 的提交。#825 只收录研究模型、方案和实证，原生产源码未带入修复。此前 [Peri 5.9.1 的 PTY / ACP 实验](Experiments.md)独立保留，旧脚本中的人工改库只说明 SQL 可以覆盖一行。

## 1　相同用例，三次提交

| #826 分支提交 | Linux 工作区通过 / 执行 | 观测 |
|---|---:|---|
| [0a05490](https://github.com/KonghaYao/peri/commit/0a0549050a488a75e23a0f36baf4543aec81c6cc) | [15,984 / 15,986](https://github.com/KonghaYao/peri/actions/runs/50730304116/job/156542563670) | 父提交 [4ebcfae](https://github.com/KonghaYao/peri/commit/4ebcfae18805b038c3d3b42535648bf8c94fae4a)。只增加证明、说明与测试，生产 Rust 未改。失败的恰为下述两项 |
| [1c56846](https://github.com/KonghaYao/peri/commit/1c56846ae67ecb38a671894dd6f160cd049d3a18) | [16,000 / 16,001](https://github.com/KonghaYao/peri/actions/runs/50732120295/job/156548595059) | 两项均通过。唯一失败来自生成中发送新输入，续跑返回 Null，期望 end_turn |
| [9ca8745](https://github.com/KonghaYao/peri/commit/9ca8745a7e8d775beed063aba878216aac25eb9d) | [16,001 / 16,001](https://github.com/KonghaYao/peri/actions/runs/50734266059/job/156555288094) | 修正中断分类，增加持久意图断言。PostgreSQL 在原事务内区分正常拒绝与写入成功 |

[原始日志摘录](ci-826.txt)保留各作业 URL、UTC 时间、用例与断言。首个单独的 SHA 是 CI 实际检出的合并测试快照，依次为 `0f5a888`、`9538e48`、`c29a7aa`。这些快照不表示 PR 已合并。前两轮只据已完成的 Linux 作业比较，未把取消的其他平台计作通过。最终 CI 的主测试集如下，后续独立套件未混入分母。

| 平台 | 通过 / 执行 | 另跳过 | 四进程接管 | Stop 强杀重开、准备后抢锁、新用户重开、发送新输入 |
|---|---:|---:|---|---|
| [Linux](https://github.com/KonghaYao/peri/actions/runs/50734266059/job/156555288094) | 16,001 / 16,001 | 259 | 通过 | 通过 |
| [macOS](https://github.com/KonghaYao/peri/actions/runs/50734266059/job/156555288078) | 16,007 / 16,007 | 260 | 通过 | 通过 |
| [Windows](https://github.com/KonghaYao/peri/actions/runs/50734266059/job/156555288107) | 15,486 / 15,486 | 252 | 用例限定 Unix | 通过 |

Linux 另跑 PostgreSQL 18 会话契约 109 项全部通过，包含终态与停止拒绝、缺失会话、提交后丢回执、父子结算重试。各平台另跑四组 Compact 对抗测试，分别为 10、8、7、2 项。[最终 CI](https://github.com/KonghaYao/peri/actions/runs/50734266059)和 [Sandbox](https://github.com/KonghaYao/peri/actions/runs/50734266060)通过。远端存储测试没有验证跨机器执行权。

## 2　H07.5.2　竞争、拒绝和接管

[Host.lean](Host.lean) 的 `old_not_unique` 给出两把进程内锁的反例。`intervals` 与 `shared_unique` 对每个有限前缀证明同键执行区间至多一个。`two_prepared` 表明两个宿主都完成准备也需要再次争用执行权。`stale` 与 `takeover` 区分旧句柄和新持有者。详见[数学推导](Host.md)。

1. [本机锁](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/dispatch_lock.rs)用规范化的可写 SQLite 库路径和持久线程 ID 区分锁对象。文件存在不代表持有。进程最后一个句柄关闭后锁释放，文件保留。
2. [准备](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/recovery/coordinator/admission.rs)在短锁内复核活动状态、工作意图及子线程目标，再采纳或入队提醒。锁忙时跳过本轮准备，仍允许打开会话。
3. [共享派发入口](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/prompt_dispatch.rs)与[取锁和回滚](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/prompt_dispatch/admission.rs)覆盖用户、调度与监听器唤醒。先重新取锁，再检查工作资格与 MQ，持有至收尾。锁忙与 I/O 错误均不启动本轮。

[四进程测试](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-tui/tests/session_recovery_process.rs) `recovery_is_exclusive_across_processes_and_released_on_crash` 启动真实 `peri acp`，使用隔离 SQLite 和本机 TCP 模型端点。排除标题请求，握住每个主请求的连接。按以下顺序验证。

| 步骤 | 必须看到的证据 |
|---|---|
| A 首次请求在途时强杀 | 原始输入标记 1 次，恢复提醒 0 条，进程退出后连接断开 |
| B 重开，挂起恢复请求 | 收到恢复报告，输入标记 1 次，提醒 1 条 |
| C 与 B 打开同一线程 | 旧版确认两个请求同时在途，杀 C 后 B 仍在。修复版 C 能打开会话，无新增恢复报告，1.5 秒内无额外主请求，B 连接仍在 |
| 结束 C 后强杀 B，D 显式重开 | B 连接断开，D 获准并发出 1 个请求。输入标记仍为 1 次，累计提醒 2 条，随后 1.5 秒内无额外请求 |

另用 [busy_after_prepare_allows_explicit_reentry_with_the_same_reminder](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/recovery_durability_test.rs) 在准备后、派发前由另一门面先拿锁。观察到 `-32020 / session_busy`，模型未被调用，提醒水位不变。释放后显式重进复用同一提醒，模型调用 1 次，最终 idle。实测静默窗口有限，模型也不保证锁等待公平或自动重试。

## 3　H07.5.4　停在取消收尾之前

[Stop.lean](Stop.lean) 的 `old_trace`、`fixed_trace` 比较同一交错。`protection_iff` 给出固定活动线程、无独立再授权时阻止恢复的充要条件。`serialized_stop` 把已命中旧令牌的取消与被动写入保护组合。详见[数学推导](Stop.md)。

[强杀测试](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/recovery_durability_test.rs) `durable_stop_survives_late_continuation_and_process_death` 运行 Rust 测试二进制的子进程。夹具先建立 working 线程，调用真实恢复协调器与续跑调度器。到达 `before_work_intent` 时，走 `session/cancel` 并确认数据库为 stopped。放行旧续跑，在 `after_work_intent` 暂停，父进程在撤回与模型调用前杀掉子进程，Unix 核验 SIGKILL。新宿主先读同一库，再走恢复入口。**未人工写回 working 来制造迟写。**

| 实现 | 提交处的判断 | 冷启动观测 |
|---|---|---|
| [原实现](https://github.com/KonghaYao/peri/blob/0a0549050a488a75e23a0f36baf4543aec81c6cc/peri-acp/src/host/prompt_dispatch.rs) | 旧续跑仍能无条件写 working | working，获准 1 次 |
| [修复版](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/work_state.rs) | 被动写仅命中 active 且 idle 或 working 的线程。判断未命中也经过同一测试暂停点 | stopped，获准 0 次，无恢复错误，待发提醒 1 条 |

这个用例只断言待发数量，跨次提醒身份由第二节抢锁用例另验。[SQLite](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-resources/src/sessions/sqlite_store/session_data/lifecycle.rs)在同一事务判定命中和拒绝原因。[PostgreSQL](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-resources/src/sessions/remote/session_data/remote_session_data.rs)用同一托管事务的语句行数裁决，[缺少确定证据时拒绝](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-resources/src/sessions/remote/session_write.rs)。未确认提交不能推断为成功停止或成功开工。

同宿主主动授权在短临界区内检查旧取消令牌并提交，[Stop 写入](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/notify.rs)与之串行。排队输入在发布令牌前还要复核预约。新用户请求与策略允许的一次独立子任务回调可以重新授权。[生成中发送输入](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/steer_activation_test.rs)也会得到 cancelled，宿主在邮箱清理前读取原因，待处理输入让意图保持 working，移交结束才结清为 idle。

## 4　双进程 SQL 对照与复验

[脚本](../../scripts/durable_stop_sql.py)从固定提交读取 SQLite 的 threads 建表宏、原单列更新和修复版自动写入条件。workspaces 只建主键。子进程先看到 active / working，父进程持写事务设置目标状态后放行，子进程取得写锁时复核父进程的已提交状态，然后执行被测 SQL。逐行读回结果和更新时间。该对照没有运行 ACP 或模拟远程数据库。

| 写入前状态 | 原 SQL 命中 | 条件 SQL 命中 |
|---|---:|---:|
| active / stopped | 32/32 | 0/32 |
| done / working | 32/32 | 0/32 |
| cancelled / idle | 32/32 | 0/32 |
| error / idle | 32/32 | 0/32 |

[本次重跑输出](stop-sql.txt)共核对 256 行。done / working 旧值本就是 working，命中只表示错误放行，不能算一次值变化。四组均限定同一交错，不估算自然发生概率。

在 #825 的仓库根目录执行。浅克隆若缺少 #826 提交，先运行 `git fetch origin refs/pull/826/head`。两个源文件与修复提交逐字节一致，保留原命名空间并由 [H07.Durable](../Durable.lean) 导入。

```sh
set -eu
rev=9ca8745a7e8d775beed063aba878216aac25eb9d
for m in Host Stop; do
  git show "$rev:side-projects/durable-recovery/$m.lean" |
    cmp - "side-projects/harness-lean/H07/Durable/$m.lean"
done
cd side-projects/harness-lean
lake build
./check.sh
python3 -B scripts/durable_stop_sql.py
```

在独立的 #826 工作树根目录复跑以下 Rust 测试。分别检出 `0a05490` 与 `9ca8745` 执行前两条，基线预期两项失败。第三、四条只适用于修复版，完整远端环境见 [CI 工作流](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/.github/workflows/ci.yml)。

```sh
./scripts/cargo-rmcp-patched.sh test --locked -p peri-tui --test session_recovery_process recovery_is_exclusive_across_processes_and_released_on_crash
./scripts/cargo-rmcp-patched.sh test --locked -p peri-acp --lib durable_stop_survives_late_continuation_and_process_death
./scripts/cargo-rmcp-patched.sh test --locked -p peri-acp --lib busy_after_prepare_allows_explicit_reentry_with_the_same_reminder
./scripts/cargo-rmcp-patched.sh test --locked -p peri-resources --lib automatic_work
```

[八项结论和剩余问题](report.md) · [原准入模型](Admission.md) · [研究索引](../../Index.md)
