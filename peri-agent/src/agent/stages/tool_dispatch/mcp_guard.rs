//! A passive recovery notice for authorized MCP dispatches. It carries neither
//! executable arguments nor results. Only the assistant exchange proves settlement.
use anyhow::{ensure, Context, Result};
use peri_acp_types::session::{
    ExecutionBinding, MessageKind, MessageQueue, MessageSource, MqEnqueueDisposition, MqEntry,
    MqFilter, MqReceiveDisposition, MqReceiveItem, QueuedMessage,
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

fn notice(entry: &MqEntry) -> Option<&SystemReminder> {
    if entry.source != MessageSource::SystemInjected {
        return None;
    }
    let PersistedPayload::SystemReminder { reminder, .. } = &entry.payload else {
        return None;
    };
    let notice = reminder.as_reminder();
    (notice.kind == KIND && notice.source.0 == SOURCE).then_some(notice)
}

pub(in crate::agent::stages) fn is_guard(entry: &MqEntry) -> bool {
    notice(entry).is_some()
}

fn guard_assistant(entry: &MqEntry, notice: &SystemReminder) -> Result<MessageId> {
    let assistant = serde_json::from_value(notice.metadata["assistant_id"].clone())
        .context("invalid MCP dispatch guard")?;
    ensure!(
        delivery_id(assistant) == entry.id,
        "MCP dispatch guard identity mismatch"
    );
    Ok(assistant)
}

/// Classify guard rows before page selection. Committed guards are deleted
/// directly so a leaked harmless row never forces multi-page scans; an
/// unresolved guard still joins the ordered page lookahead.
pub(in crate::agent::stages) async fn settle_pending(
    queue: &MessageQueue,
    execution: &ExecutionBinding,
) -> Result<bool> {
    let entries = queue
        .query(MqFilter {
            sources: vec![MessageSource::SystemInjected],
            kinds: vec![MessageKind::Info],
            ..MqFilter::default()
        })
        .await?;
    let mut committed = Vec::new();
    let mut unresolved = false;
    for entry in entries {
        let Some(notice) = notice(&entry) else {
            continue;
        };
        let assistant = guard_assistant(&entry, notice)?;
        if queue.history_contains(assistant).await? {
            committed.push(entry);
        } else {
            unresolved = true;
        }
    }
    if !committed.is_empty() {
        queue
            .discard_system_injected_for_attempt(&committed, execution)
            .await?;
    }
    Ok(unresolved)
}

/// A lost cleanup ACK is harmless. Suppress the notice only if the original
/// atomic batch is durable. Otherwise commit the warning and end this attempt.
pub(in crate::agent::stages) async fn reconcile(
    queue: &MessageQueue,
    items: &mut [MqReceiveItem],
) -> Result<Option<String>> {
    let mut unknown = Vec::new();
    for item in items {
        let Some(notice) = notice(&item.entry) else {
            continue;
        };
        let assistant = guard_assistant(&item.entry, notice)?;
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
    async fn recovered_mcp_guard_beyond_first_page_blocks_reason_before_replay() {
        use crate::agent::stages::{run_react_loop, LoopResult, StageContext};
        use crate::messages::BaseMessage;
        use crate::session::{store::FrozenContext, test_resources::TestSession};

        let bound = TestSession::open().await;
        let queue = bound.queue();
        let draft = queue
            .enqueue(QueuedMessage::prompt(
                MessageSource::UserInput,
                BaseMessage::human("pending"),
            ))
            .await
            .unwrap()
            .entry;
        for i in 0..128 {
            queue
                .enqueue(QueuedMessage::defer(
                    MessageSource::SubAgentComplete,
                    BaseMessage::human(format!("result {i}")),
                ))
                .await
                .unwrap();
        }
        let guard = reserve(
            &queue,
            MessageId::new(),
            vec![("workspace", "write", "c42")],
        )
        .await
        .unwrap();
        let expected: Vec<_> = queue
            .snapshot()
            .await
            .unwrap()
            .iter()
            .map(QueuedMessage::id)
            .filter(|id| *id != draft.id)
            .collect();
        assert!(expected[64..].contains(&guard.id));
        drop(queue);

        let session = bound.session("/tmp", FrozenContext::builder().build());
        let context = StageContext::new(
            session.start_attempt(),
            session.transcript(),
            session.queue().clone(),
        );
        let result = run_react_loop(context.clone(), 2).await;
        let LoopResult::Error(error) = result else {
            panic!("unresolved dispatch must stop the attempt");
        };
        assert!(error.to_string().contains("c42"));
        assert_eq!(crate::goal::goal_recovery_reason(&error), None);
        assert_eq!(context.session.turn.current_step(), 0);
        let history = bound
            .resources()
            .load_session_history(&bound.thread_id())
            .await
            .unwrap();
        assert_eq!(
            history.iter().map(PersistedPayload::id).collect::<Vec<_>>(),
            expected
        );
        let pending = session.queue().snapshot().await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id(), draft.id);
    }

    #[tokio::test]
    async fn committed_guard_beyond_first_page_is_cleaned_without_multi_page_scan() {
        use crate::agent::stages::receive::{run_receive, ReceiveInput};
        use crate::agent::stages::StageContext;
        use crate::messages::BaseMessage;
        use crate::session::{store::FrozenContext, test_resources::TestSession};

        let bound = TestSession::open().await;
        let queue = bound.queue();
        for i in 0..128 {
            queue
                .enqueue(QueuedMessage::defer(
                    MessageSource::SubAgentComplete,
                    BaseMessage::human(format!("result {i}")),
                ))
                .await
                .unwrap();
        }
        let assistant = MessageId::new();
        reserve(&queue, assistant, vec![("workspace", "write", "c42")])
            .await
            .unwrap();
        bound
            .resources()
            .append_history(
                &bound.thread_id(),
                &[PersistedPayload::Message(
                    BaseMessage::ai("committed").with_message_id(assistant),
                )],
            )
            .await
            .unwrap();
        drop(queue);

        let session = bound.session("/tmp", FrozenContext::builder().build());
        let context = StageContext::new(
            session.start_attempt(),
            session.transcript(),
            session.queue().clone(),
        );
        let output = run_receive(ReceiveInput {
            context: context.clone(),
        })
        .await
        .expect("committed guard must not fail receive");
        assert_eq!(
            output.consumed_count, 64,
            "leaked committed guard must not force consuming later pages"
        );
        let remaining = session.queue().snapshot().await.unwrap();
        assert_eq!(remaining.len(), 64);
        let entries = session
            .queue()
            .query(peri_acp_types::session::MqFilter::default())
            .await
            .unwrap();
        assert_eq!(entries.len(), 64);
        assert!(entries.iter().all(|entry| !is_guard(entry)));
    }

    #[tokio::test]
    async fn same_page_identity_conflict_cannot_hide_an_unresolved_dispatch() {
        use crate::agent::stages::{run_react_loop, LoopResult, StageContext};
        use crate::messages::BaseMessage;
        use crate::session::{store::FrozenContext, test_resources::TestSession};

        let bound = TestSession::open().await;
        let queue = bound.queue();
        let foreign = bound.create_child(&bound.thread_id()).await;
        let entry = queue
            .enqueue(QueuedMessage::defer(
                MessageSource::SubAgentComplete,
                BaseMessage::human("pending"),
            ))
            .await
            .unwrap()
            .entry;
        // Another writer wins the same identity in a foreign thread between enqueue and Receive.
        bound
            .resources()
            .append_history(
                &foreign,
                &[PersistedPayload::Message(BaseMessage::Human {
                    id: entry.id,
                    content: "different".into(),
                })],
            )
            .await
            .unwrap();
        reserve(
            &queue,
            MessageId::new(),
            vec![("workspace", "write", "c43")],
        )
        .await
        .unwrap();
        let session = bound.session("/tmp", FrozenContext::builder().build());
        let context = StageContext::new(
            session.start_attempt(),
            session.transcript(),
            session.queue().clone(),
        );
        let LoopResult::Error(error) = run_react_loop(context, 2).await else {
            panic!("both diagnostics must stop the attempt");
        };
        let failure = peri_acp_types::session::ExecutionFailure::from_agent_error(&error);
        assert!(failure
            .public_message
            .contains("thread MQ identity conflict: 1"));
        assert!(failure.public_message.contains("c43"));
        assert_eq!(crate::goal::goal_recovery_reason(&error), None);
        assert!(queue.is_empty().await.unwrap());
    }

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
