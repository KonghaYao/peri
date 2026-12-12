use std::collections::BTreeMap;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use axum::body::to_bytes;
use axum::response::IntoResponse;
use futures::StreamExt;
use serde_json::json;
use tokio::sync::broadcast;

use super::{create_response, event_stream, StreamOptions};
use crate::domain::{
    EnvironmentRef, ItemDelta, ItemKind, ItemSource, ItemView, OfficialEvent, OfficialTurn,
    SessionAgentResource, SessionState, SessionStatus, SessionView, StreamEvent, TurnStatus,
    TurnView,
};
use crate::service::{CreateSessionResult, EventSubscription};

fn item(seq: u64) -> StreamEvent {
    StreamEvent::Item(ItemView {
        id: "itim_test".to_owned(),
        seq,
        item_id: "itim_test".to_owned(),
        kind: ItemKind::Message,
        source: ItemSource::root(),
        payload: json!({ "text": format!("item {seq}") }),
        created_at: "2026-01-01T00:00:00.000000Z".to_owned(),
        truncated: false,
    })
}

fn delta(text: &str) -> StreamEvent {
    StreamEvent::Delta(ItemDelta {
        id: "itim_test".to_owned(),
        item_id: "itim_test".to_owned(),
        kind: ItemKind::Message,
        source: ItemSource::root(),
        payload: json!({
            "role": "assistant",
            "messageId": "msg-1",
            "text": text,
            "delta": true,
        }),
        created_at: "2026-01-01T00:00:00.000000Z".to_owned(),
    })
}

fn session_view(id: &str) -> SessionView {
    SessionView {
        id: id.to_owned(),
        object: "agent.session".to_owned(),
        logical_id: id.to_owned(),
        root_session_id: "0192f0c5-0000-7000-8000-000000000001".to_owned(),
        cwd: "/tmp".to_owned(),
        state: SessionState::Idle,
        status: SessionStatus::Idle,
        turn: TurnView::default(),
        last_item_seq: 0,
        created_at: 100,
        last_active_at: 101,
        agent: SessionAgentResource::root(Some("model-a".to_owned()), None),
        environment: EnvironmentRef::none(),
        sandbox: None,
        required_actions: Vec::new(),
        vault_ids: Vec::new(),
        spend_control: Default::default(),
        usage: None,
        error: None,
        metadata: BTreeMap::new(),
        prompt_cache_options: None,
    }
}

fn parse_frames(text: &str) -> Vec<(String, String)> {
    text.split("\n\n")
        .filter_map(|block| {
            let mut event = None;
            let mut data = None;
            for line in block.lines() {
                if let Some(value) = line.strip_prefix("event: ") {
                    event = Some(value.to_owned());
                } else if let Some(value) = line.strip_prefix("data: ") {
                    data = Some(value.to_owned());
                }
            }
            Some((event?, data?))
        })
        .collect()
}

async fn read_frames(body: axum::body::Body, count: usize) -> Vec<(String, String)> {
    let mut stream = body.into_data_stream();
    let mut text = String::new();
    while parse_frames(&text).len() < count {
        let chunk = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("the initial frames must arrive")
            .expect("a body chunk")
            .expect("body");
        text.push_str(&String::from_utf8_lossy(&chunk));
    }
    parse_frames(&text)
}

/// The create stream's first official frame is `agent.session.created`; the
/// custom `session` frame follows it, and the first turn's frames name the same
/// session.
#[tokio::test]
async fn create_stream_starts_with_the_official_session_frame() {
    let (sender, receiver) = broadcast::channel(8);
    let subscription = EventSubscription::new(Vec::new(), receiver, Arc::new(AtomicU64::new(0)));
    let result = CreateSessionResult {
        session: session_view("agent-01"),
        created: true,
    };
    let response = create_response(
        &result,
        subscription,
        Duration::from_secs(60),
        StreamOptions::new(None),
    );
    sender
        .send(StreamEvent::Official(OfficialEvent::turn_created(
            "agent-01",
            "turn_1",
            OfficialTurn::new("agent-01", "turn_1", TurnStatus::InProgress, 100, None),
        )))
        .expect("live turn");

    let frames = read_frames(response.into_body(), 3).await;
    assert_eq!(frames[0].0, "agent.session.created", "{frames:?}");
    let created: serde_json::Value = serde_json::from_str(&frames[0].1).expect("json");
    assert_eq!(created["type"], json!("agent.session.created"));
    assert_eq!(created["event_id"], json!("evt_agent-01_session_created"));
    assert_eq!(created["session"]["id"], json!("agent-01"));
    assert_eq!(created["session"]["status"], json!("idle"));
    assert_eq!(frames[1].0, "session", "{frames:?}");
    assert_eq!(frames[2].0, "agent.session.turn.created", "{frames:?}");
    let turn: serde_json::Value = serde_json::from_str(&frames[2].1).expect("json");
    assert_eq!(
        turn["session_id"], created["session"]["id"],
        "the first turn names the created session"
    );
}

/// An idempotent attach reuses the session; it must not claim the official
/// `agent.session.created` frame.
#[tokio::test]
async fn attach_stream_does_not_emit_session_created() {
    let (sender, receiver) = broadcast::channel(8);
    let subscription = EventSubscription::new(Vec::new(), receiver, Arc::new(AtomicU64::new(0)));
    let result = CreateSessionResult {
        session: session_view("agent-01"),
        created: false,
    };
    let response = create_response(
        &result,
        subscription,
        Duration::from_secs(60),
        StreamOptions::new(None),
    );
    sender
        .send(StreamEvent::Official(OfficialEvent::turn_created(
            "agent-01",
            "turn_1",
            OfficialTurn::new("agent-01", "turn_1", TurnStatus::InProgress, 100, None),
        )))
        .expect("live turn");

    let frames = read_frames(response.into_body(), 2).await;
    assert_eq!(frames[0].0, "session", "{frames:?}");
    let session: serde_json::Value = serde_json::from_str(&frames[0].1).expect("json");
    assert_eq!(session["created"], json!(false));
    assert_eq!(frames[1].0, "agent.session.turn.created", "{frames:?}");
    assert!(
        !frames
            .iter()
            .any(|(event, _)| event == "agent.session.created"),
        "attach must not fabricate a created frame: {frames:?}"
    );
}

/// A live delta frame arrives between two persisted items: it shares the
/// `item` event name but has no `id` and no `seq`, so it neither advances
/// `Last-Event-ID` nor displaces the rows around it.
#[tokio::test]
async fn a_delta_frame_has_no_id_and_does_not_displace_persisted_items() {
    let (sender, receiver) = broadcast::channel(8);
    let subscription = EventSubscription::new(Vec::new(), receiver, Arc::new(AtomicU64::new(0)));
    let response = axum::response::Sse::new(event_stream(
        subscription,
        Duration::from_secs(60),
        Vec::new(),
        StreamOptions::new(None),
    ))
    .into_response();
    sender.send(item(1)).expect("item 1");
    sender.send(delta("hel")).expect("delta");
    sender.send(item(2)).expect("item 2");
    drop(sender);

    let body = tokio::time::timeout(
        Duration::from_secs(5),
        to_bytes(response.into_body(), usize::MAX),
    )
    .await
    .expect("the closed channel ends the stream")
    .expect("body");
    let text = String::from_utf8_lossy(&body);

    let ids: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("id: "))
        .collect();
    assert_eq!(ids, vec!["id: 1", "id: 2"], "{text}");
    assert_eq!(
        text.matches("event: item").count(),
        3,
        "the delta keeps the `item` event name: {text}"
    );
    let delta_block = text
        .split("\n\n")
        .find(|block| block.contains("\"delta\":true"))
        .expect("delta frame");
    assert!(
        !delta_block.contains("id: "),
        "an unpersisted delta cannot be a resume cursor: {delta_block}"
    );
    assert!(
        !delta_block.contains("\"seq\""),
        "the delta payload carries no seq: {delta_block}"
    );
}

/// A subscription that fell behind lost events, possibly a turn terminal.
/// Reporting one `gap` and closing the stream is the only way an official SDK
/// can notice the interruption instead of waiting for the next heartbeat
/// forever.
#[tokio::test]
async fn a_lagged_subscription_reports_one_gap_and_ends() {
    let (sender, receiver) = broadcast::channel(1);
    for seq in 1..=3 {
        sender.send(item(seq)).expect("fill the channel");
    }
    let subscription = EventSubscription::new(Vec::new(), receiver, Arc::new(AtomicU64::new(0)));
    let response = axum::response::Sse::new(event_stream(
        subscription,
        Duration::from_secs(60),
        Vec::new(),
        StreamOptions::new(None),
    ))
    .into_response();
    let body = tokio::time::timeout(
        Duration::from_secs(5),
        to_bytes(response.into_body(), usize::MAX),
    )
    .await
    .expect("the stream must end after the gap, not hang")
    .expect("body");
    let text = String::from_utf8_lossy(&body);

    assert_eq!(
        text.matches("event: ").count(),
        1,
        "exactly the gap frame is delivered: {text}"
    );
    assert!(text.contains("event: gap"), "{text}");
    assert!(
        text.contains("\"fromSeq\":1,\"toSeq\":2,\"reason\":\"lag\""),
        "the gap names the dropped range and why the stream ended: {text}"
    );
}

/// An unknown inner frame (a newer actor's event family, or one this build
/// cannot decode) is re-emitted with its original name, id and payload, and the
/// stream keeps going: nothing is silently dropped on the way to the client.
#[tokio::test]
async fn an_unknown_inner_frame_reaches_the_public_stream_verbatim() {
    let (sender, receiver) = broadcast::channel(8);
    let subscription = EventSubscription::new(
        vec![StreamEvent::Raw(crate::domain::RawFrame {
            event: "agent.session.future".to_owned(),
            id: Some(7),
            data: "{\"type\":\"agent.session.future\",\"n\":1}".to_owned(),
        })],
        receiver,
        Arc::new(AtomicU64::new(0)),
    );
    let response = axum::response::Sse::new(event_stream(
        subscription,
        Duration::from_secs(60),
        Vec::new(),
        StreamOptions::new(None),
    ))
    .into_response();
    sender.send(item(1)).expect("a later persisted row");
    drop(sender);

    let body = tokio::time::timeout(
        Duration::from_secs(5),
        to_bytes(response.into_body(), usize::MAX),
    )
    .await
    .expect("the closed channel ends the stream")
    .expect("body");
    let text = String::from_utf8_lossy(&body);
    let first = text.split("\n\n").next().expect("first frame");
    assert!(first.contains("event: agent.session.future"), "{text}");
    assert!(
        first.contains("data: {\"type\":\"agent.session.future\",\"n\":1}"),
        "the raw payload is unchanged: {text}"
    );
    assert!(
        first.contains("id: 7"),
        "the raw frame keeps its SSE id: {text}"
    );
    assert!(
        text.contains("data: {\"id\":\"itim_test\",\"seq\":1"),
        "the persisted item after it is still delivered: {text}"
    );
}

#[test]
fn the_official_session_frame_reuses_the_session_agent_projection() {
    let mut tool = crate::domain::McpToolSpec::new(
        "deepwiki",
        "https://user:secret@mcp.example.test/mcp?token=secret#fragment",
    );
    tool.headers = vec![crate::domain::McpHeader {
        name: "Authorization".to_owned(),
        value: "Bearer secret".to_owned(),
    }];
    tool.allowed_tools = Some(json!(["search"]));
    let mut view = session_view("agent-1");
    view.agent
        .tools
        .push(crate::domain::SessionAgentToolResource::from_declaration(
            &tool,
        ));
    let official = crate::domain::OfficialSession::from_session_view(&view);
    assert_eq!(official.agent, view.agent, "one projection, not a copy");
    let value = serde_json::to_value(&official).expect("serialize");
    assert_eq!(value["agent"].as_object().expect("agent").len(), 11);
    let rendered = value.to_string();
    assert!(!rendered.contains("Bearer"), "{rendered}");
    assert!(!rendered.contains("secret"), "{rendered}");
    assert_eq!(
        value["agent"]["tools"][0]["transport"],
        json!({"type": "http", "server_url": "https://mcp.example.test/mcp"})
    );
}
