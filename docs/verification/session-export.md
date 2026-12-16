# 会话树导出复验

[F-SESSION-010 契约](../design/12-session-storage.md#导出会话树) · [验收映射](feature-acceptance.md) · [黑盒测试](../../scripts/verification/session_export.py)

## 如何复跑

在仓库根目录使用锁定工具链。远程测试只允许使用独立、可清理的测试数据库，凭据通过环境变量 `PERI_TEST_POSTGRES_URL` 提供。下列命令的 `--ignored` 仅运行 PostgreSQL 导出用例。

```sh
bash scripts/cargo-rmcp-patched.sh test --locked -p peri-resources --lib -- sessions::export::tests session_export
bash scripts/cargo-rmcp-patched.sh test --locked -p peri-resources --lib -- --ignored sessions::remote::session_export_tests
bash scripts/cargo-rmcp-patched.sh test --locked -p peri-tui --bin peri -- session
bash scripts/cargo-rmcp-patched.sh test --locked -p peri-tui --test cli_session_args --test meta_session_cli
CARGO_PROFILE_RELEASE_OPT_LEVEL=2 CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=32 \
    bash scripts/cargo-rmcp-patched.sh build --release --locked -p peri-tui --bin peri
python3 scripts/verification/session_export.py target/release/peri --case full --runs 3
```

Linux、Python 3.11+、可用的 `/proc` 与约 2.3 GiB 临时空间。单独运行 `--case smoke` 可快速检查范围与错误分支。`--case race` 在首次观察到写出后执行取消、创建同名文件，以及并发回滚重写、复用最大 rowid、修改标志和改变树成员。若错过了并发窗口，测试会失败。

## 核验方法

- 按 v15 实际读列与相关索引生成合成 SQLite 库，启用 WAL。测试逐行解码 JSONL，按每个线程的 rowid 顺序与独立快照比对 ID、正文、角色、投影、标志及结尾计数。检查继承快照是否精确保留，确认诱饵配置、凭证、待发内容未进入结果。默认导出前后检查 SQLite 数据版本。
- 覆盖隐藏和空节点、取消和失败状态、从子树起点导出、跨工作区、环、计数不符、UTF-8 断点与非法字节。检查私有文件权限、同名竞争、父路径错误、文件大小限制、Ctrl+C 和临时文件清理。单元测试另含一万层逆序父链与数据库连接归还。
- 各次启动独立 CLI 进程，耗时包括启动、只读打开、查树、读写、同步文件和发布。用 `wait4` 记录子进程峰值 RSS，按约 1 ms 周期观察第一次非空文件写入。生成数据与校验不计时。与同机 Python SQLite 增量 BLOB 顺序读取自有正文、缓冲写出并 `fsync` 交替执行。对照不查树、不编码 JSON、不写元数据，无法当作功能等价的替代。三次耗时取中位数，内存取最大值，缓存未清空。
- 优化构建使用上面的参数，和发行配置的体积优化、全程序 LTO 不同。结果不代表其他平台、真实用户分布、网络远程库或冷缓存。PostgreSQL 每个传输片段最多 64 KiB，服务端仍需处理单条完整字段。长期读事务可能延后 WAL 回收。应用层可请求取消，内核中已阻塞的写入或同步须等待系统返回。

## 本次测量

2026-12-16，基线 `d0f078b`，Linux x86_64，Rust 1.99.0，Python 3.12.16，Python SQLite 3.55.0。下表是收窄入口前使用合成数据实测的优化版 CLI，存储读取和 JSONL 写入算法未变。按 `--case long`、`single`、`dense`、`many`、`wide` 分组运行。下表中耗时、首次写出和对照均为三次中位数，RSS 为进程峰值最大值。比值按两列中位数相除，目标为不超过 1.5。

| 自有正文与会话规模 | 消息数 | 首次写出 ms | 总时间 ms | 对照 ms | 比值 | RSS MiB | 文件 MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 100 MiB 单会话 | 6,400 | 12.52 | 191.13 | 88.95 | 2.15 | 28.59 | 101.50 |
| 1 GiB 单会话 | 65,536 | 17.19 | 3,082.12 | 2,610.65 | 1.18 | 29.09 | 1039.38 |
| 单条 64 MiB 工具结果 | 1 | 7.36 | 80.87 | 47.98 | 1.69 | 29.25 | 64.00 |
| 20 万条短消息，每条 512 B | 200,000 | 12.64 | 2,205.40 | 645.49 | 3.42 | 28.50 | 144.72 |
| 65 个节点，另有 10 万个无关根 | 4,160 | 50.46 | 175.62 | 191.34 | 0.92 | 29.18 | 65.99 |
| 1 个根与 1,024 个后代 | 4,100 | 33.58 | 165.91 | 184.83 | 0.90 | 30.26 | 65.44 |

测试机的计时波动明显，单条 64 MiB 对照的三次耗时为 659.72、47.98、45.05 ms。100 MiB 在另一组三次样本中中位数为 213.41 ms，对照为 285.93 ms。上表统一使用与 1 GiB 连续测量的 100 MiB 样本。不能据此声称普遍达到相对耗时目标。

- 从 100 MiB 放大到 1 GiB，峰值 RSS 变化 +0.51 MiB。目标增幅不超过 8 MiB。
- 64 个后代各自的继承内容从 1 MiB 加到 2 MiB，默认文件两次均为 69,196,130 B。带 1 MiB 继承快照显式导出时为 136,323,896 B。
- 首次写出后另开连接追加一条 16 KiB 消息。1 GiB 组提交 7.481 ms，WAL 文件 53,592 B。1,024 个后代组提交 3.192 ms，WAL 文件 53,592 B。均为单次观测，输出与旧快照一致。回滚重写并复用消息位置的独立样本也通过。
- 本机 PostgreSQL 17.12，65 个节点、9,217 条消息、100 MiB 自有正文，其中 1 条 64 MiB。默认与附带继承分别运行三次，中位耗时 421.2 / 344.2 ms，客户端最大 RSS 24,792 / 25,556 KiB。每次逐行对照 SQLite，并确认去掉时间头后相同模式下的文件 SHA-256 相同。两个模式的时间差不能用来推断继承选项能加速。

## 性能分析

1 GiB 和两组多节点样本达到了耗时目标，100 MiB、单条 64 MiB 和短消息密集样本未达到。用同一存储入口和 16 槽通道，接收端只计数并丢弃事件，排除编码和落盘后进行三次独立测量。单条 64 MiB 和 100 MiB 的中位耗时分别为 37.38 ms 和 95.38 ms，说明编码和写出仍有成本。对 20 万条短消息，只读和交接事件已需 2.23 s，接近完整导出的 2.21 s。该组优先优化方向是减少每条消息的数据库取值与传输开销。读取和写出存在重叠，不能直接将两组计时相减求各阶段耗时。

本次保留标准 JSON 转义，在长文本中跳过整段不含转义字符的字节，写入器每次取走最多 16 个就绪事件。单条 64 MiB 前后中位时间为 99.47 / 80.87 ms，短消息为 2.28 / 2.21 s。该对照仅记录本机现象，不能排除缓存和调度波动。

## 命令行与存储回归

- 命令行覆盖默认和指定路径、子树、继承、同名冲突、参数错误与 Ctrl+C。导出入口位于命令行二进制，交互客户端不注册会话导出命令。
- 先前导出相关存储测试本地 7 项和独立 PostgreSQL 4 项通过。CLI 二进制单测 146 项、两个进程测试集 6 和 19 项通过。最后单独重编并运行写入器 5 项测试及上述优化版进程、数据库和压力测试。
- 资源库全跑发现两个无关的 Git 用例异常。一个时间阈值用例单独和整组复跑均通过。另一个 `test_worktree_path_discovery_rejects_unknown_option_echoes` 的脚本固定输出 `/tmp`，本环境该目录不存在，先返回了路径不可用。仅跳过此项复跑，629 项通过，120 项默认忽略。该用例仍应在标准 CI 中复核。
- 依赖分层、MCP 数据边界、TUI 组件、功能目录及本地链接检查通过。未验证 macOS、Windows 和跨网络 PostgreSQL，未运行全工作区 CI。
