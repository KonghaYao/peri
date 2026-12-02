# peri-sandbox 代码索引

Bun 服务的行为基线见 `npm-packages/peri-sandbox/src/swarm/*.ts`；本 crate 是它的
原生替代。任务范围、切片验收与未落地契约以
[P2 任务契约](../../spec/issues/2026-12-02-p2-peri-sandbox-native.md) 为准。

> 执行机上的普通 TCP 服务：管理 API、MCP 转发与文件桥；worker 与 service 是同一
> 二进制，由隐藏 `mcp-start` 启动。S1 分配身份；S2 已接入 reserve→ensure→ready→
> close→stopped 的完整生命周期与 idle 回收；S3 已接入 `/sandboxes/{id}/mcp`
> 转发、冷态工具面与订阅；S4 已接入 `GET /v1/sandboxes/{id}/files` 只读列表
> （锚定遍历、UTF-16 游标、5 万条扫描预算）；S5 已接入同一路由的 `POST` 写入
> （12/8 MiB 闸门、全局准入、每目标串行、锚定原子写、删除屏障）；S6 接入四类
> provider 的启动 argv（`direct` 与 SRT 三态）、结构化 doctor、`peri-sandbox-native`
> 镜像 target 与 Bun 录制的 HTTP 对照夹具。

| 我想做什么 | 主文件 | 稳定入口与契约 |
| --- | --- | --- |
| 改管理面路由、`Allow` 与错误体 | `peri-sandbox-service/src/admin.rs`、`src/errors.rs` | `router`、`AdminState`、`SandboxView`；错误恒为 `{error:{code,message}}` + `application/json; charset=utf-8`；鉴权先于路由，`/healthz` 免鉴权；`ErrorCode::status` 是状态码唯一映射 |
| 改预留/启动/关闭语义 | `src/admin.rs`、`src/lifecycle/mod.rs` | `POST /v1/sandboxes`：`lazy:true` 走 `Manager::reserve`，否则 `Manager::ensure`；`GET` 走 `describe`；`DELETE ?deleteData` 走 `close`。`Allow` 为 `GET, DELETE`；未知 404 `sandbox_not_found`，未知路由 404 `not_found` |
| 改生命周期状态机 | `src/lifecycle/mod.rs`、`src/lifecycle/{commit,close,start_commit}.rs` | `Manager`、`ManagerConfig`、`Reservation`、`Running`；`reserved|starting|failed` 预留、`ready` 运行、有 runId 的 `stopped`，`stopping` 不对外；并发 `ensure` 单飞；启动失败 502 `start_failed`/`backend_exited`；`stop_incomplete` 阻止自动重启；`reserve` 成功返回以 `bindings.json` 持久写入成功为前提，写失败不留下内存预留；所有身份写入（`reserve` 提交、`ensure` 运行路径补写、`start_commit::commit_start`）都在持该环境提交锁的 owned 任务里完成「代际校验 + 写盘 + 内存提交」，请求取消不会留下「内存 Ready 而磁盘无绑定」；`ensure` 的 worker 启动也在该任务内、位于提交锁与代际校验之后，取消不会遗弃已启动 worker；`reserve` 提前确认 `reserved|starting|ready` 前若绑定缺失会按描述补写；`close` 先持 `start_gate`，在提交锁内递增代际（tombstone），结算已开始的提交任务后再 `forget`/收尾，因此 `DELETE ?deleteData=true` 成功后任何迟到写入（`reserve` 补写、`ensure` 补写、`start commit`）都被丢弃，尚未开始执行的提交任务在拿到锁时即退出、不被等待；成功返回后同进程 `describe`、磁盘回读与重启后 `describe` 都不恢复旧身份或旧 `runId` |
| 改 idle 回收 | `src/lifecycle/mod.rs`、`src/idle.rs` | `Manager::sweep_idle`、`Sweeper::spawn`、`sweep_interval`；默认 30 分钟、`0` 关闭，周期 `clamp(idle/4,250ms,30s)`；只回收 `ready`、无在途请求/任务；回收保留数据与 `lastRunId`，投影 `stopped` |
| 改 worker 启动/停止 | `src/lifecycle/worker.rs`、`src/lifecycle/launch.rs`、`src/lifecycle/fs_guard.rs` | `ProcessLauncher`（`current_exe()` + `plan_for`）、`WorkerLauncher`/`Worker` trait、`WorkerHandle::shutdown`；argv/env/cwd 只来自 `launch::plan_for`，`WorkerSpec` 携带 `sandbox_id`/`run_id`/`workspace_path`；启动前由 `fs_guard::prepare_layout` 创建/校验布局（0700、逐级拒绝符号链接；macOS tmp 必须真实目录 + 当前 uid + `mode & 0o077 == 0`，否则 409 `conflict`「untrusted sandbox tmp」）；SRT provider 另查 SRT CLI 可执行位与 `policy.json`，缺任何一项返回 `start_failed` 且不回落到 `direct`；ready 证明是 `initialize` + `tools/list`；stdio 由 `UpstreamProxy` 的 rmcp client 持有，停止顺序为取消上游客户端→SIGTERM 整组→超时 SIGKILL→`ProcessTree` 退出确认→按信任校验清理 macOS tmp（不可信则 `stop_incomplete`） |
| 改 MCP 转发 | `src/mcp/proxy.rs`、`src/mcp/headers.rs` | `McpProxy::handle`；先 `begin_request` 再等 close 结算；冷态 POST 快照、其余 `ensure_for_request`；404/405/503/502 映射；剥 hop-by-hop/外层凭据、GET/HEAD 无 body、插内层 Bearer；响应体 Drop guard 释放占用并限 33 MiB |
| 改冷态工具面 | `src/mcp/cold.rs` | `ColdSnapshot::{load,load_for_service,answer}`；启动时短命 `mcp-start` 取 `serverInfo` 与完整工具表；只回答 `initialize`/`server/discover`/`tools/list`/`ping`/通知，其他请求启动实例 |
| 改订阅 relay | `src/mcp/subscription.rs` | `parse_listen`、`open`；ACK 携带 honoredFilter 与 `io.modelcontextprotocol/subscriptionId`；ACK 前缓冲 64、溢出 200 + `-32603`；10s keepalive；正常结束 `resultType:"complete"`；>1 MiB 关闭订阅；body Drop 取消上游 |
| 改任务记账 | `src/mcp/tasks.rs` | `TaskTracker::{observe,observe_response,is_busy,spawn_reconcile}`；只观察 `tools/call`、取消通知、转发结果中的 task/`tasks/get` 与 `notifications/tasks`；Bash 取消后不确定即 busy，`shell_task_list` 对账为空才释放；`peri/taskOwner`/`peri/threadOwner` 只读不注入 |
| 改文件桥只读列表 | `src/files/mod.rs`、`src/files/{list,walk,path,cursor}.rs`、`src/paths.rs` | `list_files`、`ListOptions`、`FilePage`；`GET /v1/sandboxes/{id}/files`，405 `Allow: GET, POST`；只读 `<root>/<sandboxId>/workspace`，不信任 `bindings.workspacePath`（`paths::same_resolved_path` 规范化比较；不一致 409 `file_conflict`，符号链接根 + Bun 非规范路径仍 200）；`order` 默认 `desc`、`limit` 1..=100 默认 20、`page` 为 base64url(`{v:1,o,a}`)；缺目录空页；符号链接/非目录过滤 400；5 万条 413 `file_too_large`；非 unix 构建返回 500 `unsupported_environment` |
| 改文件桥写入 | `src/files/write.rs`、`src/files/{bridge,confined}.rs` | `write_file`、`write_workspace_file_admitted`、`FileBridge`、`write_confined`；`POST /v1/sandboxes/{id}/files` 请求 `{path,data}`（data 为标准 base64）、响应 `{file:{path,sizeBytes}}`、`Allow: GET, POST`；声明 `content-length` >12 MiB 时不读 body 直接 413，无/非法声明按 12 MiB 计费，全局 64 请求/64 MiB，满 503 `write_queue_full`；解码 >8 MiB 413；每目标 `sandboxId\0<logical path>` 最多 8 个写在等；同目录 `.peri-<24 hex>.tmp` 独占创建 → fsync → rename，提交前后复核整条 `openat(O_NOFOLLOW)` 链，回滚只删自己的 inode；15s deadline → 503 `write_outcome_unknown`；`WorkspaceLease`/`TargetGuard`/`WriteAdmission` 随 owned 写任务与阻塞 I/O 存活，HTTP future 取消不会提前释放（close 继续等待、不重建目录）；不跟随符号链接、不信任 `bindings.workspacePath`；非 unix 构建返回 500 `unsupported_environment` |
| 改进程内 MCP 服务 | `src/mcp/backend.rs` | `SandboxMcp::new/handle_http/tasks_busy/shutdown`；每沙箱一个 `StreamableHttpService`，上游 `UpstreamProxy`，协议固定 `2026-07-28`，`allowed_hosts` 关闭（不监听端口） |
| 改 provider 选择与启动形状 | `src/lifecycle/provider.rs`、`src/lifecycle/launch.rs` | `ProviderKind`、`select_provider`、`selection_from_env`；`auto` 保持 darwin→macos、linux→systemd，另接受 `macos`/`direct`；`plan_for` 是四类 provider 的 program/argv/env 唯一来源（`direct` 本 bin；`macos`/`process-group` 为 SRT CLI；`systemd` 为 `systemd-run --user --pipe --wait … env -i …`），`systemd_unit`/`systemd_properties` 复用 Bun 的 unit 名与额度属性；只有 `systemd-user-unit` 有 cgroup 额度，`resource_quota_warning` 是 doctor 的差异告警来源；`PERI_SANDBOX_SRT_CLI` 与 `SRT_SECCOMP_FLAG` 是仓内唯一拼写点（命名待维护者定稿），`direct` 不读取 SRT 变量；`direct` 继承宿主环境但按 `WORKER_ENV_SCRUB` 剔除 `PERI_SWARM_BUN_TOKEN`（SRT plan 用固定环境） |
| 改隐藏 worker 入口 | `src/mcp_start.rs`、`src/main.rs` | `mcp_start::parse_args/run`；argv 固定 `peri --capability workspace --stdio --confine-to-workspace --workspace <path>`；复用 `peri_middlewares::mcp::standalone::run`；入口在 Tokio 之前分派；`--srt-apply-seccomp` 仍未实现 |
| 改绑定持久化与身份派生 | `src/bindings.rs` | `BindingsStore::{load,get,record,forget}`、`record_inline`/`forget_inline`（manager 提交任务在提交锁内使用）、`derive_sandbox_id`、`workspace_path`；`bindings.json` v1 严格 schema、普通文件 + 0600、临时文件 fsync 后 rename；`record`/`forget` 的「候选表 + flush + 内存表替换」在 owned 任务里串行完成（表锁随任务移动），调用方取消不打断提交、写失败保持原表；manager 走 inline 入口，把同一提交体放进自己的提交锁，不再派生第二个任务；`forget` 不再把「内存缺键」当 no-op，成功返回即磁盘上已无该绑定；测试专用 `CommitGate` 两阶段：`arm_before_lock` 停在拿表锁之前、`arm` 停在持锁写盘之前；`sandboxId=sbx_+sha256("peri-sandbox-session:"+id)[0..32]` |
| 改启动配置与根目录 | `src/config.rs` | `ServeConfig::{from_env,from_lookup}`、`BindAddress::parse`、`prepare_sandboxes_root`、`inspect_sandboxes_root`；默认 `127.0.0.1:8081`，非 loopback 需 `PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK` 真值且 token 非空；根目录真实、0700、启动时创建 |
| 改外层 Bearer | `src/auth.rs` | `ExpectedToken::{new,from_env_value,matches}`；只接受 `Bearer <token>`，定长常量时间比较，token 不进日志与错误消息 |
| 改旧 settings 只读解析 | `src/settings.rs` | `resolve_settings_path`、`load`、`load_from_value`；strictObject，`periPath`/`periSha256` 必填；不写新键、不合成默认文件 |
| 改 doctor 输出与 provider 检测 | `src/doctor.rs`、`src/doctor_test.rs` | `DoctorReport`（`supported`/`platform`/`bind`/`auth`/`rootMode`/`executable`/`srtCli`/`provider`/`providerWarning`/`checks`）、`EnvironmentProbe`（`system`/`fixed` 注入）；检查项 `platform`/`executable`/`srt`/`provider`/`root`/`bind`/`token`/`settings`，未知 provider 值、非 unix（含 Windows）与隔离前提缺失都明确失败；provider 选择复用 `lifecycle::provider`，退出码 0/1 与 Bun `cli.ts` 一致 |

文件桥路由的 `GET`/`POST` 均已注册：`GET` 只读、冷态也可列，`POST` 按 S5 契约
写入（冷态 `reserved`/`stopped` 也能写并创建目录；未知 id 在路径/base64 校验之后
返回 404）。文件桥没有删除接口（客户端没有删除调用）。Vault 环境 id（`env_vlt_*`）
在 TCP 面固定 403 `vault_route_unavailable`。停止态且无预留的环境在 MCP 路由上由
`Manager::ensure_for_request` 返回 `None` 映射 404。

删除屏障：`Manager::acquire_workspace_write` 返回 `WorkspaceLease`；`close` 在停
实例、删目录/绑定前等待所有 lease 结算。写入在路径/base64 校验通过后取 lease，
覆盖绑定复检、每目标队列与整个原子写；写先赢 → 删除等待，删除先赢 → 屏障内复检
得到 404 且不会重建目录。manager 不感知写协议；S4 的只读列表不取 lease（目录被
close 删除时读不重建、也不返回半成品）。超时是进程内 deadline：只有阻塞写真正
返回（I/O 已放弃）后才释放 lease/目标锁/准入槽，因此删除不会与在途
`mkdir`/`rename` 竞态。

依赖边界：`sqlx` 允许经 `peri-middlewares → peri-agent → peri-resources` 传递引入
（同二进制 worker + 单一权威 Workspace MCP，见任务契约的依赖例外）；
`rivetkit`/`opentelemetry` 仍禁止。服务与 worker 运行时不初始化 PG/DB。

镜像：`deploy/images/Dockerfile` 的 `rust-build-peri-sandbox-native` / `peri-sandbox-native` 是原生服务 target（`ENTRYPOINT … peri-sandbox serve`、`PERI_SANDBOX_PROVIDER=process-group`、`PERI_SANDBOX_SRT_CLI=/usr/local/bin/peri-sandbox-srt`、根目录 `/var/lib/peri-sandbox/s`）。现有 Bun `peri-sandbox` stage、`peri-sandbox-vaults` 与默认 target `default` 未改动；镜像内使用 `oven/bun:1.4.5-debian` 只为跑 SRT CLI（JS）。SRT policy 生成尚未实现（部署需提供 `<root>/<sandboxId>/policy.json`）。

验证：`./scripts/cargo-rmcp-patched.sh test -p peri-sandbox`、
`./scripts/cargo-rmcp-patched.sh clippy -p peri-sandbox --all-targets -- -D warnings`、
`./scripts/cargo-rmcp-patched.sh build --locked -p peri-sandbox`、
`bash scripts/check-file-size.sh`、
`cargo tree -p peri-sandbox -e normal | grep -E 'rivetkit|opentelemetry'`（必须为空）。
路由契约在 `src/admin_test.rs`（`tower::ServiceExt::oneshot`，不监听端口），
生命周期在 `src/lifecycle/lifecycle_test.rs`（假 launcher + 注入时钟），provider 在
`src/lifecycle/provider_test.rs`，worker argv 在 `src/lifecycle/worker_test.rs`，
`mcp-start` argv 在 `src/mcp_start_test.rs`，真实 worker 冒烟在
`tests/mcp_start_smoke.rs`（同一二进制 + 隐藏子命令，不依赖 DB/SRT/网络端口）。
S3 转发在 `tests/mcp_proxy.rs`（临时 root + `CARGO_BIN_EXE_peri-sandbox` 真实
worker + `oneshot`；冷态不启动、`tools/call`、405/404/502、订阅 ACK 与断连释放），
凭据剥离/订阅溢出与 1 MiB 上限在 `src/mcp/{headers,subscription,tasks,cold}_test.rs`。
S4 文件桥在 `src/files/mod_test.rs`（路由/Allow/401/404/409/413、close 不重建目录、
5 万条预算）、`src/files/list_test.rs`（UTF-16 顺序、游标、符号链接/保留段/深度、
预算边界）、`src/files/{path,cursor}_test.rs`。S5 写入在
`src/files/write_test.rs`（信封/Allow、body/path/base64 校验、声明超限不读 body、
未声明与流式 12 MiB、8 MiB、准入 64/64 MiB、同目标串行、写先/删先两种顺序、
超时 unknown 与目录不重建）、`src/files/bridge_test.rs`（计费、请求槽、每目标 8 个
等待者、不同目标互不等待）、`src/files/confined_test.rs`（目录创建/覆盖、符号链接、
提交前替换目录的回滚、deadline 清临时文件）。跨实现游标夹具
`tests/fixtures/files-list-cursor.json` 由
`bun peri-sandbox-service/tests/fixtures/generate-files-list-fixture.ts` 生成（临时
目录树 → Bun 页面与游标 → Rust 续页；把 Rust 游标写回 `rustCursor.cursor` 后再跑
一次，记录 Bun 从该游标续出的页面）。

S6 新增：
- `src/lifecycle/launch_test.rs`：四个 provider 的 argv/env/cwd、systemd unit 与
  额度属性、`auto` 与显式选择产出同一 plan、SRT CLI 绝对路径校验。
- `tests/provider_launcher.rs`：假 SRT CLI（记录 argv 后 `exec` `--` 之后的命令）
  → 真实 worker 起停，覆盖 macOS/process-group 形状、`ProcessTree` 停止、缺 SRT
  CLI 与缺 policy 时的明确失败（不覆盖真实 SRT 隔离）。
- `tests/fixtures/http-conformance.json` + `generate-http-conformance.ts`：
  `PERI_SANDBOX_BUN_RECORD=1 bun peri-sandbox-service/tests/fixtures/generate-http-conformance.ts`
  用 Bun 基线录 18 个用例（reserve/describe、错误码→状态、写入信封、列表游标续页）；
  `tests/conformance.rs` 用 `tower::ServiceExt::oneshot` 回放并做归一化 diff
  （`<root>`/`<origin>`/`<timestamp>`/`<runId>` 四类，其余逐字段比较）。CI 只跑 Rust
  回放；录制脚本受环境变量门控。

复验修复（2026-11-24，B-1/B-2/B-3）：
- `src/lifecycle/fs_guard.rs` + `fs_guard_test.rs`：macOS tmp 符号链接/属主/权限
  拒绝、0700 创建、管理路径符号链接拒绝、停止删除与不可信目录拒删。
  `tests/provider_launcher.rs` 另覆盖真实启动路径的 tmp 0700、符号链接拒绝与
  停止后删除。
- `src/files/write_test.rs::an_aborted_write_keeps_the_delete_barrier_and_admission`：
  abort 已进入 `before_commit` 的写请求后，close 仍等待、准入计数仍为 1、目录
  不被重建（B-2）。
- `src/files/mod_test.rs::a_bun_shaped_binding_under_a_symlinked_root_still_serves_the_bridge`
  与 `src/lifecycle/lifecycle_test.rs::a_bun_shaped_binding_starts_under_the_canonical_root`：
  符号链接根 + Bun 形状 binding 的 list/write 200、`describe` 保留原路径、
  `bindings.json` 不被改写；篡改 binding 路径按 `bindings_invalid` 拒绝且不在
  root 外建目录（B-3）。
- `src/mcp/proxy_body_test.rs`：代理请求体 8 MiB 413 与虚拟时钟 15s 408。
- `src/lifecycle/launch_test.rs` / `doctor_test.rs`：`direct` 不读取
  `PERI_SANDBOX_SRT_CLI`、`direct` 子进程剔除 `PERI_SWARM_BUN_TOKEN`；
  `tests/provider_launcher.rs` 覆盖 SRT CLI 无可执行位时启动前失败。

请求取消窗口（B-4）：

- `src/bindings.rs` 的 `CommitGate`（`#[cfg(test)]`，`entered`/`release` 两个
  `Notify`）让测试把提交精确停在指定阶段，不靠延时：`arm_before_lock` 停在拿
  bindings 表锁之前（提交已创建、绑定尚未落盘），`arm` 停在持表锁写盘之前。
- `lifecycle_test.rs::a_cancelled_ensure_commits_the_binding_it_announced`：abort
  停在提交中的 `ensure`，放行后内存与磁盘都落到已宣布的 Ready 状态，
  `BindingsStore::load` 能读回该绑定，下一次 `reserve` 返回 Ok，同一 root 新建
  Manager 后 `describe` 读回同一 `sandboxId`/`workspacePath`/`runId`。
- `lifecycle_test.rs::delete_waits_for_a_start_commit_that_has_not_persisted_yet`：
  abort 停在「拿表锁之前」的 `ensure` 后并发 `close(delete_data=true)`，close 在
  闸门释放前不得返回；放行后 `BindingsStore::load` 读不到该绑定、工作区目录不存在、
  同一 root 新建 Manager 的 `describe` 为 `None`。修复前该测试在「绑定被写回」
  处失败（start commit 与 `forget` 之间没有同步边）。
- `lifecycle_test.rs::reserve_repairs_a_live_identity_missing_its_binding`：内存
  Ready、磁盘无绑定（提交未完成的残留）时，`reserve` 按描述补写后返回，不留
  「成功回执但无持久身份」。
- `bindings_test.rs::forget_clears_a_binding_that_only_exists_on_disk`：内存空表、
  磁盘有绑定时 `forget` 仍重写文件；`DELETE ?deleteData=true` 成功返回后
  `BindingsStore::load` 读不到该绑定，重启不复活旧身份。
- `lifecycle_test.rs::a_cancelled_reserve_cannot_resurrect_the_binding_after_delete`
  与 `b_cancelled_running_ensure_cannot_resurrect_the_binding_after_delete`：用
  `Waker::noop` 在两个 current-thread runtime 上固定「owned 提交任务已创建但尚未
  调度」的取消点，取消 `reserve`（补写路径）/已运行环境的 `ensure` 后并发
  `close(delete_data=true)`；DELETE 返回后驱动原 runtime，被取消任务的写入必须看到
  删除代际并放弃，同进程 `describe`、磁盘回读与重启后 `describe` 均为空。父提交
  `99458d38b` 上两者都失败（旧绑定被写回内存/磁盘）。
- `lifecycle_test.rs::c_a_cancelled_start_never_abandons_a_worker`：连续两次
  `ensure` 的请求都在 owned 提交任务创建后立即取消；任务结算后只启动一个 worker
  （`starts=1`、`active=1`），`close` 后 `stops=1`、`active=0`。父提交上第二个
  worker 在拿到提交锁前随 future 被丢弃（`starts=2`、无 stop）。

上述用例都在 Manager 公开 API 层用可控取消点覆盖，不靠延时；不额外声称真实
HTTP 交错或非当前平台的进程生命周期已被逐一实测。

规模事实：本 PR 触碰的 Rust 源文件均 <1000 行；生产代码最大是
`src/lifecycle/mod.rs`（832 行），其次 `src/lifecycle/worker.rs`（737 行）、
`src/bindings.rs`（574 行）；按职责拆出的 `src/lifecycle/commit.rs`（210 行）、
`src/lifecycle/close.rs`（198 行）与 `src/lifecycle/start_commit.rs`（126 行）；
测试文件 `src/lifecycle/lifecycle_test.rs` 943 行。实现并非全部在独立 crate：
`peri-middlewares/src/mcp/upstream_proxy{,/state}.rs` 有 34 行改动，另含根
`Cargo.toml`/`Cargo.lock`、`deploy/images/Dockerfile` 与 docs。
