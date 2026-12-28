//! 真实 `session/cancel` 通知必须使跨 turn 的后台摘要失效。

use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use peri_agent::agent::compact_v2::CompactConfig;
use peri_agent::agent::events_v2::EventBus;
use peri_agent::agent::events_v2::EventBusConfig;
use peri_agent::agent::events_v2::EventHandles;
use peri_agent::agent::events_v2::ObserveEvent;
use peri_agent::agent::stages::compact::run_compact;
use peri_agent::agent::stages::compact::PendingCompact;
use peri_agent::agent::stages::CompactInput;
use peri_agent::agent::stages::StageContext;
use peri_agent::agent::token::ContextBudget;
use peri_agent::messages::BaseMessage;
use peri_agent::session::FrozenContext;
use peri_agent::session::Session;
use peri_model::Model;
use peri_model::ModelCapabilities;
use peri_model::ModelMessage;
use peri_model::ModelRequest;
use peri_model::ModelResponse;
use peri_model::ModelResult;
use peri_model::ModelStream;
use peri_model::StopReason;
use peri_model::TokenUsage;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::host::handle_notification;
use crate::host::AcpServerConfig;
use crate::host::SessionState;
use crate::provider::LlmProvider;

struct InFlightGuard(Arc<AtomicUsize>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct PausedSummary {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    completed: tokio::sync::Notify,
    calls: AtomicUsize,
    in_flight: Arc<AtomicUsize>,
}

#[async_trait]
impl Model for PausedSummary {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        _cancellation: CancellationToken,
    ) -> ModelResult<ModelStream> {
        Err(peri_model::ModelError::cancelled())
    }

    async fn complete(
        &self,
        _request: ModelRequest,
        _cancellation: CancellationToken,
    ) -> ModelResult<ModelResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        let _guard = InFlightGuard(Arc::clone(&self.in_flight));
        self.entered.notify_one();
        self.release.notified().await;
        let response = ModelResponse::try_new(
            ModelMessage::assistant_text(
                "<summary>RECOVERED: work completed; continue the task.</summary>",
            ),
            StopReason::EndTurn,
            None,
            None,
        )?;
        self.completed.notify_one();
        Ok(response)
    }
}

struct CrossTurnFixture {
    _tmp: tempfile::TempDir,
    cfg: AcpServerConfig,
    sessions: HashMap<String, SessionState>,
    sid: String,
    session: Arc<Session>,
    pending: Arc<PendingCompact>,
    summary: Arc<PausedSummary>,
    in_flight: Arc<AtomicUsize>,
    turn1_cancel: CancellationToken,
}

fn empty_session_state(sid: &str, cwd: String, cancel: CancellationToken) -> SessionState {
    SessionState {
        session_id: sid.to_owned(),
        thread_id: sid.to_owned(),
        cwd,
        environment: None,
        closing: false,
        close_in_flight: 0,
        context_ownership: crate::host::ContextOwnership::Resident,
        history_payloads: Vec::new(),
        structure_version: 0,
        session_generation: crate::host::next_session_generation(),
        history_window: Default::default(),
        live_delivery: None,
        event_health: Default::default(),
        cancel_token: Some(cancel),
        interaction_gate: Arc::new(tokio::sync::Mutex::new(())),
        host_request_seq: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        continuation_armed: false,
        continuation_epoch: 0,
        continuation_in_flight: false,
        continuation_mq_steering_pending: false,
        recovery_settlement_pending: false,
        view_only: false,
        frozen: None,
        frozen_bytes: None,
        recall_items: Vec::new(),
        agent_pool: crate::session::agent_pool::AgentPool::new(),
        title: None,
        tags: Vec::new(),
    }
}

fn build_compact_context(
    session: &Arc<Session>,
    summary: Arc<PausedSummary>,
    pending: Arc<PendingCompact>,
    input_tokens: u32,
) -> (StageContext, EventHandles) {
    let (bus, handles) = EventBus::new(EventBusConfig::default());
    let ctx = StageContext::builder(
        session.start_attempt(),
        session.transcript(),
        session.queue().clone(),
    )
    .with_compact_llm(summary)
    .with_context_budget(ContextBudget::new(100_000))
    .with_compact_config(CompactConfig::default())
    .with_async_compact(true)
    .with_pending_compact(pending)
    .with_event_bus(Arc::new(bus))
    .build();
    ctx.compact.token_tracker.write().accumulate(&TokenUsage {
        input_tokens,
        output_tokens: 0,
        cache_creation_input_tokens: None,
        cache_read_input_tokens: None,
    });
    (ctx, handles)
}

async fn start_cross_turn_compact() -> CrossTurnFixture {
    let tmp = tempfile::TempDir::new().unwrap();
    let config = super::make_peri_config_with_provider(super::make_provider_config(
        "a",
        "openai",
        "unused-test-key",
        "gpt-4o",
    ));
    let provider = LlmProvider::from_config(&config).unwrap();
    let cfg = super::make_server_config(config, provider, &tmp).await;
    let sid = "compact-cancel-session".to_owned();
    let cwd = tmp.path().to_str().unwrap().to_owned();
    crate::host::executor_flow_tests::execution_fixture::register_session_row(
        &cfg.session_resources,
        &sid,
        tmp.path(),
    )
    .await;
    cfg.session_manager.ensure_session(&sid, &cwd);
    cfg.session_manager.ensure_session_caps(&sid);
    let pending = Arc::clone(
        &cfg.session_manager
            .get_session(&sid)
            .expect("runtime registered")
            .pending_compact,
    );
    let turn1_cancel = CancellationToken::new();
    let sessions = HashMap::from([(
        sid.clone(),
        empty_session_state(&sid, cwd.clone(), turn1_cancel.clone()),
    )]);
    let session = Session::new_with_cancel(
        Arc::from(cwd.as_str()),
        FrozenContext::builder().build(),
        Some(sid.clone()),
        Arc::new(turn1_cancel.clone()),
    );
    {
        let transcript = session.transcript();
        let mut guard = transcript.write();
        *guard = std::mem::take(&mut *guard)
            .with_persistence(cfg.session_resources.clone(), sid.clone());
    }
    session
        .transcript()
        .write()
        .append(BaseMessage::human("old instruction"));
    let summary = Arc::new(PausedSummary::default());
    let in_flight = Arc::clone(&summary.in_flight);
    let (ctx, _handles) =
        build_compact_context(&session, Arc::clone(&summary), Arc::clone(&pending), 80_000);
    let output = run_compact(CompactInput {
        context: ctx.clone(),
        has_tool_calls: false,
    })
    .await
    .expect("compact boundary");
    assert!(!output.compacted, "async compaction only reserves a slot");
    tokio::time::timeout(Duration::from_secs(5), summary.entered.notified())
        .await
        .expect("background summary must start");
    // 正常结束 turn1：只释放上下文与 Host 当前 turn token，不取消 token。
    drop(ctx);
    let mut sessions = sessions;
    sessions.get_mut(&sid).unwrap().cancel_token = None;
    assert!(
        !turn1_cancel.is_cancelled(),
        "normal turn exit must not cancel the turn token"
    );
    CrossTurnFixture {
        _tmp: tmp,
        cfg,
        sessions,
        sid,
        session,
        pending,
        summary,
        in_flight,
        turn1_cancel,
    }
}

async fn wait_no_task_in_flight(in_flight: &Arc<AtomicUsize>) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while in_flight.load(Ordering::SeqCst) != 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("session cancel must tear down the background summary task");
}

#[tokio::test]
async fn session_cancel_when_idle_invalidates_cross_turn_pending_compact() {
    let fixture = start_cross_turn_compact().await;
    let mut sessions = fixture.sessions;
    let outcome = handle_notification(
        "session/cancel",
        &json!({"sessionId": fixture.sid}),
        &mut sessions,
        &fixture.cfg,
    )
    .await;
    assert!(outcome.continuation.is_none());
    assert!(sessions[&fixture.sid].cancel_token.is_none());
    wait_no_task_in_flight(&fixture.in_flight).await;
    assert_eq!(fixture.summary.calls.load(Ordering::SeqCst), 1);

    fixture.summary.release.notify_one();
    let (ctx2, mut events) = build_compact_context(
        &fixture.session,
        Arc::clone(&fixture.summary),
        Arc::clone(&fixture.pending),
        50_000,
    );
    let output = run_compact(CompactInput {
        context: ctx2.clone(),
        has_tool_calls: false,
    })
    .await
    .expect("later compact observation");
    assert!(!output.compacted, "cancelled summary must not publish");
    {
        let transcript = ctx2.session.transcript.read();
        let visible = transcript.visible_messages();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].content(), "old instruction");
        assert!(!transcript.full_compaction_committed());
    }
    assert!(!std::iter::from_fn(|| events.try_observe())
        .any(|event| matches!(event, ObserveEvent::MessagesCompacted { .. })));
}

#[tokio::test]
async fn session_cancel_in_turn2_invalidates_completed_cross_turn_compact() {
    let fixture = start_cross_turn_compact().await;
    fixture.summary.release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), fixture.summary.completed.notified())
        .await
        .expect("background summary must finish");
    wait_no_task_in_flight(&fixture.in_flight).await;

    let turn2_cancel = CancellationToken::new();
    let mut sessions = fixture.sessions;
    sessions.get_mut(&fixture.sid).unwrap().cancel_token = Some(turn2_cancel.clone());
    handle_notification(
        "session/cancel",
        &json!({"sessionId": fixture.sid}),
        &mut sessions,
        &fixture.cfg,
    )
    .await;
    assert!(
        turn2_cancel.is_cancelled(),
        "session cancel must still cancel the active turn2 token"
    );

    let (ctx2, mut events) = build_compact_context(
        &fixture.session,
        Arc::clone(&fixture.summary),
        Arc::clone(&fixture.pending),
        50_000,
    );
    let output = run_compact(CompactInput {
        context: ctx2.clone(),
        has_tool_calls: false,
    })
    .await
    .expect("later compact observation");
    assert!(
        !output.compacted,
        "cancelled turn1 summary must not publish during turn2"
    );
    {
        let transcript = ctx2.session.transcript.read();
        let visible = transcript.visible_messages();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].content(), "old instruction");
        assert!(!transcript.full_compaction_committed());
    }
    assert_eq!(fixture.summary.calls.load(Ordering::SeqCst), 1);
    assert!(!std::iter::from_fn(|| events.try_observe())
        .any(|event| matches!(event, ObserveEvent::MessagesCompacted { .. })));
    assert!(!fixture.turn1_cancel.is_cancelled());
}
