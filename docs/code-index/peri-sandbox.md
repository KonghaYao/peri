# peri-sandbox 代码索引

Bun 服务的行为基线见 `npm-packages/peri-sandbox/src/swarm/*.ts`；本 crate 是它的
原生替代。任务范围、切片验收与未落地契约以
[P2 任务契约](../../spec/issues/2026-12-02-p2-peri-sandbox-native.md) 为准。

> 执行机上的普通 TCP 服务：管理 API、MCP 转发与文件桥；worker 在后续切片由同一
> 二进制的隐藏 `mcp-start` 启动。S1 只分配身份，不启动进程。

| 我想做什么 | 主文件 | 稳定入口与契约 |
| --- | --- | --- |
| 改管理面路由、`Allow` 与错误体 | `peri-sandbox-service/src/admin.rs`、`src/errors.rs` | `router`、`AdminState`、`SandboxView`；错误恒为 `{error:{code,message}}` + `application/json; charset=utf-8`；鉴权先于路由，`/healthz` 免鉴权；`ErrorCode::status` 是状态码唯一映射 |
| 改预留/投影语义 | `src/admin.rs` | `POST /v1/sandboxes` 只接受 `lazy:true`（`reserve` 写绑定、不建目录）；`GET /v1/sandboxes/{id}` 由绑定投影 `reserved`/`stopped`；`stopped` 时 `mcpUrl:null`，`runId` 显式为 `null` |
| 改绑定持久化与身份派生 | `src/bindings.rs` | `BindingsStore::{load,get,record}`、`derive_sandbox_id`、`workspace_path`；`bindings.json` v1 严格 schema、普通文件 + 0600、临时文件 fsync 后 rename；`sandboxId=sbx_+sha256("peri-sandbox-session:"+id)[0..32]` |
| 改启动配置与根目录 | `src/config.rs` | `ServeConfig::{from_env,from_lookup}`、`BindAddress::parse`、`prepare_sandboxes_root`、`inspect_sandboxes_root`；默认 `127.0.0.1:8081`，非 loopback 需 `PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK` 真值且 token 非空；根目录真实、0700、启动时创建 |
| 改外层 Bearer | `src/auth.rs` | `ExpectedToken::{new,from_env_value,matches}`；只接受 `Bearer <token>`，定长常量时间比较，token 不进日志与错误消息 |
| 改旧 settings 只读解析 | `src/settings.rs` | `resolve_settings_path`、`load`、`load_from_value`；strictObject，`periPath`/`periSha256` 必填；不写新键、不合成默认文件 |
| 改 doctor 输出与 provider 检测 | `src/doctor.rs` | `run`、`report`、`select_provider`；`auto` 在 Linux 仍映射 `systemd-user-unit`（Bun 兼容），退出码 0/1 与 Bun `cli.ts` 一致 |
| 改内部子命令分派 | `src/main.rs` | `serve`/`doctor` 可用；`mcp-start`、`--srt-apply-seccomp` 在 Tokio 初始化之前分派并返回未实现；S1 不新增环境变量 |

S1 明确未注册的路由与占用：非 lazy `POST`（S2 的 `ensure`，当前 `501
not_implemented`）、`DELETE /v1/sandboxes/{id}`（S2 的 `close`，当前 `405 Allow: GET`）、
`/v1/sandboxes/{id}/files`（S4/S5）、`/sandboxes/{id}/mcp`（S3，当前 404）。Vault 环境
id（`env_vlt_*`）在 TCP 面固定 403 `vault_route_unavailable`。

验证：`./scripts/cargo-rmcp-patched.sh test -p peri-sandbox`、
`./scripts/cargo-rmcp-patched.sh clippy -p peri-sandbox --all-targets -- -D warnings`、
`./scripts/cargo-rmcp-patched.sh build --locked -p peri-sandbox`、
`bash scripts/check-file-size.sh`。路由契约在 `src/admin_test.rs`（`tower::ServiceExt::oneshot`，
不监听端口），绑定/身份在 `src/bindings_test.rs`，配置在 `src/config_test.rs`，
settings 在 `src/settings_test.rs`，doctor 在 `src/doctor_test.rs`。
