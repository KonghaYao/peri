/// workflow kill / 会话关闭通过 drop execute future 取消执行；此时无法 await，
/// 由结算守卫兜底写 Cancelled + Stopped，child 不再成为父会话的续跑候选。
#[tokio::test]
async fn dropped_run_settles_child_to_cancelled_and_stopped() {
    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let entered = Arc::new(tokio::sync::Notify::new());
    let ctx = workflow_context(
        CWD.into(),
        resources.clone() as Arc<dyn SessionResources>,
        Arc::new(GatedModel {
            entered: Arc::clone(&entered),
            release: Arc::new(tokio::sync::Notify::new()),
        }),
    );
    let executor = crate::agent::workflow::WorkflowAgentExecutor::new(ctx);
    let handle = tokio::spawn(async move { executor.execute(params()).await });

    entered.notified().await;
    handle.abort();
    let _ = handle.await;

    let meta = wait_for_terminal_child(&resources).await;
    assert_eq!(meta.agent_status, AgentStatus::Cancelled);
    assert_eq!(meta.work_state, WorkState::Stopped);
}

type CapturedParentEvents = Arc<std::sync::Mutex<Vec<(String, UnstampedEvent, ExecutorEvent)>>>;

/// 与生产 `spawn_eventbus_forwarder` 同形的映射转发器：把子会话 v2 事件映射为
/// v1 ExecutorEvent 并经 on_event 送回父侧（测试夹具原版丢弃事件，无法验证顺序）。
fn forwarding_launcher(
    forwarded: Arc<std::sync::Mutex<Vec<ExecutorEvent>>>,
) -> crate::session::exec::executor_helpers::ForwarderLauncherFn {
    Arc::new(move |mut handles, _session_id, on_event| {
        let forwarded = Arc::clone(&forwarded);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(event) = handles.render_rx.recv() => {
                        let attempt_id = event.attempt_id().clone();
                        let agent_id = event.agent_id();
                        if let Some(mapped) =
                            crate::agent::events_v2::render_event_to_executor(event)
                        {
                            forwarded
                                .lock()
                                .expect("self forwarded events mutex must remain unpoisoned throughout the test")
                                .push(mapped.clone());
                            on_event(
                                UnstampedEvent::new(
                                    attempt_id.to_string(),
                                    agent_id.to_string(),
                                    None,
                                    EventDeliveryClass::Critical,
                                ),
                                mapped,
                            );
                        }
                    }
                    Some(event) = handles.state_rx.recv() => {
                        let attempt_id = event.attempt_id().clone();
                        let agent_id = event.agent_id();
                        if let Some(mapped) =
                            crate::agent::events_v2::state_event_to_executor(event)
                        {
                            forwarded
                                .lock()
                                .expect("self forwarded events mutex must remain unpoisoned throughout the test")
                                .push(mapped.clone());
                            on_event(
                                UnstampedEvent::new(
                                    attempt_id.to_string(),
                                    agent_id.to_string(),
                                    None,
                                    EventDeliveryClass::Critical,
                                ),
                                mapped,
                            );
                        }
                    }
                    Ok(_) = handles.observe_rx.recv() => {}
                    else => break,
                }
            }
        })
    })
}

fn capturing_context(
    resources: Arc<dyn SessionResources>,
    model: Arc<dyn peri_model::Model>,
    parent_session_id: Option<&str>,
    captured: CapturedParentEvents,
) -> WorkflowAgentContext {
    let mut ctx = workflow_context(CWD.into(), resources, model);
    ctx.session_id = parent_session_id.map(str::to_string);
    ctx.forwarder_launcher = forwarding_launcher(Arc::new(std::sync::Mutex::new(Vec::new())));
    ctx.profile.publication = Some(Arc::new(move |session_id, source, event| {
        captured
            .lock()
            .expect("self captured events mutex must remain unpoisoned throughout the test")
            .push((session_id.to_string(), source.clone(), event.clone()));
    }));
    ctx
}

fn count_payload(
    events: &[(String, UnstampedEvent, ExecutorEvent)],
    matches: impl Fn(&ExecutorEvent) -> bool,
) -> usize {
    events
        .iter()
        .filter(|(_, _, event)| matches(event.payload()))
        .count()
}

#[tokio::test]
async fn workflow_child_run_publishes_started_stream_stopped_to_parent() {
    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let captured: CapturedParentEvents = Arc::new(std::sync::Mutex::new(Vec::new()));
    let ctx = capturing_context(
        resources.clone() as Arc<dyn SessionResources>,
        Arc::new(DoneModel),
        Some(PARENT),
        Arc::clone(&captured),
    );
    let mut run = params();
    run.label = Some("Inspect build".into());

    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute(run)
        .await;
    assert!(matches!(result, AgentRunResult::Ok { .. }), "{result:?}");

    let events = captured
        .lock()
        .expect("self captured events mutex must remain unpoisoned throughout the test");
    assert!(events.len() > 2, "成功 run 必须包含子事件流：{events:?}");
    assert!(
        events.iter().all(|(session_id, _, _)| session_id == PARENT),
        "所有父侧事件都以父会话 id 发布"
    );
    assert_eq!(
        count_payload(&events, |event| matches!(
            event,
            ExecutorEvent::SubagentStarted { .. }
        )),
        1,
        "恰好一次 Started"
    );
    assert_eq!(
        count_payload(&events, |event| matches!(
            event,
            ExecutorEvent::SubagentStopped { .. }
        )),
        1,
        "恰好一次 Stopped"
    );

    let (_, source, started) = &events[0];
    let origin = started
        .child_origin()
        .expect("Started 必须包裹 child origin");
    let ExecutorEvent::SubagentStarted {
        agent_name,
        instance_id,
        is_background,
        parent_tool_call_id,
    } = started.payload()
    else {
        panic!("首个事件必须是 SubagentStarted: {started:?}");
    };
    assert_eq!(agent_name, "Inspect build");
    assert!(*is_background);
    assert_eq!(*parent_tool_call_id, None);
    assert_eq!(origin.child_thread_id, *instance_id);
    assert_eq!(source.agent_id, *instance_id);
    assert_eq!(source.attempt_id, origin.execution.attempt_id.to_string());
    assert_ne!(source.attempt_id, origin.execution.turn_id.to_string());
    assert_eq!(source.delivery_class, EventDeliveryClass::Critical);

    let mut previous_sequence = origin.sequence;
    for (_, middle_source, event) in &events[1..events.len() - 1] {
        let middle_origin = event
            .child_origin()
            .expect("每个转发子事件都必须包裹 child origin");
        assert_eq!(middle_origin.child_thread_id, *instance_id);
        assert_eq!(middle_origin.execution, origin.execution);
        assert!(
            middle_origin.sequence > previous_sequence,
            "sequence 必须递增"
        );
        previous_sequence = middle_origin.sequence;
        assert_eq!(middle_source.agent_id, *instance_id);
        assert_eq!(
            middle_source.attempt_id,
            origin.execution.attempt_id.as_str()
        );
    }

    let (_, source, stopped) = events.last().expect("成功 run 必须有 Stopped");
    assert_eq!(source.agent_id, *instance_id);
    assert_eq!(source.attempt_id, origin.execution.attempt_id.as_str());
    let stopped_origin = stopped
        .child_origin()
        .expect("Stopped 必须包裹 child origin");
    assert_eq!(stopped_origin.child_thread_id, *instance_id);
    assert_eq!(stopped_origin.execution, origin.execution);
    assert!(stopped_origin.sequence > previous_sequence);
    match stopped.payload() {
        ExecutorEvent::SubagentStopped {
            agent_name: stopped_name,
            result: summary,
            is_error,
            instance_id: stopped_id,
            subagent_failure,
        } => {
            assert_eq!(stopped_name, "Inspect build");
            assert_eq!(stopped_id, instance_id);
            assert!(!*is_error);
            assert!(summary.contains("done"), "summary 应来自输出: {summary}");
            assert!(subagent_failure.is_none());
        }
        other => panic!("末个事件必须是 SubagentStopped: {other:?}"),
    }
}

#[tokio::test]
async fn parent_events_stay_silent_without_parent_session_or_publish_hook() {
    // hook 存在但无父会话 id：不得发事件。
    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let captured: CapturedParentEvents = Arc::new(std::sync::Mutex::new(Vec::new()));
    let ctx = capturing_context(
        resources.clone() as Arc<dyn SessionResources>,
        Arc::new(DoneModel),
        None,
        Arc::clone(&captured),
    );
    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute(params())
        .await;
    assert!(
        matches!(
            result,
            AgentRunResult::Dead {
                reason: Some(ref reason),
                ..
            } if reason == "execution-blocked"
        ),
        "无父会话 id 在 prepare 阶段被阻断：{result:?}"
    );
    assert!(
        captured
            .lock()
            .expect("self captured events mutex must remain unpoisoned throughout the test")
            .is_empty(),
        "无父会话 id 时不得发布任何事件"
    );

    // profile.publication=None（普通 Workflow）：父侧发射面缺失，转发仍工作但不产生
    // Started/Stopped 事件，run 保持原行为。
    let forwarded: Arc<std::sync::Mutex<Vec<ExecutorEvent>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut ctx = workflow_context(
        CWD.into(),
        resources as Arc<dyn SessionResources>,
        Arc::new(DoneModel),
    );
    ctx.forwarder_launcher = forwarding_launcher(Arc::clone(&forwarded));
    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute(params())
        .await;
    assert!(matches!(result, AgentRunResult::Ok { .. }), "{result:?}");
    let forwarded = forwarded
        .lock()
        .expect("self forwarded events mutex must remain unpoisoned throughout the test");
    assert!(
        !forwarded.iter().any(|event| matches!(
            event,
            ExecutorEvent::SubagentStarted { .. } | ExecutorEvent::SubagentStopped { .. }
        )),
        "publish_hook=None 时不得产生 Started/Stopped：{forwarded:?}"
    );
}

#[tokio::test]
async fn failed_workflow_run_publishes_exactly_one_error_stop() {
    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let captured: CapturedParentEvents = Arc::new(std::sync::Mutex::new(Vec::new()));
    let ctx = capturing_context(
        resources.clone() as Arc<dyn SessionResources>,
        Arc::new(FailingModel),
        Some(PARENT),
        Arc::clone(&captured),
    );

    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute(params())
        .await;
    let AgentRunResult::Dead { detail, reason, .. } = &result else {
        panic!("expected Dead, got {result:?}");
    };
    let expected_summary = detail
        .clone()
        .or_else(|| reason.clone())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "Workflow agent failed".into());

    let events = captured
        .lock()
        .expect("self captured events mutex must remain unpoisoned throughout the test");
    assert_eq!(
        count_payload(&events, |event| matches!(
            event,
            ExecutorEvent::SubagentStarted { .. }
        )),
        1
    );
    assert_eq!(
        count_payload(&events, |event| matches!(
            event,
            ExecutorEvent::SubagentStopped { .. }
        )),
        1,
        "失败 run 必须恰好一次 Stopped：{events:?}"
    );
    match events.last().expect("失败 run 必须有 Stopped").2.payload() {
        ExecutorEvent::SubagentStopped {
            result: summary,
            is_error,
            ..
        } => {
            assert!(*is_error);
            assert_eq!(*summary, expected_summary);
        }
        other => panic!("末个事件必须是 SubagentStopped: {other:?}"),
    }
}

#[tokio::test]
async fn dropped_run_still_publishes_one_error_stop() {
    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let captured: CapturedParentEvents = Arc::new(std::sync::Mutex::new(Vec::new()));
    let entered = Arc::new(tokio::sync::Notify::new());
    let ctx = capturing_context(
        resources.clone() as Arc<dyn SessionResources>,
        Arc::new(GatedModel {
            entered: Arc::clone(&entered),
            release: Arc::new(tokio::sync::Notify::new()),
        }),
        Some(PARENT),
        Arc::clone(&captured),
    );
    let executor = crate::agent::workflow::WorkflowAgentExecutor::new(ctx);
    let handle = tokio::spawn(async move { executor.execute(params()).await });

    entered.notified().await;
    handle.abort();
    let _ = handle.await;
    let _ = wait_for_terminal_child(&resources).await;

    let events = captured
        .lock()
        .expect("self captured events mutex must remain unpoisoned throughout the test");
    assert_eq!(
        count_payload(&events, |event| matches!(
            event,
            ExecutorEvent::SubagentStarted { .. }
        )),
        1
    );
    assert_eq!(
        count_payload(&events, |event| matches!(
            event,
            ExecutorEvent::SubagentStopped { .. }
        )),
        1,
        "drop 取消路径必须补发恰好一次 Stopped：{events:?}"
    );
    assert!(
        matches!(
            events.last().expect("取消路径必须有 Stopped").2.payload(),
            ExecutorEvent::SubagentStopped { is_error: true, .. }
        ),
        "异常取消补发的 Stopped 必须标记 is_error"
    );
}
