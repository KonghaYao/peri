# Rust Sandbox Vault 运行时

> **验证范围**　Vault 专用工作区仅在 Linux 委派 cgroup v2 环境做过[有限验证](../verification/peri-sandbox-native-vault.md)。生产启用尚未开放。[Mini Compose](../../deploy/peri-swarm-mini/README.md) 未配置 Vault，以下步骤用于本机专项验证。

Vault 挂载与凭据密文由 Swarm 的 PostgreSQL 状态库管理。Vault Workspace 由同机的 Rust `peri-sandbox` 持有，普通 Sandbox API v1 与 Vault 私桥分别监听 TCP 和 Unix socket。Herdr 的远端执行池接收普通工作区。Vault 在主控 Linux 宿主的委派 cgroup v2 执行。

| 边界 | 约定 |
| --- | --- |
| 私桥 | Swarm 与 Sandbox 使用同一 UID。目录 0700，socket 0600，连接同时校验 peer UID、Bearer 与私有协议版本。握手只匹配固定版本的内嵌 Rust SRT 构建。 |
| 归属 | `env_vlt_…` 的预留记录保存原会话、根会话、Sandbox ID 对应目录及代数。普通根、Vault 根和 socket 目录分开配置。 |
| 许可 | reserve 和 prepare 各用独立 operation ID。prepare 颁发 30 秒的一次性许可，绑定启动周期、fence epoch、归属、挂载代及出站计划。操作重放可查询收据。 |
| 凭据 | 私桥用有界 `PVF1` 接收值，在内存核对精确名称集合并转为 `SRTS1`。SRT 用继承的只读 pipe FD 取值，子进程只收到占位符。 |
| 网络 | 部署配置同时限定精确连接端点和可注入主机。TLS 代理拒绝歧义请求目标，只替换 `Authorization` 与 `X-API-Key` 中实际提供的占位符。受保护响应在预算内检查后整体发送，触及限制返回 502。每次启动的出站 CA 私钥位于独立的私有 tmpfs。 |
| 停止 | 启动器在 exec 前加入专用 cgroup。fence、关闭与回收等待整个组清空和删除。失败保留未确认状态。关闭预留保留工作区。 |

## Linux 本机验证

- 让 Sandbox 服务运行在非 root 的 Linux cgroup v2 委派范围中。普通工作区可在同一进程正常启动。[Linux cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html)
- Sandbox 设置独立的 `PERI_SANDBOX_VAULT_ROOT`，并与 Swarm 使用相同的 `PERI_SANDBOX_VAULT_SOCKET` 路径和桥凭据。默认 socket 路径为 `/run/peri-vault/v.sock`。
- 出站 CA 使用私有 tmpfs。缺省目录是 `/run/user/<uid>/peri-vault-ca`，也可通过 `PERI_SANDBOX_VAULT_CA_ROOT` 指定。
- Sandbox 配置使用现有 profile 的 `allowedDomains` 与 `vaultCredentialHosts`，后者为允许注入的精确主机。Swarm 设置 `PERI_SWARM_VAULTS_ENABLED`、Vault 主密钥和 TLS 配置。
- 按 PGX（`pgboxdb`）、Sandbox、Swarm 的顺序启动。带 Vault 的 Sandbox 使用默认 SRT。显式裸跑与 Vault 配置同时出现时返回启动错误。

## 数据接管

停机并确认全部专用范围退出后，核对 Swarm 状态库绑定、Vault 根中的预留日志和 cgroup 归属。原根已独立且归属证明匹配时，Rust 直接读取已有 `vault-reservations.json`，保留原 ID、挂载代和目录。原普通根与 Vault 共用时，须先离线分离并核对绑定路径和范围归属。Rust 对归属不明的状态拒绝接管。干净关停证明允许下次在重新委派的范围中接回工作区。

[Mini 本机启动](../reference/swarm-mini.md) · [Vault 源码](../../peri-sandbox-service/src/vault/) · [Vault 验收](../verification/peri-sandbox-native-vault.md)
