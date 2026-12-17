//! Validate Board admission and the actual session MCP projection.
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use serial_test::serial;

use crate::host::requests::tests::{HomeDirGuard, MockTransport};
use crate::host::AcpServerConfig;
use crate::host::SessionState;

type Transport = Arc<dyn crate::transport::AcpTransport>;

fn write_settings(target: &Path, board_enabled: bool) {
    let betas = if board_enabled {
        r#""coordinator-v1":true"#
    } else {
        ""
    };
    std::fs::create_dir_all(target.join(".peri")).unwrap();
    std::fs::write(
        target.join(".peri/settings.json"),
        format!(
            r#"{{"config":{{"active_alias":"sonnet","providers":[{{"id":"test","type":"openai","apiKey":"key","models":{{"sonnet":"model"}}}}],"betas":{{{betas}}}}}}}"#
        ),
    )
    .unwrap();
}

async fn server_config(tmp: &tempfile::TempDir, startup: String) -> AcpServerConfig {
    let config = crate::host::requests::tests::make_peri_config_with_provider(
        crate::host::requests::tests::make_provider_config("test", "openai", "key", "model"),
    );
    let provider = crate::provider::LlmProvider::from_config(&config).unwrap();
    let mut cfg = crate::host::requests::tests::make_server_config(config, provider, tmp).await;
    cfg.workspace_assembly = Some(crate::host::assemble::WorkspaceAssembly {
        startup_cwd: startup,
        bare: false,
        drive_cron_tick: false,
        mcp_profile: peri_middlewares::mcp::apps::McpCapabilityProfile::disabled(),
        capabilities: Default::default(),
    });
    cfg
}

/// 建生产会话并返回 `(cfg, sessions, sessionId, transport)`。
async fn session_fixture(
    tmp: &tempfile::TempDir,
    board_enabled: bool,
) -> (
    AcpServerConfig,
    HashMap<String, SessionState>,
    String,
    Transport,
) {
    let startup = tmp.path().join("startup");
    let target = tmp.path().join("target");
    std::fs::create_dir(&startup).unwrap();
    std::fs::create_dir(&target).unwrap();
    write_settings(&target, board_enabled);
    let cfg = server_config(tmp, startup.to_string_lossy().into_owned()).await;
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();
    let created = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": target.to_string_lossy()}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("session/new must succeed");
    let id = created["sessionId"].as_str().unwrap().to_string();
    (cfg, sessions, id, transport)
}

#[tokio::test]
#[serial]
async fn board_summary_flag_off_returns_board_disabled() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let (cfg, mut sessions, id, transport) = session_fixture(&tmp, false).await;

    let error = crate::host::requests::handle_request(
        "board/summary",
        &json!({"sessionId": id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect_err("flag off must not expose the board");
    assert_eq!(error.code, -32601);
    assert_eq!(error.message, "board_disabled");
}

#[tokio::test]
#[serial]
async fn board_summary_missing_session_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let cfg = server_config(
        &tmp,
        tmp.path().join("startup").to_string_lossy().into_owned(),
    )
    .await;
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();

    let error = crate::host::requests::handle_request(
        "board/summary",
        &json!({"sessionId": "missing-session"}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect_err("unknown session must be rejected");
    assert_eq!(error.code, -32602);
    assert_eq!(error.message, "session not found");
}

#[tokio::test]
#[serial]
async fn board_summary_uses_session_pool_and_checks_closing() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let (cfg, mut sessions, id, transport) = session_fixture(&tmp, true).await;
    let params = json!({"sessionId":id});
    let result = crate::host::requests::handle_request(
        "board/summary",
        &params,
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("verified coordinator session reads embedded Board");
    assert_eq!(result["counts"]["total"], 0);
    assert_eq!(result["tasks"], json!([]));
    sessions.get_mut(&id).unwrap().closing = true;
    let err = crate::host::requests::handle_request(
        "board/reply",
        &params,
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect_err("must reject writes to closing sessions");
    assert_eq!(err.message, "session is closing");
}
