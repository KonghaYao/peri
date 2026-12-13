use super::AcpEventData;
use super::CancellationToken;
use super::ReplayAtomsGuard;
use super::acp_events;
use super::atoms;
use super::mpsc;
use super::serial;

use crate::acp_client::AcpTuiClient;

use crate::kit::acp_notifier::spawn_kit_notifier;
use crate::kit::tui_render_unit::TuiRenderUnit;
use peri_acp::transport::AcpTransport;
use peri_acp::transport::types::IncomingMessage;
use serde_json::json;
use std::time::Duration;

async fn cancel_streaming_output(chunk_kinds: &[&str]) {
    let _restore = ReplayAtomsGuard::new();
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notifications, notification_rx) = AcpTuiClient::new(transport);
    client.force_stable_for_test("s1", false);
    client.spawn_pump(notifications);
    let shutdown = CancellationToken::new();
    let (bridge_tx, mut bridge_rx) = mpsc::channel(crate::kit::acp_bridge::BRIDGE_QUEUE_CAPACITY);
    let notifier = spawn_kit_notifier(
        notification_rx,
        crate::kit::acp_notifier::BridgeSink::direct(bridge_tx),
        shutdown.clone(),
    );
    let mut state = super::scheduler_state();

    server
        .send_notification(
            "session/update",
            json!({
                "sessionId":"s1",
                "update":{"sessionUpdate":"state_update","state":"running"},
                "_meta":{"peri.requestId":"streaming-1","peri.generation":"generation-1","peri.runKind":"execution"},
            }),
        )
        .await
        .expect("cancel streaming output: fixture task and request must complete successfully");
    let started = tokio::time::timeout(Duration::from_secs(2), bridge_rx.recv())
        .await
        .expect("cancel streaming output: fixture task and request must complete successfully")
        .expect("cancel streaming output: fixture task and request must complete successfully");
    acp_events::dispatch_for_bridge(&mut state, &started.event);
    assert_eq!(state.current_request_id.as_deref(), Some("streaming-1"));
    assert!(atoms::ACP_STATE.state().read().is_loading);

    for chunk_kind in chunk_kinds {
        server
            .send_notification(
                "session/update",
                json!({"sessionId":"s1", "update":{
                    "sessionUpdate":chunk_kind,
                    "content":{"type":"text", "text":"partial streamed output"},
                }}),
            )
            .await
            .expect("cancel streaming output: fixture task and request must complete successfully");
        let chunk = tokio::time::timeout(Duration::from_secs(2), bridge_rx.recv())
            .await
            .expect("cancel streaming output: fixture task and request must complete successfully")
            .expect("cancel streaming output: fixture task and request must complete successfully");
        acp_events::dispatch_for_bridge(&mut state, &chunk.event);
    }
    assert!(!state.current_turn.is_empty());

    client
        .cancel()
        .await
        .expect("cancel streaming output: fixture task and request must complete successfully");
    assert!(
        matches!(server.recv().await, Some(IncomingMessage::Notification {
        method, params,
    }) if method == "session/cancel" && params["sessionId"] == "s1")
    );
    assert!(
        atoms::ACP_STATE.state().read().is_loading,
        "notification delivery is not a terminal result"
    );
    server
        .send_notification(
            "session/update",
            json!({
                "sessionId":"s1",
                "update":{"sessionUpdate":"state_update","state":"idle","stopReason":"cancelled"},
                "_meta":{"peri.requestId":"streaming-1"}
            }),
        )
        .await
        .expect("cancel streaming output: fixture task and request must complete successfully");
    let terminal = tokio::time::timeout(Duration::from_millis(200), bridge_rx.recv()).await;
    shutdown.cancel();
    notifier
        .await
        .expect("cancel streaming output: fixture task and request must complete successfully");
    client.close();
    let terminal = terminal
        .expect("cancelled streaming request must forward its terminal notification")
        .expect(
            "cancel streaming output: the fixture operation must finish without an inner failure",
        );
    assert!(
        matches!(&terminal.event, AcpEventData::TurnInterrupted { request_id, .. }
        if request_id.as_deref() == Some("streaming-1"))
    );
    acp_events::dispatch_for_bridge(&mut state, &terminal.event);
    assert!(!atoms::ACP_STATE.state().read().is_loading);
    assert!(state.current_turn.is_empty());
    for chunk_kind in chunk_kinds {
        assert!(
            state.committed.iter().any(|unit| {
                let TuiRenderUnit::TuiAssistantBubble(bubble) = unit else {
                    return false;
                };
                if *chunk_kind == "agent_message_chunk" {
                    bubble.text == "partial streamed output" && bubble.started_at.is_none()
                } else {
                    bubble.reasoning.as_ref().is_some_and(|reasoning| {
                        reasoning.text == "partial streamed output" && !reasoning.is_running
                    })
                }
            }),
            "cancelled output must remain visible with its streaming animation stopped"
        );
    }
}

#[tokio::test]
#[serial]
async fn cancel_streaming_thinking_forwards_terminal_and_clears_loading() {
    cancel_streaming_output(&["agent_thought_chunk"]).await;
}

#[tokio::test]
#[serial]
async fn cancel_streaming_text_forwards_terminal_and_clears_loading() {
    cancel_streaming_output(&["agent_message_chunk"]).await;
}

#[tokio::test]
#[serial]
async fn cancel_streaming_thinking_then_text_preserves_both_and_clears_loading() {
    cancel_streaming_output(&["agent_thought_chunk", "agent_message_chunk"]).await;
}
