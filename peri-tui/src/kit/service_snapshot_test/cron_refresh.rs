//! Cron 常规采样与失败降级。

use super::*;

#[tokio::test]
#[serial]
async fn test_cron_tasks_collected() {
    reset_snapshot_atoms();

    let tmp = tempfile::tempdir()
        .expect("cron tasks collected: isolated fixture workspace must remain accessible");
    let (client, _queries) = snapshot_client(
        tmp.path()
            .to_str()
            .expect("cron tasks collected: fixture paths and protocol text must be valid UTF-8"),
    )
    .await;
    let src = make_minimal_source(Some(client));
    ACTIVE_SESSION_ID.set("00000000-0000-0000-0000-000000000003".into());

    let mut slow = isolated_refresh();
    let result = super::tick_once(&src, &mut slow).await;
    assert!(result.is_ok());

    let jobs = CRON_JOBS.state().read().clone();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].id, "job-1");

    let snap = SERVICE_SNAPSHOT.state().read().clone();
    assert_eq!(snap.cron_total, 1);
    assert_eq!(snap.cron_enabled, 1);
}

#[tokio::test]
#[serial]
async fn first_cron_read_failure_is_failed_and_other_sources_keep_their_values() {
    reset_snapshot_atoms();
    let tmp = tempfile::tempdir()
        .expect("first cron read failure: isolated fixture workspace must remain accessible");
    let cwd = tmp
        .path()
        .to_str()
        .expect("first cron read failure: fixture paths and protocol text must be valid UTF-8");
    let (client, _cron_requests) = snapshot_client_with_cron(cwd, vec![CronReply::Failed]).await;
    let mut src = make_minimal_source(Some(client));
    src.cwd = cwd.into();
    ACTIVE_SESSION_ID.set("00000000-0000-0000-0000-000000000003".into());
    super::tick_once(&src, &mut isolated_refresh())
        .await
        .expect("first cron read failure: fixture task and request must complete successfully");

    let projection = CRON_PROJECTION.state().read().clone();
    assert_eq!(
        projection.phase,
        crate::kit::atoms::CronProjectionPhase::Failed,
        "首读失败必须是失败，而不是零项"
    );
    assert!(
        projection
            .error
            .as_deref()
            .is_some_and(|error| error.contains("cron/list")),
        "本来源失败必须保留原因: {projection:?}"
    );
    assert_eq!(
        projection.session_id,
        "00000000-0000-0000-0000-000000000003"
    );
    assert_eq!(projection.bridge_reset, BRIDGE_RESET_COUNTER.get());
    assert!(CRON_JOBS.state().read().is_empty());
    // 单项失败只影响该来源。
    assert!(PLUGIN_PROJECTION_ERROR.state().read().is_none());
    assert!(MCP_PROJECTION_ERROR.state().read().is_none());
    assert!(SERVICE_PROJECTION_ERROR.state().read().is_none());
    assert_eq!(HOOK_LIST.state().read().len(), 1);
    assert_eq!(MCP_SERVERS.state().read().len(), 1);
    src.client.expect("fixture client is present").close();
}

#[tokio::test]
#[serial]
async fn cron_failure_after_success_keeps_marked_stale_list() {
    reset_snapshot_atoms();
    let tmp = tempfile::tempdir()
        .expect("cron failure after success: isolated fixture workspace must remain accessible");
    let cwd = tmp
        .path()
        .to_str()
        .expect("cron failure after success: fixture paths and protocol text must be valid UTF-8");
    let (client, _cron_requests) = snapshot_client_with_cron(
        cwd,
        vec![
            CronReply::Ok(json!({"jobs":[{"id":"job-1","expression":"*/5 * * * *","prompt":"daily","enabled":true,"next_fire":null}]})),
            CronReply::Failed,
        ],
    )
    .await;
    let mut src = make_minimal_source(Some(client));
    src.cwd = cwd.into();
    ACTIVE_SESSION_ID.set("00000000-0000-0000-0000-000000000003".into());
    let mut slow = isolated_refresh();
    super::tick_once(&src, &mut slow)
        .await
        .expect("cron failure after success: fixture task and request must complete successfully");
    assert_eq!(
        CRON_PROJECTION.state().read().phase,
        crate::kit::atoms::CronProjectionPhase::Ready
    );
    assert_eq!(CRON_JOBS.state().read()[0].id, "job-1");

    super::tick_once(&src, &mut slow)
        .await
        .expect("cron failure after success: fixture task and request must complete successfully");
    let projection = CRON_PROJECTION.state().read().clone();
    assert_eq!(
        projection.phase,
        crate::kit::atoms::CronProjectionPhase::Stale,
        "同作用域的暂时失败保留上次成功值并标记过期"
    );
    assert!(projection.error.is_some());
    assert_eq!(
        CRON_JOBS.state().read()[0].id,
        "job-1",
        "只读值可保留，但不得被当成新快照"
    );
    src.client.expect("fixture client is present").close();
}

#[tokio::test]
#[serial]
async fn successful_empty_cron_snapshot_is_ready_with_zero_plans() {
    reset_snapshot_atoms();
    let tmp = tempfile::tempdir().expect(
        "successful empty cron snapshot: isolated fixture workspace must remain accessible",
    );
    let cwd = tmp.path().to_str().expect(
        "successful empty cron snapshot: fixture paths and protocol text must be valid UTF-8",
    );
    let (client, _cron_requests) =
        snapshot_client_with_cron(cwd, vec![CronReply::Ok(json!({"jobs":[]}))]).await;
    let mut src = make_minimal_source(Some(client));
    src.cwd = cwd.into();
    ACTIVE_SESSION_ID.set("00000000-0000-0000-0000-000000000003".into());
    super::tick_once(&src, &mut isolated_refresh())
        .await
        .expect(
            "successful empty cron snapshot: fixture task and request must complete successfully",
        );
    assert_eq!(
        CRON_PROJECTION.state().read().phase,
        crate::kit::atoms::CronProjectionPhase::Ready
    );
    assert!(CRON_PROJECTION.state().read().error.is_none());
    assert!(CRON_JOBS.state().read().is_empty());
    src.client.expect("fixture client is present").close();
}
