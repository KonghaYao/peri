use super::*;
use serde_json::json;

#[tokio::test]
async fn step_committed_and_attempt_suspended_cross_the_negotiated_wire() {
    let (transport, sink) = compact_test_sink();
    let attempt = peri_acp_types::identity::AttemptId::new();
    let events = [
        ExecutorEvent::StepCommitted {
            messages: Arc::new(vec![peri_acp_types::messages::BaseMessage::ai("answer")]),
            steps: 3,
        },
        ExecutorEvent::AttemptSuspended {
            attempt_id: attempt.to_string(),
            agent_id: "agent-1".into(),
        },
    ];
    // 通道声明不足以启用 schema 2 的新载荷。
    sink.caps_registry.insert(
        "unnegotiated".into(),
        PeriCaps {
            agent_event: true,
            agent_activity: true,
            ..PeriCaps::default()
        },
    );
    for event in &events {
        sink.push_event("unnegotiated", event, 0).await.unwrap();
    }
    assert!(transport.notifications.lock().unwrap().is_empty());
    sink.caps_registry
        .insert("s1".into(), PeriCaps::all_enabled());
    for event in &events {
        sink.push_event("s1", event, 0).await.unwrap();
    }
    let messages = transport.notifications.lock().unwrap();
    let mut wire = messages
        .iter()
        .filter(|(method, _)| method == "peri/agent_event")
        .map(|(_, p)| &p["event"]);
    let commit = wire.next().unwrap();
    let suspended = wire.next().unwrap();
    assert!(wire.next().is_none());
    assert_eq!(commit["type"], "step_committed");
    assert_eq!(suspended["type"], "attempt_suspended");
    assert!(
        matches!(serde_json::from_value::<AcpEvent>(commit.clone()).unwrap(), AcpEvent::StepCommitted { steps: 3, messages } if messages.len() == 1)
    );
    assert!(
        matches!(serde_json::from_value::<AcpEvent>(suspended.clone()).unwrap(), AcpEvent::AttemptSuspended { attempt_id, agent_id } if attempt_id == attempt.as_str() && agent_id == "agent-1")
    );
    for (components, value) in [
        (["turn", "committed"], &commit["value"]),
        (["turn", "suspended"], &suspended["value"]),
    ] {
        assert!(serde_json::from_value::<AcpEvent>(
            json!({"type":components.join("_"),"value":value})
        )
        .is_err());
    }
    let activity = messages
        .iter()
        .find(|(method, _)| method == "peri/agent_activity")
        .map(|(_, p)| &p["activity"])
        .unwrap();
    assert_eq!(activity["schemaVersion"], 2);
    assert_eq!(activity["kind"], "attempt");
    assert_eq!(activity["correlationId"], format!("attempt:{attempt}"));
}
