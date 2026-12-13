use crate::host::requests::handle_request;
use crate::host::requests::tests::MockTransport;
use crate::host::AcpServerConfig;
use crate::host::SessionState;
use crate::provider::LlmProvider;
use crate::transport::types::AcpError;
use peri_acp_types::messages::BaseMessage;
use peri_acp_types::session_resources::BindingState;
use peri_acp_types::session_resources::FrozenState;

use peri_acp_types::store::ThreadStore;
use peri_acp_types::store::{CompactionChange, MessageFlags};
use peri_acp_types::PeriCaps;
use peri_resources::sessions::SqliteThreadStore;
use serde_json::json;
use serde_json::Value;
use serial_test::serial;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

async fn binding_state(cfg: &AcpServerConfig, id: &str) -> BindingState {
    cfg.session_resources
        .load_session_binding(&id.to_owned())
        .await
        .unwrap()
}

async fn frozen_state(cfg: &AcpServerConfig, id: &str) -> FrozenState {
    cfg.session_resources
        .load_session_snapshot(&id.to_owned())
        .await
        .unwrap()
        .frozen
}

struct Fixture {
    cfg: AcpServerConfig,
    bridge: Arc<SqliteThreadStore>,
    tmp: tempfile::TempDir,
    cwd: PathBuf,
    id: String,
    sessions: HashMap<String, SessionState>,
    transport: Arc<dyn crate::transport::AcpTransport>,
}

impl Fixture {
    async fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = std::fs::canonicalize(tmp.path()).unwrap().join("saved");
        std::fs::create_dir(&cwd).unwrap();
        let config = crate::host::requests::tests::make_peri_config_with_provider(
            crate::host::requests::tests::make_provider_config(
                "local",
                "openai",
                "fixture-key",
                "fixture-model",
            ),
        );
        let (cfg, bridge) = crate::host::requests::tests::make_server_config_with_bridge(
            config.clone(),
            LlmProvider::from_config(&config).unwrap(),
            &tmp,
        )
        .await;
        let mut sessions = HashMap::new();
        let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
        let created = crate::host::requests::handle_request(
            "session/new",
            &json!({"cwd":cwd}),
            &cfg,
            &mut sessions,
            &transport,
        )
        .await
        .unwrap();
        let id = created["sessionId"].as_str().unwrap().to_owned();
        bridge
            .append_message(&id, BaseMessage::human("preserved session history"))
            .await
            .unwrap();
        Self {
            cfg,
            bridge,
            tmp,
            cwd,
            id,
            sessions,
            transport,
        }
    }

    async fn request(&mut self, method: &str, params: &Value) -> Result<Value, AcpError> {
        crate::host::requests::handle_request(
            method,
            params,
            &self.cfg,
            &mut self.sessions,
            &self.transport,
        )
        .await
    }

    async fn close(&mut self, id: &str) {
        self.request("session/close", &json!({"sessionId":id}))
            .await
            .unwrap();
    }

    fn assert_restored_history(&self, id: &str) {
        let state = &self.sessions[id];
        assert_eq!(Path::new(&state.cwd), self.cwd);
        assert_eq!(
            state.effective_messages()[0].content(),
            "preserved session history"
        );
        assert!(state.frozen.is_some());
    }
}

#[tokio::test]
#[serial]
async fn test_clean_load_resume_and_fork_ignore_caller_cwd_and_keep_saved_facts() {
    for caps in [PeriCaps::default(), PeriCaps::all_enabled()] {
        for (method, replay) in [
            ("session/resume", json!({"type":"start"})),
            ("session/resume", Value::Null),
            ("session/fork", Value::Null),
        ] {
            let mut fixture = Fixture::new().await;
            let binding = binding_state(&fixture.cfg, &fixture.id).await;
            let frozen = frozen_state(&fixture.cfg, &fixture.id).await;
            let id = fixture.id.clone();
            fixture.close(&id).await;
            fixture.cfg.session_manager.set_pending_caps(caps.clone());
            let other = tempfile::tempdir().unwrap();
            let params = json!({"replayFrom":replay,"sessionId":fixture.id,"cwd":other.path()});
            let response = fixture.request(method, &params).await.unwrap();
            assert!(response
                .pointer("/_meta/peri.sessionWorkspaceV1/read_only")
                .is_none());
            fixture.assert_restored_history(&fixture.id);
            assert_eq!(binding_state(&fixture.cfg, &fixture.id).await, binding);
            assert_eq!(frozen_state(&fixture.cfg, &fixture.id).await, frozen);
            assert_eq!(
                Path::new(&fixture.bridge.load_meta(&fixture.id).await.unwrap().cwd),
                fixture.cwd
            );
            if method == "session/fork" {
                let fork_id = response["sessionId"].as_str().unwrap();
                assert_ne!(fork_id, fixture.id);
                fixture.assert_restored_history(fork_id);
                assert_eq!(frozen_state(&fixture.cfg, fork_id).await, frozen);
                fixture.close(fork_id).await;
            }
            let id = fixture.id.clone();
            fixture.close(&id).await;
        }
    }
}

#[tokio::test]
#[serial]
async fn fork_rejects_current_prompt_without_persistent_execution_state() {
    let mut fixture = Fixture::new().await;
    let id = fixture.id.clone();
    fixture.sessions.get_mut(&id).unwrap().cancel_token =
        Some(tokio_util::sync::CancellationToken::new());
    let error = fixture
        .request("session/fork", &json!({"sessionId": id}))
        .await
        .unwrap_err();
    assert!(error.message.contains("execution is active"));
    assert_eq!(fixture.sessions.len(), 1);
    fixture.sessions.get_mut(&id).unwrap().cancel_token = None;
    fixture.close(&id).await;
}

#[tokio::test]
#[serial]
async fn load_and_resume_after_runtime_loss_preserve_session_history() {
    for (method, replay) in [
        ("session/resume", json!({"type":"start"})),
        ("session/resume", Value::Null),
    ] {
        let mut fixture = Fixture::new().await;
        let id = fixture.id.clone();
        let binding = binding_state(&fixture.cfg, &id).await;
        let frozen = frozen_state(&fixture.cfg, &id).await;
        fixture.sessions.clear();
        let response = fixture
            .request(method, &json!({"replayFrom":replay,"sessionId":id}))
            .await
            .unwrap();
        fixture.assert_restored_history(&id);
        assert!(response
            .pointer("/_meta/peri.sessionWorkspaceV1/read_only")
            .is_none());
        assert!(response
            .pointer("/_meta/peri.sessionWorkspaceV1/restore_warning")
            .is_none());
        assert_eq!(binding_state(&fixture.cfg, &id).await, binding);
        assert_eq!(frozen_state(&fixture.cfg, &id).await, frozen);
        fixture
            .request(
                "session/rename",
                &json!({"sessionId":id,"title":"restored"}),
            )
            .await
            .unwrap();
        assert_eq!(
            fixture
                .bridge
                .load_meta(&id)
                .await
                .unwrap()
                .title
                .as_deref(),
            Some("restored")
        );
        fixture.close(&id).await;
    }
}

#[tokio::test]
#[serial]
async fn cold_load_publishes_effective_history_only() {
    let mut fixture = Fixture::new().await;
    let id = fixture.id.clone();
    // Full Compact 的持久化事实：既有原文被排除，摘要成为唯一有效条目。
    let snapshot = fixture
        .cfg
        .session_resources
        .load_session_snapshot(&id)
        .await
        .unwrap();
    let released_id = snapshot.payloads[0].id();
    fixture
        .cfg
        .session_resources
        .apply_compaction(
            &id,
            &CompactionChange {
                flag_updates: vec![(
                    released_id,
                    MessageFlags {
                        excluded: true,
                        ..Default::default()
                    },
                )],
                appended_messages: vec![BaseMessage::ai("compacted summary")],
            },
        )
        .await
        .unwrap();
    fixture.close(&id).await;
    fixture.sessions.clear();

    fixture
        .request(
            "session/resume",
            &json!({"replayFrom":{"type":"start"},"sessionId":id}),
        )
        .await
        .unwrap();

    let state = &fixture.sessions[&id];
    assert_eq!(state.history_payloads.len(), 1, "冷恢复只发布有效集合");
    assert!(
        state
            .history_payloads
            .iter()
            .all(|payload| payload.id() != released_id),
        "Full Compact 释放的正文不得回到内存会话状态"
    );
    assert_eq!(state.effective_messages().len(), 1);
    assert_eq!(state.effective_messages()[0].content(), "compacted summary");
    // 已排除正文只留在存储侧：完整 canonical 历史仍可读。
    let full = fixture
        .cfg
        .session_resources
        .load_session_history(&id)
        .await
        .unwrap();
    assert_eq!(full.len(), 2);
    assert!(full.iter().any(|payload| payload.id() == released_id));
}

#[tokio::test]
#[serial]
async fn another_host_handle_can_restore_without_peri_execution_exclusion() {
    let mut fixture = Fixture::new().await;
    let id = fixture.id.clone();
    let configuration = fixture.cfg.peri_config.read().clone();
    let other = crate::host::requests::tests::make_server_config(
        configuration.clone(),
        LlmProvider::from_config(&configuration).unwrap(),
        &fixture.tmp,
    )
    .await;
    let mut other_sessions = HashMap::new();
    crate::host::requests::handle_request(
        "session/resume",
        &json!({"replayFrom":{"type":"start"},"sessionId":id}),
        &other,
        &mut other_sessions,
        &fixture.transport,
    )
    .await
    .unwrap();
    assert!(other_sessions[&id].frozen.is_some());
    assert_eq!(
        other_sessions[&id].effective_messages()[0].content(),
        "preserved session history"
    );
    assert!(fixture.sessions.contains_key(&id));
    crate::host::requests::handle_request(
        "session/close",
        &json!({"sessionId":id}),
        &other,
        &mut other_sessions,
        &fixture.transport,
    )
    .await
    .unwrap();
    fixture.close(&id).await;
}

#[tokio::test]
#[serial]
async fn unloaded_close_and_delete_settle_normally() {
    for delete in [false, true] {
        let mut fixture = Fixture::new().await;
        let id = fixture.id.clone();
        fixture.sessions.clear();
        let method = if delete {
            "session/delete"
        } else {
            "session/close"
        };
        fixture
            .request(method, &json!({"sessionId":id}))
            .await
            .unwrap();
        fixture
            .request(method, &json!({"sessionId":id}))
            .await
            .unwrap();
        assert!(fixture.sessions.is_empty());
        if delete {
            assert!(fixture.bridge.load_meta(&id).await.is_err());
        } else {
            assert!(!fixture
                .cfg
                .session_resources
                .is_session_closing(&id)
                .await
                .unwrap());
            assert_eq!(
                fixture
                    .cfg
                    .session_resources
                    .close_settlement(&id)
                    .await
                    .unwrap(),
                peri_acp_types::session_resources::CloseSettlement::Finished
            );
        }
    }
}

#[tokio::test]
#[serial]
async fn persisted_closing_intent_blocks_restore_until_close_drains() {
    let mut fixture = Fixture::new().await;
    let id = fixture.id.clone();
    fixture
        .cfg
        .session_resources
        .mark_session_closing(&id)
        .await
        .unwrap();
    fixture.sessions.clear();
    for (method, replay) in [
        ("session/resume", json!({"type":"start"})),
        ("session/resume", Value::Null),
        ("session/fork", Value::Null),
    ] {
        let error = fixture
            .request(method, &json!({"replayFrom":replay,"sessionId":id}))
            .await
            .unwrap_err();
        assert!(error.message.contains("close incomplete"));
        assert!(fixture.sessions.is_empty());
    }
    fixture.close(&id).await;
    fixture
        .request(
            "session/resume",
            &json!({"replayFrom":{"type":"start"},"sessionId":id}),
        )
        .await
        .unwrap();
    fixture.assert_restored_history(&id);
    fixture.close(&id).await;
}

#[tokio::test]
#[serial]
async fn dirty_reset_rpc_stays_removed_and_does_not_change_session_facts() {
    let mut fixture = Fixture::new().await;
    let id = fixture.id.clone();
    let binding = binding_state(&fixture.cfg, &id).await;
    let frozen = frozen_state(&fixture.cfg, &id).await;
    let error = fixture
        .request(
            "peri/session_reset_dirty",
            &json!({"target":{"thread_id":id,"generation":1},"accept_risk":true}),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, -32601);
    assert_eq!(binding_state(&fixture.cfg, &id).await, binding);
    assert_eq!(frozen_state(&fixture.cfg, &id).await, frozen);
    fixture.close(&id).await;
}

#[tokio::test]
#[serial]
async fn read_only_store_closes_views_without_mutating_history() {
    let mut fixture = Fixture::new().await;
    let id = fixture.id.clone();
    fixture.close(&id).await;
    let config = fixture.cfg.peri_config.read().clone();
    let resources = Arc::new(
        peri_resources::sessions::SessionResourcesImpl::open_existing_read_only(
            fixture.tmp.path().join("threads.db"),
        )
        .await
        .unwrap(),
    );
    let readonly = crate::host::requests::tests::build_server_config(
        config.clone(),
        LlmProvider::from_config(&config).unwrap(),
        &fixture.tmp,
        resources,
    )
    .await;
    let mut sessions = HashMap::new();
    let history = crate::host::requests::handle_request(
        "peri/session_history",
        &json!({"sessionId":id}),
        &readonly,
        &mut sessions,
        &fixture.transport,
    )
    .await
    .unwrap();
    assert_eq!(history["payloads"].as_array().unwrap().len(), 1);
    // 只读视图的 close 是幂等的本地回收，不写 closing；load/resume/delete 仍需写权限。
    for (method, replay) in [
        ("session/resume", json!({"type":"start"})),
        ("session/resume", Value::Null),
        ("session/delete", Value::Null),
    ] {
        assert!(crate::host::requests::handle_request(
            method,
            &json!({"replayFrom":replay,"sessionId":id}),
            &readonly,
            &mut sessions,
            &fixture.transport
        )
        .await
        .is_err());
        assert!(sessions.is_empty());
    }
    for _ in 0..2 {
        handle_request(
            "session/close",
            &json!({"sessionId":id}),
            &readonly,
            &mut sessions,
            &fixture.transport,
        )
        .await
        .unwrap();
        assert!(sessions.is_empty());
    }
    assert!(!fixture
        .cfg
        .session_resources
        .is_session_closing(&id)
        .await
        .unwrap());
    assert!(fixture.bridge.load_meta(&id).await.is_ok());
}

// 中 3① 回归（会话级端点注册）与本节同模块树：复用上面的 `Fixture`（真实 session/new
// 装配 + 持久 stored 会话，供 `session/resume` 恢复）。
#[path = "requests_session_endpoint_test.rs"]
mod session_endpoint;
