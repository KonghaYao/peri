//! Wire schemas contributed only for OpenAPI output.

use utoipa::ToSchema;

/// Constant liveness response of `GET /healthz`.
#[derive(ToSchema)]
pub struct HealthResponse {
    /// Always `ok` while the gateway is listening.
    pub status: HealthStatus,
}

/// Single liveness value.
#[derive(ToSchema)]
pub enum HealthStatus {
    #[serde(rename = "ok")]
    Ok,
}

/// One gateway error envelope.
#[derive(ToSchema)]
pub struct ErrorEnvelope {
    pub error: ErrorBody,
}

/// Gateway error body (`error` member of every JSON error).
#[derive(ToSchema)]
pub struct ErrorBody {
    #[serde(rename = "type")]
    pub kind: String,
    pub param: Option<String>,
    pub code: String,
    pub message: String,
    /// Structured diagnostics; `null` or an error-code specific JSON value.
    pub details: serde_json::Value,
}
