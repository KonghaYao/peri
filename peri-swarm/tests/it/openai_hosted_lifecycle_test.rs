use super::*;

impl Harness {
    pub(super) async fn delete_session(&self, id: &str) -> (StatusCode, Value) {
        self.request(Method::DELETE, &format!("/v1/agents/sessions/{id}"))
            .await
    }
}

/// [回归测试] 预留时的 `runId` 不能代表沙箱后来启动的运行实例。
#[tokio::test]
async fn test_session_retrieve_reports_live_state_and_run_id_only_for_get() {
    let root = tempfile::tempdir().unwrap();
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&bun_url, Some(OUTER_TOKEN))));
    let id = harness.create_hosted("agent-live").await;
    let mut binding = harness.store.swarm_get_binding(&id).await.unwrap().unwrap();
    binding.last_run_id = Some("run-persisted".into());
    harness
        .store
        .swarm_put_binding(binding.clone())
        .await
        .unwrap();
    assert!(stub.observes.lock().is_empty());
    let cases = [
        ("reserved", json!("cold"), Value::Null),
        ("starting", json!("starting"), json!("run-first")),
        ("ready", json!("ready"), json!("run-second")),
        ("stopping", json!("stopped"), json!("run-second")),
        ("stopped", json!("stopped"), Value::Null),
        ("failed", json!("failed"), Value::Null),
        ("future-state", Value::Null, Value::Null),
    ];
    let observation_count = cases.len();
    for (bridge_state, expected, run_id) in cases {
        {
            let mut views = stub.sandboxes.lock();
            let sandbox = &mut views.get_mut(&id).unwrap()["sandbox"];
            sandbox["state"] = json!(bridge_state);
            sandbox["runId"] = run_id.clone();
        }
        let (status, value) = harness.get_session("agent-live").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["sandbox"]["state"], expected);
        assert_eq!(value["sandbox"]["runId"], run_id);
        assert_eq!(value["sandbox"]["sandboxId"], binding.sandbox_id);
        assert_eq!(value["sandbox"]["workspacePath"], binding.workspace_path);
    }
    let (status, page) = harness.request(Method::GET, "/v1/agents/sessions").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["data"][0]["id"], "agent-live");
    assert_eq!(page["data"][0]["sandbox"]["state"], Value::Null);
    assert_eq!(page["data"][0]["sandbox"]["runId"], "run-persisted");
    let (status, unchanged) = harness
        .request(Method::POST, "/v1/agents/sessions/agent-live")
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(unchanged["sandbox"]["state"], Value::Null);
    assert_eq!(unchanged["sandbox"]["runId"], "run-persisted");
    assert_eq!(
        stub.observes.lock().as_slice(),
        vec![id.clone(); observation_count]
    );
    assert_eq!(
        harness.store.swarm_get_binding(&id).await.unwrap(),
        Some(binding)
    );
}

#[tokio::test]
async fn test_session_retrieve_falls_back_when_bridge_observation_fails() {
    let root = tempfile::tempdir().unwrap();
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&bun_url, Some(OUTER_TOKEN))));
    let id = harness.create_hosted("agent-degraded").await;
    let mut binding = harness.store.swarm_get_binding(&id).await.unwrap().unwrap();
    binding.last_run_id = Some("run-persisted".into());
    harness.store.swarm_put_binding(binding).await.unwrap();
    for bridge_status in [StatusCode::INTERNAL_SERVER_ERROR, StatusCode::NOT_FOUND] {
        *stub.observation_error.lock() = Some(bridge_status);
        let (status, value) = harness.get_session("agent-degraded").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["sandbox"]["state"], Value::Null);
        assert_eq!(value["sandbox"]["runId"], "run-persisted");
    }
    assert_eq!(stub.observes.lock().as_slice(), &[id.clone(), id]);
}

#[tokio::test]
async fn test_session_retrieve_rejects_mismatched_or_incomplete_bridge_identity() {
    let root = tempfile::tempdir().unwrap();
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&bun_url, Some(OUTER_TOKEN))));
    let id = harness.create_hosted("agent-bound").await;
    let mut binding = harness.store.swarm_get_binding(&id).await.unwrap().unwrap();
    binding.last_run_id = Some("run-persisted".into());
    harness
        .store
        .swarm_put_binding(binding.clone())
        .await
        .unwrap();

    let mut valid = stub.sandboxes.lock()[&id].clone();
    valid["sandbox"]["state"] = json!("ready");
    valid["sandbox"]["runId"] = json!("run-live");
    let cases = [
        ("logicalEnvId", Some(json!("env_other"))),
        (
            "sandboxId",
            Some(json!(BunStub::sandbox_id_for("other-identity"))),
        ),
        (
            "workspacePath",
            Some(json!(format!("{}/.", binding.workspace_path))),
        ),
        ("runId", None),
        ("runId", Some(json!(42))),
    ];
    let case_count = cases.len();
    for (key, replacement) in cases {
        let mut view = valid.clone();
        let sandbox = view["sandbox"].as_object_mut().unwrap();
        match replacement {
            Some(value) => {
                sandbox.insert(key.into(), value);
            }
            None => {
                sandbox.remove(key);
            }
        }
        stub.sandboxes.lock().insert(id.clone(), view);
        let (status, value) = harness.get_session("agent-bound").await;
        assert_eq!(status, StatusCode::OK, "{key}");
        assert_eq!(value["sandbox"]["state"], Value::Null, "{key}");
        assert_eq!(value["sandbox"]["runId"], "run-persisted", "{key}");
        assert_eq!(value["sandbox"]["logicalEnvId"], id);
        assert_eq!(value["sandbox"]["sandboxId"], binding.sandbox_id);
        assert_eq!(value["sandbox"]["workspacePath"], binding.workspace_path);
    }
    assert_eq!(
        stub.observes.lock().as_slice(),
        vec![id.clone(); case_count]
    );
    assert_eq!(
        harness.store.swarm_get_binding(&id).await.unwrap(),
        Some(binding)
    );
}

#[tokio::test]
async fn test_session_retrieve_marks_a_missing_bridge_entry_failed() {
    let root = tempfile::tempdir().unwrap();
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&bun_url, Some(OUTER_TOKEN))));
    let id = harness.create_hosted("agent-missing").await;
    let mut binding = harness.store.swarm_get_binding(&id).await.unwrap().unwrap();
    binding.last_run_id = Some("run-persisted".into());
    harness.store.swarm_put_binding(binding).await.unwrap();
    stub.sandboxes.lock().remove(&id);
    let (status, value) = harness.get_session("agent-missing").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["sandbox"]["state"], "failed");
    assert_eq!(value["sandbox"]["runId"], "run-persisted");
    assert_eq!(stub.observes.lock().as_slice(), &[id]);
}

/// [回归测试] 删除最后一个会话后，旧实现未停止对应沙箱。
#[tokio::test]
async fn test_delete_hosted_session_stops_its_sandbox_once() {
    let root = tempfile::tempdir().unwrap();
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&bun_url, Some(OUTER_TOKEN))));
    let id = harness.create_hosted("agent-delete").await;
    let (status, value) = harness.delete_session("agent-delete").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        value,
        json!({"id":"agent-delete","object":"agent.session.deleted","deleted":true})
    );
    assert_eq!(
        harness.delete_session("agent-delete").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        stub.closes.lock().as_slice(),
        &[format!("/v1/sandboxes/{id}").parse::<Uri>().unwrap()]
    );
    assert_eq!(stub.sandboxes.lock()[&id]["sandbox"]["state"], "stopped");
    assert!(harness
        .store
        .swarm_get_binding(&id)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn test_delete_hosted_session_still_succeeds_when_close_fails() {
    let root = tempfile::tempdir().unwrap();
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&bun_url, Some(OUTER_TOKEN))));
    let id = harness.create_hosted("agent-delete-degraded").await;
    *stub.close_error.lock() = Some(StatusCode::INTERNAL_SERVER_ERROR);

    let (status, value) = harness.delete_session("agent-delete-degraded").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        value,
        json!({"id":"agent-delete-degraded","object":"agent.session.deleted","deleted":true})
    );
    assert_eq!(
        harness.get_session("agent-delete-degraded").await.0,
        StatusCode::NOT_FOUND
    );
    assert!(harness
        .store
        .swarm_get_binding(&id)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        stub.closes.lock().as_slice(),
        &[format!("/v1/sandboxes/{id}").parse::<Uri>().unwrap()]
    );
    assert_ne!(stub.sandboxes.lock()[&id]["sandbox"]["state"], "stopped");
}

#[tokio::test]
async fn test_delete_shared_environment_owner_keeps_sandbox_running() {
    assert_delete_shared_session_keeps_sandbox("agent-shared-owner", "agent-shared-first").await;
}

#[tokio::test]
async fn test_delete_shared_environment_non_owner_keeps_sandbox_running() {
    assert_delete_shared_session_keeps_sandbox("agent-shared-first", "agent-shared-owner").await;
}

async fn assert_delete_shared_session_keeps_sandbox(deleted: &str, remaining: &str) {
    let root = tempfile::tempdir().unwrap();
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&bun_url, Some(OUTER_TOKEN))));
    let id = harness.create_hosted("agent-shared-first").await;
    let (status, value) = harness
        .create_session(
            "agent-shared-owner",
            json!({
                "environment": {"type":"openai_hosted", "environment_id":id}
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    assert_eq!(harness.delete_session(deleted).await.0, StatusCode::OK);
    assert_eq!(
        harness
            .store
            .swarm_get_binding(&id)
            .await
            .unwrap()
            .unwrap()
            .logical_id,
        remaining
    );
    assert_eq!(harness.get_session(remaining).await.0, StatusCode::OK);
    assert!(stub.closes.lock().is_empty());
}
