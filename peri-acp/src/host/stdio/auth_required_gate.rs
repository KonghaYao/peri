//! Unconfigured provider. Enforce the same v2 handshake before returning setup
//! guidance, without opening the session store or accepting any session work.

use crate::dispatch::{init, validate_initialize};
use crate::transport::types::{AcpError, IncomingMessage};
use crate::transport::AcpTransport;
use serde_json::json;

pub(super) async fn run_auth_required_gate(transport: std::sync::Arc<dyn AcpTransport>) {
    let mut initialized = false;
    let mut started = false;
    while let Some(message) = transport.recv().await {
        let IncomingMessage::Request { id, method, params } = message else {
            continue;
        };
        let result = match method.as_str() {
            "initialize" if started => Err(AcpError::new(-32600, "Connection already initialized")),
            "initialize" => validate_initialize(&params).map(|()| {
                initialized = true;
                init::initialize_response(json!({}))
            }),
            _ if !initialized => Err(AcpError::new(-32600, "ACP v2 initialize required")),
            method => {
                started = true;
                match method {
                    "session/new" | "session/resume" | "session/list" | "session/prompt"
                    | "session/close" | "session/delete" | "session/set_config_option" => {
                        Err(AcpError::new(-32000, "AUTH_REQUIRED: Peri is not configured. Run `peri --setup` and reconnect.")
                            .with_data(json!({
                                "reason":"auth_required",
                                "setupCommand":"peri --setup",
                                "hint":"Run `peri --setup` in a terminal to configure a model provider and credentials, then reconnect."
                            })))
                    }
                    _ => Err(AcpError::new(-32601, format!("Peri is not configured. Method unavailable: {method}"))),
                }
            }
        };
        if transport.send_response(id, result).await.is_err() {
            break;
        }
    }
}
