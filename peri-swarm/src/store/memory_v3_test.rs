//! Unit tests for the in-memory v3 ports.

use std::collections::BTreeMap;

use crate::domain::{
    AgentDefinition, AgentPatch, AgentRow, AutomationCreatedBy, AutomationEnvironment,
    AutomationExpectation, AutomationInputContent, AutomationInputMessage, AutomationPatch,
    AutomationRow, AutomationSchedule, AutomationStatus, AutomationTarget, AutomationWindow,
    ClaimAutomation, InvocationDone, InvocationPause, InvocationRow, InvocationSource,
    InvocationStatus, ItemOrder, MultiAgent, PauseReason, ResourceWindow, TemplateDefinition,
    TemplatePatch, TemplateRow, UpdateField,
};
use crate::store::{AgentStore, AutomationStore, MemorySwarmStore, StoreError, TemplateStore};

fn agent_row(id: &str, created_at: i64) -> AgentRow {
    AgentRow {
        id: id.to_owned(),
        created_at,
        updated_at: created_at,
        definition: AgentDefinition::new("gpt-5"),
    }
}

fn template_row(id: &str) -> TemplateRow {
    TemplateRow::new(id.to_owned(), 1, 1, TemplateDefinition::default())
}

fn new_session_target(agent_id: Option<&str>) -> AutomationTarget {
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

fn existing_session_target(session_id: &str) -> AutomationTarget {
    AutomationTarget::ExistingSession {
        instructions: "keep going".to_owned(),
        session_id: session_id.to_owned(),
        agent_id: None,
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
        target: new_session_target(agent_id),
    }
}

fn once(id: &str, agent_id: Option<&str>, run_at: i64) -> AutomationRow {
    AutomationRow {
        id: id.to_owned(),
        created_at: 1,
        name: "one shot".to_owned(),
        status: AutomationStatus::Active,
        pause_reason: None,
        created_by: AutomationCreatedBy::Developer,
        metadata: BTreeMap::new(),
        schedule: AutomationSchedule::Once { run_at },
        next_run_at: Some(run_at),
        target: new_session_target(agent_id),
    }
}

fn invocation_row(id: &str, automation_id: &str, scheduled_at: Option<i64>) -> InvocationRow {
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

#[tokio::test]
async fn agents_crud_and_pages_are_newest_first() {
    let store = MemorySwarmStore::default();
    for (id, created_at) in [("agent_a", 1), ("agent_b", 2), ("agent_c", 3)] {
        store.create_agent(agent_row(id, created_at)).await.unwrap();
    }
    assert!(matches!(
        store.create_agent(agent_row("agent_a", 9)).await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(
        store
            .get_agent("agent_b")
            .await
            .unwrap()
            .unwrap()
            .created_at,
        2
    );
    assert!(store.get_agent("agent_missing").await.unwrap().is_none());

    let first = store.list_agents(&ResourceWindow::desc(2)).await.unwrap();
    let ids: Vec<_> = first.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, ["agent_c", "agent_b", "agent_a"]);

    let mut window = ResourceWindow::desc(2);
    window.after = Some("agent_c".to_owned());
    let second = store.list_agents(&window).await.unwrap();
    let ids: Vec<_> = second.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, ["agent_b", "agent_a"]);

    let mut ascending = window;
    ascending.order = ItemOrder::Asc;
    ascending.after = Some("agent_a".to_owned());
    let ids: Vec<_> = store
        .list_agents(&ascending)
        .await
        .unwrap()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    assert_eq!(ids, ["agent_b", "agent_c"]);
}

#[tokio::test]
async fn update_agent_applies_the_official_patch_semantics() {
    let store = MemorySwarmStore::default();
    store.create_agent(agent_row("agent_a", 1)).await.unwrap();

    let patch = AgentPatch {
        name: UpdateField::Set("named".to_owned()),
        multi_agent: UpdateField::Set(MultiAgent {
            enabled: true,
            max_concurrent_subagents: None,
        }),
        updated_at: 5,
        ..AgentPatch::default()
    };
    let updated = store.update_agent("agent_a", patch).await.unwrap();
    assert_eq!(updated.definition.name.as_deref(), Some("named"));
    assert_eq!(
        updated.definition.multi_agent.max_concurrent_subagents,
        Some(crate::domain::DEFAULT_MAX_CONCURRENT_SUBAGENTS)
    );
    assert_eq!(updated.updated_at, 5);

    let patch = AgentPatch {
        name: UpdateField::Clear,
        updated_at: 6,
        ..AgentPatch::default()
    };
    let updated = store.update_agent("agent_a", patch).await.unwrap();
    assert!(updated.definition.name.is_none());
    assert_eq!(updated.updated_at, 6);

    assert!(matches!(
        store
            .update_agent("agent_missing", AgentPatch::default())
            .await,
        Err(StoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn templates_are_isolated_from_agents() {
    let store = MemorySwarmStore::default();
    store.create_template(template_row("tmpl_a")).await.unwrap();
    assert!(matches!(
        store.create_template(template_row("tmpl_a")).await,
        Err(StoreError::Conflict(_))
    ));
    assert!(store.get_template("tmpl_a").await.unwrap().is_some());
    assert!(store.get_template("tmpl_missing").await.unwrap().is_none());

    let patch = TemplatePatch {
        name: UpdateField::Set("base".to_owned()),
        desktop: UpdateField::Set(crate::domain::TemplateDesktop { enabled: true }),
        updated_at: 7,
        ..TemplatePatch::default()
    };
    let updated = store.update_template("tmpl_a", patch).await.unwrap();
    assert_eq!(updated.definition.name.as_deref(), Some("base"));
    assert_eq!(
        updated.definition.desktop,
        Some(crate::domain::TemplateDesktop { enabled: true })
    );
    assert_eq!(updated.updated_at, 7);

    let page = store
        .list_templates(&ResourceWindow::desc(20))
        .await
        .unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].id, "tmpl_a");

    store.delete_template("tmpl_a").await.unwrap();
    assert!(store.get_template("tmpl_a").await.unwrap().is_none());
    assert!(matches!(
        store.delete_template("tmpl_a").await,
        Err(StoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn template_network_explicit_follows_the_stored_policy() {
    let store = MemorySwarmStore::default();
    let restricted = crate::domain::TemplateNetwork {
        access: crate::domain::NetworkAccess::Restricted,
        allowed_domains: vec!["example.test".into()],
        blocked_domains: Vec::new(),
    };
    let row = TemplateRow::new(
        "tmpl_net".into(),
        1,
        1,
        TemplateDefinition {
            network: restricted.clone(),
            ..TemplateDefinition::default()
        },
    );
    store.create_template(row).await.unwrap();
    assert!(
        store
            .get_template("tmpl_net")
            .await
            .unwrap()
            .unwrap()
            .network_explicit
    );

    let kept = store
        .update_template(
            "tmpl_net",
            TemplatePatch {
                name: UpdateField::Set("kept".into()),
                updated_at: 2,
                ..TemplatePatch::default()
            },
        )
        .await
        .unwrap();
    assert!(kept.network_explicit, "Keep preserves the stored flag");

    let implicit = store
        .update_template(
            "tmpl_net",
            TemplatePatch {
                network: UpdateField::Set(crate::domain::TemplateNetwork::default()),
                updated_at: 3,
                ..TemplatePatch::default()
            },
        )
        .await
        .unwrap();
    assert!(!implicit.network_explicit);

    let explicit = store
        .update_template(
            "tmpl_net",
            TemplatePatch {
                network: UpdateField::Set(restricted),
                updated_at: 4,
                ..TemplatePatch::default()
            },
        )
        .await
        .unwrap();
    assert!(explicit.network_explicit);
}

#[tokio::test]
async fn automation_writes_require_an_existing_agent() {
    let store = MemorySwarmStore::default();
    store.create_agent(agent_row("agent_a", 1)).await.unwrap();

    let row = periodic("auto_a", Some("agent_a"), 100);
    store.create_automation(row.clone()).await.unwrap();
    assert_eq!(store.get_automation("auto_a").await.unwrap().unwrap(), row);
    assert!(matches!(
        store.create_automation(row).await,
        Err(StoreError::Conflict(_))
    ));
    assert!(matches!(
        store
            .create_automation(periodic("auto_missing", Some("agent_missing"), 100))
            .await,
        Err(StoreError::NotFound(_))
    ));

    let mut invalid = periodic("auto_invalid", Some("agent_a"), 100);
    invalid.next_run_at = None;
    assert!(matches!(
        store.create_automation(invalid).await,
        Err(StoreError::Unavailable(_))
    ));

    assert!(matches!(
        store.delete_agent("agent_a").await,
        Err(StoreError::InUse {
            first_id: Some(ref id),
            count: 1,
            ..
        }) if id == "auto_a"
    ));
    store.delete_automation("auto_a").await.unwrap();
    store.delete_agent("agent_a").await.unwrap();
    assert!(store.get_agent("agent_a").await.unwrap().is_none());
}

#[tokio::test]
async fn automation_pages_filter_by_target_session() {
    let store = MemorySwarmStore::default();
    store.create_agent(agent_row("agent_a", 1)).await.unwrap();
    store
        .create_automation(periodic("auto_a", Some("agent_a"), 100))
        .await
        .unwrap();
    let mut existing = periodic("auto_b", None, 200);
    existing.target = existing_session_target("sess_1");
    store.create_automation(existing).await.unwrap();

    let mut window = AutomationWindow::desc(10);
    window.session_id = Some("sess_1".to_owned());
    let rows = store.list_automations(&window).await.unwrap();
    let ids: Vec<_> = rows.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, ["auto_b"]);

    let rows = store
        .list_automations(&AutomationWindow::desc(1))
        .await
        .unwrap();
    let ids: Vec<_> = rows.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, ["auto_b", "auto_a"]);

    let patch = AutomationPatch {
        name: Some("renamed".to_owned()),
        ..AutomationPatch::default()
    };
    let updated = store.update_automation("auto_a", patch).await.unwrap();
    assert_eq!(updated.name, "renamed");
}

#[tokio::test]
async fn pause_and_resume_are_idempotent_and_completed_is_terminal() {
    let store = MemorySwarmStore::default();
    store
        .create_automation(periodic("auto_a", None, 100))
        .await
        .unwrap();

    let paused = store.pause_automation("auto_a", None).await.unwrap();
    assert_eq!(paused.status, AutomationStatus::Paused);
    assert!(paused.next_run_at.is_none());
    assert!(paused.pause_reason.is_none());

    let resumed = store.resume_automation("auto_a", 300).await.unwrap();
    assert_eq!(resumed.status, AutomationStatus::Active);
    assert_eq!(resumed.next_run_at, Some(300));
    assert!(resumed.pause_reason.is_none());

    let paused = store
        .pause_automation("auto_a", Some("target_session_failed"))
        .await
        .unwrap();
    assert_eq!(paused.pause_reason, Some(PauseReason::TargetSessionFailed));
    let paused_again = store.pause_automation("auto_a", None).await.unwrap();
    assert_eq!(
        paused_again.pause_reason,
        Some(PauseReason::TargetSessionFailed)
    );

    let resumed = store.resume_automation("auto_a", 400).await.unwrap();
    assert_eq!(resumed.next_run_at, Some(400));
    let resumed_again = store.resume_automation("auto_a", 900).await.unwrap();
    assert_eq!(resumed_again.next_run_at, Some(400));

    store
        .create_automation(once("auto_once", None, 50))
        .await
        .unwrap();
    let completion = ClaimAutomation {
        id: "auto_once".to_owned(),
        expected_next_run_at: 50,
        next_status: AutomationStatus::Completed,
        next_run_at: None,
        invocation: invocation_row("inv_once", "auto_once", Some(50)),
    };
    assert!(store.claim_automation(completion.clone()).await.unwrap());
    assert!(!store.claim_automation(completion).await.unwrap());

    assert!(matches!(
        store.pause_automation("auto_once", None).await,
        Err(StoreError::Conflict(_))
    ));
    assert!(matches!(
        store.resume_automation("auto_once", 60).await,
        Err(StoreError::Conflict(_))
    ));
}

#[tokio::test]
async fn a_completed_once_reopens_only_for_a_target_failure() {
    let store = MemorySwarmStore::default();
    store
        .create_automation(once("auto_once", None, 50))
        .await
        .unwrap();
    store
        .claim_automation(ClaimAutomation {
            id: "auto_once".to_owned(),
            expected_next_run_at: 50,
            next_status: AutomationStatus::Completed,
            next_run_at: None,
            invocation: invocation_row("inv_once", "auto_once", Some(50)),
        })
        .await
        .unwrap();

    let reopened = store
        .pause_automation("auto_once", Some("target_session_failed"))
        .await
        .unwrap();
    assert_eq!(reopened.status, AutomationStatus::Paused);
    assert_eq!(
        reopened.pause_reason,
        Some(PauseReason::TargetSessionFailed)
    );
    assert!(reopened.next_run_at.is_none());

    let resumed = store.resume_automation("auto_once", 51).await.unwrap();
    assert_eq!(resumed.status, AutomationStatus::Active);
    assert_eq!(resumed.next_run_at, Some(51));
}

#[tokio::test]
async fn claim_automation_advances_the_schedule_once() {
    let store = MemorySwarmStore::default();
    store
        .create_automation(periodic("auto_a", None, 100))
        .await
        .unwrap();

    let claim = ClaimAutomation {
        id: "auto_a".to_owned(),
        expected_next_run_at: 100,
        next_status: AutomationStatus::Active,
        next_run_at: Some(200),
        invocation: invocation_row("inv_1", "auto_a", Some(100)),
    };
    assert!(store.claim_automation(claim.clone()).await.unwrap());
    assert_eq!(
        store
            .get_automation("auto_a")
            .await
            .unwrap()
            .unwrap()
            .next_run_at,
        Some(200)
    );
    let invocation = store
        .get_invocation("auto_a", "inv_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invocation.scheduled_at, Some(100));

    assert!(!store.claim_automation(claim).await.unwrap());

    let mut duplicate = invocation_row("inv_2", "auto_a", Some(100));
    duplicate.source =
        InvocationSource::scheduled(&store.get_automation("auto_a").await.unwrap().unwrap());
    assert!(matches!(
        store.create_invocation(duplicate).await,
        Err(StoreError::Conflict(_))
    ));

    let mut mismatched = invocation_row("inv_3", "auto_a", Some(300));
    mismatched.automation_id = "auto_b".to_owned();
    assert!(matches!(
        store
            .claim_automation(ClaimAutomation {
                id: "auto_a".to_owned(),
                expected_next_run_at: 200,
                next_status: AutomationStatus::Active,
                next_run_at: Some(300),
                invocation: mismatched,
            })
            .await,
        Err(StoreError::Unavailable(_))
    ));
}

#[tokio::test]
async fn invocation_claims_expire_and_finish_only_for_the_current_worker() {
    let store = MemorySwarmStore::default();
    store
        .create_automation(periodic("auto_a", None, 100))
        .await
        .unwrap();
    store
        .create_invocation(invocation_row("inv_1", "auto_a", None))
        .await
        .unwrap();

    let claimed = store
        .claim_invocations(0, 10, "worker-a", 50)
        .await
        .unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].attempts, 1);
    assert_eq!(claimed[0].claimed_by.as_deref(), Some("worker-a"));

    assert!(store
        .claim_invocations(49, 10, "worker-b", 60)
        .await
        .unwrap()
        .is_empty());

    let reclaimed = store
        .claim_invocations(50, 10, "worker-b", 90)
        .await
        .unwrap();
    assert_eq!(reclaimed.len(), 1);
    assert_eq!(reclaimed[0].attempts, 2);
    assert_eq!(reclaimed[0].claimed_by.as_deref(), Some("worker-b"));

    assert!(!store
        .finish_invocation(done("worker-a", InvocationStatus::Completed))
        .await
        .unwrap());
    assert!(store
        .finish_invocation(done("worker-b", InvocationStatus::Completed))
        .await
        .unwrap());
    let finished = store
        .get_invocation("auto_a", "inv_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(finished.status, InvocationStatus::Completed);
    assert_eq!(finished.session_id.as_deref(), Some("sess_1"));
    assert_eq!(finished.finished_at, Some(70));
    assert!(finished.claimed_by.is_none());
    assert!(finished.lease_expires_at.is_none());

    assert!(!store
        .finish_invocation(done("worker-b", InvocationStatus::Completed))
        .await
        .unwrap());
}

#[tokio::test]
async fn release_invocation_returns_the_claim_to_the_queue() {
    let store = MemorySwarmStore::default();
    store
        .create_automation(periodic("auto_a", None, 100))
        .await
        .unwrap();
    store
        .create_invocation(invocation_row("inv_1", "auto_a", None))
        .await
        .unwrap();

    store
        .claim_invocations(0, 10, "worker-a", 50)
        .await
        .unwrap();
    store
        .release_invocation("auto_a", "inv_1", "worker-b")
        .await
        .unwrap();
    let row = store
        .get_invocation("auto_a", "inv_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.claimed_by.as_deref(), Some("worker-a"));

    store
        .release_invocation("auto_a", "inv_1", "worker-a")
        .await
        .unwrap();
    let row = store
        .get_invocation("auto_a", "inv_1")
        .await
        .unwrap()
        .unwrap();
    assert!(row.claimed_by.is_none());
    assert!(row.lease_expires_at.is_none());

    let claimed = store
        .claim_invocations(1, 10, "worker-b", 60)
        .await
        .unwrap();
    assert_eq!(claimed[0].attempts, 2);
}

#[tokio::test]
async fn deleting_an_automation_cascades_its_invocations() {
    let store = MemorySwarmStore::default();
    store
        .create_automation(periodic("auto_a", None, 100))
        .await
        .unwrap();
    store
        .create_invocation(invocation_row("inv_1", "auto_a", None))
        .await
        .unwrap();
    store
        .create_invocation(invocation_row("inv_2", "auto_a", None))
        .await
        .unwrap();

    let page = store
        .list_invocations("auto_a", &ResourceWindow::desc(10))
        .await
        .unwrap();
    let ids: Vec<_> = page.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, ["inv_2", "inv_1"]);

    store.delete_automation("auto_a").await.unwrap();
    assert!(matches!(
        store.delete_automation("auto_a").await,
        Err(StoreError::NotFound(_))
    ));
    assert!(store
        .get_invocation("auto_a", "inv_1")
        .await
        .unwrap()
        .is_none());
    assert!(store
        .list_invocations("auto_a", &ResourceWindow::desc(10))
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn invocation_writes_require_an_existing_automation_and_valid_state() {
    let store = MemorySwarmStore::default();
    assert!(matches!(
        store
            .create_invocation(invocation_row("inv_1", "auto_missing", None))
            .await,
        Err(StoreError::NotFound(_))
    ));

    store
        .create_automation(periodic("auto_a", None, 100))
        .await
        .unwrap();
    store
        .create_invocation(invocation_row("inv_1", "auto_a", None))
        .await
        .unwrap();
    assert!(matches!(
        store
            .create_invocation(invocation_row("inv_1", "auto_a", None))
            .await,
        Err(StoreError::Conflict(_))
    ));

    let mut claimed = invocation_row("inv_2", "auto_a", None);
    claimed.claimed_by = Some("worker-a".to_owned());
    assert!(matches!(
        store.create_invocation(claimed).await,
        Err(StoreError::Unavailable(_))
    ));

    assert!(matches!(
        store
            .finish_invocation(InvocationDone {
                status: InvocationStatus::Queued,
                ..done("worker-a", InvocationStatus::Queued)
            })
            .await,
        Err(StoreError::Unavailable(_))
    ));
}

#[tokio::test]
async fn finish_with_pause_writes_the_terminal_state_and_the_pause_together() {
    let store = MemorySwarmStore::default();
    let automation = periodic("auto_a", None, 100);
    let expected_target = automation.target.clone();
    store.create_automation(automation).await.unwrap();
    store
        .create_invocation(invocation_row("inv_1", "auto_a", None))
        .await
        .unwrap();
    store
        .claim_invocations(0, 10, "worker-a", 50)
        .await
        .unwrap();

    let mut finished = done("worker-a", InvocationStatus::Failed);
    finished.pause = Some(InvocationPause {
        reason: PauseReason::TargetSessionFailed,
        expected_target,
    });
    assert!(store.finish_invocation(finished).await.unwrap());

    let automation = store.get_automation("auto_a").await.unwrap().unwrap();
    assert_eq!(automation.status, AutomationStatus::Paused);
    assert_eq!(automation.next_run_at, None);
    assert_eq!(
        automation.pause_reason,
        Some(PauseReason::TargetSessionFailed)
    );
    let invocation = store
        .get_invocation("auto_a", "inv_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invocation.status, InvocationStatus::Failed);
}

#[tokio::test]
async fn finish_does_not_pause_a_target_that_changed_after_delivery() {
    let store = MemorySwarmStore::default();
    let mut automation = periodic("auto_a", None, 100);
    let stale_target = automation.target.clone();
    automation.target = existing_session_target("sess_other");
    let switched_target = automation.target.clone();
    store.create_automation(automation).await.unwrap();
    store
        .create_invocation(invocation_row("inv_1", "auto_a", None))
        .await
        .unwrap();
    store
        .claim_invocations(0, 10, "worker-a", 50)
        .await
        .unwrap();

    let mut finished = done("worker-a", InvocationStatus::Failed);
    finished.pause = Some(InvocationPause {
        reason: PauseReason::TargetSessionFailed,
        expected_target: stale_target,
    });
    assert!(store.finish_invocation(finished).await.unwrap());

    let automation = store.get_automation("auto_a").await.unwrap().unwrap();
    assert_eq!(automation.status, AutomationStatus::Active);
    assert_eq!(automation.target, switched_target);
    assert!(automation.pause_reason.is_none());
    assert_eq!(
        store
            .get_invocation("auto_a", "inv_1")
            .await
            .unwrap()
            .unwrap()
            .status,
        InvocationStatus::Failed,
        "the invocation is still terminal"
    );
}

#[tokio::test]
async fn a_replayed_finish_does_not_pause_after_the_claim_was_lost() {
    let store = MemorySwarmStore::default();
    let automation = periodic("auto_a", None, 100);
    let expected_target = automation.target.clone();
    store.create_automation(automation).await.unwrap();
    store
        .create_invocation(invocation_row("inv_1", "auto_a", None))
        .await
        .unwrap();
    store
        .claim_invocations(0, 10, "worker-a", 50)
        .await
        .unwrap();

    let mut stray = done("worker-b", InvocationStatus::Failed);
    stray.pause = Some(InvocationPause {
        reason: PauseReason::TargetSessionFailed,
        expected_target,
    });
    assert!(!store.finish_invocation(stray).await.unwrap());
    assert_eq!(
        store
            .get_automation("auto_a")
            .await
            .unwrap()
            .unwrap()
            .status,
        AutomationStatus::Active
    );
}

#[tokio::test]
async fn finish_with_pause_reopens_a_completed_once() {
    let store = MemorySwarmStore::default();
    store
        .create_automation(once("auto_once", None, 50))
        .await
        .unwrap();
    let expected_target = store
        .get_automation("auto_once")
        .await
        .unwrap()
        .unwrap()
        .target;
    assert!(store
        .claim_automation(ClaimAutomation {
            id: "auto_once".to_owned(),
            expected_next_run_at: 50,
            next_status: AutomationStatus::Completed,
            next_run_at: None,
            invocation: invocation_row("inv_once", "auto_once", Some(50)),
        })
        .await
        .unwrap());
    store
        .claim_invocations(0, 10, "worker-a", 50)
        .await
        .unwrap();

    let mut finished = done("worker-a", InvocationStatus::Failed);
    finished.automation_id = "auto_once".to_owned();
    finished.id = "inv_once".to_owned();
    finished.pause = Some(InvocationPause {
        reason: PauseReason::TargetSessionFailed,
        expected_target,
    });
    assert!(store.finish_invocation(finished).await.unwrap());

    let automation = store.get_automation("auto_once").await.unwrap().unwrap();
    assert_eq!(automation.status, AutomationStatus::Paused);
    assert_eq!(
        automation.pause_reason,
        Some(PauseReason::TargetSessionFailed)
    );
    assert_eq!(automation.next_run_at, None);
}

#[tokio::test]
async fn an_update_from_a_stale_read_conflicts_without_changing_the_row() {
    let store = MemorySwarmStore::default();
    store
        .create_automation(periodic("auto_a", None, 100))
        .await
        .unwrap();
    let before = store.get_automation("auto_a").await.unwrap().unwrap();
    let patch = |expected: AutomationExpectation| AutomationPatch {
        schedule: Some(AutomationSchedule::Periodic {
            expression: "*/5 * * * *".to_owned(),
            timezone: "UTC".to_owned(),
        }),
        next_run_at: Some(200),
        expected: Some(expected),
        ..AutomationPatch::default()
    };
    let matching = AutomationExpectation {
        schedule: before.schedule.clone(),
        next_run_at: before.next_run_at,
        target: before.target.clone(),
    };

    let mut stale = matching.clone();
    stale.schedule = AutomationSchedule::Once { run_at: 1 };
    assert!(matches!(
        store.update_automation("auto_a", patch(stale)).await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(
        store.get_automation("auto_a").await.unwrap().unwrap(),
        before
    );

    let mut stale = matching.clone();
    stale.next_run_at = Some(999);
    assert!(matches!(
        store.update_automation("auto_a", patch(stale)).await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(
        store.get_automation("auto_a").await.unwrap().unwrap(),
        before
    );

    let mut stale = matching;
    stale.target = existing_session_target("sess_other");
    assert!(matches!(
        store.update_automation("auto_a", patch(stale)).await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(
        store.get_automation("auto_a").await.unwrap().unwrap(),
        before
    );
}

#[tokio::test]
async fn an_invalid_update_leaves_the_row_unchanged() {
    let store = MemorySwarmStore::default();
    store
        .create_automation(once("auto_once", None, 50))
        .await
        .unwrap();
    assert!(store
        .claim_automation(ClaimAutomation {
            id: "auto_once".to_owned(),
            expected_next_run_at: 50,
            next_status: AutomationStatus::Completed,
            next_run_at: None,
            invocation: invocation_row("inv_once", "auto_once", Some(50)),
        })
        .await
        .unwrap());
    let before = store.get_automation("auto_once").await.unwrap().unwrap();
    let patch = AutomationPatch {
        schedule: Some(AutomationSchedule::Periodic {
            expression: "*/5 * * * *".to_owned(),
            timezone: "UTC".to_owned(),
        }),
        next_run_at: Some(100),
        expected: Some(AutomationExpectation {
            schedule: before.schedule.clone(),
            next_run_at: before.next_run_at,
            target: before.target.clone(),
        }),
        ..AutomationPatch::default()
    };
    assert!(matches!(
        store.update_automation("auto_once", patch).await,
        Err(StoreError::Unavailable(_))
    ));
    assert_eq!(
        store.get_automation("auto_once").await.unwrap().unwrap(),
        before
    );
}
