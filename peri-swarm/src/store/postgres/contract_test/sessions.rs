//! session 删除与 hosted binding 校验。

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn delete_session_is_atomic_and_reassigns_bindings() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    let shared = EnvironmentRef {
        kind: EnvironmentKind::OpenAiHosted,
        id: Some("logical-env-1".to_owned()),
    };
    let mut first = session("logical-1", "/workspace/a");
    first.environment = shared.clone();
    let mut second = session("logical-2", "/workspace/a");
    second.environment = shared;
    for row in [first, second] {
        store.swarm_upsert_session(row).await.expect("seed");
    }
    store
        .swarm_append_item(item("logical-1", 1, "a", "a0"))
        .await
        .expect("item");
    store
        .swarm_put_input(input("logical-1", "input-1", "fp"))
        .await
        .expect("input");
    store
        .swarm_upsert_turn(turn("logical-1", "turn-1", TurnStatus::Completed, 1))
        .await
        .expect("turn");
    store
        .swarm_put_binding(binding("logical-env-1", "logical-1"))
        .await
        .expect("binding");

    store
        .swarm_delete_session("logical-1")
        .await
        .expect("delete");

    for table in ["swarm_items", "swarm_inputs", "swarm_turns"] {
        assert_eq!(
            fixture.count(table).await,
            0,
            "{table} rows of the deleted session are gone"
        );
    }
    assert_eq!(
        store
            .swarm_get_binding("logical-env-1")
            .await
            .expect("binding")
            .expect("the shared environment still exists")
            .logical_id,
        "logical-2",
        "the binding is handed to the remaining user of the environment"
    );
    assert!(store
        .swarm_get_session("logical-1")
        .await
        .expect("read")
        .is_none());

    // Deleting the last user removes the binding as well.
    store
        .swarm_delete_session("logical-2")
        .await
        .expect("delete");
    assert!(store
        .swarm_get_binding("logical-env-1")
        .await
        .expect("binding")
        .is_none());

    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn hosted_session_requires_a_matching_binding() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    let mut row = session("logical-1", "/workspace/a");
    row.environment = EnvironmentRef {
        kind: EnvironmentKind::OpenAiHosted,
        id: Some("logical-env-1".to_owned()),
    }
    .normalized();
    let existing = binding("logical-env-1", "logical-0");
    store
        .swarm_put_binding(existing.clone())
        .await
        .expect("binding");

    // The sandbox no longer matches: the session is not created and the binding
    // keeps pointing at its previous session.
    let mut mismatched = existing.clone();
    mismatched.sandbox_id = "sandbox-2".to_owned();
    mismatched.last_used_at = "2099-01-01T00:00:00Z".to_owned();
    let error = store
        .swarm_create_hosted_session(row.clone(), mismatched, true)
        .await
        .expect_err("the binding does not match");
    assert!(matches!(error, StoreError::NotFound(_)), "{error:?}");
    assert_eq!(
        store
            .swarm_get_binding("logical-env-1")
            .await
            .expect("binding"),
        Some(existing.clone()),
        "a rejected attach changes nothing"
    );
    assert!(store
        .swarm_get_session("logical-1")
        .await
        .expect("read")
        .is_none());

    // A matching attach writes the session and moves the binding. The caller
    // supplies the binding row of the **new** session.
    let mut attached = existing.clone();
    attached.logical_id = "logical-1".to_owned();
    attached.workspace_path = "/workspace/cwd".to_owned();
    store
        .swarm_create_hosted_session(row.clone(), attached.clone(), true)
        .await
        .expect("attach");
    assert_eq!(
        store
            .swarm_get_binding("logical-env-1")
            .await
            .expect("binding")
            .expect("binding")
            .logical_id,
        "logical-1"
    );
    assert!(store
        .swarm_get_session("logical-1")
        .await
        .expect("read")
        .is_some());

    // A new environment upserts the binding and inserts the session together.
    let mut fresh = session("logical-2", "/workspace/a");
    fresh.environment = EnvironmentRef {
        kind: EnvironmentKind::OpenAiHosted,
        id: Some("logical-env-2".to_owned()),
    }
    .normalized();
    store
        .swarm_create_hosted_session(fresh, binding("logical-env-2", "logical-2"), false)
        .await
        .expect("new hosted session");
    assert!(store
        .swarm_get_session("logical-2")
        .await
        .expect("read")
        .is_some());

    // An identity conflict rolls the binding update back.
    let mut conflicting = row;
    conflicting.cwd = "/workspace/b".to_owned();
    let conflict = store
        .swarm_create_hosted_session(conflicting, attached, true)
        .await
        .expect_err("identity conflict");
    assert!(matches!(conflict, StoreError::Conflict(_)), "{conflict:?}");
    assert_eq!(
        store
            .swarm_get_binding("logical-env-1")
            .await
            .expect("binding")
            .expect("binding")
            .logical_id,
        "logical-1",
        "the binding update is part of the rolled-back transaction"
    );

    store.close().await.expect("close");
    fixture.close().await;
}
