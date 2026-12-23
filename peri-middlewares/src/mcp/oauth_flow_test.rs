//! Tests for oauth_flow

use super::OAuthConfig;
use super::{
    oneshot, Arc, OAuthCallbackResult, OAuthFailureKind, OAuthFlowError, OAuthFlowEvent,
    OAuthFlowManager,
};

use crate::mcp::auth_store::static_credential_key;
use peri_acp_types::oauth_credentials::{OAuthCredentialPort, OAuthCredentialResult};
use rmcp::transport::auth::StoredCredentials;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Default)]
struct MemoryOAuthCredentialPort {
    records: parking_lot::Mutex<std::collections::HashMap<String, String>>,
}

#[async_trait::async_trait]
impl OAuthCredentialPort for MemoryOAuthCredentialPort {
    async fn load(&self, key: &str) -> OAuthCredentialResult<Option<String>> {
        Ok(self.records.lock().get(key).cloned())
    }

    async fn save(&self, key: &str, credentials: &str) -> OAuthCredentialResult<()> {
        self.records
            .lock()
            .insert(key.to_string(), credentials.to_string());
        Ok(())
    }

    async fn clear(&self, key: &str) -> OAuthCredentialResult<()> {
        self.records.lock().remove(key);
        Ok(())
    }

    async fn clear_all(&self) -> OAuthCredentialResult<()> {
        self.records.lock().clear();
        Ok(())
    }

    async fn list(&self) -> OAuthCredentialResult<Vec<String>> {
        Ok(self.records.lock().keys().cloned().collect())
    }
}

fn memory_client() -> crate::mcp::auth_store::OAuthCredentialClient {
    crate::mcp::auth_store::OAuthCredentialClient::try_new(std::sync::Arc::new(
        MemoryOAuthCredentialPort::default(),
    ))
    .unwrap()
}

#[test]
fn test_oauth_flow_error_display() {
    let err = OAuthFlowError::Cancelled;
    assert!(err.to_string().contains("取消"));
}

#[test]
fn test_oauth_flow_event_types() {
    let event1 = OAuthFlowEvent::AuthorizationNeeded {
        flow_id: "flow-1".to_string(),
        server_name: "srv".to_string(),
        authorization_url: "http://example.com".to_string(),
        callback_tx: oneshot::channel().0,
    };
    if let OAuthFlowEvent::AuthorizationNeeded { server_name, .. } = event1 {
        assert_eq!(server_name, "srv");
    }

    let event2 = OAuthFlowEvent::AuthorizationCompleted {
        flow_id: "flow-1".to_string(),
        server_name: "srv".to_string(),
    };
    if let OAuthFlowEvent::AuthorizationCompleted { server_name, .. } = event2 {
        assert_eq!(server_name, "srv");
    }

    let event3 = OAuthFlowEvent::AuthorizationFailed {
        flow_id: "flow-1".to_string(),
        server_name: "srv".to_string(),
        failure_kind: OAuthFailureKind::ProviderRejected,
        error: "fail".to_string(),
    };
    if let OAuthFlowEvent::AuthorizationFailed { error, .. } = event3 {
        assert_eq!(error, "fail");
    }
}

#[test]
fn test_oauth_callback_result_fields() {
    let result = OAuthCallbackResult {
        code: "abc".to_string(),
        state: "xyz".to_string(),
    };
    assert_eq!(result.code, "abc");
    assert_eq!(result.state, "xyz");
}

#[tokio::test]
async fn test_oauth_flow_manager_new() {
    let store = memory_client();
    let manager = OAuthFlowManager::new(store, |_| {});
    assert!(!manager.is_authorized("nonexistent"));
}

#[tokio::test]
async fn test_oauth_flow_manager_is_authorized_empty() {
    let store = memory_client();
    let manager = OAuthFlowManager::new(store, |_| {});
    assert!(!manager.is_authorized("any-server"));
}

#[tokio::test]
async fn test_oauth_flow_manager_emit_event() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_clone = counter.clone();

    let store = memory_client();
    let manager = OAuthFlowManager::new(store, move |_| {
        counter_clone.fetch_add(1, Ordering::SeqCst);
    });

    manager.emit_event(OAuthFlowEvent::AuthorizationCompleted {
        flow_id: "flow-1".to_string(),
        server_name: "test".to_string(),
    });
    assert_eq!(counter.load(Ordering::SeqCst), 1);
}

fn stored_credentials(client_id: &str, issuer: Option<&str>) -> StoredCredentials {
    serde_json::from_value(serde_json::json!({
        "client_id": client_id,
        "token_response": {
            "access_token": "synthetic-access-token",
            "token_type": "Bearer",
            "expires_in": 3600
        },
        "granted_scopes": [],
        "token_received_at": 1,
        "issuer": issuer
    }))
    .expect("stored credentials fixture")
}

async fn oauth_metadata_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let body = format!(
        "{{\"issuer\":\"{issuer}\",\"authorization_endpoint\":\"{issuer}/authorize\",\"token_endpoint\":\"{issuer}/token\",\"registration_endpoint\":\"{issuer}/register\"}}"
    );
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mut request = [0_u8; 4096];
            let read = socket.read(&mut request).await.unwrap_or(0);
            let path = String::from_utf8_lossy(&request[..read])
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("")
                .to_string();
            let (status, payload) = if path == "/.well-known/oauth-authorization-server" {
                ("200 OK", body.as_str())
            } else {
                ("404 Not Found", "")
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    (issuer, task)
}

fn event_label(event: OAuthFlowEvent) -> &'static str {
    match event {
        OAuthFlowEvent::AuthorizationNeeded { .. } => "needed",
        OAuthFlowEvent::AuthorizationCompleted { .. } => "completed",
        OAuthFlowEvent::AuthorizationFailed { .. } => "failed",
        OAuthFlowEvent::AuthorizationCancelled { .. } => "cancelled",
        OAuthFlowEvent::AuthorizationRestored { .. } => "restored",
    }
}

#[tokio::test]
async fn stored_credentials_recorded_for_issuer_restore_without_browser() {
    let oauth = OAuthConfig::default();
    let (issuer, server_task) = oauth_metadata_server().await;
    let url = format!("{issuer}/mcp");
    let key = static_credential_key("server", &url, &oauth);
    let store = memory_client();
    store
        .save_server(&key, stored_credentials("client", Some(issuer.as_str())))
        .await
        .unwrap();
    let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let captured = events.clone();
    let mut manager = OAuthFlowManager::new(store.clone(), move |event| {
        captured.lock().push(event_label(event));
    });

    manager
        .restore_oauth_flow_with_id("flow", "server", &url, &oauth)
        .await
        .unwrap();

    assert_eq!(events.lock().as_slice(), ["restored"]);
    assert!(store.load_server(&key).await.unwrap().is_some());
    assert!(manager.authorization_manager("server").is_some());
    server_task.abort();
}

#[tokio::test]
async fn stored_credentials_recorded_for_token_endpoint_restore_without_browser() {
    let oauth = OAuthConfig::default();
    let (issuer, server_task) = oauth_metadata_server().await;
    let url = format!("{issuer}/mcp");
    let key = static_credential_key("server", &url, &oauth);
    let token_endpoint = format!("{issuer}/token");
    let store = memory_client();
    store
        .save_server(
            &key,
            stored_credentials("client", Some(token_endpoint.as_str())),
        )
        .await
        .unwrap();
    let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let captured = events.clone();
    let mut manager = OAuthFlowManager::new(store.clone(), move |event| {
        captured.lock().push(event_label(event));
    });

    manager
        .restore_oauth_flow_with_id("flow", "server", &url, &oauth)
        .await
        .unwrap();

    assert_eq!(events.lock().as_slice(), ["restored"]);
    assert!(store.load_server(&key).await.unwrap().is_some());
    server_task.abort();
}

#[tokio::test]
async fn stored_credentials_without_recorded_issuer_are_cleared_and_report_authorization_required()
{
    let oauth = OAuthConfig::default();
    let (issuer, server_task) = oauth_metadata_server().await;
    let url = format!("{issuer}/mcp");
    let key = static_credential_key("server", &url, &oauth);
    let store = memory_client();
    store
        .save_server(&key, stored_credentials("client", None))
        .await
        .unwrap();
    let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let captured = events.clone();
    let mut manager = OAuthFlowManager::new(store.clone(), move |event| {
        captured.lock().push(event_label(event));
    });

    let error = manager
        .restore_oauth_flow_with_id("flow", "server", &url, &oauth)
        .await
        .unwrap_err();

    assert!(matches!(error, OAuthFlowError::AuthorizationRequired));
    assert!(events.lock().is_empty());
    assert!(store.load_server(&key).await.unwrap().is_none());
    server_task.abort();
}

#[tokio::test]
async fn restore_propagates_metadata_discovery_failure() {
    let oauth = OAuthConfig::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let fixture_task = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            drop(socket);
        }
    });
    let key = static_credential_key("server", &url, &oauth);
    let store = memory_client();
    store
        .save_server(
            &key,
            stored_credentials("client", Some("http://recorded.example")),
        )
        .await
        .unwrap();
    let mut manager = OAuthFlowManager::new(store.clone(), |_| {});

    let error = manager
        .restore_oauth_flow_with_id("flow", "server", &url, &oauth)
        .await
        .unwrap_err();

    assert!(
        matches!(error, OAuthFlowError::AuthError(_)),
        "unexpected error: {error:?}"
    );
    assert!(store.load_server(&key).await.unwrap().is_some());
    fixture_task.abort();
}
