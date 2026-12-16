# Peri Mini 与独立 Sandbox · mise 部署

适用于可信单用户的 Linux 主机。准备 mise 2026.12.1 或更高版本，推荐 Ubuntu 24.04。按服务主机的 CPU 选取发行 ZIP，核对可信渠道的 SHA-256，再解压至独立目录。可在同机分终端运行，也可按下表分机复制。保留每个目录的 mise.toml、mise.lock 和本地归档。无需 Docker、Rust 或 Peri 源码。

| 目录 | mise 安装内容 | 默认地址 | 进程所需凭据 |
| --- | --- | --- | --- |
| sandbox | 官方 peri-sandbox 0.2.1 | 127.0.0.1:8081 | PERI_SWARM_BUN_TOKEN |
| runtime | 本地 Mini 归档、Python、Node、完整 PGBoxDB 0.2.0 | 网关 127.0.0.1:8080，数据库 127.0.0.1:5432 | PERI_SWARM_BUN_TOKEN 和 PERI_SWARM_API_KEY |
| client（独立发布） | NSH 归档、Node | 连接 Mini 的 8080 端口 | 只给本机桥 PERI_SWARM_API_KEY |

## 安装

分别进入本机需要的 sandbox 或 runtime 目录，检查配置和下载源后执行以下命令。第二条通过 apt 安装宿主依赖，需要相应权限。以普通用户安装工具、运行应用。下载依赖需要网络，启动服务不再触发 PGBoxDB 安装。

```console
mise trust
mise bootstrap packages apply --manager apt
mise install --locked
```

Mini 的网关是 Rust 二进制，进程管理用 Python，Workflow 用 Node。PGBoxDB 需要可用的 Unix 域套接字和匹配的 glibc。Sandbox 需要 bubblewrap、socat 和可用的用户命名空间。系统包由发行版管理，工具归档由锁文件固定。升级时在新目录安装并保留旧目录。

通过本机密钥管理器向对应进程注入两份不同的随机密钥，建议每份用 32 字节的十六进制值。只将服务端口绑定在回环地址。Mini 密钥可授权在 Mini 主机执行操作，请勿写入配置仓库、共享命令历史或交给 TUI。两端的同名密钥必须一致。

## 启动 Sandbox

在 sandbox 目录，注入 PERI_SWARM_BUN_TOKEN 后运行。默认数据目录需预先存在且只供当前用户访问。自定义 PERI_SWARM_SANDBOXES_ROOT 时请创建对应的短绝对路径。

```console
mkdir -p -m 700 "$HOME/.local/state/peri-sbx"
mise run doctor
mise run serve
```

若 Mini 在另一台主机，在 Mini 主机上保持隧道，例如 `ssh -NT -o ExitOnForwardFailure=yes -L 127.0.0.1:8081:127.0.0.1:8081 user@sandbox-host`。默认 PERI_MINI_SANDBOX_URL 和 PERI_SANDBOX_PUBLIC_BASE_URL 都为 http://127.0.0.1:8081。启动前检查宿主隔离能力，doctor 通过后仍需按实际负载验证命令隔离。

## 启动 Mini

在 runtime 目录，已有模型配置时沿用 ~/.peri/settings.json。新部署可复制 settings.example.json 到这个路径，限制文件为本人可读写，替换模型、服务地址及密钥占位符。注入表中的两个变量后执行以下命令。

```console
mise run mini preflight
mise run mini up
```

等待 Mini ready。默认数据目录为 ~/.local/state/peri-mini-native，可用 PERI_MINI_DATA 指定。重启时沿用同一目录、凭据和 Sandbox 地址。外接 Sandbox 不可用时启动会报错。缺少工具时重新执行安装步骤，旧参数 --offline 仅保留命令兼容性。

## 连接独立 NSH

若 NSH 在第三台主机，在客户端保持到 Mini 的隧道，例如 `ssh -NT -o ExitOnForwardFailure=yes -L 127.0.0.1:8080:127.0.0.1:8080 user@mini-host`。客户端源码、独立安装与 [环境变量说明](https://github.com/KonghaYao/peri-nsh/blob/main/docs/environment-variables.md) 见 [KonghaYao/peri-nsh](https://github.com/KonghaYao/peri-nsh)。在单独的 client 目录使用匹配该客户端归档的 mise 配置。PERI_NSH_MINI_URL 默认为 http://127.0.0.1:8080，PERI_NSH_ENVIRONMENT 默认为 openai_hosted。

```console
mise trust
mise install --locked
mise run bridge --cwd /path/to/project
```

另开终端在 client 目录运行 `mise run tui`，填写本机桥显示的端口和临时配对码。项目路径不会自动挂载到远程 Sandbox。MCP 插件由 Mini 连接。

## 维护

在 runtime 目录另开终端，使用原有环境执行 `mise run mini status`、`mise run mini logs` 或 `mise run mini down`。停 Mini 不会关停独立 Sandbox。升级前先排空会话，按 Mini、Sandbox 顺序停机，成组备份两端数据、凭据和模型配置。回滚时使用原发行目录及同一时间点的备份，先恢复 Sandbox，再恢复 Mini，核对会话和工作区文件。
