//! environment 删除及其绑定引用。

use super::*;

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn environment_delete_preserves_hosted_references_and_removes_an_unreferenced_binding_once() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    let id = "env-standalone";
    let binding = binding(id, "");
    store.swarm_put_binding(binding.clone()).await.unwrap();
    let mut reference = session("another-session", "/workspace");
    reference.environment = EnvironmentRef {
        kind: EnvironmentKind::OpenAiHosted,
        id: Some(id.to_owned()),
    };
    store.swarm_upsert_session(reference.clone()).await.unwrap();

    assert!(store.swarm_environment_in_use(id).await.unwrap());
    assert!(!store.swarm_environment_in_use("env-other").await.unwrap());
    assert!(!store
        .swarm_delete_binding_if_unreferenced(id)
        .await
        .unwrap());
    assert_eq!(store.swarm_get_binding(id).await.unwrap(), Some(binding));

    // 同一个 id 的非 hosted 行不算引用。
    reference.environment.kind = EnvironmentKind::None;
    store.swarm_upsert_session(reference).await.unwrap();
    assert!(!store.swarm_environment_in_use(id).await.unwrap());
    assert!(store
        .swarm_delete_binding_if_unreferenced(id)
        .await
        .unwrap());
    assert!(store.swarm_get_binding(id).await.unwrap().is_none());
    assert!(!store
        .swarm_delete_binding_if_unreferenced(id)
        .await
        .unwrap());

    store.close().await.expect("close");
    fixture.close().await;
}

/// `type=none` is the default session shape (WeBots secretaries). Its
/// `environment_json` has no `id`, so the binding-lock lookup returns one row
/// with a SQL NULL; that must read as "no environment", not fail the delete.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn a_none_environment_session_deletes_and_cascades() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    let row = session("logical-none", "/workspace/a");
    assert_eq!(row.environment, EnvironmentRef::none());
    store.swarm_upsert_session(row).await.expect("seed session");
    store
        .swarm_append_item(item("logical-none", 1, "item-1", "hi"))
        .await
        .expect("seed item");
    store
        .swarm_put_input(input("logical-none", "input-1", "fp"))
        .await
        .expect("seed receipt");
    store
        .swarm_upsert_turn(turn("logical-none", "turn-1", TurnStatus::Completed, 1))
        .await
        .expect("seed turn");

    store
        .swarm_delete_session("logical-none")
        .await
        .expect("a `type=none` session deletes");

    assert!(store
        .swarm_get_session("logical-none")
        .await
        .expect("read")
        .is_none());
    for table in ["swarm_items", "swarm_inputs", "swarm_turns"] {
        assert_eq!(fixture.count(table).await, 0, "cascade removes {table}");
    }

    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn concurrent_deletes_of_one_environment_leave_no_dangling_binding() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = std::sync::Arc::new(fixture.store().await);

    // Repeated rounds: the hand-over between the two deleters is a race window,
    // and every round must end with both sessions, their rows and the binding
    // gone. A dangling binding would make the next create reuse a dead session.
    for run in 0..25 {
        let (first, second, environment) = seed_shared_environment(&fixture, &store, run).await;
        let left = {
            let store = std::sync::Arc::clone(&store);
            let first = first.clone();
            tokio::spawn(async move { store.swarm_delete_session(&first).await })
        };
        let right = {
            let store = std::sync::Arc::clone(&store);
            let second = second.clone();
            tokio::spawn(async move { store.swarm_delete_session(&second).await })
        };
        left.await.expect("join").expect("delete the first session");
        right
            .await
            .expect("join")
            .expect("delete the second session");
        assert!(
            store
                .swarm_get_binding(&environment)
                .await
                .expect("binding")
                .is_none(),
            "round {run}: the binding outlived every session of its environment"
        );
        assert!(
            store
                .swarm_get_session(&first)
                .await
                .expect("session")
                .is_none()
                && store
                    .swarm_get_session(&second)
                    .await
                    .expect("session")
                    .is_none(),
            "round {run}: both sessions are gone"
        );
        assert_eq!(fixture.count("swarm_items").await, 0, "round {run}");
        assert_eq!(fixture.count("swarm_inputs").await, 0, "round {run}");
    }

    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn a_foreign_writer_holding_the_binding_serializes_the_delete() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = std::sync::Arc::new(fixture.store().await);
    let (first, second, environment) = seed_shared_environment(&fixture, &store, 0).await;

    // A competing writer locks the environment binding and then removes the
    // session that a naive hand-over would pick as the successor.
    let mut competitor = fixture.pool().await.begin().await.expect("begin");
    let locked = sqlx::query("SELECT 1 FROM swarm_bindings WHERE logical_env_id = $1 FOR UPDATE")
        .bind(environment.clone())
        .fetch_optional(&mut *competitor)
        .await
        .expect("lock the binding");
    assert!(locked.is_some(), "the fixture owns the binding");

    let deletion = {
        let store = std::sync::Arc::clone(&store);
        let second = second.clone();
        tokio::spawn(async move { store.swarm_delete_session(&second).await })
    };
    // The delete must wait for the binding lock instead of handing the binding to
    // a session that is already gone.
    peri_time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        !deletion.is_finished(),
        "delete_session must wait for the binding row lock"
    );

    sqlx::query("DELETE FROM swarm_sessions WHERE logical_id = $1")
        .bind(first.clone())
        .execute(&mut *competitor)
        .await
        .expect("competitor deletes the successor");
    competitor.commit().await.expect("commit");

    deletion
        .await
        .expect("join")
        .expect("delete the second session");
    assert!(
        store
            .swarm_get_binding(&environment)
            .await
            .expect("binding")
            .is_none(),
        "the binding must not point at a deleted session"
    );
    assert!(store
        .swarm_get_session(&first)
        .await
        .expect("session")
        .is_none());
    assert!(store
        .swarm_get_session(&second)
        .await
        .expect("session")
        .is_none());

    store.close().await.expect("close");
    fixture.close().await;
}
