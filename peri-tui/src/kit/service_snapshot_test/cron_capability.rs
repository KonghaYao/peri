//! Cron 能力关闭、按需重读与过期发布门。

use super::*;

/// 能力关闭（`-32601`）是「不可用」，不是读取失败：撤下计划、不提供重试，
/// 同一实例内也不再周期重发 `cron/list`。
///
/// 只读/禁用 Cron 的会话在协议上只通过这一错误码表达能力缺失，因此这里是
/// 「只读会话」的同一映射路径。
#[tokio::test]
#[serial]
async fn cron_capability_off_is_unavailable_and_not_retried_periodically() {
    reset_snapshot_atoms();
    let tmp = tempfile::tempdir()
        .expect("cron capability off: isolated fixture workspace must remain accessible");
    let cwd = tmp
        .path()
        .to_str()
        .expect("cron capability off: fixture paths and protocol text must be valid UTF-8");
    let (client, cron_requests) =
        snapshot_client_with_cron(cwd, vec![CronReply::Unsupported]).await;
    let mut src = make_minimal_source(Some(client));
    src.cwd = cwd.into();
    ACTIVE_SESSION_ID.set("00000000-0000-0000-0000-000000000003".into());
    let mut slow = isolated_refresh();
    super::tick_once(&src, &mut slow)
        .await
        .expect("cron capability off: fixture task and request must complete successfully");

    let projection = CRON_PROJECTION.state().read().clone();
    assert_eq!(
        projection.phase,
        crate::kit::atoms::CronProjectionPhase::Unavailable,
        "能力关闭必须进入不可用，而不是读取失败"
    );
    assert!(projection.error.is_none(), "不可用没有失败原因");
    assert!(CRON_JOBS.state().read().is_empty());
    assert_eq!(
        SERVICE_SNAPSHOT.state().read().cron_total,
        0,
        "不可用不是零项，但也不写旧值"
    );
    assert_eq!(HOOK_LIST.state().read().len(), 1, "其它来源不受影响");
    assert_eq!(MCP_SERVERS.state().read().len(), 1);

    // 同实例的下一轮采样：不再重发 cron/list。
    super::tick_once(&src, &mut slow)
        .await
        .expect("cron capability off: second tick must complete");
    assert_eq!(
        cron_requests.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "能力关闭后不得周期重试"
    );
    assert_eq!(
        CRON_PROJECTION.state().read().phase,
        crate::kit::atoms::CronProjectionPhase::Unavailable
    );
    // 底部状态行只剩「不可用」，没有重试热区。
    let jobs = CRON_JOBS.state().read().clone();
    let rows = crate::kit::bg_task_area::rows::plan_bottom_rows(
        0,
        &projection,
        &jobs,
        "00000000-0000-0000-0000-000000000003",
        BRIDGE_RESET_COUNTER.get(),
        4,
    );
    assert_eq!(
        rows,
        vec![crate::kit::bg_task_area::rows::BottomRow::CronNotice {
            notice: crate::kit::bg_task_area::rows::CronNotice::Unavailable
        }],
        "不可用只陈述不可用，不写成零项"
    );
    let hits = crate::kit::bg_task_click::build_bg_task_line_hits(&rows, &[], &jobs);
    assert!(hits.is_empty(), "不可用不提供重试/定位热区");
    src.client.expect("fixture client is present").close();
}

/// 更晚开始的周期批失败：保留重读的列表，但必须标为过期并报告本次失败。
///
/// 提交门保证更早开始的批次到不了发布：这里第一轮 tick 从重读修订号之后开始，
/// 它的失败是可发布的最新证据；第二轮 tick 在另一重读 bump 前开始、之后返回，
/// 整批被修订门丢弃，不能改写第一轮的结果。
#[tokio::test]
#[serial]
async fn later_periodic_failure_marks_the_reread_view_stale() {
    reset_snapshot_atoms();
    let tmp = tempfile::tempdir()
        .expect("later periodic failure: isolated fixture workspace must remain accessible");
    let cwd = tmp
        .path()
        .to_str()
        .expect("later periodic failure: fixture paths and protocol text must be valid UTF-8");
    let (client, _cron_requests) = snapshot_client_with_cron(
        cwd,
        vec![CronReply::Failed, CronReply::FailedAfterRereadBump],
    )
    .await;
    let mut src = make_minimal_source(Some(client));
    src.cwd = cwd.into();
    let session = "00000000-0000-0000-0000-000000000003";
    ACTIVE_SESSION_ID.set(session.into());
    // 按需重读已经发布成功结果。
    *CRON_JOBS.state().write() = vec![crate::kit::atoms::CronJobSummary {
        id: "job-reread".into(),
        expression: "5 1 * * *".into(),
        enabled: true,
        ..Default::default()
    }];
    let ready = crate::kit::atoms::CronProjection {
        phase: crate::kit::atoms::CronProjectionPhase::Ready,
        error: None,
        session_id: session.into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    };
    CRON_PROJECTION.set(ready);
    // 按需重读先发起并已成功发布；随后的周期 tick 会领取更大的起始序号。
    let reread = super::claim_cron_query_seq();
    super::accept_cron_query_seq(reread);

    // 随后开始的周期 tick 读取失败：保留较新的列表，但本次失败必须可见。
    super::tick_once(&src, &mut isolated_refresh())
        .await
        .expect("later periodic failure: tick must complete");
    let after_failure = CRON_PROJECTION.state().read().clone();
    assert_eq!(
        after_failure.phase,
        crate::kit::atoms::CronProjectionPhase::Stale,
        "能通过修订门的本批失败必须标为过期，不能把失败藏进 Ready"
    );
    assert!(
        after_failure
            .error
            .as_deref()
            .is_some_and(|reason| reason.contains("cron/list")),
        "过期状态必须带本次失败原因：{after_failure:?}"
    );
    assert_eq!(CRON_JOBS.state().read()[0].id, "job-reread");

    // 周期批在另一个重读 bump 之前开始、之后返回：整批身份失效，不能改写结果。
    super::tick_once(&src, &mut isolated_refresh())
        .await
        .expect("later periodic failure: second tick must complete");
    assert_eq!(
        *CRON_PROJECTION.state().read(),
        after_failure,
        "旧修订的周期批必须整批丢弃"
    );
    assert_eq!(CRON_JOBS.state().read()[0].id, "job-reread");
    src.client.expect("fixture client is present").close();
}

/// 旧重读的 `-32601` 晚到：能力否定必须与发布在同一临界区内原子地丢弃。
///
/// 时序：重读发出 `cron/list` 并挂起 → 期间周期批成功发布 Ready(B) → 重读返回
/// `-32601`。发布门拒绝该批次，因此否定事实不得写入、列表不得撤下；下一 tick 仍会
/// 发 `cron/list`，而不是被上一轮迟到结果永久停掉。
#[tokio::test]
#[serial]
async fn late_reread_capability_error_cannot_poison_the_periodic_view() {
    use peri_acp::transport::types::AcpError;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    reset_snapshot_atoms();
    let _cleanup = ClearCapabilityDenial;
    let tmp = tempfile::tempdir()
        .expect("late capability error: isolated fixture workspace must remain accessible");
    let cwd = tmp
        .path()
        .to_str()
        .expect("late capability error: fixture paths and protocol text must be valid UTF-8");
    let session = "00000000-0000-0000-0000-000000000003";
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test(session, false);
    let identity = client
        .stable_session_identity()
        .expect("late capability error: fixture session identity must be stable");
    let cwd = cwd.to_string();
    let fixture_cwd = cwd.clone();
    let cron_requests = Arc::new(AtomicUsize::new(0));
    let counter = cron_requests.clone();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let server_task = tokio::spawn(async move {
        let mut entered_tx = Some(entered_tx);
        let mut release_rx = Some(release_rx);
        let mut round = 0usize;
        while let Some(IncomingMessage::Request { id, method, .. }) = server.recv().await {
            let result = match method.as_str() {
                "initialize" => {
                    json!({"protocolVersion": 2, "capabilities":{"_meta":{"peri.extensions":true, "peri.eventSchema":2, "peri.sessionWorkspaceV1":true}}})
                }
                "peri/session_context" => {
                    json!({"version":1,"workspace":workspace_json(&fixture_cwd),
                    "binding":entry_json(&fixture_cwd,"title")["binding"],"title":"Session title"})
                }
                "session/metadata" => {
                    json!({"title":"Session title","permissionMode":"accept_edit","modelAlias":"workspace-model"})
                }
                "plugin/list" => json!({"plugins":[],"hooks":[]}),
                "mcp/list" => json!({"servers":[]}),
                "cron/list" => {
                    counter.fetch_add(1, Ordering::SeqCst);
                    round += 1;
                    if round == 1 {
                        if let Some(entered) = entered_tx.take() {
                            entered.send(()).ok();
                        }
                        if let Some(release) = release_rx.take() {
                            release.await.ok();
                        }
                        server
                            .send_response(
                                id,
                                Err(AcpError::new(-32601, "session cron capability unsupported")),
                            )
                            .await
                            .expect("late capability error: fixture must answer the reread");
                    } else {
                        server
                            .send_response(
                                id,
                                Ok(json!({"jobs":[{"id":"job-tick","expression":"*/5 * * * *",
                                    "prompt":"tick prompt","enabled":true,"next_fire":null}]})),
                            )
                            .await
                            .expect("late capability error: fixture must answer the next tick");
                    }
                    continue;
                }
                "session/list" => {
                    json!({"sessions":[],"_meta":{"peri.sessionWorkspaceV1":{
                        "threads":[entry_json(&fixture_cwd,"Project thread")],"nextCursor":null}}})
                }
                other => panic!("unexpected request: {other}"),
            };
            server
                .send_response(id, Ok(result))
                .await
                .expect("late capability error: fixture task must complete successfully");
        }
    });
    client
        .register_ui_commands(&[])
        .await
        .expect("late capability error: fixture must register UI commands");

    let bridge_reset = BRIDGE_RESET_COUNTER.get();
    let mut src = make_minimal_source(Some(client.clone()));
    src.cwd = cwd;
    ACTIVE_SESSION_ID.set(session.into());
    let reread = tokio::spawn({
        let client = client.clone();
        let identity = identity.clone();
        async move { super::refresh_cron_projection(&client, &identity, bridge_reset).await }
    });
    entered_rx
        .await
        .expect("late capability error: reread request must reach the fixture");

    // 期间周期批成功发布：它比重读更晚发起，领取更大的起始序号。
    let periodic_jobs = vec![crate::kit::atoms::CronJobSummary {
        id: "job-periodic".into(),
        expression: "5 1 * * *".into(),
        enabled: true,
        ..Default::default()
    }];
    let periodic = super::commit::ProjectionIdentity {
        active_cwd: ACTIVE_EXECUTION_CWD.state().read().clone(),
        session_id: session.into(),
        session_generation: Some(identity.clone()),
        scope: THREAD_BROWSER_SCOPE.get(),
        archived: THREAD_BROWSER_ARCHIVED.get(),
        page_count: THREAD_LIST_PAGE_COUNT.get(),
        bridge_reset,
        mcp_revision: super::mcp_revision(),
        cron_query_seq: super::claim_cron_query_seq(),
    };
    assert!(
        super::commit::commit_projection(
            Some(&client),
            &periodic,
            &[],
            super::commit::ProjectionAtoms {
                cron_jobs: periodic_jobs.clone(),
                cron: crate::kit::atoms::CronProjection {
                    phase: crate::kit::atoms::CronProjectionPhase::Ready,
                    error: None,
                    session_id: session.into(),
                    bridge_reset,
                },
                ..Default::default()
            },
        ),
        "周期成功必须发布"
    );
    release_tx
        .send(())
        .expect("late capability error: fixture waits for the release signal");
    let outcome = reread
        .await
        .expect("late capability error: reread task must not panic");
    assert!(outcome.is_err(), "失败仍要返回给重试调用方");

    assert!(
        !super::session_services::cron_capability_denied(&identity, bridge_reset),
        "被发布门拒绝的迟到 -32601 不得写入能力否定"
    );
    assert_eq!(
        CRON_PROJECTION.state().read().phase,
        crate::kit::atoms::CronProjectionPhase::Ready,
        "迟到的拒绝不得撤下周期成功发布的视图"
    );
    assert_eq!(
        CRON_JOBS.state().read().as_slice(),
        periodic_jobs.as_slice(),
        "迟到的拒绝不得清空计划列表"
    );

    // 下一 tick 仍要发 cron/list：能力事实没有被迟到结果污染。
    super::tick_once(&src, &mut isolated_refresh())
        .await
        .expect("late capability error: next tick must complete");
    assert_eq!(
        cron_requests.load(Ordering::SeqCst),
        2,
        "下一 tick 必须继续发 cron/list"
    );
    assert_eq!(CRON_JOBS.state().read()[0].id, "job-tick");
    client.close();
    server_task
        .await
        .expect("late capability error: fixture exits with the client");
}

/// 按需重读确认能力关闭后，周期采样共享该事实：不发 cron/list，也不翻成读取失败。
#[tokio::test]
#[serial]
async fn reread_capability_denial_stops_periodic_cron_queries() {
    reset_snapshot_atoms();
    let tmp = tempfile::tempdir()
        .expect("capability denial: isolated fixture workspace must remain accessible");
    let cwd = tmp
        .path()
        .to_str()
        .expect("capability denial: fixture paths and protocol text must be valid UTF-8");
    let (client, cron_requests) =
        snapshot_client_with_cron(cwd, vec![CronReply::Unsupported]).await;
    let identity = client
        .stable_session_identity()
        .expect("capability denial: fixture session identity must be stable");
    let _denied = CapabilityDenialGuard::install(&identity, BRIDGE_RESET_COUNTER.get());
    let mut src = make_minimal_source(Some(client));
    src.cwd = cwd.into();
    ACTIVE_SESSION_ID.set(identity.0.clone());

    super::tick_once(&src, &mut isolated_refresh())
        .await
        .expect("capability denial: tick must complete");
    assert_eq!(
        cron_requests.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "已确认能力关闭的会话实例不得周期重发 cron/list"
    );
    assert_eq!(
        CRON_PROJECTION.state().read().phase,
        crate::kit::atoms::CronProjectionPhase::Unavailable,
        "共享的能力事实必须保持不可用，不能翻成读取失败"
    );
    assert!(CRON_PROJECTION.state().read().error.is_none());
    assert!(CRON_JOBS.state().read().is_empty());
    src.client.expect("fixture client is present").close();
}

/// 更新的能力拒绝已发布时，更早发起的周期成功不得覆盖它。
///
/// 否定事实只在批次通过发布门时写入，并被同一次发布推进为最后已发布序号。因此
/// 「更新的拒绝」与「更早的成功」不可能同时被接受：后到的旧成功必须整批丢弃，
/// 否则会清掉刚记下的 `-32601`、下一 tick 多发一次 `cron/list` 才重新判定。
#[tokio::test]
#[serial]
async fn periodic_success_cannot_publish_over_a_newer_capability_denial() {
    reset_snapshot_atoms();
    let _cleanup = ClearCapabilityDenial;
    let tmp = tempfile::tempdir()
        .expect("newer denial: isolated fixture workspace must remain accessible");
    let cwd = tmp
        .path()
        .to_str()
        .expect("newer denial: fixture paths and protocol text must be valid UTF-8");
    let (client, cron_requests) =
        snapshot_client_with_cron(cwd, vec![CronReply::OkAfterNewerDenial]).await;
    let mut src = make_minimal_source(Some(client));
    src.cwd = cwd.into();
    ACTIVE_SESSION_ID.set("00000000-0000-0000-0000-000000000003".into());
    // 更新的重读已发布能力否定后的视图：不可用、无计划。
    CRON_PROJECTION.set(crate::kit::atoms::CronProjection {
        phase: crate::kit::atoms::CronProjectionPhase::Unavailable,
        error: None,
        session_id: "00000000-0000-0000-0000-000000000003".into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    });

    super::tick_once(&src, &mut isolated_refresh())
        .await
        .expect("newer denial: tick must complete");

    assert_eq!(
        cron_requests.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "成功观察仍要发一次查询"
    );
    assert_eq!(
        CRON_PROJECTION.state().read().phase,
        crate::kit::atoms::CronProjectionPhase::Unavailable,
        "更早发起的周期成功不得覆盖更新的拒绝"
    );
    assert!(
        CRON_JOBS.state().read().is_empty(),
        "被拒绝的周期成功不得写回计划列表"
    );
    assert!(
        super::session_services::cron_capability_denied(&("newer-reread".to_string(), 0), 0),
        "更新的能力拒绝必须保留"
    );
    src.client.expect("fixture client is present").close();
}

/// 能力否定记录的保存/恢复：避免影响同线程后续用例。
struct CapabilityDenialGuard;

impl CapabilityDenialGuard {
    fn install(identity: &(String, u64), bridge_reset: u64) -> Self {
        super::session_services::mark_cron_capability_denied(
            identity,
            bridge_reset,
            super::claim_cron_query_seq(),
        );
        Self
    }
}

impl Drop for CapabilityDenialGuard {
    fn drop(&mut self) {
        super::clear_cron_capability_denied();
    }
}

/// 用例结束后清除能力事实，避免泄漏给同线程后续用例。
struct ClearCapabilityDenial;

impl Drop for ClearCapabilityDenial {
    fn drop(&mut self) {
        super::clear_cron_capability_denied();
    }
}
