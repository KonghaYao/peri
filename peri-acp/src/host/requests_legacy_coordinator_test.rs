//! Legacy sessions cannot acquire Board when the current project enables Coordinator.
use super::*;

/// 无冻结快照的旧会话在当前配置开启 `coordinator-v1` 时仍按普通会话接纳：
/// 冻结值关闭 Coordinator/Board，bootstrap 不注入 Board，发布不激活 Coordinator。
#[tokio::test]
#[serial]
async fn legacy_absent_adoption_stays_ordinary_when_coordinator_v1_enabled() {
    use peri_acp_types::beta_flags::{BetaFlagOrigin, BetaFlagValue, COORDINATOR_V1};
    use peri_config::betas::HISTORY_WINDOW_V1;

    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let startup = tmp.path().join("startup");
    let cwd = std::fs::canonicalize(tmp.path())
        .unwrap()
        .join("legacy-ordinary");
    std::fs::create_dir(&startup).unwrap();
    std::fs::create_dir_all(cwd.join(".peri")).unwrap();
    std::fs::write(
        cwd.join(".peri/settings.json"),
        r#"{"config":{"betas":{"coordinator-v1":true,"history-window-v1":true}}}"#,
    )
    .unwrap();
    let config = crate::host::requests::tests::make_peri_config_with_provider(
        crate::host::requests::tests::make_provider_config("test", "openai", "test", "model"),
    );
    let (mut cfg, bridge) = crate::host::requests::tests::make_server_config_with_bridge(
        config.clone(),
        LlmProvider::from_config(&config).unwrap(),
        &tmp,
    )
    .await;
    crate::provider::save_to(&config, cfg.config_source.global_path()).unwrap();
    cfg.workspace_assembly = Some(crate::host::assemble::WorkspaceAssembly {
        startup_cwd: startup.to_str().unwrap().to_owned(),
        bare: false,
        drive_cron_tick: false,
        mcp_profile: peri_middlewares::mcp::apps::McpCapabilityProfile::disabled(),
        capabilities: Default::default(),
    });
    let id = old_thread(&bridge, &cwd).await;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();
    crate::host::requests::handle_request(
        "session/resume",
        &json!({"replayFrom":{"type":"start"},"sessionId":id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("legacy 无冻结快照会话必须可按普通会话恢复");

    let live = sessions[&id].frozen.clone().expect("接纳必须发布冻结输入");
    assert!(!crate::session::coordinator_beta_enabled(&live));
    let flags = &live.v2_frozen().beta_flags;
    assert_eq!(
        flags.value(COORDINATOR_V1),
        Some(BetaFlagValue {
            enabled: false,
            origin: BetaFlagOrigin::Workspace,
        }),
        "旧会话必须显式冻结 coordinator-v1 关闭，并保留原来源层"
    );
    assert_eq!(
        flags.value(HISTORY_WINDOW_V1),
        Some(BetaFlagValue {
            enabled: true,
            origin: BetaFlagOrigin::Workspace,
        }),
        "其它 beta flag 及其来源层必须原样保留"
    );
    let disabled = &live.meta_harness().disabled_middlewares;
    assert!(disabled.contains("board"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(!disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(!disabled.contains("SubAgentMiddleware"), "{disabled:?}");

    let persisted = bridge.load_frozen_snapshot(&id).await.unwrap().unwrap();
    let raw: serde_json::Value = serde_json::from_str(&persisted).unwrap();
    assert!(
        raw["data"].get("board_protocol").is_none(),
        "flag 关闭时不得冻结 Board 协议绑定"
    );
    let decoded = crate::session::frozen_snapshot::decode_frozen_snapshot(&persisted).unwrap();
    assert!(!crate::session::coordinator_beta_enabled(&decoded));

    let environment = sessions[&id]
        .environment
        .as_ref()
        .expect("非 bare 本地 workspace 必须建立 bootstrap 环境");
    assert!(
        environment.board_input().is_none(),
        "bootstrap 不得注入 Board 根"
    );
    assert!(!environment.builtin_closed().contains("board"));
    assert!(!environment.builtin_closed().contains("workspace"));

    let mode = cfg
        .session_manager
        .coordinator_mode_for(&id)
        .expect("会话发布必须登记 CoordinatorMode");
    assert!(!mode.is_active(), "普通会话不得激活 Coordinator");
    assert!(!mode.beta_enabled());

    crate::host::requests::handle_request(
        "session/close",
        &json!({"sessionId":id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    assert!(!sessions.contains_key(&id));
}
