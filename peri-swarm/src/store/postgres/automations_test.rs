//! PostgreSQL tests for the v3 ports (Agents, templates, Automations).
//!
//! They need `PERI_TEST_POSTGRES_URL` and are `#[ignore]`d, matching the rest of
//! `store::postgres`; the CI filter `--ignored store::postgres` runs them.

use std::collections::BTreeMap;

use crate::domain::{
    AgentDefinition, AgentPatch, AgentRow, AutomationCreatedBy, AutomationEnvironment,
    AutomationExpectation, AutomationInputContent, AutomationInputMessage, AutomationPatch,
    AutomationRow, AutomationSchedule, AutomationStatus, AutomationTarget, ClaimAutomation,
    InvocationDone, InvocationPause, InvocationRow, InvocationSource, InvocationStatus, ItemOrder,
    MultiAgent, PauseReason, ResourceWindow, TemplateDefinition, TemplatePatch, TemplateRow,
    UpdateField,
};
use crate::store::{AgentStore, AutomationStore, StoreError, SwarmStateStore, TemplateStore};

use super::super::test_fixture::TestSchema;

fn agent_row(id: &str, created_at: i64) -> AgentRow {
    AgentRow {
        id: id.to_owned(),
        created_at,
        updated_at: created_at,
        definition: AgentDefinition::new("gpt-5"),
    }
}

fn template_row(id: &str) -> TemplateRow {
    TemplateRow {
        id: id.to_owned(),
        created_at: 1,
        updated_at: 1,
        definition: TemplateDefinition::default(),
    }
}

fn target(agent_id: Option<&str>) -> AutomationTarget {
    AutomationTarget::NewSession {
        agent: None,
        agent_id: agent_id.map(str::to_owned),
        environment: AutomationEnvironment::None,
        input: vec![AutomationInputMessage {
            content: vec![AutomationInputContent::InputText {
                text: "run nightly".to_owned(),
            }],
            role: Default::default(),
            kind: Default::default(),
        }],
        metadata: BTreeMap::new(),
        vault_ids: Vec::new(),
        session_id: None,
    }
}

fn periodic(id: &str, agent_id: Option<&str>, next_run_at: i64) -> AutomationRow {
    AutomationRow {
        id: id.to_owned(),
        created_at: 1,
        name: "nightly".to_owned(),
        status: AutomationStatus::Active,
        pause_reason: None,
        created_by: AutomationCreatedBy::Developer,
        metadata: BTreeMap::new(),
        schedule: AutomationSchedule::Periodic {
            expression: "0 * * * *".to_owned(),
            timezone: "UTC".to_owned(),
        },
        next_run_at: Some(next_run_at),
        target: target(agent_id),
    }
}

fn invocation(id: &str, automation_id: &str, scheduled_at: Option<i64>) -> InvocationRow {
    InvocationRow {
        automation_id: automation_id.to_owned(),
        id: id.to_owned(),
        created_at: 1,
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

fn done(worker: &str, status: InvocationStatus) -> InvocationDone {
    InvocationDone {
        automation_id: "auto_a".to_owned(),
        id: "inv_1".to_owned(),
        worker: worker.to_owned(),
        status,
        session_id: Some("sess_1".to_owned()),
        error: None,
        skip_reason: None,
        pause: None,
        finished_at: 70,
    }
}

async fn close(fixture: TestSchema, store: SwarmStateStore) {
    store.close().await.expect("close the state store");
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn agents_and_templates_round_trip_with_keyset_pages() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;

    for (id, created_at) in [("agent_a", 1), ("agent_b", 2), ("agent_c", 3)] {
        store
            .create_agent(agent_row(id, created_at))
            .await
            .expect("create agent");
    }
    assert!(matches!(
        store.create_agent(agent_row("agent_a", 9)).await,
        Err(StoreError::Conflict(_))
    ));
    let page = store
        .list_agents(&ResourceWindow::desc(2))
        .await
        .expect("list agents");
    let ids: Vec<_> = page.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, ["agent_c", "agent_b", "agent_a"]);

    let mut window = ResourceWindow::desc(2);
    window.after = Some("agent_c".to_owned());
    let ids: Vec<_> = store
        .list_agents(&window)
        .await
        .expect("page two")
        .iter()
        .map(|row| row.id.clone())
        .collect();
    assert_eq!(ids, ["agent_b", "agent_a"]);

    let mut ascending = window;
    ascending.order = ItemOrder::Asc;
    ascending.after = Some("agent_a".to_owned());
    let ids: Vec<_> = store
        .list_agents(&ascending)
        .await
        .expect("ascending page")
        .iter()
        .map(|row| row.id.clone())
        .collect();
    assert_eq!(ids, ["agent_b", "agent_c"]);

    let patch = AgentPatch {
        name: UpdateField::Set("named".to_owned()),
        multi_agent: UpdateField::Set(MultiAgent {
            enabled: true,
            max_concurrent_subagents: None,
        }),
        metadata: UpdateField::Set(BTreeMap::from([("team".to_owned(), "swarm".to_owned())])),
        updated_at: 5,
        ..AgentPatch::default()
    };
    let updated = store
        .update_agent("agent_a", patch)
        .await
        .expect("update agent");
    assert_eq!(updated.definition.name.as_deref(), Some("named"));
    assert_eq!(
        updated.definition.multi_agent.max_concurrent_subagents,
        Some(crate::domain::DEFAULT_MAX_CONCURRENT_SUBAGENTS)
    );
    assert_eq!(updated.updated_at, 5);
    assert_eq!(
        store.get_agent("agent_a").await.expect("read agent"),
        Some(updated)
    );
    assert!(matches!(
        store
            .update_agent("agent_missing", AgentPatch::default())
            .await,
        Err(StoreError::NotFound(_))
    ));

    store
        .create_template(template_row("tmpl_a"))
        .await
        .expect("create template");
    let patch = TemplatePatch {
        name: UpdateField::Set("base".to_owned()),
        desktop: UpdateField::Set(crate::domain::TemplateDesktop { enabled: true }),
        updated_at: 7,
        ..TemplatePatch::default()
    };
    let updated = store
        .update_template("tmpl_a", patch)
        .await
        .expect("update template");
    assert_eq!(updated.definition.name.as_deref(), Some("base"));
    assert_eq!(
        updated.definition.desktop,
        Some(crate::domain::TemplateDesktop { enabled: true })
    );
    assert_eq!(updated.updated_at, 7);

    store
        .delete_template("tmpl_a")
        .await
        .expect("delete template");
    assert!(matches!(
        store.delete_template("tmpl_a").await,
        Err(StoreError::NotFound(_))
    ));
    close(fixture, store).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn automations_round_trip_and_pause_resume() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    store
        .create_agent(agent_row("agent_a", 1))
        .await
        .expect("agent");

    let row = periodic("auto_a", Some("agent_a"), 100);
    store
        .create_automation(row.clone())
        .await
        .expect("create automation");
    assert_eq!(
        store.get_automation("auto_a").await.expect("read"),
        Some(row)
    );
    assert!(matches!(
        store
            .create_automation(periodic("auto_missing", Some("agent_missing"), 100))
            .await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.delete_agent("agent_a").await,
        Err(StoreError::InUse {
            first_id: Some(ref id),
            count: 1,
            ..
        }) if id == "auto_a"
    ));
    store
        .delete_automation("auto_a")
        .await
        .expect("delete automation");
    assert!(store
        .get_automation("auto_a")
        .await
        .expect("read")
        .is_none());
    store
        .delete_agent("agent_a")
        .await
        .expect("agent is free again");

    let row = periodic("auto_b", None, 100);
    store
        .create_automation(row)
        .await
        .expect("create automation");
    let paused = store.pause_automation("auto_b", None).await.expect("pause");
    assert_eq!(paused.status, AutomationStatus::Paused);
    assert!(paused.next_run_at.is_none());

    let resumed = store
        .resume_automation("auto_b", 300)
        .await
        .expect("resume");
    assert_eq!(resumed.status, AutomationStatus::Active);
    assert_eq!(resumed.next_run_at, Some(300));
    let resumed_again = store
        .resume_automation("auto_b", 900)
        .await
        .expect("already active");
    assert_eq!(resumed_again.next_run_at, Some(300));

    let paused = store
        .pause_automation("auto_b", Some("target_session_failed"))
        .await
        .expect("pause for failure");
    assert_eq!(paused.pause_reason, Some(PauseReason::TargetSessionFailed));
    let patch = AutomationPatch {
        name: Some("renamed".to_owned()),
        next_run_at: Some(500),
        ..AutomationPatch::default()
    };
    // A checkpoint update cannot make a paused row active; the CHECK rejects it.
    assert!(store.update_automation("auto_b", patch).await.is_err());
    close(fixture, store).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn claim_and_finish_invocations_are_compare_and_set() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    store
        .create_automation(periodic("auto_a", None, 100))
        .await
        .expect("create automation");

    let claim = ClaimAutomation {
        id: "auto_a".to_owned(),
        expected_next_run_at: 100,
        next_status: AutomationStatus::Active,
        next_run_at: Some(200),
        invocation: invocation("inv_1", "auto_a", Some(100)),
    };
    assert!(store.claim_automation(claim.clone()).await.expect("claim"));
    assert!(!store.claim_automation(claim).await.expect("lost race"));
    assert_eq!(
        store
            .get_automation("auto_a")
            .await
            .expect("read")
            .expect("row")
            .next_run_at,
        Some(200)
    );

    let mut duplicate = invocation("inv_2", "auto_a", Some(100));
    duplicate.source = InvocationSource::scheduled(
        &store
            .get_automation("auto_a")
            .await
            .expect("read")
            .expect("row"),
    );
    assert!(matches!(
        store.create_invocation(duplicate).await,
        Err(StoreError::Conflict(_))
    ));
    store
        .create_invocation(invocation("inv_3", "auto_a", None))
        .await
        .expect("manual invocation");

    let claimed = store
        .claim_invocations(0, 10, "worker-a", 50)
        .await
        .expect("claim batch");
    assert_eq!(claimed.len(), 2);
    assert!(claimed.iter().all(|row| row.attempts == 1));
    assert!(store
        .claim_invocations(49, 10, "worker-b", 60)
        .await
        .expect("lease still held")
        .is_empty());

    let reclaimed = store
        .claim_invocations(50, 10, "worker-b", 90)
        .await
        .expect("expired leases");
    assert_eq!(reclaimed.len(), 2);
    assert!(reclaimed.iter().all(|row| row.attempts == 2));

    assert!(!store
        .finish_invocation(done("worker-a", InvocationStatus::Completed))
        .await
        .expect("stale claim"));
    assert!(store
        .finish_invocation(done("worker-b", InvocationStatus::Completed))
        .await
        .expect("finish"));
    let finished = store
        .get_invocation("auto_a", "inv_1")
        .await
        .expect("read invocation")
        .expect("row");
    assert_eq!(finished.status, InvocationStatus::Completed);
    assert!(finished.claimed_by.is_none());
    assert!(!store
        .finish_invocation(done("worker-b", InvocationStatus::Completed))
        .await
        .expect("terminal"));
    close(fixture, store).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn a_one_time_automation_completes_and_deletion_cascades() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    let mut row = periodic("auto_once", None, 50);
    row.schedule = AutomationSchedule::Once { run_at: 50 };
    store.create_automation(row).await.expect("create once");

    let claim = ClaimAutomation {
        id: "auto_once".to_owned(),
        expected_next_run_at: 50,
        next_status: AutomationStatus::Completed,
        next_run_at: None,
        invocation: invocation("inv_once", "auto_once", Some(50)),
    };
    assert!(store.claim_automation(claim).await.expect("claim once"));
    assert!(matches!(
        store.pause_automation("auto_once", None).await,
        Err(StoreError::Conflict(_))
    ));
    let reopened = store
        .pause_automation("auto_once", Some("target_session_failed"))
        .await
        .expect("a target failure reopens the completed once");
    assert_eq!(reopened.status, AutomationStatus::Paused);
    assert_eq!(
        reopened.pause_reason,
        Some(PauseReason::TargetSessionFailed)
    );
    assert!(reopened.next_run_at.is_none());

    let page = store
        .list_invocations("auto_once", &ResourceWindow::desc(10))
        .await
        .expect("list invocations");
    assert_eq!(page.len(), 1);
    store
        .delete_automation("auto_once")
        .await
        .expect("delete automation");
    assert!(store
        .get_invocation("auto_once", "inv_once")
        .await
        .expect("cascade")
        .is_none());
    close(fixture, store).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn finish_with_pause_is_atomic_and_respects_the_delivered_target() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;

    let automation = periodic("auto_pause", None, 100);
    let expected_target = automation.target.clone();
    store
        .create_automation(automation)
        .await
        .expect("create automation");
    assert!(store
        .claim_automation(ClaimAutomation {
            id: "auto_pause".to_owned(),
            expected_next_run_at: 100,
            next_status: AutomationStatus::Active,
            next_run_at: Some(200),
            invocation: invocation("inv_pause", "auto_pause", Some(100)),
        })
        .await
        .expect("claim"));
    assert_eq!(
        store
            .claim_invocations(0, 10, "worker-a", 950)
            .await
            .expect("claim invocation")
            .len(),
        1
    );
    let mut terminal = done("worker-a", InvocationStatus::Failed);
    terminal.automation_id = "auto_pause".to_owned();
    terminal.id = "inv_pause".to_owned();
    terminal.pause = Some(InvocationPause {
        reason: PauseReason::TargetSessionFailed,
        expected_target: expected_target.clone(),
    });
    assert!(store
        .finish_invocation(terminal)
        .await
        .expect("finish with pause"));
    let paused = store
        .get_automation("auto_pause")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(paused.status, AutomationStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::TargetSessionFailed));
    assert!(paused.next_run_at.is_none());
    assert_eq!(
        store
            .get_invocation("auto_pause", "inv_pause")
            .await
            .expect("read invocation")
            .expect("row")
            .status,
        InvocationStatus::Failed
    );

    // A delivery whose target was replaced while in flight leaves the new
    // target active even though the invocation is terminal.
    store
        .create_automation(periodic("auto_switch", None, 300))
        .await
        .expect("create automation");
    assert!(store
        .claim_automation(ClaimAutomation {
            id: "auto_switch".to_owned(),
            expected_next_run_at: 300,
            next_status: AutomationStatus::Active,
            next_run_at: Some(400),
            invocation: invocation("inv_switch", "auto_switch", Some(300)),
        })
        .await
        .expect("claim"));
    let switched = AutomationTarget::ExistingSession {
        instructions: "do it".to_owned(),
        session_id: "sess_other".to_owned(),
        agent_id: None,
    };
    let current = store
        .get_automation("auto_switch")
        .await
        .expect("read")
        .expect("row");
    store
        .update_automation(
            "auto_switch",
            AutomationPatch {
                target: Some(switched.clone()),
                expected: Some(AutomationExpectation {
                    schedule: current.schedule.clone(),
                    next_run_at: current.next_run_at,
                    target: current.target.clone(),
                }),
                ..AutomationPatch::default()
            },
        )
        .await
        .expect("replace target");
    assert_eq!(
        store
            .claim_invocations(0, 10, "worker-b", 950)
            .await
            .expect("claim invocation")
            .len(),
        1
    );
    let mut terminal = done("worker-b", InvocationStatus::Failed);
    terminal.automation_id = "auto_switch".to_owned();
    terminal.id = "inv_switch".to_owned();
    terminal.pause = Some(InvocationPause {
        reason: PauseReason::TargetSessionFailed,
        expected_target,
    });
    assert!(store
        .finish_invocation(terminal)
        .await
        .expect("finish with stale target"));
    let row = store
        .get_automation("auto_switch")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.status, AutomationStatus::Active);
    assert!(row.pause_reason.is_none());
    assert_eq!(row.target, switched);
    assert_eq!(
        store
            .get_invocation("auto_switch", "inv_switch")
            .await
            .expect("read invocation")
            .expect("row")
            .status,
        InvocationStatus::Failed
    );

    close(fixture, store).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn an_update_from_a_stale_read_conflicts_without_changing_the_row() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    store
        .create_automation(periodic("auto_a", None, 100))
        .await
        .expect("create automation");
    let before = store
        .get_automation("auto_a")
        .await
        .expect("read")
        .expect("row");
    let patch = AutomationPatch {
        schedule: Some(AutomationSchedule::Periodic {
            expression: "*/5 * * * *".to_owned(),
            timezone: "UTC".to_owned(),
        }),
        next_run_at: Some(200),
        expected: Some(AutomationExpectation {
            schedule: before.schedule.clone(),
            next_run_at: Some(999),
            target: before.target.clone(),
        }),
        ..AutomationPatch::default()
    };
    assert!(matches!(
        store.update_automation("auto_a", patch).await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(
        store
            .get_automation("auto_a")
            .await
            .expect("read")
            .expect("row"),
        before
    );
    close(fixture, store).await;
}

#[path = "automation_races_test.rs"]
mod races;
