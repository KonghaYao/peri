use super::*;

/// [回归测试] ACP Host 重新附着时只核对旧绑定，不显式启动沙箱。
#[tokio::test]
async fn reattaching_a_hosted_session_keeps_its_cold_binding() {
    let root = tempfile::tempdir().unwrap();
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&sandbox_url, Some(OUTER_TOKEN))));
    let id = peri_swarm::domain::LogicalId::parse("agent-reattach-cold").unwrap();
    let env = harness.create_hosted(id.as_str()).await;
    let before = harness
        .store
        .swarm_get_binding(&env)
        .await
        .unwrap()
        .unwrap();
    assert!(harness.service.shutdown(&id).await.unwrap().complete);
    assert!(!harness.service.is_live(&id));
    assert!(harness.service.ensure_live(&id).await.unwrap());
    let (status, session) = harness.get_session(id.as_str()).await;
    assert_eq!(status, StatusCode::OK, "{session}");
    assert_eq!(session["sandbox"]["state"], "cold");
    assert_eq!(session["sandbox"]["sandboxId"], before.sandbox_id);
    assert_eq!(session["sandbox"]["workspacePath"], before.workspace_path);
    assert_eq!(stub.reserves.lock().len(), 1);
    assert!(harness.service.shutdown(&id).await.unwrap().complete);
}

impl Harness {
    pub(super) async fn delete_session(&self, id: &str) -> (StatusCode, Value) {
        self.request(Method::DELETE, &format!("/v1/agents/sessions/{id}"))
            .await
    }
}

/// [回归测试] 会话 retrieve 投影服务的实时状态，但不改写持久行。
#[tokio::test]
async fn test_session_retrieve_reports_live_state_without_persisting_it() {
    let root = tempfile::tempdir().unwrap();
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&sandbox_url, Some(OUTER_TOKEN))));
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
        // Never started: the service reports `stopped` with `has_started=false`,
        // which is a reservation the actor projects as cold.
        ("stopped", false, json!("cold")),
        ("starting", true, json!("starting")),
        ("ready", true, json!("ready")),
        ("stopping", true, json!("stopped")),
        ("stopped", true, json!("stopped")),
        ("failed", true, json!("failed")),
        ("future-state", true, Value::Null),
    ];
    let observation_count = cases.len();
    for (service_state, started, expected) in cases {
        stub.set_started(&id, started);
        stub.set_state(&id, service_state);
        let (status, value) = harness.get_session("agent-live").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["sandbox"]["state"], expected);
        assert_eq!(
            value["sandbox"]["runId"],
            Value::Null,
            "native observations carry no run id: {value}"
        );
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
    let observed: Vec<String> = stub
        .observes
        .lock()
        .iter()
        .map(|call| call.path.clone())
        .collect();
    assert_eq!(
        observed,
        vec![format!("/v1/sandboxes/{}", binding.sandbox_id); observation_count]
    );
    assert!(stub
        .observes
        .lock()
        .iter()
        .all(|call| call.authorization == Some(format!("Bearer {OUTER_TOKEN}"))));
    assert_eq!(
        harness.store.swarm_get_binding(&id).await.unwrap(),
        Some(binding)
    );
}

#[tokio::test]
async fn test_session_retrieve_falls_back_when_service_observation_fails() {
    let root = tempfile::tempdir().unwrap();
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&sandbox_url, Some(OUTER_TOKEN))));
    let id = harness.create_hosted("agent-degraded").await;
    let mut binding = harness.store.swarm_get_binding(&id).await.unwrap().unwrap();
    binding.last_run_id = Some("run-persisted".into());
    let sandbox_id = binding.sandbox_id.clone();
    harness.store.swarm_put_binding(binding).await.unwrap();
    for service_status in [StatusCode::INTERNAL_SERVER_ERROR, StatusCode::NOT_FOUND] {
        *stub.observation_error.lock() = Some(service_status);
        let (status, value) = harness.get_session("agent-degraded").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["sandbox"]["state"], Value::Null);
        assert_eq!(value["sandbox"]["runId"], "run-persisted");
    }
    let observed: Vec<String> = stub
        .observes
        .lock()
        .iter()
        .map(|call| call.path.clone())
        .collect();
    assert_eq!(observed, vec![format!("/v1/sandboxes/{sandbox_id}"); 2]);
}

#[tokio::test]
async fn test_session_retrieve_rejects_mismatched_or_incomplete_service_identity() {
    let root = tempfile::tempdir().unwrap();
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&sandbox_url, Some(OUTER_TOKEN))));
    let id = harness.create_hosted("agent-bound").await;
    let mut binding = harness.store.swarm_get_binding(&id).await.unwrap().unwrap();
    binding.last_run_id = Some("run-persisted".into());
    harness
        .store
        .swarm_put_binding(binding.clone())
        .await
        .unwrap();

    let other = SandboxStub::sandbox_id_for("other-identity");
    let cases = [
        (
            "sandboxId",
            crate::sandbox_stub::Override {
                view_sandbox_id: Some(other.clone()),
                ..Default::default()
            },
        ),
        (
            "workspacePath",
            crate::sandbox_stub::Override {
                workspace: Some(SandboxStub::workspace_path_for(&other)),
                ..Default::default()
            },
        ),
        (
            "relative workspacePath",
            crate::sandbox_stub::Override {
                workspace: Some(std::path::PathBuf::from("relative/workspace")),
                ..Default::default()
            },
        ),
        (
            "missing workspace header",
            crate::sandbox_stub::Override {
                omit_workspace_header: true,
                ..Default::default()
            },
        ),
    ];
    let case_count = cases.len();
    for (case, value) in cases {
        stub.set_override(&id, value);
        let (status, value) = harness.get_session("agent-bound").await;
        assert_eq!(status, StatusCode::OK, "{case}");
        assert_eq!(value["sandbox"]["state"], Value::Null, "{case}");
        assert_eq!(value["sandbox"]["runId"], "run-persisted", "{case}");
        assert_eq!(value["sandbox"]["logicalEnvId"], id);
        assert_eq!(value["sandbox"]["sandboxId"], binding.sandbox_id);
        assert_eq!(value["sandbox"]["workspacePath"], binding.workspace_path);
    }
    stub.clear_override(&id);
    let observed: Vec<String> = stub
        .observes
        .lock()
        .iter()
        .map(|call| call.path.clone())
        .collect();
    assert_eq!(
        observed,
        vec![format!("/v1/sandboxes/{}", binding.sandbox_id); case_count]
    );
    assert_eq!(
        harness.store.swarm_get_binding(&id).await.unwrap(),
        Some(binding)
    );
}

#[tokio::test]
async fn test_session_retrieve_marks_a_missing_service_entry_failed() {
    let root = tempfile::tempdir().unwrap();
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&sandbox_url, Some(OUTER_TOKEN))));
    let id = harness.create_hosted("agent-missing").await;
    let mut binding = harness.store.swarm_get_binding(&id).await.unwrap().unwrap();
    binding.last_run_id = Some("run-persisted".into());
    let sandbox_id = binding.sandbox_id.clone();
    harness.store.swarm_put_binding(binding).await.unwrap();
    stub.lose(&id);
    let (status, value) = harness.get_session("agent-missing").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["sandbox"]["state"], "failed");
    assert_eq!(value["sandbox"]["runId"], "run-persisted");
    let observed: Vec<String> = stub
        .observes
        .lock()
        .iter()
        .map(|call| call.path.clone())
        .collect();
    assert_eq!(observed, vec![format!("/v1/sandboxes/{sandbox_id}")]);
}

/// [回归测试] 删除最后一个会话后，旧实现未停止对应沙箱。
#[tokio::test]
async fn test_delete_hosted_session_stops_its_sandbox_once() {
    let root = tempfile::tempdir().unwrap();
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&sandbox_url, Some(OUTER_TOKEN))));
    let id = harness.create_hosted("agent-delete").await;
    let binding = harness.store.swarm_get_binding(&id).await.unwrap().unwrap();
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
    let stops: Vec<String> = stub
        .stops
        .lock()
        .iter()
        .map(|uri| uri.path().to_owned())
        .collect();
    assert_eq!(
        stops,
        vec![format!("/v1/sandboxes/{}/stop", binding.sandbox_id)]
    );
    assert_eq!(stub.view(&id).unwrap()["state"], json!("stopped"));
    assert!(harness
        .store
        .swarm_get_binding(&id)
        .await
        .unwrap()
        .is_none());
}

/// [回归测试] 旧实现把 stop 失败吞成 200，调用方以为资源已释放。
#[tokio::test]
async fn test_delete_hosted_session_reports_a_pending_stop_and_retains_the_environment() {
    let root = tempfile::tempdir().unwrap();
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&sandbox_url, Some(OUTER_TOKEN))));
    let environment_id = harness.create_hosted("agent-delete-degraded").await;
    stub.set_state(&environment_id, "ready");
    *stub.close_error.lock() = Some(StatusCode::INTERNAL_SERVER_ERROR);

    let (status, value) = harness.delete_session("agent-delete-degraded").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], "sandbox_bridge_unavailable");
    assert_eq!(value["error"]["details"]["operation"], "delete_session");
    assert_eq!(value["error"]["details"]["environment_id"], environment_id);
    assert_eq!(value["error"]["details"]["sandbox_stop"], "pending");
    assert_eq!(
        value["error"]["details"]["retry_with"],
        "delete_environment"
    );

    // The session receipt is a fact: the row is gone even though the release
    // is still pending.
    assert_eq!(
        harness.get_session("agent-delete-degraded").await.0,
        StatusCode::NOT_FOUND
    );
    let binding = harness
        .store
        .swarm_get_binding(&environment_id)
        .await
        .unwrap()
        .expect("the environment stays addressable for retry");
    assert_eq!(
        binding.logical_id, "",
        "the retained environment has no owning session"
    );
    assert_eq!(
        binding.sandbox_id,
        SandboxStub::sandbox_id_for(&environment_id)
    );
    assert_eq!(
        stub.view(&environment_id).unwrap()["state"],
        json!("ready"),
        "a failed stop must not look stopped"
    );
    assert_eq!(
        stub.stops.lock().len(),
        3,
        "the release is attempted a bounded number of times"
    );
}

/// [回归测试] 残留实例必须有一条能收敛到 stopped 的对账路径。
#[tokio::test]
async fn test_delete_hosted_session_pending_stop_is_released_by_environment_delete() {
    let root = tempfile::tempdir().unwrap();
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&sandbox_url, Some(OUTER_TOKEN))));
    let environment_id = harness.create_hosted("agent-delete-retry").await;
    *stub.close_error.lock() = Some(StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        harness.delete_session("agent-delete-retry").await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );

    *stub.close_error.lock() = None;
    let (status, value) = harness
        .request(
            Method::DELETE,
            &format!("/v1/agents/environments/{environment_id}"),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert!(harness
        .store
        .swarm_get_binding(&environment_id)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        stub.view(&environment_id).unwrap()["state"],
        json!("stopped")
    );
    assert_eq!(
        harness.delete_session("agent-delete-retry").await.0,
        StatusCode::NOT_FOUND,
        "the session receipt is not replayed as a second deletion"
    );
}

#[tokio::test]
async fn test_delete_hosted_session_succeeds_when_the_service_lost_the_sandbox() {
    let root = tempfile::tempdir().unwrap();
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&sandbox_url, Some(OUTER_TOKEN))));
    let environment_id = harness.create_hosted("agent-delete-lost").await;
    stub.lose(&environment_id);

    let (status, value) = harness.delete_session("agent-delete-lost").await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert!(harness
        .store
        .swarm_get_binding(&environment_id)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        stub.stops.lock().len(),
        1,
        "an environment the service no longer knows needs no retry"
    );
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
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&sandbox_url, Some(OUTER_TOKEN))));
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
    assert!(stub.stops.lock().is_empty());
}
