//! 会话投影与历史查询。

use super::*;

#[tokio::test]
#[serial]
async fn project_history_uses_host_scope_and_actual_execution_path() {
    reset_snapshot_atoms();
    let tmp = tempfile::tempdir().expect("project history uses host scope and actual execution path: isolated fixture workspace must remain accessible");
    let cwd = tmp.path().to_str().expect("project history uses host scope and actual execution path: fixture paths and protocol text must be valid UTF-8");
    let (client, mut queries) = snapshot_client(cwd).await;
    let mut src = make_minimal_source(Some(client));
    src.cwd = cwd.into();
    let mut slow = isolated_refresh();
    super::tick_once(&src, &mut slow).await.expect("project history uses host scope and actual execution path: fixture task and request must complete successfully");
    assert_eq!(*THREAD_LIST_ERROR.state().read(), None);
    let project_query = tokio::time::timeout(Duration::from_secs(3), queries.recv())
        .await
        .expect("project scope query must be sent")
        .expect("project history uses host scope and actual execution path: fixture task and request must complete successfully");
    assert_eq!(
        project_query["_meta"]["peri.sessionWorkspaceV1"]["scope"]["kind"],
        "project"
    );
    let threads = THREAD_LIST.state().read().clone();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].cwd, cwd);
    assert_eq!(threads[0].message_count, 3);
    THREAD_BROWSER_SCOPE.set(ThreadBrowserScope::Workspace);
    super::tick_once(&src, &mut slow).await.expect("project history uses host scope and actual execution path: fixture task and request must complete successfully");
    let workspace_query = tokio::time::timeout(Duration::from_secs(3), queries.recv())
        .await
        .expect("workspace scope query must be sent")
        .expect("project history uses host scope and actual execution path: fixture task and request must complete successfully");
    assert_eq!(
        workspace_query["_meta"]["peri.sessionWorkspaceV1"]["scope"]["kind"],
        "workspace"
    );
}

#[tokio::test]
#[serial]
async fn active_execution_directory_invalidates_file_cache_and_updates_title() {
    reset_snapshot_atoms();
    let original = tempfile::tempdir().expect("active execution directory invalidates file cache and updates title: isolated fixture workspace must remain accessible");
    let target = tempfile::tempdir().expect("active execution directory invalidates file cache and updates title: isolated fixture workspace must remain accessible");
    std::fs::write(original.path().join("original.rs"), "old").expect("active execution directory invalidates file cache and updates title: isolated fixture workspace must remain accessible");
    std::fs::write(target.path().join("target.rs"), "new").expect("active execution directory invalidates file cache and updates title: isolated fixture workspace must remain accessible");
    let (client, _queries) = snapshot_client(target.path().to_str().expect("active execution directory invalidates file cache and updates title: fixture paths and protocol text must be valid UTF-8")).await;
    let mut src = make_minimal_source(Some(client));
    src.cwd = original.path().to_str().expect("active execution directory invalidates file cache and updates title: fixture paths and protocol text must be valid UTF-8").into();
    let mut slow = isolated_refresh();
    super::tick_once(&src, &mut slow).await.expect("active execution directory invalidates file cache and updates title: fixture task and request must complete successfully");
    assert_eq!(*FILE_LIST.state().read(), vec!["original.rs"]);
    ACTIVE_EXECUTION_CWD.set(Some(target.path().to_str().expect("active execution directory invalidates file cache and updates title: fixture paths and protocol text must be valid UTF-8").into()));
    ACTIVE_SESSION_ID.set("00000000-0000-0000-0000-000000000003".into());
    super::tick_once(&src, &mut slow).await.expect("active execution directory invalidates file cache and updates title: fixture task and request must complete successfully");
    assert_eq!(*FILE_LIST.state().read(), vec!["target.rs"]);
    assert_eq!(
        SERVICE_SNAPSHOT.state().read().cwd,
        target.path().to_str().expect("active execution directory invalidates file cache and updates title: fixture paths and protocol text must be valid UTF-8")
    );
    assert_eq!(*CURRENT_SESSION_TITLE.state().read(), "Session title");
    assert_eq!(
        SERVICE_SNAPSHOT.state().read().permission_mode,
        "accept-edit"
    );
    assert_eq!(
        SERVICE_SNAPSHOT.state().read().model_alias,
        "workspace-model"
    );
    assert_eq!(HOOK_LIST.state().read()[0].plugin_name, "target-hooks");
    assert_eq!(MCP_SERVERS.state().read()[0].name, "target-mcp");
    ACTIVE_EXECUTION_CWD.set(None);
    ACTIVE_SESSION_ID.set(String::new());
}

#[tokio::test]
#[serial]
async fn closing_session_clears_session_projection_on_next_commit() {
    reset_snapshot_atoms();
    let directory = tempfile::tempdir().expect("closing session clears session projection on next commit: isolated fixture workspace must remain accessible");
    let (client, _queries) = snapshot_client(directory.path().to_str().expect("closing session clears session projection on next commit: fixture paths and protocol text must be valid UTF-8")).await;
    let mut source = make_minimal_source(Some(client));
    source.cwd = directory.path().to_str().expect("closing session clears session projection on next commit: fixture paths and protocol text must be valid UTF-8").into();
    let mut refresh = isolated_refresh();
    ACTIVE_SESSION_ID.set("00000000-0000-0000-0000-000000000003".into());
    super::tick_once(&source, &mut refresh).await.expect("closing session clears session projection on next commit: fixture task and request must complete successfully");
    assert_eq!(*CURRENT_SESSION_TITLE.state().read(), "Session title");
    assert!(!CRON_JOBS.state().read().is_empty());
    ACTIVE_SESSION_ID.set(String::new());
    super::tick_once(&source, &mut refresh).await.expect("closing session clears session projection on next commit: fixture task and request must complete successfully");
    assert!(CURRENT_SESSION_TITLE.state().read().is_empty());
    assert!(HOOK_LIST.state().read().is_empty());
    assert!(PLUGIN_LIST.state().read().is_empty());
    assert!(MCP_SERVERS.state().read().is_empty());
    assert!(CRON_JOBS.state().read().is_empty());
    let snapshot = SERVICE_SNAPSHOT.state().read().clone();
    assert_eq!(snapshot.cron_total, 0);
    assert_eq!(snapshot.cron_enabled, 0);
    assert_eq!(snapshot.mcp.init_phase, McpInitPhase::Failed);
    assert_eq!(snapshot.model_alias, "");
    assert_eq!(snapshot.permission_mode, "default");
    assert_eq!(snapshot.effort, "xhigh");
}

#[tokio::test]
#[serial]
async fn missing_workspace_capability_is_visible_as_query_error() {
    reset_snapshot_atoms();
    let (transport, _server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    let src = make_minimal_source(Some(client));
    super::tick_once(&src, &mut isolated_refresh()).await.expect("missing workspace capability is visible as query error: fixture task and request must complete successfully");
    assert!(
        THREAD_LIST_ERROR
            .state()
            .read()
            .clone()
            .expect("missing workspace capability is visible as query error: the fixture storage and layout must support the requested operation")
            .contains("does not support")
    );
    assert!(THREAD_LIST.state().read().is_empty());
}
