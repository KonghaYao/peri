# peri-sandbox 代码索引

Bun 服务的行为基线见 `npm-packages/peri-sandbox/src/swarm/*.ts`；本 crate 是它的
原生替代。任务范围、切片验收与未落地契约以
[P2 任务契约](../../spec/issues/2026-12-02-p2-peri-sandbox-native.md) 为准。

> 执行机上的普通 TCP 服务：管理 API、MCP 转发与文件桥；worker 与 service 是同一
> 二进制，由隐藏 `mcp-start` 启动。S1 分配身份；S2 已接入 reserve→ensure→ready→
> close→stopped 的完整生命周期与 idle 回收；S3 已接入 `/sandboxes/{id}/mcp`
> 转发、冷态工具面与订阅；S4 已接入 `GET /v1/sandboxes/{id}/files` 只读列表
> （锚定遍历、UTF-16 游标、5 万条扫描预算）；S5 已接入同一路由的 `POST` 写入
> （12/8 MiB 闸门、全局准入、每目标串行、锚定原子写、删除屏障）。

| 我想做什么 | 主文件 | 稳定入口与契约 |
| --- | --- | --- |
| 改管理面路由、`Allow` 与错误体 | `peri-sandbox-service/src/admin.rs`、`src/errors.rs` | `router`、`AdminState`、`SandboxView`；错误恒为 `{error:{code,message}}` + `application/json; charset=utf-8`；鉴权先于路由，`/healthz` 免鉴权；`ErrorCode::status` 是状态码唯一映射 |
| 改预留/启动/关闭语义 | `src/admin.rs`、`src/lifecycle/mod.rs` | `POST /v1/sandboxes`：`lazy:true` 走 `Manager::reserve`，否则 `Manager::ensure`；`GET` 走 `describe`；`DELETE ?deleteData` 走 `close`。`Allow` 为 `GET, DELETE`；未知 404 `sandbox_not_found`，未知路由 404 `not_found` |
| 改生命周期状态机 | `src/lifecycle/mod.rs` | `Manager`、`ManagerConfig`、`Reservation`、`Running`；`reserved|starting|failed` 预留、`ready` 运行、有 runId 的 `stopped`，`stopping` 不对外；并发 `ensure` 单飞；启动失败 502 `start_failed`/`backend_exited`；`stop_incomplete` 阻止自动重启 |
| 改 idle 回收 | `src/lifecycle/mod.rs`、`src/idle.rs` | `Manager::sweep_idle`、`Sweeper::spawn`、`sweep_interval`；默认 30 分钟、`0` 关闭，周期 `clamp(idle/4,250ms,30s)`；只回收 `ready`、无在途请求/任务；回收保留数据与 `lastRunId`，投影 `stopped` |
| 改 worker 启动/停止 | `src/lifecycle/worker.rs` | `DirectLauncher`（`current_exe()` + `worker_args`）、`WorkerLauncher`/`Worker` trait、`WorkerHandle::shutdown`；ready 证明是 `initialize` + `tools/list`；stdio 由 `UpstreamProxy` 的 rmcp client 持有，停止顺序为取消上游客户端→SIGTERM 整组→超时 SIGKILL→退出确认 |
| 改 MCP 转发 | `src/mcp/proxy.rs`、`src/mcp/headers.rs` | `McpProxy::handle`；先 `begin_request` 再等 close 结算；冷态 POST 快照、其余 `ensure_for_request`；404/405/503/502 映射；剥 hop-by-hop/外层凭据、GET/HEAD 无 body、插内层 Bearer；响应体 Drop guard 释放占用并限 33 MiB |
| 改冷态工具面 | `src/mcp/cold.rs` | `ColdSnapshot::{load,load_for_service,answer}`；启动时短命 `mcp-start` 取 `serverInfo` 与完整工具表；只回答 `initialize`/`server/discover`/`tools/list`/`ping`/通知，其他请求启动实例 |
| 改订阅 relay | `src/mcp/subscription.rs` | `parse_listen`、`open`；ACK 携带 honoredFilter 与 `io.modelcontextprotocol/subscriptionId`；ACK 前缓冲 64、溢出 200 + `-32603`；10s keepalive；正常结束 `resultType:"complete"`；>1 MiB 关闭订阅；body Drop 取消上游 |
| 改任务记账 | `src/mcp/tasks.rs` | `TaskTracker::{observe,observe_response,is_busy,spawn_reconcile}`；只观察 `tools/call`、取消通知、转发结果中的 task/`tasks/get` 与 `notifications/tasks`；Bash 取消后不确定即 busy，`shell_task_list` 对账为空才释放；`peri/taskOwner`/`peri/threadOwner` 只读不注入 |
| 改文件桥只读列表 | `src/files/mod.rs`、`src/files/{list,walk,path,cursor}.rs` | `list_files`、`ListOptions`、`FilePage`；`GET /v1/sandboxes/{id}/files`，405 `Allow: GET, POST`；只读 `<root>/<sandboxId>/workspace`，不信任 `bindings.workspacePath`（不一致 409 `file_conflict`）；`order` 默认 `desc`、`limit` 1..=100 默认 20、`page` 为 base64url(`{v:1,o,a}`)；缺目录空页；符号链接/非目录过滤 400；5 万条 413 `file_too_large`；非 unix 构建返回 500 `unsupported_environment` |
| 改文件桥写入 | `src/files/write.rs`、`src/files/{bridge,confined}.rs` | `write_file`、`write_workspace_file`、`FileBridge`、`write_confined`；`POST /v1/sandboxes/{id}/files` 请求 `{path,data}`（data 为标准 base64）、响应 `{file:{path,sizeBytes}}`、`Allow: GET, POST`；声明 `content-length` >12 MiB 时不读 body 直接 413，无/非法声明按 12 MiB 计费，全局 64 请求/64 MiB，满 503 `write_queue_full`；解码 >8 MiB 413；每目标 `sandboxId\0<logical path>` 最多 8 个写在等；同目录 `.peri-<24 hex>.tmp` 独占创建 → fsync → rename，提交前后复核整条 `openat(O_NOFOLLOW)` 链，回滚只删自己的 inode；15s deadline → 503 `write_outcome_unknown`（阻塞写真正返回后才释放 lease）；不跟随符号链接、不信任 `bindings.workspacePath`；非 unix 构建返回 500 `unsupported_environment` |
| 改进程内 MCP 服务 | `src/mcp/backend.rs` | `SandboxMcp::new/handle_http/tasks_busy/shutdown`；每沙箱一个 `StreamableHttpService`，上游 `UpstreamProxy`，协议固定 `2026-07-28`，`allowed_hosts` 关闭（不监听端口） |
| 改 provider 选择 | `src/lifecycle/provider.rs`、`src/doctor.rs` | `ProviderKind`、`select_provider`、`selection_from_env`；`auto` 保持 darwin→macos、linux→systemd，另接受 `macos`/`direct`；S2 实际只有 direct launcher（S6 接真实隔离） |
| 改隐藏 worker 入口 | `src/mcp_start.rs`、`src/main.rs` | `mcp_start::parse_args/run`；argv 固定 `peri --capability workspace --stdio --confine-to-workspace --workspace <path>`；复用 `peri_middlewares::mcp::standalone::run`；入口在 Tokio 之前分派；`--srt-apply-seccomp` 仍未实现 |
| 改绑定持久化与身份派生 | `src/bindings.rs` | `BindingsStore::{load,get,record,forget}`、`derive_sandbox_id`、`workspace_path`；`bindings.json` v1 严格 schema、普通文件 + 0600、临时文件 fsync 后 rename；`sandboxId=sbx_+sha256("peri-sandbox-session:"+id)[0..32]` |
| 改启动配置与根目录 | `src/config.rs` | `ServeConfig::{from_env,from_lookup}`、`BindAddress::parse`、`prepare_sandboxes_root`、`inspect_sandboxes_root`；默认 `127.0.0.1:8081`，非 loopback 需 `PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK` 真值且 token 非空；根目录真实、0700、启动时创建 |
| 改外层 Bearer | `src/auth.rs` | `ExpectedToken::{new,from_env_value,matches}`；只接受 `Bearer <token>`，定长常量时间比较，token 不进日志与错误消息 |
| 改旧 settings 只读解析 | `src/settings.rs` | `resolve_settings_path`、`load`、`load_from_value`；strictObject，`periPath`/`periSha256` 必填；不写新键、不合成默认文件 |
| 改 doctor 输出与 provider 检测 | `src/doctor.rs` | `run`、`report`；provider 选择复用 `lifecycle::provider`；`auto` 映射保持 Bun 兼容，退出码 0/1 与 Bun `cli.ts` 一致 |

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
