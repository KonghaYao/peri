#[tokio::test]
async fn late_steer_ack_cannot_expand_an_explicit_selection_during_act() {
    for retry in [false, true] {
        let (mailbox, queue) = make_mock_mailbox(MockSessionResources::new());
        mailbox
            .attach_external_attempt(CancellationToken::new(), false)
            .await
            .unwrap();
        let selected = make_input(&mailbox, "send this one");
        mailbox.enqueue_at_tool_boundary(&selected).await.unwrap();
        let pending = make_input(&mailbox, "still awaiting acknowledgement");
        let mut admission = Box::pin(mailbox.enqueue_at_tool_boundary(&pending));
        assert!(futures::poll!(&mut admission).is_pending());
        queue.await_pending_enqueues().await;
        mailbox
            .dispatch(&make_dispatch(&mailbox, &[&selected]))
            .await
            .unwrap();
        if retry {
            drop(admission);
            mailbox.refresh_from_store().await.unwrap();
            mailbox.enqueue_at_tool_boundary(&pending).await.unwrap();
        } else {
            admission.await.unwrap();
        }

        mailbox.select_tool_boundary_inputs().await.unwrap();
        let batch = queue.drain_all_async().await;
        assert_eq!(batch.len(), 1);
        let id = batch[0].message().unwrap().id();
        assert_eq!(id.as_uuid().to_string(), selected.input_id);
        mailbox.mark_claimed(&[id]).await;
        mailbox.mark_delivered(&[(id, selected.content)]).await;
        assert!(mailbox.pending_steer_ids(&[]).is_empty());
        assert_eq!(
            record_state(&mailbox, &pending.input_id),
            Some((UserInputState::Queued, false))
        );
        let fresh = make_input(&mailbox, "new steer after selection");
        mailbox.enqueue_at_tool_boundary(&fresh).await.unwrap();
        mailbox.select_tool_boundary_inputs().await.unwrap();
        let batch = queue.drain_all_async().await;
        assert_eq!(batch.len(), 1);
        assert_eq!(
            batch[0].message().unwrap().id().as_uuid().to_string(),
            fresh.input_id
        );
    }
}

#[tokio::test]
async fn retrying_enter_after_an_attempt_ends_cannot_turn_steer_into_prompt() {
    for committed in [false, true] {
        for stopped in [false, true] {
            let resources = MockSessionResources::new();
            let (mailbox, queue) = make_mock_mailbox(resources.clone());
            let active = mailbox
                .attach_external_attempt(CancellationToken::new(), false)
                .await
                .unwrap();
            let input = make_input(&mailbox, "queued while running");
            if committed {
                resources.fail_mq_enqueue_uncertain_after_write(0);
            } else {
                resources.fail_mq_enqueue_uncertain_without_write(0);
            }
            assert!(matches!(
                mailbox.enqueue_at_tool_boundary(&input).await,
                Err(UserInputQueueError::Unconfirmed(_))
            ));
            if stopped {
                mailbox.stop().await;
            }
            mailbox
                .finish_attempt(&active, UserInputAttemptOutcome::Completed)
                .await;
            let retry = mailbox.enqueue_at_tool_boundary(&input).await.unwrap();
            assert_eq!(retry.results[0].state, UserInputState::Queued);
            assert_eq!(queue.len().await.unwrap(), 1);
            assert!(mailbox.reserve_run().is_none());
        }
    }
}

#[tokio::test]
async fn stop_revokes_both_pending_and_retried_prompt_admissions() {
    for abandoned in [false, true] {
        let (mailbox, queue) = make_mock_mailbox(MockSessionResources::new());
        let input = make_input(&mailbox, "late prompt");
        let mut pending = Box::pin(mailbox.enqueue(&input));
        assert!(futures::poll!(&mut pending).is_pending());
        queue.await_pending_enqueues().await;
        mailbox.stop().await;
        let receipt = if abandoned {
            drop(pending);
            mailbox.enqueue(&input).await.unwrap()
        } else {
            pending.await.unwrap()
        };
        assert_eq!(receipt.results[0].state, UserInputState::Queued);
        assert!(mailbox.reserve_run().is_none());
        assert_eq!(queue.len().await.unwrap(), 1);
        mailbox
            .dispatch(&make_dispatch(&mailbox, &[&input]))
            .await
            .unwrap();
        assert!(mailbox.reserve_run().is_some());
    }
}

#[tokio::test]
async fn retried_idle_prompt_keeps_its_original_admission_without_stop() {
    for committed in [false, true] {
        let resources = MockSessionResources::new();
        let (mailbox, queue) = make_mock_mailbox(resources.clone());
        let input = make_input(&mailbox, "idle prompt");
        if committed {
            resources.fail_mq_enqueue_uncertain_after_write(0);
        } else {
            resources.fail_mq_enqueue_uncertain_without_write(0);
        }
        assert!(matches!(
            mailbox.enqueue_at_tool_boundary(&input).await,
            Err(UserInputQueueError::Unconfirmed(_))
        ));
        let retry = mailbox.enqueue_at_tool_boundary(&input).await.unwrap();
        assert_eq!(retry.results[0].state, UserInputState::Dispatching);
        assert_eq!(queue.len().await.unwrap(), 1);
        assert!(mailbox.reserve_run().is_some());
        assert!(mailbox.reserve_run().is_none());
    }
}

#[tokio::test]
async fn snapshot_before_enqueue_retry_does_not_authorize_an_unrelated_task() {
    for stop in [false, true] {
        let resources = MockSessionResources::new();
        let (mailbox, queue) = make_mock_mailbox(resources.clone());
        let input = make_input(&mailbox, "lost acknowledgement");
        resources.fail_mq_enqueue_uncertain_after_write(0);
        assert!(matches!(
            mailbox.enqueue_at_tool_boundary(&input).await,
            Err(UserInputQueueError::Unconfirmed(_))
        ));
        if stop {
            mailbox.stop().await;
        }
        mailbox.refresh_from_store().await.unwrap();
        assert_eq!(
            mailbox.snapshot().await.items[0].state,
            UserInputState::Queued
        );
        assert!(mailbox.reserve_run().is_none());
        let retry = mailbox.enqueue_at_tool_boundary(&input).await.unwrap();
        if stop {
            assert_eq!(retry.results[0].state, UserInputState::Queued);
            mailbox
                .attach_external_attempt(CancellationToken::new(), false)
                .await
                .unwrap();
            mailbox.select_tool_boundary_inputs().await.unwrap();
            assert!(queue.producer().selected_input_ids().is_empty());
            assert_eq!(
                mailbox.snapshot().await.items[0].state,
                UserInputState::Queued
            );
        } else {
            assert_eq!(retry.results[0].state, UserInputState::Dispatching);
            assert!(mailbox.reserve_run().is_some());
        }
    }
}

#[tokio::test]
async fn stopped_selection_needs_reselection_after_reloading_sqlite() {
    let session = crate::session::test_resources::TestSession::open().await;
    let inbox = Arc::new(SessionInbox::new(Arc::new(session.queue())));
    let mailbox = UserInputMailbox::new("session".into(), inbox, Arc::new(|_| {}));
    let ticket = mailbox
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    let stopped = make_input(&mailbox, "do not send");
    mailbox.enqueue_at_tool_boundary(&stopped).await.unwrap();
    mailbox
        .dispatch(&make_dispatch(&mailbox, &[&stopped]))
        .await
        .unwrap();
    mailbox.stop().await;
    mailbox
        .finish_attempt(&ticket, UserInputAttemptOutcome::Interrupted)
        .await;
    drop(mailbox);

    let inbox = Arc::new(SessionInbox::new(Arc::new(session.queue())));
    let restored = UserInputMailbox::new("session".into(), inbox.clone(), Arc::new(|_| {}));
    restored.hydrate().await.unwrap();
    let task = restored
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    assert!(restored.pending_steer_ids(&[]).is_empty());
    restored.select_tool_boundary_inputs().await.unwrap();
    assert!(inbox.queue().selected_input_ids().is_empty());
    assert_eq!(restored.snapshot().await.items[0].input_id, stopped.input_id);

    let fresh = make_input(&restored, "current steer");
    restored.enqueue_at_tool_boundary(&fresh).await.unwrap();
    restored.select_tool_boundary_inputs().await.unwrap();
    deliver_only_input(&restored, &inbox, &fresh).await;
    restored
        .finish_attempt(&task, UserInputAttemptOutcome::Completed)
        .await;
    restored
        .dispatch(&make_dispatch(&restored, &[&stopped]))
        .await
        .unwrap();
    let ticket = restored.reserve_run().unwrap();
    assert!(
        restored
            .attach_attempt(&ticket, CancellationToken::new())
            .await
    );
    deliver_only_input(&restored, &inbox, &stopped).await;
}

#[tokio::test]
async fn only_a_recovered_child_can_pick_up_its_unread_delegation() {
    use peri_acp_types::session::QueuedMessage;

    fn direct(text: &str) -> QueuedMessage {
        QueuedMessage::prompt(MessageSource::UserInput, BaseMessage::human(text))
    }

    let session = crate::session::test_resources::TestSession::open().await;
    let queue = session.queue();
    let instruction = direct("delegated work");
    let id = instruction.id();
    // spawn / resume 已接纳，但首次 Receive 前进程退出。其他行不是该任务的指令。
    for row in [
        direct("interactive").with_original_draft("interactive"),
        direct("editor without text").with_original_draft(""),
        direct(""),
        instruction,
    ] {
        queue.enqueue_sent(row).await.unwrap();
    }
    drop(queue);

    let inbox = Arc::new(SessionInbox::new(Arc::new(session.queue())));
    let restored = UserInputMailbox::new("child".into(), inbox.clone(), Arc::new(|_| {}));
    restored.hydrate().await.unwrap();
    assert!(restored.reserve_run().is_none());
    let ticket = restored
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    assert!(restored.pending_steer_ids(&[]).is_empty());
    restored.bind_recovered_child_prompt(&ticket);
    assert_eq!(restored.pending_steer_ids(&[]), vec![id]);
    restored.select_tool_boundary_inputs().await.unwrap();
    let batch = inbox.queue_for_test().drain_all_async().await;
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].id(), id);
    assert_eq!(inbox.queue_for_test().len().await.unwrap(), 3);
}

#[tokio::test]
async fn stop_before_child_recovery_does_not_authorize_a_later_task() {
    let (mailbox, inbox) = make_mailbox();
    inbox
        .queue()
        .enqueue(peri_acp_types::session::QueuedMessage::prompt(
            MessageSource::UserInput,
            BaseMessage::human("delegated work"),
        ))
        .await
        .unwrap();
    mailbox.hydrate().await.unwrap();
    let ticket = mailbox
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    mailbox.stop().await;
    mailbox
        .finish_attempt(&ticket, UserInputAttemptOutcome::Interrupted)
        .await;
    mailbox
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    mailbox.bind_recovered_child_prompt(&ticket);
    assert!(mailbox.pending_steer_ids(&[]).is_empty());
    mailbox.select_tool_boundary_inputs().await.unwrap();
    assert!(inbox.queue().selected_input_ids().is_empty());
}
