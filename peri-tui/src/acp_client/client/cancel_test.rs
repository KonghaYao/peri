use super::{AcpTuiClient, json};

use crate::acp_client::AcpNotification;
use peri_acp::transport::AcpTransport;
use peri_acp::transport::types::IncomingMessage;

#[tokio::test]
async fn cancel_sends_plain_notification_without_recovery_protocol() {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test("session", false);
    client.cancel().await.expect("cancel sends plain notification without recovery protocol: fixture task and request must complete successfully");
    let IncomingMessage::Notification { method, params } = server.recv().await.expect("cancel sends plain notification without recovery protocol: fixture task and request must complete successfully") else {
        panic!("expected cancellation notification");
    };
    assert_eq!(method, "session/cancel");
    assert_eq!(params, json!({"sessionId":"session"}));
    client.close();
}

#[tokio::test]
async fn cancel_without_session_is_an_error() {
    let (transport, _server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    let error = client
        .cancel()
        .await
        .expect_err("cancel without session is an error: the invalid fixture must be rejected");
    assert_eq!(error.code, -32603);
    client.close();
}

#[tokio::test]
async fn managed_cancel_preserves_matching_terminal_but_rejects_duplicate() {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notifications, mut rx) = AcpTuiClient::new(transport);
    client.force_stable_for_test("session", false);
    client
        .user_input_queue
        .store(true, std::sync::atomic::Ordering::Release);
    assert!(
        client
            .lifecycle
            .bind_user_input_generation("session", 1, "generation")
    );
    client.spawn_pump(notifications);
    server
        .send_notification(
            "session/update",
            json!({
                "sessionId":"session",
                "update":{"sessionUpdate":"state_update","state":"running"},
                "_meta":{"peri.requestId":"run","peri.generation":"generation","peri.runKind":"queued"},
            }),
        )
        .await
        .expect("managed cancel preserves matching terminal but rejects duplicate: fixture task and request must complete successfully");
    assert!(matches!(
        rx.recv().await,
        Some(AcpNotification::AgentEvent { .. })
    ));
    client.cancel().await.expect("managed cancel preserves matching terminal but rejects duplicate: fixture task and request must complete successfully");
    let Some(IncomingMessage::Notification { method, params }) = server.recv().await else {
        panic!("expected managed cancellation notification");
    };
    assert_eq!(method, "session/cancel");
    assert_eq!(
        params,
        json!({
            "sessionId":"session",
            "_meta":{"peri.generation":"generation","peri.requestId":"run"}
        })
    );
    let done = json!({
        "sessionId":"session",
        "update":{"sessionUpdate":"state_update","state":"idle","stopReason":"cancelled"},
        "_meta":{"peri.requestId":"run"}
    });
    server
        .send_notification("session/update", done.clone())
        .await
        .expect("managed cancel preserves matching terminal but rejects duplicate: fixture task and request must complete successfully");
    let terminal = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await;
    if terminal.is_err() {
        client.close();
    }
    assert!(
        matches!(terminal.expect("managed cancel preserves matching terminal but rejects duplicate: the fixture channel must exchange its expected message"), Some(AcpNotification::AgentDone { stop_reason, request_id, .. })
        if stop_reason == "cancelled" && request_id.as_deref() == Some("run"))
    );
    server
        .send_notification("session/update", done)
        .await
        .expect("managed cancel preserves matching terminal but rejects duplicate: fixture task and request must complete successfully");
    server
        .send_notification(
            "session/update",
            json!({"sessionId":"session", "update":{}}),
        )
        .await
        .expect("managed cancel preserves matching terminal but rejects duplicate: fixture task and request must complete successfully");
    assert!(
        matches!(
            tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                .await
                .expect("managed cancel preserves matching terminal but rejects duplicate: the fixture channel must exchange its expected message"),
            Some(AcpNotification::SessionUpdate { .. })
        ),
        "duplicate terminal must be dropped before the next notification"
    );
    client.close();
}
