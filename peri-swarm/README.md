# peri-swarm

peri-swarm 提供 OpenAI Managed Agents 兼容的 HTTP 和 SSE 接口。Mini 通过本地目录调度会话，Cluster 使用 Rivet 寻址。两者都经同一套应用服务、会话执行器和进程内 Peri ACP Host 执行。已有 Peri 的模型解析、工具策略、消息和子 Agent 能力沿用原有实现。

Cluster 使用 PostgreSQL 18，Mini 使用 [PGX（PGBoxDB）](../docs/reference/swarm-mini.md#数据库选择)。两者通过 PostgreSQL 协议分别连接会话库和状态库，同一实例可以承载两库。Hosted 工具另需 Rust `peri-sandbox` 托管的 workspace MCP。使用 `environment=none` 的本地模拟可直接参阅[多副本故障测试](scripts/distributed/README.md)与[两版 SDK 回归](scripts/sdk_sessions/README.md)。接口范围与错误约定见[兼容性说明](../docs/design/61-swarm-managed-api.md)。

- **接入**：[启动顺序](#启动顺序)、[Node SDK 示例](#node-sdk-同会话追问与续读)；使用者视角的单一入口见 [外部 Agent 接入指南](../docs/reference/swarm-agent-integration.md)。
- **实现契约**：[Peri Swarm 设计](../docs/design/60-swarm-host.md)；[生产拓扑](#生产部署拓扑目标)仅为目标。
- **验收**：[本地环境](../docs/verification/peri-swarm-local-dev.md)、
  [追问、空闲回收与宿主中断](../docs/verification/peri-swarm-local-followup-2026-11-23.md)、
  [状态库 PostgreSQL 迁移](../docs/verification/peri-swarm-postgres-state-2026-11-24.md)、
  [#651 环境文件与 MCP direct](../docs/verification/swarm-issue-651-2026-12-01.md)、
  [1000 并发空 session](../docs/verification/peri-swarm-1000-concurrent-sessions-2026-11-27.md)
  （空会话建连 ≠ 千 Agent 同时推理；后者无验收）。

以下说明适用于源码构建与手工运行。Agent CLI 的 `agent-v*` 发布资产不含 Swarm 服务二进制，同一标签另行发布 Mini OCI 镜像。
Swarm 的 OpenAI 兼容客户端使用 npm `openai`，不是 `@peri-code/sdk`。本文是操作手册，
字段和错误码以设计、源码与契约测试为准。

## 在本机启动 Mini

已准备两个服务二进制与模型配置时，在仓库根目录执行 `mise -E mini install --locked` 后运行 `mise -E mini run mini up`。启动、离线预置与备份见[本机手册](../docs/reference/swarm-mini.md)，容器配置见 [Mini Compose](../deploy/peri-swarm-mini/README.md)。

Mini 面向单个可信操作者。网关按会话 cwd 提供本机文件和终端工具，允许插件、stdio MCP、settings hooks 及 Cron。网关密钥可授权本机命令执行。请保持默认回环监听。Cluster 关闭这些来源，已有会话的关闭集也继续生效。托管工作区只保留远端文件和终端工具。Cron 还有下次触发、待交付或正在执行时，Mini 会保留宿主。

根会话的 AskUserQuestion 通过 `required_actions` 发出表单，客户端用同一会话的 `POST .../events` 回答。请求结构、取消与去重规则见[接入指南](../docs/reference/swarm-agent-integration.md)。

## 前置

- macOS（SRT 走 `sandbox-exec`）或带 `systemd-run --user` 的 Linux；非 root。
- 支持 PostgreSQL 协议的数据库及可建表、读写的账号；**两个**数据库（会话库 + 状态库）。
- Rust（仓库补丁脚本）、Node >= 22.12。
- 沙箱内运行的 Peri 二进制：`./scripts/cargo-rmcp-patched.sh build --locked -p peri-tui --bin peri`（产物 `<repo>/target/debug/peri`）。
- 本机 8080 若被占用，同时改 `PERI_SWARM_BIND` 和 SDK 的 `baseURL`；不要只改一处。

## 构建

Rust 二进制必须经补丁脚本构建；直接 `cargo run -p peri-swarm` 会在依赖解析阶段失败。

```bash
./scripts/cargo-rmcp-patched.sh build --locked -p peri-swarm

# openai_hosted 会话还需要
./scripts/cargo-rmcp-patched.sh build --locked -p peri-tui --bin peri
```

## 环境变量（网关）

`src/main.rs` 只走 `BootstrapConfig::from_env`（`src/bootstrap.rs`）。下表是该入口实际
读取的变量；缺必填项直接启动失败，不回退本地 SQLite。

| 变量 | 必填 | 模块（读取 → 使用） | 说明 |
| --- | --- | --- | --- |
| `PERI_SWARM_API_KEY` | 是 | `src/bootstrap.rs` → `src/config.rs::DeploymentApiKey`；`src/http/auth.rs` 校验 | 至少 16 个可见 ASCII 字节，不能含空格。已有短密钥需先轮换，不回显密钥 |
| `PERI_SWARM_BIND` | 否 | `src/bootstrap.rs` → `src/config.rs::parse_bind` | 默认 `127.0.0.1:8080`；非 loopback 需同时开 `PERI_SWARM_BIND_ALLOW_NON_LOOPBACK` |
| `PERI_SWARM_BIND_ALLOW_NON_LOOPBACK` | 否 | `src/config.rs::parse_bind_allow_non_loopback` → `parse_bind`（`BootstrapConfig` 与 `SwarmConfig` 共用）；启动日志 | 默认关；`1/true/yes/on` / `0/false/no/off`，其他值启动失败；开启后 WARN：Bearer 是唯一鉴权、TLS 由入口终止 |
| `PERI_SWARM_SESSION_STORE` | 是 | `src/bootstrap.rs` → `src/actor/runtime.rs::SessionStoreDeployment` | PostgreSQL DSN，可包含用户名、密码和 TLS 参数 |
| `PERI_SWARM_STATE_STORE` | 是 | `src/bootstrap.rs` → `src/store/postgres/mod.rs::SwarmStateStore` | Swarm 状态库 PostgreSQL DSN；必须与会话库指向**不同数据库**（同实例允许）；库须为空或具有可识别的 `swarm_meta` 状态库 v1/v2/v3/v4/v5，否则启动失败 |
| `PERI_SWARM_STORE_ENGINE` | 否 | `src/bootstrap.rs` → `src/actor/runtime.rs::SessionStoreDeployment` | 默认 `postgres`；只影响会话库 |
| `PERI_SWARM_RIVET_ENDPOINT` | 否 | `src/bootstrap.rs::rivet_config` → `rivetkit::ServeConfig.endpoint` | 默认 `http://127.0.0.1:6420`；只接受明文 `http`、显式端口（写出的默认端口如 `:80` 也算），无 userinfo/query/fragment，path 为空或 `/`；字面 IP 只接受环回/RFC1918/ULA/link-local，域名不解析；`https` 拒绝 |
| `PERI_SWARM_RIVET_TOKEN_ENV` | 视 endpoint | `src/bootstrap.rs::rivet_config` 校验变量名；`RivetConfig::resolve_token`（`run()` 一次取值）→ `ServeConfig.token` | **变量名**，不是 token 值；非 loopback endpoint 必填 |
| `PERI_SWARM_RIVET_NAMESPACE` | 否 | `src/bootstrap.rs::rivet_config` → `ServeConfig.namespace` | 默认 `default`；非空、无空白、≤128 |
| `PERI_SWARM_RIVET_POOL` | 否 | `src/bootstrap.rs::rivet_config` → `ServeConfig.pool_name` | 默认 `peri-swarm`；规则同上 |
| `PERI_SWARM_RIVET_ENGINE_SPAWN` | 否 | `src/bootstrap.rs::RivetEngineSpawn::rivetkit_mode` → `ServeConfig.engine_spawn`；`preflight_external_engine` | 默认 `always`；`always`/`auto` 只允许 loopback；非 loopback 必须 `never`，启动前 5s TCP 预检 |
| `PERI_SWARM_MACHINE_ID` | 是 | `src/bootstrap.rs` → `src/actor/service.rs::ActorServiceConfig`；`RemoteWorkspaceEnvironment` | 稳定机器 UUID |
| `PERI_SWARM_WORKSPACE_ROOT` | 是 | `src/bootstrap.rs`；`src/domain/workspace.rs::resolve_cwd`（`src/http/handlers.rs` 调用）；`src/actor/runtime.rs` | 绝对、规范化目录；macOS 用 `/private/tmp` |
| `PERI_SWARM_MODEL` | 否 | `src/bootstrap.rs` → `src/actor/service.rs::ActorServiceConfig.model` | 部署级默认模型 |
| `PERI_SWARM_SETTINGS_JSON` | 否 | `src/bootstrap.rs` 校验 JSON → `src/actor/service.rs::ActorServiceConfig.settings_json`；`src/actor/runtime.rs` | providers/profiles 与 `config.active_alias` |
| `PERI_SWARM_SETTINGS_PATH` | 否 | `src/http/openai.rs::OpenAiPassthrough::from_env_map` | settings 文档路径；仅 OpenAI 直通读取，优先于 `PERI_SWARM_SETTINGS_JSON`。开启直通但路径不可读时启动失败 |
| `PERI_SWARM_OPENAI_PASSTHROUGH` | 否 | `src/http/openai.rs` | 默认关；开启后注册 `/v1/chat/completions` 与 `/v1/models`，关闭时两条路由返回 `404 passthrough_disabled` |
| `PERI_SWARM_SANDBOX_BASE_URL` | 否 | `src/bootstrap.rs` → `SandboxClientConfig`；`src/sandbox/client.rs` | 沙箱服务地址；设置后必须同时提供 Bearer；缺省不启用 hosted 环境 |
| `PERI_SWARM_SANDBOX_BEARER_ENV` | 否 | `src/bootstrap.rs` 校验变量名并取值 → `SandboxClientConfig.token`；`src/sandbox/client.rs` 使用 | 变量名；与 `PERI_SWARM_BUN_TOKEN` 互斥 |
| `PERI_SWARM_SANDBOX_ALLOW_NON_LOOPBACK` | 否 | `src/bootstrap.rs` → `src/config.rs::parse_sandbox_allow_non_loopback` → `validate_sandbox_url` | 默认关；跨容器/Compose 服务名需要开启。开启后仍只接受 `http`、显式端口、loopback/RFC1918/ULA/link-local 字面地址或内部域名；`0.0.0.0`、`::` 与公网字面地址拒绝 |
| `PERI_SWARM_BUN_TOKEN` | 否 | `src/bootstrap.rs` → `SandboxClientConfig.token`；`src/sandbox/client.rs` | 沙箱外层 Bearer 值；设置 base URL 时必填（与上一变量二选一）。名字沿用已移除的 Bun 服务，与 peri-sandbox-service 共享 |
| `PERI_SWARM_ARTIFACT_BACKEND` | 否 | `src/config_artifacts.rs` → `src/config.rs` / `src/bootstrap.rs`；`src/bootstrap/launch.rs::build_artifacts` | `fs` 或 `s3`；未设置且没有任何其它 `PERI_SWARM_ARTIFACT_*` 时 artifacts 关闭（四条 REST 路由 `503 storage_unavailable`，不注入 `upload_artifact`），设置其它 artifact 变量但缺 BACKEND 拒绝启动；`s3` 需要构建含 `artifacts-s3` feature（默认 `full`/`rivet` 包含；`--no-default-features` Mini 构建仅 `fs`） |
| `PERI_SWARM_ARTIFACT_ROOT`、`PERI_SWARM_ARTIFACT_STAGING_DIR` | 视后端 | 同上 | `fs` 必填 `ROOT`（绝对专用目录，不能含 `..`/NUL，不能是文件系统根）；`STAGING_DIR` 在 `fs` 缺省 `<root>/.staging`、在 `s3` 必填；路径规则同上 |
| `PERI_SWARM_ARTIFACT_MAX_FILE_BYTES`、`PERI_SWARM_ARTIFACT_READ_CONCURRENCY`、`PERI_SWARM_ARTIFACT_IO_TIMEOUT_MS` | 否 | 同上 | 单次上传上限默认 100 MiB（`1..=1073741824`）；列表页 live `stat` 并发默认 8（`1..=64`）；单次 blob 操作超时毫秒默认 10000（`1..=120000`）；逐键非法或越界拒绝启动 |
| `PERI_SWARM_ARTIFACT_S3_BUCKET`、`PERI_SWARM_ARTIFACT_S3_REGION` | `s3` 必填 | 同上 | 非空、无空白或控制字符；bucket ≤255 字符、region ≤64 字符 |
| `PERI_SWARM_ARTIFACT_S3_ENDPOINT`、`PERI_SWARM_ARTIFACT_S3_PREFIX`、`PERI_SWARM_ARTIFACT_S3_FORCE_PATH_STYLE` | 否 | 同上 | ENDPOINT 仅限 HTTPS、带 host、无 userinfo/query/fragment；PREFIX 去掉首尾 `/` 后各段不能为空/`.`/`..`；FORCE_PATH_STYLE 缺省 `true`，接受 `1/true/yes/on` 与 `0/false/no/off` |
| `PERI_SWARM_ARTIFACT_S3_ACCESS_KEY_ID_ENV`、`PERI_SWARM_ARTIFACT_S3_SECRET_ACCESS_KEY_ENV`、`PERI_SWARM_ARTIFACT_S3_SESSION_TOKEN_ENV` | 否 | 同上 | 凭据**变量名**选择器，前两项缺省 `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY`（必须不同），token 选择器可选；选择器须是合法环境变量名、不能指向上述任一 `PERI_SWARM_ARTIFACT_*` 配置，目标值必填（token 可选）、非空且无空白/控制字符；选择器与值不进入 `Debug` 或错误文本 |
| `PERI_SWARM_SSE_HEARTBEAT_MS` | 否 | `src/config.rs::parse_sse_heartbeat`（bootstrap 调用）→ `src/http/handlers.rs` / `src/http/sse.rs` | `1..=600000`，默认 `15000`；非法值启动失败 |
| `PERI_SWARM_SESSION_IDLE_SECS` | 否 | `src/config.rs::parse_session_idle` → `src/bootstrap/modes.rs::LocalOptions` | Mini 空闲退役秒数，默认 `300`；`0` 关闭；非负整数，非法值启动失败；Cluster 忽略（Rivet 负责 actor sleep） |
| `PERI_SWARM_STATS_INTERVAL_SECS` | 否 | `src/config.rs::parse_stats_interval` → `src/bootstrap/maintenance.rs` | 周期运行状态快照秒数，默认 `60`；`0` 关闭周期日志；非负整数，非法值启动失败。关闭时仍在 `host_stop` 之后输出一次 `shutdown` 快照 |

运行状态快照固定为 `report_version: 1` 的 JSON（`src/observability/snapshot.rs`），每行
`tracing::info!` 目标 `peri_swarm::maintenance`；字段只含计数、枚举与进程事实，不包含
`logicalId`、root session、工具名、URL 或凭据。Mini 报告目录 gauge，Cluster 的目录字段为
`null`；会话库连接池不可观测，固定 `null`。

Vaults 另读 `PERI_SWARM_VAULTS_ENABLED`、`PERI_SWARM_VAULT_KEY_ENV`、
`PERI_SANDBOX_VAULT_SOCKET`（Rust 网关与 `vault-drain`）与
`PERI_SWARM_VAULT_TLS_CERT_FILE`/`_KEY_FILE`；离线维护
另用 `PERI_SWARM_VAULT_NEXT_KEY_ENV`。有效值、默认名与消费入口以
[环境变量标准](../docs/standards/environment-variables.md#swarm-vaults) 为准；密钥值
只注入维护进程或网关，不写入本文、Compose 渲染结果或诊断输出。

会话 artifacts 另读 14 个 `PERI_SWARM_ARTIFACT_*`（见上表）。未设置
`PERI_SWARM_ARTIFACT_BACKEND` 且没有其它 artifact 变量时 artifacts 关闭；设置了其它
artifact 变量却缺少 BACKEND 拒绝启动。`fs` 需要绝对专用的
`PERI_SWARM_ARTIFACT_ROOT`，暂存目录缺省 `<root>/.staging`；`s3` 需要构建含
`artifacts-s3` feature（默认 `full`/`rivet` 包含）以及必填的 staging、bucket、region，
凭据经 `*_ENV` 选择器按变量名读取，选择器与值都不进入 `Debug` 或错误文本。Mini 启动器
剥离继承的 `PERI_SWARM_ARTIFACT_*` 并固定本地 `fs` 后端（见
[本机指南](../docs/reference/swarm-mini.md)）。默认值、范围与消费入口以
[环境变量标准](../docs/standards/environment-variables.md#swarm-启动与部署) 为准。

- `PERI_SWARM_STORE_TOKEN_ENV`（Loom 时代的状态库 token 变量）已删除；旧部署残留的
  同名变量不会被读取，可原样保留以便回退。
- 未配置 `PERI_SWARM_SANDBOX_BASE_URL`（或缺少 Bearer）时，
  `environment.type=openai_hosted` 在创建会话时显式失败；`type=none` 不受影响。
- `src/config.rs` 另有 `PERI_SWARM_STORE_LOCATOR`、`PERI_SWARM_STORE_CREDENTIAL_ENV`、
  `PERI_SWARM_MODEL_CREDENTIAL_ENV`，只用于 `SwarmConfig::from_env` 的独立调用/测试；
  网关进程入口不读它们。
- `peri-swarm/tests/it/state_store_test.rs` 使用同样的两个 DSN 变量（`PERI_SWARM_SESSION_STORE`
  / `PERI_SWARM_STATE_STORE`），`#[ignore]`，未设置时干净跳过。
  `state_store_agent_sessions_test.rs` 同为 ignored，但显式 `--ignored --exact` 运行时缺这两个
  变量会明确失败，不以 skip 产生绿色证据。
- 状态库的 PostgreSQL 契约测试用 `PERI_TEST_POSTGRES_URL`（先例见
  `peri-resources` 的 PostgreSQL 夹具），同样 `#[ignore]`，每个用例建独立 schema。
- Rivet 与 bind 的六个变量不设置时，endpoint/token/namespace/pool/spawn 与旧常量逐字节
  一致；token 值只在 `run()` 解析一次，不进入 `Debug`、启动日志或错误消息。
- 沙箱服务自身的完整变量清单见
  [环境变量标准](../docs/standards/environment-variables.md#peri-sandbox-原生执行服务)。
- 托管会话默认随主轮发起自动标题与下一步预测两个辅助模型请求。开关写在
  `PERI_SWARM_SETTINGS_JSON`（或注入的 settings）的 `config.meta_harness`：
  `"SessionTitle": false`、`"Prediction": false` 分别关闭。缺省 / `true` 开启；
  值在会话准入时冻结，配置改动只影响新会话，旧配置与旧冻结块默认开启。
  关闭后不产生对应请求，手动命名与主轮执行不受影响。机制见
  [MetaHarness 设计](../docs/design/03-meta-harness.md)。

相邻进程变量（不是 `peri-swarm` 读取）：

| 变量 | 读取方 | 用途 |
| --- | --- | --- |
| `RIVETKIT_ENGINE_AUTO_DOWNLOAD` | `rivetkit` engine spawn | 首次按需拉起 6420 |
| `PERI_PATH` | `peri-sandbox` | 沙箱内 Peri 二进制 |
| `PERI_SWARM_IDLE_MS` | `peri-sandbox` | 空闲回收，`0` 关闭 |

## 配置预检（`check-config`）

`peri-swarm check-config` 与启动入口共用 `BootstrapConfig` 解析，但只读：不绑定端口、不打开
迁移、不启动调度器、不建会话、不初始化遥测。报告与错误只选择非 secret 字段（变量名、布尔、
枚举、状态库/会话库的 `target()` 与固定原因），不含 API key、DSN 凭据、沙箱/Vault token、
settings 密钥或会话身份。

```bash
# 结构校验（默认不触库；不可达 DSN 也返回完整报告，exit 0）
peri-swarm check-config --mini
peri-swarm check-config --mini --json > baseline.json

# 主动探测全部只读：状态库当前 schema、会话库 SELECT 1、sandbox GET /healthz、
# Rivet/OTLP TCP、Vault 既有握手；每项 3–5s，不重试
peri-swarm check-config --mini --probe --json

# 只比较 check id/status 与 capabilities；基线 ok、当前 missing/invalid/failed
# 或 capability 从 true 变 false 才 regression，地址/凭据差异不参与
peri-swarm check-config --mini --json --compare baseline.json
```

`--json` 输出稳定 `report_version: 1` 到 stdout，对比诊断与基线错误写 stderr。退出码：

| 状态 | 含义 | 退出码 |
| --- | --- | --- |
| `ok` / `skipped` / `unverified` | 结构通过、模式无此项、未选择探测 | 0 |
| `missing` / `invalid` / `failed` | 必填缺失、值/组合非法、`--probe` 失败 | 1 |
| `--compare` regression | 基线存在、当前能力/检查退化 | 1 |

解析在首个错误处停止（与启动一致），此时报告只含 `config.parse`、`source` 指向变量名和固定
原因。`--probe` 的状态库探测要求**当前** `swarm_meta` schema；空库或旧版本会如实报 `failed`，
本命令不会替它建表或升级。完整字段与退出码见
[验证记录](../docs/verification/swarm-65-p5-telemetry-maintenance.md#5-s4配置预检)。

## 启动顺序

下方是手工运行 Cluster 的准备步骤。Mini 使用 [PGX 本机编排](../docs/reference/swarm-mini.md)或 [Mini Compose](../deploy/peri-swarm-mini/README.md)，两者自动创建双库。

```mermaid
flowchart LR
  BUILD["构建网关"] --> DB["PostgreSQL<br/>会话库 + 状态库"]
  DB --> GW["启动网关<br/>:8080"]
  BUILD --> SBX["Rust 沙箱服务<br/>:8081"]
  GW -.->|"hosted"| SBX
```

### 1. PostgreSQL（会话库 + 状态库）

两个独立数据库，可以在同一**进程/实例**上（推荐本地与小型部署：一个 Postgres、两个
库；不要为了「双库」再起第二套实例）。会话库由 `peri-resources` 的 Peri schema 管理，
状态库由网关自己建表并记录 `swarm_meta`；两者互不探测对方的 schema。

连接池预算（单网关进程）：状态库 SQLx pool 默认 `max_connections = 8`
（`peri-swarm/src/store/postgres/mod.rs`）；会话库共享 facade 为 `32`
（`peri-swarm/src/bootstrap/stores.rs`）。同一 Postgres 上为两库合计时，实例
`max_connections` 需覆盖「网关副本数 ×（8 + 32）+ 运维余量」；会话代际重连期间
同一副本可能短暂叠旧池与新池，预算勿贴死稳态上限。不要按「两套实例」翻倍规划。

```bash
# 示例：本地 PostgreSQL 18（端口按你的实例改）
docker run -d --rm --name peri-swarm-pg \
  -e POSTGRES_USER=peri -e POSTGRES_PASSWORD=peri -e POSTGRES_DB=postgres \
  -p 127.0.0.1:55432:5432 postgres:18-alpine
docker exec peri-swarm-pg createdb -U peri peri_session
docker exec peri-swarm-pg createdb -U peri peri_swarm_state

export PERI_SWARM_SESSION_STORE='postgresql://peri:peri@127.0.0.1:55432/peri_session'
export PERI_SWARM_STATE_STORE='postgresql://peri:peri@127.0.0.1:55432/peri_swarm_state'
```

状态库的要求：

- **空库**首次启动时按 [v5 schema](src/store/postgres/schema.rs) 建表、建索引并写入
  `swarm_meta(version=5, engine='postgres', contract='peri.swarm.postgres/v1')`；v5 新增
  会话 artifacts 表 `swarm_artifacts` 及其索引。
- **已有 v1/v2/v3/v4** 按版本补齐 Vault、注册表与会话 artifacts 对象，回填会话 Agent 快照并升级到 v5。形状检查、DDL 和版本更新在同一事务内，功能关闭时也升级。切换前须按下文停写、备份，不可滚升。
- **非空但没有 `swarm_meta`**：拒绝初始化。误把会话库填进
  `PERI_SWARM_STATE_STORE` 会得到「这是 Peri 会话库」的专门错误。
- **形状不符**：缺权威表、必需列或关键约束、索引定义不符、版本未知或引擎/契约不符均拒绝启动，不能用空表接管原库。
- DSN 的 `search_path` 必须解析到已存在的 schema（默认 `public`）；表建在 `current_schema()`。

账号权限：会话库需要可建表/读写；状态库初始化或 v1–v4 升级需可建表/索引并更新 `swarm_meta`，
运行时需要表的读写权限。两个库的 DSN 都不要写进日志或工单。

### 2. 选择调度模式

Mini 可直接执行下一步，启动网关时加 `--mini`。该模式通过状态库专用连接持有进程锁。仅运行 Mini 的部署可以用 `--no-default-features` 构建。切换模式前，应先停止旧部署，确保没有宿主继续占用会话。

Cluster 模式需要 Rivet。启动时网关会用随机键执行不创建对象的目录查询。该步骤只检查目录访问，实际跨副本通路由会话测试验证。多进程部署请使用外置 Engine 并统一 namespace、pool 和部署身份。

本地 engine 为 Rivet 3.1.1，默认 endpoint `http://127.0.0.1:6420`
（`PERI_SWARM_RIVET_ENDPOINT` 可改）。首次运行设置 `RIVETKIT_ENGINE_AUTO_DOWNLOAD=1`，
网关会按需拉起（`~/.rivetkit/engine/v3`）；预装 engine 时无需额外步骤。外置 engine 时
设 `PERI_SWARM_RIVET_ENGINE_SPAWN=never`，并给出 endpoint、token 变量与 namespace/pool。
engine 是 Rivet 官方组件，不归 Peri 代码所有。
开发模式由 RivetKit 拉起的 Engine 可能随所属网关一起退出。独立部署的 Engine 可在网关停止后继续运行。确认端口占用可用
`lsof -nP -iTCP:6420 -sTCP:LISTEN`，再用 `ps -p <pid> -o pid,command` 核对；不要为
释放端口杀无关进程。

### 3. 网关

```bash
export PERI_SWARM_BIND=127.0.0.1:8080
export PERI_SWARM_API_KEY='<gateway-bearer-key>'
export PERI_SWARM_SESSION_STORE="${DATABASE_URL:?请设置 PostgreSQL 会话库 DSN}"
export PERI_SWARM_STATE_STORE="${SWARM_STATE_DATABASE_URL:?请设置 PostgreSQL 状态库 DSN}"
export PERI_SWARM_STORE_ENGINE=postgres
export PERI_SWARM_MACHINE_ID='<持久化 UUID>'

mkdir -p /private/tmp/peri-swarm-workspace
export PERI_SWARM_WORKSPACE_ROOT=/private/tmp/peri-swarm-workspace

# 真实模型才需要
# export PERI_SWARM_MODEL='<model>'
# export PERI_SWARM_SETTINGS_JSON='<providers/profiles JSON>'

# Mini 运行 ./target/debug/peri-swarm --mini
# 以下为本地 Cluster 的启动命令
export RIVETKIT_ENGINE_AUTO_DOWNLOAD=1
./target/debug/peri-swarm
```

`PERI_SWARM_MACHINE_ID` 只生成一次并持久化；不要每次重启变化。健康检查：

```bash
curl -fsS http://127.0.0.1:8080/healthz
# {"status":"ok"}
```

### 4. Rust 沙箱服务（仅 hosted）

`openai_hosted` 会话必需；`type=none` 不需要。当前唯一实现是
`peri-sandbox-service` 的 `peri-sandbox serve`，原 Bun 服务已移除。

```bash
./scripts/cargo-rmcp-patched.sh build --locked -p peri-sandbox

PERI_PATH=/Users/mino/code/peri/target/debug/peri \
PERI_SWARM_BUN_TOKEN='<sandbox-token>' \
./target/debug/peri-sandbox serve
```

网关启动时追加：

```bash
export PERI_SWARM_SANDBOX_BASE_URL=http://127.0.0.1:8081
export PERI_SWARM_BUN_TOKEN='<与沙箱服务相同的 token>'
```

多机时仍只设这一个 URL，指向主控 `peri-sandbox` 门面；执行端 loopback 由
[herdr-compose 部署样例](../deploy/peri-sandbox-herdr/README.md) 提供。

默认监听 `127.0.0.1:8081`，沙箱根默认 `~/.peri-swarm/sandboxes`，空闲回收默认 30 分钟
（`PERI_SWARM_IDLE_MS=0` 关闭）。settings、provider 与 Vault 配置见
[peri-sandbox 代码索引](../docs/code-index/peri-sandbox.md) 与
[环境变量标准](../docs/standards/environment-variables.md#peri-sandbox-原生执行服务)。
网关可以先于沙箱服务启动；服务就绪前创建 hosted 会话会得到 `502 upstream_unavailable`。

## 升级与回退（状态库）

### PostgreSQL v1/v2/v3/v4 → v5

停写、排空并停下所有旧版 gateway/actor 与专用 runs，先演练会话库、状态库、工作区及已配置的 artifact blob 存储的一致备份；如已有 Vault 密文，主密钥另行受控保管。新版首次打开独立状态库时，在持有 advisory lock 的同一事务内完成结构迁移和版本更新：v1–v4 逐代核对后升级到 v5，旧会话按[默认 root 属性](src/store/postgres/swarm_v4_schema.sql)回填 `agent_id` 和 `agent_json`，v5 再按 [v5 schema](src/store/postgres/swarm_v5_schema.sql) 建立 `swarm_artifacts` 表与索引。确认 `swarm_meta.version=5` 后再启动其他同版进程，不允许混用旧版二进制。

v5 备份和恢复须将状态库元数据与同一时间点的 `PERI_SWARM_ARTIFACT_ROOT` 或 S3 桶及对应前缀配对。恢复后先核对列表、下载内容和 SHA-256，再开放写入。缺少 blob 会导致读取及相关列表页返回 `503`。

迁移未提交，完整旧库可由旧版继续使用。v5 已提交则优先同版修复；回旧版只能在获批后恢复配对的备份和旧二进制，会丢失备份点之后的提交。不要删除新表或手改版本号降级。

### Vault 主密钥维护

开关和密钥选择器见[环境变量控制表](../docs/standards/environment-variables.md#swarm-vaults)。开启时，缺失、非法或与状态库任一非空密文不匹配的主密钥都会阻止启动。请勿将密钥写入 `name`、`metadata`、业务输入或诊断输出。

1. 停所有写入，排空并停止专用 runs；留存配对备份与旧密钥。只给维护进程注入状态库定位与当前、下一把密钥，不注入网关或会话库配置。
2. 运行 `peri-swarm vault-rekey`（无参数）。命令要求现存 v5，只打开 Swarm 状态库，在同一维护锁和事务内重封凭据与挂载快照，不改变内容 revision 或挂载 generation。
3. 确认成功后，所有副本统一切换到新密钥再恢复写入。若库没有密文，命令明确报告无需重封，只切换部署配置；结果确认未应用时保留旧配置。若报告 COMMIT 结果不能确认，不重试或切换，先隔离并核对状态。

旧密钥隔离保存到相关备份过期。回退使用反向换钥或恢复成对的备份与密钥；遗失密钥无法恢复原值。按所有副本合计在 `2^24` 次 seal 前换钥（含失败尝试）。

### Vault 凭据、配额与帧上限

以下上限是网关与状态库的当前固定值；超限返回显式错误，不静默截断或淘汰。

| 项 | 上限 |
| --- | --- |
| Vault REST body / 请求目标 | 256 KiB（`413`）/ 16 KiB（`414`） |
| Vault name / metadata | 256 B / 16 对，key ≤64 字符，value ≤512 字符 |
| credential name / `secret_name` | 256 B / 128 B；`secret_name` 必须是合法且非保留的环境变量名 |
| secret value | 8192 B 明文；数据库 `ciphertext` 为 17..=8208 B（含 16 B tag） |
| `allowed_hosts` | 1..=16 个精确 host；`unrestricted` 必须为空 |
| 部署配额 | 100 Vault、每 Vault 16 credential、合计 1000 credential |
| 会话挂载 | 每会话 16 Vault、32 credential、32 个 `allowed_domains`；挂载 manifest ≤512 KiB，数据库快照 `ciphertext` 17..=524304 B |
| 主密钥 | 32 字节 CSPRNG 的 base64url（无 padding）；`key_id` 是内部 SHA-256 派生值，不是密钥 |

首版 credential `auth.type` 只接受 `environment_variable`；`static_bearer` 与 `mcp_oauth` 固定 `422 unsupported_credential_auth`，没有 MCP 刷新或共享/环境级 Vault 装配。没有归档实体，`status=archived` 是空页。挂载快照持久化后不随 credential 更新热轮换；删除 Vault 不删除既有会话快照，删除会话才级联快照。

备份/回退：状态库、会话库、沙箱工作区、artifact blob 与主密钥配套备份；密文备份不能脱离对应密钥恢复。v5 已提交后不 DROP 新表或手改版本号降级；需要回退旧版时按[升级与回退](#postgresql-v1v2v3v4--v5)恢复成对备份和旧二进制，接受备份点之后的数据丢失。

### Vault 部署 overlay 与 TLS（候选，未部署）

候选编排只验证过 Compose 静态解析（[overlay](../deploy/docker-compose.vaults.yml)、
[nginx 入口](../deploy/config/nginx/vaults.conf)、
[网关 entrypoint](../deploy/images/peri-swarm-vaults-entrypoint.sh)）；未构建镜像、未启动容器，
未做真实 TLS 或 Linux 运行验收。部署步骤与文件布局以
[deploy/README.md 的 Vaults HTTPS 入口](../deploy/README.md#vaults-https-入口候选未部署) 为准，
本节只列启用前必须核对的约束。

- 与 `docker-compose.yml` 叠加使用，要求 Docker Compose 2.24.4+；必须显式设置
  `PERI_SWARM_VAULTS_ENABLED`，缺失时 Compose 拒绝解析，不会静默启用。
- 主密钥从受控环境注入 `PERI_SWARM_VAULT_KEY_ENV` 指定的变量（缺省
  `PERI_SWARM_VAULT_KEY`），不要渲染或打印含真实值的 Compose 模型；维护流程见
  [Vault 主密钥维护](#vault-主密钥维护)。
- `PERI_SWARM_VAULT_TLS_DIR` 必须是构建上下文之外的绝对目录，提供 `ingress.crt/key`
  （nginx 对外 HTTPS）与 `gateway.crt/key`（网关 listener）。网关只接受单一
  `DNS:peri-swarm` SAN；`gateway-ca.crt` 对应的专用 CA 只签发网关证书，Compose 不挂载
  签名私钥。宿主文件权限只授予 UID `10001` 与 nginx master，不要放宽为全局可读。
- 对外只发布 `${PERI_SWARM_PORT:-8080}` 的 HTTPS，网关副本不发布宿主端口。两个网关副本
  与单个沙箱服务共享 tmpfs 命名卷 `vault-socket`（UID/GID `10001`、目录 `0700`）；
  Swarm 只读挂载，Sandbox 创建 `0600` socket。离线排空期间保留沙箱和卷挂载，确保父目录
  inode 不变；Vault 材料只走该私桥，不经过 TCP。
- CA 校验的 `/healthz` 只证明入口 HTTPS 可用，不等于 Vault 就绪。Linux Vault 执行还需
  宿主委派 cgroup v2（含 `cgroup.kill`）、SRT 与停止证明门禁；overlay 不引入宿主全局
  特权，也不替宿主完成 cgroup 委派。
- 隔离验收把 [docker-compose.vaults-test.yml](../deploy/docker-compose.vaults-test.yml)
  作为第三个 `-f` 文件，显式 `-p` 指定独立项目、未占用的 loopback HTTPS 端口和已构建的
  候选镜像；模型走本地 stub，sandbox 只允许经批准的独立 HTTPS fixture，不复用部署配置
  或凭据。
- 未完成：镜像构建、容器启动、隔离 PostgreSQL、真实 provider/SRT、两跳 TLS/nginx 与
  dogfood。**公开入口和 Linux 生产范围未验收，勿在生产启用。**

### Vault 专用会话停用与满表恢复（尚未开放）

启用候选先核验 TLS 配置和私桥，再打开数据库；专用会话的创建、更新、删除和 workspace MCP 只走同宿主私有 Unix socket，不回退到普通沙箱服务路径。关闭开关时网关不读取 Vault TLS 文件、不访问私桥，既有普通 hosted 路径不变。**公开入口和 Linux 生产运行范围尚未验收，勿在生产启用 `PERI_SWARM_VAULTS_ENABLED`。**

**D3 跨 owner**：跨 actor 实例（即使在同一进程）不继承旧实例的 ACP 停止确认。旧实例可能打开过 ACP 而未确认停止时，会话保持错误态；新 owner 不能启动 run、推进或提交下一挂载代。沙箱服务返回 stopped、Rivet hook 返回、收到 abort 或看不到本地句柄都不能单独解锁。

离线排空步骤：

1. 冻结写入和自动重启，确认所有 Swarm 网关、副本及拥有该会话的 actor/宿主进程均已退出，旧 ACP host 和 reader 无存活句柄。不要混跑旧版或其他不参加锁协议的进程。保留沙箱私桥、原预留、工作区和 v5 状态库；从停写到命令结束，所有参与者必须看到同一稳定的 socket 父目录 inode，不更换目录或卷。目录锁只排斥使用同一 inode 的合规 writers，不能代替进程退出核验。
2. 在可访问私桥的同 UID 维护进程中，注入 `PERI_SWARM_STATE_STORE`、`PERI_SWARM_BUN_TOKEN` 和指向沙箱服务同一私桥的 `PERI_SANDBOX_VAULT_SOCKET`，运行 `peri-swarm vault-drain <logical-id>`。命令不启动网关、Rivet 或 ACP，不需要主密钥、会话库或普通 TCP 桥地址，也不迁移库。
3. 命令在独占目录锁内撤销旧许可，按原预留回读同 boot 的停止状态，确认没有 run、未终态操作或活动代理/hold；再结清孤儿审批，把未结 turn 写为失败终态并回读。只有确认后才把会话恢复到可重新装配的状态；原 root、工作区和挂载 `generation` 不变。收到成功确认后才恢复受理；若报错、结果不明、私桥不能证明上一 boot 停止或原预留已非 Live，保持停写和隔离，先核对状态，不手改记录、删除工作区或改走普通 sandbox。

**D4 沙箱服务重启后的平台证明**：`bootId` 是操作登记周期，`fenceEpoch` 在周期内撤销旧许可但不清表，`generation` 是状态库中的挂载代。沙箱服务重启后的空表不证明旧 run 已停；必须同时保留同一 sandbox 根的 `vault-scope` 与 `vault-reservations.json`，并由 provider 确认全部旧范围已停止，才能重新受理。缺失其一、范围变更或仍有存活进程时，不要伪造身份文件或新建预留绕过停用。当前仅 Linux process-group provider 可用受委派的 cgroup v2 确认（须支持 `cgroup.kill`）；macOS 的普通 detached 进程组不能证明所有后代已退出，故与 systemd、无可信范围的平台一样禁用 Vault 执行，不回退。

**D1 满表与换代恢复**：同一周期已受理的 `operationId`（含终态）占用 512 条预算，不淘汰、不复用。满表时拒绝新的 reserve/prepare/start；旧操作仍可查，未知 start 只查原操作，不换 ID 或重送材料。停用或恢复容量前，保持停写并核对每个专用环境的沙箱服务与 ACP 都已停止；只有全部操作已终态才可显式 reconcile，核对 `bootId`、`fenceEpoch` 和成功回包后再恢复受理。沙箱服务对账只确认 sandbox 一侧，不能代替上述离线排空；换登记周期不改变挂载代。关闭开关不会撤销运行中进程的权限，也不能代替排空。

### 从 Loom 割接

网关**不会自动迁移 Loom**：不连接旧库，也没有 Loom/Hrana 运行时依赖。割接有两条路，
按是否需要保留旧 Swarm 状态选择。

**A. 不要旧状态（空库启动）**

1. 等客户端空闲后停掉旧网关；旧状态库不再被写入。
2. 准备**专用** PostgreSQL 数据库（不要与会话库同库）：
   `createdb peri_swarm_state`，或 `psql "$PG_ADMIN_DSN" -c 'CREATE DATABASE peri_swarm_state'`。
3. 用新镜像 + `PERI_SWARM_STATE_STORE=<新库 DSN>` 启动。启动日志出现
   `opening the independent swarm state store` / `postgres://host:port/peri_swarm_state`；
   库内出现 `swarm_meta(version=5, engine=postgres, contract=peri.swarm.postgres/v1)`。
4. 旧 Loom 库原样保留（只读，供事后核对）。新 build 从不连接它。

影响：旧 Loom 会话对新部署不可见（`sessions.list` 从空开始，旧 `logicalId` 的 `GET`
返回 404）。Peri 会话历史在会话库里不受影响，丢的是 Swarm 侧的投影行（会话 / items /
turns / bindings 游标）。

**B. 保留旧状态（离线导入，一次性）**

使用 [`scripts/import_loom_state.py`](scripts/import_loom_state.py) 时，请保留同目录的
[`loom_import/`](scripts/loom_import/) 包。工具仅使用 Python 3 标准库，读取旧库的**只读 SQLite 快照**，
生成由 `psql` 执行的 PostgreSQL 导入和对账 SQL。网关运行时无需 Loom/Turso 依赖。

1. **停写并取快照**。停掉旧网关后，用存储方提供的只读备份/导出得到 SQLite 格式文件；
   若拿到的是 `.dump` 文本，先还原成普通 SQLite 文件：
   `sqlite3 snapshot.db < dump.sql`。热拷贝要连 `-wal`/`-shm` 一起复制（或先 checkpoint），
   否则可能丢最后若干提交；工具在同一 SQLite 事务里读取，若读取期间主文件或 WAL 变化
   会拒绝导入。manifest 分别记录主文件与非空 WAL 的 sha256。`--immutable` 只用于已
   checkpoint（没有非空 `-wal`）的副本——带未 checkpoint 的 WAL 时会直接拒绝，避免
   `immutable=1` 静默忽略最后的提交。
2. **检查快照**（只读打开，不写源文件）：
   ```bash
   python3 peri-swarm/scripts/import_loom_state.py inspect --snapshot snapshot.db
   ```
   输出五表行数与不变式；无法被新 build 读取的形状（未知枚举、非法 JSON、非整数
   `seq`/时间、`truncated` 非 0/1、重复主键、非 UUID `inputId`、`swarm_meta.version != 1`）
   直接拒绝并给出原因。
3. **生成 SQL**：
   ```bash
   python3 peri-swarm/scripts/import_loom_state.py export \
     --snapshot snapshot.db --out-dir out/
   ```
   产出 `01-schema.sql`（PostgreSQL v1 schema + `swarm_meta` 身份行）、
   `02-data.sql`（按主键顺序的 INSERT，单事务）、`03-verify.sql`（对账查询）、
   `expected.json`（期望值 + manifest）。目标 schema 非空时，生成的 SQL 在执行阶段
   直接 `RAISE EXCEPTION`（不会覆盖已有数据）。仅已预建且没有业务行的 v1 目标库可用
   `--no-ddl` 跳过第一份 SQL。新版网关会建成 v5，请在完成导入和对账后再启动。
4. **导入空库并核对**：
   ```bash
   psql "$PERI_SWARM_STATE_STORE" -v ON_ERROR_STOP=1 -f out/01-schema.sql
   psql "$PERI_SWARM_STATE_STORE" -v ON_ERROR_STOP=1 -f out/02-data.sql
   psql "$PERI_SWARM_STATE_STORE" -v ON_ERROR_STOP=1 -qAt -f out/03-verify.sql > out/observed.txt
   python3 peri-swarm/scripts/import_loom_state.py check \
     --expected out/expected.json --observed out/observed.txt
   ```
   对账项：五表行数、`swarm_meta` 身份、`last_item_seq = MAX(seq)`、`seq` 从 1 起且无洞、
   重复 `(logical_id, seq)` / 重复 `inputId` / 重复 `root_session_id`、悬挂行、枚举与
   JSON 可解码、JSON/TEXT 字节总量。
5. **启动新版网关**。首次打开会按[状态库升级流程](#postgresql-v1v2v3v4--v5)将导入的 v1 状态库迁移到 v5，回填旧会话的 root Agent 快照并建立 `swarm_artifacts` 对象。
   旧 `rootSessionId`、items、`lastItemSeq`、`inputId` 收据和 SSE 游标都按原值恢复。

列映射由旧 DDL（`9332fae19:peri-swarm/src/store/turso.rs`）推导，工具内置同一份 DDL
并有单测比对 `schema.rs`：`truncated` `INTEGER 0/1 → BOOLEAN`，`seq`/`last_item_seq`/
turn 时间 `INTEGER → BIGINT`，JSON 列保持 TEXT 原样字节；旧 build 用 `ALTER TABLE`
追加的 `metadata_json` / `prompt_cache_options_json` 缺失时按 `NULL` 导入。

已知修复与限制：

- 旧删除不是单事务，快照可能有悬挂行。工具默认修复并写进 manifest：陈旧
  `last_item_seq` 改成 `MAX(seq)`、丢弃无会话的 items/inputs/turns/bindings；
  `--strict` 改为直接失败。
- 已用脚本自建的 legacy SQLite fixture 做过端到端演练（导入 → 启动网关 → 校验
  `rootSessionId`、旧 `inputId` 幂等、SSE 游标续读 → 重启），并单独验证过未 checkpoint
  的 WAL（复制主文件 + 非空 `-wal`）：WAL 内提交可导入，`--immutable` 被拒绝。命令与输出见
  [验收记录](../docs/verification/peri-swarm-postgres-state-2026-11-24.md) 的「离线导入演练」。
  **未对真实 Loom 生产快照验证**：现场快照的 `-wal` 状态、存储方导出格式与数据规模
  仍需在割接窗口内按上面第 1–4 步实测。
- 导入只恢复 Swarm 侧投影。会话能否继续对话取决于 Peri 会话库里对应的
  `root_session_id` 历史；历史不在时导入的会话是只读的（`GET`/items/SSE 可用，新输入
  需要能重新 attach 的宿主）。

### 校验 SQL

导入工具已内置这些检查（`03-verify.sql`）。需要人工复核时在状态库执行同样的语义：

```sql
SELECT version, engine, contract FROM swarm_meta;                  -- 1 | postgres | peri.swarm.postgres/v1
SELECT COUNT(*) FROM swarm_sessions;
SELECT COUNT(*) FROM swarm_items;
SELECT COUNT(*) FROM swarm_inputs;
SELECT COUNT(*) FROM swarm_turns;
SELECT COUNT(*) FROM swarm_bindings;
-- (logical_id, seq) 是主键，不存在重复 seq
SELECT COUNT(*) - COUNT(DISTINCT (logical_id, seq)) FROM swarm_items;
-- 缓存投影 = MAX(seq)：结果应为空
SELECT s.logical_id, s.last_item_seq, COALESCE(MAX(i.seq), 0) AS max_seq
  FROM swarm_sessions s LEFT JOIN swarm_items i USING (logical_id)
 GROUP BY s.logical_id, s.last_item_seq
HAVING s.last_item_seq <> COALESCE(MAX(i.seq), 0);
-- item 内最大 seq 用于分页游标；seq 从 1 起、按会话连续
SELECT logical_id, MIN(seq), MAX(seq), COUNT(*) FROM swarm_items GROUP BY logical_id ORDER BY 1;
```

需要手工导入（例如快照形状超出工具支持）时按列显式写入：`truncated` 是 `BOOLEAN`、
`seq`/`last_item_seq`/turn 时间是 `BIGINT`、JSON 列是 `TEXT`（原样字节）；导入前后用上面
的计数与 `MAX(seq)` 对账。手工导入仍需先满足 `swarm_meta` 身份行与列形状，否则新 build
会 fail closed。

### 回退

- **回退到 Loom 版本**：停新网关 → 换回上一版镜像 → 恢复旧的
  `PERI_SWARM_STATE_STORE`（Loom locator）与 `PERI_SWARM_STORE_TOKEN_ENV`/token。
  新 build 从未写过 Loom，旧库内容与割接前一致（离线导入只读快照）；割接窗口内产生的
  新会话只存在于 PostgreSQL，不会回灌。
- **回退 PostgreSQL 旧版本**：按上文的备份恢复流程；旧二进制会拒绝已升级的状态库。
- **不确定时**：停进程即可，两个库都只读不写；重新指向正确的 DSN 再启动。实现层面
  不会把有数据的库当空库初始化（非空且无 `swarm_meta` 直接拒绝）。

## 官方 SDK 差异

普通 SDK 初始化按官方文档；把 `baseURL` 指到 `http://127.0.0.1:8080/v1`，`apiKey` 用
`PERI_SWARM_API_KEY`。

- **官方**：Node 包 `openai` 的 `beta.agents.sessions` 客户端。下表的契约对照以
  `7.60.0` 为历史基线，追问和续读记录包含 `7.62.0`。本次按 `7.73.0` 核对创建、流式订阅、结果收集、错误与预算字段。
- **我们**：Peri Swarm 网关的实际行为。
- 流式创建可传 `{stream: true, stream_options: {include_obfuscation: false}}`。订阅可传
  `{include_obfuscation: false}`。官方事件默认带连接内随机填充，重放时请按事件 ID 比对。
- SDK 可直接读取 `error.type` 和 `error.param`，原有 `error.code`、`error.details` 保留。
  请求细节见[托管会话设计](../docs/design/61-swarm-managed-api.md)。
- [双版本官方 SDK 验收](scripts/sdk_sessions/README.md)可在隔离的本地双库上复跑首轮、追问、订阅、幂等、续读、分页和取消。

定级判据：`P0` 是官方 SDK 默认调用失败或返回错误结果（当前无此类差异）；`P1` 是官方必需字段或文档能力缺失，主流程可走但兼容性不完整；`P2` 是可选能力、扩展或边缘语义差异，不影响官方默认调用。

| 优先级 | 项目 | 官方 | 我们 | 不能同步的难点 |
| --- | --- | --- | --- | --- |
| P1 | 支出与访问控制 | `spend_control.limit` 以美分计，`access_programs` 选择访问计划 | 仅接受无上限支出配置。会话返回 `{"limit":null,"consumed":null}`，指定正整数限额或访问计划返回 `422 unsupported_contract` | 本地按 turn 计量 token，未接入计费或访问计划服务 |
| P1 | 输入事件 | `events.create({events:[...]})` 接受多条事件，支持取消、工具结果及审批响应 | 单条 message、`agent.session.input.cancel`、`agent.session.input.mcp_approval_request_result` 或 Peri 扩展 `agent.session.input.peri_elicitation_request_result` 可受理（`202`）；cancel 的 `InputOutcome` 是网关扩展。多条事件、`tool_result`、`computer_use_approval_request_result` 仍返回 `400 invalid_input` | 取消复用单条控制收据；批量需要多事件原子受理、排队及部分失败语义 |
| P1 | 会话状态 | `requires_action`（等待一个或多个必需动作；四类：`mcp_approval_request`、`computer_use_approval_request`、`function_call`、`environment_connection`） | 声明了 `require_approval` 的 MCP 绑定可以触发 `requires_action`。其 `required_actions` 条目使用官方嵌套形状 `{type:"mcp_approval_request",request_id,turn_id,request:{type:"mcp_tool_call",server_label,name,arguments,message}}`（`name`/`arguments` 缺失时为 `null`，host 给空工具名也投影 `null`；来源无法归属时 `server_label` 为 `""`，`message` 说明来源未知）；答复接受官方 `{request_id,response:{type:"mcp_tool_call",decision}}`（保留顶层 `decision`/`requestId` 扩展别名），回到原挂起 `_peri/turn`、不新建 turn；待办结算/过期/turn 结束/actor 丢失后快照清空，硬崩溃遗留的 pending 行在恢复时结算为 `actor_lost`（turn 已结束则 `turn_ended`）；ACP `subscribe` 与生产 actor `GET /events` 共用同一 backlog 装配（先结算过期、再回放、最后追加当前快照，同一 `event_id` 幂等）；结算行落库失败返回 `503 required_action_settlement_failed` 且待办保持可答复；子 agent 继承父会话声明的审批范围，来源无法归属且无审批通道时 `PolicyDenied`，范围存在但子链无 broker 时同样 `PolicyDenied`，不静默执行。根会话的 `AskUserQuestion` 也可以触发该状态，使用扩展待办 `peri_elicitation_request` | `require_approval` 只有网关扩展接受，纯官方 SDK 客户端无法声明审批，但模型仍可能主动发起问答；其余三类动作（`computer_use`/`function_call`/`environment_connection`）本地没有事实；`AskUserQuestion` 没有官方类型 |
| P1 | agent 子字段 | `agent` 是嵌套对象，必需字段含 `id`、`name`、`tools`、`multi_agent`、`reasoning`、`service_tier`、`text`（`compaction` / `experimental` 可选）；`model` 是 string | REST 与 SSE 的 `agent` 都是同一 11 键 `SessionAgentResource`（`id` 为 `root` 或保存 Agent 的 `agent_<uuidv7>`）。顶层 `agent_id` 选择保存 Agent 并可在 inline `agent` 中覆盖本会话字段；快照创建时固化，JSON/list/SSE/live/replay 共用。`model` 行内为 `NULL` 时投影空串；`name` 可为 `null`。非默认 reasoning/text/service_tier、`multi_agent.enabled`、异步 compaction、time awareness 在应用时 `422 unsupported_contract` | `model` 不保证非空 string；subagent 调度、多 agent 配置、推理与 service tier 仍缺运行时事实，因此只能接受官方默认值；嵌套 `agent.agent_id`/`agent.id`/`agent.name` 不是创建字段（顶层 `agent_id` 见下一条） |
| P1 | 保存 Agent 会话 | `agent_id` 可选择保存 Agent，与 inline `agent` 合并；同 logical id 可 attach | `POST /v1/agents/sessions` 接受顶层 `agent_id`（字符串、1..=64、区分大小写）；`agent_id:"root"` 不是根会话选择器，始终 `404 unknown_agent`（不会 attach 已有 root 行）；未命中 `404 unknown_agent`、registry 不可用 `503 registry_unavailable`；带 `agent_id` 时 legacy 顶层 `model`/`instructions`/`tools` → `422`（`reason="legacy_agent_alias_with_agent_id"`）；同 logical id 换绑 → `409 identity_conflict`。inline `agent.tools` 覆盖按请求原样写入会话行（含受支持形状的 `allowed_tools`、`require_approval`、`defer_loading`），公开投影仍只回显历史数组形式（对象形式投影为 `null`，该回显不是执行策略）。注册表后续改名/删除不影响已建会话。automation `new_session` 的 saved target 复用同一选择器：首次投递读 live 并冻结，同一 invocation 重试 attach 已存快照，下一 invocation 读编辑后的定义 | inline 默认路径仍是 Peri 差异（不强制 model）；automation 应用错误只有 `target.agent` 前缀的 contract/tool 422 映射为 `agent_config_unsupported`，下游 422 保留原码；两库 host 级 C3 用例仍需隔离 DSN 才可运行 |
| P1 | `sessions.update` 未支持字段 | `agent.reasoning`、`agent.service_tier`、`review`，以及 `agent.tools` 中的函数/内置工具 | 形状合法的 `agent.reasoning`/`agent.service_tier`（含 `null` 重置）→ `422 unsupported_contract`（`details.param` 指向字段，reason 为 `reasoning_policy_unavailable`/`service_tier_unavailable`）；非法形状仍 `400`；`review:"none"` 可接受，其他值 → `400 invalid_request`；`agent.instructions`（任意形式）→ `422`（`details.reason="frozen_at_session_create"`）；函数/内置工具 → `422 unsupported_tool`；`agent.model:null`、`agent_id`/`agent.id`/`agent.name` → `400` | 本地没有 reasoning、service tier 与 review 的执行语义；instructions 只在创建时冻结，update 拒绝而不是静默忽略或重写快照；`agent.tools` 只有 MCP 注入通道，没有函数或内置工具运行时 |
| P1 | 会话本地 Agent 更新 | `UpdateSessionAgentParam` 可改局部会话配置 | `agent.model` 写 `model`；`agent.tools` 走同一 MCP 规范化（`null`/`[]` 清空）；`id`/`name`/`instructions` 不变；model/tools 与快照同一提交点。改动 model/tools 会立即 shutdown 旧 host 并清空 live 通道，下一次交互按行重新 attach：`allowed_tools` 因此按新声明重建，不会在 turn 之间放宽 | 不重读、不重继承保存定义；不能换绑或重新继承；更新前已在旧 host 上进行的调用按旧声明完成 |
| P1 | items 形状 | `AgentSessionItem` 联合包含消息、推理、多种工具与 subagent 调用 | `data` 投影 `message`、`reasoning`、`function_call`、`function_call_output`；`items` 保留原始行（新数据每条目一行，历史数据可能包含逐帧 delta）。原始页无投影时继续扫描，`items` 与原始游标一起前进到首个有投影的页或末尾 | 不伪造审批、子 agent 等条目；MCP 调用与结果以 `call_id` 关联，不发 `mcp_call`。完整的原始行遍历应使用 `nextCursor`，不要用 SDK 的 `data` 游标 |
| P1 | 官方事件覆盖 | `AgentSessionEvent` 共 33 种；`turn.item.done` 是官方 SDK 读取最终文本的来源 | 发 16 种：`turn.created` / `turn.in_progress` / `turn.item.added` / `turn.item.done` / `turn.completed` / `turn.failed` / `content_part.added` / `content_part.done` / `output_text.delta` / `output_text.done` / `session.created`（仅 create 流）/ `session.in_progress` / `session.idle` / `session.failed` / `error` / `requires_action`（当前 MCP 审批或根会话 AskUserQuestion 待办）；取消在 live 折叠为 `turn.completed(status="cancelled")`，持久行同为 `cancelled`，回放原样发该状态（不改写为 `completed`）；`turn.subagent_id` 恒 `null` | 仍缺 17 种：8 种环境生命周期、工具输出增量、subagent 3 种、`turn.cancelled`、reasoning 4 种；文本 delta 已实现但**不持久化**：实时逐 chunk，回放只有一条全文，事件 id 跨投递不一致；reasoning delta 尚未实现；环境与工具增量没有运行时事实 |
| P1 | 环境投影 | `Environment.EnvironmentResourceOpenAIHosted` 必需字段含 `capability_directories`、`files`、`network`、`packages`、`plugins`、`skills`（`container_size`、`desktop` 可选）；`AgentSession.environment` 必填 | hosted 会话及 SSE 的 `environment` 是 `{type,id}`，`id` 为 logicalEnvId；`none` 不造 id。会话 GET retrieve 尽力观察 `sandbox.state`/`runId`，list 等持久投影的 `state` 仍为 `null`。独立资源提供官方 create/retrieve/list 与 `environments.files` 的 inline create/list，Peri 扩展 DELETE 仅停止无引用环境并移除绑定 | hosted 诸配置无同步通道；`files` 只有 inline create/list（`file_id`、下载、删除未实现）；最后一个引用会话删除后不保留其环境绑定 |
| P1 | turn 用量与错误 | `Turn.usage` 是 `TokenUsage` 或 `null`；`error` 持久化，`turns.retrieve` 与事件回放一致 | `usage` 是按 turn 累计的网关对象：`input_tokens`/`output_tokens`/`cache_read_tokens`/`cache_creation_tokens`/`total_tokens`/`context_used`/`context_size`/`model`/`request_id`/`request_ids`/`request_ids_omitted`/`calls`/`model_calls`/`coverage`；`input_tokens = inputTokens - cacheReadTokens - cacheCreationTokens`（饱和减），`total_tokens` 为四项之和；`calls` 是有 token 上报的调用数，`model_calls` 是全部已观察调用（含未上报收据与失败调用），`coverage` 为派生覆盖度；每次非 replay 的 `usage_update` 累加并立即 upsert，turn 终止写同一累计值，实时 `turn.completed`/`turn.failed` 与 `turns.retrieve` 一致；缺 `_meta` 时只写 `context_used`/`context_size`，不伪造 token；失败 turn 实时发 `error`；回放读取持久 turn 行并用 `SwarmTurnRow::to_official` 原样投影（`status` 保留 `completed`/`failed`/`cancelled`）：只对**回放窗口覆盖（含 seed 重发）的** turn 发终态——窗口起点处仍打开的 turn（`turn_at_cursor` seed）、窗口内新开的 turn，以及空窗口或窗口内首个参与 turn 归类的行不是 user（只有 root、complete 的 message 行参与归类；工具帧与未完成的 assistant 行会被跳过）时沿 seed 重发的上一已关闭 turn（同一 `event_id`）。窗口覆盖的 `failed` 行发 `turn.failed` + `error`（`message` 取持久 `error.message`，缺失时为空串）+ `session.failed`，不限于最后一 turn；`cancelled` 行发 `turn.completed(status="cancelled")` + `session.idle`，`completed` 行发 `turn.completed` + `session.idle`；只有没有持久行时才回退为「最后一 turn 且会话 `failed` 则 failed，否则 completed」。窗口内首个参与 turn 归类的行是 user 且上一 turn 已关闭时 `seed_for` 返回 `None`，游标之前已关闭的 failed turn 不会补发终态，可能错过终态的客户端须用 `turns.retrieve` 读取持久行兜底 | 只记录宿主上报的 token，不做计价；宿主未协商 `token_stats` 或从未上报时 `usage` 仍为 `null`（协商 `peri.usageCoverage` 后，未上报的调用产生 `model_calls`/`coverage:"none"`，仍不伪造 token）；辅助调用（标题/预测/compact）不在 turn 计量范围，子 Agent 调用并入父 turn 且不单列来源 |
| P1 | 未映射资源 | `turns/{id}/items`、`subagents/{id}/items`、`subagents/{id}/turns*`、`traces` 都可用 | 这些路由返回 `404 unsupported_contract`（`details.resource` 指资源名）；`subagents` 的 list/retrieve 已按官方页型实现，`subagents/{id}` 的 items/turns 仍不可用 | 官方 item 的 `turn_id` 是必需字段，而子 agent 的逐轮 turn 没有持久化；traces 没有产生源；turns items 也没有官方结构映射 |
| P2 | 会话 artifacts | 官方 artifacts 资源提供列表、读取、删除与内容读取，没有 upload 路由 | 四条路由按官方形状实现；投影 `turn_id` 恒为 `""`、`path` 等于上传名、`environment_id` 取会话投影、`size_bytes` 每次读取实时 stat（失败 `503`）；删除只删元数据行，blob 保留且没有 TTL/GC；`/content` 额外支持 `Range`/`ETag`/`If-None-Match`；上传只能经会话内注入的 `upload_artifact` 工具（不是 REST 路由） | 官方没有上传接口，也没有 hosted turn 自动发布产物的产生源；内容寻址 blob 没有 GC 任务 |
| P2 | MCP 工具形状 | `agent.tools[].transport`：`{type:"http", server_url, headers?, authorization?}` 或 `{type:"stdio", command, cwd, ...}`；`allowed_tools` 在调用侧过滤工具 | 接受官方 `transport` 形状：`transport.type="http"` 映射为内部 `server_url`/`headers`，`transport.authorization` 在缺少同名 `Authorization` 头时写入该头——值没有 auth scheme 前缀时补 `Bearer`，已带 `Bearer`/`Basic` 等前缀则原样使用（不会出现 `Bearer Bearer`），空值 → `400 invalid_input`；平铺 `server_url`/`headers` 保留为 deprecated alias（两种形状的 URL 不一致 → `400 invalid_input`，`details.field` 指向 `transport`；一致则接受）。`transport.type="stdio"` 与未知类型 → `422 unsupported_tool`（`details.field` 指向 `transport.type`，`details.value` 是收到的类型）。`require_approval` 经宿主审批通道强制执行（产生 `requires_action`）；`allowed_tools` 接受 `null`/`[]`/字符串数组/`{tool_names, read_only:false}`，由宿主在桥接构建与调用前强制执行：`[]` = 该 server 工具全不可达（仍连接、仍发现），数组 = 仅原始工具名精确命中（区分大小写）。`{read_only:true}` → `422 unsupported_contract`（`details.reason="read_only_unavailable"`）；未知键、非字符串元素、空串与其他形状 → `400 invalid_input`（`details.field` 精确到层）；重复 `server_label` → `400`（`details.field=tools[i].server_label`）。旧行里无法解释的对象形状在转发时降级为 `[]` 并打 `mcp.tool_policy` 警告（行不改写）。Peri 扩展 `defer_loading`（server 级）：`false` → 该 server 全部工具 direct 进入每轮模型 `tools`，省略/`true` → deferred；`null`/非布尔 → `400 invalid_input`（`details.field` 精确到 `tools[i].defer_loading`，`agent.tools` 形状为 `agent.tools[i].defer_loading`）。模型可见名仍是 `mcp__{label}__{tool}`。direct 集合在每个 Reason 边界重算；MCP server 尚未连接时首轮可能看不到这些工具 | 本部署没有 stdio 进程运行时；`allowed_tools` 是**收窄**而非授权：`read_only:true` 不受理（工具注解不能作为授权依据），不覆盖 resources/prompts，不能经 `.mcp.json` 声明；旧对象形状会让该 server 工具在恢复后全部不可达（需用 `POST /v1/agents/sessions/{id}` 重写 `agent.tools` 迁移）；Cluster 形态未实测。官方 `mcp` 工具声明没有 `defer_loading`（只有 `function` 工具上有），该字段是 Peri 扩展 |
| P2 | `sessions.list` 的 `agent_id` | 可按任意根 agent id 过滤 | 按会话快照身份精确过滤：省略返回全部，`root` 只命中 inline/legacy，未知/已删除 ID 无快照时返回空页、有快照时仍命中，`agent_id=` 为空页；不查注册表，无 trim/前缀/大小写折叠，含 NUL → `400 invalid_query` | 过滤的是保存 Agent 身份，不是子 agent 维度；子 agent 没有可过滤的会话标识 |
| P2 | turns 字段 | `agent_id` 可为子 agent、`subagent_id` 可非空、`usage` 有值；`status` 还含 `queued` / `waiting` | `agent_id` 恒 `root`、`subagent_id` 恒 `null`、`usage` 见「turn 用量与错误」行；普通 turn 先持久化为 `queued`，领取后变为 `in_progress` | `queued` 是唯一已受理回合的预留，不代表会话能并发接收多个普通回合；等待审批或问答时看会话的 `required_actions` |
| P2 | 删除会话 | 物理清理可异步 | 按会话同步删除，共享绑定在最后一个引用释放时删除；live 在途且有 admitted slot → `409` 且详情指向 cancel；只有开放 turn/恢复窗口而无 slot → `409` 且 `suggest=retry_later`；无 live runtime 但持久 turn 未结束 → `502`（`details.operation=session_resume_required`） | 最后一种状态 cancel 也是 `502`：只能先提交新的用户输入触发恢复（或等待宿主恢复），再执行删除或更新 |
| P2 | 幂等键 | `events.create` 的 `Idempotency-Key` 是字符串 | 事件入口接受非空 ASCII 字符串；UUID 原样用作 `inputId`，其他键按会话派生 UUIDv5，不回显原键；原生 body `inputId` 仍必须是 UUID | 复用 `swarm_inputs`，无 schema 变更；重试须复用原键 |
| P2 | prompt cache | 服务端按 `prompt_cache_options` 的 TTL 影响后续 turn 的缓存 | 只持久化并回显；本地模型链是否使用该 TTL 未验证 | TTL 只是官方兼容字段，本地模型链尚未消费，无法影响后续 turn 的缓存 |
| P2 | SSE 续读 | query 类型没有 `after`；从订阅时刻起只送新事件 | 额外支持 `after` / `afterSeq` / `Last-Event-ID` 回放；追平末尾后连接保持，只发心跳 | 官方 SDK 的 query 类型没有 `after`；回放只能作为网关扩展存在，SDK 不会为它提供原生查询字段，去掉回放就失去续读能力 |

调用方式上还有四点不是契约差异，但容易踩：

- `sessions.update` 官方 SDK 用 `POST`；网关同样只接受 `POST`（`PATCH` → `405`）。
- 空 body、整个 body 为 JSON `null` 或 `{}` 都是 no-op；官方 SDK 省略 body 时会发 `{}`。
- 网关严格拒绝未知 query 字段（`400 invalid_query`）与未知 body 字段（`400 unknown_field`）；
  列表分页用 `after` + `limit`，没有 `cursor` 参数。
- `prompt_cache_options: {}` 等于官方默认 `{"ttl":"30m"}`；只有 `null` 清空，省略表示保持。

### `allowed_tools` 迁移（强制执行）

以前 `allowed_tools` 只转发、不生效；从包含本改动的版本起由宿主强制执行，可能让既有 Agent 的工具面变窄。上线前请审计 `GET /v1/agents/{id}` 与 `GET /v1/agents/sessions/{id}` 里的 `allowed_tools`：

- 想保持“全部工具可用” ⇒ 省略该字段或置 `null`；
- 想限制 ⇒ 用非空字符串数组（原始工具名，区分大小写）；
- 曾用 `{"read_only": true}` ⇒ 改为列出只读工具名（该形状现在 `422 unsupported_contract`）；
- 旧对象形状（如 `{"mode":"filter"}`）在恢复时会使该 server 的工具**全部不可达**并打 `mcp.tool_policy` 警告；用 `POST /v1/agents/sessions/{id}` 重写 `agent.tools` 迁移。

策略证据看模型首轮 `tools[]`、ToolSearch 结果与 Host/App invoke 的 `PolicyDenied`；`mcp/list` 的 `toolsCount` 是 server 侧库存量，不是可执行量。日志按 target `mcp.tool_policy` 过滤（不含 headers/凭据）。

### Node SDK 同会话追问与续读

下面使用已创建的会话 `id`（沿用 create 返回的 id），不为追问新建会话。用收到的最后
事件游标续读；没有游标只订阅未来事件，因此要观察本轮必须先开流再 POST。断线后可重试
同一条输入，但应保留原幂等键；新输入使用新键。HTTP 202 是受理回执，不代表已经运行或得到终态。

```js
// 实时：先开流再 POST；tail 是上次流收到的最后事件游标，没有游标时省略（Tail 只收实时帧）。
// 必须三个实参；两实参时 { after } 会被当作 RequestOptions。tail 为 0 时保留 after，回放全部。
const streamOptions = tail == null ? {} : { after: tail };
const live = await client.beta.agents.sessions.events.stream(id, streamOptions, {});

// 使用官方 SDK 在同一会话追问。重试同一条输入时复用 inputId。
const inputId = crypto.randomUUID();
const response = await client.beta.agents.sessions.events.create(id, {
  'Idempotency-Key': inputId,
  events: [{
    type: 'agent.session.input.message',
    input: [{ role: 'user', content: [{ type: 'input_text', text: 'follow up' }] }],
  }],
}).asResponse();
const ack = await response.json(); // HTTP 202，含 inputId 和 lastItemSeq

// items：官方 CursorPage 用 data 自动翻页；完整原始行用 body.nextCursor 翻页
const page = await client.beta.agents.sessions.items.list(id, { order: 'asc', after, limit: 50 });
const body = /** @type {any} */ (page).body; // TypeScript 中 body 是 protected
```

### sessions / turns

| 方法 | 路径 | 语义 |
| --- | --- | --- |
| `POST` | `/v1/agents/sessions` | `sessions.create`：顶层 `logicalId`、`agent_id`（可选保存 Agent）、inline `agent`（可覆盖本会话）、`input`、`environment`、`vault_ids`、`stream`。例：`{"logicalId":"agent-01","agent_id":"agent_0190…","agent":{"model":"gpt-5.1"}}`。首次 `201`，同 logical id attach `200`；换绑 `409 identity_conflict`；未知 `agent_id` 或 `agent_id:"root"` `404 unknown_agent`；registry 不可用 `503 registry_unavailable`；带 `agent_id` 时 legacy 顶层 `model`/`instructions`/`tools` → `422`；本地形状错误在 `resolve_cwd` 之前拒绝，不创建默认工作目录 |
| `GET` | `/v1/agents/sessions` | `sessions.list`：`after`（上一页末项 `logicalId`，排他）、`order`（默认 `desc`）、`limit`（1..=500，默认 20）、`agent_id`（会话快照身份精确匹配；省略 = 全部，`root` = inline/legacy）、`metadata[key]=value`（≤16 对，精确匹配）；响应 `{object:"list",data,has_more,hasMore,nextCursor}`，`nextCursor` 字段始终存在、末页为 `null`（以 `has_more` 判停）；`cursor` → `400 invalid_query` |
| `POST` | `/v1/agents/sessions/{logicalId}` | `sessions.update`（官方 SDK 用 POST；`PATCH` → 405）：`agent.model`、`agent.tools`（仅 MCP；`null`/`[]` 清空）、`metadata`、`prompt_cache_options`；只改会话本地有效配置，`id`/`name`/`instructions` 不变；`metadata` 省略保持、`null`/`{}` 清空；`prompt_cache_options` 省略保持、`null` 清空、`{}` 等于 `{"ttl":"30m"}`；值整体替换；无 body 或 JSON `null` 是 no-op；`agent.instructions` → `422 unsupported_contract`（`details.reason="frozen_at_session_create"`）；`agent.reasoning`/`agent.service_tier` 形状合法 → `422`，非法 → `400`；`agent.model:null`、`agent_id`/`agent.id`/`agent.name` → `400` |
| `DELETE` | `/v1/agents/sessions/{logicalId}` | `sessions.delete` → `{id,object:"agent.session.deleted",deleted:true}`；级联 items/inputs/turns，最后一个 hosted 引用释放后移除绑定并尽力停止沙箱 |
| `GET` | `/v1/agents/sessions/{logicalId}/turns` | `turns.list`：`order`（默认 `desc`）、`limit`（1..=500，默认 20）、`after`（必须是本会话的 turn id，排他；无效 → `400 invalid_query`）；响应同上 |
| `GET` | `/v1/agents/sessions/{logicalId}/turns/{turnId}` | `turns.retrieve`：官方 Turn JSON；不属于该会话 → 404 |
| `GET` | `/v1/agents/metrics` | 网关扩展（非官方）：按会话聚合窗口内 turn 的 token 用量。`start_time`/`end_time` 是 Unix 微秒（默认最近 24 小时；窗口上限 31 天；`start_time > end_time` → `400 invalid_query`），`limit` 1..=500（默认 50）；返回 `{start_time,end_time,sessions:[{session_id,agent_id,model,input_tokens,output_tokens,cache_read_tokens,cache_creation_tokens,total_tokens,turns,calls,model_calls,coverage,turns_without_model_calls,last_active_at}],totals,truncated}`，按 `total_tokens` 倒序，只含至少一个带 usage 事实的 turn 的会话；`coverage:"unknown"` 表示窗口内含无 `model_calls` 的旧行（`model_calls` 为下限，`calls:0` 由 `coverage` 说明语境） |

turn 用量（`turns.retrieve`/`turns.list` 的 `usage`）按 turn 累计：
`{input_tokens,output_tokens,cache_read_tokens,cache_creation_tokens,total_tokens,context_used,context_size,model,request_id,request_ids,request_ids_omitted,calls,model_calls,coverage}`；
`input_tokens = inputTokens - cacheReadTokens - cacheCreationTokens`（饱和减），`total_tokens`
为四项之和；缺少 `_meta` 时只写 context 占用。

- `calls` 保持历史语义：**携带 token 计数的调用数**。`model_calls` 是**全部已观察模型
  调用**：token 样本、provider 未上报的调用收据（`tokensReported=false`）与失败调用，
  并包含转发进来的子 Agent 调用。二者都只在有事实时出现，`calls ≤ model_calls`。
- `coverage` 是派生值（不是独立列：写入时由 `to_json` 注入 `usage_json`；聚合解码时按计数重算；`turns.retrieve`/`turns.list` 原样返回注入值）：`complete`（全部调用都上报）、
  `partial`（部分上报）、`none`（有调用但一次都没上报）、`unknown`（聚合含旧行）。
  **未知不等于免费**：只有收据的 turn 仍有 `usage` 对象（`model_calls≥1`、
  `coverage:"none"`），不会被当作「没有用量事实」而排除；`total_tokens` 此时缺省而不是 0。
- `request_id` 是最近一个 provider request id；`request_ids` 按观测顺序保留最近
  `32` 个（允许重复，id 可能被 provider 复用），超出时从队首丢弃并以
  `request_ids_omitted` 计数。id 与 usage 独立：没有 token 上报的调用仍记录 id。
  子 Agent 的调用并入父 turn，因此 `request_ids` 可能混合 root 与 child 的 id。
- **不在 turn 计量范围**：标题生成、预测、compact 等辅助模型调用不计入 `turn.usage`。
  这是明确的契约，不是「未知=免费」；未来若纳入，应使用独立的辅助字段/预算。
- 旧行（无 `model_calls`）不推断、不改写；聚合把它们计入 `turns_without_model_calls`，
  令 `coverage:"unknown"`，此时 `model_calls` 只是已知 turn 的下限。修复前的历史
  零值可能来自「缺失被折叠成 0」，无法区分。

会话 `usage` 在 `sessions.retrieve`（及 create/update 回读）上聚合该会话的 turn，
额外带 `turns` 与 `truncated`；`sessions.list` 保持 `usage:null`。
`usage_update` 的 `_meta.periReplay` 在投影层丢弃，回放不重复计数；不带 usage 的后续
写入保留已存值。

- 准入：实际修改或删除在有 admitted slot 的运行 turn 中返回 `409 turn_in_progress`，详情给出
  `suggest:"cancel"`、`event:"agent.session.input.cancel"` 和取消入口
  `POST /v1/agents/sessions/{logicalId}/events`。只有开放 turn/恢复窗口而没有 slot 时同样是
  `409 turn_in_progress`，但详情改为 `suggest:"retry_later"`、`reason:"recovery_pending"`：
  若只有恢复状态而无可取消的 turn，未指定目标的取消是 `202` no-op；已受理未开始的 turn 可在领取前取消。按实际行为区分两种子状态：`child.recovering()` 为真时，
  新用户输入会等待恢复终态（最长 5s），超时同样 409，并让下一次输入尝试 `session/resume`，
  建议等待恢复；不在恢复中但 turn 仍开放（slot 已释放）时，新用户输入**不会触发任何恢复**，
  只会命中开放 turn 的 `409 turn_in_progress`（`suggest:"steer"`），只能等宿主终态落库。
  无 live runtime 但持久行
  `running` 或仍有开放 turn 行时，修改、删除、取消都返回 `502`
  （`error.code=upstream_unavailable`，`details.operation=session_resume_required`）；该状态
  cancel 也不可达，只能用新用户输入触发恢复或等待宿主恢复。
- 取消请求体是 `{"events":[{"type":"agent.session.input.cancel"}]}`，不带 `input`。
  事件内可传 `turn_id` 锁定目标。首次目标已结束或被替换返回 `409 session_conflict`，同一键改换目标返回 `409 input_conflict`。
  `202` 返回 `{inputId, accepted:true, disposition:"inserted"|"existing", mode:"turn", lastItemSeq}`；
  只写控制收据，不为取消本身追加 item 或创建 turn。收据在下发**之后**写，两种下发失败分开
  返回：首次下发失败（收据不存在或已回滚）返回 `503 queue_unavailable`
  （`details.operation=session/cancel`，文案为“取消未送达、未写收据、可用同键重试”）且不留
  收据；同键重放的**重发**失败（收据已存在）返回 `503 cancel_redelivery_failed`
  （`details.receipt=accepted`），文案明确“取消收据已存在，但本次重发未送达，可再次用同一键
  重试”。空闲时受理但不作用于下一轮。下发成功但宿主 30s 内未
  退出 slot 仍是 `202`（取消已送达，不等于已取消）；此时同键重放且该 turn 仍在 slot 中会
  重新下发 `session/cancel`，返回 `disposition=existing`、不新增 item，且不会取消后来启动
  的 turn（目标 turn 已离开 slot 时重放是 no-op）。若只存在 `queued` 预留，网关直接把它置为 `cancelled`，执行者不能再领取它。对正在运行的 turn，网关发送 ACP
  `session/cancel`，宿主是否停止在途生成须看终态，不能从 `202` 推断。
  已知边界：重发目标表 `accepted_cancels` 是进程内状态——actor 重启后同键重放命中持久收据
  返回 `202 existing`，但不会重发 cancel；收据写入失败发生在 `session/cancel` 已送达之后时，
  已送达的取消不会回滚，重试可能再次下发同一取消。
- create attach：同一 `logicalId` 已存在时，省略 metadata/prompt cache 保持原值；显式不同
  值 → `409 identity_conflict`。
- 普通输入受理时[预留](src/actor/service/commit.rs) `queued` turn，[执行者](src/actor/service/turn_job.rs)通过 `swarm_claim_turn` 将同一行改为 `in_progress`。取消（`stop_reason="cancelled"`）持久为 `cancelled`，实时官方帧是 `turn.completed`
  + `status="cancelled"`（不发送 `agent.session.turn.cancelled`）。
- 官方 `sessions.subagents.list/retrieve` 读 Peri 子线程树：`id` 是 thread id、`session_id`
  是 `logicalId`、直接子会话的 `parent_agent_id` 为 `root`、nested 保留父 thread id；
  含 nested 与 closed，不含 root；`instructions` 恒 `null`。`order` 默认 `desc`，
  按 `(opened_at, id)` 分页，非法 `after` → `400 invalid_query`。
- 未映射的官方资源一律显式 `404` + `unsupported_contract`（`details.resource`）：
  `traces`、`subagents/{id}/items`、`subagents/{id}/turns*`、`turns/{id}/items`。
  Bearer 校验先于 404。
- 会话 artifacts 已实现（下节）：官方四条路由由状态库 `swarm_artifacts` 与 OpenDAL blob
  后端提供；没有 REST 上传路由，内容只能由会话内注入的 `upload_artifact` 显式上传。

### artifacts

| 方法 | 路径 | 语义 |
| --- | --- | --- |
| `GET` | `/v1/agents/sessions/{logicalId}/artifacts` | 列表：`after`（本会话已有 artifact id，排他）、`order`（`asc`/`desc`，默认 `desc`）、`limit`（1..=100，默认 20）、`environment_id`（与所属会话当前投影的环境 id 比较；不同值返回 `200` 空页，无 hosted 环境时投影为 `""`）；响应 `{object:"list",data,first_id,last_id,has_more}`，按 `(created_at, artifact_id)` 排序；未知/重复 query 或 NUL → `400 invalid_query`；`POST` → `405 method_not_allowed`（不创建内容） |
| `GET` | `/v1/agents/sessions/{logicalId}/artifacts/{artifactId}` | 单个 artifact 投影；未知会话 → `404 unknown_agent`，未知/已删除/属于其他会话 → `404 unknown_artifact` |
| `DELETE` | `/v1/agents/sessions/{logicalId}/artifacts/{artifactId}` | 只删除元数据行 → `{id,object:"agent.session.artifact.deleted",deleted:true}`；内容寻址 blob 保留且无 TTL/GC（`expires_at` 恒为 `null`），删除会话级联删除元数据行 |
| `GET` | `/v1/agents/sessions/{logicalId}/artifacts/{artifactId}/content` | Peri 扩展：`application/octet-stream` 字节流，带 `etag`（内容 SHA-256）、`accept-ranges: bytes`；单区间 `Range`（`bytes=a-b`/`a-`/`-n`）→ `206` + `content-range`，多区间/不可满足 → `416 invalid_range`；`If-None-Match` 命中 → `304`，`If-Range` 与强 ETag 不匹配时忽略区间 |

- 投影字段（官方 `additionalProperties:false`）：`{id,object:"agent.session.artifact",session_id,environment_id,turn_id,path,size_bytes,created_at}`。`id` 形如 `art_<uuid>`，`session_id` 是 `logicalId`，`turn_id` 恒为 `""`，`path` 是上传时的 `name`，`environment_id` 取所属会话的环境 id；`size_bytes` 每次读取时从 blob 后端实时 `stat`（列表按 `PERI_SWARM_ARTIFACT_READ_CONCURRENCY` 并发），任一行 blob 缺失/失败/超时 → 整页或该次读取 `503 storage_unavailable`。
- 未配置 artifact 后端时四条路由 `503 storage_unavailable`，也不注入 `swarm_artifacts` MCP。上传没有 REST 路由：配置了后端（且有签名密钥）的会话在 `session/new` 和 `session/resume` 注入内部 HTTP MCP `swarm_artifacts`（HTTP，`POST /v1/internal/artifacts/mcp`，按会话 Bearer 令牌，JSON body ≤1 MiB，独立回环端口）。当前 ACP 默认延迟加载 `mcp__swarm_artifacts__upload_artifact`（直接使用裸名需配套 [#808](https://github.com/KonghaYao/peri/pull/808)）；调用方不得声明保留名 `workspace`、`peri`、`swarm_artifacts`（ASCII 大小写不敏感 → `409 identity_conflict`，仅相似名可用）。
- `upload_artifact` 支持 `type=none`（读会话工作区，拒绝路径中任何 symlink）和 `openai_hosted`（经沙箱文件桥流式读取）；单文件上限 `PERI_SWARM_ARTIFACT_MAX_FILE_BYTES`（默认 100 MiB），超限 `request_too_large`（工具错误 HTTP 200 + `isError:true`）。可选 `idempotency_key` 在会话内唯一，重放返回 `replayed:true`；`metadata` 是 ≤8 KiB 的 JSON 对象；落库前写入 `PERI_SWARM_ARTIFACT_STAGING_DIR` 暂存并计算 SHA-256。内部端点不在部署 Bearer 门禁内，入口层须像其它 `/v1/internal/` 路径一样拒绝公网访问。
- 存储：状态库 schema v5 的 `swarm_artifacts`（9 列）存元数据与 `sha256`；blob 写入 `fs` 根目录或 S3 的 CAS 键 `aa/bb/<sha256 余 60 位>`。详细路由、查询参数、错误码与 MCP 方法见[集成参考](../docs/reference/swarm-agent-integration.md) §2.7 与 §8.6。

### environments

| 方法 | 路径 | 语义 |
| --- | --- | --- |
| `POST` | `/v1/agents/environments` | 官方 `environments.create`：`{environment:{type:"openai_hosted",...}}`；只接受空配置，其他 `type` → `422 unsupported_environment`，有值的官方字段 → `422 unsupported_environment_field`（`details.param="environment.<field>"`），未知键 → `400 unknown_field`。经原生 v1 `PUT` 预留（`profile:"default"`、`source:"peri-swarm"`，不启动 worker），生成 `env_<uuidv7>`，返回 `201 EnvironmentInfo`（没有包装字段） |
| `GET` | `/v1/agents/environments` | 官方 `environments.list`：`after`（上一页末项 `id`，排他）、`order`（默认 `desc`）、`limit`（1..=100，默认 20）、`type`（只接受 `openai_hosted`）；响应 `CursorPage<EnvironmentInfo>`：`{object:"list",data,first_id,last_id,has_more}`；未知 query → `400 invalid_query` |
| `GET` | `/v1/agents/environments/{environmentId}` | 官方 `environments.retrieve`：`EnvironmentInfo`；本部署未预留 → `404 unknown_environment` |
| `DELETE` | `/v1/agents/environments/{environmentId}` | Peri 扩展：仅停止未被 hosted session 引用的环境并移除绑定，保留数据；`200 {id,object:"agent.environment.deleted",deleted:true}`；未知或已删除 → `404 unknown_environment`，有引用 → `409 environment_in_use`，沙箱服务失败 → `503 sandbox_bridge_unavailable` |
| `POST` | `/v1/agents/environments/{environmentId}/files` | `environments.files.create`：只接受 `{type:"inline",path:"/workspace/...",data:"<标准 base64>"}`；同路径替换普通文件，成功 `200` 返回 `{environment_id,object:"agent.environment.file",path,size_bytes}`。`type:"file_id"` → `422 unsupported_contract`（`details.resource="environments.files"`、`reason="files_api_unavailable"`） |
| `GET` | `/v1/agents/environments/{environmentId}/files` | `environments.files.list`：`limit`（1..=100，默认 20）、`order`（`asc`/`desc`，默认 `desc`）、`path`（默认且允许恰好 `/workspace`）、`page`（不透明游标，网关原样透传，沙箱服务按 listing key 校验）；响应 `{data,has_more,next}`，条目同 create |

- 状态直接来自沙箱服务 `GET /v1/sandboxes/{sandbox_id}`：`reserved`（从未启动）或
  `starting` → `pending`；`ready` → `ready`；`stopping`/`stopped` → `suspended`；
  `failed` → `failed`，未知值 → `pending`。实时观察不返回 `runId`；网关按观察结果
  判定状态，不推断已回收。
  服务 404 是 `failed` 项（`sandbox_not_found`）；服务不可达/超时/5xx →
  `503 sandbox_bridge_unavailable`。列表逐项观察（有界 N+1），不伪造状态。
- `environments.files` 的物理落点是绑定里的 `sandbox.workspacePath`；`/workspace`
  是官方逻辑根，两者指向同一目录。create 只接受 `/workspace/` 下的普通文件路径，
  拒绝 `\`、NUL、空段、`.`、`..`、首段 `.codex`/`.managed-agents*` 与
  `/workspace/outputs`。保留目录按 **ASCII 大小写不敏感** 比较（`.Codex` 同样
  拒绝）：这比官方 SDK 的精确匹配更严格，能拦住 `.Codex` 等 ASCII 别名，但不是
  跨平台物理安全边界。在大小写不敏感卷（如 APFS）上，Unicode 折叠别名仍可能
  指向保留目录：实测 `.managed-agentſ`（`ſ` 为 U+017F）与 `.managed-agents` 是
  同一 inode，`POST /workspace/.managed-agentſ/x` 返回 `200`。完整
  Unicode/文件系统级折叠不在本轮范围，作为已知限制记录。
- [Rust 文件桥](../peri-sandbox-service/src/files/v1.rs)使用进程内阻塞任务。网关接受解码后最多 4 MiB 的 inline 数据，向服务发送原始字节；v1 的 `application/octet-stream` 上传上限为 8 MiB，读取请求体的时限为 30 秒。普通文件操作不启动 worker。
- [写入准入](../peri-sandbox-service/src/files/bridge.rs)按进程限制为 64 个请求、64 MiB 声明字节（缺少长度按 12 MiB 计费，这不是上传上限）；每个目标最多 8 个活动或等待中的请求，按目标串行。超限时服务返回 `503 sandbox-busy`。
- [写入](../peri-sandbox-service/src/files/write.rs)持有环境写租约、目标锁和准入名额，直到实际 I/O 返回。停止与退役须等待写入结算。15 秒是获取目标锁后的进程内 deadline，不中断已经开始的系统调用。服务报告 `503 outcome-unknown` 或网关请求先超时时，文件可能已提交，先核实结果，不要盲目重试。
- [Unix 提交](../peri-sandbox-service/src/files/confined.rs)相对于目录文件描述符操作，同目录临时文件经 `fsync` 和 `renameat` 提交，提交前后复核目录身份。回滚只针对本次写入，不恢复旧内容。进程内串行不能约束外部写者或保证之后文件不变。
- [列表](../peri-sandbox-service/src/files/walk.rs)不跟随符号链接。每个扫描到的条目都占用 50,000 条预算，包括跳过的临时文件和符号链接。扫描完成后排序分页；每一页都需要重新扫描。列表不是跨页一致快照。
- 游标与过滤：`page` 按 listing key 校验，允许保留首段与反斜杠（只参与排序比较，
  不访问文件系统），分量 1..=128；`path` 过滤仍套用严格写地址规则（`.codex` 等
  仍 `400`）。
- 文件面错误：未知环境或沙箱服务 404 → `404 unknown_environment`（服务 404 的
  `details.reason="sandbox_not_found"`）；服务不可达 → `503 sandbox_bridge_unavailable`；
  服务 400/409 → `400 invalid_request`（`details.reason` 保留服务码，服务的 `409` 对外是
  `400`）；服务 413 → `413 request_too_large`；服务 503（含 `sandbox-busy`/
  `outcome-unknown`）→ `503 sandbox_bridge_unavailable`，`details.upstreamStatus`/
  `details.upstreamCode` 保留。list 的 50,000 条目扫描预算超出时是 `413` +
  `details.field="page"` + `details.reason="scan_budget_exceeded"`（不带
  `maxBytes`），与 create 的 4 MiB 文件上限区分。list 只返回普通文件条目；条目本身
  是符号链接时不返回，读路径不跟随 symlink；过滤目录不存在返回空页。list 是
  **best-effort 快照**：每个子目录只在子树读完后复核一次；该复核之后或扫描其他
  兄弟目录期间发生的删除/替换，已读条目仍可能出现在本页；不保证与写入线性一致。
- 公开 `cwd` 是工具实际执行目录：hosted 会话有绑定时等于 `sandbox.workspacePath`；
  `environment=none` 或无绑定时回落网关工作目录。存储行 `cwd`（`session/new.cwd`
  与重复 create 的冲突判定）仍是网关工作目录，不随投影改变。
- 独立环境与 `POST /v1/agents/sessions` 的 hosted 环境共享同一绑定：用
  `environment:{type:"openai_hosted",environment_id:"env_..."}` 复用，id 未绑定时
  `400 invalid_input`（`details.reason="not_bound"`）。独立创建时绑定行以空
  `logical_id` 哨兵表示无属主会话，首个 attach 的会话原子接管。
- [删除独立环境](src/service/environments.rs)先排除仍有引用和专用 Vault 环境，再向沙箱服务发送 `POST .../stop`，不删除工作区。成功或明确的沙箱不存在才继续按无引用条件删除绑定。其余停止错误返回 503 并保留绑定。原生停止请求的单次超时为 25 秒；`202` 时的重试窗口另计，见 [native_stop](src/sandbox/client/native.rs)。
- 官方投影只含 `id`/`object`/`status`/`type`/`files`/`plugins`/`skills`；`files`
  恒为 `[]`，不是文件列表（用 `environments.files.list` 读取）。失败时
  额外带 `error`（网关扩展，官方 `EnvironmentInfo` 没有该字段）。环境投影不暴露
  sandbox id、workspace 路径、run id 或内部 MCP URL；会话投影的 `sandbox` 与公开
  `cwd` 按上文暴露 `workspacePath`。

### SSE 语义

| 场景 | 帧 | 终止 |
| --- | --- | --- |
| 实时（先开流，再 POST） | 自定义 `item`（用户输入先于 `turn.started`；assistant chunk 仍发自定义 `item` + 自定义 `delta`）+ 自定义 `turn`（`started` → `completed` \| `failed`）+ 官方 `agent.session.turn.created` → `turn.item.added` → 首 chunk `content_part.added` → 每 chunk `output_text.delta` → 终态 `output_text.done`/`content_part.done`/`item.done` → `turn.completed` \| `turn.failed` → `agent.session.idle` \| `failed`；可能有 `gap` | 原生客户端看 `turn.state`；官方 SDK 看 `agent.session.idle` / `agent.session.failed` |
| 回放（显式 `after`/`afterSeq`/`Last-Event-ID`） | 自定义 `item` + 同一套官方帧，没有自定义 `turn` 帧，也不重播实时 `delta`；每条 assistant 完成行合成**一条全文** `output_text.delta`（没有原始 chunk 边界）；新写入的数据只给合并后的最终 item，历史多行 item 会按 `seq` 逐行发出 `item` 帧（客户端按 `itemId` 自行折叠）；可能有 `gap` | 官方 SDK 在 turn 终态后的 `agent.session.idle` 结束；原生客户端看 `payload.complete === true` |
| 无游标订阅 | 不读历史，只收订阅之后的实时帧 | 同上；要补历史必须显式给游标（`afterSeq=0` 回放全部） |
| `after` 等于/超过末尾 | 只有心跳 | 不会自行关闭；用客户端超时、`AbortController` 或 `items.list` |
| 心跳 | `{ "lastItemSeq": N }` | 只由持久化 item 推进（长 turn 期间可能整轮不变）；无 `seq`、无 `state`；不是本流已投递的位置 |

- 实时帧序不是「先 `turn.started`」：用户输入的自定义 `item` 先到，官方 `turn.created`
  随后；不要收到 `turn.started`/`turn.created` 就清空已到达的帧。
- assistant/thought 的自定义 `delta` 帧没有 `id:`、不落库，也不能用于续读；同一
  `(agentId, messageId, kind)` 的合并行在 turn 终止时只落一次（`complete:true`），
  answer 与 reasoning 共享 `messageId` 时是两条 item。assistant 另有官方
  `output_text.delta`：实时逐 chunk，回放一条全文，二者的 `event_id` 不同；thought
  不发官方 reasoning delta。首 chunk 的官方 `item.added`/`content_part.added` 在实时
  发出，回放从完成行重建；两者按 `itemId` 派生同一 id。自定义 `item` 帧仍保留。
- `POST /events` 的普通新回合输入收到 `202 inserted` 表示 receipt、用户 item 与 turn 预留已持久化，turn 在
  后台执行；失败在流上以 `turn.failed`/`session.failed` 出现。要观察本轮先开流再 POST；
  `ack.lastItemSeq` 已包含用户输入，不能用它开流补看本轮。
- `POST /sessions` 加请求体 `"stream": true` 先建立订阅并返回 `200 text/event-stream`，再执行首轮；
  响应不等待首轮，但缓冲区仍有界，读取过慢同样按 `gap` 处理。`stream` 是请求体字段，不是 query
  参数；非 stream（`"stream": false` 或缺省）返回 JSON 收据：首次 `201`、attach `200`。
- 无游标订阅是 `Tail`：只收实时帧，不读历史；`after=0` 才回放全部。`Last-Event-ID` 与
  `after`/`afterSeq` 等价，同时给出必须一致，否则 `400 conflicting_cursor`。
- 直接 HTTP 必须按流读取 `response.body`，不要 `res.json()`/`res.text()`；只有**持久化
  item** 帧的 `id:` 是 seq。实时 `delta`、自定义 `turn`、官方 `agent.session.*` 与
  `gap` 帧不带 `id:`，不推进 `Last-Event-ID`。
- 订阅落后超过通道容量时收到一帧 `gap` 后流即结束（可能丢掉 turn 终态）；按最后渲染的
  item `seq` 重连补齐。`gap.toSeq` 是被丢弃持久化行的 `seq` 上界（按本流最后已投递
  item 加上丢弃帧数推算），可能高于会话当前游标；不落库的 delta 不占 `seq`，不能按
  差值推算丢弃行数。
- 心跳间隔由 `PERI_SWARM_SSE_HEARTBEAT_MS` 决定（默认 15s，最短 1ms）；空流是否收到
  心跳取决于网关进程配置。

### items 帧

| 帧 | payload | 聚合与终止 |
| --- | --- | --- |
| 用户输入 | `{ role: 'user', text, inputId? }` | 单帧，无 `delta`/`complete`；不参与 assistant 聚合 |
| assistant delta | `{ role: 'assistant', messageId, text, delta: true }` | 新数据**仅实时**：不落库、无 `seq`，`items.list` 和回放不会返回；按 `messageId` 聚合。对应的官方 `output_text.delta` 实时逐 chunk、回放一条全文 |
| assistant complete | `{ role: 'assistant', messageId, text, complete: true }` | 新数据在 turn 结束时写入该条目的唯一持久化行；历史多行按 `itemId` 整组读取并投影：最终文本 = **首条** complete 的 `text` + 其后（`seq` 更大）**delta** 帧的 `text`。后续 complete 帧只是该代 delta 的累计文本，不再追加（否则两代会拼成 `hellolo`）；thought 流同一规则。由 `peri-swarm/src/service/official_items_test.rs::multi_generation_streams_project_the_first_completion_plus_late_deltas` 定义（首条 complete.text + 迟到 delta） |
| `tool_call` / `tool_update` | `{ toolCallId, title, status, input?/body? }` | 按 `toolCallId` 聚合；可能先到无 input 的帧 |
| `tool_result` | `{ toolCallId, status, title?, output? }` | 终态；文件内容不在 `output` |

- 恢复期（没有 gateway turn）写入的根 assistant `complete` 行额外带 `recovered: true`，
  不含 `phase`/`outputIndex`；回放只发 `item` 帧，不归属前后 turn，也不推导官方 item 帧。
- `items.list` 返回 `object:"list"`。`items` 是该页各条目的全部原始行；同一条目的历史
  delta/complete 共享 `id`，逐帧消费不要按 `id` 去重。新数据的实时 delta 与合并行也共享
  `itemId`，但 delta 没有 `seq`，不能用作游标。
- `data` 是官方 `AgentSessionItem` 投影，包含 `type`、`id`（原始 `itemId`）和
  `turn_id`，没有 `seq`。最多每个 itemId 一项：用户与助手为 `message`，thought 为
  `reasoning`，工具调用/结果为 `function_call` / `function_call_output`。MCP 工具名保留在
  `name`（来自 ACP `title`：宿主必须把工具名写在 `title` 里），调用与结果用
  `call_id=toolCallId` 跨页关联。`function_call.status` 优先取同页输出；没有同页输出时，
  所属 turn 已终止（`completed`/`cancelled`/`failed`）为 `incomplete`，仍在运行为
  `in_progress`，跨页不回填——请结合同 `call_id` 的 `function_call_output` 判断真实结果。
  `reasoning.summary` 承载 Peri 的**原始** thought 文本，不是官方语义的推理摘要。
  `receipt`、`approval`、`tool_update`、子 agent、所需帧截断、恢复期根输出
  （`payload.recovered=true`）或无法归属 turn 等条目只在 `items`。恢复行不参与 turn
  开/闭，也不让后续用户消息被误判成新 turn。
- `data` 的顺序取条目在该页的原始顺序（item 的 `MAX(seq)`），不是所选完成帧的 `seq`；
  迟到 delta 让两者不一致时顺序仍按 `MAX(seq)`。页内 `seq` 缺口需要回扫历史确认 turn
  归属，每个参与投影的原始页最多回扫 8 次，每次最多读 10 页原始行。超过任一上限后，
  受影响的条目只在 `items`，不伪造 `turn_id`；缺口过多时可减小 `limit` 或用 `afterSeq`
  分段读取。
- `limit` 按条目计，也限制每次存储读取的聚合行预算（1..=500，默认 200）。每个存储页只投影
  一次：扫到首个非空 `data` 就返回；一直没有投影时，确证到尾才返回空 `data`。`items` 纳入
  所有扫描到的整组，按 `seq` 随 `order` 排序，行数可能超过 `limit`；`data` 不超过 `limit`。
- `has_more` 与 `hasMore` 同值。`nextCursor` 仅在还有条目时给出，是最后纳入组的最大 `seq`。
  数字游标 `afterSeq` / `after` 和 `after=itim_...` 都按组最大 `seq` 排他；后者用请求时的
  组最大 `seq`，会越过此时已追加的帧。传 `cursor` 会得到 `400 invalid_query`。
  默认 `order=desc`（`after` 指向更旧的组），升序需显式 `order=asc`。
- 单次请求最多读 100 个存储页（含首页）；2000 条是**纳入**上限，不是读取上限：存储层先取
  `limit+1` 个候选组的全部帧再丢弃未纳入的组，历史回扫不计入。纳入按 `seq` 去重。升序探到
  下一页游标 `>= lastItemSeq` 时停止（不追并发追加），返回已累积页；此时仍是 `200`，形状为
  `data=[]`、`has_more=true`、`nextCursor` 为本页原始游标（下一页游标达到或越过
  `lastItemSeq`，且该页没有可投影条目）。原生客户端可沿该游标继续，SDK 因空 `data` 停止，
  因此在该边界可能比原生游标遍历少看到条目，但不是错误。超出纳入预算或游标无法推进时返回
  `422 items_scan_limit`，恢复方式随成因不同：目标 item 之前累计了 2000 条内部行时，用
  `afterSeq`（取这些行的最大 `seq`）或 `after=<内部 item id>` 把游标移到它们之后、目标 item
  之前再读，不要移过目标 item；单个 item 自身超过 2000 行时，存储层按整组返回、无法纳入，
  只能跳过该 item 再读，该 item 的帧不会出现在响应里（减小 `limit` 无效）；100 页读取预算
  触顶时，减小 `limit` 只会更快耗尽，应缩短起点到目标的距离（用更近的游标）；游标不能严格
  推进时重试或改用 `afterSeq`。上游读取失败返回 `502 upstream_unavailable`。
  两类错误均不返回部分页或游标。
- SDK 用最后一个 `data[].id` 翻页；只有每次续页都正常返回非空 `data`、且已返回的 item 不再
  增长时，它才与 `nextCursor` 覆盖同一批可投影条目，且续页会重扫该 id 之后的内部行，因此在
  预算边界上可能比原生更早触发 `items_scan_limit`。命中升序观察上界而 `data=[]` 时同样
  产生分叉，item 未增长也不例外：例如已返回 `seq=1`，续页的分页边界停在 `seq=2` 的
  内部条目并命中上界（`data=[]`、游标 2），并发写入的 `seq=3` 可投影条目对 SDK 不可见，
  原生从游标 2 继续则能读到。已返回的 item 若又追加了帧，`after=<itemId>` 按请求时的当前
  `MAX(seq)` 解析，可能跳过中间尚未读到的可投影条目（例如末项 `seq=2`、`nextCursor=3`、
  `seq=4` 有可投影条目，末项增长到 5 后解析为 5，越过 4），而数字游标仍会包含它。升序响应
  也可能包含 `lastItemSeq` 之后的并发追加帧。完整原始行遍历应使用 `nextCursor`/`afterSeq`
  并读 `items`。
- `POST /events` 的用户输入在原始行中是 `kind=message`。事件 `Idempotency-Key` 的非 UUID 值
  按 `UUIDv5(namespace, logicalId + "\0" + key)` 派生；键区分大小写、不 trim，空头视为缺省。
  UUID 键按**字面**文本原样使用（花括号、无连字符、大写等非规范写法都接受），同一逻辑键
  写成两种串会得到两条收据：重试请复用同一字节串。原生 body `inputId` 仍需 UUID，同时发送
  header 时必须与解析后的值一致。可重放的同键同内容重试返回 `existing`，不追加 item。失败收据或提交已不在途且 `accepted` 对应回合缺失或已失败时，返回 `503 queue_unavailable`（`details.operation=replay_failed_input`），不补执行。非 UUID 原键
  不会持久化或回显。用户输入仍为 `kind=message`，没有 `kind=user`。
- `/items` 的 actor `ListItems` 回复也使用 `ItemPage`。从原始 `data` 升级为官方投影时，
  actor 与 gateway 必须用同一版本整体重启；混用版本可能使 `/items` 返回
  `502 upstream_unavailable`（`details.operation=swarm_actor`）。

### hosted 投影

| 字段/行为 | 网关投影 | 判断方式 |
| --- | --- | --- |
| `environment.type=none` | `environment` 只有 `{"type":"none"}`；顶层 `sandbox` 为 `null` | 用 session id / logicalId 识别会话，不要从 `environment` 取 id |
| `environment.type=openai_hosted` | `environment.id` 等于 `sandbox.logicalEnvId` | 用它复用逻辑环境 |
| `sandbox.state` | 会话 GET retrieve 观察实时状态：`reserved` → `cold`，`starting` → `starting`，`ready` → `ready`，`stopping`/`stopped` → `stopped`，`failed` 或 `404 sandbox_not_found` → `failed`；未知值 → `null` | `sessions.list` 及 create/update/cancel 仍投影 `state:null`，不为投影调用沙箱服务 |
| `sandbox.runId` | 会话 retrieve 只接受身份与绑定精确相符、且显式包含 `runId`（字符串或 `null`）的实时观察；观察失败时保留上次预留值 | `sandboxId`、`workspacePath` 始终来自绑定；不回写实时状态 |
| `cwd` | hosted 有绑定时等于 `sandbox.workspacePath`（工具实际执行目录）；`environment=none` 或无绑定时是网关工作目录 | 持久行 `cwd` 仍是网关工作目录；`session/new.cwd` 与重复 create 的冲突判定不变 |
| `tool_result.output` | 只有退出摘要，没有文件内容 | 读 workspace 或沙箱服务状态接口 |

共享环境的绑定在创建时与会话行一起提交。删除会话时由其余引用者保留绑定，不停止
共享沙箱；最后一个会话删除并关闭 ACP child 后，网关重查绑定并尽力停止沙箱。停止
失败只记警告，仍返回 `200 SessionDeleted`；不会删除工作区数据。

`swarm_bindings` 是绑定权威，沙箱服务侧 `bindings.json` 只是派生缓存；恢复时先读状态库
绑定，缺失即失败，`sandboxId`/`workspacePath` 变化按 `sandbox_binding_changed` 拒绝。

### 创建中断与恢复

```mermaid
stateDiagram-v2
  [*] --> creating: 写完整会话行
  creating --> idle: session/new 成功
  creating --> creating: 重试同一 logicalId
  idle --> running: 接受 turn
  running --> idle: turn completed/failed
```

- `state=creating` 不是终态；用同一 `logicalId` 重试 create 完成核对。
- 对普通会话，[通过身份核对的 create 重试](src/actor/service/host.rs)先 `session/resume`；
  只有恢复失败且[持久元数据明确返回 NotFound](src/actor/runtime/host_open.rs)时才以**同一个**
  root id 发起 `session/new`，不重新生成 root id。恢复失败保留 `creating`，按[实际宿主错误](src/actor/service/errors.rs)
  处理，例如 provider 未配置时为 `502 agent_error`，不要依赖嵌套的 attach/spawn 诊断。
- 恢复成功返回 `created=false`。普通 HTTP 首轮输入走[稳定收据](src/actor/service/turns.rs)，
  不因重试重复执行；冷会话已有历史时可能直接返回原会话。追问用 `POST /events` 和新输入键。
- `GET`/`items` 只读投影，不驱动恢复；`POST /events` 的首次输入只走 `ensure_live`，
  不会补做创建恢复。

## 已知限制

- 模型侧没有内置真实供应商；本地验收使用确定性 stub。真实模型需要
  `PERI_SWARM_SETTINGS_JSON` 中的 provider/profile 配置。
- OpenAI 直通（`PERI_SWARM_OPENAI_PASSTHROUGH`）只实现 `/v1/chat/completions` 与
  `/v1/models`；settings 只在启动时读取，轮换 client key 或增删别名需要重启；没有
  按调用方的配额、限流或审计隔离。
- 宿主在 turn 中退出后，历史查询返回已存状态。下一条新用户输入触发原会话恢复；同步中断的旧 turn 记录为失败，Peri 按持久 MQ 恢复待处理工作。
- 新写入的回放不保留原始 chunk 边界：assistant 只有 turn 终止时的合并行，回放由该行
  合成一条全文官方 `output_text.delta`；实时仍逐 chunk。`delta` 的自定义 `item` 帧仅
  实时可见；历史逐 chunk 行仍按 `seq` 逐行发出 `item` 帧，客户端按 `itemId` 自行折叠。
  实时与回放的 delta `event_id` 不保证一致，跨重连去重不能依赖它。
- turn 执行中崩溃会丢失该 turn 尚未写入的 assistant/thought 文本（已落库的
  user/tool/approval 行不受影响）；恢复从最后一行继续，不重建在途文本。
- 合并 payload 超过 1 MiB（`MAX_PAYLOAD_BYTES`）时按 `{_truncated:true,
  originalBytes}` 存储并置 `truncated:true`，`seq`/`itemId` 不变；实时 delta 不受
  影响，但回放与 `items.list` 看不到全文。
- 真实两库 PostgreSQL 已验证 Swarm 共享绑定转交和最后引用删除；这不等于清除沙箱服务的
  工作目录或预留。Loom 存量自动迁移（本版本不支持）、双副本并发首启与删除事务的故障
  边界尚待验收。
- `turns.usage` 记录宿主上报的每 turn token 累计（只有 context、缺少 `_meta` 时仅写
  `context_used`/`context_size`；从未上报时仍为 `null`）。同时协商 `peri.tokenStats` 与
  `peri.usageCoverage` 后，provider 未返回 usage 的调用会产生一条 `tokensReported=false`
  收据：该 turn 的 `model_calls` 计入这次调用，但仍没有 token 计数。`coverage` 由计数
  派生：该 turn 所有调用都没上报 token 才是 `"none"`，部分上报是 `"partial"`。`calls`
  保持「有 token 上报的调用数」旧语义，`model_calls` 才是全部已观察调用；聚合含无
  `model_calls` 的旧行时 `coverage:"unknown"`、`model_calls` 只是下限。辅助调用（标题/预测/compact）不计入
  `turn.usage`；子 Agent 的调用与 token 并入父 turn，`request_ids` 可能混合 root 与
  child，无法按来源拆分成本。`subagent_id` 恒 `null`；
  `prompt_cache_options` 只持久化/回显，本地模型链
  是否使用未验证。官方 SDK 的删除已通过本地 Rivet engine，后台 `ctx.destroy` 的完成时机仍待独立观测。
- 沙箱空闲回收关闭运行实例但保留 MCP URL、sandboxId 和工作区；下一次工具调用
  唤醒新 run。已跟踪的后台任务在同一沙箱服务进程中保活，终态后恢复空闲计时。显式
  停止的环境须重新预留；不承诺沙箱服务重启后恢复在途任务。
- SDK 探针中的取消在完成边界收到 `completed/end_turn`；真实模型生成中断、
  跨故障域恢复与无 fencing 条件下的双宿主接管没有验收。
- MCP `defer_loading:false` 的 direct 提升依赖对应 server 已连接：池在后台执行
  `initialize`/`tools/list`，连接完成前发生的首轮 Reason 可能看不到这些工具，下一轮
  自动出现。`required`（首轮前必须初始化）未实现，不能把 `defer_loading` 当作启动依赖。
- hosted 会话 GET retrieve 观察沙箱服务的单次请求上限为 1500ms。`404 sandbox_not_found`
  只将 `state` 置为 `failed`；其他 404、超时、传输、5xx 或无效响应保留持久投影，
  不因此返回 503。`sessions.list` 仍投影 `state=null` 和上次预留的 `runId`，不访问沙箱服务。
- `environments.files` 只支持 inline create/list；`file_id`（Files API）、下载、删除、
  环境文件持久化表与 `EnvironmentInfo.files` 初始文件引用都未实现。Rust 契约测试用
  `SandboxStub` 覆盖请求/响应与错误映射，未在真实 sandbox 内验证 `Read` 读取、官方 SDK
  files 调用或真实沙箱服务冷/热切换。list 逐项观察环境时页上限 100。环境 DELETE
  与沙箱服务停机不是原子操作：最终检查可保留新 attach 的绑定，但无法撤销停机。现有两条
  `logical-env-state-*` 遗留绑定由运营分别核实无会话引用、且服务返回 `404 sandbox_not_found`
  后，再用新 DELETE 清理；本变更不直接修改部署数据。
- 会话 artifacts 没有 REST 上传路由：只有配置了 artifact 后端（且网关能取到内部端点与
  签名密钥）的会话才注入内部 HTTP MCP `swarm_artifacts`，其唯一工具 `upload_artifact`
  是唯一写入口；未配置时四条 REST 路由 `503 storage_unavailable`。内部 MCP 端点
  `POST /v1/internal/artifacts/mcp` 不在部署 Bearer 门禁内，部署入口（nginx 等）须拒绝
  `/v1/internal/` 公网访问；按会话令牌由部署 API key 派生，有效期内同一秒签发的令牌相同
  （无按请求 nonce 或单独吊销），JSON body 上限 1 MiB。
- artifacts 删除只删元数据行，内容寻址 blob 不回收（无 TTL/GC，`expires_at` 恒为 `null`）；
  删除会话级联删除元数据行，blob 同样保留。`size_bytes` 每次读取实时 `stat`，任一行 blob
  缺失、存储失败或超时会让整页或该项返回 `503 storage_unavailable`，不返回缓存大小。
- 官方 artifacts 投影之外：`turn_id` 恒为 `""`、`path` 等于上传时的 `name`、
  `environment_id` 取会话当前投影（过滤不同值返回 `200` 空页）；`/content` 的 `Range`/
  `ETag`/`If-None-Match` 是 Peri 扩展。`upload_artifact` 失败在 JSON-RPC 内以 HTTP `200`
  + `isError:true` 返回；成功 `structuredContent` 在官方字段外多一个 `replayed`。对
  `openai_hosted` 的流式读取同样遵守 artifacts 单文件上限。`type=none` 拒绝路径中任何
  symlink。
- `check-config` 会解析并拒绝非法的 `PERI_SWARM_ARTIFACT_*` 配置，但报告没有 artifacts
  能力字段，`--probe` 也不探测 blob 后端。
- `peri-swarm` 默认只绑定 loopback，非 loopback 需显式开关；只有单 Bearer，自身不做
  TLS，入口依赖外部 Nginx/Gateway。外部 engine 配置面已实现，但未在活体 engine 上验收；
  沙箱服务地址默认只接受 loopback，跨容器需显式 `PERI_SWARM_SANDBOX_ALLOW_NON_LOOPBACK=1` 并配置
  外层 token，真实 Compose 网络下的可达性、多副本部署、跨机调度、多租户、Linux SRT
  与真实第三方 MCP 未验收。已有证据的「1000 并发空 session」只覆盖创建/连接路径，
  **不是** 1000 个 Agent 同时推理的吞吐或长时内存（见上文验收链接）。
- Vaults 只在本机单元/契约测试与本机沙箱服务上通过：未构建或启动 Vaults Compose overlay，
  未连隔离 PostgreSQL，未跑真实 Linux provider/SRT 出站、两跳 TLS/NGINX 或 dogfood；
  生产开关保持关闭。首版只支持 `environment_variable`，`static_bearer`/`mcp_oauth` 固定
  422；没有归档、跨主机/跨副本执行或在线 key ring；macOS 的普通进程组不能证明后代停止，
  因此禁用 Vault 执行（不影响普通 sandbox）。原
  `binary_gateway_and_offline_drain_keep_vault_owner_boundaries` 生产接线夹具随 Bun
  服务一并移除，未运行；`vault-drain`/`vault-rekey` 目前只有替身 provider 与本机 store 证据。

## 生产部署拓扑（目标）

下图用于说明目标部署的组件边界，不是部署步骤。Peri Swarm Server 即上文的网关；
仓库目前没有对应的生产编排或验收记录。跨机调度、多租户和跨实例接管缺少实现或验收，
不能套用本地配置推断上线能力；差距见下表。

```mermaid
flowchart TB
  subgraph EDGE["边缘"]
    SDK["远程客户端<br/>OpenAI SDK"]
    OPS["运维 / 控制面"]
  end

  subgraph ING["入口层（部署时提供）"]
    IG["Nginx / API Gateway<br/>TLS 终止 · 统一鉴权 · 配额 · 审计<br/>SSE 不缓冲"]
  end

  subgraph APP["应用层：Peri Swarm Server 副本组"]
    subgraph SP1["Server 进程 #1"]
      subgraph SL1["无状态接口"]
        P1["axum /v1 · Bearer"]
      end
      subgraph AL1["有状态 actor"]
        A1["SwarmActor<br/>agent/&lt;logicalId&gt;"]
        H1["ACP Host<br/>Peri 库"]
        A1 --> H1
      end
    end
    subgraph SPN["Server 进程 #N"]
      subgraph SLN["无状态接口"]
        PN["axum /v1 · Bearer"]
      end
      subgraph ALN["有状态 actor"]
        AN["SwarmActor<br/>agent/&lt;logicalId&gt;"]
        HN["ACP Host<br/>Peri 库"]
        AN --> HN
      end
    end
  end

  subgraph RIVET["Rivet engine 集群（3+ 实例）"]
    ELB["入口 LB<br/>6420 · TLS · 1h idle"]
    E1["engine 实例 A"]
    E2["engine 实例 B"]
    ELB --> E1
    ELB --> E2
    E1 <--> E2
  end

  subgraph SANDBOX["沙箱主机池（需放开 loopback 校验）"]
    SBX["Rust 沙箱服务<br/>（peri-sandbox serve）"]
    subgraph SRT["SRT 沙箱"]
      PX["peri mcp-start<br/>Peri 可执行进程"]
    end
    SBX --> PX
  end

  S1[("PostgreSQL 会话库")]
  subgraph STATE["PostgreSQL 状态库（可同实例）"]
    S2[("swarm_meta + swarm_* 表")]
  end

  MODEL["模型供应商<br/>HTTPS"]

  SDK -->|"HTTPS"| IG
  OPS --> IG
  IG -->|"HTTP"| P1
  IG --> PN
  P1 <-->|"typed action"| ELB
  PN <--> ELB
  ELB <-->|"route"| A1
  ELB <--> AN
  P1 -.->|"前置读"| S2
  PN -.-> S2
  A1 -->|"写"| S2
  AN --> S2
  H1 -->|"PostgreSQL"| S1
  HN --> S1
  H1 -->|"HTTPS"| MODEL
  HN --> MODEL
  H1 -.->|"MCP"| SBX
  HN -.-> SBX

  classDef stateless fill:#e8f1ff,stroke:#4a7fd8,color:#0b2545
  classDef stateful fill:#fff0e2,stroke:#d1843a,color:#4a2400
  class P1,PN stateless
  class A1,H1,AN,HN stateful
  style SL1 fill:#e8f1ff,stroke:#4a7fd8
  style SLN fill:#e8f1ff,stroke:#4a7fd8
  style AL1 fill:#fff0e2,stroke:#d1843a
  style ALN fill:#fff0e2,stroke:#d1843a
```

### 网络分段

- 公网只暴露入口层；Peri Swarm Server、Rivet engine 与两个 PostgreSQL 库全部在私网，
  客户端不直连 `8080`。
- 入口层只做南北向 HTTP；`agent/<logicalId>` 的 actor 分配由 Rivet engine 负责，
  Ingress 不需要粘滞会话。
- 会话库与状态库由两个 DSN 分别指向（可以是同一实例的两个数据库），Server 分别直连，
  两库都需要写权限；状态库 DSN 不得指向会话库的数据库。

### 进程内分层

同一份 `peri-swarm` 二进制里逻辑上分成两部分；当前没有 API-only / actor-only 的 role
开关，每个副本同时承担两者。

| 维度 | 无状态接口 | 有状态 actor |
| --- | --- | --- |
| 入口 | axum `/v1`、Bearer、body limit | `SwarmActor` action、`GET /events` |
| 职责 | 校验、公开契约投影、SSE 包装 | 会话执行、进程内 ACP Host、事件序列 |
| 内存状态 | 无会话状态；只有 client 与 store 句柄 | live ACP Host、事件广播、会话视图 |
| 持久状态 | 少量前置读（`rootSessionId`、404） | 以状态库为准写行、items、绑定 |
| 多副本 | 任意副本处理任意请求 | 一个 `agent/<logicalId>` 同一时刻只在一个副本 |
| 转发 | 经 Rivet client 发 typed action | 由 engine 定位；副本间不直连 |
| 失败/重建 | 副本可随时替换 | 只读恢复 + `session/resume`；在途 turn 502 |
| 扩缩容 | 加副本即可 | 由 engine 放置；保留 spare capacity |

请求路径：无状态层解析 → typed action → engine → 承载 actor 的副本；actor 的 `on_start`
只恢复只读视图。沙箱侧的 `peri mcp-start` 是独立 Peri 进程，属 workspace MCP，不算
这两层。

### 组件分离条件

| 组件 | 生产位置 | 落地前置（当前差距） |
| --- | --- | --- |
| 传统 Gateway（Nginx 等） | 独立边缘层 | 不需要自研；`PERI_SWARM_BIND_ALLOW_NON_LOOPBACK` 未开启时 Server 只能 loopback，需同机代理 |
| Peri Swarm Server（`peri-swarm`） | 可替换副本组（每副本同时是 Rivet node） | 仓库内无多副本编排；副本间共享 engine、namespace、pool 与部署身份；在途 turn 的跨实例接管是设计非目标 |
| Rivet engine | 3+ 实例 + LB（独立主机组） | endpoint/token/namespace/pool 与 spawn 已可配置；非 loopback 必须 `never`；客户端只接受明文 `http`，TLS/CA 未支持 |
| `peri-sandbox` | 沙箱主机池 | `validate_sandbox_url` 只接受 loopback `http`；远程需 HTTPS 与主机认证 |
| Swarm 状态库 | 同一 PostgreSQL 实例或独立实例 | 与会话库不同数据库即可；DSN 支持 TLS 参数（SQLx rustls），跨机需网络隔离 |
| 模型供应商 | 公网 | 无 |

### Rivet engine 怎么部署？

这里的 engine 是 Rivet 的 control plane（本地 3.1.1，`:6420`），不是 Peri 进程或 ACP
Host。Peri 侧的运行单元是 actor 实例：`peri-swarm` 的 `SwarmActor`（key
`agent/<logicalId>`）。早期试验性 `@peri-code/rivet` 的 `PeriChatActor` 已随适配层移除；
Peri Swarm 是唯一 actor 主线。control plane 选择承载
actor 的 node、按需唤醒，并把 HTTP/WebSocket 请求转发给该 node；actor 逻辑跑在连到
同一 control plane 的 Server 进程里。node 不需要公网地址或 actor 入站端口。

官方生产形态不是「一台 engine」，而是 3+ 个 engine 实例 + 前置 LB（6420/TLS/1h idle），
每个实例独立块盘并共享启用 versioning 的 bucket；单机只适合开发。所有 Server 副本必须
使用同一 endpoint、namespace 与 pool，并先创建 pool。endpoint 填**集群入口 LB** 地址，
不填单个实例；客户端不做集群发现。依据：
[Architecture](https://rivet.dev/docs/architecture)、[Nodes](https://rivet.dev/docs/nodes)、
[Control plane production checklist](https://rivet.dev/docs/deploy/self-host/control-plane/production-checklist)。

control plane 是 Rivet 官方组件，Peri 不实现也不设计其内部：本地由 `rivetkit` 下载到
`~/.rivetkit/engine/v3` 并按需拉起，生产直接部署官方 `rivetdev/engine`。Peri 只负责
配置面与部署编排（LB、TLS、namespace/pool、凭据、bucket 与磁盘）。

配置面已可外置：endpoint、token、namespace、pool 由环境变量提供，token 只按变量名引用；
`PERI_SWARM_RIVET_ENGINE_SPAWN=never` 关闭本地拉起，非 loopback endpoint 启动前做 5s
TCP 预检，不可达直接失败。仍未支持连接安全：只接受明文 `http`，官方生产要求 6420
前置 TLS 与 1h idle。endpoint 的字面地址必须是环回、RFC1918、ULA 或 link-local；
域名不做 DNS 解析，由部署保证指向私网。

仅把 engine 搬到另一台机器，不会自动获得生产调度能力。Rivet 已负责 node 放置、唤醒与
15s 重调度；Peri 侧仍不承诺在途 turn 接管：设计把跨机调度、租约/fencing 与跨实例接管
列为非目标，`running` 行在重建 actor 上返回 502。扩副本前先固定部署边界。

### 入口层（Ingress）

入口层用现成的传统 Gateway（Nginx、Envoy、云 API Gateway）即可，不需要 Peri 自研：
它只做 TLS 终止、统一鉴权、配额与审计。Peri Swarm Server 是 Agents API 的应用层
服务（`/v1`、Bearer、SSE），本身没有这些能力。要求：

- 入口只做 HTTP 负载；副本之间没有点对点 actor 连接（node 不开放 actor 入站端口），
  action 由 engine 转发到承载 actor 的副本，按 `logicalId` 路由，不依赖粘滞会话。
- 关闭响应缓冲，SSE 逐帧透传；读超时大于 `PERI_SWARM_SSE_HEARTBEAT_MS` 的心跳间隔。
- 入口完成 TLS 与统一鉴权；Server 的 Bearer 作为第二道，两处凭据独立轮换。
- 入口到副本走私网；健康检查用 `GET /healthz`（无鉴权）。

未开 `PERI_SWARM_BIND_ALLOW_NON_LOOPBACK` 时，入口只能与 Server 同机或共享网络命名空间；
打开后 Server 可监听任意非 loopback 地址（含 `0.0.0.0`），但 Bearer 仍是唯一鉴权，
TLS 必须由入口终止。
