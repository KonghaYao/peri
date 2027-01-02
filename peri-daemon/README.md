# peri-daemon

用一个可执行文件在后台保留 Peri TUI 和 Swarm Mini 交互宿主。首次启动的目录就是工作目录。关掉终端再从别处接入，任务、草稿和待审批请求仍在原进程里。

## 使用

在 Unix 上从仓库根目录构建，把 `peri-daemon` 放进自己的 PATH。

```sh
./scripts/cargo-rmcp-patched.sh build --locked -p peri-daemon
export PATH="$PWD/target/debug:$PATH"
```

在目标项目里运行 `peri-daemon`。首次进入时按原有配置向导操作。按 `Ctrl+]` 离开，换个目录运行 `peri-daemon resume`。新终端会接管输入，原终端回到 shell。异地使用时先通过 SSH 登录原机器的同一用户。

启动时沿用 Peri TUI 的 `Bypass` 模式。如需审批敏感工具，先从 `Bypass` 按一次 `Shift+Tab` 切换到 `Default`，再提交任务。断开终端不会改变已选模式。

| 需要 | 命令 |
| --- | --- |
| 启动并进入，已有实例时接回原界面 | `peri-daemon` |
| 只在后台启动，保留已有终端连接 | `peri-daemon start` |
| 查看两个进程号、工作目录和连接状态 | `peri-daemon status` |
| 结束工作台 | `peri-daemon stop` 或在 TUI 输入 `/exit` |

`resume` 只接回存活的进程。停止或重启机器后，重新运行 `peri-daemon` 并从 TUI 的历史列表选择已保存的会话。

Rust 调用方使用 [`peri_daemon::Daemon`](src/lib.rs)。`start` 的参数是已构建的 `peri-daemon` 可执行文件路径。连接范围、单用户限制及终端恢复边界见[设计说明](../docs/design/50-tui-data-flow.md#后台终端与重新接入)。

## 本机验证

在 Linux 上构建后，使用 Python 3.11 以上、`pyte==0.8.2` 和 Node 运行。脚本使用临时 HOME 和本地模拟模型，实际启动伪终端、宿主、会话库及文件工具。

```sh
./scripts/cargo-rmcp-patched.sh test --locked -p peri-daemon --lib
PATH="$PWD/target/debug:$PATH" python3 -B scripts/verification/peri_daemon.py
```
