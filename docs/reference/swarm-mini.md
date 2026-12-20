# 在本机运行 Swarm Mini

Linux 可优先使用[原生发行包](../../deploy/peri-mini-native/README.md)，直接部署 Mini 与 Sandbox 并接入 [NSH](https://github.com/KonghaYao/peri-nsh)。构建和验收见[二进制发布说明](mini-native.md)。

Mini 给一个可信操作者提供本机 HTTP 和 SSE 接口。它与 Cluster 共享 Agent、会话与历史、消息队列、工具注册表和 HTTP 契约。Mini 在进程内调度，通过 PGX 在本机管理会话库和状态库，不需要 Rivet。要用容器部署，见 [Mini Compose](../../deploy/peri-swarm-mini/README.md)。多副本见 [Cluster](../../deploy/README.md)。

**先确定谁可以使用网关。** Mini 的部署密钥允许调用者在 `type=none` 会话内读写文件、运行本机命令，还可能触发插件、配置钩子和 stdio MCP。不同工作目录共享同一系统账号的权限。请使用专用普通账号，保持回环监听，只加载可信配置。不要把这个入口直接暴露到公网或交给不受信任的租户。

## 数据库选择

| 部署 | 数据库运行时 | 管理方式 |
| --- | --- | --- |
| Mini 本机和 Mini Compose | [PGX](https://pgx.dev/)（已更名为 [PGBoxDB](https://github.com/pgrundev/pgboxdb)，固定 0.2.0） | `pgboxdb serve` 在前台运行，创建无 TTL 的 `peri_session` 和 `peri_swarm_state` |
| Swarm Cluster | PostgreSQL 18 | 自管数据库或 [Cluster Compose](../../deploy/README.md) |

两种部署使用相同的 PostgreSQL 协议、SQL 存储代码和 schema。Mini 使用 PGX 自带的引擎，安装完整的 PGBoxDB 发行包即可。请核对 `pgboxdb --json version` 返回的版本。旧命令 `pgx` 和同名 PostgreSQL 下载器都不能用于本流程。

Mini 选用 `full` 持久化模式，保留正常停机前写入的会话。上游将 PGBoxDB 定位为本地开发和测试运行时。重要数据应独立备份。需要生产级数据库保障时使用 Cluster。

## 首次启动

1. 从源码启动时，在 Linux x86_64、Linux arm64 或 Apple Silicon macOS 准备 mise 和仓库的构建环境。将[模板](../../deploy/peri-swarm-mini/config/settings.example.json)中的模型、地址和凭据替换为可用值，保存到运行账号的 `~/.peri/settings.json`。已有配置直接沿用。
2. Linux 上的沙箱需要可用的 bubblewrap、socat、bash 和 ripgrep，macOS 使用 sandbox-exec。安装后可用 `mise -E mini exec -- peri-sandbox doctor` 核实本机条件。
3. 在仓库根目录运行以下命令。`-E mini` 额外安装 PGBoxDB 和 Sandbox，分平台下载地址和 SHA-256 见 [mise.mini.toml](../../mise.mini.toml) 和 [mise.mini.lock](../../mise.mini.lock)。脚本先在 PATH 查找 `peri-swarm`，再查仓库的 `target/release`。已有匹配的网关时可跳过构建。

```bash
mise -E mini install --locked
mise -E mini run cargo build --locked --release -p peri-swarm --no-default-features --bin peri-swarm
mise -E mini run mini preflight
mise -E mini run mini up
```

`up` 在前台保持运行。默认依次启动数据库、创建两个库、启动 Sandbox、执行网关结构预检并启动网关。两端健康检查及 `check-config --mini --probe` 成功后才报告就绪。新库的表由网关创建，当前 Swarm 状态库版本为 v5。

| 服务 | 本机地址 | 排障位置 |
| --- | --- | --- |
| PGX（PGBoxDB） | `127.0.0.1:5432` | `pgboxdb.log` |
| Sandbox | `http://127.0.0.1:8081` | `sandbox.log` 和 `/healthz` |
| Gateway | `http://127.0.0.1:8080` | `gateway.log` 和 `/healthz` |

在另一个终端运行 `mise -E mini run mini status` 或 `mise -E mini run mini logs`。重复执行 `up` 会检查已有实例的状态。按 Ctrl-C 或运行 `mise -E mini run mini down` 依次停止网关、本次启动的沙箱和 PGBoxDB。独立部署的 Sandbox 由原启动者管理。

## 数据与恢复

默认目录为 `$HOME/.local/state/peri-mini`。可以在首次运行前把 `PERI_MINI_DATA` 指向独立的绝对路径。后续所有管理命令使用同一个目录。

- `env` 权限为 0600，保存独立生成的 `PERI_SWARM_API_KEY` 与 `PERI_SWARM_BUN_TOKEN`。客户端只使用前者。手工传入网关密钥时，至少使用 16 个可见 ASCII 字节且不能包含空格。可用 `openssl rand -hex 32` 生成。已有短密钥需在升级前轮换，并同步更新客户端。模型供应商密钥不受此长度约束。
- `machine-id` 是持久 UUID，本机凭据 `pgboxdb-password` 与数据库目录 `pgboxdb/` 都需保密，后者保存两库，`workspace/` 与 `sandboxes/` 保存会话目录与沙箱数据，`artifacts/` 保存会话 artifacts 的 blob 与暂存目录 `.staging/`。停止服务后成组备份并妥善保护凭据和 settings。恢复时保留原绝对路径、账号权限和机器标识，启动后用会话 ID 查询历史。进程中断的未完成 turn 依照[会话恢复规则](swarm-agent-integration.md)结算。
- 同一状态库只允许一个 Mini 进程。切换部署模式前应停止原进程。早期 Mini 的原生 PostgreSQL 数据目录不能直接交给 PGBoxDB。保留原实例与备份，使用新的 `PERI_MINI_DATA` 初始化 Mini。启动器不会自动转换旧数据，迁移历史需单独验证逻辑导入结果。
- `down` 保留数据。**`mise -E mini run mini reset --yes` 会删除整个受管状态目录**，包括数据库、机器标识、凭据、工作区与 `artifacts/`（含 `.staging/`）。只在确认备份并完成停机后使用。目录中有挂载点或无法识别的条目时 `reset` 会拒绝执行。

## 工作区与能力

| 行为 | Mini | Cluster |
| --- | --- | --- |
| `environment.type=none` | 内置 workspace 以该会话的 cwd 执行 Read、Write 与 Bash | 关闭内置 workspace |
| `openai_hosted` | 绑定的远端 workspace 提供文件与终端工具，本机同类工具退出 | 同样路由到已绑定的 Sandbox |
| 插件、settings hooks、stdio MCP | 允许在宿主按会话配置装配 | 部署层关闭 |
| Cron | 从宿主驱动 tick，启用且仍有下次触发时间的计划、待投递和在途触发都会阻止空闲退役 | 关闭会话 Cron |
| 技能和看板 | 技能按会话配置与工作区派生。看板由 `coordinator-v1` 控制，默认关闭 | 仍受会话策略与部署关闭集约束 |

模式由启动入口选定。HTTP 请求不能切换部署策略。会话冻结时关闭的能力不会因迁到 Mini 自动放开。恢复到权限更窄的宿主时取两者交集。共享同一 Git 顶层目录的会话启用看板后可能共享看板。网页搜索、制品、工作流等仍需相应的服务、凭据或运行环境。Cron 需要宿主在线，不能靠计划唤醒已停止的网关。Linux 原生 Vault 有独立的运行和验收要求，Mini Compose 不提供 Vault。

`scripts/mini.py` 默认启用会话 artifacts。Mini Compose 使用独立入口，默认没有后端，
四条 REST 路由返回 `503 storage_unavailable`，也不注入上传工具。Python 启动器剥离继承的 `PERI_SWARM_ARTIFACT_*`，固定
`PERI_SWARM_ARTIFACT_BACKEND=fs`、`PERI_SWARM_ARTIFACT_ROOT=<数据目录>/artifacts` 与
`PERI_SWARM_ARTIFACT_STAGING_DIR=<数据目录>/artifacts/.staging`，并在启动时以 `0700` 创建
`artifacts/` 与 `artifacts/.staging/`；两者须由运行账号独占，组或其他用户有权限时启动器拒绝
继续（`chmod 700`）。配置了后端后，会话在 `session/new`/`session/resume` 注入内部
`swarm_artifacts`。直接调用裸名 `upload_artifact` 需配套 ACP 支持（§8.6）。四条会话 artifacts
REST 路由可用，但没有 REST 上传路由。blob 落在本地内容寻址目录，删除只删元数据行、blob 不回收，
没有 TTL/GC；单文件上限 `PERI_SWARM_ARTIFACT_MAX_FILE_BYTES`（默认 100 MiB），
`openai_hosted` 经沙箱文件桥流式读取时适用相同上限。详见[集成参考](swarm-agent-integration.md)
§2.7 与 §8.6。

## 离线预置与常见故障

断网前在目标机器完成上面的安装和构建。用 `mise -E mini where http:pgboxdb` 查看完整安装目录，保留其中的数据库引擎和初始化模板。仅复制 CLI 无法启动数据库。

Mini 的 `preflight` 和 `up` 都只使用预装依赖，保留 `--offline` 供旧命令使用。让 mise 本身离线运行需另外设置 `MISE_OFFLINE=1`。模型和外部工具仍按其配置访问网络。

```bash
export MISE_OFFLINE=1
mise -E mini exec -- pgboxdb --json version
mise -E mini run mini preflight --offline
mise -E mini run mini up --offline
```

| 症状 | 处理 |
| --- | --- |
| 缺 settings 或模型无法解析 | 检查运行账号、配置文件内容、活动 profile 及 provider 绑定 |
| 端口占用 | 用 `mini status` 和 `lsof -nP -iTCP -sTCP:LISTEN` 确认占用者。不要终止无关进程 |
| PGBoxDB 安装或初始化失败 | 检查版本、架构、系统库和完整的发行目录。确认运行账号可以创建本地 Unix 套接字，状态路径足够短。Linux x86_64 发行包需要 glibc 2.39 或更新版本 |
| 两库冲突或已有自定义 DSN | 取消外部 `PERI_SWARM_SESSION_STORE` 和 `PERI_SWARM_STATE_STORE`。自管数据库请按[网关手册](../../peri-swarm/README.md)直接启动服务 |
| 沙箱不可达、网关退出或停止超时 | 查看对应日志、状态库进程锁和依赖健康。等待本代退出，确认停止后再重试。不要删除状态文件强制接管 |

## 验证

`python3 scripts/test-mini.py` 验证进程管理（含固定 `PERI_SWARM_ARTIFACT_BACKEND`/`ROOT`/`STAGING_DIR`、剥离继承的 `PERI_SWARM_ARTIFACT_*` 与 `artifacts/`、`.staging/` 的 `0700` 权限校验）。将 PGBoxDB 0.2.0 和 Node 放入 PATH，准备好两个服务二进制并释放回环端口后，运行 `python3 scripts/verification/swarm_mini.py`，在临时目录用本地模型桩验证真实网关、会话、工作区工具、SSE 与重启恢复。脚本还会向真实托管环境上传文件，在重启后核对绑定及下载内容。在具备 SRT 运行条件的机器上加 `--hosted`，可进一步验证沙箱 worker 的 Read、Write 和 Bash。加 `--cron` 可用真实分钟时钟验证空闲保活、触发投递和删除任务后的退役。客户端调用和问答事件见[外部 Agent 接入指南](swarm-agent-integration.md)。

[PGX 验证记录](../verification/swarm-mini-pgx.md)列出了实测版本、数据库契约结果、环境限制与复验命令。
