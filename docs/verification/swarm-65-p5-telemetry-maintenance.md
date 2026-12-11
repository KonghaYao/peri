# Swarm 65 P5：遥测、资源维护与配置预检验收

- 基线：`feat/swarm-65-p5` @ `33de42296`（P5 S1–S3 已落地；本片完成 S4）。
- 计划：`.peri/plans/swarm-65-p5-telemetry-resources.md` §2.6、§3 S4、§4.2–4.4、§5。
- 环境：macOS；真实 PostgreSQL、真实 OTLP 采集端与 Cluster engine 未接入本片；所有自动化
  证据来自 `cargo` 单测/集成测试与本地 axum stub。未运行项见 §7。
- 边界：S4 不改 HTTP/ACP/SSE 持久格式、不新增服务、不改 schema、不新增环境变量。

## 1. 切片状态

| 切片 | 内容 | 状态 | 证据 |
| --- | --- | --- | --- |
| S1 | `rivet`/`telemetry` feature 拆分，Mini/Cluster 统一 OTLP 初始化 | 已落地（head） | `scripts/check-swarm-features.sh` 四组合；全量 lib/it |
| S2 | OTLP 配置校验与导出健康计数 | 已落地（head） | `telemetry_test` 单测/集成用例；全量 lib/it |
| S3 | 生命周期计数、维护快照、RSS/FD/池报告 | 已落地（head） | `observability_test`、`bootstrap::maintenance`、`swarm_p5_stats_test` |
| S4 | 只读配置预检 CLI 与报告 | 本片完成 | 本文 §5；`config_check` 18 单测 + `swarm_p5_config_check` 4 通过/1 ignored |

## 2. S1：feature 组合

1. `full = ["rivet", "telemetry"]` 仍是默认；`rivet` 只编入 Cluster actor/gateway，
   `telemetry` 只编入 OTLP。
2. `main` 在两种模式下使用同一个 `telemetry::init`；无 `telemetry` 构建显式请求导出时
   fail fast，错误只列变量名。
3. 本片通过 `bash scripts/check-swarm-features.sh` 重新验证四组合（结果见 §6）。

## 3. S2：OTLP 校验与导出健康

1. `TelemetryConfig::validate()` 对 endpoint/header/sampler/批处理上限给出
   `{variable, reason}`，不渲染 URL 或 header 值；`main` 在构建 provider 前调用。
2. `CountingExporter` 只观察 attempts/success/partial/failure，不修改 SDK 结果，不重试，
   不阻塞请求路径；标签只含 `signal`。
3. 本片全量 lib/it 覆盖 `telemetry` 单测与 4 条 OTLP 集成用例（死接收端、503、微小队列、
   三信号且不泄露请求内容）。真实采集端未运行。

## 4. S3：计数与维护快照

1. `observability` 只做进程内观测，不参与准入、退役或 turn 结果；计数器饱和减。
2. `RuntimeSnapshot` 固定 `report_version: 1`；Mini 目录 gauge 有值，Cluster 为 `null`；
   会话库池固定 `null`；每 60s 一行 JSON，关闭时 `host_stop` 后补一次。
3. 本片全量 lib/it 覆盖计数器、维护任务与 Mini 目录统计；真实 300 秒空闲与多副本未运行。

## 5. S4：配置预检

### 5.1 设计

1. `bootstrap/cli.rs` 纯解析：`Serve{mode}`、`CheckConfig{mini, probe, json, compare}`、
   `VaultRekey`、`VaultDrain(id)`；保留 `usage: peri-swarm [--mini]`、`vault-*` 文案与行为。
2. `config_check/report.rs`：`report_version=1`、`contract`、`build.features`、
   `capabilities`、`checks[{id,status,required,source,detail}]`、`unverified[]`；文本一行一项，
   JSON 固定字段顺序。
3. 状态与退出码按 §2.6：`ok/skipped/unverified` 为 0；`missing/invalid/failed` 为 1；
   `--compare` regression 为 1。
4. 解析失败仍输出最小报告：`checks=[{id:"config.parse", status:"invalid", source:<变量名>,
   detail:<固定原因>}]`，exit 1；不为了多错误收集重写 fail-fast 配置解析。
5. `--json` 报告写 stdout；对比诊断与基线错误写 stderr，避免破坏 JSON 流。
6. 默认报告不触库：DSN 不可达仍返回结构报告且 exit 0；`--probe` 才连接依赖。

### 5.2 只读探测

| 探测项 | 动作 | 超时 | 不做什么 |
| --- | --- | --- | --- |
| `probe.state_store` | `SwarmStateStore::open_existing_current`（校验当前 schema） | 5s | 不迁移、不建表、不写 |
| `probe.session_store` | 单连接池 + `SELECT 1` | 4s | 不调用 `Resources::open*`，不升级 schema |
| `probe.sandbox` | `SandboxClient::health()` → `GET {base}/healthz` | 3s | 不 reserve/start、不发 Bearer |
| `probe.rivet` | TCP connect；Mini 或本地 spawn 时 `skipped` | 3s | 不握手、不启动 engine |
| `probe.telemetry` | 首个已配置 OTLP endpoint 的 TCP connect | 3s | 不发送合成信号 |
| `probe.vault` | `NativeVaultClient::probe()` 既有握手；非 Unix `failed` | 5s | 不写、不建挂载 |

错误只含变量名、固定原因与状态库/会话库 `target()`；driver/HTTP 错误文本不进入报告。

### 5.3 失败矩阵

| 场景 | 断言 | 用例 |
| --- | --- | --- |
| 缺 `PERI_SWARM_API_KEY` | `config.parse` / source=`PERI_SWARM_API_KEY`，exit 1，无 key 值 | `a_missing_api_key_is_located_without_echoing_any_value` |
| 两库同库 | source=`PERI_SWARM_STATE_STORE`，detail 指明 same database，无 DSN 密码 | `two_databases_that_are_the_same_are_invalid` |
| DSN 非法 | 固定 reason，不含输入串 | `an_invalid_dsn_reports_a_fixed_reason_without_the_input` |
| sandbox URL 无 token | source=`PERI_SWARM_BUN_TOKEN`，detail 指向 URL 变量 | `sandbox_url_and_token_are_checked_as_a_pair` |
| sandbox token 无 URL | source=`PERI_SWARM_BUN_TOKEN`，detail 指向 URL 变量 | 同上 |
| Vault 缺 key / 非法 key | source=`PERI_SWARM_VAULT_KEY_ENV`，无 key 值 | `vault_key_errors_name_the_selector_and_never_the_value` |
| Vault TLS 缺失/不可读 | `config.vault_tls` invalid，source=`PERI_SWARM_VAULT_TLS_CERT_FILE` | `vault_tls_is_checked_from_the_same_pem_rules_as_serve` |
| Rivet 非 loopback + `always` | source=`PERI_SWARM_RIVET_ENGINE_SPAWN` | `cluster_engine_contracts_point_at_the_offending_variable` |
| Rivet 非 loopback 缺 token | source=`PERI_SWARM_RIVET_TOKEN_ENV` | 同上 |
| Rivet endpoint 带 userinfo | source=`PERI_SWARM_RIVET_ENDPOINT`，密码 canary 不出现 | 同上 |
| OTLP 非法 endpoint | `config.telemetry_endpoint` invalid，完整 URL 不出现 | `an_invalid_otlp_endpoint_is_invalid_without_rendering_it` |
| 请求 OTLP 但无 feature | `build.telemetry_feature` invalid，说明需要 `telemetry` | `requesting_otlp_without_the_feature_names_the_build_check` |
| Cluster 但无 `rivet` | `build.rivet_feature` invalid，exit 1 | `cluster_without_the_rivet_feature_is_a_build_error` |
| settings 文档类型错误 | `config.model_settings` invalid，固定 reason，不回显文档值 | `an_invalid_settings_document_is_reported_without_its_values` |
| Mini 带 engine 变量 | 不解析/不探测，`config.rivet_*`=`skipped`，exit 0 | `mini_never_parses_or_probes_the_engine` |

Canary 扫描覆盖 API key、DSN 密码、sandbox token、Vault key、machine id 与会话 ID；报告、
JSON 与对比文本均扫描。`MACHINE_ID` 与会话 ID 不属于报告字段，扫描用于防回归。

### 5.4 baseline 对比

1. 只比较 `checks[].id/status` 与 `capabilities.*`（另含 mode/features，避免跨模式误读）。
2. `baseline=ok` → 当前 `missing/invalid/failed` 为 regression；capability `true` → `false`
   为 regression。
3. mode/feature 变化、检查新增/移除、状态变为 `skipped/unverified` 记为 changed，不改变
   退出码；mode 或 feature 不同时，capability 差异也记 changed，避免 Mini/Cluster 对比把
   预期差异误报为 regression。
4. `report_version` 不一致输出明确错误并 exit 1；基线错误不隐藏当前报告。
5. 地址与凭据差异不进入报告，因此不参与比较。

### 5.5 安全边界

1. 报告只选择非 secret 字段：变量名、布尔、枚举、`PostgresLocator::target()`、profile 槽
   数量与固定原因。
2. 解析失败原因来自既有 `ConfigError`；settings/passthrough 变量统一折叠为固定 reason，
   避免 serde 错误回显文档内容。
3. 不引入运行时脱敏层；secret 通过“不选择该字段”避免进入报告（`ARC-SECRET-001`）。
4. `probe.sandbox` 不发送 Bearer；stub 断言只收到 `/healthz` 且无 `Authorization`。

## 6. 验收命令与结果

命令均在 `/Users/konghayao/code/ai/peri/.worktrees/swarm-65-p5` 运行，统一
`ulimit -n 4096`。

| 命令 | 结果 |
| --- | --- |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib -- config_check` | 18 passed；0 failed |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- swarm_p5_config_check` | 4 passed；1 ignored |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib` | 958 passed；0 failed；51 ignored（head 935/51，新增 23 单测） |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it` | 346 passed；0 failed；18 ignored（head 342/17，新增 4 通过/1 ignored） |
| `./scripts/cargo-rmcp-patched.sh check --locked -p peri-swarm --no-default-features --lib` | 通过 |
| `./scripts/cargo-rmcp-patched.sh clippy --locked -p peri-swarm --all-targets -- -D warnings` | 通过 |
| `./scripts/cargo-rmcp-patched.sh fmt -p peri-swarm -- --check` | 通过 |
| `bash scripts/check-swarm-features.sh` | 见 §6.1 |

### 6.1 四组合（S1/S4 回归）

`bash scripts/check-swarm-features.sh`：4/4 编译通过，依赖图断言全部符合预期。

| 组合 | `cargo check --all-targets` | direct rivetkit / opentelemetry | any rivetkit / opentelemetry |
| --- | --- | --- | --- |
| `none` | OK | no / no | no / no |
| `telemetry` | OK | no / yes | no / yes |
| `rivet` | OK | yes / no | yes / yes |
| `full` | OK | yes / yes | yes / yes |

`--all-targets` 同时编译 `tests/it`，因此 S4 的 CLI 用例在四种组合下都可编译。

## 7. 未运行项与偏差

### 7.1 未运行

1. 真实状态库/会话库 `--probe`：`cli_check_config_probe_accepts_real_databases` 为 `#[ignore]`，
   需要两个 PostgreSQL 库且状态库已有当前 `swarm_meta` schema；本机未导出
   `PERI_SWARM_SESSION_STORE`/`PERI_SWARM_STATE_STORE`。
2. 真实 OTLP 采集端、真实 Vault Unix socket 握手与真实 Rivet engine TCP 探活。
3. 手工 Mini/Cluster 两份报告与 `--compare` 跨模式实跑。
4. 全量 e2e、真实 300 秒空闲、多副本/跨实例接管。

### 7.2 与计划的偏差

1. **失败矩阵的 check id**：按要求，解析失败只输出一个 `config.parse` 检查，字段定位靠
   `source`（变量名）。因此 §4.2 表中的 `config.api_key`、`config.store_separation` 等 id
   只出现在解析成功后的结构检查中，失败路径不逐项收集。
2. **Vault key 变量**：代码在缺 key/非法 key 时报告选择器 `PERI_SWARM_VAULT_KEY_ENV`
   （`config_vaults.rs::read_key` 的既有事实），不是计划表中的 `PERI_SWARM_VAULT_KEY`。
3. **sandbox token 无 URL**：既有解析错误指向 `PERI_SWARM_BUN_TOKEN` 并在 detail 中提到
   `PERI_SWARM_SANDBOX_BASE_URL`，未改写成 `config.sandbox_url` id。
4. **check 缺失不判 regression**：基线有、当前报告完全缺少该 check 时记为 changed，避免
   Mini/Cluster 对比把模式差异误报为 regression；当前 check 状态为
   `missing/invalid/failed` 仍判 regression。
5. **`--json --compare`**：stdout 只保留稳定报告 JSON；对比行写 stderr。文本模式两者都写
   stdout。
6. **`capabilities` 口径**：`engine` 要求 Cluster 且编入 `rivet`；`scheduler` 与
   `automations` 都来自 `PERI_SWARM_AUTOMATIONS_ENABLED`；`approvals` 为网关内置能力，恒
   `true`；`telemetry` 要求 feature、显式 endpoint 且配置有效。
7. **状态库探测要求当前 schema**：空库或旧版本报 `failed`，不自动初始化；这是
   `open_existing_current` 的既定语义。
8. **settings 错误折叠**：`parse_settings_profiles` 与 passthrough 的 serde 细节可能包含文档
   内容，报告统一输出固定 reason。
9. **`probe.vault` 非 Unix**：报 `failed`（计划原意），不报 `unavailable`。
10. **profile 明细未展开**：S4 接受报告字段不含 `model` 段，因此
    `context_window`/`max_tokens`/`effort`/`context_1m` 只参与 `parse_settings_profiles`
    的合法性判断与 `capabilities.model`，未逐槽输出；新增 `model` 段属于报告 schema 变更。
