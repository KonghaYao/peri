//! peri-sandbox 原生普通服务。
//!
//! 本 crate 接管 `npm-packages/peri-sandbox/src/swarm` 的普通 TCP 面：管理 API
//! （[`admin`]）、绑定持久化（[`bindings`]）、配置与根目录（[`config`]）、外层
//! Bearer（[`auth`]）与宿主自检（[`doctor`]）。MCP 转发（`proxy`）、文件桥
//! （`files`）与生命周期（`lifecycle`）由后续切片接入同一 Router。
//!
//! 切片 S1 的边界是**只分配身份、不启动 worker**：`POST /v1/sandboxes` 的
//! `lazy:true` 只写 `bindings.json` 并返回投影，`<root>/<sandboxId>` 不创建；
//! `doctor` 只做本地检测。Vault 私有桥与裸机切换不在本 crate 范围。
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
pub mod settings;

pub use admin::{router, AdminState, SandboxFailure, SandboxState, SandboxView};
pub use auth::ExpectedToken;
pub use bindings::{derive_sandbox_id, Binding, BindingsStore};
pub use config::{BindAddress, ServeConfig};
pub use errors::{ErrorCode, SwarmError};
