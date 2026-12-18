use std::collections::HashSet;

use peri_acp_types::session::{MessageKind, MessageSource, QueuedPayload};
use peri_acp_types::system_reminder::{ReminderCategory, ReminderDelivery, ReminderSeverity};

use super::*;
use crate::agent::profile::StopReminder;
use crate::messages::BaseMessage;
use crate::middleware::state::MiddlewareState;
use crate::session::MessageQueue;

struct TestState {
    queue: MessageQueue,
    messages: Vec<BaseMessage>,
}

impl MiddlewareState for TestState {
    fn cwd(&self) -> &str {
        ""
    }
    fn messages(&self) -> &[BaseMessage] {
        &self.messages
    }
    fn add_message(&mut self, _: BaseMessage) {}
    fn replace_message(&mut self, _: BaseMessage) -> bool {
        false
    }
    fn current_step(&self) -> usize {
        0
    }
    fn push_recall(&mut self, _: String) {}
    fn drain_recall(&mut self) -> Vec<String> {
        vec![]
    }
    fn v2_queue(&self) -> &MessageQueue {
        &self.queue
    }
}

fn middleware() -> StopAfterToolMiddleware {
    StopAfterToolMiddleware::new(
        HashSet::from(["BoardSubmit".to_string()]),
        StopReminder::default(),
    )
}

fn batch(name: &str, is_error: bool) -> Vec<(ToolCall, ToolResult)> {
    let call = ToolCall::new("call-1", name, serde_json::json!({}));
    let result = if is_error {
        ToolResult::error("call-1", name, "failed")
    } else {
        ToolResult::success("call-1", name, "{}")
    };
    vec![(call, result)]
}

#[tokio::test]
async fn successful_protocol_tool_enqueues_stop_intent() {
    let queue = MessageQueue::new();
    let mut state = TestState {
        queue: queue.clone(),
        messages: Vec::new(),
    };
    middleware()
        .after_tools_batch(&mut state, &batch("BoardSubmit", false))
        .await
        .expect("hook must succeed");
    let messages = queue.snapshot_sync();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].kind, MessageKind::Info);
    assert_eq!(messages[0].source, MessageSource::HookStopIntent);
    let QueuedPayload::SystemReminder(trusted) = &messages[0].payload else {
        panic!("stop intent must carry a trusted reminder");
    };
    let reminder = trusted.as_reminder();
    assert_eq!(reminder.category, ReminderCategory::Lifecycle);
    assert_eq!(reminder.source.0, "board");
    assert_eq!(reminder.kind, "board_submit_stop");
    assert_eq!(reminder.body, "Board result submitted; ending this run.");
}

#[tokio::test]
async fn failed_or_unrelated_tool_does_not_stop() {
    for results in [batch("BoardSubmit", true), batch("Read", false)] {
        let queue = MessageQueue::new();
        let mut state = TestState {
            queue: queue.clone(),
            messages: Vec::new(),
        };
        middleware()
            .after_tools_batch(&mut state, &results)
            .await
            .expect("hook must succeed");
        assert_eq!(queue.len_sync(), 0);
    }
}

#[tokio::test]
async fn configured_stop_reminder_is_enqueued_verbatim() {
    let queue = MessageQueue::new();
    let mut state = TestState {
        queue: queue.clone(),
        messages: Vec::new(),
    };
    let reminder = StopReminder {
        category: ReminderCategory::Task,
        source: "host_protocol".into(),
        kind: "protocol_submit_stop".into(),
        severity: ReminderSeverity::Warning,
        delivery: ReminderDelivery::Required,
        body: "Protocol result submitted; ending this run.".into(),
        summary: Some("Protocol result submitted".into()),
        metadata: serde_json::json!({"continue": false, "custom": true}),
    };
    StopAfterToolMiddleware::new(HashSet::from(["CustomSubmit".to_string()]), reminder)
        .after_tools_batch(&mut state, &batch("CustomSubmit", false))
        .await
        .expect("hook must succeed");
    let messages = queue.snapshot_sync();
    assert_eq!(messages.len(), 1);
    let QueuedPayload::SystemReminder(trusted) = &messages[0].payload else {
        panic!("stop intent must carry a trusted reminder");
    };
    let reminder = trusted.as_reminder();
    assert_eq!(reminder.category, ReminderCategory::Task);
    assert_eq!(reminder.source.0, "host_protocol");
    assert_eq!(reminder.kind, "protocol_submit_stop");
    assert_eq!(reminder.severity, ReminderSeverity::Warning);
    assert_eq!(reminder.delivery, ReminderDelivery::Required);
    assert_eq!(reminder.body, "Protocol result submitted; ending this run.");
    assert_eq!(
        reminder.summary.as_deref(),
        Some("Protocol result submitted")
    );
    assert_eq!(
        reminder.metadata,
        serde_json::json!({"continue": false, "custom": true})
    );
}
