async fn uncertain_takeback() -> (
    Arc<UserInputMailbox>,
    MessageQueue,
    EnqueueUserInputRequest,
    TakeBackUserInputRequest,
    Arc<MockSessionResources>,
) {
    let resources = MockSessionResources::new();
    let (mailbox, queue) = make_mock_mailbox(resources.clone());
    mailbox
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    let mut input = make_input(&mailbox, "  keep my original draft  ");
    input.content =
        MessageContent::blocks(vec![peri_acp_types::messages::ContentBlock::image_base64(
            "image/png",
            "AAAA",
        )]);
    input.plugin_selections = vec![PluginSelection::new("alpha")];
    mailbox.enqueue(&input).await.unwrap();
    let request = TakeBackUserInputRequest {
        session_id: input.session_id.clone(),
        generation: input.generation.clone(),
        command_id: uuid::Uuid::now_v7().to_string(),
        input_id: input.input_id.clone(),
    };
    resources
        .mq_cancel_failures
        .store(1, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(
        mailbox.take_back(&request).await,
        Err(UserInputQueueError::Unconfirmed(_))
    ));
    (mailbox, queue, input, request, resources)
}

#[tokio::test]
async fn uncertain_takeback_recovers_committed_draft_even_after_refresh() {
    for refresh in [false, true] {
        let (mailbox, queue, input, request, _) = uncertain_takeback().await;
        // The server commits the original deletion after the response was lost.
        let id = MessageId::from(uuid::Uuid::parse_str(&input.input_id).unwrap());
        assert!(matches!(
            queue.cancel_user_input(&id).await.unwrap(),
            MqCancelOutcome::Cancelled(_)
        ));
        if refresh {
            mailbox.refresh_from_store().await.unwrap();
            assert!(mailbox.snapshot().await.items.is_empty());
            let mut duplicate = input.clone();
            duplicate.command_id = uuid::Uuid::now_v7().to_string();
            assert!(matches!(
                mailbox.enqueue(&duplicate).await,
                Err(UserInputQueueError::Unconfirmed(_))
            ));
            assert_eq!(queue.len().await.unwrap(), 0);
        }
        for _ in 0..2 {
            let receipt = mailbox.take_back(&request).await.unwrap();
            assert_eq!(receipt.results[0].state, UserInputState::Withdrawn);
            let draft = receipt.taken_back.unwrap();
            assert_eq!(draft.content, input.content);
            assert_eq!(draft.original_draft, input.original_draft);
            assert_eq!(draft.plugin_selections, input.plugin_selections);
        }
        let mut replay = input;
        replay.command_id = uuid::Uuid::now_v7().to_string();
        assert_eq!(
            mailbox.enqueue(&replay).await.unwrap().results[0].state,
            UserInputState::Withdrawn
        );
        assert_eq!(queue.len().await.unwrap(), 0);
    }
}

#[tokio::test]
async fn uncertain_takeback_cannot_restore_a_competing_withdrawal_or_delivery() {
    for delivered in [false, true] {
        let (mailbox, queue, input, request, _) = uncertain_takeback().await;
        if delivered {
            let id = MessageId::from(uuid::Uuid::parse_str(&input.input_id).unwrap());
            queue.send_inputs(vec![id]).await.unwrap();
            assert_eq!(queue.drain_all_async().await.len(), 1);
            assert!(queue.history_contains(id).await.unwrap());
        } else {
            let other = TakeBackUserInputRequest {
                command_id: uuid::Uuid::now_v7().to_string(),
                ..request.clone()
            };
            assert!(mailbox
                .take_back(&other)
                .await
                .unwrap()
                .taken_back
                .is_some());
        }
        let replay = mailbox.take_back(&request).await.unwrap();
        assert!(replay.taken_back.is_none());
        assert_eq!(
            replay.results[0].state == UserInputState::Withdrawn,
            !delivered
        );
    }
}

#[tokio::test]
async fn overlapping_takebacks_serialize_only_on_the_same_input() {
    let resources = MockSessionResources::new();
    let (mailbox, _) = make_mock_mailbox(resources.clone());
    mailbox
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    let mut requests = Vec::new();
    for text in ["first", "unrelated"] {
        let input = make_input(&mailbox, text);
        mailbox.enqueue(&input).await.unwrap();
        requests.push(TakeBackUserInputRequest {
            session_id: input.session_id,
            generation: input.generation,
            command_id: uuid::Uuid::now_v7().to_string(),
            input_id: input.input_id,
        });
    }
    let (entered, mut started) = tokio::sync::oneshot::channel();
    let (release, wait) = tokio::sync::oneshot::channel();
    *resources.mq_cancel_gate.lock().unwrap() =
        Some(crate::session::test_resources::mock::ResumeLoadGate {
            entered,
            release: wait,
            dropped: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
    let other = TakeBackUserInputRequest {
        command_id: uuid::Uuid::now_v7().to_string(),
        ..requests[0].clone()
    };
    let mut first = Box::pin(mailbox.take_back(&requests[0]));
    let mut second = Box::pin(mailbox.take_back(&other));
    assert!(futures::poll!(&mut first).is_pending());
    started.try_recv().unwrap();
    assert!(futures::poll!(&mut second).is_pending());
    let unrelated = tokio::time::timeout(Duration::from_secs(1), mailbox.take_back(&requests[1]))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unrelated.taken_back.unwrap().original_draft, "unrelated");
    release.send(()).unwrap();
    assert_eq!(
        first.await.unwrap().taken_back.unwrap().original_draft,
        "first"
    );
    assert!(second.await.unwrap().taken_back.is_none());
}

#[tokio::test]
async fn uncertain_takeback_survives_a_later_failed_dispatch_query() {
    let (mailbox, queue, input, request, resources) = uncertain_takeback().await;
    let id = MessageId::from(uuid::Uuid::parse_str(&input.input_id).unwrap());
    assert!(matches!(
        queue.cancel_user_input(&id).await.unwrap(),
        MqCancelOutcome::Cancelled(_)
    ));
    let dispatch = make_dispatch(&mailbox, &[&input]);
    resources.fail_next_mq_queries(1);
    assert!(matches!(
        mailbox.dispatch(&dispatch).await,
        Err(UserInputQueueError::Store(_))
    ));
    assert_eq!(
        record_state(&mailbox, &input.input_id).unwrap().0,
        UserInputState::Dispatching
    );
    let receipt = mailbox.take_back(&request).await.unwrap();
    assert_eq!(
        receipt.taken_back.unwrap().original_draft,
        input.original_draft
    );
    assert_eq!(
        mailbox.dispatch(&dispatch).await.unwrap().results[0].state,
        UserInputState::Withdrawn
    );
    assert!(!queue.has_online_obligations());
}

#[tokio::test]
async fn takeback_fences_abandoned_enqueue_before_cold_recovery() {
    let resources = MockSessionResources::new();
    let (mailbox, queue) = make_mock_mailbox(resources.clone());
    mailbox
        .attach_external_attempt(CancellationToken::new(), false)
        .await
        .unwrap();
    let input = make_input(&mailbox, "withdrawn across restart");
    let (entered, started) = tokio::sync::oneshot::channel();
    let (release, wait) = tokio::sync::oneshot::channel();
    *resources.mq_enqueue_gate.lock().unwrap() =
        Some(crate::session::test_resources::mock::ResumeLoadGate {
            entered,
            release: wait,
            dropped: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
    let mut first = Box::pin(mailbox.enqueue(&input));
    assert!(futures::poll!(&mut first).is_pending());
    tokio::time::timeout(Duration::from_secs(2), started)
        .await
        .unwrap()
        .unwrap();
    drop(first);
    mailbox.enqueue(&input).await.unwrap();
    let request = TakeBackUserInputRequest {
        session_id: input.session_id,
        generation: input.generation,
        command_id: uuid::Uuid::now_v7().to_string(),
        input_id: input.input_id,
    };
    let mut takeback = Box::pin(mailbox.take_back(&request));
    let early = futures::poll!(&mut takeback);
    release.send(()).unwrap();
    let receipt = match early {
        std::task::Poll::Ready(result) => result,
        std::task::Poll::Pending => takeback.await,
    }
    .unwrap();
    assert_eq!(receipt.results[0].state, UserInputState::Withdrawn);
    queue.await_pending_enqueues().await;
    let (cold, rebound) = make_mock_mailbox(resources);
    cold.refresh_from_store().await.unwrap();
    assert_eq!(rebound.len().await.unwrap(), 0);
    assert!(cold.snapshot().await.items.is_empty());
}
