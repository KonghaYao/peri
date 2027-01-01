//! 幂等入队的已移交事实：ACP v2 稳定身份的重试应答来源。

use super::{
    deliver_only_input, make_dispatch, make_input, make_mailbox, make_mock_mailbox, record_state,
    MockSessionResources, UserInputAttemptOutcome,
};
use crate::session::user_input_mailbox::UserInputMailbox;
use crate::session::user_input_mailbox::UserInputQueueError;
use peri_acp_types::messages::MessageContent;
use peri_acp_types::messages::MessageId;
use peri_acp_types::session::EnqueueUserInputRequest;
use peri_acp_types::session::MessageQueue;
use peri_acp_types::session::SessionInbox;
use peri_acp_types::session::TakeBackUserInputRequest;
use peri_acp_types::session::UserInputState;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn force_steer_stops_the_old_decision_before_act_without_early_rescheduling() {
    let (mailbox, inbox) = make_mailbox();
    let cancel = CancellationToken::new();
    let ticket = mailbox
        .attach_external_attempt(cancel.clone(), false)
        .await
        .unwrap();
    let model = mailbox.begin_model_request();
    let input = make_input(&mailbox, "replace the old request");
    mailbox.enqueue_at_tool_boundary(&input).await.unwrap();
    let request = make_dispatch(&mailbox, &[&input]);
    let mut dispatch = Box::pin(mailbox.dispatch(&request));

    // While Reason is blocked, cancellation must not start a new turn before
    // dispatch returns. A model response during confirmation must still be discarded.
    assert!(futures::poll!(&mut dispatch).is_pending());
    assert_eq!(inbox.queue().selected_input_ids().len(), 1);
    assert!(!cancel.is_cancelled());
    drop(model);
    assert!(cancel.is_cancelled(), "the old Reason can still enter Act");
    assert!(mailbox.is_steer_interruption(&ticket));
    dispatch.await.unwrap();
}

#[tokio::test]
async fn withdrawal_before_receive_releases_only_the_cancelled_selection() {
    for already_gone in [false, true] {
        let (mailbox, inbox) = make_mailbox();
        let queue = inbox.queue_for_test();
        let cancel = make_input(&mailbox, "cancel before Receive");
        let keep = make_input(&mailbox, "keep this prompt");
        mailbox.enqueue(&cancel).await.unwrap();
        mailbox.enqueue(&keep).await.unwrap();
        mailbox
            .dispatch_non_interrupting(&make_dispatch(&mailbox, &[&cancel, &keep]))
            .await
            .unwrap();
        let cancelled = MessageId::from(uuid::Uuid::parse_str(&cancel.input_id).unwrap());
        let kept = MessageId::from(uuid::Uuid::parse_str(&keep.input_id).unwrap());
        assert!(inbox.queue().selected_input_ids().contains(&cancelled));
        if already_gone {
            // 先从存储删除，让 withdraw 拿到 NotFound。
            queue.cancel_user_input(&cancelled).await.unwrap();
        }
        let receipt = mailbox
            .withdraw_uncommitted(&TakeBackUserInputRequest {
                session_id: cancel.session_id,
                generation: cancel.generation,
                command_id: uuid::Uuid::now_v7().to_string(),
                input_id: cancel.input_id,
            })
            .await
            .unwrap();
        assert_eq!(receipt.taken_back.is_some(), !already_gone);
        assert_eq!(inbox.queue().selected_input_ids(), [kept]);
        let received = queue.drain_all_async().await;
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].message().unwrap().id(), kept);
        assert!(!queue.history_contains(cancelled).await.unwrap());
        assert!(!queue.has_online_obligations());
    }
}

#[tokio::test]
async fn claim_releases_a_retry_published_after_receive_commit() {
    let (mailbox, inbox) = make_mailbox();
    let input = make_input(&mailbox, "retry concurrent with Receive");
    mailbox.enqueue(&input).await.unwrap();
    let ticket = mailbox.reserve_run().unwrap();
    assert!(
        mailbox
            .attach_attempt(&ticket, CancellationToken::new())
            .await
    );
    let queue = inbox.queue_for_test();
    let id = inbox.queue().selected_input_ids()[0];
    // 确定重发的读写分界：读取时还在 MQ，发布时 Receive 已提交，尚未登记 Claimed。
    let retry = inbox.queue().prepare_send(vec![id]).await.unwrap();
    let received = queue.drain_all_async().await;
    assert_eq!(received[0].message().unwrap().id(), id);
    assert!(!queue.has_online_obligations());
    retry.publish_if(|_| {
        record_state(&mailbox, &input.input_id) == Some((UserInputState::Dispatching, true))
    });
    assert_eq!(inbox.queue().selected_input_ids(), [id]);
    mailbox.mark_claimed(&[id]).await;
    assert!(!queue.has_online_obligations());
    let inputs = [(id, input.content)];
    assert_eq!(mailbox.mark_delivered(&inputs).await, [input.input_id]);
    assert!(mailbox.mark_delivered(&inputs).await.is_empty());
    mailbox
        .finish_attempt(&ticket, UserInputAttemptOutcome::Completed)
        .await;
    assert!(mailbox.reserve_run().is_none());
}

#[tokio::test]
async fn retry_between_receive_commit_and_claim_preserves_the_delivery() {
    let (mailbox, inbox) = make_mailbox();
    let input = make_input(&mailbox, "retry during live Receive");
    mailbox.enqueue(&input).await.unwrap();
    let ticket = mailbox.reserve_run().unwrap();
    assert!(
        mailbox
            .attach_attempt(&ticket, CancellationToken::new())
            .await
    );
    let received = inbox.queue_for_test().drain_all_async().await;
    let id = received[0].message().unwrap().id();

    // 已经提交到历史，但 Receive 尚未回报领取。同 ID 的新命令不能清掉交付记录。
    let receipt = mailbox
        .dispatch(&make_dispatch(&mailbox, &[&input]))
        .await
        .unwrap();
    assert_eq!(receipt.results[0].state, UserInputState::Claimed);
    mailbox.mark_claimed(&[id]).await;
    let inputs = [(id, input.content.clone())];
    assert_eq!(mailbox.mark_delivered(&inputs).await, [input.input_id]);
    assert!(mailbox.mark_delivered(&inputs).await.is_empty());
    mailbox
        .finish_attempt(&ticket, UserInputAttemptOutcome::Completed)
        .await;
    assert_eq!(mailbox.pending_delivery_notifications().len(), 1);
    assert!(mailbox.reserve_run().is_none());
}

#[tokio::test]
async fn stop_during_receive_follows_commit_or_takeback_exactly_once() {
    for (take_back, retry_before_delivery) in [(false, false), (false, true), (true, false)] {
        let (mailbox, inbox) = make_mailbox();
        let input = make_input(&mailbox, "stopped while receiving");
        mailbox.enqueue(&input).await.unwrap();
        let ticket = mailbox.reserve_run().unwrap();
        assert!(
            mailbox
                .attach_attempt(&ticket, CancellationToken::new())
                .await
        );
        let queue = inbox.queue_for_test();
        let id = inbox.queue().selected_input_ids()[0];
        let (entered, release) = queue.gate_next_receive();
        let mut receive = Box::pin(queue.drain_all_async());
        assert!(futures::poll!(&mut receive).is_pending());
        entered.await.unwrap();
        mailbox.stop().await;
        assert_eq!(
            mailbox.snapshot().await.items[0].state,
            UserInputState::Queued
        );
        if take_back {
            let receipt = mailbox
                .take_back(&TakeBackUserInputRequest {
                    session_id: input.session_id.clone(),
                    generation: input.generation.clone(),
                    command_id: uuid::Uuid::now_v7().to_string(),
                    input_id: input.input_id.clone(),
                })
                .await
                .unwrap();
            assert!(receipt.taken_back.is_some());
        }

        release.send(()).unwrap();
        let committed = receive.await;
        assert_eq!(queue.history_contains(id).await.unwrap(), !take_back);
        let expected = if take_back {
            assert!(committed.is_empty());
            UserInputState::Withdrawn
        } else {
            assert_eq!(committed[0].message().unwrap().id(), id);
            if retry_before_delivery {
                mailbox.refresh_from_store().await.unwrap();
                let retry = EnqueueUserInputRequest {
                    command_id: uuid::Uuid::now_v7().to_string(),
                    ..input.clone()
                };
                mailbox.enqueue(&retry).await.unwrap();
                let receipt = mailbox
                    .dispatch_non_interrupting(&make_dispatch(&mailbox, &[&retry]))
                    .await
                    .unwrap();
                assert_eq!(receipt.results[0].state, UserInputState::Claimed);
            }
            let inputs = [(id, input.content.clone())];
            mailbox.mark_claimed(&[id]).await;
            assert_eq!(
                mailbox.mark_delivered(&inputs).await,
                std::slice::from_ref(&input.input_id)
            );
            mailbox.mark_claimed(&[id]).await;
            assert!(mailbox.mark_delivered(&inputs).await.is_empty());
            UserInputState::Delivered
        };
        mailbox
            .finish_attempt(&ticket, UserInputAttemptOutcome::Interrupted)
            .await;
        let retry = EnqueueUserInputRequest {
            command_id: uuid::Uuid::now_v7().to_string(),
            ..input
        };
        assert_eq!(
            mailbox.enqueue(&retry).await.unwrap().results[0].state,
            expected
        );
        assert_eq!(
            mailbox.pending_delivery_notifications().len(),
            usize::from(!take_back)
        );
        assert!(mailbox.snapshot().await.items.is_empty());
        assert!(mailbox.reserve_run().is_none());
    }
}

#[tokio::test]
async fn failure_after_stop_cannot_revoke_a_prompt_sent_during_shutdown() {
    let (mailbox, inbox) = make_mailbox();
    let old = mailbox
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    mailbox.stop().await;

    let later = make_input(&mailbox, "independent prompt");
    mailbox.enqueue(&later).await.unwrap();
    let request = make_dispatch(&mailbox, &[&later]);
    let mut sending = Box::pin(mailbox.dispatch_non_interrupting(&request));
    assert!(futures::poll!(&mut sending).is_pending());
    assert_eq!(inbox.queue().selected_input_ids().len(), 1);
    mailbox
        .finish_attempt(&old, UserInputAttemptOutcome::Failed)
        .await;
    assert_eq!(
        sending.await.unwrap().results[0].state,
        UserInputState::Dispatching
    );

    let next = mailbox.reserve_run().expect("prompt survived late failure");
    assert!(next.is_direct_prompt());
    assert!(
        mailbox
            .attach_attempt(&next, CancellationToken::new())
            .await
    );
    deliver_only_input(&mailbox, &inbox, &later).await;
}

#[tokio::test]
async fn failed_attempt_waits_for_stdio_selection_but_stop_can_revoke_it() {
    for stop in [false, true] {
        let (mailbox, inbox) = make_mailbox();
        let cancel = CancellationToken::new();
        let current = mailbox
            .attach_external_attempt(cancel.clone(), false)
            .await
            .unwrap();
        let input = make_input(&mailbox, "next prompt");
        mailbox.enqueue(&input).await.unwrap();
        let (entered, release) = inbox.queue_for_test().gate_next_query();
        let request = make_dispatch(&mailbox, &[&input]);
        let mut dispatch = Box::pin(mailbox.dispatch_non_interrupting(&request));
        assert!(futures::poll!(&mut dispatch).is_pending());
        entered.await.unwrap();
        assert!(inbox.queue().selected_input_ids().is_empty());

        // ready 已包含新请求，MQ 查询尚未返回。旧执行既不能撤回它，也不能抢跑。
        let mut finish =
            Box::pin(mailbox.finish_attempt(&current, UserInputAttemptOutcome::Failed));
        assert!(futures::poll!(&mut finish).is_pending());
        assert!(mailbox.reserve_run().is_none());
        if stop {
            assert!(futures::poll!(Box::pin(mailbox.stop())).is_ready());
            assert!(cancel.is_cancelled());
        }
        release.send(()).unwrap();
        let (receipt, ()) = tokio::join!(dispatch, finish);
        let status = receipt.unwrap().results[0].state;
        if stop {
            assert_eq!(status, UserInputState::Queued);
            assert!(mailbox.reserve_run().is_none());
            assert!(inbox.queue().selected_input_ids().is_empty());
        } else {
            assert_eq!(status, UserInputState::Dispatching);
            let next = mailbox.reserve_run().expect("the new prompt must run");
            assert!(next.is_direct_prompt());
            assert!(
                mailbox
                    .attach_attempt(&next, CancellationToken::new())
                    .await
            );
            deliver_only_input(&mailbox, &inbox, &input).await;
        }
    }
}

#[tokio::test]
async fn failed_stdio_selection_cannot_start_an_attempt_after_failure() {
    let resources = MockSessionResources::new();
    let (mailbox, queue) = make_mock_mailbox(Arc::clone(&resources));
    let current = mailbox
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    let input = make_input(&mailbox, "not yet selected");
    mailbox.enqueue(&input).await.unwrap();
    resources.fail_next_mq_queries(1);
    let result = mailbox
        .dispatch_non_interrupting(&make_dispatch(&mailbox, &[&input]))
        .await;
    assert!(matches!(result, Err(UserInputQueueError::Store(_))));
    mailbox
        .finish_attempt(&current, UserInputAttemptOutcome::Failed)
        .await;
    assert!(mailbox.reserve_run().is_none());
    assert!(queue.take_send_selection().is_empty());
    assert_eq!(
        mailbox.snapshot().await.items[0].state,
        UserInputState::Queued
    );
}

#[tokio::test]
async fn failed_attempt_preserves_later_stdio_selection_but_stop_revokes_it() {
    for (already_received, stopped) in [(true, false), (false, false), (true, true)] {
        let (mailbox, inbox) = make_mailbox();
        let a = make_input(&mailbox, "A");
        mailbox.enqueue(&a).await.unwrap();
        let current = mailbox.reserve_run().unwrap();
        assert!(
            mailbox
                .attach_attempt(&current, CancellationToken::new())
                .await
        );
        if already_received {
            deliver_only_input(&mailbox, &inbox, &a).await;
        }
        let b = make_input(&mailbox, "B");
        mailbox.enqueue(&b).await.unwrap();
        mailbox
            .dispatch_non_interrupting(&make_dispatch(&mailbox, &[&b]))
            .await
            .unwrap();
        if stopped {
            mailbox.stop().await;
        }
        mailbox
            .finish_attempt(&current, UserInputAttemptOutcome::Failed)
            .await;
        if stopped {
            assert!(mailbox.reserve_run().is_none());
            assert!(inbox.queue().selected_input_ids().is_empty());
            continue;
        }
        let next = mailbox.reserve_run().expect("B has its own send selection");
        assert!(next.is_direct_prompt());
        assert!(
            mailbox
                .attach_attempt(&next, CancellationToken::new())
                .await
        );
        deliver_only_input(&mailbox, &inbox, &b).await;
        mailbox
            .finish_attempt(&next, UserInputAttemptOutcome::Completed)
            .await;
        assert!(mailbox.reserve_run().is_none(), "A must not auto-retry");
    }
}

#[tokio::test]
async fn failed_reclaim_never_sends_the_old_input_with_a_later_stdio_prompt() {
    for retry in [true, false] {
        let resources = MockSessionResources::new();
        let (mailbox, queue) = make_mock_mailbox(Arc::clone(&resources));
        let a = make_input(&mailbox, "A");
        mailbox.enqueue(&a).await.unwrap();
        let current = mailbox.reserve_run().unwrap();
        assert!(
            mailbox
                .attach_attempt(&current, CancellationToken::new())
                .await
        );
        let old_id = queue.producer().selected_input_ids()[0];
        let b = make_input(&mailbox, "B");
        mailbox.enqueue(&b).await.unwrap();
        mailbox
            .dispatch_non_interrupting(&make_dispatch(&mailbox, &[&b]))
            .await
            .unwrap();

        // 只让收尾的查询失败。存储恢复后，B 的真实 Receive 必须只移交 B。
        resources.fail_next_mq_queries(1);
        mailbox
            .finish_attempt(&current, UserInputAttemptOutcome::Failed)
            .await;
        let next = mailbox.reserve_run().expect("B still has authority");
        assert!(
            mailbox
                .attach_attempt(&next, CancellationToken::new())
                .await
        );
        let batch = queue.drain_all_async().await;
        assert_eq!(batch.len(), 1);
        let id = batch[0].message().unwrap().id();
        assert_eq!(id.as_uuid().to_string(), b.input_id);
        assert!(!queue.history_contains(old_id).await.unwrap());
        mailbox.mark_claimed(&[id]).await;
        mailbox.mark_delivered(&[(id, b.content)]).await;
        mailbox
            .finish_attempt(&next, UserInputAttemptOutcome::Completed)
            .await;
        assert!(mailbox.reserve_run().is_none());

        if retry {
            mailbox
                .dispatch(&make_dispatch(&mailbox, &[&a]))
                .await
                .unwrap();
            let batch = queue.drain_all_async().await;
            assert_eq!(batch.len(), 1);
            assert_eq!(batch[0].message().unwrap().id(), old_id);
            assert!(queue.history_contains(old_id).await.unwrap());
        } else {
            mailbox.refresh_from_store().await.unwrap();
            assert_eq!(
                record_state(&mailbox, &a.input_id),
                Some((UserInputState::Queued, false))
            );
            let receipt = mailbox
                .take_back(&TakeBackUserInputRequest {
                    session_id: a.session_id,
                    generation: a.generation,
                    command_id: uuid::Uuid::now_v7().to_string(),
                    input_id: a.input_id,
                })
                .await
                .unwrap();
            assert_eq!(receipt.taken_back.unwrap().content, a.content);
            assert!(!queue.history_contains(old_id).await.unwrap());
        }
    }
}

#[tokio::test]
async fn only_explicit_keepgoing_resumes_a_stopped_prompt() {
    let (mailbox, inbox) = make_mailbox();
    let original = make_input(&mailbox, "paused");
    mailbox.enqueue(&original).await.unwrap();
    mailbox.stop().await;
    mailbox.stop().await;

    let task = mailbox
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    assert!(inbox.queue().selected_input_ids().is_empty());
    mailbox
        .finish_attempt(&task, UserInputAttemptOutcome::Completed)
        .await;
    assert!(mailbox.reserve_run().is_none());

    let later = make_input(&mailbox, "new prompt");
    mailbox.enqueue(&later).await.unwrap();
    let next = mailbox.reserve_run().unwrap();
    assert!(
        mailbox
            .attach_attempt(&next, CancellationToken::new())
            .await
    );
    deliver_only_input(&mailbox, &inbox, &later).await;
    mailbox
        .finish_attempt(&next, UserInputAttemptOutcome::Completed)
        .await;
    assert!(mailbox.reserve_run().is_none());

    mailbox
        .attach_external_attempt(CancellationToken::new(), true)
        .await
        .unwrap();
    deliver_only_input(&mailbox, &inbox, &original).await;
}

#[tokio::test]
async fn stopped_selection_is_not_eligible_when_an_independent_task_wakes() {
    let (mailbox, inbox) = make_mailbox();
    let ticket = mailbox
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    let a = make_input(&mailbox, "stopped selection");
    let b = make_input(&mailbox, "unselected Steer");
    for input in [&a, &b] {
        mailbox.enqueue_at_tool_boundary(input).await.unwrap();
    }
    mailbox
        .dispatch(&make_dispatch(&mailbox, &[&a]))
        .await
        .unwrap();
    let old_id = inbox.queue().selected_input_ids()[0];
    mailbox.stop().await;
    mailbox
        .finish_attempt(&ticket, UserInputAttemptOutcome::Interrupted)
        .await;
    mailbox
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    mailbox.select_tool_boundary_inputs().await.unwrap();
    deliver_only_input(&mailbox, &inbox, &b).await;
    assert!(!inbox
        .queue_for_test()
        .history_contains(old_id)
        .await
        .unwrap());
    assert_eq!(
        record_state(&mailbox, &a.input_id),
        Some((UserInputState::Queued, false))
    );
}

#[tokio::test]
async fn dispatch_query_finishing_after_stop_never_republishes_the_selection() {
    let (mailbox, inbox) = make_mailbox();
    let ticket = mailbox
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    let input = make_input(&mailbox, "old command");
    mailbox.enqueue_at_tool_boundary(&input).await.unwrap();
    let request = make_dispatch(&mailbox, &[&input]);
    let queue = inbox.queue_for_test();
    let (entered, release) = queue.gate_next_query();
    let mut dispatch = Box::pin(mailbox.dispatch(&request));
    assert!(futures::poll!(&mut dispatch).is_pending());
    entered.await.unwrap();
    mailbox.stop().await;
    mailbox
        .finish_attempt(&ticket, UserInputAttemptOutcome::Interrupted)
        .await;
    mailbox
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();

    release.send(()).unwrap();
    let result = futures::poll!(&mut dispatch);
    assert!(
        queue.drain_all_async().await.is_empty(),
        "the old send cannot reach Receive"
    );
    let receipt = match result {
        std::task::Poll::Ready(result) => result.unwrap(),
        std::task::Poll::Pending => dispatch.await.unwrap(),
    };
    assert_eq!(receipt.results[0].state, UserInputState::Queued);
}

#[tokio::test]
async fn retried_stdio_prompt_selects_only_its_restored_input_and_does_not_interrupt() {
    let resources = MockSessionResources::new();
    let (original, _) = make_mock_mailbox(Arc::clone(&resources));
    let input = make_input(&original, "same key");
    original.enqueue(&input).await.unwrap();
    original
        .dispatch_non_interrupting(&make_dispatch(&original, &[&input]))
        .await
        .unwrap();
    drop(original);

    let (restarted, queue) = make_mock_mailbox(resources);
    restarted.hydrate().await.unwrap();
    assert!(restarted.reserve_run().is_none());
    let retry = EnqueueUserInputRequest {
        generation: restarted.generation().into(),
        command_id: uuid::Uuid::now_v7().to_string(),
        ..input
    };
    restarted.enqueue(&retry).await.unwrap();
    let cancel = CancellationToken::new();
    let old = restarted
        .attach_external_attempt(cancel.clone(), false)
        .await
        .unwrap();
    let model = restarted.begin_model_request();
    restarted
        .dispatch_non_interrupting(&make_dispatch(&restarted, &[&retry]))
        .await
        .unwrap();
    assert!(!cancel.is_cancelled());
    drop(model);
    restarted
        .finish_attempt(&old, UserInputAttemptOutcome::Completed)
        .await;
    let next = restarted.reserve_run().unwrap();
    assert!(next.is_direct_prompt());
    assert!(
        restarted
            .attach_attempt(&next, CancellationToken::new())
            .await
    );
    let received = queue.drain_all_async().await;
    assert_eq!(received.len(), 1);
    assert_eq!(
        received[0].message().unwrap().id().as_uuid().to_string(),
        retry.input_id
    );
}

/// 重来一遍的调用方（新邮箱、同存储）用同一个 input_id 入队，必须得到已移交事实。
///
/// ACP v2 的幂等键派生稳定 input_id：重连/进程重启后重试同一提交时，邮箱没有
/// 运行期记录，只有存储的 `messages` 行。`Delivered` 是唯一能让适配器立即应答
/// 而不等待永远不会到来的交付事件的结论；`Inserted`/`Existing` 保持原状态。
#[tokio::test]
async fn test_enqueue_of_handed_off_input_reports_delivered() {
    let queue = Arc::new(MessageQueue::new());
    let inbox = Arc::new(SessionInbox::new(Arc::clone(&queue)));
    let first = UserInputMailbox::new("session".into(), inbox.clone(), Arc::new(|_| {}));
    first
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .expect("attach fixture");
    let input = make_input(&first, "幂等提交");
    let receipt = first.enqueue(&input).await.expect("enqueue fixture");
    assert_eq!(
        receipt.results[0].state,
        UserInputState::Queued,
        "首次接纳仍是待发"
    );
    first
        .dispatch(&make_dispatch(&first, &[&input]))
        .await
        .expect("dispatch fixture");
    let received = inbox.queue_for_test().drain_all_sync();
    assert_eq!(received.len(), 1, "移交写入历史");
    drop(first);

    // 新邮箱 = 重连/重启后的调用方：没有任何运行期记录。
    let restarted = UserInputMailbox::new("session".into(), inbox.clone(), Arc::new(|_| {}));
    restarted
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .expect("attach fixture");
    let retry = EnqueueUserInputRequest {
        generation: restarted.generation().into(),
        command_id: uuid::Uuid::now_v7().to_string(),
        ..input
    };
    let receipt = restarted.enqueue(&retry).await.expect("retry fixture");
    assert_eq!(
        receipt.results[0].state,
        UserInputState::Delivered,
        "已移交事实必须如实报告，不能停留在 Unknown"
    );

    // 同一 ID 的同一正文仍是重试；`Existing` 与 `Inserted` 都不改状态。
    let pending = make_input(&restarted, "另一个提交");
    let queued = restarted.enqueue(&pending).await.expect("enqueue fixture");
    assert_eq!(queued.results[0].state, UserInputState::Queued);
    let existing = EnqueueUserInputRequest {
        command_id: uuid::Uuid::now_v7().to_string(),
        ..pending.clone()
    };
    let again = restarted
        .enqueue(&existing)
        .await
        .expect("existing fixture");
    assert_eq!(
        again.results[0].state,
        UserInputState::Queued,
        "仍在 MQ 的同 ID 同正文不改变状态"
    );

    // 同一 ID 不同内容复用稳定身份是冲突，不是一次静默的去重。
    let different = EnqueueUserInputRequest {
        command_id: uuid::Uuid::now_v7().to_string(),
        content: MessageContent::text("改过的正文"),
        original_draft: "改过的正文".into(),
        ..retry
    };
    let error = restarted
        .enqueue(&different)
        .await
        .expect_err("同一 ID 的正文必须一致");
    assert!(
        matches!(error, UserInputQueueError::Store(ref message)
            if message.contains("a different message already uses this id")),
        "{error:?}"
    );
}

#[tokio::test]
async fn refresh_during_prompt_admission_cannot_replace_its_activation_policy() {
    for cancelled in [false, true] {
        let (mailbox, queue) = make_mock_mailbox(MockSessionResources::new());
        let prompt = make_input(&mailbox, "new prompt");
        let mut enqueue = Box::pin(mailbox.enqueue(&prompt));
        assert!(futures::poll!(&mut enqueue).is_pending());
        queue.await_pending_enqueues().await;
        mailbox
            .refresh_from_store()
            .await
            .expect("race with enqueue receipt");
        if cancelled {
            drop(enqueue);
            mailbox
                .refresh_from_store()
                .await
                .expect("recover detached commit");
            assert_eq!(
                record_state(&mailbox, &prompt.input_id),
                Some((UserInputState::Queued, false))
            );
            assert!(mailbox.reserve_run().is_none());
        } else {
            enqueue.await.expect("accept prompt");
            assert!(
                mailbox.reserve_run().is_some(),
                "admitted prompt must activate"
            );
        }
        assert!(mailbox.state.lock().admissions_in_flight.is_empty());
        let retry = mailbox.enqueue(&prompt).await.expect("idempotent retry");
        assert_eq!(retry.snapshot.items.len(), 1);
        assert_eq!(retry.snapshot.items[0].input_id, prompt.input_id);
    }
}

#[tokio::test]
async fn a_steer_queued_during_reservation_cannot_promote_itself() {
    let (mailbox, inbox) = make_mailbox();
    let a = make_input(&mailbox, "A");
    let b = make_input(&mailbox, "B");
    mailbox.enqueue_at_tool_boundary(&a).await.unwrap();
    let selected = mailbox.reserve_run().expect("idle first prompt");
    mailbox.enqueue_at_tool_boundary(&b).await.unwrap();
    assert!(
        mailbox
            .attach_attempt(&selected, CancellationToken::new())
            .await
    );
    deliver_only_input(&mailbox, &inbox, &a).await;
    mailbox
        .finish_attempt(&selected, UserInputAttemptOutcome::Completed)
        .await;
    assert!(mailbox.reserve_run().is_none());
    assert_eq!(
        record_state(&mailbox, &b.input_id),
        Some((UserInputState::Queued, false))
    );
}

#[tokio::test]
async fn idle_enter_behind_a_passive_steer_starts_a_new_prompt() {
    let (mailbox, inbox) = make_mailbox();
    let active = mailbox
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    let a = make_input(&mailbox, "A");
    let b = make_input(&mailbox, "B");
    mailbox.enqueue_at_tool_boundary(&a).await.unwrap();
    mailbox
        .finish_attempt(&active, UserInputAttemptOutcome::Completed)
        .await;

    let receipt = mailbox.enqueue_at_tool_boundary(&b).await.unwrap();
    assert_eq!(receipt.results[0].state, UserInputState::Dispatching);
    let selected = mailbox
        .reserve_run()
        .expect("a passive steer cannot block the new prompt from starting");
    assert!(
        mailbox
            .attach_attempt(&selected, CancellationToken::new())
            .await
    );
    deliver_only_input(&mailbox, &inbox, &b).await;
    assert_eq!(
        record_state(&mailbox, &a.input_id),
        Some((UserInputState::Queued, false))
    );
}

#[tokio::test]
async fn idle_enter_behind_an_old_draft_starts_a_new_prompt() {
    let inbox = Arc::new(SessionInbox::new(Arc::new(MessageQueue::new())));
    let queue = inbox.queue();
    let draft = make_input(
        &UserInputMailbox::new("session".into(), inbox.clone(), Arc::new(|_| {})),
        "old draft",
    );
    queue
        .enqueue(
            peri_acp_types::session::QueuedMessage::prompt(
                peri_acp_types::session::MessageSource::UserInput,
                peri_acp_types::messages::BaseMessage::Human {
                    id: MessageId::from(uuid::Uuid::parse_str(&draft.input_id).unwrap()),
                    content: draft.content.clone(),
                },
            )
            .with_original_draft(draft.original_draft.clone())
            .with_policy(peri_acp_types::session::MessagePolicy::ensure_processing()),
        )
        .await
        .unwrap();
    let restored = UserInputMailbox::new("session".into(), inbox.clone(), Arc::new(|_| {}));
    restored.hydrate().await.unwrap();
    assert_eq!(
        record_state(&restored, &draft.input_id),
        Some((UserInputState::Queued, false))
    );

    let next = make_input(&restored, "new prompt");
    let receipt = restored.enqueue_at_tool_boundary(&next).await.unwrap();
    assert_eq!(receipt.results[0].state, UserInputState::Dispatching);
    let selected = restored
        .reserve_run()
        .expect("an old draft cannot block a new tool-boundary prompt from starting");
    assert!(
        restored
            .attach_attempt(&selected, CancellationToken::new())
            .await
    );
}

#[tokio::test]
async fn reselecting_a_stopped_prompt_does_not_release_a_passive_steer() {
    for (external, restored) in [(false, false), (true, false), (false, true), (true, true)] {
        let (mailbox, inbox) = make_mailbox();
        let prompt = make_input(&mailbox, "send only this prompt");
        let steer = make_input(&mailbox, "leave this in the queue");
        mailbox.enqueue_at_tool_boundary(&prompt).await.unwrap();
        let old = mailbox.reserve_run().unwrap();
        assert!(mailbox.attach_attempt(&old, CancellationToken::new()).await);
        mailbox.enqueue_at_tool_boundary(&steer).await.unwrap();
        mailbox.stop().await;
        mailbox
            .finish_attempt(&old, UserInputAttemptOutcome::Interrupted)
            .await;

        let mailbox = if restored {
            // A keyed stdio retry selects one of several restored inputs.
            let restored = UserInputMailbox::new("session".into(), inbox.clone(), Arc::new(|_| {}));
            restored.hydrate().await.unwrap();
            restored
                .dispatch_non_interrupting(&make_dispatch(&restored, &[&prompt]))
                .await
                .unwrap();
            restored
        } else {
            mailbox
                .dispatch(&make_dispatch(&mailbox, &[&prompt]))
                .await
                .unwrap();
            mailbox
        };
        if external {
            mailbox
                .attach_external_attempt(CancellationToken::new(), false)
                .await
                .unwrap();
        } else {
            let ticket = mailbox.reserve_run().unwrap();
            assert!(
                mailbox
                    .attach_attempt(&ticket, CancellationToken::new())
                    .await
            );
        }
        deliver_only_input(&mailbox, &inbox, &prompt).await;
        assert!(mailbox.pending_steer_ids(&[]).is_empty());
        mailbox.select_tool_boundary_inputs().await.unwrap();
        assert!(inbox.queue().selected_input_ids().is_empty());
        assert_eq!(
            record_state(&mailbox, &steer.input_id),
            Some((UserInputState::Queued, false))
        );
    }
}

#[tokio::test]
async fn stopped_attempt_failure_cannot_revoke_a_new_explicit_dispatch() {
    for (early_exit, acknowledged) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mailbox, inbox) = make_mailbox();
        let old = mailbox
            .attach_external_attempt(CancellationToken::new(), false)
            .await
            .unwrap();
        let input = make_input(&mailbox, "continue after Stop");
        mailbox.enqueue_at_tool_boundary(&input).await.unwrap();
        mailbox.stop().await;

        let request = make_dispatch(&mailbox, &[&input]);
        let mut dispatch = Box::pin(mailbox.dispatch(&request));
        assert!(futures::poll!(&mut dispatch).is_pending());
        assert_eq!(inbox.queue().selected_input_ids().len(), 1);
        if acknowledged {
            dispatch.as_mut().await.unwrap();
            assert!(mailbox.is_steer_interruption(&old));
        }
        if early_exit {
            mailbox.fail_reserved(&old);
        } else {
            mailbox
                .finish_attempt(&old, UserInputAttemptOutcome::Failed)
                .await;
        }
        if !acknowledged {
            dispatch.await.unwrap();
        }
        let next = mailbox
            .reserve_run()
            .expect("new send must survive old failure");
        assert!(
            mailbox
                .attach_attempt(&next, CancellationToken::new())
                .await
        );
        deliver_only_input(&mailbox, &inbox, &input).await;
        mailbox
            .finish_attempt(&next, UserInputAttemptOutcome::Completed)
            .await;
        assert!(mailbox.reserve_run().is_none());
    }
}

#[tokio::test]
async fn retry_of_an_unconfirmed_dispatch_cannot_undo_stop() {
    for abandoned in [false, true] {
        let (mailbox, inbox) = make_mailbox();
        let input = make_input(&mailbox, "original send");
        mailbox.enqueue(&input).await.unwrap();
        let request = make_dispatch(&mailbox, &[&input]);
        let mut sending = Box::pin(mailbox.dispatch(&request));
        assert!(futures::poll!(&mut sending).is_pending());
        assert_eq!(inbox.queue().selected_input_ids().len(), 1);
        mailbox.stop().await;

        let receipt = if abandoned {
            drop(sending);
            mailbox.dispatch(&request).await.unwrap()
        } else {
            let (retry, original) = tokio::join!(mailbox.dispatch(&request), sending);
            assert_eq!(original.unwrap().results[0].state, UserInputState::Queued);
            retry.unwrap()
        };
        assert_eq!(receipt.results[0].state, UserInputState::Queued);
        assert!(inbox.queue().selected_input_ids().is_empty());
        assert!(mailbox.reserve_run().is_none());

        mailbox
            .dispatch(&make_dispatch(&mailbox, &[&input]))
            .await
            .unwrap();
        let next = mailbox.reserve_run().expect("a new command can resend");
        assert!(
            mailbox
                .attach_attempt(&next, CancellationToken::new())
                .await
        );
        deliver_only_input(&mailbox, &inbox, &input).await;
    }
}

#[tokio::test]
async fn uncertain_enqueue_preserves_the_key_for_a_single_retry() {
    for committed in [true, false] {
        let resources = MockSessionResources::new();
        let (mailbox, queue) = make_mock_mailbox(resources.clone());
        let input = make_input(&mailbox, "same identity");
        if committed {
            resources.fail_mq_enqueue_uncertain_after_write(0);
        } else {
            resources.fail_mq_enqueue_uncertain_without_write(0);
        }
        let error = mailbox.enqueue(&input).await.unwrap_err();
        assert!(matches!(error, UserInputQueueError::Unconfirmed(_)));
        assert_eq!(queue.len().await.unwrap(), usize::from(committed));
        let mut other = make_input(&mailbox, "different identity");
        other.command_id.clone_from(&input.command_id);
        assert_eq!(
            mailbox.enqueue(&other).await.unwrap_err(),
            UserInputQueueError::IdentityConflict
        );
        assert!(!mailbox.has_command_receipt(&input.command_id));
        let retry = mailbox.enqueue(&input).await.unwrap();
        assert!(mailbox.has_command_receipt(&input.command_id));
        assert_eq!(retry.snapshot.items.len(), 1);
        assert_eq!(retry.snapshot.items[0].input_id, input.input_id);
        assert_eq!(queue.len().await.unwrap(), 1);
    }
}

#[tokio::test]
async fn abandoned_enqueue_still_owns_its_command_during_the_detached_write() {
    let (mailbox, queue) = make_mock_mailbox(MockSessionResources::new());
    let input = make_input(&mailbox, "detached");
    let mut other = make_input(&mailbox, "different identity");
    other.command_id.clone_from(&input.command_id);
    let mut enqueue = Box::pin(mailbox.enqueue(&input));
    assert!(futures::poll!(&mut enqueue).is_pending());
    drop(enqueue);
    assert_eq!(
        mailbox.enqueue(&other).await.unwrap_err(),
        UserInputQueueError::IdentityConflict
    );
    queue.await_pending_enqueues().await;
    let retry = mailbox.enqueue(&input).await.unwrap();
    assert_eq!(retry.results[0].input_id, input.input_id);
    assert_eq!(queue.len().await.unwrap(), 1);
}
