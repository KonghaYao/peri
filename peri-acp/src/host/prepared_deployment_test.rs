//! Deployment source restrictions across a frozen session restore.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use serial_test::serial;
use tempfile::TempDir;

use super::{
    canonical_workspace_dir, host_with_plugin_face, poison_plugin_manifest, seed_enabled_plugin,
    write_plugin_manifest, PreparedHomeGuard, PreparedSessionInputs,
};
use crate::host::{assemble, requests, workspace};

#[tokio::test]
#[serial]
async fn deployment_plugin_absence_stays_closed_across_restore() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let _home = PreparedHomeGuard::set(&home);
    let plugin_dir = seed_enabled_plugin(&home);
    let cwd = canonical_workspace_dir(&tmp, "workspace");
    let mut host = host_with_plugin_face(&tmp, &cwd, false).await;

    let open = PreparedSessionInputs::prepare_new(&host, &cwd).unwrap();
    assert!(open.plugins().data.is_some());
    poison_plugin_manifest(&plugin_dir);

    host.workspace_assembly
        .as_mut()
        .unwrap()
        .capabilities
        .plugins = false;
    let closed = PreparedSessionInputs::prepare_new(&host, &cwd).unwrap();
    let restore_on_restricted_host = PreparedSessionInputs::prepare_restore(
        &host,
        &cwd,
        open.frozen_encoded.as_deref().unwrap(),
    )
    .unwrap();
    for inputs in [closed.plugins(), restore_on_restricted_host.plugins()] {
        assert!(inputs.data.is_none());
        assert!(inputs.skill_roots.is_empty());
        assert!(
            !inputs.discovery_failed,
            "closed deployment must not discover plugins"
        );
    }

    host.workspace_assembly
        .as_mut()
        .unwrap()
        .capabilities
        .plugins = true;
    let restored = PreparedSessionInputs::prepare_restore(
        &host,
        &cwd,
        closed.frozen_encoded.as_deref().unwrap(),
    )
    .unwrap();
    assert!(restored.plugins().data.is_none());
    assert!(
        !restored.plugins().discovery_failed,
        "frozen closure must prevent discovery"
    );
    assert!(restored
        .frozen
        .as_ref()
        .unwrap()
        .meta_harness()
        .disabled_middlewares
        .contains(peri_middlewares::assembly::PLUGIN_FACE_CLOSED_KEY));
}

#[tokio::test]
#[serial]
async fn restored_deployment_source_limits_keep_plugin_hooks_and_builtin_mcp() {
    use peri_acp_types::mcp_control::{McpControlRequest, McpRegistrationConfig};

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let _home = PreparedHomeGuard::set(&home);
    let plugin_dir = seed_enabled_plugin(&home);
    write_plugin_manifest(&plugin_dir, "{}");
    let hook =
        r#"{"hooks":{"PostToolUse":[{"hooks":[{"type":"command","command":"echo fixture"}]}]}}"#;
    std::fs::create_dir_all(plugin_dir.join("hooks")).unwrap();
    std::fs::write(plugin_dir.join("hooks/hooks.json"), hook).unwrap();
    let cwd = canonical_workspace_dir(&tmp, "workspace");
    std::fs::create_dir_all(Path::new(&cwd).join(".claude")).unwrap();
    std::fs::write(Path::new(&cwd).join(".claude/settings.json"), hook).unwrap();
    let mut host = host_with_plugin_face(&tmp, &cwd, false).await;
    host.config_source = Arc::new(
        crate::provider::ConfigSource::load_at(
            Path::new(&cwd),
            tmp.path().join("test_config.json"),
        )
        .unwrap(),
    );
    let workspace = host
        .session_resources
        .resolve_workspace(Path::new(&cwd))
        .await
        .unwrap();

    let full = assemble::HostCapabilities::default();
    let restricted = assemble::HostCapabilities {
        stdio_mcp: false,
        settings_hooks: false,
        ..full
    };
    for (original, reopening) in [(restricted, full), (full, restricted)] {
        host.workspace_assembly.as_mut().unwrap().capabilities = original;
        let inputs = PreparedSessionInputs::prepare_new_deferred(&host, &cwd).unwrap();
        let mut sessions = HashMap::new();
        let created = requests::session_lifecycle::new_session_from_prepared(
            &host,
            &workspace,
            inputs,
            &mut sessions,
        )
        .await
        .unwrap();
        let id = created["sessionId"].as_str().unwrap().to_owned();
        let snapshot = host
            .session_resources
            .load_session_snapshot(&id)
            .await
            .unwrap();
        let persisted = match snapshot.frozen {
            peri_acp_types::session_resources::FrozenState::Present(bytes) => bytes.into_string(),
            other => panic!("expected a persisted frozen snapshot: {other:?}"),
        };
        let original_env = sessions.remove(&id).unwrap().environment.unwrap();
        assert!(!original_env.cfg.plugin_hooks_only.is_empty());
        assert_eq!(
            original_env
                .cfg
                .hook_groups
                .iter()
                .flatten()
                .any(|hook| hook.plugin_name == "project-settings.json"),
            original.settings_hooks
        );
        assert!(original_env.shutdown().await);

        host.workspace_assembly.as_mut().unwrap().capabilities = reopening;
        let prepared = PreparedSessionInputs::prepare_restore(&host, &cwd, &persisted).unwrap();
        let env = workspace::SessionEnvironment::assemble_prepared(&host, &prepared, &id)
            .await
            .unwrap()
            .unwrap();
        assert!(!env.cfg.plugin_hooks_only.is_empty());
        assert_eq!(
            env.cfg.hook_groups.iter().flatten().count(),
            env.cfg.plugin_hooks_only.len()
        );
        assert!(env.mcp_control_enabled);

        env.activate();
        env.read_meta_docs(&Default::default()).await.unwrap();
        let pool = env.cfg.mcp_pool.as_ref().unwrap();
        assert!(
            matches!(
                pool.builtin_workspace_state(),
                peri_acp_types::ports::McpBuiltinWorkspaceState::Connected
            ),
            "pool snapshot: {}",
            pool.snapshot()
        );
        let rejected = pool
            .clone()
            .control_mcp(McpControlRequest::Register {
                session_id: id.to_owned(),
                server_name: "stdio-blocked-fixture".to_owned(),
                config: McpRegistrationConfig::Stdio {
                    command: "must-not-be-launched".to_owned(),
                    args: Vec::new(),
                    env: HashMap::new(),
                },
            })
            .await
            .expect_err("restored source limit must reject stdio registration");
        assert_eq!(rejected.kind, "unsupported");
        assert!(env.shutdown().await);
    }
}

#[tokio::test]
#[serial]
async fn restored_deployment_builtin_policy_can_only_narrow_a_persisted_session() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let _home = PreparedHomeGuard::set(&home);
    let cwd = canonical_workspace_dir(&tmp, "workspace");
    let mut host = host_with_plugin_face(&tmp, &cwd, false).await;
    let workspace = host
        .session_resources
        .resolve_workspace(Path::new(&cwd))
        .await
        .unwrap();
    let full = assemble::HostCapabilities::default();
    let restricted = assemble::HostCapabilities {
        builtin_mcp: false,
        cron: false,
        plugins: false,
        settings_hooks: false,
        stdio_mcp: false,
        closed_builtin: &[],
    };
    let no_cron = assemble::HostCapabilities {
        closed_builtin: &["cron"],
        ..full
    };
    let no_monitor = assemble::HostCapabilities {
        closed_builtin: &["monitor"],
        ..full
    };
    for (original, reopening, workspace_enabled) in [
        (restricted, full, false),
        (full, restricted, false),
        (no_cron, no_monitor, true),
        (no_monitor, no_cron, true),
    ] {
        host.workspace_assembly.as_mut().unwrap().capabilities = original;
        let inputs = PreparedSessionInputs::prepare_new_deferred(&host, &cwd).unwrap();
        let mut sessions = HashMap::new();
        let created = requests::session_lifecycle::new_session_from_prepared(
            &host,
            &workspace,
            inputs,
            &mut sessions,
        )
        .await
        .unwrap();
        let id = created["sessionId"].as_str().unwrap().to_owned();
        let snapshot = host
            .session_resources
            .load_session_snapshot(&id)
            .await
            .unwrap();
        let persisted = match snapshot.frozen {
            peri_acp_types::session_resources::FrozenState::Present(bytes) => bytes.into_string(),
            other => panic!("expected a persisted frozen snapshot: {other:?}"),
        };
        let original_env = sessions.remove(&id).unwrap().environment.unwrap();
        assert_eq!(
            original_env.builtin_closed().contains("workspace"),
            !original.builtin_mcp
        );
        assert_eq!(
            original_env.cfg.cron_scheduler.is_some(),
            original.cron && !original.closed_builtin.contains(&"cron")
        );
        assert!(original_env.shutdown().await);

        host.workspace_assembly.as_mut().unwrap().capabilities = reopening;
        let prepared = PreparedSessionInputs::prepare_restore(&host, &cwd, &persisted).unwrap();
        assert_eq!(prepared.frozen_encoded.as_deref(), Some(persisted.as_str()));
        let disabled = &prepared
            .frozen
            .as_ref()
            .unwrap()
            .meta_harness()
            .disabled_middlewares;
        for name in ["cron", "monitor", "board"] {
            assert!(disabled.contains(name), "missing frozen closure {name}");
        }
        let env = workspace::SessionEnvironment::assemble_prepared(&host, &prepared, &id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            env.builtin_closed().contains("workspace"),
            !workspace_enabled
        );
        assert!(env.builtin_closed().contains("monitor"));
        assert!(env.builtin_closed().contains("cron"));
        assert!(env.cfg.cron_scheduler.is_none());
        assert!(env.shutdown().await);
    }
}

#[tokio::test]
#[serial]
async fn coordinator_restore_and_fork_never_downgrade_to_an_ordinary_lead() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let _home = PreparedHomeGuard::set(&home);
    let cwd = canonical_workspace_dir(&tmp, "workspace");
    let mut host = host_with_plugin_face(&tmp, &cwd, false).await;
    let settings = Path::new(&cwd).join(".peri");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(
        settings.join("settings.json"),
        r#"{"config":{"betas":{"coordinator-v1":true}}}"#,
    )
    .unwrap();
    host.config_source = Arc::new(
        crate::provider::ConfigSource::load_at(
            Path::new(&cwd),
            tmp.path().join("empty-global.json"),
        )
        .unwrap(),
    );

    // With no project binding or with a remote transport, even an enabled flag
    // must not publish a local Board or take away the ordinary Todo path.
    let prepare = |has_root: bool, remote: bool| {
        let mut prepared = PreparedSessionInputs::prepare_new_deferred(&host, &cwd).unwrap();
        if has_root {
            prepared.workspace_root = Some(Path::new(&cwd).to_owned());
        }
        if remote {
            prepared.session_mcp_servers.insert(
                "workspace".to_owned(),
                serde_json::from_value(
                    serde_json::json!({"url":"https://workspace.example.test/mcp"}),
                )
                .unwrap(),
            );
        }
        prepared
            .build_frozen_after_activation(&host, HashMap::new(), &[], &Default::default())
            .unwrap();
        prepared
    };
    for inputs in [prepare(false, false), prepare(true, true)] {
        let frozen = inputs.frozen.as_ref().unwrap();
        assert!(!crate::session::coordinator_beta_enabled(frozen));
        assert!(!frozen
            .meta_harness()
            .disabled_middlewares
            .contains("TodoMiddleware"));
    }
    let board = prepare(true, false).frozen_encoded.unwrap();
    let mut raw: serde_json::Value = serde_json::from_str(&board).unwrap();
    raw["data"]
        .as_object_mut()
        .unwrap()
        .remove("board_protocol");
    let legacy = raw.to_string();
    let active = PreparedSessionInputs::prepare_restore(&host, &cwd, &board).unwrap();
    assert!(crate::session::coordinator_beta_enabled(
        active.frozen.as_ref().unwrap()
    ));
    let provisional = "no-consumer";
    host.session_manager.ensure_session(provisional, &cwd);
    let error =
        workspace::attach_consumers(&host, provisional, None, active.frozen.as_ref().unwrap())
            .await
            .unwrap_err();
    assert!(error.message.contains("Board consumer"));
    assert!(host
        .session_manager
        .coordinator_mode_for(provisional)
        .is_none());

    for (snapshot, closed_builtin, stdio) in [
        (&legacy, &[][..], true),
        (&board, &[][..], false),
        (&board, &["workspace"][..], true),
    ] {
        host.workspace_assembly
            .as_mut()
            .unwrap()
            .capabilities
            .stdio_mcp = stdio;
        host.workspace_assembly
            .as_mut()
            .unwrap()
            .capabilities
            .closed_builtin = closed_builtin;
        for result in [
            PreparedSessionInputs::prepare_restore(&host, &cwd, snapshot),
            PreparedSessionInputs::prepare_fork(&host, &cwd, snapshot),
        ] {
            let err = result
                .err()
                .expect("unavailable Coordinator cannot execute");
            assert_eq!(
                err.data,
                Some(serde_json::json!({"reason":"view_only","kind":"unavailable"}))
            );
        }
    }
}
