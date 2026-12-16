use std::sync::Arc;
use std::time::Duration;

use peri_acp_types::session::{
    MessageKind, MessageQueue, MessageSource, QueuedMessage, QueuedPayload, SessionInbox,
};
use peri_acp_types::system_reminder::ReminderSeverity;
use tokio_util::sync::CancellationToken;

use super::runtime_reminder::spawn_runtime_reminders;

fn reminder_of(message: &QueuedMessage) -> &peri_acp_types::system_reminder::SystemReminder {
    match &message.payload {
        QueuedPayload::SystemReminder(reminder) => reminder.as_reminder(),
        QueuedPayload::Message(_) => panic!("expected a system reminder"),
    }
}

async fn settle() {
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn runtime_reminders_escalate_from_info_to_loop_waking_warnings() {
    let queue = MessageQueue::new();
    let inbox = SessionInbox::new(Arc::new(queue.clone())).handle();
    let cancel = CancellationToken::new();
    let guard = spawn_runtime_reminders(
        inbox,
        "bg-task".into(),
        "child-thread".into(),
        "worker".into(),
        cancel,
    );
    // Let the timer task read its start instant before advancing virtual time.
    settle().await;

    tokio::time::advance(Duration::from_secs(30 * 60)).await;
    settle().await;
    assert!(!queue.has_wake_up_sync(), "30 分钟 Info 提醒不能唤醒 loop");
    let rows = queue.drain_all_sync();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, MessageKind::Info);
    assert_eq!(rows[0].source, MessageSource::SystemInjected);
    let reminder = reminder_of(&rows[0]);
    assert_eq!(reminder.severity, ReminderSeverity::Info);
    assert_eq!(reminder.kind, "runtime_30m");
    assert!(reminder.body.contains("30 分钟"));
    assert_eq!(reminder.metadata["elapsed_minutes"].as_u64(), Some(30));
    assert_eq!(reminder.metadata["wakes_loop"].as_bool(), Some(false));
    assert_eq!(reminder.metadata["task_id"].as_str(), Some("bg-task"));
    assert_eq!(
        reminder.metadata["child_thread_id"].as_str(),
        Some("child-thread")
    );

    tokio::time::advance(Duration::from_secs(30 * 60)).await;
    settle().await;
    assert!(!queue.has_wake_up_sync(), "1 小时 Info 提醒不能唤醒 loop");
    let rows = queue.drain_all_sync();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, MessageKind::Info);
    let reminder = reminder_of(&rows[0]);
    assert_eq!(reminder.severity, ReminderSeverity::Info);
    assert_eq!(reminder.kind, "runtime_60m");
    assert!(reminder.body.contains("1 小时"));

    tokio::time::advance(Duration::from_secs(30 * 60)).await;
    settle().await;
    assert!(queue.has_wake_up_sync(), "1.5 小时 Warning 必须唤醒 loop");
    let rows = queue.drain_all_sync();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, MessageKind::Defer);
    let reminder = reminder_of(&rows[0]);
    assert_eq!(reminder.severity, ReminderSeverity::Warning);
    assert_eq!(reminder.kind, "runtime_90m");
    assert!(reminder.body.contains("1.5 小时"));
    assert_eq!(reminder.metadata["elapsed_minutes"].as_u64(), Some(90));
    assert_eq!(reminder.metadata["wakes_loop"].as_bool(), Some(true));

    tokio::time::advance(Duration::from_secs(30 * 60)).await;
    settle().await;
    assert!(queue.has_wake_up_sync(), "2 小时 Warning 必须唤醒 loop");
    let rows = queue.drain_all_sync();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, MessageKind::Defer);
    let reminder = reminder_of(&rows[0]);
    assert_eq!(reminder.severity, ReminderSeverity::Warning);
    assert_eq!(reminder.kind, "runtime_120m");
    assert!(reminder.body.contains("2 小时"));

    // The four thresholds are one-shot; no reminders after two hours.
    tokio::time::advance(Duration::from_secs(120 * 60)).await;
    settle().await;
    assert!(queue.drain_all_sync().is_empty());
    drop(guard);
}

#[tokio::test(start_paused = true)]
async fn runtime_reminders_stop_when_cancelled_or_guarded() {
    let queue = MessageQueue::new();
    let inbox = SessionInbox::new(Arc::new(queue.clone())).handle();
    let cancel = CancellationToken::new();
    let _guard = spawn_runtime_reminders(
        inbox,
        "bg-task".into(),
        "child-thread".into(),
        "worker".into(),
        cancel.clone(),
    );
    settle().await;
    tokio::time::advance(Duration::from_secs(29 * 60)).await;
    cancel.cancel();
    tokio::time::advance(Duration::from_secs(60 * 60)).await;
    settle().await;
    assert!(queue.drain_all_sync().is_empty());

    let queue = MessageQueue::new();
    let inbox = SessionInbox::new(Arc::new(queue.clone())).handle();
    let guard = spawn_runtime_reminders(
        inbox,
        "bg-task".into(),
        "child-thread".into(),
        "worker".into(),
        CancellationToken::new(),
    );
    settle().await;
    drop(guard);
    tokio::time::advance(Duration::from_secs(60 * 60)).await;
    settle().await;
    assert!(queue.drain_all_sync().is_empty());
}
