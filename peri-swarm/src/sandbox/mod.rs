//! Sandbox service client (`design §5.1`, `§5.3`).
//!
//! The Swarm gateway does not start SRT itself. A hosted environment is
//! *reserved* through the local Rust sandbox service (`peri-sandbox serve`):
//! `PUT /v1/sandboxes/{id}` registers the deterministic sandbox identity and
//! workspace path without starting the sandbox. The first explicit `/start`
//! starts it inside the service. The reservation response never carries the
//! inner MCP token; this client only keeps the deployment's outer bearer token.

mod client;
#[cfg(unix)]
pub(crate) mod vault;
#[cfg(unix)]
mod vault_wire;

pub use client::{
    is_valid_logical_env_id, SandboxBridgeFailure, SandboxBridgeState, SandboxClient,
    SandboxClientConfig, SandboxClientError, SandboxFileEntry, SandboxFilePage, SandboxMcpBinding,
    SandboxObservation, SandboxReservation,
};
