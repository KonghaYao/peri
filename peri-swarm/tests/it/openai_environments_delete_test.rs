use super::*;
use axum::http::Uri;

impl Harness {
    async fn delete_environment(&self, id: &str) -> (StatusCode, Value) {
        self.request(
            Method::DELETE,
            &format!("/v1/agents/environments/{id}"),
            None,
        )
        .await
    }
}

/// [回归测试] 独立预留曾无法清理；删除只停机、保留数据，且不会重复调用桥。
#[tokio::test]
async fn test_delete_environment_removes_the_sentinel_only_once() {
    let root = tempfile::tempdir().unwrap();
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));
    let id = harness.create_default_environment().await;
    assert_eq!(
        harness
            .store
            .swarm_get_binding(&id)
            .await
            .unwrap()
            .unwrap()
            .logical_id,
        ""
    );

    let (status, deleted) = harness.delete_environment(&id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        deleted,
        json!({ "id": id, "object": "agent.environment.deleted", "deleted": true })
    );
    assert!(harness
        .store
        .swarm_get_binding(&id)
        .await
        .unwrap()
        .is_none());
    let (status, value) = harness.delete_environment(&id).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], "unknown_environment");
    assert_eq!(
        stub.stops.lock().as_slice(),
        &[
            format!("/v1/sandboxes/{}/stop", SandboxStub::sandbox_id_for(&id))
                .parse::<Uri>()
                .unwrap()
        ]
    );
}

#[tokio::test]
async fn test_delete_environment_refuses_unknown_id_before_contacting_service() {
    let root = tempfile::tempdir().unwrap();
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));
    let (status, value) = harness.delete_environment("env_unknown").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], "unknown_environment");
    assert!(stub.stops.lock().is_empty());
}

#[tokio::test]
async fn test_delete_environment_in_use_does_not_stop_it() {
    let root = tempfile::tempdir().unwrap();
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));
    let id = harness.create_default_environment().await;
    let (status, value) = harness
        .create_session(
            "using-env",
            json!({ "environment": { "type": "openai_hosted", "environment_id": id } }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    let (status, value) = harness.delete_environment(&id).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["error"]["code"], "environment_in_use");
    assert!(harness
        .store
        .swarm_get_binding(&id)
        .await
        .unwrap()
        .is_some());
    assert!(stub.stops.lock().is_empty());
}

#[tokio::test]
async fn test_delete_environment_bridge_failure_preserves_binding_for_retry() {
    let root = tempfile::tempdir().unwrap();
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));
    let id = harness.create_default_environment().await;
    let binding = harness.store.swarm_get_binding(&id).await.unwrap().unwrap();
    for bridge_status in [StatusCode::INTERNAL_SERVER_ERROR, StatusCode::NOT_FOUND] {
        *stub.close_error.lock() = Some(bridge_status);
        let (status, value) = harness.delete_environment(&id).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(value["error"]["code"], "sandbox_bridge_unavailable");
        assert_eq!(
            harness.store.swarm_get_binding(&id).await.unwrap().as_ref(),
            Some(&binding)
        );
    }

    *stub.close_error.lock() = None;
    assert_eq!(harness.delete_environment(&id).await.0, StatusCode::OK);
    assert!(harness
        .store
        .swarm_get_binding(&id)
        .await
        .unwrap()
        .is_none());
    assert_eq!(stub.stops.lock().len(), 3);
}

#[tokio::test]
async fn test_delete_environment_without_a_bridge_keeps_the_binding() {
    let harness = Harness::new(None);
    let id = "env_unconfigured";
    let binding = peri_swarm::store::SwarmBindingRow {
        logical_env_id: id.into(),
        logical_id: String::new(),
        sandbox_id: SandboxStub::sandbox_id_for(id),
        workspace_path: "/sandbox/workspace".into(),
        sandbox_root: "/sandbox".into(),
        settings_profile: None,
        token_file: None,
        last_run_id: None,
        last_used_at: peri_time::now_utc_rfc3339(),
    };
    harness
        .store
        .swarm_put_binding(binding.clone())
        .await
        .unwrap();

    let (status, value) = harness.delete_environment(id).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(value["error"]["code"], "sandbox_bridge_unavailable");
    assert_eq!(value["error"]["details"]["reason"], "unconfigured");
    assert_eq!(
        harness.store.swarm_get_binding(id).await.unwrap(),
        Some(binding)
    );
}

#[tokio::test]
async fn test_delete_environment_clears_lost_bridge_binding() {
    let root = tempfile::tempdir().unwrap();
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));
    let id = harness.create_default_environment().await;
    stub.lose(&id);
    let (status, value) = harness.delete_environment(&id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["deleted"], true);
    assert!(harness
        .store
        .swarm_get_binding(&id)
        .await
        .unwrap()
        .is_none());
    assert_eq!(stub.stops.lock().len(), 1);
}
