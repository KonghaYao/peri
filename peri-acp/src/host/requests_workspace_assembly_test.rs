use crate::host::requests::tests::workspace_cases::RetryShutdownPool;
use crate::host::requests::tests::MockTransport;
use crate::host::SessionState;
use crate::provider::LlmProvider;

use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// 测试夹具：把一次未完成排空的装配保留在会话表里，供关闭重试。
///
/// 原为生产侧 fork 补偿链的保留入口；该补偿链已随 fork 门面迁移删除，这里按
/// 同一形态在测试内构造，继续锁定「Closing + 本实例运行句柄 + 资源保留」不变量。
fn retain_failed_assembly(
    sessions: &mut HashMap<String, SessionState>,
    id: &str,
    cwd: &str,
    environment: Arc<crate::host::workspace::SessionEnvironment>,
) {
    sessions.insert(
        id.to_owned(),
        SessionState {
            session_id: id.to_owned(),
            thread_id: id.to_owned(),
            cwd: cwd.to_owned(),
            environment: Some(environment),
            closing: true,
            close_in_flight: 0,
            context_ownership: crate::host::ContextOwnership::Resident,
            history_payloads: Vec::new(),
            structure_version: 0,
            session_generation: crate::host::next_session_generation(),
            history_window: Default::default(),
            live_delivery: None,
            event_health: Default::default(),
            cancel_token: None,
            interaction_gate: Arc::new(tokio::sync::Mutex::new(())),
            host_request_seq: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            continuation_armed: false,
            continuation_epoch: 0,
            continuation_in_flight: false,
            continuation_mq_steering_pending: false,
            recovery_settlement_pending: false,
            view_only: false,
            frozen: None,
            frozen_bytes: None,
            recall_items: Vec::new(),
            agent_pool: crate::session::agent_pool::AgentPool::new(),
            title: None,
            tags: Vec::new(),
        },
    );
}

#[tokio::test]
async fn worktree_failed_assembly_retains_resources_until_cleanup_retry() {
    let tmp = tempfile::TempDir::new().unwrap();
    let config = crate::host::requests::tests::make_peri_config_with_provider(
        crate::host::requests::tests::make_provider_config("test", "openai", "key", "model"),
    );
    let provider = LlmProvider::from_config(&config).unwrap();
    let mut cfg = crate::host::requests::tests::make_server_config(config, provider, &tmp).await;
    let cwd = tmp.path().canonicalize().unwrap();
    cfg.workspace_assembly = Some(crate::host::assemble::WorkspaceAssembly {
        startup_cwd: cwd.to_str().unwrap().to_owned(),
        bare: true,
        drive_cron_tick: false,
        mcp_profile: peri_middlewares::mcp::apps::McpCapabilityProfile::disabled(),
        capabilities: Default::default(),
    });
    let id =
        crate::host::requests::tests::create_bound_fixture(&cfg, cwd.to_str().unwrap(), None).await;
    let mut environment =
        crate::host::workspace::SessionEnvironment::assemble(&cfg, cwd.to_str().unwrap(), &id)
            .await
            .unwrap()
            .unwrap();
    let pool = Arc::new(RetryShutdownPool {
        settled: AtomicBool::new(false),
        called: AtomicBool::new(false),
    });
    Arc::get_mut(&mut environment).unwrap().cfg.mcp_pool = Some(pool.clone());
    assert!(!environment.shutdown().await);
    let mut sessions = HashMap::new();
    retain_failed_assembly(
        &mut sessions,
        &id,
        cwd.to_str().unwrap(),
        environment.clone(),
    );
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    assert!(sessions[&id].closing);
    assert!(Arc::ptr_eq(
        sessions[&id].environment.as_ref().unwrap(),
        &environment,
    ));
    let close = json!({"sessionId": id});
    assert!(crate::host::requests::handle_request(
        "session/close",
        &close,
        &cfg,
        &mut sessions,
        &transport
    )
    .await
    .is_err());
    assert!(sessions.contains_key(&id));
    assert!(Arc::ptr_eq(
        sessions[&id].environment.as_ref().unwrap(),
        &environment,
    ));
    crate::host::requests::tests::append_human_message(&cfg, &id, "retained runtime handle").await;
    // A closing owner cannot mutate session configuration or restart execution.
    assert!(crate::host::requests::handle_request(
        "session/set_config_option",
        &json!({"sessionId": id, "type":"id", "configId":"mode", "value":"ask"}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .is_err());
    pool.settled.store(true, Ordering::Release);
    crate::host::requests::handle_request("session/close", &close, &cfg, &mut sessions, &transport)
        .await
        .unwrap();
    assert!(!sessions.contains_key(&id));
    assert!(!cfg.session_resources.is_session_closing(&id).await.unwrap());
}
