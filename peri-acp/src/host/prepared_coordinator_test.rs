//! Legacy sessions cannot acquire Board when the current project enables Coordinator.
use super::*;

/// 无冻结快照的旧会话准备强制关闭 `coordinator-v1`（冻结与 bootstrap 同源），
/// 同一配置下的新会话仍按当前开关启用 Coordinator/Board。
#[tokio::test]
#[serial]
async fn legacy_prepare_stays_ordinary_while_new_session_keeps_coordinator() {
    use peri_acp_types::beta_flags::{BetaFlagOrigin, BetaFlagValue, BetaFlags, COORDINATOR_V1};
    use peri_config::betas::HISTORY_WINDOW_V1;

    let tmp = TempDir::new().unwrap();
    let startup = tmp.path().join("startup");
    let cwd = canonical_workspace_dir(&tmp, "workspace");
    std::fs::create_dir(&startup).unwrap();
    std::fs::create_dir_all(Path::new(&cwd).join(".peri")).unwrap();
    std::fs::write(
        Path::new(&cwd).join(".peri/settings.json"),
        r#"{"config":{"active_alias":"sonnet","providers":[{"id":"test","type":"openai","apiKey":"key","models":{"sonnet":"model"}}],"betas":{"coordinator-v1":true,"history-window-v1":true}}}"#,
    )
    .unwrap();
    let host = prepared_test_host(
        &tmp,
        Some(WorkspaceAssembly {
            startup_cwd: startup.to_string_lossy().into_owned(),
            bare: false,
            drive_cron_tick: false,
            mcp_profile: peri_middlewares::mcp::apps::McpCapabilityProfile::disabled(),
            capabilities: Default::default(),
        }),
    )
    .await;

    let expected_flags = BetaFlags::from_values([
        (
            COORDINATOR_V1.to_owned(),
            BetaFlagValue {
                enabled: false,
                origin: BetaFlagOrigin::Workspace,
            },
        ),
        (
            HISTORY_WINDOW_V1.to_owned(),
            BetaFlagValue {
                enabled: true,
                origin: BetaFlagOrigin::Workspace,
            },
        ),
    ]);

    let mut legacy = PreparedSessionInputs::prepare_legacy_deferred(&host, &cwd, &cwd).unwrap();
    legacy.workspace_root = Some(PathBuf::from(&cwd));
    assert_eq!(legacy.configuration.beta_flags(), expected_flags);

    let environment = crate::host::workspace::SessionEnvironment::assemble_prepared_without_frozen(
        &host,
        &legacy,
        "legacy-coordinator",
    )
    .await
    .unwrap()
    .expect("本地 workspace 装配必须建立 bootstrap 环境");
    assert!(
        environment.board_input().is_none(),
        "旧会话 bootstrap 不得注入 Board 根"
    );
    assert!(!environment.builtin_closed().contains("board"));
    assert!(!environment.builtin_closed().contains("workspace"));
    assert!(environment.shutdown().await);

    legacy
        .build_frozen_after_activation(&host, HashMap::new(), &[], &Default::default())
        .unwrap();
    let frozen = legacy.frozen.as_ref().unwrap();
    assert!(!crate::session::coordinator_beta_enabled(frozen));
    assert_eq!(frozen.v2_frozen().beta_flags, expected_flags);
    let disabled = &frozen.meta_harness().disabled_middlewares;
    assert!(disabled.contains("board"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(!disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(!disabled.contains("SubAgentMiddleware"), "{disabled:?}");
    let encoded = legacy.frozen_encoded.as_deref().unwrap();
    let raw: serde_json::Value = serde_json::from_str(encoded).unwrap();
    assert!(
        raw["data"].get("board_protocol").is_none(),
        "关闭的 flag 不得冻结 Board 协议"
    );
    let decoded = frozen_snapshot::decode_frozen_snapshot(encoded).unwrap();
    assert!(!crate::session::coordinator_beta_enabled(&decoded));
    assert_eq!(decoded.v2_frozen().beta_flags, expected_flags);

    let mut fresh = PreparedSessionInputs::prepare_new_deferred(&host, &cwd).unwrap();
    fresh.workspace_root = Some(PathBuf::from(&cwd));
    fresh
        .build_frozen_after_activation(&host, HashMap::new(), &[], &Default::default())
        .unwrap();
    let fresh_frozen = fresh.frozen.as_ref().unwrap();
    assert!(
        crate::session::coordinator_beta_enabled(fresh_frozen),
        "新会话必须仍按当前 coordinator-v1 开关启用"
    );
    assert!(fresh_frozen
        .v2_frozen()
        .beta_flags
        .is_enabled(COORDINATOR_V1));
    assert!(fresh_frozen
        .v2_frozen()
        .beta_flags
        .is_enabled(HISTORY_WINDOW_V1));
    assert!(!fresh_frozen
        .meta_harness()
        .disabled_middlewares
        .contains("board"));
    assert!(fresh_frozen
        .meta_harness()
        .disabled_middlewares
        .contains("TodoMiddleware"));
}
