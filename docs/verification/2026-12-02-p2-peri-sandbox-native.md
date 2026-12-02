# P2：peri-sandbox 原生化（普通 TCP 服务先行）

**状态**：任务契约；S1–S6 已实现（PR [#660](https://github.com/KonghaYao/peri/pull/660)，draft）。S6 的真实 macOS/Linux SRT 隔离与镜像构建未在本机验收，见待确认项。2026-11-24 的独立复验 B-1/B-2/B-3 已修复（目录信任与 0700/清理、写入取消所有权、Bun 非规范根的迁移比较），详见“复验修复”一节与待确认项 17–19。
**创建日期**：2026-12-02。**优先级**：P2。**类型**：能力迁移（Bun 服务 → 同仓 Rust 二进制）。
**来源**：TiboDots 交接计划（`/tmp/peri-sandbox-plan.md`，基线 `b6e844f3`）与
Rust 设计 `.peri/plans/peri-sandbox-native-service.md`（工作笔记，不入库）。

> 历史说明：Bun 沙箱服务已移除（2026-12）；本文提到的
> `npm-packages/peri-sandbox/src/swarm` 与对应的 `bun` 门禁只作迁移基线，
> 现行实现是 `peri-sandbox-service/`（`peri-sandbox serve`）。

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

S1–S3 曾明确未落地、现已由 S4 补齐的契约：`GET /v1/sandboxes/{id}/files`
（锚定列表、UTF-16 游标、`limit`/`order`、5 万预算）。S5 补齐的写入面：
`POST /v1/sandboxes/{id}/files`（12/8 MiB 闸门、准入、每目标串行、锚定原子写、
删除屏障）；该路由的 `Allow` 为 `GET, POST`。

## 切片

| # | 内容 | 验收 |
| --- | --- | --- |
| S1 | crate 骨架 + 入口分派 + config/auth + `/healthz` + bindings v1 + reserve/describe + settings 只读 + doctor 骨架 | 见下 |
| S2 | 生命周期：reserve→ensure→ready→close→stopped、idle sweep、重启保持 stopped、`mcp-start` + `direct` launcher | 单次拉起、并发 ensure 只启一次、重启后 404、DELETE 语义 |
| S3 | MCP 外层转发：冷态快照、POST/GET/DELETE、`202`/`405`/`503`、Bearer 替换、占用释放 | 冷 `tools/list` 不启动；首 `tools/call` 启动；断连释放计数 |
| S4 | 文件桥读：锚定 list、UTF-16 游标、limit/order、5 万预算（已实现，`src/files/{mod,list,walk,path,cursor}.rs`） | 与 JS cursor 互相续页；符号链接/保留段 400；缺目录空页 |
| S5 | 文件桥写：12/8 MiB、准入、每目标串行、原子写、删除屏障（已实现，`src/files/{write,bridge,confined}.rs`） | 无 Content-Length 超限 413；写删两种顺序；超时不重建目录 |
| S6 | 平台 launcher + doctor 完整体检 + 镜像目标 + Bun/Rust 对照夹具（已实现，`src/lifecycle/{launch,worker,provider}.rs`、`src/doctor.rs`、`deploy/images/Dockerfile`、`tests/{provider_launcher,conformance}.rs`） | 选择→argv→停止一致；doctor 报实际 provider 与额度差异；Bun 录制夹具回放 diff 为空；真实平台/镜像构建验收在本机为 NOT_RUN |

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

### S2 验收

- 隐藏 `mcp-start` 在 Tokio 初始化前分派，argv 固定
  `peri --capability workspace --stdio --confine-to-workspace --workspace <path>`，
  复用 `peri_middlewares::mcp::standalone::run`；`--srt-apply-seccomp` 仍是明确
  未实现。
- 生命周期：`reserved|starting|failed` 预留、`ready` 运行、有 runId 的 `stopped`；
  `stopping` 不对外；并发 `ensure` 只启动一次；启动失败清理实例后 502
  `start_failed`/`backend_exited`。
- idle：默认 30 分钟、`0` 关闭；周期 `clamp(idle/4,250ms,30s)`；只回收 `ready`、
  无在途请求、无 provider 任务的环境；回收后数据/绑定保留、`describe` 为
  `stopped`，重新 `POST lazy` 变 `reserved/lastRunId=null` 后才可唤醒。
- 重启后 stopped 绑定 `canStart=false`；无预留的 stopped 在 MCP 路由返回 404
  （`ensure_for_request` 返回 `None`，S3 接线）。
- `DELETE /v1/sandboxes/{id}?deleteData` 按 Bun 语义返回
  `{logicalEnvId,closed,deletedData}`；未知 404；取值非 `true`/`false` 400；
  `Allow` 为 `GET, DELETE`；非 lazy `POST` 走 `ensure`。
- 停止 SIGTERM→超时→`ProcessTree` 整组终止；无法证实退出返回 `stop_incomplete`
  并阻止自动重启，直到重新预留。
- close 在停实例、删目录/绑定前等待 `writesSettled`/workspace write lease 结算。
- 日志事件 `swarm_server_listening`/`swarm_idle_sweep`/`swarm_sandbox_reclaimed`/
  `swarm_server_stopping`；idle 与生命周期测试全部使用临时目录，不依赖网络端口、
  DB 或 SRT。
- 依赖边界：`cargo tree -p peri-sandbox -e normal | grep -E 'rivetkit|opentelemetry'`
  为空；`sqlx` 允许且来源固定为 `peri-middlewares → peri-agent → peri-resources`。

### S3 验收

- 路由：`/sandboxes/{id}/mcp` 注册 POST/GET/DELETE；其他方法 405
  `method_not_allowed` + `Allow: POST, GET, DELETE`；未知 id 404 `sandbox_not_found`；
  冷态（有预留、实例未启动）非 POST 405 `sandbox_cold` + `Allow: POST`；
  `ensure` 后仍未 ready 503 `sandbox_not_ready`；转发入口缺失 502
  `mcp_unavailable`；错误体仍为 `{error:{code,message}}`。
- 冷态 discovery（`initialize`/`server/discover`/`tools/list`/`ping` 与通知）由启动时
  同一二进制短命 `mcp-start` 取得的快照回答，不启动实例；首个 `tools/call` 才走
  `ensure_for_request`。
- 外层剥离 hop-by-hop/外层凭据（含 `proxy-*`、`x-peri-*-token`、`x-rivet-token`），
  GET/HEAD 无 body，插入内层 `Authorization: Bearer <token>`；`mcp-*` 头原样透传，
  不缓存/改写 session id。内层协议固定 `2026-07-28`，外层 202 通知应答带
  `mcp-protocol-version`。
- 转发不监听 loopback：每沙箱的 `StreamableHttpService` 在服务进程内运行，上游是
  worker 的 stdio rmcp client（`UpstreamProxy`）；请求体 8 MiB、响应流 33 MiB、
  请求体读取 15s；socket 无空闲超时。
- `subscriptions/listen` 直接接 worker peer：ACK 携带 honoredFilter 与
  `io.modelcontextprotocol/subscriptionId`；ACK 前缓冲容量 64，溢出 200 +
  JSON-RPC `-32603`；每 10s `: keepalive`；正常结束 `{resultType:"complete"}`；
  单条通知 > 1 MiB 关闭订阅。
- 占用：代理先 `beginRequest` 再等 close 结算；响应体读完/断开/取消后才
  `endRequest`；流式 listen 期间 idle 不回收。
- 任务记账：只观察 `tools/call`、`notifications/cancelled`、转发结果中的
  `resultType:"task"`/`tasks/get` 与 `notifications/tasks`，不注入
  `peri/taskOwner`/`peri/threadOwner`；Bash 取消后保持 busy，直到
  `shell_task_list` 对账为 `unknown:false` 且任务表为空。
- 测试：`tests/mcp_proxy.rs` 用临时 root + `CARGO_BIN_EXE_peri-sandbox` 的真实 worker
  覆盖冷态不启动、`tools/call` 启动与工具调用、`mcp-*` 头、405/404/502、订阅 ACK
  与断连释放；订阅溢出/complete/1 MiB 与凭据剥离由 `src/mcp/*_test.rs` 覆盖。

### S4 验收

- 路由：`GET /v1/sandboxes/{id}/files` 注册在 `/v1` Bearer 门禁下；未知 sandbox 404
  `sandbox_not_found`；其他方法 405 `method_not_allowed` + `Allow: GET, POST`；
  非法百分号编码 400 `invalid_request`；非法 id/vault id 400/403 与 S1 一致。
- 锚定：只服务 `<root>/<sandboxId>/workspace`，`sandboxId` 必须匹配
  `sbx_[a-f0-9]{32}`；`bindings.workspacePath` 只用于比对，被编辑成其他绝对路径时
  409 `file_conflict`（不按绑定路径读取）。`reserved`/`stopped` 也能列，缺目录空页，
  不 `ensure`、不起 worker；close 删除目录期间读不重建、不返回半成品。
- 路径：`/workspace` 起、禁止 `\`/NUL/空段/`.`/`..`、首段保留
  `.codex`/`.managed-agents*`（ASCII 折叠）、禁止 `/workspace/outputs`、UTF-16
  长度 4096 与 128 段；过滤路径是符号链接/非目录 400 `invalid_file_path`，布局是
  符号链接/非目录 409 `file_conflict`。
- 列表：只返回普通文件、不跟随符号链接；临时名 `.peri-<24 hex>.tmp` 计数不返回；
  按逻辑路径组件做 UTF-16 code unit 排序；`order` 默认 `desc`、`limit` 1..=100
  默认 20，非法值 400 且 message 固定；5 万条目录项预算 → 413 `file_too_large`。
- 游标：base64url(`{v:1,o,a}`) 与 Bun `files.ts` 逐字节互认；跨实现夹具
  `tests/fixtures/files-list-cursor.json` 覆盖「Bun 生成 cursor → Rust 续页」与
  「Rust 生成 cursor → Bun 续页」，含补充平面字符与 `E000-FFFF` 混排。
- 测试：`src/files/mod_test.rs`（路由/Allow/401/404/409/413、close 行为、5 万预算）、
  `src/files/list_test.rs`（顺序、游标、符号链接、深度、预算边界）、
  `src/files/{path,cursor}_test.rs`、`src/files/fixture_test.rs`（夹具回放）。
  验证：`./scripts/cargo-rmcp-patched.sh test -p peri-sandbox`、
  `… clippy -p peri-sandbox --all-targets -- -D warnings`、
  `… build --locked -p peri-sandbox`、`bash scripts/check-file-size.sh`。

### S5 验收

- 路由：`POST /v1/sandboxes/{id}/files` 注册在 `/v1` Bearer 门禁下，请求
  `{path,data}`（data 标准 base64）、响应 `{file:{path,sizeBytes}}`、`Allow:
  GET, POST`；未知 sandbox 404；非法路径/base64/body 400 `invalid_request`（或
  `invalid_file_path`）；Vault id 403；非 unix 500 `unsupported_environment`。
- 闸门顺序：声明 `content-length` >12 MiB → 413 `file_too_large` 且不读 body；
  无/非法声明按 12 MiB 计费；读取前取全局准入（64 请求 / 64 MiB，满 503
  `write_queue_full`）；流式 body 超 12 MiB → 413；解码 >8 MiB → 413。lease 覆盖
  body 读取到提交完成。
- 每目标串行：key=`sandboxId\0<logical path>`，同一目标最多 8 个写（持有 + 等待），
  超出 503 `write_queue_full`（message 固定）；不同目标互不等待。
- 写入：路径锚定与 S4 同源（`<root>/<sandboxId>/workspace`，不信任
  `bindings.workspacePath`）；同目录 `.peri-<24 hex>.tmp` 独占创建 → 写入 →
  fsync → rename；提交前后逐级 `openat(O_NOFOLLOW|O_DIRECTORY)` 复核 `(dev,ino)`；
  回滚只删自己写入的 inode；符号链接/保留段/`outputs` 本身/`..`/NUL/`\` 拒绝。
- 删除屏障：写持有环境 lease；`close` 先 `writes_settled` 再删目录/绑定；写先赢 →
  删除等待；删除先赢 → 写复检 404；超时后目录不被重建。
- 超时：15s 进程内 deadline → 503 `write_outcome_unknown`；阻塞写真正返回后才释放
  slot 与屏障（响应可能晚于 15s 一个在途系统调用）。
- 测试：`src/files/write_test.rs`（路由/Allow/401/403/404/400/413、声明超限不读
  body、未声明计费、64/64 MiB、同目标串行、写先/删先、超时与不重建）、
  `src/files/bridge_test.rs`（计费、请求槽、每目标 8 个等待者）、
  `src/files/confined_test.rs`（目录创建/覆盖、符号链接、提交前替换目录回滚、
  deadline 清临时文件）。验证：`test -p peri-sandbox`、
  `clippy -p peri-sandbox --all-targets -- -D warnings`、
  `build --locked -p peri-sandbox`、`bash scripts/check-file-size.sh`。

### S6 验收

- 四类 provider 的 program/argv/env/cwd 全部由 `lifecycle::launch::plan_for` 产出：
  `direct` 本 bin；`macos`/`process-group` 为
  `srt.cli --settings <policy> -- <worker> mcp-start peri --capability workspace
  --stdio --confine-to-workspace --workspace <path>`；`systemd` 为
  `systemd-run --user --pipe --wait --quiet --unit=peri-sbx-<sandbox>-<run>.service
  --working-directory=<root> [-p …] -- /usr/bin/env -i … <srt> --settings <policy>
  -- /usr/bin/setsid --fork --wait <worker> mcp-start …`。`auto` 与显式选择必须产出
  同一 plan；`src/lifecycle/launch_test.rs` 覆盖选择→argv，`tests/provider_launcher.rs`
  用假 SRT CLI 覆盖选择→argv→真实起停（`ProcessTree`）。
- 停止仍走 `ProcessTree`（SIGTERM 整组 → 超时 SIGKILL → 退出确认）；不按单 pid 杀。
  缺 SRT CLI 或 `policy.json` 时 `ensure` 返回 `start_failed`，**不回落到 direct**。
- doctor 结构化报告：`supported/platform/bind/auth/sandboxesRoot/rootMode/executable/
  srtCli/settings/provider/providerWarning/checks`；检查 `platform`、`executable`、
  `srt`、`provider`（平台/非特权/`sandbox-exec` 或 `bwrap`+`socat`+`bash` 或
  `systemd-run`+cgroup v2）、`root`、`bind`、`token`、`settings`；未知 provider 值
  报 `invalid_options` 原文，非 unix/Windows 报 `unsupported_environment`。缺失根目录
  沿用既有语义算失败（doctor 不创建）。`providerWarning` 明确“额度仅在等效
  systemd provider 可用”。
- 镜像新增 target `peri-sandbox-native`（独立 `rust-build-peri-sandbox-native`
  stage；运行阶段 `ENTRYPOINT … peri-sandbox serve`，保留
  `PERI_SANDBOX_PROVIDER=process-group`、`/var/lib/peri-sandbox/s` 与
  `PERI_SANDBOX_SRT_CLI=/usr/local/bin/peri-sandbox-srt`）。现有 Bun `peri-sandbox`
  stage、`peri-sandbox-vaults` 与默认 target `default` 未改动。
- 对照夹具：`tests/fixtures/http-conformance.json` 由 Bun 基线录制（18 例：
  reserve/describe 含 `runId:null`、`mcpUrl:null`，400/401/403/404/405/413 映射，
  写入信封，列表分页与游标续页），`tests/conformance.rs` 回放并做归一化 diff
  （`<root>`、`<origin>`、`<timestamp>`、`<runId>`；错误码/message/游标不归一化）。
  录制脚本 `generate-http-conformance.ts` 受 `PERI_SANDBOX_BUN_RECORD=1` 门控。
- 验证：`test -p peri-sandbox`（lib + 集成 + doc）、`build --locked -p peri-sandbox`、
  `clippy -p peri-sandbox --all-targets -- -D warnings`、`bash scripts/check-file-size.sh`。
  真实 macOS `sandbox-exec`、Linux `process-group`/systemd、SRT 隔离与 `docker build`
  若缺少前置条件记为 NOT_RUN，不伪造。

## 复验修复（2026-11-24，第 1 轮）

- **B-1 macOS provider tmp 安全**：移植 Bun `makeDirectories`/`checkDirectory`/
  `removeMacTmp`。已存在的 macOS tmp 必须是真实目录、属主当前 uid、
  `mode & 0o077 == 0`，否则 409 `conflict`「untrusted sandbox tmp」；新
  tmp/home/workspace 一律 0700；非 macOS provider 的 `home/tmp` 与
  `home/tmp/claude`（`TMPDIR` / `CLAUDE_CODE_TMPDIR`）同样按 0700 创建；
  管理路径逐级拒绝符号链接；停止确认后删除 tmp，不可信目录拒绝删除并报
  `stop_incomplete`。实现：`src/lifecycle/fs_guard.rs`，接入 `worker.rs` /
  `lifecycle/mod.rs`。
- **B-2 写入取消竞态**：`WorkspaceLease`/`TargetGuard`/`WriteAdmission` 移入
  owned 写任务并随阻塞 I/O 存活；HTTP future 被 abort 时 `writes_settled` 继续
  等待、准入槽不提前释放、close(delete) 后目录不被重建。实现：
  `src/files/write.rs::write_workspace_file_admitted`。
- **B-3 迁移路径比较**：binding 路径与期望路径都做“存在前缀 canonicalize”后再
  比较（`src/paths.rs`），`/tmp`→`/private/tmp` 的 Bun 绑定 list/write 返回 200；
  读路径不改写 `bindings.json`，`describe` 在 reserve/start 前返回 Bun 存储的
  原字符串。lazy reserve 与 start 会把 binding 的 `workspacePath` 规范化为
  `<root>/<sandboxId>/workspace`，之后 `describe` 返回规范路径。
  `Reservation::new` 不再信任 binding `workspacePath`，启动始终用
  `<root>/<sandboxId>/workspace`，不一致按 `bindings_invalid` 拒绝。
- 非阻断：`direct` 不读取 `PERI_SANDBOX_SRT_CLI`（`serve`/doctor 同义）；SRT CLI
  增加可执行位检查；`direct` 子进程环境剔除 `PERI_SWARM_BUN_TOKEN`（黑名单见
  `lifecycle::launch::WORKER_ENV_SCRUB`）；代理 413/408 的 `read_body` 分支有单测。
- 计数事实：本 PR 触碰的源文件最大是 `src/lifecycle/mod.rs`（967 行），
  `src/lifecycle/worker.rs` 737 行，均 <1000；实现并非“全部在独立 crate”：
  `peri-middlewares/src/mcp/upstream_proxy{,/state}.rs` 有 34 行改动，另含根
  Cargo/Cargo.lock、Dockerfile 与 docs。

## 待确认项

1. `auto` 在 Linux 仍映射 `systemd`，而镜像默认 `process-group`；doctor 报错的判定标准待确认。
2. 内层 MCP 不真监听：S3 用进程内 `StreamableHttpService` + worker stdio 上游，
   `mcpUrl` 仍是外层派生 URL。若后续 `run` CLI/验收脚本要求拨号内层端口，再增加
   `--inner-listener`（会引入 loopback 端口与二次 token/Host 校验）。
3. 冷快照来源已定为“服务启动时短命 `mcp-start` 取一次”；若维护者改回构建期 JSON，
   需补摘要校验与漂移检测。
4. worker 模式、SRT CLI 路径、inner-listener 等新变量命名无权威来源；登记后再改
   `docs/standards/environment-variables.md`，S1/S2 不新增变量。
   **（S6 更新：SRT CLI 路径已按 `PERI_SANDBOX_SRT_CLI` 暂定并登记，见第 11 项；
   worker 模式与 inner-listener 仍未引入。）**
5. `mcp-start` 的 argv 形状已按现网 provider 落地；`--srt-apply-seccomp` 仍随 SRT
   PR 定稿（当前是明确未实现）。
6. S2 只有 `direct` launcher 真正拉起 worker；`auto/systemd/process-group/macos`
   仍按 Bun 规则选择并由 `doctor` 打印，但真实隔离在 S6 接入前 worker 以 direct
   启动（启动日志 `swarm_provider_unavailable`）。这是切片内的临时状态。
   **（S6 已取代：四类 provider 均按选择产出真实 argv；缺 SRT CLI/policy 时
   `start_failed`，不再回落 direct。）**
7. idle 回收后本实现投影 `stopped`（Bun 在内存里保留 `reserved` 预留）；必须重新
   `POST lazy` 才能唤醒，与 S2 验收一致，但与 Bun 的 canStart 行为不同。
8. 非 unix 构建没有 `openat` 锚定，文件桥读与写都返回 500
   `unsupported_environment`；Windows 原生路径留到 S6 评估。
9. S5 的超时是进程内 deadline，不杀进程：超过 15s 时仍在途的系统调用（如 fsync）
   必须返回后才报 503 `write_outcome_unknown`，因此响应可能晚于 15s；这也是
   lease/屏障/准入槽不被提前释放的前提（Bun 用 SIGKILL 子进程达到同一效果）。
10. S5 未移植 Bun 的 4 个 confined-write 子进程槽：Rust 在阻塞线程池内写，资源
   上界由 64 请求准入约束；该差异不影响线协议。
11. **新环境变量 `PERI_SANDBOX_SRT_CLI`（S6 引入，已登记）**：SRT CLI 可执行入口
   的绝对路径，命名按既有 `PERI_SANDBOX_*` 规则暂定，仍**待维护者与 SRT 库 PR
   定稿**；未设置时 SRT 类 provider 不可用（doctor `srt` 检查失败、`ensure`
   `start_failed`），不回落 direct。`--srt-apply-seccomp` 的拼写集中在
   `lifecycle::launch::SRT_SECCOMP_FLAG`，入口仍明确未实现。
12. **SRT policy 生成未实现**：隔离 provider 启动前要求部署方提供
   `<root>/<sandboxId>/policy.json`（home/tmp 布局由 launcher 创建），缺失即
   `start_failed`。因此 `peri-sandbox-native` 镜像目前只保证服务启动与 `/healthz`，
   沙箱启动需等 policy 生成补片；镜像 target 名、默认 target 未改。
13. **systemd 资源额度仍用 Bun 内存默认值**（`MemoryMax=1G`/`TasksMax=128`/
   `CPUQuota=100%`）；settings 的 profile 还没接进 launcher。真实 systemd 验收需在
   Linux 上补齐。
14. **doctor 缺失根目录算失败**：沿用既有 doctor 语义（serve 会创建、doctor 只
   报告）；如果部署希望在首次启动前跑 doctor，需要显式接受这一失败。
15. **真实平台验收状态**：macOS `sandbox-exec`、Linux `process-group`/systemd、
   真实 SRT 隔离、`docker build` 在本次执行机上为 NOT_RUN（无 SRT 依赖、无运行中的
   Docker daemon）；测试用假 SRT CLI 覆盖 argv 与起停路径，不覆盖隔离语义。
16. **macOS `DEVELOPER_DIR`**：launcher 按 Bun 的 `developerDir` 读取
   `/var/select/developer_dir`，缺失时回落 `/Library/Developer/CommandLineTools`；
   与 Bun 的差异只在于未把 SRT 运行时目录以外的主机 PATH 传进沙箱（固定 PATH 已
   按 Bun 列表）。
17. **运行中 MCP GET/DELETE 未做端到端用例**：现有 `tests/mcp_proxy.rs` 覆盖冷态
   405 `sandbox_cold`、未知 404、POST 转发与订阅；运行中的 GET/DELETE 仍由 rmcp
   进程内服务自行应答，没有从外层路由断言其状态码。代理请求体的 413/408 已有
   `read_body` 单测（8 MiB + 虚拟时钟 15s），但没有“慢客户端经真实 socket”的
   集成用例。两者按已知缺口记录，未声称覆盖。
18. **不可信 macOS tmp 的停止**：停止前若 tmp 被替换为符号链接或改成宽权限，
   按 Bun 语义拒绝删除并返回 `stop_incomplete`，manager 阻止自动重启；tmp 留给
   运维人工检查，服务不自动“修复”该目录。
19. **迁移比较只做前缀 canonicalize**：binding 路径与派生路径在“存在的最长前缀”
   上规范后比较；若根目录本身被移动/删除，比较失败按 `file_conflict` 拒绝，不做
   自动迁移。读路径（`describe`/list/write）不改写 `bindings.json`；lazy reserve
   与 start 会把 `workspacePath` 写回为 `<root>/<sandboxId>/workspace` 的 canonical
   形式。

## 来源

- 交接计划：TiboDots《peri-sandbox 原生执行服务实施计划》（基线 `b6e844f3`）。
- Rust 设计与证据行号：`.peri/plans/peri-sandbox-native-service.md`。
- 现行实现：`peri-sandbox-service/`（`peri-sandbox serve`）；消费方
  `peri-swarm/src/sandbox/client.rs`。Bun 服务
  `npm-packages/peri-sandbox/src/swarm/{main,server,manager,bindings,errors}.ts`
  已移除，本文件只作为迁移任务契约与历史证据。
