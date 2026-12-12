//! One conformance suite, with actual independent pools in the PostgreSQL run.
use super::*;
use crate::store::{DeliveryBinding, MemorySwarmStore};

fn occurrence(row: &AutomationRow, id: &str) -> ClaimAutomation {
    let mut pending = invocation(id, &row.id, row.next_run_at);
    pending.source = InvocationSource::scheduled(row);
    ClaimAutomation {
        id: row.id.clone(),
        expected_next_run_at: row.next_run_at.unwrap(),
        next_status: AutomationStatus::Active,
        next_run_at: Some(200),
        invocation: pending,
    }
}

async fn same_occurrence(first: &dyn AutomationStore, second: &dyn AutomationStore) {
    let old = periodic("auto_a", None, 100);
    first.create_automation(old.clone()).await.unwrap();
    let paused = first.pause_automation("auto_a", None).await.unwrap();
    let edited = second
        .update_automation(
            "auto_a",
            AutomationPatch {
                schedule: Some(AutomationSchedule::Periodic {
                    expression: "*/2 * * * *".into(),
                    timezone: "UTC".into(),
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        first.resume_if_unchanged(&paused, 300).await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(
        first.get_automation("auto_a").await.unwrap().as_ref(),
        Some(&edited)
    );
    let current = second.resume_if_unchanged(&edited, 100).await.unwrap();
    // Cron changed but its next occurrence has not. A stale tick must lose.
    assert!(!first
        .claim_automation(occurrence(&old, "stale"))
        .await
        .unwrap());

    let (a, b) = tokio::join!(
        first.claim_automation(occurrence(&current, "left")),
        second.claim_automation(occurrence(&current, "right")),
    );
    assert_ne!(a.unwrap(), b.unwrap(), "exactly one tick wins");
    let history = first
        .list_invocations("auto_a", &ResourceWindow::desc(4))
        .await
        .unwrap();
    assert_eq!(history.len(), 1);
    let winning = &history[0];
    assert_eq!(winning.source, InvocationSource::scheduled(&current));

    // Reusing the winner's primary key for the next occurrence is not an
    // upsert. Both schedule and already published invocation must survive.
    let next = second.get_automation("auto_a").await.unwrap().unwrap();
    let mut collision = occurrence(&next, &winning.id);
    collision.next_run_at = Some(300);
    assert!(matches!(
        first.claim_automation(collision).await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(first.get_automation("auto_a").await.unwrap(), Some(next));
    assert_eq!(
        first
            .get_invocation("auto_a", &winning.id)
            .await
            .unwrap()
            .as_ref(),
        Some(winning)
    );
}

async fn lost_reply(first: &dyn AutomationStore, second: &dyn AutomationStore) {
    let mut row = periodic("auto_a", None, 100);
    row.target = AutomationTarget::ExistingSession {
        instructions: "original".into(),
        session_id: "old".into(),
        agent_id: None,
    };
    first.create_automation(row.clone()).await.unwrap();
    first
        .create_invocation(invocation("manual", "auto_a", None))
        .await
        .unwrap();
    assert!(first
        .claim_automation(occurrence(&row, "scheduled"))
        .await
        .unwrap());
    let (a, b) = tokio::join!(
        first.claim_invocations(100, 2, "worker-a", 120),
        second.claim_invocations(100, 2, "worker-b", 120),
    );
    let mut claims = a.unwrap();
    claims.extend(b.unwrap());
    assert_eq!(claims.len(), 2);
    assert_ne!(claims[0].id, claims[1].id);
    for claim in &claims {
        assert!(matches!(
            first.bind_delivery(claim).await.unwrap(),
            DeliveryBinding::Ready(_)
        ));
        let stored = second
            .get_invocation("auto_a", &claim.id)
            .await
            .unwrap()
            .unwrap();
        // The internal binding must decode through both union variants and
        // must not change any part of the official wire object.
        assert_eq!(stored.object(), claim.object());
        assert!(!serde_json::to_string(&stored.object())
            .unwrap()
            .contains("peri_target_sha256"));
    }
    // A crashed worker loses its claim. Its delayed responses must not
    // release or settle the second lease, even if the target was edited.
    let recovered = second
        .claim_invocations(120, 2, "recovered", 150)
        .await
        .unwrap();
    assert_eq!(recovered.len(), 2);
    for old in &claims {
        let worker = old.claimed_by.as_deref().unwrap();
        first
            .release_invocation("auto_a", &old.id, worker)
            .await
            .unwrap();
        let mut late = done(worker, InvocationStatus::Completed);
        late.id.clone_from(&old.id);
        assert!(!first.finish_invocation(late).await.unwrap());
        assert_eq!(
            first.bind_delivery(old).await.unwrap(),
            DeliveryBinding::LostClaim
        );
    }
    for claim in &recovered {
        assert!(matches!(
            second.bind_delivery(claim).await.unwrap(),
            DeliveryBinding::Ready(_)
        ));
    }
    second
        .update_automation(
            "auto_a",
            AutomationPatch {
                target: Some(AutomationTarget::ExistingSession {
                    instructions: "original".into(),
                    session_id: "replacement".into(),
                    agent_id: None,
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    for claim in &recovered {
        assert_eq!(
            second.bind_delivery(claim).await.unwrap(),
            DeliveryBinding::TargetChanged
        );
    }
    first.delete_automation("auto_a").await.unwrap();
    assert_eq!(
        second.bind_delivery(&recovered[0]).await.unwrap(),
        DeliveryBinding::LostClaim
    );
}

async fn resume_repeatedly(store: &dyn AutomationStore) {
    let mut row = periodic("auto_once", None, 100);
    row.schedule = AutomationSchedule::Once { run_at: 100 };
    store.create_automation(row.clone()).await.unwrap();
    for second in 100..104 {
        let mut claim = occurrence(&row, &format!("inv_{second}"));
        claim.next_run_at = None;
        claim.next_status = AutomationStatus::Completed;
        assert!(store.claim_automation(claim).await.unwrap());
        let paused = store
            .pause_automation("auto_once", Some("target_session_failed"))
            .await
            .unwrap();
        row = store.resume_if_unchanged(&paused, 100).await.unwrap();
        assert_eq!(row.next_run_at, Some(second + 1));
        let rewrite = AutomationPatch {
            schedule: Some(AutomationSchedule::Once { run_at: 200 }),
            next_run_at: Some(200),
            ..Default::default()
        };
        assert!(matches!(
            store.update_automation("auto_once", rewrite).await,
            Err(StoreError::Conflict(_))
        ));
        assert_eq!(
            store.get_automation("auto_once").await.unwrap().as_ref(),
            Some(&row)
        );
    }
}

#[tokio::test]
async fn memory_occurrence_race_and_rollback() {
    let store = MemorySwarmStore::new();
    same_occurrence(&store, &store).await;
}

#[tokio::test]
async fn memory_delivery_binding_survives_reclaim() {
    let store = MemorySwarmStore::new();
    lost_reply(&store, &store).await;
}

#[tokio::test]
async fn memory_repeated_resume_cannot_reuse_an_occurrence() {
    resume_repeatedly(&MemorySwarmStore::new()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn postgres_two_pools_occurrence_race_and_rollback() {
    let fixture = TestSchema::create_required().await;
    let a = fixture.store().await;
    let b = fixture.store().await;
    same_occurrence(&a, &b).await;
    b.close().await.unwrap();
    close(fixture, a).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn postgres_two_pools_delivery_binding_survives_reclaim() {
    let fixture = TestSchema::create_required().await;
    let a = fixture.store().await;
    let b = fixture.store().await;
    lost_reply(&a, &b).await;
    b.close().await.unwrap();
    close(fixture, a).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn postgres_repeated_resume_cannot_reuse_an_occurrence() {
    let fixture = TestSchema::create_required().await;
    let store = fixture.store().await;
    resume_repeatedly(&store).await;
    close(fixture, store).await;
}
