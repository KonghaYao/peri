/// dispatch 二次资格检查遇到瞬时查询错误：预算内重查恢复后同一轮处理提醒，
/// 不把已消费的唤醒当作「无工作」。
#[tokio::test]
#[serial]
async fn dispatch_query_error_is_retried_within_budget_and_reminder_is_processed() {
    let harness = ActivationHarness::new().await;
    let queue = harness
        .cfg
        .session_manager
        .v2_queue_for(&harness.session_id)
        .unwrap();
    harness
        .cfg
        .session_manager
        .get_session(&harness.session_id)
        .unwrap()
        .activation
        .allow();
    queue
        .push_async(QueuedMessage::defer(
            MessageSource::WorkflowComplete,
            BaseMessage::human("workflow finished"),
        ))
        .await;
    let epoch = harness
        .sessions
        .lock()
        .await
        .get(&harness.session_id)
        .unwrap()
        .continuation_epoch;

    // 停在准入闸门：此前的调度查询已经成功，故障只落在 dispatch 的二次检查上。
    let gate = crate::host::prompt_dispatch::admission_gate::install(&format!(
        "{}:admitted",
        harness.session_id
    ));
    let logs = LogBuffer::default();
    let _subscriber = tracing::subscriber::set_default(logs.warn_subscriber());
    let params = json!({
        "sessionId": harness.session_id,
        "message": {"role": "user", "content": []},
    });
    let dispatch = crate::host::dispatch_prompt_turn(
        params,
        crate::host::PromptOrigin::Continuation { recovery: false },
        Some(epoch),
        &harness.sessions,
        &harness.locks,
        &harness.transport,
        &harness.cfg,
        &harness.sender,
    );
    let db_path = harness.db_path();
    let logs_for_fault = logs.clone();
    let fault = async {
        gate.entered.notified().await;
        rename_mq_table(&db_path, "thread_mq", "thread_mq_offline").await;
        // 只冻结本次重查的预算。阻塞任务存活期间，Tokio 不会在等待真实 SQLite I/O
        // 时自动推进时钟；首个错误可见且表已恢复后，才让退避定时器继续走时。
        let runtime = tokio::runtime::Handle::current();
        tokio::time::pause();
        tokio::task::spawn_blocking(move || {
            gate.release.notify_one();
            logs_for_fault.wait_for("continuation dispatch query failed");
            runtime.block_on(rename_mq_table(&db_path, "thread_mq_offline", "thread_mq"));
        })
        .await
        .unwrap();
        tokio::time::resume();
    };
    let (response, ()) = tokio::join!(dispatch, fault);
    let response = response.unwrap();
    assert_eq!(response["stopReason"], "end_turn");
    assert!(queue.is_empty().await.expect("test MQ len"));
    let logs = logs.text();
    assert!(
        logs.contains("retry_after_ms"),
        "缺少重查退避的可观察 warn：{logs}"
    );
    assert!(
        logs.contains("store is unavailable"),
        "缺少失败原因：{logs}"
    );
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
}

/// 重查预算耗尽：本轮不得静默当作「无工作」完成，必须唤醒 listener 重查，
/// 且提醒仍留在 MQ 等待处理。
#[tokio::test]
#[serial]
async fn dispatch_query_error_after_budget_requests_listener_recheck() {
    let harness = ActivationHarness::new().await;
    let queue = harness
        .cfg
        .session_manager
        .v2_queue_for(&harness.session_id)
        .unwrap();
    harness
        .cfg
        .session_manager
        .get_session(&harness.session_id)
        .unwrap()
        .activation
        .allow();
    queue
        .push_async(QueuedMessage::defer(
            MessageSource::WorkflowComplete,
            BaseMessage::human("workflow finished"),
        ))
        .await;
    let epoch = harness
        .sessions
        .lock()
        .await
        .get(&harness.session_id)
        .unwrap()
        .continuation_epoch;
    let mut wake = queue.subscribe_wake();
    wake.borrow_and_update();

    let gate = crate::host::prompt_dispatch::admission_gate::install(&format!(
        "{}:admitted",
        harness.session_id
    ));
    let logs = LogBuffer::default();
    let _subscriber = tracing::subscriber::set_default(logs.warn_subscriber());
    let params = json!({
        "sessionId": harness.session_id,
        "message": {"role": "user", "content": []},
    });
    let dispatch = crate::host::dispatch_prompt_turn(
        params,
        crate::host::PromptOrigin::Continuation { recovery: false },
        Some(epoch),
        &harness.sessions,
        &harness.locks,
        &harness.transport,
        &harness.cfg,
        &harness.sender,
    );
    let db_path = harness.db_path();
    let logs_for_fault = logs.clone();
    let fault = async {
        gate.entered.notified().await;
        rename_mq_table(&db_path, "thread_mq", "thread_mq_offline").await;
        gate.release.notify_one();
        // 故障保持到 dispatch 用完重查预算并交还 listener，避免与恢复竞态。
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if logs_for_fault
                    .text()
                    .contains("requesting listener recheck")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("dispatch 必须耗尽预算并请求重查");
        rename_mq_table(&db_path, "thread_mq_offline", "thread_mq").await;
    };
    let (response, ()) = tokio::join!(dispatch, fault);
    assert!(response.unwrap().is_null(), "查询失败不得当作空工作完成");
    let logs = logs.text();
    assert!(
        logs.contains("retry_after_ms") && logs.contains("requesting listener recheck"),
        "预算耗尽必须留下可观察 warn：{logs}"
    );
    assert!(
        wake.has_changed().expect("test wake receiver"),
        "必须请求 listener 重查"
    );
    assert_eq!(
        queue
            .query(peri_acp_types::session::MqFilter::default())
            .await
            .unwrap()
            .len(),
        1,
        "提醒必须留在 MQ 等待重查"
    );
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
}

/// Stop 之后的新子任务结果也沿同一条 MQ 查询和重查路径调度。
#[tokio::test]
#[serial]
async fn post_stop_query_failure_retains_new_delivery_for_listener() {
    let mut harness = ActivationHarness::new().await;
    let queue = harness
        .cfg
        .session_manager
        .v2_queue_for(&harness.session_id)
        .unwrap();
    harness
        .cfg
        .session_manager
        .get_session(&harness.session_id)
        .unwrap()
        .activation
        .allow();
    // 用户取消前台 prompt：epoch++、suppress（与 Stop 同路径）。
    {
        let mut sessions = harness.sessions.lock().await;
        sessions.get_mut(&harness.session_id).unwrap().cancel_token =
            Some(CancellationToken::new());
        let _ = crate::host::notify::handle_notification(
            "session/cancel",
            &json!({"sessionId": harness.session_id}),
            &mut sessions,
            &harness.cfg,
        )
        .await;
        sessions.get_mut(&harness.session_id).unwrap().cancel_token = None;
    }
    harness.complete_child("armed-child").await;
    harness.listen();
    let first = tokio::time::timeout(
        Duration::from_secs(2),
        harness.receiver.as_mut().unwrap().recv(),
    )
    .await
    .expect("listener 必须发出 MQ 续跑请求")
    .expect("continuation channel");
    assert!(!first.recovery);
    let epoch = {
        let mut sessions = harness.sessions.lock().await;
        crate::host::continuation::take_continuation_for_request(
            sessions.get_mut(&harness.session_id).unwrap(),
            &first,
        )
        .expect("MQ 请求必须取得当前代次")
    };

    let gate = crate::host::prompt_dispatch::admission_gate::install(&format!(
        "{}:admitted",
        harness.session_id
    ));
    let logs = LogBuffer::default();
    let _subscriber = tracing::subscriber::set_default(logs.warn_subscriber());
    let params = json!({
        "sessionId": harness.session_id,
        "message": {"role": "user", "content": []},
    });
    let origin = crate::host::PromptOrigin::Continuation { recovery: false };
    let dispatch = crate::host::dispatch_prompt_turn(
        params.clone(),
        origin,
        Some(epoch),
        &harness.sessions,
        &harness.locks,
        &harness.transport,
        &harness.cfg,
        &harness.sender,
    );
    let db_path = harness.db_path();
    let logs_for_fault = logs.clone();
    let fault = async {
        gate.entered.notified().await;
        rename_mq_table(&db_path, "thread_mq", "thread_mq_offline").await;
        gate.release.notify_one();
        // 保留投递 的 warn 发生在 request_recheck 之前：见到它即可恢复存储。
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if logs_for_fault
                    .text()
                    .contains("requesting listener recheck")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("查询失败必须保留投递 资格");
        rename_mq_table(&db_path, "thread_mq_offline", "thread_mq").await;
    };
    let (response, ()) = tokio::join!(dispatch, fault);
    assert!(response.unwrap().is_null(), "查询失败不得当作空工作完成");
    let logs = logs.text();
    assert!(
        logs.contains("requesting listener recheck"),
        "预算耗尽必须保留投递 并请求 listener 重查：{logs}"
    );

    // 无需用户输入：listener 重查同一 Defer，必须再次发出 MQ 请求。
    let second = tokio::time::timeout(
        Duration::from_secs(2),
        harness.receiver.as_mut().unwrap().recv(),
    )
    .await
    .expect("恢复资格后 listener 必须自动重查")
    .expect("continuation channel");
    assert!(!second.recovery);
    let retaken = {
        let mut sessions = harness.sessions.lock().await;
        crate::host::continuation::take_continuation_for_request(
            sessions.get_mut(&harness.session_id).unwrap(),
            &second,
        )
    };
    assert_eq!(retaken, Some(epoch), "重查必须拿回同一代际的资格");

    let response = crate::host::dispatch_prompt_turn(
        params,
        origin,
        retaken,
        &harness.sessions,
        &harness.locks,
        &harness.transport,
        &harness.cfg,
        &harness.sender,
    )
    .await
    .unwrap();
    assert_eq!(response["stopReason"], "end_turn");
    assert!(
        queue.is_empty().await.expect("test MQ len"),
        "续跑必须消费滞留的子任务结果"
    );
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
}

#[tokio::test]
#[serial]
async fn closing_session_does_not_activate_late_work() {
    let mut harness = ActivationHarness::new().await;
    harness
        .cfg
        .session_manager
        .get_session(&harness.session_id)
        .unwrap()
        .activation
        .allow();
    let sessions = harness.sessions.clone();
    let _held_session_lock = sessions.lock().await;
    harness.listen();
    tokio::task::yield_now().await;
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
    let queue = harness
        .cfg
        .session_manager
        .v2_queue_for(&harness.session_id)
        .unwrap();
    queue
        .push_async(QueuedMessage::defer(
            MessageSource::SubAgentComplete,
            BaseMessage::human("late"),
        ))
        .await;
    tokio::task::yield_now().await;
    assert!(harness.receiver.as_mut().unwrap().try_recv().is_err());
    let owner = Arc::get_mut(&mut harness.cfg)
        .unwrap()
        .host_task_owner
        .as_mut()
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), owner.shutdown())
            .await
            .unwrap(),
        crate::host::task_scope::HostShutdownReport::Complete,
    );
}

#[tokio::test]
#[serial]
async fn approved_schedule_runs_without_reenabling_suppressed_passive_results() {
    let harness = ActivationHarness::new().await;
    let queue = harness
        .cfg
        .session_manager
        .v2_queue_for(&harness.session_id)
        .unwrap();
    queue
        .push_async(QueuedMessage::defer(
            MessageSource::CronTrigger,
            BaseMessage::human("approved schedule"),
        ))
        .await;
    let params =
        json!({"sessionId": harness.session_id, "message": {"role": "user", "content": []}});
    let suppressed = crate::host::dispatch_prompt_turn(
        params.clone(),
        crate::host::PromptOrigin::Continuation { recovery: false },
        Some(0),
        &harness.sessions,
        &harness.locks,
        &harness.transport,
        &harness.cfg,
        &harness.sender,
    )
    .await
    .unwrap();
    assert!(suppressed.is_null());
    assert!(queue.has_ensure_processing().await.expect("test MQ policy"));
    let response = crate::host::dispatch_prompt_turn(
        params,
        crate::host::PromptOrigin::Scheduled,
        Some(0),
        &harness.sessions,
        &harness.locks,
        &harness.transport,
        &harness.cfg,
        &harness.sender,
    )
    .await
    .unwrap();
    assert_eq!(response["stopReason"], "end_turn");
    assert!(queue.is_empty().await.expect("test MQ len"));
    assert!(!harness
        .cfg
        .session_manager
        .get_session(&harness.session_id)
        .unwrap()
        .activation
        .is_allowed());
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
}

#[tokio::test]
#[serial]
async fn delayed_scheduled_dispatch_cannot_retry_a_failed_listener_admission() {
    let harness = ActivationHarness::new().await;
    let sid = &harness.session_id;
    let queue = harness.cfg.session_manager.v2_queue_for(sid).unwrap();
    harness
        .cfg
        .session_manager
        .get_session(sid)
        .unwrap()
        .activation
        .allow();
    queue
        .push_async(QueuedMessage::defer(
            MessageSource::CronTrigger,
            BaseMessage::human("first firing"),
        ))
        .await;
    let first = queue.activation_ids().await.unwrap();
    assert_eq!(first.len(), 1);
    let (epoch, frozen) = {
        let mut sessions = harness.sessions.lock().await;
        let state = sessions.get_mut(sid).unwrap();
        (state.continuation_epoch, state.frozen.take())
    };
    // 同一次投递产生两个派发请求。监听器先获得锁，在 Receive 前失败。
    let dispatch = |origin| {
        crate::host::dispatch_prompt_turn(
            json!({"sessionId": sid, "message": {"role": "user", "content": []}}),
            origin,
            Some(epoch),
            &harness.sessions,
            &harness.locks,
            &harness.transport,
            &harness.cfg,
            &harness.sender,
        )
    };
    let error = dispatch(crate::host::PromptOrigin::Continuation { recovery: false })
        .await
        .unwrap_err();
    assert!(error.message.contains("frozen snapshot"));
    harness.sessions.lock().await.get_mut(sid).unwrap().frozen = frozen;

    assert!(dispatch(crate::host::PromptOrigin::Scheduled)
        .await
        .unwrap()
        .is_null());
    assert_eq!(queue.activation_ids().await.unwrap(), first);
    queue
        .push_async(QueuedMessage::defer(
            MessageSource::CronTrigger,
            BaseMessage::human("second firing"),
        ))
        .await;
    let next = dispatch(crate::host::PromptOrigin::Scheduled)
        .await
        .unwrap();
    assert_eq!(next["stopReason"], "end_turn");
    assert!(queue.is_empty().await.unwrap());
    harness.cfg.session_manager.pre_close_session(sid);
}

/// 模型配置变化会让旧 token 快照失效（设计 §2.2）。
#[tokio::test]
#[serial]
async fn model_config_update_invalidates_saved_context_usage() {
    let harness = ActivationHarness::new().await;
    let alias = harness.cfg.peri_config.read().config.active_alias.clone();
    let mut sessions = harness.sessions.lock().await;
    let outcome = crate::host::notify::handle_notification(
        "session/config_update",
        &json!({
            "sessionId": harness.session_id,
            "type":"id","configId": "model",
            "value": alias,
        }),
        &mut sessions,
        &harness.cfg,
    )
    .await;
    assert_eq!(
        outcome.context_usage_invalidations,
        vec![ThreadId::from(harness.session_id.clone())]
    );
    drop(sessions);
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
}

/// 定时调度是已批准的调度，但被动回调不能解除用户显式 Stop（设计 §2.1/§5.2）。
#[tokio::test]
#[serial]
async fn scheduled_continuation_does_not_override_user_stop() {
    let harness = ActivationHarness::new().await;
    let queue = harness
        .cfg
        .session_manager
        .v2_queue_for(&harness.session_id)
        .unwrap();
    queue
        .push_async(QueuedMessage::defer(
            MessageSource::CronTrigger,
            BaseMessage::human("approved schedule"),
        ))
        .await;
    let activation = harness
        .cfg
        .session_manager
        .get_session(&harness.session_id)
        .unwrap()
        .activation
        .clone();
    activation.admit(queue.activation_ids().await.unwrap().into());
    activation.suppress();
    let thread = ThreadId::from(harness.session_id.clone());
    harness
        .cfg
        .session_manager
        .session_resources()
        .set_work_state(&thread, WorkState::Stopped)
        .await
        .unwrap();
    let params =
        json!({"sessionId": harness.session_id, "message": {"role": "user", "content": []}});
    let response = crate::host::dispatch_prompt_turn(
        params,
        crate::host::PromptOrigin::Scheduled,
        Some(0),
        &harness.sessions,
        &harness.locks,
        &harness.transport,
        &harness.cfg,
        &harness.sender,
    )
    .await
    .unwrap();
    assert!(response.is_null(), "用户 Stop 后不得自动运行定时调度");
    assert!(queue.has_ensure_processing().await.expect("test MQ policy"));
    assert_eq!(
        harness
            .cfg
            .session_manager
            .session_resources()
            .load_session_meta(&thread)
            .await
            .unwrap()
            .work_state,
        WorkState::Stopped,
        "定时调度不得把 stopped 改回 working"
    );
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
}

#[tokio::test]
#[serial]
async fn long_committed_history_can_go_cold_without_disconnecting_the_inbox() {
    use crate::host::prompt::{defer_long_context, ensure_resident_context};
    use crate::host::ContextOwnership;
    use peri_acp_types::interaction::{
        ElicitationDecision, ElicitationRequest, InteractionContext, InteractionResponse,
        TaskInteractionRef, TrustedInteractionOwner, UnansweredCause, UserInteractionBroker,
    };
    use peri_acp_types::store::PersistedPayload;
    let mut harness = ActivationHarness::new().await;
    let id = &harness.session_id;
    let cwd = harness._directory.path().canonicalize().unwrap();
    Arc::get_mut(&mut harness.cfg).unwrap().workspace_assembly =
        Some(crate::host::assemble::WorkspaceAssembly {
            startup_cwd: cwd.to_string_lossy().into_owned(),
            bare: true,
            drive_cron_tick: false,
            mcp_profile: peri_middlewares::mcp::apps::McpCapabilityProfile::disabled(),
            capabilities: Default::default(),
        });
    *harness.recorded.elicitation_frames.lock().unwrap() = Some(Vec::new());
    let owner = TrustedInteractionOwner::model(
        id.clone(),
        peri_acp_types::session::ExecutionBinding {
            turn_id: peri_acp_types::session::TurnId::new(),
            attempt_id: peri_acp_types::identity::AttemptId::new(),
        },
    );
    {
        let environment = crate::host::workspace::SessionEnvironment::assemble(
            &harness.cfg,
            cwd.to_str().unwrap(),
            id,
        )
        .await
        .unwrap()
        .unwrap();
        let router = environment.interaction_router();
        router
            .register_connection("online", Arc::clone(&harness.transport))
            .unwrap();
        // 发起任务的模型轮已结束，后续只能按任务归属选择接收方。
        drop(router.publish_model_turn(&harness.transport).unwrap());
        let mut sessions = harness.sessions.lock().await;
        let state = sessions.get_mut(id).unwrap();
        state.interaction_gate = environment.interaction_gate();
        state.environment = Some(environment);
    }
    let payload = PersistedPayload::Message(BaseMessage::human("a".repeat(5 * 1024 * 1024)));
    let resources = harness.cfg.session_resources.as_ref();
    resources
        .append_history(id, std::slice::from_ref(&payload))
        .await
        .unwrap();
    let (generation, structure, expected) = {
        let history = crate::dispatch::load_active_session_payloads(&harness.cfg.controller, id)
            .await
            .unwrap();
        let mut sessions = harness.sessions.lock().await;
        let state = sessions.get_mut(id).unwrap();
        let expected: Vec<_> = history.iter().map(PersistedPayload::id).collect();
        state.history_payloads = history;
        state.context_ownership = ContextOwnership::Resident;
        (state.session_generation, state.structure_version, expected)
    };
    let queue = harness.cfg.session_manager.v2_queue_for(id).unwrap();
    let pending = queue.begin_detached_enqueue();
    defer_long_context(&harness.sessions, id, generation.wrapping_add(1), structure).await;
    assert!(harness.sessions.lock().await[id].owns_effective_context());
    defer_long_context(&harness.sessions, id, generation, structure.wrapping_add(1)).await;
    assert!(harness.sessions.lock().await[id].owns_effective_context());
    defer_long_context(&harness.sessions, id, generation, structure).await;
    assert!(harness.sessions.lock().await[id]
        .history_payloads
        .is_empty());
    assert_eq!(
        harness.sessions.lock().await[id].context_ownership,
        ContextOwnership::Deferred
    );
    let snapshot = crate::host::requests::session_lifecycle::handle_bg_tasks(
        &json!({"sessionId": id}),
        &harness.cfg,
        &*harness.sessions.lock().await,
    )
    .unwrap();
    assert_eq!(
        snapshot["retained"], true,
        "in-flight enqueue must retain the live receiver"
    );
    drop(pending);
    // 从卸载后的 Session 重新取得路由，不靠测试预留的环境句柄。
    let environment = harness.sessions.lock().await[id]
        .environment
        .clone()
        .unwrap();
    let router = environment.interaction_router();
    let ask = || InteractionContext::Elicitation {
        request: ElicitationRequest::Form {
            server: "test-service".into(),
            tool: "background_test".into(),
            message: "Continue?".into(),
            requested_schema: json!({
                "type":"object","properties":{"confirm":{"type":"boolean"}},"required":["confirm"]
            }),
        },
    };
    assert!(matches!(
        router.request(owner.clone(), ask()).await,
        InteractionResponse::Unanswered {
            cause: UnansweredCause::OwnerUnmatched
        }
    ));
    let response = router
        .request_task(
            owner,
            ask(),
            TaskInteractionRef::new(id.clone(), "test-task"),
        )
        .await;
    assert!(matches!(
        response,
        InteractionResponse::Elicitation(ElicitationDecision::Cancel)
    ));
    let frames = harness
        .recorded
        .elicitation_frames
        .lock()
        .unwrap()
        .take()
        .unwrap();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["sessionId"], *id);
    assert_eq!(
        frames[0]["_meta"]["io.peri/mcpElicitation"],
        json!({"server":"test-service","tool":"background_test"})
    );
    {
        let sessions = harness.sessions.lock().await;
        assert_eq!(sessions[id].context_ownership, ContextOwnership::Deferred);
        assert!(sessions[id].history_payloads.is_empty());
        assert!(!harness._mock.matched(), "回问不得发起新的模型请求");
    }
    queue
        .push_async(QueuedMessage::defer(
            MessageSource::ShellComplete,
            BaseMessage::human("test complete"),
        ))
        .await;
    assert_eq!(
        ensure_resident_context(&harness.sessions, id, &harness.cfg.controller, resources)
            .await
            .unwrap(),
        Some(generation)
    );
    let actual: Vec<_> = harness.sessions.lock().await[id]
        .history_payloads
        .iter()
        .map(PersistedPayload::id)
        .collect();
    assert_eq!(actual, expected);
    assert_eq!(queue.activation_ids().await.unwrap().len(), 1);
    assert!(
        harness.recorded.notifications().is_empty(),
        "reload must not start a model"
    );
    router.retire_connection("online");
    assert!(environment.shutdown().await);
}

#[tokio::test]
#[serial]
async fn independent_monitor_keeps_its_route_without_holding_the_test_report_open() {
    use crate::host::pending_continuation::PendingContinuationProbe;
    use peri_acp_types::tasks::{ExternalTaskOwner, ExternalTaskRegistration};
    let harness = ActivationHarness::new().await;
    let id = &harness.session_id;
    let manager = &harness.cfg.session_manager;
    let tasks = {
        let runtime = manager.get_session(id).unwrap();
        runtime.activation.allow();
        let any: Arc<dyn std::any::Any + Send + Sync> = runtime.task_manager.clone();
        any.downcast::<peri_agent::agent::async_tasks::TaskManager>()
            .unwrap()
    };
    let _monitor = tasks
        .register_external(ExternalTaskRegistration {
            session_id: id.clone(),
            initiator_session_id: Some(id.clone()),
            owner_identity: "monitor-service".into(),
            owner: ExternalTaskOwner::monitor("monitor-1"),
            kind: BgTaskKind::Mcp,
            summary: "keep monitoring".into(),
            started_at: None,
            cancel: Arc::new(|| Box::pin(async { Ok(()) })),
            on_terminal: Arc::new(|_, _| Box::pin(async { Ok(()) })),
        })
        .unwrap();
    let probe = PendingContinuationProbe::new(&harness.sessions, &harness.cfg);
    assert!(!probe.pending_continuation(id).await);
    let ticket = manager
        .get_session(id)
        .unwrap()
        .task_manager
        .register(BgTaskRegistration {
            task_id: "test".into(),
            kind: BgTaskKind::Shell,
            summary: "run tests".into(),
            pid: None,
            kill: Some(Box::new(|| {})),
        })
        .unwrap();
    harness
        .task_tickets
        .lock()
        .unwrap()
        .insert("test".into(), ticket);
    assert!(probe.pending_continuation(id).await);
    harness
        .complete_task("test", BgTaskKind::Shell, false)
        .await;
    assert!(
        probe.pending_continuation(id).await,
        "the test result is still in the inbox"
    );
    let response = crate::host::dispatch_prompt_turn(
        json!({"sessionId": id, "message": {"role": "user", "content": []}}),
        crate::host::PromptOrigin::Continuation { recovery: false },
        Some(0),
        &harness.sessions,
        &harness.locks,
        &harness.transport,
        &harness.cfg,
        &harness.sender,
    )
    .await
    .unwrap();
    assert_eq!(response["stopReason"], "end_turn");
    assert!(
        !probe.pending_continuation(id).await,
        "a monitor does not block a committed report"
    );
    let snapshot = crate::host::requests::session_lifecycle::handle_bg_tasks(
        &json!({"sessionId": id}),
        &harness.cfg,
        &*harness.sessions.lock().await,
    )
    .unwrap();
    assert_eq!(snapshot["unsettled"], 1);
    assert_eq!(snapshot["retained"], true);
}

/// 普通长历史（旧 256KiB 门槛之上、新门槛之下）的成功 turn 不卸载热态上下文。
#[tokio::test]
#[serial]
async fn ordinary_long_history_stays_resident_below_defer_threshold() {
    use crate::host::prompt::defer_long_context;
    use crate::host::ContextOwnership;
    use peri_acp_types::store::PersistedPayload;
    let harness = ActivationHarness::new().await;
    let id = &harness.session_id;
    let (generation, structure) = {
        let mut sessions = harness.sessions.lock().await;
        let state = sessions.get_mut(id).unwrap();
        state.context_ownership = ContextOwnership::Resident;
        state.history_payloads = vec![PersistedPayload::Message(BaseMessage::human(
            "a".repeat(300_000),
        ))];
        (state.session_generation, state.structure_version)
    };
    defer_long_context(&harness.sessions, id, generation, structure).await;
    let sessions = harness.sessions.lock().await;
    assert!(
        sessions[id].owns_effective_context(),
        "history below the raised threshold must stay resident"
    );
    drop(sessions);
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
}
