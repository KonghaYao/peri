//! Host OAuth subscription and independently negotiated safe/extension delivery.

use std::sync::Arc;

use super::{task_scope, AcpServerConfig};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct OAuthDeliveryPolicy {
    pub(super) safe: bool,
    pub(super) extension: bool,
}

pub(super) fn oauth_delivery_policy(caps: &peri_acp_types::PeriCaps) -> OAuthDeliveryPolicy {
    OAuthDeliveryPolicy {
        safe: caps.oauth,
        extension: caps.agent_event,
    }
}

async fn send_safe_oauth_event(
    transport: &Arc<dyn crate::transport::AcpTransport>,
    session_id: &str,
    notification: Result<
        crate::event::oauth::OAuthWireNotification,
        crate::event::oauth::OAuthWireError,
    >,
) {
    match notification {
        Ok(notification) => {
            if let Err(error) = transport
                .send_notification(
                    "peri/oauth",
                    scoped_params(notification.into_params(), session_id),
                )
                .await
            {
                tracing::debug!(error = %error, "safe OAuth notification send failed");
            }
        }
        Err(error) => tracing::warn!(
            error = %error,
            "OAuth notification rejected by safe wire boundary"
        ),
    }
}

async fn send_extension_oauth_event(
    transport: &Arc<dyn crate::transport::AcpTransport>,
    session_id: &str,
    event: crate::event::AcpEvent,
) {
    let payload = match event.into_notification(session_id) {
        Ok(json) => json,
        Err(error) => {
            tracing::error!(error = %error, "extension OAuth event serialize failed");
            return;
        }
    };
    if let Err(error) = transport
        .send_notification("peri/agent_event", payload)
        .await
    {
        tracing::debug!(error = %error, "extension OAuth notification send failed");
    }
}

pub(super) fn spawn_oauth_consumer(
    oauth_event_rx: Option<
        tokio::sync::mpsc::UnboundedReceiver<crate::event::oauth::HostOAuthEvent>,
    >,
    transport: &Arc<dyn crate::transport::AcpTransport>,
    cfg: &AcpServerConfig,
    connection: &Arc<tokio::sync::Mutex<super::connection::ConnectionContext>>,
) {
    if let Some(mut rx) = oauth_event_rx {
        let oauth_transport = Arc::clone(transport);
        let connection = Arc::clone(connection);
        let oauth_sessions = cfg.session_manager.clone();
        let shutdown = cfg.host_task_spawner.shutdown_token();
        let _ = cfg.host_task_spawner.spawn(
            task_scope::HostTaskOwnerKind::Host,
            task_scope::HostTaskKind::OAuthConsumer,
            async move {
                loop {
                    let event = tokio::select! {
                        _ = shutdown.cancelled() => break,
                        event = rx.recv() => match event { Some(event) => event, None => break },
                    };
                    let caps = connection.lock().await.admission_caps();
                    let policy = oauth_delivery_policy(&caps);
                    let (session_id, event) = match event {
                        crate::event::oauth::HostOAuthEvent::Session { session_id, event } => {
                            (session_id, *event)
                        }
                        event => (String::new(), event),
                    };
                    if !session_id.is_empty() && oauth_sessions.get_session(&session_id).is_none() {
                        continue;
                    }
                    deliver_oauth_event(event, policy, &oauth_transport, &session_id).await;
                }
            },
        );
    }
}

async fn deliver_oauth_event(
    event: crate::event::oauth::HostOAuthEvent,
    policy: OAuthDeliveryPolicy,
    oauth_transport: &Arc<dyn crate::transport::AcpTransport>,
    session_id: &str,
) {
    match event {
        crate::event::oauth::HostOAuthEvent::Session { .. } => {}
        crate::event::oauth::HostOAuthEvent::AuthorizationNeeded {
            flow_id,
            server_name,
            authorization_url,
        } => {
            if policy.safe {
                match crate::event::oauth::OAuthWireNotification::authorization_needed(
                    flow_id.clone(),
                    server_name.clone(),
                    authorization_url.clone(),
                ) {
                    Ok(notification) => {
                        let _ = oauth_transport
                            .send_notification(
                                "peri/oauth",
                                scoped_params(notification.into_params(), session_id),
                            )
                            .await;
                    }
                    Err(error) => tracing::warn!(
                        error = %error,
                        "OAuth notification rejected by safe wire boundary"
                    ),
                }
            }
            if policy.extension {
                send_extension_oauth_event(
                    oauth_transport,
                    session_id,
                    crate::event::AcpEvent::OauthNeeded {
                        server_name,
                        auth_url: authorization_url,
                    },
                )
                .await;
            }
        }
        crate::event::oauth::HostOAuthEvent::Completed {
            flow_id,
            server_name,
        } => {
            if policy.safe {
                send_safe_oauth_event(
                    oauth_transport,
                    session_id,
                    crate::event::oauth::OAuthWireNotification::terminal(
                        flow_id,
                        server_name.clone(),
                        crate::event::oauth::OAuthWireStatus::Completed,
                    ),
                )
                .await;
            }
            if policy.extension {
                send_extension_oauth_event(
                    oauth_transport,
                    session_id,
                    crate::event::AcpEvent::OauthCompleted { server_name },
                )
                .await;
            }
        }
        crate::event::oauth::HostOAuthEvent::Failed {
            flow_id,
            server_name,
            failure_class,
            legacy_error,
        } => {
            if policy.safe {
                send_safe_oauth_event(
                    oauth_transport,
                    session_id,
                    crate::event::oauth::OAuthWireNotification::failed(
                        flow_id,
                        server_name.clone(),
                        failure_class,
                        legacy_error.clone(),
                    ),
                )
                .await;
            }
            if policy.extension {
                send_extension_oauth_event(
                    oauth_transport,
                    session_id,
                    crate::event::AcpEvent::OauthFailed {
                        server_name,
                        error: legacy_error,
                    },
                )
                .await;
            }
        }
        crate::event::oauth::HostOAuthEvent::Cancelled {
            flow_id,
            server_name,
        } => {
            if policy.safe {
                send_safe_oauth_event(
                    oauth_transport,
                    session_id,
                    crate::event::oauth::OAuthWireNotification::terminal(
                        flow_id,
                        server_name.clone(),
                        crate::event::oauth::OAuthWireStatus::Cancelled,
                    ),
                )
                .await;
            }
            if policy.extension {
                send_extension_oauth_event(
                    oauth_transport,
                    session_id,
                    crate::event::AcpEvent::OauthFailed {
                        server_name,
                        error: "OAuth authorization cancelled".to_string(),
                    },
                )
                .await;
            }
        }
        crate::event::oauth::HostOAuthEvent::Restored {
            flow_id,
            server_name,
        } => {
            if policy.safe {
                send_safe_oauth_event(
                    oauth_transport,
                    session_id,
                    crate::event::oauth::OAuthWireNotification::terminal(
                        flow_id,
                        server_name.clone(),
                        crate::event::oauth::OAuthWireStatus::Restored,
                    ),
                )
                .await;
            }
            if policy.extension {
                send_extension_oauth_event(
                    oauth_transport,
                    session_id,
                    crate::event::AcpEvent::OauthRestored { server_name },
                )
                .await;
            }
        }
    }
}

fn scoped_params(mut params: serde_json::Value, session_id: &str) -> serde_json::Value {
    if !session_id.is_empty() {
        params["sessionId"] = serde_json::Value::String(session_id.to_owned());
    }
    params
}
