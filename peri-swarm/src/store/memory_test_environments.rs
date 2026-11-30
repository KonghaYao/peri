use super::*;

#[tokio::test]
async fn test_environment_in_use_requires_a_hosted_reference() {
    let store = MemorySwarmStore::new();
    let mut session = session_row("env_shared", "/work");
    // 旧版 none 行可能也有 id，但不是 hosted 引用。
    store.swarm_upsert_session(session.clone()).await.unwrap();
    assert!(!store.swarm_environment_in_use("env_shared").await.unwrap());

    session.environment.kind = EnvironmentKind::OpenAiHosted;
    store.swarm_upsert_session(session).await.unwrap();
    assert!(store.swarm_environment_in_use("env_shared").await.unwrap());
    assert!(!store.swarm_environment_in_use("env_other").await.unwrap());
}

#[tokio::test]
async fn test_delete_binding_if_unreferenced_keeps_a_non_owner_reference() {
    let store = MemorySwarmStore::new();
    let binding = binding_for("old-owner");
    let id = binding.logical_env_id.clone();
    store.swarm_put_binding(binding.clone()).await.unwrap();
    let mut session = session_row("another-session", "/work");
    session.environment = EnvironmentRef {
        kind: EnvironmentKind::OpenAiHosted,
        id: Some(id.clone()),
    };
    store.swarm_upsert_session(session).await.unwrap();
    assert!(!store
        .swarm_delete_binding_if_unreferenced(&id)
        .await
        .unwrap());
    assert_eq!(store.swarm_get_binding(&id).await.unwrap(), Some(binding));
}

#[tokio::test]
async fn test_delete_binding_if_unreferenced_removes_the_sentinel_only_once() {
    let store = MemorySwarmStore::new();
    let mut binding = binding_for("standalone");
    let id = binding.logical_env_id.clone();
    binding.logical_id.clear();
    store.swarm_put_binding(binding).await.unwrap();
    assert!(store
        .swarm_delete_binding_if_unreferenced(&id)
        .await
        .unwrap());
    assert!(store.swarm_get_binding(&id).await.unwrap().is_none());
    assert!(!store
        .swarm_delete_binding_if_unreferenced(&id)
        .await
        .unwrap());
}
