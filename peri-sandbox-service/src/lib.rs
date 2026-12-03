//! Rust Sandbox v1, its worker runtime, and the private Linux Vault service.
//!
//! The native HTTP API is registered by [`v1`]. Its workers, in-flight request
//! guards, and workspace leases are managed by [`lifecycle`]. The same binary
//! enters worker mode through [`mcp_start`].
//!
//! [`bindings`] reads persisted worker bindings, including those imported through
//! [`v1::import_bindings`]. On Linux, Vault owns a separate registry and Unix socket.

pub mod auth;
pub mod bindings;
pub mod config;
pub mod doctor;
pub mod errors;
pub mod files;
pub mod idle;
pub mod lifecycle;
#[cfg(unix)]
pub mod local;
pub mod mcp;
pub mod mcp_start;
mod paths;
pub mod settings;
pub mod v1;
#[cfg(target_os = "linux")]
pub mod vault;

#[cfg(test)]
mod test_support;

pub use auth::ExpectedToken;
pub use bindings::{derive_sandbox_id, Binding, BindingsStore};
pub use config::{BindAddress, ServeConfig};
pub use errors::{ErrorCode, SwarmError};
pub use lifecycle::{Manager, ManagerConfig, ProviderKind, SandboxFailure, SandboxState};
