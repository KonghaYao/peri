# P2：peri-sandbox 原生化（普通 TCP 服务先行）

**状态**：任务契约；S1 已实现（PR [#660](https://github.com/KonghaYao/peri/pull/660)，draft），S2–S6 未开始。
**创建日期**：2026-12-02。**优先级**：P2。**类型**：能力迁移（Bun 服务 → 同仓 Rust 二进制）。
**来源**：TiboDots 交接计划（`/tmp/peri-sandbox-plan.md`，基线 `b6e844f3`）与
Rust 设计 `.peri/plans/peri-sandbox-native-service.md`（工作笔记，不入库）。

## 目标

用独立 crate `peri-sandbox-service/`（package/bin `peri-sandbox`）接管
`npm-packages/peri-sandbox/src/swarm` 的普通 TCP 面：管理 API、MCP 转发、文件桥；
worker 由同一二进制的隐藏 `mcp-start` 子命令启动，SRT 隔离交给 provider。
控制面的 Swarm、Agents API 与 PostgreSQL 仍由 `peri-swarm` 提供。

## 范围

- 独立 Axum/Tokio 服务，沿用既有环境变量面（`PERI_SWARM_BUN_BIND`、
  `PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK`、`PERI_SWARM_BUN_TOKEN`、
  `PERI_SWARM_SANDBOXES_ROOT`、`PERI_SWARM_IDLE_MS`、`PERI_SANDBOX_SETTINGS`、
  `PERI_SANDBOX_PROVIDER`）；不新增环境变量名、不改 settings schema。
- 与 Bun 逐条对齐 §3 兼容契约：状态码、`{error:{code,message}}`、`content-type`、
  `Allow`、camelCase 投影、显式 `runId:null`、固定 `sandboxId`/`workspacePath`。
- 只复用 workspace 版本依赖；`cargo tree -p peri-sandbox -e normal` 不得出现
  `rivetkit`/`opentelemetry`。
- **依赖例外（2026-12-04 修订）**：worker 与 service 必须是同一二进制
  （`current_exe()` + 隐藏 `mcp-start`），而沙箱内的 Workspace MCP 只能复用唯一
  权威实现 `peri_middlewares::mcp::standalone::run`。该实现经
  `peri-middlewares → peri-agent → peri-resources` 传递引入 `sqlx`，因此
  `sqlx` **允许**出现在 `peri-sandbox` 的普通依赖树中，但必须满足：服务与
  worker 在运行时都不初始化 PostgreSQL/数据库连接（执行机不连 PG，`sqlx` 只是
  编译期带入）；PR 说明中列明这条传递链与镜像代价。验收命令相应改为：
  `cargo tree -p peri-sandbox -e normal | grep -E 'rivetkit|opentelemetry'` 为空，
  并单独记录 `sqlx` 的来源（`cargo tree -i sqlx`）。

## 非目标（不在本任务）

- Vault 私有桥（UDS、`PVF1`/`SRTS1`、握手、cgroup/停止证明）与裸机切换。
- `peri-swarm` 网关行为、Agents API 契约、e2e 仓库与 `spec/issues` 内 `p1` 文件。
- SRT 库入口（由其独立 PR 定稿）；本任务只按 CLI 形状调用。
- 运行期迁移工具：Bun→Rust 割接仍要求实际停掉旧进程并复用原 workspace 路径。

## 兼容面摘要（S1 落地部分）

| 情形 | 输出 |
| --- | --- |
| `GET /healthz` | 200 `{"status":"ok"}`；他法 405 `method_not_allowed` + `Allow: GET` |
| `POST /v1/sandboxes` `lazy:true` | 200 `{sandbox:…}`，`state:"reserved"`、`runId:null`、`providerVersion:null`；不建目录、不起进程 |
| body 非对象 / `logicalEnvId` 非串 / `lazy` 非 bool | 400 `invalid_request` + Bun 固定 message |
| id 不合 `^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$` | 400 `invalid_logical_env_id` |
| Vault 环境 id（`env_vlt_*`） | 403 `vault_route_unavailable` |
| `GET /v1/sandboxes/{id}` | 200 投影；未知 404 `sandbox_not_found`「sandbox is not running.」 |
| 其他路径 | 404 `not_found`「route not found.」 |
| 鉴权 | `/v1`、`/sandboxes` 前缀在配置 token 时 401 `unauthorized` |
| 身份 | `sbx_` + `sha256("peri-sandbox-session:"+id)[0..32]`；`<root>/<sandboxId>/workspace` |
| `state=stopped` | `mcpUrl:null`，`runId` 为上次运行 |

S1 明确未落地的契约（后续切片补齐，不得被当作已完成）：非 lazy `POST`（S2）、
`DELETE /v1/sandboxes/{id}`（S2）、`/v1/sandboxes/{id}/files`（S4/S5）、`/sandboxes/{id}/mcp`（S3）。

## 切片

| # | 内容 | 验收 |
| --- | --- | --- |
| S1 | crate 骨架 + 入口分派 + config/auth + `/healthz` + bindings v1 + reserve/describe + settings 只读 + doctor 骨架 | 见下 |
| S2 | 生命周期：reserve→ensure→ready→close→stopped、idle sweep、重启保持 stopped、`mcp-start` + `direct` launcher | 单次拉起、并发 ensure 只启一次、重启后 404、DELETE 语义 |
| S3 | MCP 外层转发：冷态快照、POST/GET/DELETE、`202`/`405`/`503`、Bearer 替换、占用释放 | 冷 `tools/list` 不启动；首 `tools/call` 启动；断连释放计数 |
| S4 | 文件桥读：锚定 list、UTF-16 游标、limit/order、5 万预算 | JS cursor 互相续页；符号链接/保留段 400；缺目录空页 |
| S5 | 文件桥写：12/8 MiB、准入、每目标串行、原子写、删除屏障 | 无 Content-Length 超限 413；写删两种顺序；超时不重建目录 |
| S6 | 平台 launcher + doctor 完整体检 + 镜像目标 + Bun/Rust 对照夹具 | macOS `sandbox-exec`/Linux `process-group` 起停；对照 diff 为空 |

每片统一验收：`./scripts/cargo-rmcp-patched.sh test -p peri-sandbox`、
`… clippy -p peri-sandbox --all-targets -- -D warnings`、`bash scripts/check-file-size.sh`；
S1/S6 另跑 `… build --locked -p peri-sandbox`。

### S1 验收

- `serve` 按 `PERI_SWARM_BUN_BIND` 起监听（默认 `127.0.0.1:8081`），`doctor` 打印
  bind/root/settings、实际 provider 与根目录权限；行不支持时退出码 1。
- 路由契约测试用 `tower::ServiceExt::oneshot`，逐条断言状态码、错误码、message、
  `Allow`、`Content-Type`；401/403/404/405 全覆盖。
- `POST lazy` 两次返回同一 `sandboxId`/`workspacePath`，且不创建 `<root>/<sandboxId>`；
  golden JSON 含 `runId:null`。
- `bindings.json` v1 原子替换、0600、普通文件校验；损坏/越权文件启动即失败。
- 测试不依赖网络或真实端口（临时目录 + `oneshot`）。

## 待确认项

1. `auto` 在 Linux 仍映射 `systemd`，而镜像默认 `process-group`；doctor 报错的判定标准待确认。
2. 内层 MCP 是否必须真监听（影响 S3 的 `mcpUrl` 与实例端口）；S1 只输出 Bun 形状的 URL。
3. 冷快照来源（运行期短命 `mcp-start` vs 构建期 JSON）待维护者选择（S3）。
4. worker 模式、SRT CLI 路径、inner-listener 等新变量命名无权威来源；登记后再改
   `docs/standards/environment-variables.md`，S1 不新增变量。
5. `mcp-start` 与 `--srt-apply-seccomp` 的 argv 契约随 SRT PR 定稿；S1 只保留分派位。

## 来源

- 交接计划：TiboDots《peri-sandbox 原生执行服务实施计划》（基线 `b6e844f3`）。
- Rust 设计与证据行号：`.peri/plans/peri-sandbox-native-service.md`。
- 现行实现：`npm-packages/peri-sandbox/src/swarm/{main,server,manager,bindings,errors}.ts`；消费方 `peri-swarm/src/sandbox/client.rs`。
