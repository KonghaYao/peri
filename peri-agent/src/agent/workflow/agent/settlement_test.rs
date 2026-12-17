//! workflow child 在 `execute` 退出路径上的工作意图结算。
//!
//! 回归：child 以 `active + working` 入队初始指令，run 结束后必须收敛为终态 +
//! 不自动续跑；否则父会话每次 `session/resume` 都会把它选为恢复候选。

use std::sync::Arc;

use peri_acp_types::event::ExecutorEvent;
use peri_acp_types::identity::EventDeliveryClass;
use peri_acp_types::runtime::UnstampedEvent;
use peri_acp_types::session_resources::SessionResources;
use peri_acp_types::thread::{AgentStatus, ThreadMeta, WorkState};
use peri_acp_types::workflow::{AgentExecutor, AgentRunParams, AgentRunResult};

use crate::agent::workflow::agent::WorkflowAgentContext;

const PARENT: &str = "workflow-parent";
const CWD: &str = "/workflow-settle";

struct NoopFactory;

#[async_trait::async_trait]
impl crate::agent::workflow::WorkflowAgentFactory for NoopFactory {
    async fn resolve_agent_definition(
        &self,
        agent_type: &str,
        _cwd: &str,
    ) -> Result<crate::agent::workflow::WorkflowAgentDefinition, String> {
        Err(format!("unexpected agent type: {agent_type}"))
    }

    fn build_tools(
        &self,
        _cwd: &str,
        _disabled: &std::collections::HashSet<String>,
        _execution_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
        _mcp_skill_registry: Option<Arc<peri_acp_types::mcp_skills::McpSkillRegistry>>,
    ) -> Vec<Box<dyn crate::tools::BaseTool>> {
        Vec::new()
    }

    fn build_middlewares(
        &self,
        _ctx: &WorkflowAgentContext,
        _model_name: &str,
        _skill_names: &[String],
        _execution_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
    ) -> Vec<Box<dyn crate::middleware::r#trait::Middleware>> {
        Vec::new()
    }

    fn build_tool_resolver(&self) -> Arc<dyn crate::tools::ToolInvocationResolver> {
        Arc::new(crate::tools::DirectToolInvocationResolver)
    }
}

struct DoneModel;

#[async_trait::async_trait]
impl peri_model::Model for DoneModel {
    fn capabilities(&self) -> peri_model::ModelCapabilities {
        peri_model::ModelCapabilities {
            supports_streaming: true,
            ..Default::default()
        }
    }

    async fn stream(
        &self,
        _request: peri_model::ModelRequest,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> peri_model::ModelResult<peri_model::ModelStream> {
        let response = peri_model::ModelResponse::try_new(
            peri_model::ModelMessage::assistant_text("done"),
            peri_model::StopReason::EndTurn,
            None,
            None,
        )?;
        Ok(peri_model::ModelStream::with_parent_cancellation(
            futures::stream::iter(vec![Ok(peri_model::ModelStreamEvent::Completed(response))]),
            cancellation,
        ))
    }
}

struct FailingModel;

#[async_trait::async_trait]
impl peri_model::Model for FailingModel {
    fn capabilities(&self) -> peri_model::ModelCapabilities {
        peri_model::ModelCapabilities::default()
    }

    async fn stream(
        &self,
        _request: peri_model::ModelRequest,
        _cancellation: tokio_util::sync::CancellationToken,
    ) -> peri_model::ModelResult<peri_model::ModelStream> {
        Err(peri_model::ModelError::http_status(
            400,
            "fixture",
            None::<&str>,
        ))
    }
}

/// 在模型请求内停住，直到调用方 drop execute future。
struct GatedModel {
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl peri_model::Model for GatedModel {
    fn capabilities(&self) -> peri_model::ModelCapabilities {
        peri_model::ModelCapabilities::default()
    }

    async fn stream(
        &self,
        _request: peri_model::ModelRequest,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> peri_model::ModelResult<peri_model::ModelStream> {
        self.entered.notify_one();
        self.release.notified().await;
        let response = peri_model::ModelResponse::try_new(
            peri_model::ModelMessage::assistant_text("done"),
            peri_model::StopReason::EndTurn,
            None,
            None,
        )?;
        Ok(peri_model::ModelStream::with_parent_cancellation(
            futures::stream::iter(vec![Ok(peri_model::ModelStreamEvent::Completed(response))]),
            cancellation,
        ))
    }
}

fn params() -> AgentRunParams {
    AgentRunParams {
        run_id: "workflow-settle-run".into(),
        agent_id: 1,
        prompt: "task".into(),
        schema: None,
        model: None,
        max_tokens: None,
        agent_type: None,
        isolation: None,
        allowed_tools: None,
        label: None,
        phase: None,
    }
}

fn workflow_context(
    cwd: String,
    resources: Arc<dyn SessionResources>,
    model: Arc<dyn peri_model::Model>,
) -> WorkflowAgentContext {
    WorkflowAgentContext {
        cwd,
        frozen_claude_md: None,
        frozen_claude_local_md: None,
        frozen_skill_summary: None,
        mcp_skill_registry: None,
        session_id: Some(PARENT.into()),
        session_resources: Some(resources),
        compact_config: None,
        cancel: None,
        system_prompt: Some("workflow system".into()),
        external_instructions: None,
        environment_prompt: None,
        legacy_embedded_instructions: false,
        broker: None,
        permission_mode: None,
        frozen_date: None,
        frozen_language: None,
        progress_tx: None,
        subagent_ctx_builder: None,
        agent_prompt_builder: Arc::new(|_, _, _, _, _| String::new()),
        model_factory: Arc::new(move |_, _, _| crate::agent::workflow::WorkflowModel {
            model: Arc::clone(&model),
            model_name: "workflow-test".into(),
            tier: None,
        }),
        middleware_factory: Arc::new(NoopFactory),
        system_prompt_fallback: Arc::new(|_, _, _, _| "fallback".into()),
        forwarder_launcher: Arc::new(|mut handles, _session_id, _on_event| {
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        Some(_) = handles.render_rx.recv() => {},
                        Some(_) = handles.state_rx.recv() => {},
                        Ok(_) = handles.observe_rx.recv() => {},
                        else => break,
                    }
                }
            })
        }),
        publish_hook: None,
        langfuse_hooks: None,
        langfuse_event_handler: None,
        meta_harness_disabled: Default::default(),
    }
}

fn child_meta(
    resources: &crate::session::test_resources::mock::MockSessionResources,
) -> ThreadMeta {
    resources
        .threads()
        .into_iter()
        .find(|meta| meta.parent_thread_id.as_deref() == Some(PARENT) && meta.hidden)
        .expect("workflow child must be persisted")
}

async fn wait_for_terminal_child(
    resources: &crate::session::test_resources::mock::MockSessionResources,
) -> ThreadMeta {
    for _ in 0..200 {
        let meta = child_meta(resources);
        if meta.agent_status.is_terminal() {
            return meta;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("workflow child was not settled after execute future was dropped");
}

#[tokio::test]
async fn completed_run_settles_child_to_done_and_idle() {
    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    resources.fail_snapshot_load_at(1);
    let ctx = workflow_context(
        CWD.into(),
        resources.clone() as Arc<dyn SessionResources>,
        Arc::new(DoneModel),
    );

    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute(params())
        .await;
    assert!(matches!(result, AgentRunResult::Ok { .. }), "{result:?}");
    assert_eq!(resources.snapshot_reads(), 0, "workflow 不继承父会话正文");

    let meta = child_meta(&resources);
    assert_eq!(meta.agent_status, AgentStatus::Done);
    assert_eq!(meta.work_state, WorkState::Idle);
}

/// 重试复用同一 `(run_id, agent_id)`：本次 attempt 在进入循环前失败时，
/// 宿主不得读到上一轮解析的迭代用量。
#[tokio::test]
async fn retry_without_a_loop_does_not_reuse_previous_execution_limits() {
    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let ctx = workflow_context(
        CWD.into(),
        resources.clone() as Arc<dyn SessionResources>,
        Arc::new(DoneModel),
    );
    let executor = crate::agent::workflow::WorkflowAgentExecutor::new(ctx);

    let first = executor.execute(params()).await;
    assert!(matches!(first, AgentRunResult::Ok { .. }), "{first:?}");
    assert!(
        executor
            .execution_limits(&params().run_id, params().agent_id)
            .is_some(),
        "首次执行应记录解析后的上限与用量"
    );

    let mut retry = params();
    retry.agent_type = Some("missing-agent-type".into());
    let second = executor.execute(retry).await;
    assert!(matches!(second, AgentRunResult::Dead { .. }), "{second:?}");
    assert!(
        executor
            .execution_limits(&params().run_id, params().agent_id)
            .is_none(),
        "尚未进入循环的重试不得继承上一轮用量"
    );
}

#[tokio::test]
async fn failed_run_settles_child_to_error_and_idle() {
    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let ctx = workflow_context(
        CWD.into(),
        resources.clone() as Arc<dyn SessionResources>,
        Arc::new(FailingModel),
    );

    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute(params())
        .await;
    assert!(matches!(result, AgentRunResult::Dead { .. }), "{result:?}");

    let meta = child_meta(&resources);
    assert_eq!(meta.agent_status, AgentStatus::Error);
    assert_eq!(meta.work_state, WorkState::Idle);
}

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
                        let turn_id = event.turn_id();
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
                                    turn_id.to_string(),
                                    agent_id.to_string(),
                                    None,
                                    EventDeliveryClass::Critical,
                                ),
                                mapped,
                            );
                        }
                    }
                    Some(event) = handles.state_rx.recv() => {
                        let turn_id = event.turn_id();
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
                                    turn_id.to_string(),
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
    ctx.publish_hook = Some(Arc::new(move |session_id, source, event| {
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
async fn board_child_run_publishes_started_stream_stopped_to_parent() {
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
    run.label = Some("Board #7 · inspector".into());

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
    assert_eq!(agent_name, "Board #7 · inspector");
    assert!(*is_background);
    assert_eq!(*parent_tool_call_id, None);
    assert_eq!(origin.child_thread_id, *instance_id);
    assert_eq!(source.agent_id, *instance_id);
    assert_eq!(source.turn_id, origin.execution.turn_id.to_string());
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
    }

    let (_, source, stopped) = events.last().expect("成功 run 必须有 Stopped");
    assert_eq!(source.agent_id, *instance_id);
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
            assert_eq!(stopped_name, "Board #7 · inspector");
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

    // publish_hook=None（普通 Workflow）：父侧发射面缺失，转发仍工作但不产生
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
async fn board_registration_failure_publishes_started_and_error_stop() {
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
    run.run_id = "board:claim-1".into();
    run.label = Some("Board #7 · inspector".into());

    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute(run)
        .await;
    let AgentRunResult::Dead { detail, .. } = &result else {
        panic!("expected Dead, got {result:?}");
    };
    assert!(
        detail
            .as_deref()
            .is_some_and(|text| text.contains("local MCP pool")),
        "registration failure keeps its detail: {result:?}"
    );

    let events = captured
        .lock()
        .expect("self captured events mutex must remain unpoisoned throughout the test");
    assert_eq!(
        count_payload(&events, |event| matches!(
            event,
            ExecutorEvent::SubagentStarted { .. }
        )),
        1,
        "registration failure must still publish Started once: {events:?}"
    );
    assert_eq!(
        count_payload(&events, |event| matches!(
            event,
            ExecutorEvent::SubagentStopped { .. }
        )),
        1,
        "registration failure must publish Stopped once: {events:?}"
    );
    let last = events
        .last()
        .expect("registration failure must publish Stopped");
    assert!(
        last.2.child_origin().is_some(),
        "Stopped must carry the child origin: {events:?}"
    );
    assert!(
        matches!(
            last.2.payload(),
            ExecutorEvent::SubagentStopped {
                agent_name,
                is_error: true,
                ..
            } if agent_name == "Board #7 · inspector"
        ),
        "Stopped must be the last event and report the failure: {events:?}"
    );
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

mod sqlite_recovery {
    use std::path::Path;
    use std::sync::Arc;

    use peri_acp_types::session_resources::{
        FrozenSnapshotBytes, NewSession, NewSessionMeta, SessionResources,
    };
    use peri_acp_types::thread::{AgentStatus, ThreadId, WorkState};
    use peri_acp_types::workflow::{AgentExecutor, AgentRunResult};
    use peri_acp_types::workspace::SessionBinding;
    use peri_resources::sessions::SessionResourcesImpl;
    use tempfile::TempDir;

    use crate::agent::workflow::agent::settlement_tests::params;
    use crate::agent::workflow::agent::settlement_tests::workflow_context;
    use crate::agent::workflow::agent::settlement_tests::DoneModel;
    use crate::agent::workflow::agent::settlement_tests::PARENT;

    fn git(root: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .expect("the output fixture result is required for this assertion");
        assert!(
            output.status.success(),
            "Git fixture failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn repository() -> TempDir {
        let directory =
            tempfile::tempdir().expect("the temporary test directory must be available");
        git(directory.path(), &["init", "-q"]);
        git(
            directory.path(),
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "base",
            ],
        );
        directory
    }

    /// 真实 SQLite：完成后的 workflow child 既不是 `working` 候选，也不是需要
    /// 收敛的遗留 `Active` child；父会话进入时零候选、零失败准备。
    #[tokio::test]
    async fn completed_workflow_child_is_not_a_recovery_candidate() {
        let repo = repository();
        let db = tempfile::tempdir().expect("the temporary test directory must be available");
        let resources = Arc::new(
            SessionResourcesImpl::open(db.path().join("threads.db"))
                .await
                .expect("the temporary session store fixture must open successfully"),
        );
        let workspace = resources
            .resolve_workspace(repo.path())
            .await
            .expect("the resolve workspace fixture result is required for this assertion");
        let cwd = workspace.cwd.to_string_lossy().into_owned();
        resources
            .create_session(&NewSession {
                thread_id: PARENT.to_owned(),
                created_at: peri_time::now_utc_rfc3339(),
                meta: NewSessionMeta {
                    title: Some("workflow parent".into()),
                    cwd: cwd.clone(),
                    parent_thread_id: None,
                    hidden: false,
                    cancel_policy: Default::default(),
                    snapshot_at_message_id: None,
                },
                binding: SessionBinding::from_workspace(&workspace),
                frozen: FrozenSnapshotBytes::new(r#"{"v":1,"fixture":true}"#),
            })
            .await
            .expect("the create session fixture result is required for this assertion");

        let ctx = workflow_context(
            cwd,
            resources.clone() as Arc<dyn SessionResources>,
            Arc::new(DoneModel),
        );
        let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
            .execute(params())
            .await;
        assert!(matches!(result, AgentRunResult::Ok { .. }), "{result:?}");

        let parent = ThreadId::from(PARENT.to_owned());
        let tree = resources
            .list_session_tree(&parent)
            .await
            .expect("the list session tree fixture result is required for this assertion");
        let child = tree
            .iter()
            .find(|meta| meta.parent_thread_id.as_deref() == Some(PARENT))
            .expect("workflow child must be persisted");
        assert_eq!(child.agent_status, AgentStatus::Done);
        assert_eq!(child.work_state, WorkState::Idle);

        let scope = resources
            .load_recovery_scope(&parent)
            .await
            .expect("the load recovery scope fixture result is required for this assertion");
        assert!(
            scope.candidates.is_empty(),
            "settled workflow child must not be a recovery candidate: {:?}",
            scope.candidates
        );
        let interrupted = resources
            .load_interrupted_threads(&parent)
            .await
            .expect("the load interrupted threads fixture result is required for this assertion");
        assert!(
            interrupted.is_empty(),
            "settled workflow child must not need Active convergence: {interrupted:?}"
        );
    }
}

#[tokio::test]
async fn execute_with_tools_keeps_injected_protocol_tool_after_filters() {
    use peri_acp_types::tools::{BaseTool, ToolContext};
    use peri_acp_types::workflow::AgentExecutor;
    use std::sync::Mutex;

    struct NamedTool(&'static str);

    #[async_trait::async_trait]
    impl BaseTool for NamedTool {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "fixture tool"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        fn is_direct(&self) -> bool {
            true
        }
        async fn invoke(
            &self,
            _input: serde_json::Value,
            _ctx: ToolContext<'_>,
        ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
            Ok("ok".into())
        }
    }

    struct ToolFactory;

    #[async_trait::async_trait]
    impl crate::agent::workflow::WorkflowAgentFactory for ToolFactory {
        async fn resolve_agent_definition(
            &self,
            agent_type: &str,
            _cwd: &str,
        ) -> Result<crate::agent::workflow::WorkflowAgentDefinition, String> {
            Err(format!("unexpected agent type: {agent_type}"))
        }

        fn build_tools(
            &self,
            _cwd: &str,
            _disabled: &std::collections::HashSet<String>,
            _execution_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
            _mcp_skill_registry: Option<Arc<peri_acp_types::mcp_skills::McpSkillRegistry>>,
        ) -> Vec<Box<dyn BaseTool>> {
            vec![Box::new(NamedTool("Read")), Box::new(NamedTool("Write"))]
        }

        fn build_middlewares(
            &self,
            _ctx: &WorkflowAgentContext,
            _model_name: &str,
            _skill_names: &[String],
            _execution_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
        ) -> Vec<Box<dyn crate::middleware::r#trait::Middleware>> {
            Vec::new()
        }

        fn build_tool_resolver(&self) -> Arc<dyn crate::tools::ToolInvocationResolver> {
            Arc::new(crate::tools::DirectToolInvocationResolver)
        }
    }

    struct CapturingBuilder {
        names: Mutex<Vec<String>>,
    }

    impl crate::session::subagent::SubagentV2ContextBuilder for CapturingBuilder {
        #[allow(clippy::too_many_arguments)]
        fn build(
            &self,
            session: Option<Arc<crate::session::Session>>,
            llm: Box<dyn crate::agent::react::ReactLLM + Send + Sync>,
            chain: Arc<crate::middleware::chain::MiddlewareChain>,
            tools: Vec<Arc<dyn BaseTool>>,
            cwd: &str,
            cancel_token: tokio_util::sync::CancellationToken,
            tool_invocation_resolver: Option<Arc<dyn crate::tools::ToolInvocationResolver>>,
            compact_config: Option<peri_acp_types::compact::CompactConfig>,
            context_budget: Option<crate::agent::token::ContextBudget>,
            compact_llm: Option<Arc<dyn peri_model::Model>>,
            agent_id: Option<peri_acp_types::identity::AgentId>,
        ) -> crate::session::subagent::V2SubagentContext {
            *self
                .names
                .lock()
                .expect("self names mutex must remain unpoisoned throughout the test") =
                tools.iter().map(|tool| tool.name().to_string()).collect();
            crate::session::subagent::DefaultSubagentV2ContextBuilder.build(
                session,
                llm,
                chain,
                tools,
                cwd,
                cancel_token,
                tool_invocation_resolver,
                compact_config,
                context_budget,
                compact_llm,
                agent_id,
            )
        }
    }

    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let captured = Arc::new(CapturingBuilder {
        names: Mutex::new(Vec::new()),
    });
    let mut ctx = workflow_context(
        CWD.into(),
        resources.clone() as Arc<dyn SessionResources>,
        Arc::new(DoneModel),
    );
    ctx.middleware_factory = Arc::new(ToolFactory);
    ctx.subagent_ctx_builder =
        Some(Arc::clone(&captured)
            as Arc<
                dyn crate::session::subagent::SubagentV2ContextBuilder,
            >);
    let mut params = params();
    params.allowed_tools = Some(vec!["Read".into()]);
    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute_with_tools(params, vec![Box::new(NamedTool("BoardSubmit"))])
        .await;
    assert!(matches!(result, AgentRunResult::Ok { .. }), "{result:?}");
    let names = captured
        .names
        .lock()
        .expect("self names mutex must remain unpoisoned throughout the test")
        .clone();
    assert!(names.contains(&"Read".to_string()), "{names:?}");
    assert!(names.contains(&"BoardSubmit".to_string()), "{names:?}");
    assert!(!names.contains(&"Write".to_string()), "{names:?}");
}

#[tokio::test]
async fn execute_with_tools_stops_after_successful_protocol_tool_call() {
    use peri_acp_types::tools::{BaseTool, ToolContext};
    use peri_acp_types::workflow::AgentExecutor;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct CountingTool(Arc<AtomicUsize>);

    #[async_trait::async_trait]
    impl BaseTool for CountingTool {
        fn name(&self) -> &str {
            "BoardSubmit"
        }
        fn description(&self) -> &str {
            "fixture protocol tool"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        fn is_direct(&self) -> bool {
            true
        }
        async fn invoke(
            &self,
            _input: serde_json::Value,
            _ctx: ToolContext<'_>,
        ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok("{\"accepted\":true}".into())
        }
    }

    struct Factory;

    #[async_trait::async_trait]
    impl crate::agent::workflow::WorkflowAgentFactory for Factory {
        async fn resolve_agent_definition(
            &self,
            agent_type: &str,
            _cwd: &str,
        ) -> Result<crate::agent::workflow::WorkflowAgentDefinition, String> {
            Err(format!("unexpected agent type: {agent_type}"))
        }

        fn build_tools(
            &self,
            _cwd: &str,
            _disabled: &std::collections::HashSet<String>,
            _execution_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
            _mcp_skill_registry: Option<Arc<peri_acp_types::mcp_skills::McpSkillRegistry>>,
        ) -> Vec<Box<dyn BaseTool>> {
            Vec::new()
        }

        fn build_middlewares(
            &self,
            _ctx: &WorkflowAgentContext,
            _model_name: &str,
            _skill_names: &[String],
            _execution_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
        ) -> Vec<Box<dyn crate::middleware::r#trait::Middleware>> {
            Vec::new()
        }

        fn build_tool_resolver(&self) -> Arc<dyn crate::tools::ToolInvocationResolver> {
            Arc::new(crate::tools::DirectToolInvocationResolver)
        }
    }

    struct SubmitOnceModel {
        requests: Arc<AtomicUsize>,
        tools: Arc<Mutex<Vec<Vec<String>>>>,
    }

    #[async_trait::async_trait]
    impl peri_model::Model for SubmitOnceModel {
        fn capabilities(&self) -> peri_model::ModelCapabilities {
            peri_model::ModelCapabilities {
                supports_streaming: true,
                ..Default::default()
            }
        }

        async fn stream(
            &self,
            request: peri_model::ModelRequest,
            cancellation: tokio_util::sync::CancellationToken,
        ) -> peri_model::ModelResult<peri_model::ModelStream> {
            self.requests.fetch_add(1, Ordering::SeqCst);
            self.tools
                .lock()
                .expect("self tools mutex must remain unpoisoned throughout the test")
                .push(request.tools.iter().map(|tool| tool.name.clone()).collect());
            let saw_result = request
                .messages
                .iter()
                .any(|message| matches!(message, peri_model::ModelMessage::ToolResult { .. }));
            let (message, stop) = if saw_result {
                (
                    peri_model::ModelMessage::assistant_text("done"),
                    peri_model::StopReason::EndTurn,
                )
            } else {
                (
                    peri_model::ModelMessage::assistant(
                        Vec::new(),
                        vec![peri_model::ToolCall::new(
                            "call-1",
                            "BoardSubmit",
                            peri_model::JsonObject::from_value(serde_json::json!({
                                "status": "completed",
                                "result": "evidence"
                            }))?,
                        )],
                    ),
                    peri_model::StopReason::ToolUse,
                )
            };
            let response = peri_model::ModelResponse::try_new(message, stop, None, None)?;
            Ok(peri_model::ModelStream::with_parent_cancellation(
                futures::stream::iter(vec![Ok(peri_model::ModelStreamEvent::Completed(response))]),
                cancellation,
            ))
        }
    }

    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let invocations = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(AtomicUsize::new(0));
    let seen_tools = Arc::new(Mutex::new(Vec::new()));
    let model = Arc::new(SubmitOnceModel {
        requests: Arc::clone(&requests),
        tools: Arc::clone(&seen_tools),
    });
    let mut ctx = workflow_context(
        CWD.into(),
        resources.clone() as Arc<dyn SessionResources>,
        model,
    );
    ctx.middleware_factory = Arc::new(Factory);
    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute_with_tools(
            params(),
            vec![Box::new(CountingTool(Arc::clone(&invocations)))],
        )
        .await;
    assert!(matches!(result, AgentRunResult::Ok { .. }), "{result:?}");
    assert_eq!(invocations.load(Ordering::SeqCst), 1);
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "successful submission must stop before another Reason"
    );
    let seen_tools = seen_tools
        .lock()
        .expect("self tools mutex must remain unpoisoned throughout the test")
        .clone();
    assert!(
        seen_tools
            .first()
            .is_some_and(|tools| tools.iter().any(|name| name == "BoardSubmit")),
        "BoardSubmit must reach the model tool list: {seen_tools:?}"
    );
}
