//! 执行者边界的错误投影：把 ACP、Sandbox 与队列失败映射为公开错误码。
//!
//! 上游消息一律不进入响应体（可能嵌入 provider 载荷或凭据），只保留可分类的
//! 码值、字段与原因。

use serde_json::{json, Value};

use super::super::runtime::ChildError;
use crate::domain::{ErrorCode, ErrorKind, SwarmError};
use crate::sandbox::SandboxClientError;

/// A reattach must never mint a fresh environment for an existing session.
///
/// A hosted session whose stored environment id is absent, or whose binding no
/// longer exists, is a `404`: the workspace identity is gone and silently
/// reserving a new one would move the session onto a different filesystem.
pub(super) fn environment_not_bound_error() -> SwarmError {
    SwarmError::new(
        ErrorKind::NotFound,
        ErrorCode::UnknownEnvironment,
        "the session environment is not bound in this deployment",
    )
    .with_details(json!({
        "field": "environment.environment_id",
        "reason": "not_bound",
    }))
}

/// Map a sandbox service failure to the HTTP contract without echoing
/// credentials or the service response body.
pub(super) fn sandbox_bridge_error(error: SandboxClientError) -> SwarmError {
    error.warn("reserve_session_environment", None);
    let (status, upstream_code, reason) = match error {
        SandboxClientError::Unavailable(_) => (None, None, "unreachable"),
        SandboxClientError::NotFound => {
            (Some(404), Some("sandbox_not_found".to_owned()), "not_found")
        }
        SandboxClientError::Rejected {
            status,
            code,
            message: _,
        } => (Some(status), Some(code), "rejected"),
        SandboxClientError::Invalid(_) => (None, None, "invalid_response"),
    };
    let mut details = json!({
        "operation": "sandbox_reserve",
        "reason": reason,
    });
    if let Some(status) = status {
        details["upstreamStatus"] = json!(status);
    }
    if let Some(code) = upstream_code {
        details["upstreamCode"] = json!(code);
    }
    SwarmError::upstream_unavailable("sandbox_reserve").with_details(details)
}

/// Map a child failure to the HTTP contract. Upstream messages are dropped
/// from the response body (they may embed provider payloads); the JSON-RPC code
/// is preserved.
pub(super) fn child_error(error: ChildError) -> SwarmError {
    match error {
        ChildError::Rpc { code, .. } => SwarmError::from_acp_error(code),
        ChildError::ProviderUnavailable(failure) => SwarmError::new(
            ErrorKind::BadGateway,
            ErrorCode::AgentError,
            "no LLM provider is configured for this deployment",
        )
        .with_details(failure.details().clone()),
        ChildError::Local(_) => {
            tracing::warn!("swarm ACP child failed locally");
            SwarmError::upstream_unavailable("acp_child")
        }
        ChildError::Closed => SwarmError::upstream_unavailable("acp_closed"),
    }
}

/// Queue handoff failures are always `503 queue_unavailable`; `details.operation`
/// stays the method that failed, and a missing capability is flagged in
/// `details.reason` (`capability_not_negotiated`).
///
/// The host's reply is **not** echoed: an ACP message may embed provider
/// payloads or credentials (the same policy as
/// [`SwarmError::from_acp_error`]). Only the JSON-RPC code and a classified
/// reason stay inspectable, so a client can still tell a stale generation from a
/// closed transport without reading the host log.
pub(super) fn queue_unavailable(operation: &'static str, error: ChildError) -> SwarmError {
    tracing::warn!(operation, error = %error, "swarm input handoff failed");
    match error {
        ChildError::Rpc { code: -32601, .. } => {
            // `operation` stays the method that failed; the diagnostic names the
            // missing capability so a client can tell it apart from a closed
            // transport.
            SwarmError::queue_unavailable(operation).with_details(serde_json::json!({
                "operation": operation,
                "reason": "capability_not_negotiated",
            }))
        }
        ChildError::Rpc { code, .. } => {
            SwarmError::queue_unavailable(operation).with_details(serde_json::json!({
                "operation": operation,
                "rpcCode": code,
                // The message is dropped; the code classifies the failure.
                "reason": "acp_error",
            }))
        }
        other => SwarmError::queue_unavailable(operation).with_details(
            serde_json::json!({ "operation": operation, "reason": child_reason(&other) }),
        ),
    }
}

/// Classified reason for a child failure; never the upstream text.
pub(super) fn child_reason(error: &ChildError) -> &'static str {
    match error {
        ChildError::ProviderUnavailable(_) => "provider_unavailable",
        ChildError::Local(_) => "local_error",
        ChildError::Rpc { .. } => "acp_error",
        ChildError::Closed => "closed",
    }
}

/// 503 for a cancel whose `session/cancel` never reached the host.
///
/// `cancel_turn` builds its error with the generic queue wording ("the
/// submission was not accepted"); a cancel is not a submission, and no receipt
/// was written, so the message must name the undelivered cancellation and say
/// that the same key may be retried. Details (operation/RPC code/reason) are
/// already redacted by [`queue_unavailable`].
pub(super) fn cancel_delivery_failure(error: SwarmError) -> SwarmError {
    tracing::warn!(error = %error, "swarm cancel was not delivered");
    SwarmError::cancel_not_delivered("session/cancel").with_details(error.details().clone())
}

/// 503 for a cancel replay whose `session/cancel` re-delivery failed.
///
/// The receipt already exists, so the first-delivery wording (“no receipt was
/// written”) would be false; the retry still uses the same key. Delivery
/// details (operation/RPC code/reason) stay as redacted by
/// [`queue_unavailable`].
pub(super) fn cancel_redelivery_failure(error: SwarmError) -> SwarmError {
    tracing::warn!(error = %error, "swarm cancel redelivery failed");
    let details = match error.details() {
        Value::Object(details) => {
            let mut details = details.clone();
            details.insert("receipt".to_owned(), json!("accepted"));
            Value::Object(details)
        }
        _ => json!({ "operation": "session/cancel", "receipt": "accepted" }),
    };
    SwarmError::cancel_redelivery_failed("session/cancel").with_details(details)
}
