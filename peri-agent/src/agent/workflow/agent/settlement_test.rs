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

use crate::agent::profile::ExecutionProfile;
use crate::agent::workflow::agent::WorkflowAgentContext;

pub(super) const PARENT: &str = "workflow-parent";
pub(super) const CWD: &str = "/workflow-settle";

pub(super) struct NoopFactory(pub Option<Arc<dyn peri_acp_types::ports::McpPoolPort>>);

#[async_trait::async_trait]
impl crate::agent::workflow::WorkflowAgentFactory for NoopFactory {
    fn mcp_pool(&self) -> Option<Arc<dyn peri_acp_types::ports::McpPoolPort>> {
        self.0.clone()
    }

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
        _frozen: &crate::agent::workflow::WorkflowFrozenView,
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

pub(super) struct DoneModel;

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
pub(super) struct GatedModel {
    pub(super) entered: Arc<tokio::sync::Notify>,
    pub(super) release: Arc<tokio::sync::Notify>,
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

pub(super) fn params() -> AgentRunParams {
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

pub(super) fn workflow_context(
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
        beta_flags: Default::default(),
        profile: ExecutionProfile::default(),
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
        agent_prompt_builder: Arc::new(|_, _, _, _| String::new()),
        model_factory: Arc::new(move |_, _, _| crate::agent::workflow::WorkflowModel {
            model: Arc::clone(&model),
            model_name: "workflow-test".into(),
            tier: None,
        }),
        middleware_factory: Arc::new(NoopFactory(None)),
        system_prompt_fallback: Arc::new(|_, _, _| "fallback".into()),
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
        langfuse_hooks: None,
        langfuse_event_handler: None,
        meta_harness_disabled: Default::default(),
        meta_harness: Default::default(),
        runtime_env: None,
        live_frozen: None,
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

/// 记录每次 run 生效的冻结视图，并在保存 child 时检查父字节一致。
pub(super) struct RecordingFrozenFactory {
    pub(super) views: Arc<std::sync::Mutex<Vec<crate::agent::workflow::WorkflowFrozenView>>>,
}

#[async_trait::async_trait]
impl crate::agent::workflow::WorkflowAgentFactory for RecordingFrozenFactory {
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
        frozen: &crate::agent::workflow::WorkflowFrozenView,
        _model_name: &str,
        _skill_names: &[String],
        _execution_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
    ) -> Vec<Box<dyn crate::middleware::r#trait::Middleware>> {
        self.views.lock().unwrap().push(frozen.clone());
        Vec::new()
    }

    fn build_tool_resolver(&self) -> Arc<dyn crate::tools::ToolInvocationResolver> {
        Arc::new(crate::tools::DirectToolInvocationResolver)
    }
}

/// [回归测试] P0-c：workflow 每次 run 启动时读取已发布刷新快照，持久 child 字节来自
/// 直接父会话当前存储；刷新前的运行保留旧视图。
#[tokio::test]
async fn workflow_run_reads_live_frozen_snapshot_at_start() {
    use crate::session::exec::executor::{FrozenSessionData, LiveFrozenSnapshot};
    use peri_acp_types::session_resources::{
        FrozenSnapshotBytes, FrozenState, NewSession, NewSessionMeta,
    };
    use peri_acp_types::thread::ThreadId;

    let repo = crate::session::test_resources::git_repository();
    let db = tempfile::tempdir().unwrap();
    let store: Arc<dyn SessionResources> = Arc::new(
        peri_resources::sessions::SessionResourcesImpl::open(db.path().join("sessions.db"))
            .await
            .unwrap(),
    );
    let workspace = store.resolve_workspace(repo.path()).await.unwrap();
    let cwd = workspace.cwd.to_string_lossy().into_owned();
    let parent_id = uuid::Uuid::now_v7().to_string();
    let parent = ThreadId::from(parent_id.clone());
    let old_bytes = FrozenSnapshotBytes::new(r#"{"version":5,"snapshot":"old"}"#);
    let new_bytes = FrozenSnapshotBytes::new(r#"{"version":5,"snapshot":"new"}"#);
    store
        .create_session(&NewSession {
            thread_id: parent_id.clone(),
            created_at: peri_time::now_utc_rfc3339(),
            meta: NewSessionMeta {
                title: Some("workflow parent".into()),
                cwd: cwd.clone(),
                parent_thread_id: None,
                hidden: false,
                cancel_policy: Default::default(),
                snapshot_at_message_id: None,
            },
            binding: peri_acp_types::workspace::SessionBinding::from_workspace(&workspace),
            frozen: old_bytes.clone(),
        })
        .await
        .unwrap();

    let views = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut ctx = workflow_context(cwd, Arc::clone(&store), Arc::new(DoneModel));
    ctx.session_id = Some(parent_id.clone());
    ctx.frozen_claude_md = Some("OLD_CLAUDE".into());
    ctx.frozen_skill_summary = Some("OLD_SKILLS".into());
    ctx.frozen_date = Some("1999-12-30".into());
    ctx.meta_harness_disabled = ["OldSlot".to_string()].into();
    ctx.meta_harness = peri_acp_types::meta_harness::MetaHarnessState {
        section_overrides: [("07_runtime".to_owned(), Arc::from("OLD_SECTION"))].into(),
        disabled_middlewares: ["OldSlot".to_string()].into(),
        ..Default::default()
    };
    ctx.runtime_env = Some(peri_acp_types::frozen::FrozenRuntimeEnv {
        platform: "old-platform".into(),
        os_version: "old".into(),
        is_git_repo: false,
    });
    ctx.middleware_factory = Arc::new(RecordingFrozenFactory {
        views: Arc::clone(&views),
    });
    let live = LiveFrozenSnapshot::default();
    ctx.live_frozen = Some(live.clone());
    let executor = crate::agent::workflow::WorkflowAgentExecutor::new(ctx);

    let first = executor.execute(params()).await;
    assert!(matches!(first, AgentRunResult::Ok { .. }), "{first:?}");
    {
        let views = views.lock().unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].claude_md.as_deref(), Some("OLD_CLAUDE"));
        assert_eq!(views[0].skill_summary.as_deref(), Some("OLD_SKILLS"));
        assert_eq!(views[0].date.as_deref(), Some("1999-12-30"));
        assert_eq!(
            views[0]
                .meta_harness
                .section_overrides
                .get("07_runtime")
                .map(AsRef::as_ref),
            Some("OLD_SECTION")
        );
        assert_eq!(
            views[0]
                .runtime_env
                .as_ref()
                .map(|env| env.platform.as_str()),
            Some("old-platform")
        );
    }

    let next = FrozenSessionData::from_frozen_parts(
        crate::session::FrozenContext::builder()
            .system_prompt("NEW_SYSTEM")
            .claude_md("NEW_CLAUDE")
            .skill_summary("NEW_SKILLS")
            .date("2026-12-27")
            .meta_harness(peri_acp_types::meta_harness::MetaHarnessState {
                section_overrides: [("07_runtime".to_owned(), Arc::from("NEW_SECTION"))].into(),
                disabled_middlewares: ["NewSlot".to_string()].into(),
                ..Default::default()
            })
            .runtime_env(Some(peri_acp_types::frozen::FrozenRuntimeEnv {
                platform: "new-platform".into(),
                os_version: "new".into(),
                is_git_repo: true,
            }))
            .build(),
        Some(Arc::from("NEW_LOCAL")),
    );
    store
        .replace_frozen_if_equal(&parent, &old_bytes, &new_bytes)
        .await
        .unwrap();
    live.set(next);

    let mut second_params = params();
    second_params.run_id = "workflow-settle-run-2".into();
    let second = executor.execute(second_params).await;
    assert!(matches!(second, AgentRunResult::Ok { .. }), "{second:?}");
    {
        let views = views.lock().unwrap();
        assert_eq!(views.len(), 2);
        let current = &views[1];
        assert_eq!(current.claude_md.as_deref(), Some("NEW_CLAUDE"));
        assert_eq!(current.claude_local_md.as_deref(), Some("NEW_LOCAL"));
        assert_eq!(current.skill_summary.as_deref(), Some("NEW_SKILLS"));
        assert_eq!(current.date.as_deref(), Some("2026-12-27"));
        assert!(current.meta_harness_disabled.contains("NewSlot"));
        assert!(!current.meta_harness_disabled.contains("OldSlot"));
        assert_eq!(
            current
                .meta_harness
                .section_overrides
                .get("07_runtime")
                .map(AsRef::as_ref),
            Some("NEW_SECTION")
        );
        assert_eq!(
            current
                .runtime_env
                .as_ref()
                .map(|env| env.platform.as_str()),
            Some("new-platform")
        );
    }
    let children = store.list_children(&parent).await.unwrap();
    assert_eq!(children.len(), 2);
    let mut stored = Vec::new();
    for child in children {
        let FrozenState::Present(raw) = store.load_frozen_state(&child.id).await.unwrap() else {
            panic!("missing workflow child snapshot");
        };
        stored.push(raw.as_str().to_owned());
    }
    stored.sort();
    let mut expected = vec![old_bytes.as_str().to_owned(), new_bytes.as_str().to_owned()];
    expected.sort();
    assert_eq!(
        stored, expected,
        "each workflow child must persist the direct parent snapshot current at its run"
    );
}

/// [回归测试] 同一 workflow run 的后续 agent 执行保留启动时视图；新 run 才读取新快照。
#[tokio::test]
async fn workflow_run_keeps_start_frozen_view_across_agents() {
    use crate::session::exec::executor::{FrozenSessionData, LiveFrozenSnapshot};
    use crate::session::test_resources::mock::MockSessionResources;

    let resources = MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let views = Arc::new(std::sync::Mutex::new(Vec::new()));
    let old_harness = peri_acp_types::meta_harness::MetaHarnessState {
        section_overrides: [("07_runtime".to_owned(), Arc::from("OLD_SECTION"))].into(),
        ..Default::default()
    };
    let old_env = peri_acp_types::frozen::FrozenRuntimeEnv {
        platform: "old-platform".into(),
        os_version: "old".into(),
        is_git_repo: false,
    };
    let mut ctx = workflow_context(
        CWD.into(),
        Arc::clone(&resources) as Arc<dyn SessionResources>,
        Arc::new(DoneModel),
    );
    ctx.meta_harness = old_harness.clone();
    ctx.runtime_env = Some(old_env.clone());
    ctx.middleware_factory = Arc::new(RecordingFrozenFactory {
        views: Arc::clone(&views),
    });
    let live = LiveFrozenSnapshot::default();
    live.set(FrozenSessionData::from_frozen_parts(
        crate::session::FrozenContext::builder()
            .claude_md("OLD_CLAUDE")
            .meta_harness(old_harness)
            .runtime_env(Some(old_env))
            .build(),
        None,
    ));
    ctx.live_frozen = Some(live.clone());
    let executor = crate::agent::workflow::WorkflowAgentExecutor::new(ctx);

    executor.begin_run("run-1");
    live.set(FrozenSessionData::from_frozen_parts(
        crate::session::FrozenContext::builder()
            .claude_md("NEW_CLAUDE")
            .meta_harness(peri_acp_types::meta_harness::MetaHarnessState {
                section_overrides: [("07_runtime".to_owned(), Arc::from("NEW_SECTION"))].into(),
                ..Default::default()
            })
            .runtime_env(Some(peri_acp_types::frozen::FrozenRuntimeEnv {
                platform: "new-platform".into(),
                os_version: "new".into(),
                is_git_repo: true,
            }))
            .build(),
        None,
    ));

    for _ in 0..2 {
        let mut same_run = params();
        same_run.run_id = "run-1".into();
        let result = executor.execute(same_run).await;
        assert!(matches!(result, AgentRunResult::Ok { .. }), "{result:?}");
    }
    {
        let views = views.lock().unwrap();
        assert_eq!(views.len(), 2);
        for view in views.iter() {
            assert_eq!(view.claude_md.as_deref(), Some("OLD_CLAUDE"));
            assert_eq!(
                view.meta_harness
                    .section_overrides
                    .get("07_runtime")
                    .map(AsRef::as_ref),
                Some("OLD_SECTION")
            );
            assert_eq!(
                view.runtime_env.as_ref().map(|env| env.platform.as_str()),
                Some("old-platform")
            );
        }
    }

    let mut next_run = params();
    next_run.run_id = "run-2".into();
    let result = executor.execute(next_run).await;
    assert!(matches!(result, AgentRunResult::Ok { .. }), "{result:?}");
    {
        let views = views.lock().unwrap();
        assert_eq!(views.len(), 3);
        let current = &views[2];
        assert_eq!(current.claude_md.as_deref(), Some("NEW_CLAUDE"));
        assert_eq!(
            current
                .meta_harness
                .section_overrides
                .get("07_runtime")
                .map(AsRef::as_ref),
            Some("NEW_SECTION")
        );
        assert_eq!(
            current
                .runtime_env
                .as_ref()
                .map(|env| env.platform.as_str()),
            Some("new-platform")
        );
    }
    executor.forget_run("run-1");
    executor.forget_run("run-2");
}

struct RefreshingDefinitionFactory {
    live: crate::session::exec::executor::LiveFrozenSnapshot,
    next: crate::session::exec::executor::FrozenSessionData,
    views: Arc<std::sync::Mutex<Vec<crate::agent::workflow::WorkflowFrozenView>>>,
}

#[async_trait::async_trait]
impl crate::agent::workflow::WorkflowAgentFactory for RefreshingDefinitionFactory {
    async fn resolve_agent_definition(
        &self,
        _agent_type: &str,
        _cwd: &str,
    ) -> Result<crate::agent::workflow::WorkflowAgentDefinition, String> {
        // 模拟 run 捕获视图后、prompt 渲染前父会话完成刷新。
        self.live.set(self.next.clone());
        Ok(crate::agent::workflow::WorkflowAgentDefinition::default())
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
        frozen: &crate::agent::workflow::WorkflowFrozenView,
        _model_name: &str,
        _skill_names: &[String],
        _execution_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
    ) -> Vec<Box<dyn crate::middleware::r#trait::Middleware>> {
        self.views.lock().unwrap().push(frozen.clone());
        Vec::new()
    }

    fn build_tool_resolver(&self) -> Arc<dyn crate::tools::ToolInvocationResolver> {
        Arc::new(crate::tools::DirectToolInvocationResolver)
    }
}

/// [回归测试] P2：run 启动后父会话刷新完成时，prompt fallback/builder 与中间件
/// 仍只消费 run 启动时捕获的完整快照（meta_harness/runtime_env/date 同代）。
#[tokio::test]
async fn workflow_prompt_rendering_stays_on_run_start_snapshot_during_parent_refresh() {
    use crate::agent::workflow::{WorkflowAgentPromptBuilder, WorkflowSystemPromptFallback};
    use crate::session::exec::executor::{FrozenSessionData, LiveFrozenSnapshot};
    use crate::session::test_resources::mock::MockSessionResources;

    let resources = MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let old_env = peri_acp_types::frozen::FrozenRuntimeEnv {
        platform: "old-platform".into(),
        os_version: "old".into(),
        is_git_repo: false,
    };
    let old_snapshot = FrozenSessionData::from_frozen_parts(
        crate::session::FrozenContext::builder()
            .system_prompt("OLD_SYSTEM")
            .claude_md("OLD_CLAUDE")
            .date("1999-12-30")
            .language(Some("zh-CN"))
            .meta_harness(peri_acp_types::meta_harness::MetaHarnessState {
                section_overrides: [("07_runtime".to_owned(), Arc::from("OLD_SECTION"))].into(),
                disabled_middlewares: ["OldSlot".to_string()].into(),
                ..Default::default()
            })
            .runtime_env(Some(old_env.clone()))
            .build(),
        Some(Arc::from("OLD_LOCAL")),
    );
    let new_snapshot = FrozenSessionData::from_frozen_parts(
        crate::session::FrozenContext::builder()
            .system_prompt("NEW_SYSTEM")
            .claude_md("NEW_CLAUDE")
            .date("2026-12-27")
            .language(Some("ja-JP"))
            .meta_harness(peri_acp_types::meta_harness::MetaHarnessState {
                section_overrides: [("07_runtime".to_owned(), Arc::from("NEW_SECTION"))].into(),
                disabled_middlewares: ["NewSlot".to_string()].into(),
                ..Default::default()
            })
            .runtime_env(Some(peri_acp_types::frozen::FrozenRuntimeEnv {
                platform: "new-platform".into(),
                os_version: "new".into(),
                is_git_repo: true,
            }))
            .build(),
        Some(Arc::from("NEW_LOCAL")),
    );
    let live = LiveFrozenSnapshot::default();
    live.set(old_snapshot.clone());
    let views = Arc::new(std::sync::Mutex::new(Vec::new()));
    let rendered = Arc::new(std::sync::Mutex::new(Vec::new()));
    let rendered_for_builder = Arc::clone(&rendered);
    let builder: WorkflowAgentPromptBuilder = Arc::new(move |_, frozen, _, _| {
        let text = format!(
            "BUILDER|{}|{}|{}|{}",
            frozen.date.clone().unwrap_or_default(),
            frozen
                .meta_harness
                .section_overrides
                .get("07_runtime")
                .map(AsRef::as_ref)
                .unwrap_or_default(),
            frozen
                .runtime_env
                .as_ref()
                .map(|env| env.platform.as_str())
                .unwrap_or_default(),
            frozen.claude_md.clone().unwrap_or_default(),
        );
        rendered_for_builder.lock().unwrap().push(text.clone());
        text
    });
    let rendered_for_fallback = Arc::clone(&rendered);
    let fallback: WorkflowSystemPromptFallback = Arc::new(move |frozen, _, _| {
        let text = format!(
            "FALLBACK|{}|{}|{}|{}",
            frozen.date.clone().unwrap_or_default(),
            frozen
                .meta_harness
                .section_overrides
                .get("07_runtime")
                .map(AsRef::as_ref)
                .unwrap_or_default(),
            frozen
                .runtime_env
                .as_ref()
                .map(|env| env.platform.as_str())
                .unwrap_or_default(),
            frozen.claude_md.clone().unwrap_or_default(),
        );
        rendered_for_fallback.lock().unwrap().push(text.clone());
        text
    });

    let mut ctx = workflow_context(
        CWD.into(),
        Arc::clone(&resources) as Arc<dyn SessionResources>,
        Arc::new(DoneModel),
    );
    ctx.system_prompt = None;
    ctx.meta_harness = old_snapshot.v2_frozen().meta_harness.clone();
    ctx.frozen_date = Some("1999-12-30".into());
    ctx.frozen_language = Some("zh-CN".into());
    ctx.frozen_claude_md = Some("OLD_CLAUDE".into());
    ctx.runtime_env = Some(old_env);
    ctx.live_frozen = Some(live.clone());
    ctx.agent_prompt_builder = builder;
    ctx.system_prompt_fallback = fallback;
    ctx.middleware_factory = Arc::new(RefreshingDefinitionFactory {
        live: live.clone(),
        next: new_snapshot,
        views: Arc::clone(&views),
    });
    let executor = crate::agent::workflow::WorkflowAgentExecutor::new(ctx);
    executor.begin_run("concurrent-run");

    let mut builder_run = params();
    builder_run.run_id = "concurrent-run".into();
    builder_run.agent_type = Some("custom".into());
    let result = executor.execute(builder_run).await;
    assert!(matches!(result, AgentRunResult::Ok { .. }), "{result:?}");
    assert_eq!(
        live.get().unwrap().claude_md(),
        Some("NEW_CLAUDE"),
        "parent refresh completed after run start"
    );
    {
        let rendered = rendered.lock().unwrap();
        assert_eq!(rendered.len(), 1);
        assert_eq!(
            rendered[0],
            "BUILDER|1999-12-30|OLD_SECTION|old-platform|OLD_CLAUDE"
        );
        let views = views.lock().unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(
            views[0]
                .meta_harness
                .section_overrides
                .get("07_runtime")
                .map(AsRef::as_ref),
            Some("OLD_SECTION")
        );
        assert_eq!(
            views[0]
                .runtime_env
                .as_ref()
                .map(|env| env.platform.as_str()),
            Some("old-platform")
        );
    }

    let mut fallback_run = params();
    fallback_run.run_id = "fallback-run".into();
    let result = executor.execute(fallback_run).await;
    assert!(matches!(result, AgentRunResult::Ok { .. }), "{result:?}");
    let rendered = rendered.lock().unwrap();
    assert_eq!(
        rendered.last().map(String::as_str),
        Some("FALLBACK|2026-12-27|NEW_SECTION|new-platform|NEW_CLAUDE")
    );
}
