//! OpenAI Managed Agents → 共享应用服务 → 按会话调度 → Peri ACP。
//!
//! - [`http`] 解析公开请求和 SSE，[`service`] 编排会话和资源操作。
//! - [`dispatch`] 定义每键命令端口并隔离 Rivet 传输。
//! - [`actor`] 持有单会话执行状态，复用进程内的 Peri ACP Host。
//! - [`store`] 负责持久事实，[`scheduler`] 只负责 Automation。
//! - [`bootstrap`] 组合部署资源，负责进程生命周期与遥测。
//!
//! `rivet` 和 `telemetry` 独立可选，默认 `full` 同时包含两项。
//! 内存实现供契约测试使用，生产路径始终使用两个不同的 PostgreSQL 库。

pub mod actor;
pub mod artifacts;
pub mod bootstrap;
pub mod config;
pub mod dispatch;
// Read-only `check-config` reports and probes (always compiled; probes are
// feature-aware and only run on demand).
pub mod config_check;
pub mod domain;
#[cfg(feature = "rivet")]
pub use dispatch::cluster as gateway;
pub mod http;
mod mcp_policy;
mod memory;
// Process-local lifecycle counters and the stable runtime snapshot schema.
pub mod observability;
pub mod sandbox;
pub mod scheduler;
pub mod service;
pub mod store;
mod stream;
#[cfg(feature = "telemetry")]
pub mod telemetry;
pub mod telemetry_env;
#[cfg(not(feature = "telemetry"))]
mod telemetry {
    pub(crate) const TURN_SPAN_TARGET: &str = "peri_swarm::telemetry::turn";
}
pub mod vaults;

pub use config::{ConfigError, SwarmConfig};
pub use domain::{ErrorCode, ItemPage, ItemView, LogicalId, SessionView, StreamEvent, SwarmError};
pub use http::{build_router, AppState};
pub use service::{InMemorySwarmService, SwarmService};
pub use store::{MemorySwarmStore, SwarmStateStore, SwarmStore};
