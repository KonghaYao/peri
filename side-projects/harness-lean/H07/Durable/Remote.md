# H07.5.2　独立 ACP 共享 PostgreSQL 时，异机可以接管吗

只讨论两台机器运行原生 Peri/ACP、连接同一 PostgreSQL 会话库的普通根线程。两机使用不同、稳定的机器 UUID。数据库有唯一可读的工作区归属，试验中不改绑。执行中的进程消失，不会自行改写归属。

## 决定执行资格的是哪一步

| 层次 | #826 的实现 | 能推出什么 |
|---|---|---|
| 数据库写入 | [事务锁](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-resources/src/sessions/remote/connection.rs#L32-L34)按 schema 协调写批，[托管批](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-resources/src/sessions/remote/native_postgres.rs#L177-L225)在返回前提交 | 同一批内按提交顺序裁决条件写入，锁没有覆盖整个模型请求 |
| 工作意图 | [条件更新](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-resources/src/sessions/canonical.rs#L488-L490)允许 active 线程从 idle、working 写入 working。[同一线程连续两次写入](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-resources/src/sessions/remote/session_work_state_test.rs#L151-L167)都成功，Stop 后被拒绝 | 写入成功表明线程允许继续工作，不包含独占执行权 |
| 机器归属 | [归属查询](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-resources/src/sessions/remote/session_data/ownership.rs#L12-L24)由线程找到所属工作区的机器。[准入检查](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-resources/src/sessions/resources/admission.rs#L21-L53)先比机器，再核验目录、绑定与工作区 | 机器不同得到 WorkspaceUnavailable。机器相同仍须通过其他检查 |
| ACP 冷恢复 | [准备](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/requests/session_restore/shared_preparation.rs#L102-L112)调用[可用性检查](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/requests/session_restore/session_restore_dispatch.rs#L125-L149)。可读普通历史走[只读视图](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/requests/session_restore/load_shared.rs#L729-L748)，[跳过恢复协调](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/server_loop/server_loop.rs#L565-L578) | 即使 session/resume 返回成功，也要分别看历史回放、执行阻断、实际模型请求 |
| 执行锁 | [本机派发锁](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-acp/src/host/dispatch_lock.rs#L24-L31)在没有本地命名空间时返回空句柄 | SQLite 本机文件锁不负责这两个宿主的协调 |

## 证明

记固定的工作区归属为 $m$，尝试恢复的本机身份为 $u$。设 $Q(e)$ 为[原准入模型](Admission.md)中一次新恢复候选的全部前提。机器不匹配时，能加载历史的尝试只能得到只读视图，不能加载历史的尝试直接失败。故成功装配后，加入机器检查得到

$$
Q_m(u,e) \iff (u=m)\land Q(e).
$$

**唯一性。** 如果两次候选均通过，便有 $u_1=m=u_2$。因此两个不同身份不能同时获得同一归属下的新恢复资格。这个结论只限定能通过的机器身份，不限同一机器的请求个数。

**接管。** 若 $u\ne m$，第一次进入失败。重复进入或重启后，只要数据库归属不变，下一次仍有 $u\ne m$。对任意有限尝试序列归纳，获准次数都是零。这也意味着原宿主死亡后，异机仍不会因为对端死亡就自动获得接管资格。原机器满足其他条件时仍能恢复，排除了全部拒绝的空结论。

**仅凭状态锁的反例。** 去掉机器检查，观察一个 active、working 的线程。读 working → 条件提交 working → 再读 working → 再次提交 working。四步完全串行，两个提交都成功。两次写入之间无需完成模型执行。它反驳的是“事务串行足以证明执行区间互斥”的推断，没有把两个写入计作两个 ACP 请求。

[Lean 模型](Remote.lean)复用 Admission 的候选检查和 Stop 的条件提交。对应定理为 `criterion`、`same_machine`、`no_foreign_resume`、`owner_can_resume`、`serial_writes`。前提包含已知且稳定的归属，不覆盖复制机器身份、改绑、迁移或 Swarm 调度。

## 实证分层

[#826 的 PostgreSQL 18 测试](https://github.com/KonghaYao/peri/actions/runs/50734266059/job/156555288094)通过了[异机归属的资源层用例](https://github.com/KonghaYao/peri/blob/9ca8745a7e8d775beed063aba878216aac25eb9d/peri-resources/src/sessions/remote/full_remote_test.rs#L520-L549)。该用例在测试库内更改机器字段，断言历史可读、执行不可用。[摘录](ci-826.txt)还保留了状态写入对照。双机实测则让两个独立的 ACP 直接走 session/resume，不改写归属。

## 双机进程实验

**两轮共四次异机进入，四次都回放了原输入，零次获得执行资格。** 两轮使用全新的空库、虚拟机启动实例、机器 UUID 和线程 ID。[两端日志](remote-observations.txt)按每台机器的控制台分组。以下时序由双方只读控制连接的阶段信号确定，不依赖两台机器的时钟同步。

| 阶段 | A，工作区所属机器 | B，观察机器 | 每轮数据库及模型证据 |
|---|---|---|---|
| 初次中断 | 真实会话收到用户输入，首个模型请求在途时 SIGKILL | 等待 | 1 条原输入，0 条恢复提醒。A 连接断开 |
| A 已重启并恢复 | 在第 1 个恢复请求处保持连接 | 新进程对同一线程执行 `session/resume` | B 收到原输入和 `replay_complete`，执行被阻断。A 仍只有 1 个在途请求 |
| A 再次中断 | 强杀恢复进程，确认连接断开 | 另起新进程恢复同一线程 | B 再次回放并被阻断。两次均报告 `failed / unavailable / WorkspaceUnavailable` 和 `executionBlocked=true`，各观察 2 秒，无主请求或标题请求 |
| 原机阳性对照 | 以原身份再次恢复 | 核对同一线程及历史 | A 又获准 1 次。累计 3 个主请求，其中 2 个为恢复请求。累计 2 条恢复提醒，原输入仍只有 1 条 |

每次 B 进入前后核对会话 ID、工作区路径、归属、active / working、空 MQ、已保存消息 ID、角色、内容与排除标记。A 和 B 的工作目录绝对路径相同，但文件系统独立。两端各自使用受控模型，检查 A 在 B 观察期间是否仍在执行，避免将原进程失联造成的空窗判为互斥。

**环境。** 在同一物理宿主上用 QEMU 10.0.13 TCG 启动两台独立 Linux 虚拟机，各 2 个虚拟 CPU、800 MiB 内存、不同内核启动 ID。每台使用相同的 Peri 5.9.1 发行二进制、Python 3.13.5、psql 17.12 和独立回环模型。两机经 TCP 连接同一专用 PostgreSQL 17.12 实例。这是双虚拟机的真实进程测试，未模拟物理断电或网络分区。开始搭建时一次未等到首个模型请求，未进入跨机观察点。补齐客体运行环境后，以下结果只统计未修改脚本的两轮完整运行。

核对[发行标签](https://github.com/KonghaYao/peri/tree/c85b80e7b5e1d608855b9fc911324792a0004b6f)与 #826，机器归属查询、资源准入、原生远端执行校验和 v2 回放文件相同。恢复入口的 Board 子线程过滤等代码有差异。实验只用普通根线程。不能把 5.9.1 运行数据当成 #826 二进制的双机验收。

## 复验

在两台 Linux 机器上准备同一发行版、Python 3.10 以上和 psql。各自有独立可写的 `/tmp`，本机回环可用。为这一次测试建立专用空库，名称为 `peri_h075_` 后接随机的 32 位小写十六进制串。两边用相同账号直连同一个库，使用默认的 `public` schema，通过环境变量 `PERI_TEST_POSTGRES_URL` 提供连接，勿在命令行或日志写凭据。不使用连接复用代理。脚本会核对初始空库，只有 Peri 通过正常入口创建并写入会话，测试结束后专用库交给试验环境回收。

在两台机器的 `side-projects/harness-lean` 目录中相隔不超过 90 秒分别运行[双机脚本](../../scripts/durable_remote.py)。脚本为两端派生不同的测试用 `PERI_MACHINE_ID`，使用同名临时目录。两个角色都须完整退出且打印 `complete`。超时、会话无法打开或没有回放原输入均不算阻断成功。

```sh
# A
python3 -B scripts/durable_remote.py /absolute/path/to/peri owner
# B
python3 -B scripts/durable_remote.py /absolute/path/to/peri observer
```

[八项结论](report.md) · [本机互斥](Host.md) · [研究索引](../../Index.md)
