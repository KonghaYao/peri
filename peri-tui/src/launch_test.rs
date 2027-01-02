use super::AcpTuiClient;
use super::App;

fn isolated_workspace(test_name: &str) -> Option<tempfile::TempDir> {
    let temp = tempfile::tempdir().expect("temp db directory");
    const CHILD_ENV: &str = "PERI_TEST_ACP_ATTACH";
    if std::env::var_os(CHILD_ENV).is_none() {
        // App::try_new reads config and environment when constructing the TUI.
        // Isolate those process-wide inputs, not just its SQLite database.
        let mut command = std::process::Command::new(
            std::env::current_exe().expect("isolated TUI test executable must be available"),
        );
        command
            .args(["--exact", test_name, "--nocapture"])
            .env_clear()
            .env(CHILD_ENV, "1")
            .env("HOME", temp.path())
            .env("TMPDIR", temp.path())
            .current_dir(temp.path());
        #[cfg(windows)]
        for key in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let output = command.output().expect("isolated test process");
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return None;
    }
    // Explicit config redirection also isolates Windows, where dirs
    // resolves the system profile independently of the HOME override.
    crate::config::set_global_config_path(Some(temp.path().join("settings.json")));
    Some(temp)
}

#[tokio::test]
async fn attach_acp_rejects_second_attachment_before_spawning_host() {
    let Some(temp) = isolated_workspace(
        "launch::tests::attach_acp_rejects_second_attachment_before_spawning_host",
    ) else {
        return;
    };
    let db_path = temp.path().join("threads.db");
    let mut app =
        App::try_new(peri_acp_types::session_store::SessionStoreDeployment::local_path(db_path))
            .await
            .expect("app");
    let (client_transport, _server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _notification_tx, _notification_rx) =
        AcpTuiClient::new_interactive(client_transport);
    app.acp_client = Some(client);

    let error = match super::attach_acp(&mut app).await {
        Ok(_) => panic!("duplicate attach unexpectedly succeeded"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("already attached"),
        "unexpected duplicate attachment error: {error}"
    );
}

#[tokio::test]
async fn wizard_defers_injected_host_and_preserves_its_error() {
    let Some(temp) =
        isolated_workspace("launch::tests::wizard_defers_injected_host_and_preserves_its_error")
    else {
        return;
    };
    let opts = super::TuiLaunchOptions {
        permission_mode: Some("default".into()),
        session_store: peri_acp_types::session_store::SessionStoreDeployment::local_path(
            temp.path().join("threads.db"),
        ),
        ..Default::default()
    };
    let factory = async |input: super::HostAssemblyInput,
                         route: Option<super::ModelTransportRoute>| {
        assert!(route.is_none());
        assert_eq!(input.permission_mode.load(), super::PermissionMode::Default);
        assert!(!input.reserved_root_session_id);
        input
            .session_store_shutdown
            .expect("store owner")
            .shutdown()
            .await
            .expect("close test store");
        Err(super::AcpError::new(
            -32000,
            "injected host rejected startup",
        ))
    };
    let (mut app, client) = super::build_app_with_host(&opts, &factory)
        .await
        .expect("wizard startup");
    assert!(client.is_none());
    assert!(app.session_store_shutdown.is_some());

    app.refresh_after_setup(
        serde_json::from_value(serde_json::json!({
            "config": {
                "active_alias": "opus",
                "profiles": {"opus": {"provider": "test", "model": "test-model"}},
                "providers": [{
                    "id": "test", "type": "openai", "apiKey": "test",
                    "baseUrl": "https://provider.invalid/v1",
                    "models": {"opus": "test-model"}
                }]
            }
        }))
        .expect("configured provider fixture"),
    );
    let error = match super::attach_acp_with_host(&mut app, factory).await {
        Ok(_) => panic!("injected host failure must not fall back to a different host"),
        Err(error) => error,
    };
    assert_eq!(
        error
            .downcast_ref::<super::AcpError>()
            .expect("original host error")
            .message,
        "injected host rejected startup"
    );
    assert!(app.acp_client.is_none() && app.acp_deployment.is_none());
}
