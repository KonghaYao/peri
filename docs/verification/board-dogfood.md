# rs-board 与 Peri 联调

使用支持 `mcp --stdio` 的真实 vb。为避免消费现有任务，用临时工作区和独立的测试 HOME。先加载 Rust 工具链与依赖缓存。自动化用例使用模拟模型和真实标准流子进程。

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
2. 用 `task_create` 在 work 创建 A 与依赖 A 的 B。观察 A 先被认领，完成后 B 才被认领。审查模型上下文与 UI，均不得出现 proof。模拟重复提交同一写入键、旧认领结算和超长结果。
3. 同项目开另一会话观察变更，另一个项目应看不到这些任务。在两个窗口打开相同会话，只允许持锁者发起工作。关闭持锁窗口后观察接管。
4. Worker 运行时终止 vb，核对进程重连、原凭据恢复与事件补读。租约失效时禁止继续旧执行。再次打开会话不回放整段历史。
5. 在 TUI 检查任务筛选、当前页计数、线程与回复、收件箱、阻塞与解阻。关闭会话后检查子进程回收。旧数据库应保持原样。

正式发布前在四个提供 vb 的平台分别验证已解压的 Peri 能通过 PATH 启动独立安装的 vb。上面的本机检查不证明跨平台、跨机器或网络文件系统上的并发行为。
