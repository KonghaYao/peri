//! Peri Swarm 的 HTTP 契约、领域骨架与进程内 ACP 运行时。
//!
//! - [`http`]：`/v1/agents/sessions` 五条路由、Bearer 认证、错误映射与 SSE 编码。
//! - [`domain`]：会话、输入、item、游标、事件与错误等纯类型。
//! - [`store`]：`SwarmStore` 写入/读取端口、内存 fake，以及 S6c1a 的独立
//!   Swarm 状态库（[`store::SwarmStateStore`]，自有 `swarm_meta` schema）。
//! - [`service`]：`SwarmService` 端口、共享生产实现与内存 fake；S4 起由 [`actor`] 的进程内
//!   ACP 实现同一端口。
//! - [`actor::swarm`] + [`gateway`]：S5 的 Rivet actor 与网关适配器；actor 持有
//!   会话，网关只做 `logicalId → rootSessionId` 路由与 SSE 转发（`rivet` feature）。
//! - [`bootstrap`]：S6b 的进程入口（两个 PostgreSQL 库、部署注入、registry + axum）。
//! - [`observability`]：进程内生命周期计数与稳定运行时快照（维护任务与 OTLP 共用）。
//! - `telemetry`：OTLP/HTTP 导出（`telemetry` feature）；未配置 endpoint 时为 no-op。
//! - [`telemetry_env`]：始终编译的 OTel 变量名与“是否请求导出”，供精简构建 fail fast。
//!
//! Feature 组合：`rivet` 决定是否编入 Cluster，`telemetry` 决定是否编入 OTLP，
//! `full = ["rivet", "telemetry"]` 是默认值；`--mini` 在任何组合中都选 Mini。
//!
//! 证据边界：内存 fake 只证明协议与顺序契约，不代表真实 Peri 执行、PostgreSQL 持久化或
//! Rivet 路由行为。真实接线以设计文档 `.peri/plans/peri-swarm-impl.md` 的 S5-S9 为准。

pub mod actor;
pub mod bootstrap;
pub mod config;
// Read-only `check-config` reports and probes (always compiled; probes are
// feature-aware and only run on demand).
pub mod config_check;
pub mod domain;
#[cfg(any(feature = "rivet", test))]
mod event_stream;
#[cfg(feature = "rivet")]
pub mod gateway;
pub mod http;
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
