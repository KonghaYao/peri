# rs-board 与 Peri 联调

使用 rs-board v0.93.0 的真实 vb。为避免消费现有任务，用临时工作区和独立的测试 HOME。先加载 Rust 工具链与依赖缓存。自动化用例使用模拟模型和真实标准流子进程。

```sh
unset PERI_BOARD_BIN
mise install --locked
mise exec -- vb --version
mise exec -- ./scripts/cargo-rmcp-patched.sh test --locked -p peri-acp --lib -- board coordinator --include-ignored --test-threads=1
# 中间件单测绕过宿主，单独传入解析后的绝对路径。
PERI_BOARD_BIN="$(mise which vb)" ./scripts/cargo-rmcp-patched.sh test --locked -p peri-middlewares --lib -- mcp::board --include-ignored
./scripts/cargo-rmcp-patched.sh test --locked -p peri-tui --lib -- board
bash scripts/check-mcp-data-boundary.sh
```

1. 关闭开关启动普通会话，检查工具目录、TUI 和后台进程都没有 Board。启用开关后新建本地会话，确认仅出现一个受管 `vb mcp --stdio`。覆盖不存在的二进制、伪造同名服务器和缺失工具目录。
2. 用 `task_create` 在 work 创建独立任务 A、C 与依赖 A 的 B。观察 A 与 C 在同一会话被并发认领并同时运行；B 在 A 完成后才被认领。共享同一非空 `resource` 的独立任务可先被认领，但须串行进入模型。审查模型上下文与 UI，均不得出现 proof。模拟重复提交同一写入键、旧认领结算和超长结果。
3. 同项目开另一会话观察变更，另一个项目应看不到这些任务。在两个窗口打开相同会话，只允许持锁者发起工作。关闭持锁窗口后观察接管。
4. Worker 运行时终止 vb，核对进程重连、原凭据恢复与事件补读。租约失效时禁止继续旧执行。再次打开会话不回放整段历史。
5. 在 TUI 检查任务筛选、全频道计数、任务表格/详情与只读「会话」查看，确认不显示活动、讨论、收件箱标签、未读徽标、升级提示或文本回复入口；重开与解除阻塞仍在任务的更多操作中。关闭会话后检查子进程回收。旧数据库应保持原样。

正式发布前在四个提供 vb 的平台分别验证已解压的 Peri 能通过 PATH 启动独立安装的 vb。上面的本机检查不证明跨平台、跨机器或网络文件系统上的并发行为。

## 冷启动、失败重试和 Review 打回

使用本分支编译的 peri。脚本通过 `PERI_BOARD_BIN` 指定待测的 vb，默认 PATH 查找由上面的宿主测试验证。以下脚本会创建临时项目、独立的 Peri 数据目录和本地 HTTP 模型端点，无需模型密钥。

```sh
python3 scripts/verification/board_continuity.py /absolute/path/to/peri /absolute/path/to/vb
```

脚本通过真实 ACP 启动宿主，通过另一个 vb stdio 客户端执行 Coordinator 动作。模型响应由本地脚本控制。默认保留原审批策略，每轮先发出带随机标记的助手消息，读取工作区的 Notes.txt，核对宿主附加的线程摘录，再根据真实工具结果提交证据。可另加 `--board-read`，仅在隔离测试会话内使用 bypass 模式改测 Worker 主动调用 Board 读取工具。检查每次模型请求中标记所属的消息角色，防止误把任务正文、公开回复或其他 Worker 的历史当成私有会话继承。

| 轮次 | 预期 |
| --- | --- |
| 实现 A 第 1 次 | 缺少 Notes 输入，失败 |
| 宿主重启后重开 A | 原会话带回上次的标记与失败原因，处理非空笔记 |
| 依赖 A 的 Review B | 独立只读会话，指出遗漏空笔记 |
| 换 Coordinator，原 A 修订 | 旧 epoch 被拒绝，正确版本带回打回原因及 A 的历史，长 Unicode 证据可完整拼回 |
| 解除 B 的阻塞 | B 只恢复自己的审查历史，验证修订并 PASS |

最终从本地 SQLite 只读核对隐藏子会话的数量、身份、父会话和工作状态。此用例覆盖真实持久化、进程重启和请求组装，无法评估模型自主决定何时打回与重试的能力。

## 前置证据回归

上述脚本创建 Review 时只传 needs 和独立审查指令。首轮检查实现结果是否自动出现，复审前先写入 260 条历史回复，再检查第二段证据的结束标记，验证本轮读取不依赖从头翻页。脚本不会把实现结论手动抄送给审查者。长 FAIL 和 PASS 必须分别保留在 blocked.reason 和 result 开头，分段证据附有摘要。另运行带 PERI_BOARD_BIN 的 peri-middlewares Board 测试，覆盖实际托管桥接、重连后 key 解析、紧凑列表、线程 ID 和完整证据读取。


单独验证并发时运行以下命令。三个 ACP 进程共用同一测试 Board。两个写任务都已领取，首个任务的模型请求保持未完成，使用不同资源的第三个任务应先完成。释放首个请求后，第二个写任务才可调用模型。

```sh
python3 scripts/verification/board_continuity.py /path/to/peri /path/to/vb --check-resources
```

单会话并发认领、16 个本地上限、同 resource 串行、依赖、租约/取消结算和观察者接管由 `peri-acp` 的 `board_consumer` 回归测试覆盖，运行 `mise exec -- ./scripts/cargo-rmcp-patched.sh test --locked -p peri-acp --lib -- board_consumer --test-threads=1`。

真实 ACP 单会话并发可用同一脚本验证：同一会话认领两个共享 `resource` 的任务和一个不同资源的任务；不同资源任务先并行进入模型，共享资源任务在前者释放后串行进入。

```sh
python3 scripts/verification/board_continuity.py /path/to/peri /path/to/vb --check-session-concurrency
```

使用同一条命令把最后一个参数换成 `--check-invalid-evidence`。脚本通过原生 MCP 写入非 PASS、空 PASS、缺段、错轮次、摘要不符、乱序和超预算的结果。下游任务必须在创建 Worker 会话及调用模型前进入 blocked。
