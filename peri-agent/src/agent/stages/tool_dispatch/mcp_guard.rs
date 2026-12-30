//! A passive recovery notice for authorized MCP dispatches. It carries neither
//! executable arguments nor results. Only the assistant exchange proves settlement.
use anyhow::{ensure, Context, Result};
use peri_acp_types::session::{
    MessageKind, MessageQueue, MessageSource, MqEnqueueDisposition, MqEntry, MqReceiveDisposition,
    MqReceiveItem, QueuedMessage,
};
use peri_acp_types::store::PersistedPayload;
use peri_acp_types::system_reminder::{
    ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
    ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
};

use crate::messages::MessageId;

const KIND: &str = "mcp_dispatch_guard";
const SOURCE: &str = "peri_rcra";

fn delivery_id(assistant: MessageId) -> MessageId {
    uuid::Uuid::new_v5(&assistant.as_uuid(), KIND.as_bytes()).into()
}

/// Reserve one stable identity for the approved batch before polling any MCP future.
pub(super) async fn reserve(
    queue: &MessageQueue,
    assistant: MessageId,
    calls: Vec<(&str, &str, &str)>,
) -> Result<MqEntry> {
    ensure!(
        !queue.history_contains(assistant).await?,
        "refusing to replay a committed MCP exchange"
    );
    let detail = serde_json::to_string(&calls)?;
    let reminder = TrustedSystemReminderFactory::for_producer().construct(SystemReminder {
        version: SYSTEM_REMINDER_VERSION,
        category: ReminderCategory::Diagnostic,
        source: ReminderSource(SOURCE.into()),
        kind: KIND.into(),
        severity: ReminderSeverity::Warning,
        delivery: ReminderDelivery::Required,
        audiences: ReminderAudiences(vec![ReminderAudience::Model, ReminderAudience::Tui, ReminderAudience::Diagnostics]),
        body: format!("MCP execution outcome unknown for assistant {}. Original [server, tool, call ID] entries: {detail}. Verify the original operations before another write. Do not replay them automatically.", assistant.as_uuid()),
        summary: None,
        metadata: serde_json::json!({"assistant_id": assistant}),
    })?;
    let outcome = queue
        .enqueue(QueuedMessage::system_reminder_with_delivery_id(
            MessageKind::Info,
            MessageSource::SystemInjected,
            reminder,
            delivery_id(assistant),
        ))
        .await?;
    ensure!(
        outcome.disposition == MqEnqueueDisposition::Inserted,
        "MCP dispatch already admitted or unresolved; refusing to replay"
    );
    Ok(outcome.entry)
}

/// A lost cleanup ACK is harmless. Suppress the notice only if the original
/// atomic batch is durable. Otherwise commit the warning and end this attempt.
pub(in crate::agent::stages) async fn reconcile(
    queue: &MessageQueue,
    items: &mut [MqReceiveItem],
) -> Result<Option<String>> {
    let mut unknown = Vec::new();
    for item in items {
        if item.entry.source != MessageSource::SystemInjected {
            continue;
        }
        let PersistedPayload::SystemReminder { reminder, .. } = &item.entry.payload else {
            continue;
        };
        let notice = reminder.as_reminder();
        if notice.kind != KIND || notice.source.0 != SOURCE {
            continue;
        }
        let assistant = serde_json::from_value(notice.metadata["assistant_id"].clone())
            .context("invalid MCP dispatch guard")?;
        ensure!(
            delivery_id(assistant) == item.entry.id,
            "MCP dispatch guard identity mismatch"
        );
        if queue.history_contains(assistant).await? {
            item.disposition = MqReceiveDisposition::Suppress;
        } else {
            unknown.push(notice.body.as_str());
        }
    }
    Ok((!unknown.is_empty()).then(|| unknown.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn crash_before_exchange_blocks_replay_and_does_not_activate() {
        let q = MessageQueue::new();
        let assistant = MessageId::new();
        let calls = vec![("workspace", "write", "c42")];
        let entry = reserve(&q, assistant, calls.clone()).await.unwrap();
        assert!(q.activation_ids().await.unwrap().is_empty());
        assert!(reserve(&q, assistant, calls).await.is_err());
        let mut items = [MqReceiveItem {
            entry,
            disposition: MqReceiveDisposition::Commit,
        }];
        let unknown = reconcile(&q, &mut items).await.unwrap().unwrap();
        assert!(unknown.contains("unknown") && unknown.contains("c42"));
        assert_eq!(items[0].disposition, MqReceiveDisposition::Commit);
    }

    #[tokio::test]
    async fn rebind_distinguishes_lost_mcp_result_from_lost_cleanup_ack() {
        use crate::messages::{BaseMessage, ToolCallRequest};
        use crate::session::test_resources::TestSession;
        use peri_acp_types::session::MqFilter;

        for committed in [false, true] {
            let session = TestSession::open().await;
            let bind = || MessageQueue::bind(session.resources(), session.thread_id.clone());
            let assistant = BaseMessage::ai_with_tool_calls(
                "",
                vec![ToolCallRequest::new(
                    "c42",
                    "write",
                    serde_json::json!({"text": "secret-value"}),
                )],
            );
            let original_id = assistant.id();
            let q = bind();
            reserve(&q, original_id, vec![("workspace", "write", "c42")])
                .await
                .unwrap();
            // The external operation has been sent. Drop every live queue handle.
            if committed {
                session
                    .resources()
                    .append_history(
                        &session.thread_id,
                        &[
                            PersistedPayload::Message(assistant),
                            PersistedPayload::Message(BaseMessage::tool_result("c42", "ok")),
                        ],
                    )
                    .await
                    .unwrap();
            }
            drop(q);
            let restored = bind();
            let mut rows = restored.query(MqFilter::default()).await.unwrap();
            assert_eq!(rows.len(), 1);
            let mut items = [MqReceiveItem {
                entry: rows.pop().unwrap(),
                disposition: MqReceiveDisposition::Commit,
            }];
            let warning = reconcile(&restored, &mut items).await.unwrap();
            if committed {
                assert!(warning.is_none());
                assert_eq!(items[0].disposition, MqReceiveDisposition::Suppress);
            } else {
                let warning = warning.expect("lost result must block automatic execution");
                assert!(warning.contains("c42"));
                assert!(!warning.contains("secret-value"));
                assert_eq!(items[0].disposition, MqReceiveDisposition::Commit);
            }
            assert!(
                reserve(&restored, original_id, vec![("workspace", "write", "c42")])
                    .await
                    .is_err()
            );
        }
    }
}
