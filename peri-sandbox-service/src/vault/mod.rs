//! Dedicated Linux Vault execution over a same-UID Unix socket.

mod ca;
mod frame;
pub(crate) mod launch;
pub(crate) mod policy;
mod registry;
mod routes;
mod runtime;
mod scope;
mod socket;
#[cfg(test)]
mod vault_test;

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

pub use socket::VaultService;

#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("{code}")]
pub struct Error {
    status: StatusCode,
    code: &'static str,
}

impl Error {
    fn new(status: StatusCode, code: &'static str) -> Self {
        Self { status, code }
    }

    fn invalid() -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, "vault_plan_invalid")
    }

    fn unavailable() -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "vault_unavailable")
    }

    fn start_failed() -> Self {
        Self::new(StatusCode::BAD_GATEWAY, "vault_start_failed")
    }

    fn registry_full() -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "vault_operation_registry_full",
        )
    }

    fn unconfirmed() -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "vault_stop_unconfirmed")
    }

    fn conflict(code: &'static str) -> Self {
        Self::new(StatusCode::CONFLICT, code)
    }

    fn not_found(code: &'static str) -> Self {
        Self::new(StatusCode::NOT_FOUND, code)
    }

    fn too_large() -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, "invalid_request")
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (
            self.status,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"error":{"code":self.code,"message":self.code}})),
        )
            .into_response()
    }
}
