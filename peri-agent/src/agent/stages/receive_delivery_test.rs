//! MCP 终态交付的接收、去重与历史回灌契约。
use crate::agent::events_v2::EventHandles;
use crate::agent::events_v2::StateEvent;
use crate::agent::stages::receive::ReceiveInput;
use crate::agent::stages::StageContext;
use crate::messages::BaseMessage;
use crate::session::queue::MessageSource;
use crate::session::store::FrozenContext;
use crate::session::test_resources::TestSession;
use crate::session::transcript::MessageTranscript;
use crate::session::MessageKind;
use crate::session::{QueuedMessage, Session};
use peri_acp_types::event::ExecutorEvent;
use peri_acp_types::session::MqEnqueueDisposition;
use std::sync::Arc;

fn make_context() -> StageContext {
    let cwd: Arc<str> = Arc::from("/tmp/test");
    let frozen = FrozenContext::builder().build();
    let session = Session::new(cwd, frozen, None);
    let turn = session.start_attempt();
    StageContext::new(turn, session.transcript(), session.queue().clone())
}

#[test]
fn unavailable_reminder_flags_treat_reminder_as_active() {
    use peri_acp_types::session_resources::{SessionResourceError, SessionResourceErrorKind};
    use peri_acp_types::store::MessageFlags;
    let id = crate::messages::MessageId::new();
    let missing: Result<std::collections::HashMap<_, MessageFlags>, SessionResourceError> =
        Ok(Default::default());
    assert!(super::already_present_mirror(&missing, id));
    let Ok(mut excluded) = missing else {
        unreachable!();
    };
    excluded.insert(
        id,
        MessageFlags {
            excluded: true,
            ..Default::default()
        },
    );
    assert!(!super::already_present_mirror(&Ok(excluded), id));
    let error = Err(SessionResourceError::new(
        SessionResourceErrorKind::Unavailable {
            detail: "flags unavailable".into(),
        },
    ));
    assert!(
        super::already_present_mirror(&error, id),
        "flags query failure must mirror instead of dropping the reminder"
    );
}

/// 与生产同形：MQ 绑定真实资源与 thread，transcript 也绑定同一份持久化。
fn make_bound_context(bound: &TestSession) -> StageContext {
    let cwd: Arc<str> = Arc::from("/tmp/test");
    let frozen = FrozenContext::builder().build();
    let queue = bound.queue();
    let session = Session::new_with_cancel_and_queue(
        cwd,
        frozen,
        Some(bound.thread_id()),
        Arc::new(tokio_util::sync::CancellationToken::new()),
        queue.clone(),
    );
    *session.transcript().write() =
        MessageTranscript::new().with_persistence(bound.resources(), bound.thread_id());
    let turn = session.start_attempt();
    StageContext::new(turn, session.transcript(), queue)
}

fn rebind_empty_transcript(context: &StageContext, bound: &TestSession) {
    *context.session.transcript.write() =
        MessageTranscript::new().with_persistence(bound.resources(), bound.thread_id());
}

/// 排空本轮发射的 `SystemReminder` 事件并计数（交付去重的可观察出口）。
fn drain_system_reminder_events(handles: &mut EventHandles) -> usize {
    let mut count = 0;
    while let Some(event) = handles.try_state() {
        if let StateEvent::ProtocolEvent { event, .. } = event {
            if matches!(event.as_ref(), ExecutorEvent::SystemReminder { .. }) {
                count += 1;
            }
        }
    }
    count
}

#[tokio::test]
async fn mcp_info_stays_out_of_protected_view_when_restoring_a_queued_terminal() {
    use crate::agent::async_tasks::delivery::SessionTerminalDelivery;
    use peri_acp_types::session::SessionInbox;
    use peri_acp_types::system_reminder::{
        ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
        ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
    };

    let bound = TestSession::open().await;
    let terminal_id = crate::messages::MessageId::new();
    {
        let inbox = SessionInbox::new(Arc::new(bound.queue()));
        let diagnostic = TrustedSystemReminderFactory::for_producer()
            .construct(SystemReminder {
                version: SYSTEM_REMINDER_VERSION,
                category: ReminderCategory::Diagnostic,
                source: ReminderSource("mcp".into()),
                kind: "mcp_events_terminated".into(),
                severity: ReminderSeverity::Warning,
                delivery: ReminderDelivery::Required,
                audiences: ReminderAudiences(vec![
                    ReminderAudience::Tui,
                    ReminderAudience::Diagnostics,
                ]),
                body: "subscription ended".into(),
                summary: None,
                metadata: serde_json::json!({}),
            })
            .expect("construct TUI-only subscription diagnostic");
        inbox
            .handle()
            .push_system_reminder(
                MessageKind::Info,
                MessageSource::McpNotification,
                diagnostic,
            )
            .await
            .expect("enqueue subscription diagnostic");
        let terminal = crate::session::producer_reminders::trusted_reminder(
            ReminderCategory::Task,
            "mcp",
            "completed",
            ReminderSeverity::Info,
            ReminderDelivery::Required,
            "task complete".into(),
            None,
            serde_json::json!({"task_id": "task-1"}),
        );
        SessionTerminalDelivery::for_queue(bound.queue())
            .deliver(terminal_id, &terminal, MessageSource::McpNotification)
            .await
            .expect("deliver terminal through its original mailbox");
    }
    // 同一持久 MQ 绑定全新执行，旧 mailbox 中的 Queued 记录不再可用。
    let context = make_bound_context(&bound);
    let output = crate::agent::stages::receive::run_receive(ReceiveInput {
        context: context.clone(),
    })
    .await
    .expect("receive persisted notifications");
    assert_eq!(output.consumed_count, 2);
    assert_eq!(output.process_message_ids, vec![terminal_id]);
    let protected = context.session.transcript.read().compact_protected_ids();
    let transcript = context.session.transcript.read();
    assert_eq!(transcript.active_payloads().len(), 2);
    let view = context
        .model_view
        .view(&transcript, &Default::default())
        .expect("render restored results for Reason");
    assert_eq!(view.len(), 1, "TUI diagnostic must not reach the model");
    assert_eq!(view[0].id(), terminal_id);
    assert_eq!(protected, std::collections::HashSet::from([terminal_id]));
}

#[tokio::test]
async fn stable_terminal_delivery_id_is_recorded_once_across_receive_runs() {
    use peri_acp_types::system_reminder::{
        ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
        ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
    };
    let reminder = TrustedSystemReminderFactory::for_producer()
        .construct(SystemReminder {
            version: SYSTEM_REMINDER_VERSION,
            category: ReminderCategory::Task,
            source: ReminderSource("mcp".into()),
            kind: "completed".into(),
            severity: ReminderSeverity::Info,
            delivery: ReminderDelivery::Configurable,
            audiences: ReminderAudiences(vec![ReminderAudience::Model]),
            body: "completed".into(),
            summary: None,
            metadata: serde_json::json!({}),
        })
        .expect("the construct fixture result is required for this assertion");
    let context = make_context();
    let delivery_id = crate::messages::MessageId::new();
    let queue = context.session.queue.clone();
    for expected in [
        MqEnqueueDisposition::Inserted,
        // 第二次入队时历史已有同 ID：返回已移交事实，不再创建 MQ 行。
        MqEnqueueDisposition::AlreadyHandedOff,
    ] {
        let outcome = queue
            .enqueue(QueuedMessage::system_reminder_with_delivery_id(
                MessageKind::Defer,
                MessageSource::McpNotification,
                reminder.clone(),
                delivery_id,
            ))
            .await
            .expect("the enqueue fixture result is required for this assertion");
        assert_eq!(outcome.disposition, expected);
        crate::agent::stages::receive::run_receive(ReceiveInput {
            context: context.clone(),
        })
        .await
        .expect("the run receive fixture result is required for this assertion");
    }
    {
        let transcript = context.session.transcript.read();
        assert_eq!(transcript.active_payloads().len(), 1);
        assert!(transcript.get(delivery_id).is_some());
    }
    let mut conflicting = reminder.into_inner();
    conflicting.body = "different terminal".into();
    let conflicting = TrustedSystemReminderFactory::for_producer()
        .construct(conflicting)
        .expect("the construct fixture result is required for this assertion");
    let replay = queue
        .enqueue(QueuedMessage::system_reminder_with_delivery_id(
            MessageKind::Defer,
            MessageSource::McpNotification,
            conflicting,
            delivery_id,
        ))
        .await
        .expect("非严格来源已接纳结果的正文变化按既有忽略");
    assert_eq!(
        replay.disposition,
        MqEnqueueDisposition::AlreadyHandedOff,
        "已移交结果不再入队"
    );
    assert!(queue.is_empty_sync());
    crate::agent::stages::receive::run_receive(ReceiveInput {
        context: context.clone(),
    })
    .await
    .expect("the run receive fixture result is required for this assertion");
    {
        let transcript = context.session.transcript.read();
        let active = transcript.active_payloads();
        assert_eq!(active.len(), 1);
        match &active[0] {
            peri_acp_types::store::PersistedPayload::SystemReminder { reminder, .. } => {
                assert_eq!(reminder.as_reminder().body, "completed", "保留首次结果");
            }
            other => panic!("unexpected payload {other:?}"),
        }
    }
}

#[tokio::test]
async fn identity_conflict_is_rejected_at_enqueue_without_blocking_later_inputs() {
    use peri_acp_types::system_reminder::{
        ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
        ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
    };
    let reminder = TrustedSystemReminderFactory::for_producer()
        .construct(SystemReminder {
            version: SYSTEM_REMINDER_VERSION,
            category: ReminderCategory::Task,
            source: ReminderSource("mcp".into()),
            kind: "completed".into(),
            severity: ReminderSeverity::Info,
            delivery: ReminderDelivery::Configurable,
            audiences: ReminderAudiences(vec![ReminderAudience::Model]),
            body: "completed".into(),
            summary: None,
            metadata: serde_json::json!({}),
        })
        .expect("the construct fixture result is required for this assertion");
    let context = make_context();
    let queue = context.session.queue.clone();
    let delivery_id = crate::messages::MessageId::new();
    // 同一 ID 已在 MQ 但内容不同（来源不同也是不同行形态）：入队即拒绝，
    // 不能覆盖旧行，也不能留下两行等 Receive 去猜（thread-mq §6）。
    queue
        .enqueue(QueuedMessage::system_reminder_with_delivery_id(
            MessageKind::Defer,
            MessageSource::McpNotification,
            reminder.clone(),
            delivery_id,
        ))
        .await
        .expect("the enqueue fixture result is required for this assertion");
    let conflict = queue
        .enqueue(QueuedMessage::system_reminder_with_delivery_id(
            MessageKind::Defer,
            MessageSource::ShellComplete,
            reminder.clone(),
            delivery_id,
        ))
        .await;
    assert!(conflict.is_err(), "身份冲突必须显式报错");
    // 冲突没有阻塞后续输入：原始那一行仍可正常移交。
    crate::agent::stages::receive::run_receive(ReceiveInput {
        context: context.clone(),
    })
    .await
    .expect("the run receive fixture result is required for this assertion");
    assert_eq!(context.session.transcript.read().active_payloads().len(), 1);
    // 同一 ID 同内容重放复用接纳结果；已移交后不再制造新行。
    let replay = queue
        .enqueue(QueuedMessage::system_reminder_with_delivery_id(
            MessageKind::Defer,
            MessageSource::McpNotification,
            reminder.clone(),
            delivery_id,
        ))
        .await
        .expect("the enqueue fixture result is required for this assertion");
    assert_eq!(replay.disposition, MqEnqueueDisposition::AlreadyHandedOff);
    crate::agent::stages::receive::run_receive(ReceiveInput {
        context: context.clone(),
    })
    .await
    .expect("the run receive fixture result is required for this assertion");
    assert_eq!(context.session.transcript.read().active_payloads().len(), 1);
}

#[tokio::test]
async fn durable_terminal_delivery_preserves_order_and_dedups_after_exclusion() {
    use peri_acp_types::system_reminder::{
        ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
        ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
    };
    let bound = TestSession::open().await;
    let context = make_bound_context(&bound);
    let reminder = TrustedSystemReminderFactory::for_producer()
        .construct(SystemReminder {
            version: SYSTEM_REMINDER_VERSION,
            category: ReminderCategory::Task,
            source: ReminderSource("mcp".into()),
            kind: "completed".into(),
            severity: ReminderSeverity::Info,
            delivery: ReminderDelivery::Configurable,
            audiences: ReminderAudiences(vec![ReminderAudience::Model]),
            body: "owner result".into(),
            summary: None,
            metadata: serde_json::json!({}),
        })
        .expect("the construct fixture result is required for this assertion");
    let first = BaseMessage::human("prior input");
    let first_id = first.id();
    let delivery_id = crate::messages::MessageId::new();
    context
        .session
        .queue
        .push_async(QueuedMessage::prompt(MessageSource::UserInput, first))
        .await;
    context
        .session
        .queue
        .push_async(QueuedMessage::system_reminder_with_delivery_id(
            MessageKind::Defer,
            MessageSource::McpNotification,
            reminder.clone(),
            delivery_id,
        ))
        .await;
    crate::agent::stages::receive::run_receive(ReceiveInput {
        context: context.clone(),
    })
    .await
    .expect("the run receive fixture result is required for this assertion");
    let history = bound
        .resources()
        .load_session_history(&bound.thread_id())
        .await
        .expect("the load session history fixture result is required for this assertion");
    assert_eq!(
        history.iter().map(|item| item.id()).collect::<Vec<_>>(),
        vec![first_id, delivery_id]
    );

    context
        .session
        .transcript
        .write()
        .set_excluded(delivery_id, true);
    // 已移交的交付重试：存储返回「已移交」，不创建新行，也不制造新的模型调用
    // （`docs/design/14-thread-mq.md`「中断后的核对」）。
    let replay = context
        .session
        .queue
        .enqueue(QueuedMessage::system_reminder_with_delivery_id(
            MessageKind::Defer,
            MessageSource::McpNotification,
            reminder,
            delivery_id,
        ))
        .await
        .expect("the enqueue fixture result is required for this assertion");
    assert_eq!(replay.disposition, MqEnqueueDisposition::AlreadyHandedOff);
    let output = crate::agent::stages::receive::run_receive(ReceiveInput {
        context: context.clone(),
    })
    .await
    .expect("the run receive fixture result is required for this assertion");
    assert_eq!(output.wake_up_count, 0, "已移交的重试不再驱动模型调用");
    // 断言「没有追加第三条条目」：这里数的是热态全部条目（含被排除的 delivery），
    // 不是 `active_payloads` 的有效集合——已排除条目仍然留在 transcript 里用于查重。
    assert_eq!(context.session.transcript.read().len(), 2);
    let history = bound
        .resources()
        .load_session_history(&bound.thread_id())
        .await
        .expect("the load session history fixture result is required for this assertion");
    assert_eq!(history.len(), 2);
}

// REQ-T02 (b)：持久化事实已提交、热态因重建/收缩丢失该条目而条目仍有效时，
// Receive 只把提醒补装回热态，不把它当作新交付重复发射、也不重复入账。
//
// 「历史已有、MQ 行仍在」只可能来自旧写入路径或崩溃窗口（新写入在同一事务里
// 删除 MQ 行），这里用 `append_reminder_if_absent` 显式构造该状态。
#[tokio::test]
async fn committed_delivery_missing_from_hot_state_is_restored_without_reemitting() {
    use crate::agent::events_v2::EventBus;
    use peri_acp_types::system_reminder::{
        ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
        ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
    };

    let bound = TestSession::open().await;
    let mut context = make_bound_context(&bound);
    let reminder = TrustedSystemReminderFactory::for_producer()
        .construct(SystemReminder {
            version: SYSTEM_REMINDER_VERSION,
            category: ReminderCategory::Task,
            source: ReminderSource("mcp".into()),
            kind: "completed".into(),
            severity: ReminderSeverity::Info,
            delivery: ReminderDelivery::Configurable,
            audiences: ReminderAudiences(vec![ReminderAudience::Model]),
            body: "owner result".into(),
            summary: None,
            metadata: serde_json::json!({}),
        })
        .expect("the construct fixture result is required for this assertion");
    let delivery_id = crate::messages::MessageId::new();
    let (bus, mut handles) = EventBus::new(Default::default());
    context.runtime.event_bus = Arc::new(bus);
    context
        .session
        .queue
        .enqueue(QueuedMessage::system_reminder_with_delivery_id(
            MessageKind::Defer,
            MessageSource::McpNotification,
            reminder.clone(),
            delivery_id,
        ))
        .await
        .expect("the enqueue fixture result is required for this assertion");
    assert!(
        bound
            .resources()
            .append_reminder_if_absent(&bound.thread_id(), delivery_id, &reminder)
            .await
            .expect("the thread id fixture result is required for this assertion"),
        "先提交历史事实，模拟旧写入路径留下的 MQ 行"
    );

    let output = crate::agent::stages::receive::run_receive(ReceiveInput {
        context: context.clone(),
    })
    .await
    .expect("the run receive fixture result is required for this assertion");
    assert_eq!(output.wake_up_count, 0, "补装既有提醒不授予新激活资格");
    assert!(
        context.session.transcript.read().get(delivery_id).is_some(),
        "仍有效的已提交提醒必须补装回热态"
    );
    assert_eq!(
        context.session.transcript.read().len(),
        1,
        "补装是恢复既有条目，不是重复追加"
    );
    assert_eq!(
        drain_system_reminder_events(&mut handles),
        0,
        "补装不得作为新交付重复发射"
    );
    let history = bound
        .resources()
        .load_session_history(&bound.thread_id())
        .await
        .expect("the load session history fixture result is required for this assertion");
    assert_eq!(history.len(), 1, "存储不重复入账");
}

// REQ-T02 (c)：持久化事实已提交且**已被排除**（原文归档）、热态又因收缩/重建没有该条目时，
// Receive 既不补装（归档原文不得回灌热态），也不把它当作新交付重复发射。
#[tokio::test]
async fn excluded_committed_delivery_is_neither_restored_nor_reemitted() {
    use crate::agent::events_v2::EventBus;
    use peri_acp_types::system_reminder::{
        ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
        ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
    };

    let bound = TestSession::open().await;
    let mut context = make_bound_context(&bound);
    let reminder = TrustedSystemReminderFactory::for_producer()
        .construct(SystemReminder {
            version: SYSTEM_REMINDER_VERSION,
            category: ReminderCategory::Task,
            source: ReminderSource("mcp".into()),
            kind: "completed".into(),
            severity: ReminderSeverity::Info,
            delivery: ReminderDelivery::Configurable,
            audiences: ReminderAudiences(vec![ReminderAudience::Model]),
            body: "owner result".into(),
            summary: None,
            metadata: serde_json::json!({}),
        })
        .expect("the construct fixture result is required for this assertion");
    let delivery_id = crate::messages::MessageId::new();
    let (bus, mut handles) = EventBus::new(Default::default());
    context.runtime.event_bus = Arc::new(bus);
    context
        .session
        .queue
        .enqueue(QueuedMessage::system_reminder_with_delivery_id(
            MessageKind::Defer,
            MessageSource::McpNotification,
            reminder.clone(),
            delivery_id,
        ))
        .await
        .expect("the enqueue fixture result is required for this assertion");
    assert!(
        bound
            .resources()
            .append_reminder_if_absent(&bound.thread_id(), delivery_id, &reminder)
            .await
            .expect("the thread id fixture result is required for this assertion"),
        "先提交历史事实，模拟旧写入路径留下的 MQ 行"
    );

    // 归档：条目被排除（Full Compact 提交后的持久化事实），随后由收缩从热态释放。
    let persist_tx = {
        let mut hot = context.session.transcript.write();
        hot.mirror_committed_reminder(delivery_id, reminder.clone());
        hot.set_excluded(delivery_id, true);
        hot.persist_tx_handle()
    };
    if let Some(tx) = persist_tx {
        MessageTranscript::flush_via_tx(&tx)
            .await
            .expect("the flush via tx fixture result is required for this assertion");
    }
    let flags = bound
        .resources()
        .load_message_flags(&bound.thread_id(), &[delivery_id])
        .await
        .expect("the load message flags fixture result is required for this assertion");
    assert!(
        flags.get(&delivery_id).is_some_and(|flags| flags.excluded),
        "排除事实必须已落库"
    );
    let active = bound
        .resources()
        .load_active_snapshot(&bound.thread_id())
        .await
        .expect("the load active snapshot fixture result is required for this assertion");
    assert!(
        active
            .payloads
            .iter()
            .all(|payload| payload.id() != delivery_id),
        "已排除条目必须离开有效视图"
    );
    // 模拟收缩释放热态条目：同一存储上换一份空热态。
    rebind_empty_transcript(&context, &bound);
    let output = crate::agent::stages::receive::run_receive(ReceiveInput {
        context: context.clone(),
    })
    .await
    .expect("the run receive fixture result is required for this assertion");
    assert_eq!(output.wake_up_count, 0, "排除的历史不能获得新激活资格");
    assert!(
        context.session.transcript.read().get(delivery_id).is_none(),
        "已排除的已提交交付不得回灌热态"
    );
    assert_eq!(
        drain_system_reminder_events(&mut handles),
        0,
        "已排除的已提交交付不得作为新交付重复发射"
    );
    let history = bound
        .resources()
        .load_session_history(&bound.thread_id())
        .await
        .expect("the load session history fixture result is required for this assertion");
    assert_eq!(history.len(), 1, "存储不重复入账");
}
