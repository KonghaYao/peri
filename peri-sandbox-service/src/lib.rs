//! Rust Sandbox v1 和独立的 Linux Vault 私桥。
//!
//! 本 crate 接管 `npm-packages/peri-sandbox/src/swarm` 的普通 TCP 面：管理 API
//! （[`admin`]）、绑定持久化（[`bindings`]）、配置与根目录（[`config`]）、外层
//! Bearer（[`auth`]）、生命周期（[`lifecycle`]）、idle 扫描（[`idle`]）、worker
//! 隐藏入口（[`mcp_start`]）、文件桥（[`files`]）与宿主自检（[`doctor`]）。
//! MCP 转发（S3）已在进程内接入；文件桥读取（S4）与写入（S5：准入、每目标串行、
//! 锚定原子写、删除屏障）均已注册。
//!
//! 生命周期：`reserve` 只写绑定、不建目录；`ensure` 用 single-flight 启动
//! worker，argv 由 `lifecycle::launch::plan_for` 按 `PERI_SANDBOX_PROVIDER`
//! 产出（`direct` 为同一二进制的隐藏 `mcp-start`，其余经 SRT CLI），完成
//! `initialize`/`tools/list` 后标记 `ready`；idle 回收与 `DELETE` 走同一 close
//! 路径，保留数据目录与 `lastRunId`。Vault 私桥由 Linux 上的一份独立登记、私有 Unix socket 和受管 cgroup 提供。
//!
//! 兼容基线是 Bun 的 `swarm/{main,server,manager,bindings,errors}.ts`：错误体恒为
//! `{error:{code,message}}`，响应头固定 `application/json; charset=utf-8`，
//! 投影字段 camelCase 且 `runId` 显式为 `null`。

pub mod admin;
pub mod auth;
pub mod bindings;
pub mod config;
pub mod doctor;
pub mod errors;
pub mod files;
pub mod idle;
pub mod lifecycle;
pub mod mcp;
pub mod mcp_start;
mod paths;
pub mod settings;
pub mod v1;
#[cfg(target_os = "linux")]
pub mod vault;

#[cfg(test)]
mod test_support;

pub use admin::{router, AdminState, SandboxFailure, SandboxState, SandboxView};
pub use auth::ExpectedToken;
pub use bindings::{derive_sandbox_id, Binding, BindingsStore};
pub use config::{BindAddress, ServeConfig};
pub use errors::{ErrorCode, SwarmError};
pub use lifecycle::{Manager, ManagerConfig, ProviderKind};
