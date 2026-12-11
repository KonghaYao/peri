//! `session/load` finish path 重发 Coordinator 模式。
//!
//! TUI 在会话边界清空 footer 开关；宿主仍激活时必须在 load 响应阶段补发当前值。
//! 本用例直接覆盖生产 `handle_load_shared` 共用的 `finish_load_response`。

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use peri_acp_types::PeriCaps;
use serde_json::{json, Value};

use crate::host::connection::ConnectionFacts;
use crate::provider::{LlmProvider, PeriConfig, ProviderConfig, ProviderModels};
use crate::transport::types::{AcpError, IncomingMessage, RequestId};
use crate::transport::AcpTransport;

#[derive(Default)]
struct RecordingTransport {
    notifications: Mutex<Vec<(String, Value)>>,
}

impl RecordingTransport {
    fn notifications(&self) -> Vec<(String, Value)> {
        self.notifications.lock().unwrap().clone()
    }
}

#[async_trait]
impl AcpTransport for RecordingTransport {
    async fn send_request(&self, _method: &str, _params: Value) -> Result<Value, AcpError> {
        Ok(json!({}))
    }
    async fn send_notification(&self, method: &str, params: Value) -> Result<(), AcpError> {
        self.notifications
            .lock()
            .unwrap()
            .push((method.to_string(), params));
        Ok(())
    }
    async fn recv(&self) -> Option<IncomingMessage> {
        None
    }
    async fn send_response(
        &self,
        _id: RequestId,
        _result: Result<Value, AcpError>,
    ) -> Result<(), AcpError> {
        Ok(())
    }
}

async fn config(tmp: &tempfile::TempDir) -> crate::host::AcpServerConfig {
    let provider_config = ProviderConfig {
        id: "a".into(),
        provider_type: "openai".into(),
        api_key: "unused-test-key".into(),
        models: ProviderModels {
            sonnet: "gpt-4o".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut peri_config = PeriConfig::default();
    peri_config.config.active_alias = "sonnet".into();
    peri_config.config.providers = vec![provider_config];
    let provider = LlmProvider::from_config(&peri_config).unwrap();
    let resources =
        peri_agent::resources::open_session_resources_with(Some(tmp.path().join("threads.db")))
            .await
            .unwrap();
    crate::host::requests::tests::build_server_config(peri_config, provider, tmp, resources).await
}

fn coordinator_events(notifications: &[(String, Value)]) -> Vec<Value> {
    notifications
        .iter()
        .filter(|(method, _)| method == "peri/agent_event")
        .filter_map(|(_, params)| {
            params
                .get("event_json")
                .and_then(Value::as_str)
                .and_then(|json| serde_json::from_str::<Value>(json).ok())
        })
        .filter(|event| event.get("type").and_then(Value::as_str) == Some("coordinator_mode"))
        .collect()
}

#[tokio::test]
async fn load_finish_reenotifies_active_coordinator_mode() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = config(&tmp).await;
    let session_id = "coordinator-attach";
    cfg.session_manager
        .ensure_session(session_id, tmp.path().to_str().unwrap());
    let mode = cfg
        .session_manager
        .coordinator_mode_for(session_id)
        .expect("ensure_session 必须登记模式");
    mode.set_beta_enabled(true);
    mode.set_active(true);

    let recorder = Arc::new(RecordingTransport::default());
    let transport: Arc<dyn AcpTransport> = recorder.clone();
    super::finish_load_response(
        &cfg,
        &transport,
        session_id,
        None,
        &ConnectionFacts::unnegotiated(),
        &crate::dispatch::LoadGeneration::generate(),
        None,
    )
    .await
    .expect("finish_load_response");

    let events = coordinator_events(&recorder.notifications());
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(
        events[0],
        json!({"type": "coordinator_mode", "value": {"active": true}}),
        "load 回到宿主仍激活的会话时，TUI footer 必须被重新告知"
    );
}

#[tokio::test]
async fn load_finish_reenotifies_inactive_mode_as_false() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = config(&tmp).await;
    let session_id = "coordinator-attach-inactive";
    cfg.session_manager
        .ensure_session(session_id, tmp.path().to_str().unwrap());

    let recorder = Arc::new(RecordingTransport::default());
    let transport: Arc<dyn AcpTransport> = recorder.clone();
    super::finish_load_response(
        &cfg,
        &transport,
        session_id,
        None,
        &ConnectionFacts::unnegotiated(),
        &crate::dispatch::LoadGeneration::generate(),
        None,
    )
    .await
    .expect("finish_load_response");

    let events = coordinator_events(&recorder.notifications());
    assert_eq!(
        events,
        vec![json!({"type": "coordinator_mode", "value": {"active": false}})],
        "inactive 也应以权威值对齐 TUI，而不是让它停留在旧状态"
    );
}

#[tokio::test]
async fn load_finish_respects_agent_event_cap() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = config(&tmp).await;
    let session_id = "coordinator-attach-no-cap";
    cfg.session_manager
        .ensure_session(session_id, tmp.path().to_str().unwrap());
    cfg.session_manager.caps_registry().insert(
        session_id.to_string(),
        PeriCaps {
            agent_event: false,
            ..PeriCaps::default()
        },
    );
    cfg.session_manager
        .coordinator_mode_for(session_id)
        .expect("ensure_session 必须登记模式")
        .set_active(true);

    let recorder = Arc::new(RecordingTransport::default());
    let transport: Arc<dyn AcpTransport> = recorder.clone();
    super::finish_load_response(
        &cfg,
        &transport,
        session_id,
        None,
        &ConnectionFacts::unnegotiated(),
        &crate::dispatch::LoadGeneration::generate(),
        None,
    )
    .await
    .expect("finish_load_response");

    assert!(
        coordinator_events(&recorder.notifications()).is_empty(),
        "未协商 agent_event 的客户端不接收 CoordinatorMode"
    );
}
