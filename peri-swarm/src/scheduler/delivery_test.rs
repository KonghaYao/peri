//! Scheduler tick tests: schedule advance, delivery mapping, lease recovery.
//!
//! Delivery is exercised through [`super::delivery::DeliveryTargets`] with a
//! stub that returns the exact `SwarmError` shapes the real service produces;
//! the store is the in-memory v3 implementation, so occurrence uniqueness and
//! the claim CAS are the production ones.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;

use super::delivery::DeliveryTargets;
use super::Scheduler;
use crate::config::AutomationsConfig;
use crate::domain::{
    issue_id, AgentDefinition, AgentRow, AutomationAgentConfig, AutomationEnvironment,
    AutomationExpectation, AutomationInputContent, AutomationInputMessage, AutomationPatch,
    AutomationRow, AutomationSchedule, AutomationStatus, AutomationTarget, ErrorCode, ErrorKind,
    InvocationRow, InvocationSource, InvocationStatus, LogicalId, MultiAgent, PauseReason,
    SessionState, SkipReason, SwarmError, AUTOMATION_ID_PREFIX, AUTOMATION_INVOCATION_ID_PREFIX,
};
use crate::service::CreateSessionCommand;
use crate::store::{AgentStore, AutomationStore, MemorySwarmStore, SwarmStore};

const NOW: i64 = 1_800_000_000;

#[derive(Default)]
struct StubTargets {
    create: Mutex<VecDeque<Result<String, SwarmError>>>,
    states: Mutex<VecDeque<Result<SessionState, SwarmError>>>,
    accepts: Mutex<VecDeque<Result<(), SwarmError>>>,
    commands: Mutex<Vec<CreateSessionCommand>>,
    submissions: Mutex<Vec<crate::domain::InputSubmission>>,
    /// Applied while `session_state` answers, simulating an `automations.update`
    /// that replaces the target between the scheduler's read and `finish`.
    switch_target: Mutex<Option<(Arc<MemorySwarmStore>, String, AutomationTarget)>>,
}

impl StubTargets {
    fn created(&self, session_id: &str) -> &Self {
        self.create
            .lock()
            .unwrap()
            .push_back(Ok(session_id.to_owned()));
        self
    }

    fn state(&self, state: SessionState) -> &Self {
        self.states.lock().unwrap().push_back(Ok(state));
        self
    }

    fn state_error(&self, error: SwarmError) -> &Self {
        self.states.lock().unwrap().push_back(Err(error));
        self
    }

    fn accepted(&self) -> &Self {
        self.accepts.lock().unwrap().push_back(Ok(()));
        self
    }

    fn accept_error(&self, error: SwarmError) -> &Self {
        self.accepts.lock().unwrap().push_back(Err(error));
        self
    }

    fn switching_target(
        &self,
        store: &Arc<MemorySwarmStore>,
        automation_id: &str,
        target: AutomationTarget,
    ) -> &Self {
        *self.switch_target.lock().unwrap() =
            Some((Arc::clone(store), automation_id.to_owned(), target));
        self
    }
}

#[async_trait]
impl DeliveryTargets for StubTargets {
    async fn create_session(&self, command: CreateSessionCommand) -> Result<String, SwarmError> {
        self.commands.lock().unwrap().push(command);
        self.create
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected create_session call")
    }

    async fn session_state(&self, _logical_id: &LogicalId) -> Result<SessionState, SwarmError> {
        let switch = self.switch_target.lock().unwrap().take();
        if let Some((store, id, target)) = switch {
            let current = store
                .get_automation(&id)
                .await
                .expect("read automation")
                .expect("automation row");
            store
                .update_automation(
                    &id,
                    AutomationPatch {
                        target: Some(target),
                        expected: Some(AutomationExpectation {
                            schedule: current.schedule,
                            next_run_at: current.next_run_at,
                            target: current.target,
                        }),
                        ..AutomationPatch::default()
                    },
                )
                .await
                .expect("switch target");
        }
        self.states
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected session_state call")
    }

    async fn accept_turn(
        &self,
        _logical_id: &LogicalId,
        submission: crate::domain::InputSubmission,
    ) -> Result<(), SwarmError> {
        self.submissions.lock().unwrap().push(submission);
        self.accepts
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected accept_turn call")
    }
}

fn config(max_attempts: u32) -> AutomationsConfig {
    AutomationsConfig {
        enabled: true,
        tick: Duration::from_millis(100),
        batch: 16,
        lease: Duration::from_secs(120),
        max_attempts,
    }
}

fn workspace() -> tempfile::TempDir {
    tempfile::tempdir().expect("temporary workspace")
}

fn scheduler(
    targets: Arc<StubTargets>,
    store: Arc<MemorySwarmStore>,
    workspace_root: &std::path::Path,
    max_attempts: u32,
) -> Scheduler {
    let targets: Arc<dyn DeliveryTargets> = targets;
    let store: Arc<dyn SwarmStore> = store;
    Scheduler::new(
        targets,
        store,
        workspace_root.to_path_buf(),
        config(max_attempts),
    )
}

fn inline_agent() -> AutomationAgentConfig {
    AutomationAgentConfig {
        model: "gpt-5".to_owned(),
        instructions: Some("be terse".to_owned()),
        tools: Vec::new(),
        multi_agent: MultiAgent::disabled(),
        reasoning: Default::default(),
        service_tier: Default::default(),
        text: Default::default(),
        compaction: Default::default(),
        experimental: Default::default(),
    }
}

fn input(text: &str) -> Vec<AutomationInputMessage> {
    vec![AutomationInputMessage {
        content: vec![AutomationInputContent::InputText {
            text: text.to_owned(),
        }],
        role: Default::default(),
        kind: Default::default(),
    }]
}

fn automation(
    id: &str,
    schedule: AutomationSchedule,
    next_run_at: i64,
    target: AutomationTarget,
) -> AutomationRow {
    AutomationRow {
        id: id.to_owned(),
        created_at: NOW - 100,
        name: "nightly".to_owned(),
        status: AutomationStatus::Active,
        pause_reason: None,
        created_by: crate::domain::AutomationCreatedBy::Developer,
        metadata: BTreeMap::new(),
        schedule,
        next_run_at: Some(next_run_at),
        target,
    }
}

fn periodic() -> AutomationSchedule {
    AutomationSchedule::Periodic {
        expression: "*/5 * * * *".to_owned(),
        timezone: "UTC".to_owned(),
    }
}

fn new_session_target() -> AutomationTarget {
    AutomationTarget::NewSession {
        agent: Some(inline_agent()),
        agent_id: None,
        environment: AutomationEnvironment::None,
        input: input("hello"),
        metadata: BTreeMap::new(),
        vault_ids: Vec::new(),
        session_id: None,
    }
}

fn existing_target(session_id: &str) -> AutomationTarget {
    AutomationTarget::ExistingSession {
        instructions: "do it".to_owned(),
        session_id: session_id.to_owned(),
        agent_id: None,
    }
}

fn queued_invocation(automation_id: &str, scheduled_at: Option<i64>) -> InvocationRow {
    InvocationRow {
        automation_id: automation_id.to_owned(),
        id: issue_id(AUTOMATION_INVOCATION_ID_PREFIX),
        created_at: NOW - 1,
        scheduled_at,
        status: InvocationStatus::Queued,
        source: InvocationSource::Manual,
        session_id: None,
        error: None,
        skip_reason: None,
        claimed_by: None,
        lease_expires_at: None,
        attempts: 0,
        finished_at: None,
    }
}

async fn stored(store: &MemorySwarmStore, id: &str) -> AutomationRow {
    store
        .get_automation(id)
        .await
        .expect("store read")
        .expect("automation exists")
}

async fn invocations(store: &MemorySwarmStore, id: &str) -> Vec<InvocationRow> {
    let window = crate::domain::ResourceWindow::desc(10);
    store
        .list_invocations(id, &window)
        .await
        .expect("invocation page")
}

#[tokio::test]
async fn a_due_once_schedule_completes_after_one_delivery() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let targets = Arc::new(StubTargets::default());
    targets.created("agent-session");
    let schedule = AutomationSchedule::Once { run_at: NOW - 1 };
    store
        .create_automation(automation(
            "auto_once",
            schedule,
            NOW - 1,
            new_session_target(),
        ))
        .await
        .unwrap();
    let scheduler = scheduler(
        Arc::clone(&targets),
        Arc::clone(&store),
        workspace.path(),
        5,
    );

    scheduler.run_once(NOW).await.expect("tick");

    let row = stored(&store, "auto_once").await;
    assert_eq!(row.status, AutomationStatus::Completed);
    assert_eq!(row.next_run_at, None);
    let invocation = &invocations(&store, "auto_once").await[0];
    assert_eq!(invocation.status, InvocationStatus::Completed);
    assert_eq!(invocation.session_id.as_deref(), Some("agent-session"));
    assert_eq!(invocation.scheduled_at, Some(NOW - 1));

    scheduler.run_once(NOW + 1).await.expect("second tick");
    assert_eq!(invocations(&store, "auto_once").await.len(), 1);
}

#[tokio::test]
async fn a_periodic_schedule_advances_past_the_fired_occurrence() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let targets = Arc::new(StubTargets::default());
    targets.created("agent-session");
    store
        .create_automation(automation(
            "auto_periodic",
            periodic(),
            NOW - 30,
            new_session_target(),
        ))
        .await
        .unwrap();
    let scheduler = scheduler(
        Arc::clone(&targets),
        Arc::clone(&store),
        workspace.path(),
        5,
    );

    scheduler.run_once(NOW).await.expect("tick");

    let row = stored(&store, "auto_periodic").await;
    assert_eq!(row.status, AutomationStatus::Active);
    let next = row.next_run_at.expect("next occurrence");
    assert!(next > NOW);
    assert_eq!(next % 300, 0);
    let invocation = &invocations(&store, "auto_periodic").await[0];
    assert_eq!(invocation.status, InvocationStatus::Completed);
}

#[tokio::test]
async fn an_existing_session_accepts_one_user_turn_with_a_deterministic_id() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let targets = Arc::new(StubTargets::default());
    targets.state(SessionState::Idle);
    targets.accepted();
    store
        .create_automation(automation(
            "auto_existing",
            periodic(),
            NOW - 1,
            existing_target("agent-target"),
        ))
        .await
        .unwrap();
    let scheduler = scheduler(
        Arc::clone(&targets),
        Arc::clone(&store),
        workspace.path(),
        5,
    );

    scheduler.run_once(NOW).await.expect("tick");

    let invocation = &invocations(&store, "auto_existing").await[0];
    assert_eq!(invocation.status, InvocationStatus::Completed);
    assert_eq!(invocation.session_id.as_deref(), Some("agent-target"));
    let submissions = targets.submissions.lock().unwrap();
    let submission = &submissions[0];
    let target = LogicalId::parse("agent-target").unwrap();
    assert_eq!(
        submission.input_id,
        crate::domain::input_id::input_id_for_key(
            &target,
            &format!("automation:{}", invocation.id)
        )
    );
    assert_eq!(submission.kind, crate::domain::InputKind::User);
    assert_eq!(submission.mode, crate::domain::InputMode::Turn);
    assert_eq!(submission.text.as_deref(), Some("do it"));
}

#[tokio::test]
async fn a_missing_existing_session_fails_and_pauses() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let targets = Arc::new(StubTargets::default());
    targets.state_error(SwarmError::new(
        crate::domain::ErrorKind::NotFound,
        crate::domain::ErrorCode::UnknownAgent,
        "missing",
    ));
    store
        .create_automation(automation(
            "auto_target",
            periodic(),
            NOW - 1,
            existing_target("agent-target"),
        ))
        .await
        .unwrap();
    let scheduler = scheduler(
        Arc::clone(&targets),
        Arc::clone(&store),
        workspace.path(),
        5,
    );

    scheduler.run_once(NOW).await.expect("tick");

    let row = stored(&store, "auto_target").await;
    assert_eq!(row.status, AutomationStatus::Paused);
    assert_eq!(row.pause_reason, Some(PauseReason::TargetSessionFailed));
    assert_eq!(row.next_run_at, None);
    let invocation = &invocations(&store, "auto_target").await[0];
    assert_eq!(invocation.status, InvocationStatus::Failed);
    assert_eq!(
        invocation.error.as_ref().unwrap().code,
        "target_session_failed"
    );
}

#[tokio::test]
async fn a_stopped_existing_session_fails_and_pauses() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let targets = Arc::new(StubTargets::default());
    targets.state(SessionState::Stopped);
    store
        .create_automation(automation(
            "auto_stopped",
            periodic(),
            NOW - 1,
            existing_target("agent-target"),
        ))
        .await
        .unwrap();
    let scheduler = scheduler(
        Arc::clone(&targets),
        Arc::clone(&store),
        workspace.path(),
        5,
    );

    scheduler.run_once(NOW).await.expect("tick");

    assert_eq!(
        stored(&store, "auto_stopped").await.status,
        AutomationStatus::Paused
    );
    assert_eq!(
        invocations(&store, "auto_stopped").await[0]
            .error
            .as_ref()
            .unwrap()
            .code,
        "target_session_failed"
    );
}

#[tokio::test]
async fn a_once_with_a_dead_target_pauses_and_resume_retriggers_it() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let targets = Arc::new(StubTargets::default());
    for _ in 0..2 {
        targets.state_error(SwarmError::new(
            crate::domain::ErrorKind::NotFound,
            crate::domain::ErrorCode::UnknownAgent,
            "missing",
        ));
    }
    let now = crate::domain::official::unix_now();
    let schedule = AutomationSchedule::Once { run_at: now - 1 };
    store
        .create_automation(automation(
            "auto_once_target",
            schedule,
            now - 1,
            existing_target("agent-target"),
        ))
        .await
        .unwrap();
    let scheduler = scheduler(
        Arc::clone(&targets),
        Arc::clone(&store),
        workspace.path(),
        5,
    );

    scheduler.run_once(now).await.expect("first tick");

    let row = stored(&store, "auto_once_target").await;
    assert_eq!(row.status, AutomationStatus::Paused);
    assert_eq!(row.pause_reason, Some(PauseReason::TargetSessionFailed));
    assert_eq!(row.next_run_at, None);
    let failed = &invocations(&store, "auto_once_target").await[0];
    assert_eq!(failed.status, InvocationStatus::Failed);
    assert_eq!(failed.error.as_ref().unwrap().code, "target_session_failed");

    // The completed claim is reopened as paused, so resume is accepted and
    // schedules a fresh occurrence for the two-tick retry.
    crate::service::automations::resume_automation(store.as_ref(), "auto_once_target")
        .await
        .expect("resume");
    let row = stored(&store, "auto_once_target").await;
    assert_eq!(row.status, AutomationStatus::Active);
    let retry_at = row.next_run_at.expect("retry occurrence");
    assert!(
        retry_at > now - 1,
        "the retry must not reuse the failed occurrence"
    );

    scheduler.run_once(retry_at).await.expect("retry tick");

    let row = stored(&store, "auto_once_target").await;
    assert_eq!(row.status, AutomationStatus::Paused);
    assert_eq!(row.pause_reason, Some(PauseReason::TargetSessionFailed));
    let history = invocations(&store, "auto_once_target").await;
    assert_eq!(history.len(), 2, "the retry is a second invocation");
    assert_eq!(history[0].status, InvocationStatus::Failed);
    assert_eq!(history[0].scheduled_at, Some(retry_at));
}

#[tokio::test]
async fn a_running_turn_is_skipped_without_pausing() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let targets = Arc::new(StubTargets::default());
    targets.state(SessionState::Idle);
    targets.accept_error(SwarmError::turn_in_progress());
    store
        .create_automation(automation(
            "auto_busy",
            periodic(),
            NOW - 1,
            existing_target("agent-target"),
        ))
        .await
        .unwrap();
    let scheduler = scheduler(
        Arc::clone(&targets),
        Arc::clone(&store),
        workspace.path(),
        5,
    );

    scheduler.run_once(NOW).await.expect("tick");

    let row = stored(&store, "auto_busy").await;
    assert_eq!(row.status, AutomationStatus::Active);
    assert!(row.next_run_at.is_some());
    let invocation = &invocations(&store, "auto_busy").await[0];
    assert_eq!(invocation.status, InvocationStatus::Skipped);
    assert_eq!(invocation.skip_reason, Some(SkipReason::PendingDelivery));
}

#[tokio::test]
async fn a_422_is_terminal_without_pausing() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let targets = Arc::new(StubTargets::default());
    targets.state(SessionState::Idle);
    targets.accept_error(SwarmError::new(
        crate::domain::ErrorKind::Unprocessable,
        crate::domain::ErrorCode::UnsupportedEnvironment,
        "not here",
    ));
    store
        .create_automation(automation(
            "auto_422",
            periodic(),
            NOW - 1,
            existing_target("agent-target"),
        ))
        .await
        .unwrap();
    let scheduler = scheduler(
        Arc::clone(&targets),
        Arc::clone(&store),
        workspace.path(),
        5,
    );

    scheduler.run_once(NOW).await.expect("tick");

    let row = stored(&store, "auto_422").await;
    assert_eq!(row.status, AutomationStatus::Active);
    assert_eq!(row.pause_reason, None);
    let invocation = &invocations(&store, "auto_422").await[0];
    assert_eq!(invocation.status, InvocationStatus::Failed);
    assert_eq!(
        invocation.error.as_ref().unwrap().code,
        "unsupported_environment"
    );
}

#[tokio::test]
async fn transient_errors_retry_until_attempts_are_exhausted() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let targets = Arc::new(StubTargets::default());
    for _ in 0..2 {
        targets.state(SessionState::Idle);
        targets.accept_error(SwarmError::new(
            crate::domain::ErrorKind::Unavailable,
            crate::domain::ErrorCode::UpstreamUnavailable,
            "down",
        ));
    }
    store
        .create_automation(automation(
            "auto_retry",
            periodic(),
            NOW - 1,
            existing_target("agent-target"),
        ))
        .await
        .unwrap();
    let scheduler = scheduler(
        Arc::clone(&targets),
        Arc::clone(&store),
        workspace.path(),
        2,
    );

    scheduler.run_once(NOW).await.expect("first tick");
    let queued = &invocations(&store, "auto_retry").await[0];
    assert_eq!(queued.status, InvocationStatus::Queued);
    assert_eq!(queued.attempts, 1);
    assert_eq!(queued.claimed_by, None);
    assert_eq!(
        stored(&store, "auto_retry").await.status,
        AutomationStatus::Active
    );

    scheduler.run_once(NOW + 1).await.expect("second tick");
    let exhausted = &invocations(&store, "auto_retry").await[0];
    assert_eq!(exhausted.status, InvocationStatus::Failed);
    assert_eq!(exhausted.attempts, 2);
    assert_eq!(
        exhausted.error.as_ref().unwrap().code,
        "delivery_attempts_exhausted"
    );
}

#[tokio::test]
async fn a_manual_invocation_is_delivered_without_advancing_the_schedule() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let targets = Arc::new(StubTargets::default());
    targets.created("agent-manual");
    let row = automation("auto_manual", periodic(), NOW + 3600, new_session_target());
    store.create_automation(row).await.unwrap();
    let invocation = queued_invocation("auto_manual", None);
    store.create_invocation(invocation.clone()).await.unwrap();
    let scheduler = scheduler(
        Arc::clone(&targets),
        Arc::clone(&store),
        workspace.path(),
        5,
    );

    scheduler.run_once(NOW).await.expect("tick");

    let row = stored(&store, "auto_manual").await;
    assert_eq!(row.status, AutomationStatus::Active);
    assert_eq!(row.next_run_at, Some(NOW + 3600));
    let stored_invocation = &invocations(&store, "auto_manual").await[0];
    assert_eq!(stored_invocation.status, InvocationStatus::Completed);
    assert_eq!(
        stored_invocation.session_id.as_deref(),
        Some("agent-manual")
    );
}

#[tokio::test]
async fn an_expired_lease_is_reclaimed_after_a_crash() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let targets = Arc::new(StubTargets::default());
    targets.created("agent-recovered");
    store
        .create_automation(automation(
            "auto_lease",
            periodic(),
            NOW + 3600,
            new_session_target(),
        ))
        .await
        .unwrap();
    let mut invocation = queued_invocation("auto_lease", None);
    invocation.claimed_by = Some("dead-worker".to_owned());
    invocation.lease_expires_at = Some(NOW - 1);
    store.create_invocation(invocation).await.unwrap();
    let scheduler = scheduler(
        Arc::clone(&targets),
        Arc::clone(&store),
        workspace.path(),
        5,
    );

    scheduler.run_once(NOW).await.expect("tick");

    let row = &invocations(&store, "auto_lease").await[0];
    assert_eq!(row.status, InvocationStatus::Completed);
    assert_eq!(row.attempts, 1);
}

#[tokio::test]
async fn a_new_session_delivery_uses_a_deterministic_identity() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let targets = Arc::new(StubTargets::default());
    targets.created("agent-command");
    store
        .create_automation(automation(
            "auto_command",
            periodic(),
            NOW - 1,
            new_session_target(),
        ))
        .await
        .unwrap();
    let scheduler = scheduler(
        Arc::clone(&targets),
        Arc::clone(&store),
        workspace.path(),
        5,
    );

    scheduler.run_once(NOW).await.expect("tick");

    let invocation = invocations(&store, "auto_command").await;
    let commands = targets.commands.lock().unwrap();
    let command = &commands[0];
    assert!(command.defer_initial_turn);
    assert_eq!(command.initial_input.as_deref(), Some("hello"));
    assert_eq!(command.model.as_deref(), Some("gpt-5"));
    assert_eq!(command.instructions.as_deref(), Some("be terse"));
    assert_eq!(
        command.logical_id,
        LogicalId::derived_from_idempotency_key(&format!(
            "automation-session:{}",
            invocation[0].id
        ))
    );
    assert_eq!(
        command.initial_input_id.as_deref(),
        Some(
            crate::domain::input_id::input_id_for_key(
                &command.logical_id,
                &format!("automation:{}", invocation[0].id)
            )
            .as_str()
        ),
        "the first turn carries a stable receipt key so a replay cannot open a second one"
    );
}

#[tokio::test]
async fn a_failed_delivery_does_not_pause_a_target_that_was_replaced() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let targets = Arc::new(StubTargets::default());
    targets
        .state_error(SwarmError::new(
            ErrorKind::NotFound,
            ErrorCode::UnknownAgent,
            "missing",
        ))
        .switching_target(&store, "auto_switch", existing_target("agent-new"));
    store
        .create_automation(automation(
            "auto_switch",
            periodic(),
            NOW - 1,
            existing_target("agent-old"),
        ))
        .await
        .unwrap();
    let scheduler = scheduler(
        Arc::clone(&targets),
        Arc::clone(&store),
        workspace.path(),
        5,
    );

    scheduler.run_once(NOW).await.expect("tick");

    let row = stored(&store, "auto_switch").await;
    assert_eq!(
        row.status,
        AutomationStatus::Active,
        "a replaced target must not be paused by an old delivery"
    );
    assert!(row.pause_reason.is_none());
    assert_eq!(row.target.session_id(), Some("agent-new"));
    let invocation = &invocations(&store, "auto_switch").await[0];
    assert_eq!(invocation.status, InvocationStatus::Failed);
    assert_eq!(
        invocation.error.as_ref().unwrap().code,
        "target_session_failed"
    );
}

#[tokio::test]
async fn a_saved_agent_that_no_longer_applies_fails_with_a_stable_code() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let targets = Arc::new(StubTargets::default());
    let mut definition = AgentDefinition::new("gpt-5");
    definition.multi_agent = MultiAgent {
        enabled: true,
        max_concurrent_subagents: Some(2),
    };
    store
        .create_agent(AgentRow {
            id: "agent_saved".to_owned(),
            created_at: NOW - 10,
            updated_at: NOW - 10,
            definition,
        })
        .await
        .unwrap();
    let target = AutomationTarget::NewSession {
        agent: None,
        agent_id: Some("agent_saved".to_owned()),
        environment: AutomationEnvironment::None,
        input: input("hello"),
        metadata: BTreeMap::new(),
        vault_ids: Vec::new(),
        session_id: None,
    };
    store
        .create_automation(automation("auto_saved", periodic(), NOW - 1, target))
        .await
        .unwrap();
    let scheduler = scheduler(
        Arc::clone(&targets),
        Arc::clone(&store),
        workspace.path(),
        5,
    );

    scheduler.run_once(NOW).await.expect("tick");

    let invocation = &invocations(&store, "auto_saved").await[0];
    assert_eq!(invocation.status, InvocationStatus::Failed);
    assert_eq!(
        invocation.error.as_ref().unwrap().code,
        "agent_config_unsupported"
    );
    assert_eq!(
        stored(&store, "auto_saved").await.status,
        AutomationStatus::Active
    );
    assert!(targets.commands.lock().unwrap().is_empty());
}

#[tokio::test]
async fn two_replicas_deliver_one_occurrence_once() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let first = Arc::new(StubTargets::default());
    first.created("agent-first");
    let second = Arc::new(StubTargets::default());
    second.created("agent-second");
    store
        .create_automation(automation(
            "auto_race",
            periodic(),
            NOW - 1,
            new_session_target(),
        ))
        .await
        .unwrap();
    let first_scheduler = scheduler(Arc::clone(&first), Arc::clone(&store), workspace.path(), 5);
    let second_scheduler = scheduler(Arc::clone(&second), Arc::clone(&store), workspace.path(), 5);

    first_scheduler.run_once(NOW).await.expect("first replica");
    second_scheduler
        .run_once(NOW)
        .await
        .expect("second replica");

    let invocations = invocations(&store, "auto_race").await;
    assert_eq!(invocations.len(), 1);
    assert_eq!(invocations[0].status, InvocationStatus::Completed);
    assert!(second.commands.lock().unwrap().is_empty());
}

#[test]
fn the_id_prefixes_are_the_official_ones() {
    assert!(issue_id(AUTOMATION_ID_PREFIX).starts_with("auto_"));
    assert!(issue_id(AUTOMATION_INVOCATION_ID_PREFIX).starts_with("inv_"));
}
