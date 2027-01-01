//! 从 receive.rs 分离的测试模块
use crate::agent::events_v2::EventHandles;

use crate::agent::events_v2::StateEvent;
use crate::agent::stages::receive::ReceiveInput;
use crate::agent::stages::StageContext;
use crate::messages::{BaseMessage, MessageContent};
use crate::session::queue::MessageSource;
use crate::session::store::FrozenContext;
use crate::session::MessageKind;
use crate::session::{QueuedMessage, Session};
use peri_acp_types::event::ExecutorEvent;
use std::sync::Arc;

#[test]
fn canonical_reminder_has_no_synthetic_event_but_plain_defer_keeps_legacy_event() {
    use peri_acp_types::system_reminder::{
        ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
        ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
    };
    let reminder = TrustedSystemReminderFactory::for_producer()
        .construct(SystemReminder {
            version: SYSTEM_REMINDER_VERSION,
            category: ReminderCategory::Task,
            source: ReminderSource("receive_test".into()),
            kind: "done".into(),
            severity: ReminderSeverity::Info,
            delivery: ReminderDelivery::Configurable,
            audiences: ReminderAudiences(vec![ReminderAudience::Model]),
            body: "canonical".into(),
            summary: None,
            metadata: serde_json::json!({}),
        })
        .expect("the construct fixture result is required for this assertion");
    let canonical =
        QueuedMessage::system_reminder(MessageKind::Defer, MessageSource::SystemInjected, reminder);
    let plain = QueuedMessage::defer(
        MessageSource::SubAgentComplete,
        BaseMessage::human("legacy"),
    );

    assert_eq!(
        crate::agent::stages::receive::synthetic_defer_text(&canonical),
        None
    );
    assert_eq!(
        crate::agent::stages::receive::synthetic_defer_text(&plain).as_deref(),
        Some("legacy")
    );
}

fn make_context() -> StageContext {
    let cwd: Arc<str> = Arc::from("/tmp/test");
    let frozen = FrozenContext::builder().build();
    let session = Session::new(cwd, frozen, None);
    let turn = session.start_attempt();
    StageContext::new(turn, session.transcript(), session.queue().clone())
}

#[tokio::test]
async fn stop_during_pending_enqueue_leaves_late_task_result_for_new_attempt() {
    use crate::agent::stages::{run_react_loop, LoopResult};
    let context = make_context();
    let queue = &context.session.queue;
    let writing = queue.begin_detached_enqueue();
    let mut run = Box::pin(run_react_loop(context.clone(), 2));
    assert!(futures::poll!(&mut run).is_pending());
    context.session.turn.cancel_token.cancel();
    let result = tokio::time::timeout(std::time::Duration::from_secs(1), run)
        .await
        .expect("Stop must not wait for independent producer");
    assert!(matches!(result, LoopResult::Interrupted));
    queue.push_sync(QueuedMessage::defer(
        MessageSource::SubAgentComplete,
        BaseMessage::human("later result"),
    ));
    drop(writing);
    assert!(context.session.transcript.read().is_empty());
    assert!(queue
        .has_required_for_run(&context.session.turn.execution_binding())
        .await
        .expect("pending result"));
}

#[tokio::test]
async fn stop_during_read_only_selection_preserves_the_mq_row() {
    let context = make_context();
    let queue = &context.session.queue;
    queue.push_sync(QueuedMessage::defer(
        MessageSource::SubAgentComplete,
        BaseMessage::human("task result"),
    ));
    let (entered, _hold) = queue.gate_next_query();
    let mut reading = Box::pin(super::run_receive(ReceiveInput {
        context: context.clone(),
    }));
    assert!(futures::poll!(&mut reading).is_pending());
    entered.await.expect("MQ query started");
    context.session.turn.cancel_token.cancel();
    let result = tokio::time::timeout(std::time::Duration::from_secs(1), reading)
        .await
        .expect("Stop interrupts the read");
    assert!(matches!(result, Err(crate::error::AgentError::Interrupted)));
    assert_eq!(queue.len_sync(), 1);
    assert!(context.session.transcript.read().is_empty());
}

#[tokio::test]
async fn stop_during_atomic_receive_preserves_commit_and_delivery() {
    use crate::agent::stages::{run_react_loop, LoopResult};
    use crate::session::user_input_mailbox::UserInputMailbox;
    use peri_acp_types::session::{EnqueueUserInputRequest, SessionInbox, UserInputState};
    let mut context = make_context();
    let inbox = Arc::new(SessionInbox::new(Arc::new(context.session.queue.clone())));
    let mailbox = UserInputMailbox::new("session".into(), inbox, Arc::new(|_| {}));
    context.session.user_input_mailbox = Some(mailbox.clone());
    let input_id = uuid::Uuid::now_v7().to_string();
    mailbox
        .enqueue(&EnqueueUserInputRequest {
            session_id: "session".into(),
            generation: mailbox.generation().into(),
            command_id: "prompt".into(),
            input_id: input_id.clone(),
            content: MessageContent::text("prompt"),
            original_draft: "prompt".into(),
            plugin_selections: Vec::new(),
        })
        .await
        .expect("enqueue");
    let ticket = mailbox.reserve_run().expect("admit prompt");
    assert!(
        mailbox
            .attach_attempt(&ticket, context.session.turn.cancel_token.as_ref().clone())
            .await
    );
    let (entered, release) = context.session.queue.gate_next_receive();
    let mut run = Box::pin(run_react_loop(context.clone(), 2));
    assert!(futures::poll!(&mut run).is_pending());
    entered.await.expect("MQ transfer started");
    mailbox.stop().await;
    release.send(()).expect("commit remains in flight");
    assert!(matches!(run.await, LoopResult::Interrupted));
    assert_eq!(context.session.transcript.read().len(), 1);
    let snapshot = mailbox.snapshot().await;
    assert!(snapshot.items.is_empty());
    assert_eq!(snapshot.terminal_items.len(), 1);
    assert_eq!(snapshot.terminal_items[0].input_id, input_id);
    assert_eq!(snapshot.terminal_items[0].state, UserInputState::Delivered);
    assert_eq!(mailbox.pending_delivery_notifications().len(), 1);
}

/// monitor ALERT 被覆盖后不保留 mailbox 回执；同 ID 重投仍由 MQ 历史拒绝。
#[tokio::test]
async fn monitor_alert_consumption_does_not_retain_covered_receipt() {
    use peri_acp_types::monitor;
    let context = make_context();
    let id = monitor::monitor_alert_delivery_id("monitor-webots", 1);
    let alert = monitor::monitor_alert_reminder("monitor-webots", Some("webots"), 1, Some(1))
        .expect("the monitor alert reminder fixture result is required for this assertion");
    assert_eq!(alert.as_reminder().kind, "alert_matched");
    context
        .session
        .queue
        .enqueue(QueuedMessage::system_reminder_with_delivery_id(
            MessageKind::Defer,
            MessageSource::McpNotification,
            alert.clone(),
            id,
        ))
        .await
        .expect("the enqueue fixture result is required for this assertion");
    let output = crate::agent::stages::receive::run_receive(ReceiveInput {
        context: context.clone(),
    })
    .await
    .expect("the run receive fixture result is required for this assertion");
    assert_eq!(output.consumed_count, 1);
    assert!(context.session.transcript.read().get(id).is_some());
    let replay = context
        .session
        .queue
        .enqueue(QueuedMessage::system_reminder_with_delivery_id(
            MessageKind::Defer,
            MessageSource::McpNotification,
            alert,
            id,
        ))
        .await
        .expect("the enqueue fixture result is required for this assertion");
    assert_eq!(
        replay.disposition,
        peri_acp_types::session::MqEnqueueDisposition::AlreadyHandedOff
    );
    assert_eq!(
        crate::agent::stages::receive::run_receive(ReceiveInput {
            context: context.clone()
        })
        .await
        .expect("the clone fixture result is required for this assertion")
        .consumed_count,
        0
    );
    assert_eq!(context.session.transcript.read().len(), 1);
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
async fn exhausted_receive_preserves_only_fresh_ensure_processing_inputs() {
    use peri_acp_types::session::MessagePolicy;
    let context = make_context();
    let execution = context.session.turn.execution_binding();
    let initial = BaseMessage::human("initial input");
    let initial_id = initial.id();
    context
        .session
        .queue
        .push_sync(QueuedMessage::prompt(MessageSource::UserInput, initial));
    let initial_ids = context
        .session
        .queue
        .activation_ids()
        .await
        .unwrap()
        .into_iter()
        .collect();
    let passive = BaseMessage::human("passive input");
    let passive_id = passive.id();
    context
        .session
        .queue
        .push_sync(QueuedMessage::info(MessageSource::SystemInjected, passive));
    let continuation = BaseMessage::human("current run only");
    let continuation_id = continuation.id();
    context.session.queue.push_sync(
        QueuedMessage::defer(MessageSource::SystemInjected, continuation)
            .with_policy(MessagePolicy::continue_current_run(execution)),
    );
    let stale_execution = make_context().session.turn.execution_binding();
    context.session.queue.push_sync(
        QueuedMessage::defer(
            MessageSource::SystemInjected,
            BaseMessage::human("stale run input"),
        )
        .with_policy(MessagePolicy::continue_current_run(stale_execution)),
    );
    for body in ["first fresh result", "second fresh result"] {
        context.session.queue.push_sync(QueuedMessage::defer(
            MessageSource::SubAgentComplete,
            BaseMessage::human(body),
        ));
    }
    let output = crate::agent::stages::receive::run_receive_with_budget(
        ReceiveInput {
            context: context.clone(),
        },
        Some(&initial_ids),
    )
    .await
    .expect("the run receive with budget fixture result is required for this assertion");
    assert_eq!(output.budget_deferred_count, 2);
    assert_eq!(output.consumed_count, 4);
    assert_eq!(output.wake_up_count, 2);
    let transcript = context.session.transcript.read();
    assert!(transcript.get(initial_id).is_some());
    assert!(transcript.get(passive_id).is_some());
    assert!(transcript.get(continuation_id).is_some());
    assert_eq!(transcript.len(), 3);
    assert_eq!(context.session.queue.suppressed_messages().len(), 1);
    // 预算延后的行仍在 MQ 中；用查询而不是 drain，避免断言本身消费掉待发事实。
    let pending = context.session.queue.snapshot_sync();
    assert_eq!(
        pending
            .iter()
            .map(|message| message
                .message()
                .expect("the fixture entry must contain a message payload")
                .content()
                .to_string())
            .collect::<Vec<_>>(),
        ["first fresh result", "second fresh result"]
    );
    assert!(context.session.queue.admission_watermark_sync().is_some());
}

#[tokio::test]
async fn delivery_journal_admission_precedes_receive_and_recovers_after_ack() {
    use crate::session::user_input_mailbox::{UserInputMailbox, UserInputQueueError};
    use peri_acp_types::session::{EnqueueUserInputRequest, SessionInbox};
    use tokio_util::sync::CancellationToken;

    let context = make_context();
    let inbox = Arc::new(SessionInbox::new(Arc::new(context.session.queue.clone())));
    let mailbox = UserInputMailbox::new("session".into(), inbox.clone(), Arc::new(|_| {}));
    mailbox
        .attach_external_attempt_sync(CancellationToken::new(), false)
        .expect("the attach external attempt sync fixture result is required for this assertion");
    let enqueue = |text: &str| EnqueueUserInputRequest {
        session_id: "session".into(),
        generation: mailbox.generation().into(),
        command_id: uuid::Uuid::now_v7().to_string(),
        input_id: uuid::Uuid::now_v7().to_string(),
        content: MessageContent::text(text),
        original_draft: text.into(),
        plugin_selections: Vec::new(),
    };

    for _ in 0..128 {
        let request = enqueue("填充");
        mailbox
            .enqueue_sync(&request)
            .expect("the enqueue sync fixture result is required for this assertion");
        mailbox.enter_idle_sync();
        let messages = inbox.queue_for_test().drain_all_sync();
        let id = messages[0]
            .message()
            .expect("the fixture entry must contain a message payload")
            .id();
        mailbox.mark_claimed_sync(&[id]);
        mailbox.mark_delivered_sync(&[id]);
    }

    // 容量准入在 enqueue/claim 之前：日志满时拒绝，不产生 Claimed，也不写入 MQ。
    let rejected = enqueue("先拒绝后恢复");
    assert_eq!(
        mailbox.enqueue_sync(&rejected).unwrap_err(),
        UserInputQueueError::Capacity
    );
    assert!(
        context.session.queue.is_empty_sync(),
        "拒绝输入不得进入消费队列"
    );

    // 泵确认旧日志后释放槽位；同一输入重新准入后走真实 Receive 并交付。
    for item in mailbox.pending_delivery_notifications() {
        mailbox.ack_delivery_notification(&item.input_id);
    }
    mailbox
        .enqueue_sync(&rejected)
        .expect("the enqueue sync fixture result is required for this assertion");
    mailbox.enter_idle_sync();
    let mut context = context;
    context.session.user_input_mailbox = Some(mailbox.clone());
    crate::agent::stages::receive::run_receive(ReceiveInput { context })
        .await
        .expect("the run receive fixture result is required for this assertion");
    assert!(mailbox.snapshot_sync().items.is_empty());
    assert_eq!(mailbox.pending_delivery_notifications().len(), 1);
}

#[tokio::test]
async fn test_receive_user_input_delivery_keeps_identity_order_and_render_fifo() {
    use crate::agent::events_v2::{EventBus, RenderEvent};
    use crate::session::user_input_mailbox::{UserInputAttemptOutcome, UserInputMailbox};
    use peri_acp_types::session::{
        DispatchUserInputsRequest, EnqueueUserInputRequest, SessionInbox,
    };
    use tokio_util::sync::CancellationToken;
    let mut context = make_context();
    let inbox = Arc::new(SessionInbox::new(Arc::new(context.session.queue.clone())));
    let mailbox = UserInputMailbox::new("session".into(), inbox, Arc::new(|_| {}));
    let current = mailbox
        .attach_external_attempt_sync(CancellationToken::new(), false)
        .expect("the attach external attempt sync fixture result is required for this assertion");
    let a = EnqueueUserInputRequest {
        session_id: "session".into(),
        generation: mailbox.generation().into(),
        command_id: "enqueue-a".into(),
        input_id: uuid::Uuid::now_v7().to_string(),
        content: MessageContent::text("A"),
        original_draft: "A".into(),
        plugin_selections: Vec::new(),
    };
    let b = EnqueueUserInputRequest {
        command_id: "enqueue-b".into(),
        input_id: uuid::Uuid::now_v7().to_string(),
        content: MessageContent::text("B"),
        original_draft: "B".into(),
        ..a.clone()
    };
    mailbox
        .enqueue_sync(&a)
        .expect("the enqueue sync fixture result is required for this assertion");
    mailbox
        .enqueue_sync(&b)
        .expect("the enqueue sync fixture result is required for this assertion");
    // 本用例验证连续发送选择的接收顺序；显式持有模型请求窗口，保持
    // “立即发送打断旧执行”的前置条件（窗口外的发送只移交 MQ，不取消）。
    let gate = mailbox.begin_model_request();
    for (command_id, input) in [("dispatch-b", &b), ("dispatch-a", &a)] {
        mailbox
            .dispatch(&DispatchUserInputsRequest {
                session_id: "session".into(),
                generation: mailbox.generation().into(),
                command_id: command_id.into(),
                input_ids: vec![input.input_id.clone()],
            })
            .await
            .expect("the dispatch fixture result is required for this assertion");
    }
    drop(gate);
    mailbox.finish_attempt_sync(&current, UserInputAttemptOutcome::Interrupted);
    let ticket = mailbox
        .reserve_run()
        .expect("the reserve run fixture result is required for this assertion");
    mailbox.attach_attempt_sync(&ticket, CancellationToken::new());
    context.session.user_input_mailbox = Some(mailbox.clone());
    let (bus, mut handles) = EventBus::new(Default::default());
    context.runtime.event_bus = Arc::new(bus);
    crate::agent::stages::receive::run_receive(ReceiveInput {
        context: context.clone(),
    })
    .await
    .expect("the run receive fixture result is required for this assertion");
    context
        .runtime
        .event_bus
        .emit_render(RenderEvent::TextChunk {
            attempt_id: context.attempt_id().clone(),
            agent_id: context.session.agent_id,
            message_id: crate::messages::MessageId::new(),
            chunk: "assistant".into(),
        });
    for input in [&a, &b] {
        let RenderEvent::UserInputDelivered {
            input_id,
            generation,
            content,
            ..
        } = handles.render_rx.recv().await.expect(
            "handles render rx producer must deliver the expected test event before closing",
        )
        else {
            panic!("真实用户气泡必须先于 assistant token");
        };
        assert_eq!(input_id, input.input_id, "逐条接受顺序必须保留");
        assert_eq!(generation, mailbox.generation(), "投递事件绑定同一会话实例");
        assert_eq!(
            content.text_content(),
            input.content.text_content(),
            "内容保留"
        );
    }
    assert!(
        matches!(
            handles.render_rx.recv().await.expect(
                "handles render rx producer must deliver the expected test event before closing"
            ),
            RenderEvent::TextChunk { .. }
        ),
        "assistant 输出在全部用户接收事件之后"
    );
    let transcript = context.session.transcript.read();
    // 选中批次内部按 MQ 的 `enqueued_at, id` 排序，不按 dispatch 请求顺序重排
    // （`docs/design/14-thread-mq.md`「排序与选择」）。
    assert_eq!(
        transcript.entries()[0].message().id().as_uuid().to_string(),
        a.input_id,
        "canonical transcript 与气泡使用同一稳定 ID"
    );
    assert_eq!(
        transcript.entries()[1].message().id().as_uuid().to_string(),
        b.input_id,
        "批次内顺序由 MQ 决定，不受 dispatch 请求顺序影响"
    );
    assert!(
        mailbox.snapshot_sync().items.is_empty(),
        "写入后从待发送区移除"
    );
}

#[tokio::test]
async fn test_receive_enters_reliable_render_fifo_without_reserving_sequence() {
    use crate::agent::events_v2::{EventBus, EventBusConfig, RenderEvent};
    use crate::session::user_input_mailbox::UserInputMailbox;
    use peri_acp_types::session::{EnqueueUserInputRequest, SessionInbox};
    use tokio_util::sync::CancellationToken;

    let mut context = make_context();
    // 生产 stage builder 会写入 canonical session 身份；测试构造器为空，显式补齐。
    context
        .session
        .session_context
        .write()
        .insert("session_id".into(), "session".into());
    let inbox = Arc::new(SessionInbox::new(Arc::new(context.session.queue.clone())));
    let mailbox = UserInputMailbox::new("session".into(), inbox, Arc::new(|_| {}));
    mailbox
        .attach_external_attempt_sync(CancellationToken::new(), false)
        .expect("the attach external attempt sync fixture result is required for this assertion");
    let request = EnqueueUserInputRequest {
        session_id: "session".into(),
        generation: mailbox.generation().into(),
        command_id: "enqueue-first".into(),
        input_id: uuid::Uuid::now_v7().to_string(),
        content: MessageContent::text("问题"),
        original_draft: "问题".into(),
        plugin_selections: Vec::new(),
    };
    mailbox
        .enqueue_sync(&request)
        .expect("the enqueue sync fixture result is required for this assertion");
    mailbox.enter_idle_sync();
    context.session.user_input_mailbox = Some(mailbox.clone());

    // 容量 1：先占满 render 通道，证明交付事件等待容量而不是降级丢弃。
    let (bus, mut handles) = EventBus::new(EventBusConfig {
        render_capacity: 1,
        ..Default::default()
    });
    context.runtime.event_bus = Arc::new(bus);
    context
        .runtime
        .event_bus
        .emit_render(RenderEvent::TextChunk {
            attempt_id: context.attempt_id().clone(),
            agent_id: context.session.agent_id,
            message_id: crate::messages::MessageId::new(),
            chunk: "occupied".into(),
        });

    let receive = crate::agent::stages::receive::run_receive(ReceiveInput {
        context: context.clone(),
    });
    tokio::pin!(receive);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut receive)
            .await
            .is_err(),
        "render 通道满时 Receive 必须等待容量，不得丢弃交付事件"
    );
    assert!(
        matches!(
            handles.render_rx.recv().await.expect(
                "handles render rx producer must deliver the expected test event before closing"
            ),
            RenderEvent::TextChunk { .. }
        ),
        "先释放占位事件"
    );
    receive
        .await
        .expect("the receive fixture result is required for this assertion");

    let RenderEvent::UserInputDelivered { input_id, .. } =
        handles.render_rx.recv().await.expect(
            "handles render rx producer must deliver the expected test event before closing",
        )
    else {
        panic!("交付事件必须进入同一条 render FIFO");
    };
    assert_eq!(input_id, request.input_id, "交付事件与输入身份一致");
    assert!(
        mailbox
            .pending_delivery_notifications()
            .iter()
            .all(|entry| entry.session_seq.is_none()),
        "发布前不得由 Receive 预留序号，序号由 forwarder 发布成功后绑定"
    );
}

#[tokio::test]
async fn test_receive_empty_queue() {
    let ctx = make_context();
    let input = ReceiveInput {
        context: ctx.clone(),
    };
    let output = crate::agent::stages::receive::run_receive(input)
        .await
        .expect("the run receive fixture result is required for this assertion");
    assert_eq!(output.consumed_count, 0);
    assert!(ctx.session.transcript.read().is_empty());
}

#[tokio::test]
async fn test_receive_consumes_prompt() {
    let ctx = make_context();
    ctx.session.queue.push_sync(QueuedMessage::prompt(
        MessageSource::UserInput,
        BaseMessage::human(MessageContent::text("hello")),
    ));

    let input = ReceiveInput {
        context: ctx.clone(),
    };
    let output = crate::agent::stages::receive::run_receive(input)
        .await
        .expect("the run receive fixture result is required for this assertion");
    assert_eq!(output.consumed_count, 1);
    assert_eq!(ctx.session.transcript.read().len(), 1);
}

#[tokio::test]
async fn test_receive_consumes_info_wrapped_in_reminder() {
    let ctx = make_context();
    ctx.session.queue.push_sync(QueuedMessage::info(
        MessageSource::SystemInjected,
        BaseMessage::human(MessageContent::text("system info")),
    ));

    let input = ReceiveInput {
        context: ctx.clone(),
    };
    let output = crate::agent::stages::receive::run_receive(input)
        .await
        .expect("the run receive fixture result is required for this assertion");
    assert_eq!(output.consumed_count, 1);
    assert_eq!(output.wake_up_count, 0);

    let transcript = ctx.session.transcript.read();
    assert_eq!(transcript.len(), 1);
    let content = transcript.entries()[0].message().content();
    assert_eq!(content, "system info");
}

#[tokio::test]
async fn test_receive_consumes_defer() {
    // RCRA：Receive 消费 Defer（不再保留）
    let ctx = make_context();
    ctx.session.queue.push_sync(QueuedMessage::defer(
        MessageSource::SubAgentComplete,
        BaseMessage::human(MessageContent::text("deferred")),
    ));
    ctx.session.queue.push_sync(QueuedMessage::prompt(
        MessageSource::UserInput,
        BaseMessage::human(MessageContent::text("prompt")),
    ));

    let input = ReceiveInput {
        context: ctx.clone(),
    };
    let output = crate::agent::stages::receive::run_receive(input)
        .await
        .expect("the run receive fixture result is required for this assertion");
    // 消费全部（Prompt + Defer）
    assert_eq!(output.consumed_count, 2);
    assert_eq!(output.wake_up_count, 2);
    assert!(ctx.session.queue.is_empty_sync(), "队列应完全排空");
    assert_eq!(ctx.session.transcript.read().len(), 2);
}

#[tokio::test]
async fn test_receive_consumes_prompt_defer_and_info_together() {
    // RCRA：混合队列应全部消费
    let ctx = make_context();
    ctx.session.queue.push_sync(QueuedMessage::prompt(
        MessageSource::UserInput,
        BaseMessage::human(MessageContent::text("p")),
    ));
    ctx.session.queue.push_sync(QueuedMessage::defer(
        MessageSource::SubAgentComplete,
        BaseMessage::human(MessageContent::text("d")),
    ));
    ctx.session.queue.push_sync(QueuedMessage::info(
        MessageSource::SystemInjected,
        BaseMessage::human(MessageContent::text("i")),
    ));

    let input = ReceiveInput {
        context: ctx.clone(),
    };
    let output = crate::agent::stages::receive::run_receive(input)
        .await
        .expect("the run receive fixture result is required for this assertion");
    assert_eq!(output.consumed_count, 3);
    assert!(ctx.session.queue.is_empty_sync());
}

#[tokio::test]
async fn test_receive_exit_on_empty_queue() {
    // RCRA：空队列 → consumed=0 → 退出判断触发
    let ctx = make_context();
    let input = ReceiveInput {
        context: ctx.clone(),
    };
    let output = crate::agent::stages::receive::run_receive(input)
        .await
        .expect("the run receive fixture result is required for this assertion");
    assert_eq!(output.consumed_count, 0);
}

/// M10：hook 的显式停止意图（`continue:false`）经 Receive 唯一出口停止：
/// 消费必须置位 `stop_requested`，且不得按可唤醒消息驱动额外模型请求。
#[tokio::test]
async fn hook_stop_intent_requests_stop_without_waking_the_run() {
    use peri_acp_types::system_reminder::{
        ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
        ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
    };
    let reminder = TrustedSystemReminderFactory::for_producer()
        .construct(SystemReminder {
            version: SYSTEM_REMINDER_VERSION,
            category: ReminderCategory::Lifecycle,
            source: ReminderSource("hook".into()),
            kind: "post_tool_batch_stop".into(),
            severity: ReminderSeverity::Info,
            delivery: ReminderDelivery::Configurable,
            audiences: ReminderAudiences(vec![ReminderAudience::Tui]),
            body: "hook requested stop".into(),
            summary: None,
            metadata: serde_json::json!({}),
        })
        .expect("the construct fixture result is required for this assertion");
    let context = make_context();
    context.session.queue.push_sync(
        QueuedMessage::system_reminder(MessageKind::Info, MessageSource::HookStopIntent, reminder)
            .with_policy(crate::session::MessagePolicy::passive()),
    );

    let output = crate::agent::stages::receive::run_receive(ReceiveInput {
        context: context.clone(),
    })
    .await
    .expect("receive must consume the stop intent");

    assert!(
        output.stop_requested,
        "消费到 HookStopIntent 必须置位停止请求（Receive 是唯一退出口）"
    );
    assert_eq!(
        output.wake_up_count, 0,
        "停止意图不得作为可唤醒消息驱动额外模型请求"
    );
}

fn bound_stop(execution: peri_acp_types::session::ExecutionBinding) -> QueuedMessage {
    use peri_acp_types::system_reminder::{ReminderCategory, ReminderDelivery, ReminderSeverity};
    let reminder = crate::session::producer_reminders::trusted_reminder(
        ReminderCategory::Lifecycle,
        "hook",
        "post_tool_batch_stop",
        ReminderSeverity::Info,
        ReminderDelivery::Configurable,
        "hook requested stop".into(),
        None,
        serde_json::json!({}),
    );
    QueuedMessage::system_reminder(MessageKind::Info, MessageSource::HookStopIntent, reminder)
        .with_policy(peri_acp_types::session::MessagePolicy::stop_current_run(
            execution,
        ))
}

/// 同一执行的 Stop 仍经 Receive 唯一退出口生效。
#[tokio::test]
async fn stop_intent_bound_to_current_execution_stops() {
    let context = make_context();
    let execution = context.session.turn.execution_binding();
    context.session.queue.push_sync(bound_stop(execution));

    let output = crate::agent::stages::receive::run_receive(ReceiveInput {
        context: context.clone(),
    })
    .await
    .expect("the run receive fixture result is required for this assertion");

    assert!(output.stop_requested);
    assert_eq!(output.consumed_count, 1);
    assert_eq!(output.wake_up_count, 0);
    assert!(
        context.session.queue.suppressed_messages().is_empty(),
        "当前执行的 Stop 不得被当作过期消息"
    );
}

/// 同页行在选中与提交之间被其它写者消费（Missing）时继续后续页，不因无进展直接失败。
#[tokio::test]
async fn missing_page_rows_retry_toward_stop_beyond_page() {
    let context = make_context();
    let queue = context.session.queue.clone();
    for i in 0..64 {
        queue.push_sync(QueuedMessage::info(
            MessageSource::McpNotification,
            BaseMessage::human(format!("notification {i}")),
        ));
    }
    queue.push_sync(bound_stop(context.session.turn.execution_binding()));
    let (entered, release) = queue.gate_next_receive();
    let running = tokio::spawn(async move {
        crate::agent::stages::receive::run_receive(ReceiveInput { context }).await
    });
    entered.await.expect("first page receive started");
    queue
        .owner()
        .clear()
        .await
        .expect("rows disappear before commit");
    release.send(()).expect("release receive gate");
    let output = running
        .await
        .expect("receive task joins")
        .expect("missing rows must retry instead of failing the turn");
    assert_eq!(output.consumed_count, 0);
    assert!(!output.stop_requested);
}

/// resume 后新执行收到旧 Stop：抑制、不停新 run、不写 transcript。
#[tokio::test]
async fn stop_intent_from_previous_execution_is_suppressed() {
    let previous = make_context().session.turn.execution_binding();
    let context = make_context();
    assert_ne!(context.session.turn.execution_binding(), previous);
    context.session.queue.push_sync(bound_stop(previous));

    let output = crate::agent::stages::receive::run_receive(ReceiveInput {
        context: context.clone(),
    })
    .await
    .expect("the run receive fixture result is required for this assertion");

    assert!(!output.stop_requested, "旧 Stop 不得终止新执行");
    assert_eq!(output.consumed_count, 1);
    assert_eq!(output.wake_up_count, 0);
    assert_eq!(context.session.queue.suppressed_messages().len(), 1);
    assert!(context.session.transcript.read().is_empty());
}

#[tokio::test]
async fn receive_protocol_event_waits_when_state_channel_is_full() {
    use crate::agent::events_v2::{EventBus, EventBusConfig};
    use peri_acp_types::system_reminder::{
        ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
        ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
    };
    let mut context = make_context();
    let (bus, mut handles) = EventBus::new(EventBusConfig {
        state_capacity: 1,
        ..Default::default()
    });
    context.runtime.event_bus = Arc::new(bus);
    context
        .runtime
        .event_bus
        .emit_state(StateEvent::SyntheticUserMessage {
            attempt_id: context.attempt_id().clone(),
            agent_id: context.session.agent_id,
            text: "占用容量".into(),
        });
    let reminder = TrustedSystemReminderFactory::for_producer()
        .construct(SystemReminder {
            version: SYSTEM_REMINDER_VERSION,
            category: ReminderCategory::Task,
            source: ReminderSource("receive_test".into()),
            kind: "done".into(),
            severity: ReminderSeverity::Info,
            delivery: ReminderDelivery::Configurable,
            audiences: ReminderAudiences(vec![ReminderAudience::Model]),
            body: "任务完成".into(),
            summary: None,
            metadata: serde_json::json!({}),
        })
        .expect("the construct fixture result is required for this assertion");
    context
        .session
        .queue
        .push_sync(QueuedMessage::system_reminder(
            MessageKind::Defer,
            MessageSource::SystemInjected,
            reminder,
        ));
    let receive = crate::agent::stages::receive::run_receive(ReceiveInput {
        context: context.clone(),
    });
    tokio::pin!(receive);
    assert!(
        std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::future::Future::poll(receive.as_mut(), cx).is_pending())
        })
        .await
    );
    assert!(!context.runtime.event_bus.health().dirty);
    handles
        .state_rx
        .recv()
        .await
        .expect("handles state rx producer must deliver the expected test event before closing");
    tokio::time::timeout(std::time::Duration::from_secs(1), receive)
        .await
        .expect("the timeout fixture result is required for this assertion")
        .expect("receive protocol event waits when state channel is full: the completed fixture operation must provide its result payload");
    assert_eq!(drain_system_reminder_events(&mut handles), 1);
    assert!(!context.runtime.event_bus.health().dirty);
}
