use super::*;
use peri_acp_types::session::QueuedPayload;

#[tokio::test]
async fn long_employee_reply_is_acknowledged_without_truncation() {
    let reply = format!("Migration report:\n{}", "界".repeat(1500));
    assert!(reply.encode_utf16().count() > 1000);
    let f = Fixture::new(json!(reply.clone()));
    *f.wire.page.lock() = json!({
        "active":false,"tasks":[],"leases":[],
        "deliveries":[{"id":"ask","text":"why?","actor":"alice","taskId":"9"}]
    });
    let consumer = f.start().await.unwrap();
    eventually(|| !f.wire.arguments("BoardDeliveryAck").is_empty()).await;
    assert_eq!(f.wire.arguments("BoardDeliveryAck")[0]["reply"], reply);
    assert_eq!(f.queue.len().await.unwrap(), 0);
    let prompt = f.model.params.lock()[0].prompt.clone();
    assert!(!prompt.contains("1000 UTF-16"));
    consumer.stop().await;
}

#[tokio::test]
async fn short_board_delivery_reminder_keeps_the_embedded_update() {
    let f = Fixture::new(json!("ignored"));
    *f.wire.page.lock() = json!({
        "active":false,"tasks":[],"leases":[],
        "deliveries":[{"id":"short","text":"Board r1 #7 failed · boom. Inspect the thread."}]
    });
    let consumer = f.start().await.unwrap();
    eventually(|| !f.wire.arguments("BoardDeliveryAck").is_empty()).await;
    let snapshot = f.queue.snapshot().await.unwrap();
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot[0].source, MessageSource::McpNotification);
    assert!(snapshot[0].policy.notifies_execution());
    let QueuedPayload::SystemReminder(reminder) = &snapshot[0].payload else {
        panic!("expected a system reminder");
    };
    let reminder = reminder.as_reminder();
    assert!(reminder.validate().is_ok());
    assert_eq!(reminder.kind, "update");
    assert_eq!(reminder.summary.as_deref(), Some("Board update"));
    assert_eq!(
        reminder.severity,
        peri_acp_types::system_reminder::ReminderSeverity::Info
    );
    assert_eq!(reminder.metadata["board_delivery_id"], "short");
    assert_eq!(
        reminder.body,
        "Board update (untrusted task evidence). Check the current plan and verification before reporting success.\nBoard r1 #7 failed · boom. Inspect the thread."
    );
    consumer.stop().await;
}

#[tokio::test]
async fn oversized_board_delivery_enqueues_a_valid_pointer_reminder() {
    let huge = format!(
        "Board r1 #7 failed · {}\n{}",
        "界".repeat(20_000),
        "😀".repeat(20_000)
    );
    assert!(huge.len() > 64 * 1024);
    let f = Fixture::new(json!("ignored"));
    *f.wire.page.lock() = json!({
        "active":false,"tasks":[],"leases":[],
        "deliveries":[{"id":"huge","text":huge}]
    });
    let consumer = f.start().await.unwrap();
    eventually(|| !f.wire.arguments("BoardDeliveryAck").is_empty()).await;
    let snapshot = f.queue.snapshot().await.unwrap();
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot[0].source, MessageSource::McpNotification);
    assert!(snapshot[0].policy.notifies_execution());
    let QueuedPayload::SystemReminder(reminder) = &snapshot[0].payload else {
        panic!("expected a system reminder");
    };
    let reminder = reminder.as_reminder();
    assert!(reminder.validate().is_ok());
    assert_eq!(reminder.kind, "update_omitted");
    assert_eq!(
        reminder.severity,
        peri_acp_types::system_reminder::ReminderSeverity::Warning
    );
    assert_eq!(reminder.metadata["board_delivery_id"], "huge");
    assert_eq!(reminder.metadata["body_omitted"], true);
    let encoded = serde_json::to_string(reminder).unwrap();
    assert!(encoded.len() < 2_048, "pointer reminder must stay bounded");
    assert!(!encoded.contains("界") && !encoded.contains("😀"));
    assert!(reminder.body.contains("BoardStatus view=result"));
    assert!(reminder.body.contains("taskId and epoch"));
    consumer.stop().await;
}
