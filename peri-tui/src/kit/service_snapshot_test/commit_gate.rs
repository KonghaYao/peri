//! 单次采样提交与无会话启动投影。

use super::*;

#[tokio::test]
#[serial]
async fn test_tick_once_writes_atoms() {
    // 先 init atoms（避免 SERVICE_SNAPSHOT.get() 返回 None）
    reset_snapshot_atoms();

    let src = make_minimal_source(None);
    let mut slow = isolated_refresh();
    let result = super::tick_once(&src, &mut slow).await;
    assert!(result.is_ok(), "tick_once should succeed");

    let snap = SERVICE_SNAPSHOT.state().read().clone();
    assert_eq!(snap.cwd, ".");
    assert_eq!(snap.cron_total, 0);
    assert_eq!(snap.cron_enabled, 0);
    assert_eq!(snap.mcp.total, 0);
    assert_eq!(snap.mcp.connected, 0);
    assert_eq!(snap.mcp.init_phase, McpInitPhase::Failed);
    assert!(SERVICE_PROJECTION_ERROR.state().read().is_some());
}

#[tokio::test]
#[serial]
async fn test_tick_once_empty_thread_list() {
    reset_snapshot_atoms();

    let src = make_minimal_source(None);
    // ACP 项目列表为空时不生成会话行
    let mut slow = isolated_refresh();
    let result = super::tick_once(&src, &mut slow).await;
    assert!(result.is_ok());

    let threads = THREAD_LIST.state().read().clone();
    assert!(threads.is_empty());
}

#[tokio::test]
#[serial]
async fn no_session_projection_preserves_only_labeled_startup_plugins_and_hooks() {
    reset_snapshot_atoms();
    let mut source = make_minimal_source(None);
    source.hooks.push(HookSummary {
        plugin_name: "startup-only".into(),
        ..Default::default()
    });
    super::tick_once(&source, &mut isolated_refresh()).await.expect("no session projection preserves only labeled startup plugins and hooks: fixture task and request must complete successfully");
    assert_eq!(HOOK_LIST.state().read()[0].plugin_name, "startup-only");
    assert!(CRON_JOBS.state().read().is_empty());
    assert!(MCP_SERVERS.state().read().is_empty());
    assert_eq!(
        SERVICE_PROJECTION_ERROR.state().read().as_deref(),
        Some(crate::i18n::tr("service-projection-startup").as_str())
    );
    ACTIVE_SESSION_ID.set("session-without-client".into());
    super::tick_once(&source, &mut isolated_refresh()).await.expect("no session projection preserves only labeled startup plugins and hooks: fixture task and request must complete successfully");
    assert!(HOOK_LIST.state().read().is_empty());
    assert!(PLUGIN_LIST.state().read().is_empty());
    assert_eq!(
        SERVICE_PROJECTION_ERROR.state().read().as_deref(),
        Some(crate::i18n::tr("service-projection-no-client").as_str())
    );
}
