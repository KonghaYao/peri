use crate::session::user_input_mailbox::window::DELIVERY_JOURNAL_CAPACITY;
use crate::session::user_input_mailbox::window::TERMINAL_CAPACITY;
use crate::session::user_input_mailbox::UserInputMailbox;
use crate::session::user_input_mailbox::UserInputQueueError;
use parking_lot::Mutex;
use peri_acp_types::event_v2::StateEvent;
use peri_acp_types::identity::SessionSeq;
use peri_acp_types::messages::ContentBlock;
use peri_acp_types::messages::MessageContent;
use peri_acp_types::messages::MessageId;
use peri_acp_types::session::EnqueueUserInputRequest;
use peri_acp_types::session::MessageQueue;
use peri_acp_types::session::SessionInbox;
use peri_acp_types::session::TakeBackUserInputRequest;
use peri_acp_types::session::UserInputState;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

fn withdraw(mailbox: &UserInputMailbox, input: &EnqueueUserInputRequest) {
    mailbox
        .take_back_sync(&TakeBackUserInputRequest {
            session_id: input.session_id.clone(),
            generation: input.generation.clone(),
            command_id: uuid::Uuid::now_v7().to_string(),
            input_id: input.input_id.clone(),
        })
        .expect("the take back sync fixture result is required for this assertion");
}

fn fill_withdrawn(mailbox: &UserInputMailbox) {
    for _ in 0..TERMINAL_CAPACITY {
        let input = crate::session::user_input_mailbox::tests::make_input(mailbox, "撤回填充");
        mailbox
            .enqueue_sync(&input)
            .expect("the enqueue sync fixture result is required for this assertion");
        withdraw(mailbox, &input);
    }
}

#[test]
fn terminal_records_release_images_without_losing_delivery_or_identity() {
    for terminal in [UserInputState::Delivered, UserInputState::Withdrawn] {
        let (mailbox, inbox) = crate::session::user_input_mailbox::tests::make_mailbox();
        mailbox
            .attach_external_attempt_sync(CancellationToken::new(), false)
            .expect("the mailbox must have an active attempt");
        let mut input = crate::session::user_input_mailbox::tests::make_input(&mailbox, "图片");
        let image = ContentBlock::image_base64("image/png", "AAAA".repeat(1024));
        input.content = MessageContent::blocks(vec![image]);
        mailbox.enqueue_sync(&input).expect("image accepted");
        if terminal == UserInputState::Delivered {
            mailbox.enter_idle_sync();
            let messages = inbox.queue_for_test().drain_all_sync();
            let message = messages[0].message().expect("image input");
            let id = message.id();
            mailbox.mark_claimed_sync(&[id]);
            let inputs = [(id, message.message_content().clone())];
            let delivered = futures::executor::block_on(mailbox.mark_delivered(&inputs));
            assert_eq!(delivered, vec![input.input_id.clone()]);
            assert_eq!(
                mailbox.pending_delivery_notifications()[0].content.as_ref(),
                &input.content
            );
            mailbox.ack_delivery_notification(&input.input_id);
        } else {
            let request = TakeBackUserInputRequest {
                session_id: input.session_id.clone(),
                generation: input.generation.clone(),
                command_id: uuid::Uuid::now_v7().to_string(),
                input_id: input.input_id.clone(),
            };
            for _ in 0..2 {
                let receipt = mailbox
                    .take_back_sync(&request)
                    .expect("withdraw or replay");
                let returned = receipt
                    .taken_back
                    .expect("withdrawal must return the image");
                assert_eq!(returned.content, input.content);
                assert_eq!(returned.original_draft, input.original_draft);
            }
        }
        assert!(mailbox.pending_delivery_notifications().is_empty());
        {
            let state = mailbox.state.lock();
            let record = &state.records[0];
            assert_eq!(record.state, terminal);
            assert!(record.content.is_empty());
            assert_eq!(record.original_draft.capacity(), 0);
        }
        input.command_id = uuid::Uuid::now_v7().to_string();
        let receipt = mailbox
            .enqueue_sync(&input)
            .expect("same image is a replay");
        assert_eq!(receipt.results[0].state, terminal);
        assert!(inbox.queue_for_test().is_empty_sync());
        input.command_id = uuid::Uuid::now_v7().to_string();
        input.content = MessageContent::text("different");
        assert_eq!(
            mailbox.enqueue_sync(&input).unwrap_err(),
            UserInputQueueError::IdentityConflict
        );
    }
}

#[test]
fn delivery_snapshots_share_image_until_ack_and_keep_their_own_sequence() {
    let (mailbox, inbox) = crate::session::user_input_mailbox::tests::make_mailbox();
    mailbox
        .attach_external_attempt_sync(CancellationToken::new(), false)
        .expect("active attempt");
    let mut input = crate::session::user_input_mailbox::tests::make_input(&mailbox, "图片");
    input.content = MessageContent::blocks(vec![ContentBlock::image_base64(
        "image/png",
        "AAAA".repeat(65_536),
    )]);
    mailbox.enqueue_sync(&input).expect("image accepted");
    mailbox.enter_idle_sync();
    let messages = inbox.queue_for_test().drain_all_sync();
    let message = messages[0].message().expect("image input");
    let id = message.id();
    mailbox.mark_claimed_sync(&[id]);
    let inputs = [(id, message.message_content().clone())];
    let delivered = futures::executor::block_on(mailbox.mark_delivered(&inputs));
    assert_eq!(delivered, vec![input.input_id.clone()]);

    let before = mailbox.pending_delivery_notifications();
    let sequence = SessionSeq::initial();
    mailbox.bind_delivery_sequence(&input.input_id, sequence);
    for _ in 0..32 {
        let next = mailbox.pending_delivery_notifications();
        assert_eq!(next[0].session_seq, Some(sequence));
        assert!(Arc::ptr_eq(&before[0].content, &next[0].content));
    }
    assert_eq!(before[0].session_seq, None);
    let retained = Arc::downgrade(&before[0].content);
    drop(before);
    assert!(
        retained.upgrade().is_some(),
        "unacknowledged image must survive"
    );
    mailbox.ack_delivery_notification(&input.input_id);
    assert!(
        retained.upgrade().is_none(),
        "ack must release the journal image"
    );
}

#[test]
fn overflow_preserves_delivered_and_withdrawn_identity() {
    for terminal in [UserInputState::Delivered, UserInputState::Withdrawn] {
        let (mailbox, inbox) = crate::session::user_input_mailbox::tests::make_mailbox();
        mailbox
            .attach_external_attempt_sync(CancellationToken::new(), false)
            .expect(
                "the attach external attempt sync fixture result is required for this assertion",
            );
        let mut input =
            crate::session::user_input_mailbox::tests::make_input(&mailbox, "只执行一次");
        mailbox
            .enqueue_sync(&input)
            .expect("the enqueue sync fixture result is required for this assertion");
        if terminal == UserInputState::Delivered {
            mailbox.enter_idle_sync();
            let messages = inbox.queue_for_test().drain_all_sync();
            let id = messages[0]
                .message()
                .expect("the fixture entry must contain a message payload")
                .id();
            mailbox.mark_claimed_sync(&[id]);
            mailbox.mark_delivered_sync(&[id]);
        } else {
            withdraw(&mailbox, &input);
        }
        fill_withdrawn(&mailbox);
        assert!(!mailbox
            .snapshot_sync()
            .terminal_items
            .iter()
            .any(|item| item.input_id == input.input_id));
        input.command_id = uuid::Uuid::now_v7().to_string();
        let receipt = mailbox
            .enqueue_sync(&input)
            .expect("the enqueue sync fixture result is required for this assertion");
        assert_eq!(receipt.results[0].state, terminal);
        assert!(receipt.snapshot.items.is_empty());
        mailbox.enter_idle_sync();
        assert!(inbox.queue_for_test().is_empty_sync());
        input.command_id = uuid::Uuid::now_v7().to_string();
        input.content = MessageContent::text("更换载荷");
        assert_eq!(
            mailbox.enqueue_sync(&input).unwrap_err(),
            UserInputQueueError::IdentityConflict
        );
    }
}

#[test]
fn old_enqueue_new_delivery_survives_overflow_and_lost_event() {
    let snapshots = Arc::new(Mutex::new(Vec::new()));
    let captured = snapshots.clone();
    let inbox = Arc::new(SessionInbox::new(Arc::new(MessageQueue::new())));
    let mailbox = UserInputMailbox::new(
        "session".into(),
        inbox.clone(),
        Arc::new(move |event| {
            if let StateEvent::UserInputQueueChanged { snapshot, .. } = event {
                captured.lock().push(snapshot);
            }
        }),
    );
    mailbox
        .attach_external_attempt_sync(CancellationToken::new(), false)
        .expect("the attach external attempt sync fixture result is required for this assertion");
    let input =
        crate::session::user_input_mailbox::tests::make_input(&mailbox, "最早入队，最后交付");
    mailbox
        .enqueue_sync(&input)
        .expect("the enqueue sync fixture result is required for this assertion");
    fill_withdrawn(&mailbox);
    snapshots.lock().clear();
    mailbox.enter_idle_sync();
    let messages = inbox.queue_for_test().drain_all_sync();
    let id = messages[0]
        .message()
        .expect("the fixture entry must contain a message payload")
        .id();
    mailbox.mark_claimed_sync(&[id]);
    mailbox.mark_delivered_sync(&[id]);
    assert!(snapshots.lock().iter().any(|snapshot| snapshot
        .terminal_items
        .iter()
        .any(|item| item.input_id == input.input_id)));
    // 丢弃所有发布事件后，轮询仍保留最后交付项，而不是按 enqueue 顺序挤掉它。
    snapshots.lock().clear();
    let snapshot = mailbox.snapshot_sync();
    assert_eq!(snapshot.terminal_items.len(), TERMINAL_CAPACITY);
    assert_eq!(
        snapshot
            .terminal_items
            .last()
            .expect("snapshot terminal items fixture must contain the expected element")
            .input_id,
        input.input_id
    );
}

#[test]
fn same_batch_delivery_uses_receive_order_not_enqueue_order() {
    let (mailbox, _) = crate::session::user_input_mailbox::tests::make_mailbox();
    mailbox
        .attach_external_attempt_sync(CancellationToken::new(), false)
        .expect("the attach external attempt sync fixture result is required for this assertion");
    let a = crate::session::user_input_mailbox::tests::make_input(&mailbox, "A");
    let b = crate::session::user_input_mailbox::tests::make_input(&mailbox, "B");
    mailbox
        .enqueue_sync(&a)
        .expect("the enqueue sync fixture result is required for this assertion");
    mailbox
        .enqueue_sync(&b)
        .expect("the enqueue sync fixture result is required for this assertion");
    mailbox
        .dispatch_sync(&crate::session::user_input_mailbox::tests::make_dispatch(
            &mailbox,
            &[&b],
        ))
        .expect("the dispatch sync fixture result is required for this assertion");
    mailbox
        .dispatch_sync(&crate::session::user_input_mailbox::tests::make_dispatch(
            &mailbox,
            &[&a],
        ))
        .expect("the dispatch sync fixture result is required for this assertion");
    let ids: Vec<_> = [&b, &a]
        .iter()
        .map(|input| {
            MessageId::from(
                uuid::Uuid::parse_str(&input.input_id)
                    .expect("the parse str fixture result is required for this assertion"),
            )
        })
        .collect();
    mailbox.mark_claimed_sync(&ids);
    assert_eq!(
        mailbox.mark_delivered_sync(&ids),
        vec![b.input_id.clone(), a.input_id.clone()]
    );
    assert_eq!(
        mailbox
            .pending_delivery_notifications()
            .iter()
            .map(|item| item.input_id.clone())
            .collect::<Vec<_>>(),
        vec![b.input_id.clone(), a.input_id.clone()],
        "交付日志必须按 Receive 实际消费顺序，而不是入队顺序"
    );
    mailbox.ack_delivery_notification(&b.input_id);
    assert_eq!(
        mailbox
            .pending_delivery_notifications()
            .iter()
            .map(|item| item.input_id.clone())
            .collect::<Vec<_>>(),
        vec![a.input_id.clone()],
        "ack 只移除已推送项，不改变剩余顺序"
    );
    assert!(
        mailbox.mark_delivered_sync(&ids).is_empty(),
        "重复确认不得重复进入交付日志"
    );
    assert_eq!(
        mailbox
            .snapshot_sync()
            .terminal_items
            .iter()
            .map(|item| item.input_id.clone())
            .collect::<Vec<_>>(),
        vec![b.input_id, a.input_id]
    );
}

#[test]
fn delivery_journal_admission_rejects_before_claim_and_recovers_after_ack() {
    let (mailbox, inbox) = crate::session::user_input_mailbox::tests::make_mailbox();
    mailbox
        .attach_external_attempt_sync(CancellationToken::new(), false)
        .expect("the attach external attempt sync fixture result is required for this assertion");
    for index in 0..DELIVERY_JOURNAL_CAPACITY {
        let input = crate::session::user_input_mailbox::tests::make_input(
            &mailbox,
            &format!("交付 {index}"),
        );
        mailbox
            .enqueue_sync(&input)
            .expect("the enqueue sync fixture result is required for this assertion");
        mailbox.enter_idle_sync();
        let messages = inbox.queue_for_test().drain_all_sync();
        let id = messages[0]
            .message()
            .expect("the fixture entry must contain a message payload")
            .id();
        mailbox.mark_claimed_sync(&[id]);
        assert_eq!(mailbox.mark_delivered_sync(&[id]).len(), 1);
    }
    // 日志已满：新输入在 enqueue 准入处被拒绝，尚未进入 MQ/Claimed。
    let rejected = crate::session::user_input_mailbox::tests::make_input(&mailbox, "准入拒绝输入");
    assert_eq!(
        mailbox.enqueue_sync(&rejected).unwrap_err(),
        UserInputQueueError::Capacity,
        "日志容量必须在消费前拒绝，不能留下 Claimed"
    );
    assert!(
        inbox.queue_for_test().is_empty_sync(),
        "拒绝的输入不能交接给 MQ"
    );
    assert!(
        !mailbox
            .snapshot_sync()
            .items
            .iter()
            .any(|item| item.input_id == rejected.input_id),
        "拒绝的输入不能进入队列投影"
    );

    // 客户端恢复：泵确认旧日志后，槽位释放，同一输入可以正常准入、消费并交付。
    let pending = mailbox.pending_delivery_notifications();
    assert_eq!(pending.len(), DELIVERY_JOURNAL_CAPACITY);
    for item in pending {
        mailbox.ack_delivery_notification(&item.input_id);
    }
    mailbox
        .enqueue_sync(&rejected)
        .expect("the enqueue sync fixture result is required for this assertion");
    mailbox.enter_idle_sync();
    let messages = inbox.queue_for_test().drain_all_sync();
    let rejected_id = messages[0]
        .message()
        .expect("the fixture entry must contain a message payload")
        .id();
    mailbox.mark_claimed_sync(&[rejected_id]);
    assert_eq!(
        mailbox.mark_delivered_sync(&[rejected_id]),
        vec![rejected.input_id]
    );
    assert_eq!(mailbox.pending_delivery_notifications().len(), 1);
}

#[test]
fn unpublished_terminal_cannot_be_evicted() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let blocked = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let release = Arc::new(std::sync::Barrier::new(2));
    let callback_release = release.clone();
    let callback_blocked = blocked.clone();
    let snapshots = Arc::new(Mutex::new(Vec::new()));
    let captured = snapshots.clone();
    let inbox = Arc::new(SessionInbox::new(Arc::new(MessageQueue::new())));
    let mailbox = UserInputMailbox::new(
        "session".into(),
        inbox.clone(),
        Arc::new(move |event| {
            if let StateEvent::UserInputQueueChanged { snapshot, .. } = event {
                if snapshot
                    .terminal_items
                    .iter()
                    .any(|item| item.state == UserInputState::Delivered)
                    && !callback_blocked.swap(true, Ordering::SeqCst)
                {
                    entered_tx.send(()).expect(
                        "entered tx send test receiver must remain available for this delivery",
                    );
                    callback_release.wait();
                }
                captured.lock().push(snapshot);
            }
        }),
    );
    mailbox
        .attach_external_attempt_sync(CancellationToken::new(), false)
        .expect("the attach external attempt sync fixture result is required for this assertion");
    let input = crate::session::user_input_mailbox::tests::make_input(&mailbox, "等待首次发布");
    mailbox
        .enqueue_sync(&input)
        .expect("the enqueue sync fixture result is required for this assertion");
    mailbox.enter_idle_sync();
    let messages = inbox.queue_for_test().drain_all_sync();
    let id = messages[0]
        .message()
        .expect("the fixture entry must contain a message payload")
        .id();
    mailbox.mark_claimed_sync(&[id]);
    let delivering = mailbox.clone();
    let thread = std::thread::spawn(move || delivering.mark_delivered_sync(&[id]));
    entered_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("the recv timeout fixture result is required for this assertion");
    // 第一次发布仍阻塞。后续快照必须先携带该终态，才允许它被淘汰。
    fill_withdrawn(&mailbox);
    let observed = snapshots.lock().iter().any(|snapshot| {
        snapshot
            .terminal_items
            .iter()
            .any(|item| item.input_id == input.input_id)
    });
    release.wait();
    thread
        .join()
        .expect("thread join test worker must complete without panicking");
    assert!(observed, "并发终结不能在首次快照发布之前挤掉旧终态");
    assert_eq!(
        mailbox.snapshot_sync().terminal_items.len(),
        TERMINAL_CAPACITY
    );
}

#[test]
fn terminal_identity_ledger_is_bounded() {
    let (mailbox, _) = crate::session::user_input_mailbox::tests::make_mailbox();
    let mut state = mailbox.state.lock();
    let total = super::super::window::TERMINAL_IDENTITY_CAPACITY + 5;
    let mut ids = Vec::with_capacity(total);
    for index in 0..total {
        let id = uuid::Uuid::now_v7();
        super::super::window::retain_terminal(
            &mut state,
            &id.to_string(),
            Some((index as u64, UserInputState::Withdrawn)),
        );
        ids.push(id);
    }
    assert_eq!(
        state.terminal_identities.len(),
        super::super::window::TERMINAL_IDENTITY_CAPACITY
    );
    assert!(!state.terminal_identities.contains_key(&ids[0]));
    assert!(state
        .terminal_identities
        .contains_key(ids.last().expect("at least one id")));
    assert_eq!(
        state.terminal_order.len(),
        super::super::window::TERMINAL_IDENTITY_CAPACITY
    );
}

#[test]
fn command_receipts_and_taken_back_bodies_are_bounded() {
    let (mailbox, _) = crate::session::user_input_mailbox::tests::make_mailbox();
    let mut state = mailbox.state.lock();
    let total = super::super::window::COMMAND_CAPACITY + 10;
    for index in 0..total {
        let input = peri_acp_types::session::UserInput {
            input_id: uuid::Uuid::now_v7().to_string(),
            content: MessageContent::text(format!("draft {index}")),
            original_draft: format!("draft {index}"),
            plugin_selections: Vec::new(),
        };
        super::super::state::remember_command(
            &mut state,
            &format!("cmd-{index}"),
            index as u64,
            Vec::new(),
            Some(input),
        );
    }
    assert_eq!(state.commands.len(), super::super::window::COMMAND_CAPACITY);
    assert_eq!(
        state.command_order.len(),
        super::super::window::COMMAND_CAPACITY
    );
    assert!(!state.commands.contains_key("cmd-0"));
    assert!(state.commands.contains_key(&format!("cmd-{}", total - 1)));
    let retained_drafts = state
        .commands
        .values()
        .filter(|receipt| receipt.taken_back.is_some())
        .count();
    assert_eq!(retained_drafts, super::super::window::TAKEN_BACK_CAPACITY);
    let cleared = format!(
        "cmd-{}",
        total - super::super::window::TAKEN_BACK_CAPACITY - 1
    );
    assert!(state
        .commands
        .get(&cleared)
        .is_some_and(|receipt| receipt.taken_back.is_none()));
    assert!(state
        .commands
        .get(&format!("cmd-{}", total - 1))
        .is_some_and(|receipt| {
            receipt
                .taken_back
                .as_ref()
                .is_some_and(|draft| draft.original_draft == format!("draft {}", total - 1))
        }));
}

#[test]
fn withdrawn_identity_survives_record_pruned_before_settle() {
    let (mailbox, _) = crate::session::user_input_mailbox::tests::make_mailbox();
    let mut input = crate::session::user_input_mailbox::tests::make_input(&mailbox, "撤回竞态");
    mailbox.enqueue_sync(&input).unwrap();
    let mut state = mailbox.state.lock();
    let fingerprint = state
        .records
        .iter()
        .find(|record| record.input_id == input.input_id)
        .expect("待发记录必须存在")
        .fingerprint;
    // 模拟 take_back 等待 MQ 取消期间，refresh_from_store 先清掉了 Queued 记录。
    state.records.clear();
    super::super::window::retain_terminal(
        &mut state,
        &input.input_id,
        Some((fingerprint, UserInputState::Withdrawn)),
    );
    let input_uuid = uuid::Uuid::parse_str(&input.input_id).unwrap();
    assert_eq!(
        state
            .terminal_identities
            .get(&input_uuid)
            .map(|identity| identity.state),
        Some(UserInputState::Withdrawn),
        "记录缺失时仍须用取消条目身份写入 Withdrawn"
    );
    drop(state);

    input.command_id = uuid::Uuid::now_v7().to_string();
    let receipt = mailbox.enqueue_sync(&input).unwrap();
    assert_eq!(receipt.results[0].state, UserInputState::Withdrawn);
    assert!(
        receipt.snapshot.items.is_empty(),
        "已撤回的 ID 不能重新进入待发投影"
    );
}

#[tokio::test]
async fn identity_conflict_after_insert_removes_the_queued_row() {
    let (mailbox, inbox) = crate::session::user_input_mailbox::tests::make_mailbox();
    let input = crate::session::user_input_mailbox::tests::make_input(&mailbox, "身份冲突竞态");
    let (entered, release) = inbox.queue_for_test().gate_next_enqueue();
    let enqueue_mailbox = mailbox.clone();
    let enqueue_input = input.clone();
    let task = tokio::spawn(async move { enqueue_mailbox.enqueue(&enqueue_input).await });
    entered.await.expect("enqueue reaches the MQ gate");
    // 等待期间写入同一 input_id 但指纹不同的终态身份：本调用已插入的行必须撤回，
    // 不能让调用方收到 IdentityConflict 后该行仍可被 Receive 消费。
    let conflicting_fingerprint = super::super::state::fingerprint_for(
        &input.input_id,
        &input.content,
        &input.original_draft,
        &input.plugin_selections,
    )
    .wrapping_add(1);
    super::super::window::retain_terminal(
        &mut mailbox.state.lock(),
        &input.input_id,
        Some((conflicting_fingerprint, UserInputState::Withdrawn)),
    );
    release.send(()).expect("release the enqueue gate");

    let error = task
        .await
        .expect("enqueue task joins")
        .expect_err("stored identity mismatch must reject the enqueue");
    assert_eq!(error, UserInputQueueError::IdentityConflict);
    assert!(
        inbox.queue_for_test().is_empty_sync(),
        "the MQ row inserted by this call must be cancelled before returning"
    );
    assert!(
        mailbox
            .state
            .lock()
            .records
            .iter()
            .all(|record| record.input_id != input.input_id),
        "身份冲突不得留下待发记录"
    );
}

#[tokio::test]
async fn enqueue_racing_with_withdrawal_does_not_resurrect_input() {
    let (mailbox, inbox) = crate::session::user_input_mailbox::tests::make_mailbox();
    let input = crate::session::user_input_mailbox::tests::make_input(&mailbox, "撤回竞态");
    let (entered, release) = inbox.queue_for_test().gate_next_enqueue();
    let enqueue_mailbox = mailbox.clone();
    let enqueue_input = input.clone();
    let task = tokio::spawn(async move { enqueue_mailbox.enqueue(&enqueue_input).await });
    entered.await.expect("enqueue reaches the MQ gate");
    // 模拟 take_back 在 enqueue 等待 MQ 期间完成：Queued 记录被清理，终态身份已写入。
    let fingerprint = super::super::state::fingerprint_for(
        &input.input_id,
        &input.content,
        &input.original_draft,
        &input.plugin_selections,
    );
    super::super::window::retain_terminal(
        &mut mailbox.state.lock(),
        &input.input_id,
        Some((fingerprint, UserInputState::Withdrawn)),
    );
    release.send(()).expect("release the enqueue gate");

    let receipt = task
        .await
        .expect("enqueue task joins")
        .expect("enqueue reports the terminal identity");
    assert_eq!(receipt.results[0].state, UserInputState::Withdrawn);
    assert!(receipt.snapshot.items.is_empty());
    assert!(mailbox
        .state
        .lock()
        .records
        .iter()
        .all(|record| record.input_id != input.input_id));
    assert!(
        inbox.queue_for_test().is_empty_sync(),
        "the MQ row inserted by the racing enqueue must be cancelled"
    );
}
