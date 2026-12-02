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
    }
}

#[derive(Serialize)]
struct SessionVaultErrorBody<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    param: Option<&'a str>,
    #[serde(flatten)]
    error: ErrorBody<'a>,
}

pub(crate) fn session_vault_response(error: SwarmError) -> Response {
    let envelope = serde_json::json!({ "error": SessionVaultErrorBody {
        kind: vault_error_type(error.kind()),
        param: error.details().get("param").and_then(Value::as_str),
        error: ErrorBody { code: error.code().as_str(), message: error.message(), details: error.details() },
    }});
    (status_for(error.kind()), Json(envelope)).into_response()
}

fn vault_error_type(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::Unauthorized => "authentication_error",
        ErrorKind::Unavailable | ErrorKind::BadGateway => "api_error",
        _ => "invalid_request_error",
    }
}

impl IntoResponse for SwarmError {
    fn into_response(self) -> Response {
        if self.code().as_str().starts_with("vault_") || self.code() == ErrorCode::VaultsDisabled {
            return session_vault_response(self);
        }
        let body = ErrorEnvelope {
            error: ErrorBody {
                code: self.code().as_str(),
                message: self.message(),
                details: self.details(),
            },
        };
        (status_for(self.kind()), Json(body)).into_response()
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
        return SwarmError::new(ErrorKind::BadRequest, ErrorCode::UnknownField, message);
    }
    if message.contains("unknown variant") {
        return SwarmError::new(ErrorKind::BadRequest, ErrorCode::InvalidInput, message);
    }
    SwarmError::new(ErrorKind::BadRequest, ErrorCode::InvalidRequest, message)
}

/// 独立环境 create 不回显解析器可能携带的 JSON 字段名或内容。
pub(crate) fn from_environment_create_rejection(rejection: JsonRejection) -> SwarmError {
    match rejection {
        JsonRejection::MissingJsonContentType(_) => SwarmError::new(
            ErrorKind::UnsupportedMediaType,
            ErrorCode::InvalidContentType,
            "content-type must be application/json",
        ),
        JsonRejection::BytesRejection(error) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            from_bytes_rejection(error)
        }
        _ => SwarmError::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidRequest,
            "invalid environment create body",
        ),
    }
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
        rejection.to_string(),
    )
}

#[must_use]
pub fn from_query_rejection(rejection: QueryRejection) -> SwarmError {
    SwarmError::new(
        ErrorKind::BadRequest,
        ErrorCode::InvalidQuery,
        rejection.body_text(),
    )
}

/// Vault REST 的专用错误投影（设计稿 §1.3）。
///
/// 与旧信封不同，Vault 响应带 `type` 与 `param`。所有文字、字段路径与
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
        let kind = vault_error_type(self.kind);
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
