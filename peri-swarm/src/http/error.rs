use axum::extract::rejection::{BytesRejection, JsonRejection, QueryRejection};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;
use serde_json::Value;

use crate::domain::{ErrorCode, ErrorKind, SwarmError};
use crate::vaults::VaultError;

#[derive(Serialize)]
struct ErrorBody<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    param: Option<&'a str>,
    code: &'a str,
    message: &'a str,
    details: &'a Value,
}

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    error: ErrorBody<'a>,
}

#[must_use]
pub fn status_for(kind: ErrorKind) -> StatusCode {
    match kind {
        ErrorKind::BadRequest => StatusCode::BAD_REQUEST,
        ErrorKind::Unauthorized => StatusCode::UNAUTHORIZED,
        ErrorKind::NotFound => StatusCode::NOT_FOUND,
        ErrorKind::Conflict => StatusCode::CONFLICT,
        ErrorKind::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
        ErrorKind::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        ErrorKind::UriTooLong => StatusCode::URI_TOO_LONG,
        ErrorKind::UnsupportedMediaType => StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ErrorKind::Unprocessable => StatusCode::UNPROCESSABLE_ENTITY,
        ErrorKind::NotImplemented => StatusCode::NOT_IMPLEMENTED,
        ErrorKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        ErrorKind::BadGateway => StatusCode::BAD_GATEWAY,
        ErrorKind::TooManyRequests => StatusCode::TOO_MANY_REQUESTS,
        ErrorKind::RangeNotSatisfiable => StatusCode::RANGE_NOT_SATISFIABLE,
    }
}

/// One error contract for SDK clients and Peri extensions. Vault REST keeps
/// its own fixed allowlist of parameters and messages.
fn error_type(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::Unauthorized => "authentication_error",
        ErrorKind::TooManyRequests => "rate_limit_error",
        ErrorKind::Unavailable | ErrorKind::BadGateway | ErrorKind::NotImplemented => "api_error",
        _ => "invalid_request_error",
    }
}

impl IntoResponse for SwarmError {
    fn into_response(self) -> Response {
        let details = self.details();
        let param = details
            .get("param")
            .or_else(|| details.get("field"))
            .and_then(Value::as_str);
        let body = ErrorEnvelope {
            error: ErrorBody {
                kind: error_type(self.kind()),
                param,
                code: self.code().as_str(),
                message: self.message(),
                details,
            },
        };
        (status_for(self.kind()), Json(body)).into_response()
    }
}

pub(crate) async fn unknown_route() -> SwarmError {
    SwarmError::new(
        ErrorKind::NotFound,
        ErrorCode::InvalidRequest,
        "unknown API route",
    )
}

pub(crate) async fn method_not_allowed() -> SwarmError {
    SwarmError::new(
        ErrorKind::MethodNotAllowed,
        ErrorCode::MethodNotAllowed,
        "method not allowed",
    )
}

/// Route extractors normally reject invalid UTF-8 with a plain-text body.
/// Reject unbindable resource ids before a database or actor call.
pub(crate) struct Path<T>(pub T);

pub(crate) trait ResourceIds {
    fn valid(&self) -> bool;
}

impl ResourceIds for String {
    fn valid(&self) -> bool {
        !self.chars().any(char::is_control)
    }
}

impl ResourceIds for (String, String) {
    fn valid(&self) -> bool {
        self.0.valid() && self.1.valid()
    }
}

impl ResourceIds for (String, String, String) {
    fn valid(&self) -> bool {
        self.0.valid() && self.1.valid() && self.2.valid()
    }
}

impl<T, S> axum::extract::FromRequestParts<S> for Path<T>
where
    T: serde::de::DeserializeOwned + ResourceIds + Send,
    S: Send + Sync,
{
    type Rejection = SwarmError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        match axum::extract::Path::<T>::from_request_parts(parts, state).await {
            Ok(axum::extract::Path(value)) if value.valid() => Ok(Self(value)),
            _ => Err(SwarmError::invalid_input("invalid resource identifier")),
        }
    }
}

/// Preserve axum's rejection status while keeping the documented error body.
#[must_use]
pub fn from_json_rejection(rejection: JsonRejection) -> SwarmError {
    let status = rejection.status();
    let message = rejection.body_text();
    if status == StatusCode::PAYLOAD_TOO_LARGE {
        return SwarmError::new(
            ErrorKind::PayloadTooLarge,
            ErrorCode::RequestTooLarge,
            "request body exceeds 8 MiB",
        );
    }
    if status == StatusCode::UNSUPPORTED_MEDIA_TYPE {
        return SwarmError::new(
            ErrorKind::UnsupportedMediaType,
            ErrorCode::InvalidContentType,
            "content-type must be application/json",
        );
    }
    if message.contains("unknown field") {
        return SwarmError::new(
            ErrorKind::BadRequest,
            ErrorCode::UnknownField,
            "request body contains an unknown field",
        );
    }
    if message.contains("unknown variant") {
        return SwarmError::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidInput,
            "invalid input variant",
        );
    }
    SwarmError::new(
        ErrorKind::BadRequest,
        ErrorCode::InvalidRequest,
        "invalid JSON request body",
    )
}

/// Buffer rejection for handlers that read the raw body to decide whether one
/// was sent at all (`sessions.update`).
#[must_use]
pub fn from_bytes_rejection(rejection: BytesRejection) -> SwarmError {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return SwarmError::new(
            ErrorKind::PayloadTooLarge,
            ErrorCode::RequestTooLarge,
            "request body exceeds 8 MiB",
        );
    }
    SwarmError::new(
        ErrorKind::BadRequest,
        ErrorCode::InvalidRequest,
        "could not read the request body",
    )
}

#[must_use]
pub fn from_query_rejection(_: QueryRejection) -> SwarmError {
    SwarmError::new(
        ErrorKind::BadRequest,
        ErrorCode::InvalidQuery,
        "invalid query parameters",
    )
}

/// Vault REST 的专用错误投影（设计稿 §1.3）。
///
/// Vault 错误文字、字段路径与
/// `details` 都由服务端固定构造；不拼接提取器原文、收到的头、query、body
/// 或任何输入键值。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct VaultApiError {
    kind: ErrorKind,
    code: ErrorCode,
    param: Option<&'static str>,
    message: &'static str,
}

#[derive(Serialize)]
struct VaultErrorBody {
    #[serde(rename = "type")]
    kind: &'static str,
    param: Option<&'static str>,
    code: &'static str,
    message: &'static str,
    details: Value,
}

#[derive(Serialize)]
struct VaultErrorEnvelope {
    error: VaultErrorBody,
}

impl VaultApiError {
    pub(crate) const fn new(
        kind: ErrorKind,
        code: ErrorCode,
        param: Option<&'static str>,
        message: &'static str,
    ) -> Self {
        Self {
            kind,
            code,
            param,
            message,
        }
    }

    /// 单个字段不合法；`param` 是固定字段路径，例如 `auth.secret_name`。
    pub(crate) const fn invalid_input(param: &'static str) -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidInput,
            Some(param),
            "request field is invalid",
        )
    }

    /// 未知字段。顶层的键名不进入响应，因此 `param` 只在固定路径已知时给出。
    pub(crate) const fn unknown_field(param: Option<&'static str>) -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::UnknownField,
            param,
            "request body contains an unknown field",
        )
    }

    pub(crate) const fn invalid_body() -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidInput,
            None,
            "request body must be a JSON object",
        )
    }

    pub(crate) const fn invalid_json() -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidInput,
            None,
            "request body must be valid JSON",
        )
    }

    pub(crate) const fn invalid_query(param: &'static str) -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidQuery,
            Some(param),
            "query parameter is invalid",
        )
    }

    pub(crate) const fn unknown_query() -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidQuery,
            None,
            "query parameter is not supported",
        )
    }

    pub(crate) const fn unsupported_beta() -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::UnsupportedBeta,
            None,
            "OpenAI-Beta must be agents=v1",
        )
    }

    pub(crate) const fn unsupported_contract() -> Self {
        Self::new(
            ErrorKind::Conflict,
            ErrorCode::UnsupportedContract,
            None,
            "x-peri-swarm-expect must be `1`",
        )
    }

    pub(crate) const fn unauthorized() -> Self {
        Self::new(
            ErrorKind::Unauthorized,
            ErrorCode::Unauthorized,
            None,
            "missing or invalid deployment API key",
        )
    }

    pub(crate) const fn query_too_large() -> Self {
        Self::new(
            ErrorKind::UriTooLong,
            ErrorCode::QueryTooLarge,
            None,
            "request target must be at most 16 KiB",
        )
    }

    pub(crate) const fn body_too_large() -> Self {
        Self::new(
            ErrorKind::PayloadTooLarge,
            ErrorCode::BodyTooLarge,
            None,
            "request body must be at most 256 KiB",
        )
    }

    pub(crate) const fn unsupported_media_type() -> Self {
        Self::new(
            ErrorKind::UnsupportedMediaType,
            ErrorCode::UnsupportedMediaType,
            Some("content-type"),
            "content-type must be application/json",
        )
    }

    pub(crate) const fn method_not_allowed() -> Self {
        Self::new(
            ErrorKind::MethodNotAllowed,
            ErrorCode::MethodNotAllowed,
            None,
            "method not allowed",
        )
    }

    pub(crate) const fn unsupported_credential_auth() -> Self {
        Self::new(
            ErrorKind::Unprocessable,
            ErrorCode::UnsupportedCredentialAuth,
            Some("auth.type"),
            "credential auth type is not implemented by this deployment",
        )
    }

    /// Vault 领域错误 → 固定投影。驱动/密码库原文不进入错误链。
    pub(crate) const fn from_vault(error: VaultError) -> Self {
        match error {
            VaultError::Invalid(field) => Self::invalid_input(field),
            VaultError::UnknownVault => Self::new(
                ErrorKind::NotFound,
                ErrorCode::UnknownVault,
                Some("vault_id"),
                "unknown vault",
            ),
            VaultError::UnknownCredential => Self::new(
                ErrorKind::NotFound,
                ErrorCode::UnknownCredential,
                Some("credential_id"),
                "unknown vault credential",
            ),
            VaultError::UnknownSession => Self::new(
                ErrorKind::NotFound,
                ErrorCode::UnknownSession,
                None,
                "unknown vault session",
            ),
            VaultError::Conflict => Self::new(
                ErrorKind::Conflict,
                ErrorCode::IdentityConflict,
                None,
                "vault storage identity conflict",
            ),
            VaultError::Quota => Self::new(
                ErrorKind::Conflict,
                ErrorCode::VaultQuotaExceeded,
                None,
                "vault quota exceeded",
            ),
            VaultError::Disabled => Self::new(
                ErrorKind::Unavailable,
                ErrorCode::VaultsDisabled,
                None,
                "vaults are disabled on this deployment",
            ),
            VaultError::KeyUnavailable => Self::new(
                ErrorKind::Unavailable,
                ErrorCode::VaultKeyUnavailable,
                None,
                "vault key is unavailable",
            ),
            VaultError::CredentialUnavailable => Self::new(
                ErrorKind::Unavailable,
                ErrorCode::VaultCredentialUnavailable,
                None,
                "vault credential is unavailable",
            ),
            VaultError::SnapshotUnavailable | VaultError::PreflightChanged => Self::new(
                ErrorKind::Unavailable,
                ErrorCode::VaultSnapshotUnavailable,
                None,
                "vault snapshot is unavailable",
            ),
            VaultError::Unavailable | VaultError::CommitUnknown => Self::new(
                ErrorKind::Unavailable,
                ErrorCode::VaultStorageUnavailable,
                None,
                "vault storage is unavailable",
            ),
        }
    }
}

impl IntoResponse for VaultApiError {
    fn into_response(self) -> Response {
        let kind = error_type(self.kind);
        let body = VaultErrorEnvelope {
            error: VaultErrorBody {
                kind,
                param: self.param,
                code: self.code.as_str(),
                message: self.message,
                details: serde_json::json!({}),
            },
        };
        (status_for(self.kind), Json(body)).into_response()
    }
}

pub(crate) fn from_vault_body_rejection(rejection: BytesRejection) -> VaultApiError {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return VaultApiError::body_too_large();
    }
    VaultApiError::invalid_body()
}
