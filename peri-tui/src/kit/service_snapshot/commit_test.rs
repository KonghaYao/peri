//! 发布职责、无写短路和整批失效门的行为测试。

use super::ACTIVE_EXECUTION_CWD;
use super::ACTIVE_SESSION_ID;
use super::AcpTuiClient;
use super::BRIDGE_RESET_COUNTER;
use super::CRON_JOBS;
use super::CRON_PROJECTION;
use super::CURRENT_SESSION_TITLE;
use super::FILE_LIST;
use super::HOOK_LIST;
use super::MCP_PROJECTION_ERROR;
use super::MCP_SERVERS;
use super::MEMORY_LIST;
use super::McpServerSummary;
use super::McpStatusSnapshot;
use super::PLUGIN_LIST;
use super::PLUGIN_PROJECTION_ERROR;
use super::PROVIDER_LIST;
use super::ProcessSnapshotPatch;
use super::ProjectionAtoms;
use super::ProjectionIdentity;
use super::ProjectionUpdate;
use super::SERVICE_PROJECTION_ERROR;
use super::SERVICE_SNAPSHOT;
use super::ServiceSnapshot;
use super::ServiceSnapshotPatch;
use super::SessionSnapshotPatch;
use super::SnapshotPatch;
use super::THREAD_BROWSER_ARCHIVED;
use super::THREAD_BROWSER_SCOPE;
use super::THREAD_LIST;
use super::THREAD_LIST_ERROR;
use super::THREAD_LIST_HAS_MORE;
use super::THREAD_LIST_PAGE_COUNT;
use super::ThreadBrowserScope;

use serial_test::serial;

fn reset() -> ProjectionIdentity {
    crate::kit::atoms::init_atoms();
    ACTIVE_EXECUTION_CWD.set(None);
    ACTIVE_SESSION_ID.set(String::new());
    THREAD_BROWSER_SCOPE.set(ThreadBrowserScope::Project);
    THREAD_BROWSER_ARCHIVED.set(false);
    THREAD_LIST_PAGE_COUNT.set(1);
    ProjectionIdentity {
        mcp_revision: super::super::mcp_revision(),
        cron_query_seq: super::super::claim_cron_query_seq(),
        active_cwd: None,
        session_id: String::new(),
        session_generation: None,
        scope: ThreadBrowserScope::Project,
        archived: false,
        page_count: 1,
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    }
}

/// 同一观察身份再次发布时必须重新领取 Cron 查询起始序号。
///
/// 查询序号只由查询开始时的领取推进，发布门要求它大于最后已发布序号。因此「上一批
/// 成功之后才发起的新一批」必须按新领取的序号建模，而不是复用旧身份。
fn recapture_cron_query(identity: &ProjectionIdentity) -> ProjectionIdentity {
    ProjectionIdentity {
        cron_query_seq: super::super::claim_cron_query_seq(),
        ..identity.clone()
    }
}

#[test]
#[serial]
fn partial_patches_preserve_other_owners_and_equal_values_do_not_write() {
    let identity = reset();
    let original = ServiceSnapshot {
        cwd: "workspace".into(),
        provider_name: "provider".into(),
        model_alias: "alias".into(),
        model_name: "model".into(),
        effort: "high".into(),
        permission_mode: "default".into(),
        mcp: McpStatusSnapshot {
            init_phase: McpInitPhase::Ready,
            total: 2,
            connected: 1,
        },
        cron_total: 3,
        cron_enabled: 2,
        ..Default::default()
    };
    SERVICE_SNAPSHOT.set(original.clone());
    let patches = [SnapshotPatch::Process(ProcessSnapshotPatch {
        memory_mb: 9,
        cpu_percent: 4.2,
    })];
    assert!(super::commit_projection(
        None,
        &identity,
        &patches,
        ProjectionAtoms::default()
    ));
    let mut expected = original;
    expected.memory_mb = 9;
    expected.cpu_percent = 4.0;
    assert_eq!(*SERVICE_SNAPSHOT.state().read(), expected);

    // 持有读借用：若重复值尝试获取写句柄，AtomState 会直接 panic。
    // 因而本断言不仅比较值，还证明不存在写入和更新通知。
    let handle = SERVICE_SNAPSHOT.state();
    let guard = handle.read();
    assert!(super::commit_projection(
        None,
        &recapture_cron_query(&identity),
        &patches,
        ProjectionAtoms::default()
    ));
    assert_eq!(*guard, expected);
    drop(guard);

    let patches = [
        SnapshotPatch::Cwd("next".into()),
        SnapshotPatch::Session(SessionSnapshotPatch {
            provider_name: "next-provider".into(),
            model_alias: "next-alias".into(),
            model_name: "next-model".into(),
            effort: "low".into(),
            permission_mode: "bypass".into(),
        }),
        SnapshotPatch::Services(ServiceSnapshotPatch {
            mcp: McpStatusSnapshot::default(),
            cron_total: 0,
            cron_enabled: 0,
        }),
    ];
    assert!(super::commit_projection(
        None,
        &recapture_cron_query(&identity),
        &patches,
        ProjectionAtoms::default()
    ));
    let guard = handle.read();
    assert_eq!(guard.memory_mb, 9);
    assert_eq!(guard.cpu_percent, 4.0);
    assert!(super::commit_projection(
        None,
        &recapture_cron_query(&identity),
        &patches,
        ProjectionAtoms::default()
    ));
}

#[tokio::test]
#[serial]
async fn every_identity_dimension_rejects_the_entire_batch_without_any_atom_write() {
    use peri_acp::transport::mpsc::mpsc_transport_pair;
    let (transport, _server) = mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test("session", false);
    for dimension in 0..8 {
        let mut identity = reset();
        ACTIVE_SESSION_ID.set("session".into());
        identity.session_id = "session".into();
        identity.session_generation = client.stable_session_identity();
        match dimension {
            0 => ACTIVE_EXECUTION_CWD.set(Some("new-cwd".into())),
            1 => ACTIVE_SESSION_ID.set("other".into()),
            2 => THREAD_BROWSER_SCOPE.set(ThreadBrowserScope::Workspace),
            3 => THREAD_BROWSER_ARCHIVED.set(true),
            4 => THREAD_LIST_PAGE_COUNT.set(2),
            5 => identity.session_generation.as_mut().expect("every identity dimension rejects the entire batch without any atom write: fixture must have the expected variant").1 += 1,
            6 => identity.session_generation = None,
            7 => BRIDGE_RESET_COUNTER.set(BRIDGE_RESET_COUNTER.get().wrapping_add(1)),
            _ => unreachable!(),
        }
        // 所有输出都持有读借用，任何越过失效门的写入都会导致测试失败。
        macro_rules! hold {
            ($handle:ident, $guard:ident, $atom:ident) => {
                let $handle = $atom.state();
                let $guard = $handle.read();
            };
        }
        hold!(snapshot, _snapshot, SERVICE_SNAPSHOT);
        hold!(title, _title, CURRENT_SESSION_TITLE);
        hold!(error, _error, SERVICE_PROJECTION_ERROR);
        hold!(thread_error, _thread_error, THREAD_LIST_ERROR);
        hold!(more, _more, THREAD_LIST_HAS_MORE);
        hold!(threads, _threads, THREAD_LIST);
        hold!(cron, _cron, CRON_JOBS);
        hold!(files, _files, FILE_LIST);
        hold!(hooks, _hooks, HOOK_LIST);
        hold!(plugins, _plugins, PLUGIN_LIST);
        hold!(providers, _providers, PROVIDER_LIST);
        hold!(mcp, _mcp, MCP_SERVERS);
        hold!(memory, _memory, MEMORY_LIST);
        assert!(
            !super::commit_projection(
                Some(&client),
                &identity,
                &[SnapshotPatch::Cwd("stale".into())],
                ProjectionAtoms::default()
            ),
            "身份维度 {dimension} 变化后必须拒绝整批发布"
        );
    }
    reset();
    client.close();
}

/// 启动后的空会话窗口里新建会话：`project_session_boundary(None)` 前后会话号同为空串、
/// 会话代次同为 `None`，六项身份分不出边界两侧，只有重置代次前进。此时代次必须单独
/// 拒绝边界前采样的整批观察值——否则跨边界的供应商/模型/cwd/列表值会在过渡期发布。
#[test]
#[serial]
fn bridge_reset_alone_rejects_a_batch_captured_before_the_boundary() {
    let identity = reset();
    let before = BRIDGE_RESET_COUNTER.get();
    BRIDGE_RESET_COUNTER.set(before.wrapping_add(1));
    assert_eq!(*ACTIVE_SESSION_ID.state().read(), identity.session_id);
    assert_eq!(identity.session_generation, None);
    let snapshot_before = SERVICE_SNAPSHOT.state().read().clone();
    assert!(
        !super::commit_projection(
            None,
            &identity,
            &[SnapshotPatch::Cwd("stale".into())],
            ProjectionAtoms::default()
        ),
        "重置代次前进后必须拒绝整批发布"
    );
    assert_eq!(*SERVICE_SNAPSHOT.state().read(), snapshot_before);
    BRIDGE_RESET_COUNTER.set(before);
    reset();
}

#[test]
#[serial]
fn test_mcp_refresh_preserves_other_projection_owners() {
    let identity = reset();
    let original = ServiceSnapshot {
        model_name: "retained-model".into(),
        cron_total: 3,
        ..Default::default()
    };
    SERVICE_SNAPSHOT.set(original.clone());
    CURRENT_SESSION_TITLE.set("retained-title".into());
    let mcp = McpStatusSnapshot {
        init_phase: McpInitPhase::Ready,
        total: 1,
        connected: 0,
    };
    assert!(super::commit_projection(
        None,
        &identity,
        &[SnapshotPatch::Mcp(mcp.clone())],
        ProjectionUpdate::Mcp(vec![McpServerSummary {
            name: "stopped".into(),
            ..Default::default()
        }])
    ));
    let mut expected = original;
    expected.mcp = mcp;
    assert_eq!(*SERVICE_SNAPSHOT.state().read(), expected);
    assert_eq!(
        CURRENT_SESSION_TITLE.state().read().as_str(),
        "retained-title"
    );
    assert_eq!(MCP_SERVERS.state().read()[0].name, "stopped");
}

#[test]
#[serial]
fn newer_cron_query_does_not_reject_narrow_mcp_publication() {
    let expected = reset();
    // MCP 动作刷新只承载 MCP 结果；期间新领取的 Cron 查询不得把它判成过期。
    let _in_flight = super::super::claim_cron_query_seq();
    let servers = vec![McpServerSummary {
        name: "narrow".into(),
        ..Default::default()
    }];
    assert!(super::commit_projection(
        None,
        &expected,
        &[],
        ProjectionUpdate::Mcp(servers.clone())
    ));
    assert_eq!(MCP_SERVERS.state().read().as_slice(), servers.as_slice());

    // 整批采样同时携带 Cron：更新的查询已通过发布门后，早发起的整批必须拒绝。
    let expected = reset();
    let newer = super::super::claim_cron_query_seq();
    super::super::accept_cron_query_seq(newer);
    assert!(
        !super::commit_projection(None, &expected, &[], ProjectionAtoms::default()),
        "整批发布必须同时校验 Cron 查询起始序号"
    );
    reset();
}

#[test]
#[serial]
fn mcp_revision_change_does_not_reject_cron_narrow_publication() {
    let expected = reset();
    // Cron 重读只承载 Cron 结果；期间的 MCP 动作刷新 bump 不得把它判成过期。
    super::super::MCP_REVISION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let jobs = vec![super::CronJobSummary {
        id: "job-cron-retry".into(),
        ..Default::default()
    }];
    assert!(super::publish_cron_projection(
        None,
        &expected,
        super::CronProjection {
            phase: crate::kit::atoms::CronProjectionPhase::Ready,
            error: None,
            session_id: String::new(),
            bridge_reset: BRIDGE_RESET_COUNTER.get(),
        },
        jobs.clone(),
    ));
    assert_eq!(CRON_JOBS.state().read().as_slice(), jobs.as_slice());

    // 整批采样同时携带 MCP：同一修订号变化必须整批拒绝。
    let expected = reset();
    super::super::MCP_REVISION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    assert!(
        !super::commit_projection(None, &expected, &[], ProjectionAtoms::default()),
        "整批发布必须同时校验 MCP 修订号"
    );
    reset();
}

#[test]
#[serial]
fn failure_publication_retains_the_latest_readable_jobs() {
    let mut identity = reset();
    let session = "session-failure";
    ACTIVE_SESSION_ID.set(session.into());
    identity.session_id = session.into();
    let bridge_reset = BRIDGE_RESET_COUNTER.get();
    let latest = vec![super::CronJobSummary {
        id: "job-latest".into(),
        ..Default::default()
    }];
    *CRON_JOBS.state().write() = latest.clone();
    CRON_PROJECTION.set(super::CronProjection {
        phase: crate::kit::atoms::CronProjectionPhase::Ready,
        error: None,
        session_id: session.into(),
        bridge_reset,
    });

    assert!(super::publish_cron_failure(
        None,
        &identity,
        "cron/list: timeout".into()
    ));
    let projection = CRON_PROJECTION.state().read().clone();
    assert_eq!(
        projection.phase,
        crate::kit::atoms::CronProjectionPhase::Stale
    );
    assert_eq!(projection.error.as_deref(), Some("cron/list: timeout"));
    assert_eq!(
        CRON_JOBS.state().read().as_slice(),
        latest.as_slice(),
        "失败回退必须在发布临界区内选取最新可读列表"
    );
    assert_eq!(SERVICE_SNAPSHOT.state().read().cron_total, 1);
    reset();
}

#[test]
#[serial]
fn failure_publication_preserves_confirmed_unavailability() {
    let mut identity = reset();
    let session = "session-unavailable";
    ACTIVE_SESSION_ID.set(session.into());
    identity.session_id = session.into();
    let bridge_reset = BRIDGE_RESET_COUNTER.get();
    CRON_PROJECTION.set(super::CronProjection {
        phase: crate::kit::atoms::CronProjectionPhase::Unavailable,
        error: None,
        session_id: session.into(),
        bridge_reset,
    });

    assert!(super::publish_cron_failure(
        None,
        &identity,
        "cron/list: timeout".into()
    ));
    let projection = CRON_PROJECTION.state().read().clone();
    assert_eq!(
        projection.phase,
        crate::kit::atoms::CronProjectionPhase::Unavailable,
        "已确认的能力关闭不得被普通失败翻成可重试的读取失败"
    );
    assert!(projection.error.is_none());
    assert!(CRON_JOBS.state().read().is_empty());
    assert_eq!(SERVICE_SNAPSHOT.state().read().cron_total, 0);
    reset();
}

#[test]
#[serial]
fn test_action_refresh_invalidates_older_periodic_projection() {
    let stale = reset();
    let current = SERVICE_SNAPSHOT.state().read().clone();
    super::super::MCP_REVISION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    assert!(!super::commit_projection(
        None,
        &stale,
        &[SnapshotPatch::Mcp(McpStatusSnapshot::default())],
        ProjectionUpdate::Mcp(Vec::new())
    ));
    assert_eq!(*SERVICE_SNAPSHOT.state().read(), current);
}

#[test]
#[serial]
fn later_reread_result_drops_the_earlier_periodic_batch() {
    let periodic = reset();
    // 重读在周期批之后发起：领取到更大的起始序号。
    let reread = recapture_cron_query(&periodic);
    let ready = super::CronProjection {
        phase: crate::kit::atoms::CronProjectionPhase::Ready,
        error: None,
        session_id: periodic.session_id.clone(),
        bridge_reset: periodic.bridge_reset,
    };
    let newer_jobs = vec![super::CronJobSummary {
        id: "job-reread".into(),
        expression: "5 1 * * *".into(),
        enabled: true,
        ..Default::default()
    }];
    assert!(super::publish_cron_projection(
        None,
        &reread,
        ready.clone(),
        newer_jobs.clone()
    ));

    assert!(
        !super::commit_projection(
            None,
            &periodic,
            &[SnapshotPatch::Cwd("stale".into())],
            ProjectionAtoms {
                cron_jobs: Vec::new(),
                cron: super::CronProjection {
                    phase: crate::kit::atoms::CronProjectionPhase::Stale,
                    error: Some("cron/list: timeout".into()),
                    session_id: periodic.session_id.clone(),
                    bridge_reset: periodic.bridge_reset,
                },
                ..ProjectionAtoms::default()
            },
        ),
        "更早发起的周期批必须整批丢弃，不能把较新的成功快照降级为过期"
    );
    assert_eq!(CRON_JOBS.state().read().as_slice(), newer_jobs.as_slice());
    assert_eq!(*CRON_PROJECTION.state().read(), ready);

    // 早发起的窄发布同为过期批次：同样拒绝。
    assert!(!super::publish_cron_projection(
        None,
        &periodic,
        super::CronProjection {
            phase: crate::kit::atoms::CronProjectionPhase::Failed,
            error: Some("cron/list: timeout".into()),
            session_id: periodic.session_id.clone(),
            bridge_reset: periodic.bridge_reset,
        },
        Vec::new(),
    ));
    assert_eq!(CRON_JOBS.state().read().as_slice(), newer_jobs.as_slice());
    assert_eq!(*CRON_PROJECTION.state().read(), ready);
    reset();
    *CRON_JOBS.state().write() = Vec::new();
    CRON_PROJECTION.set(super::CronProjection::default());
}

#[test]
#[serial]
fn older_reread_cannot_overwrite_a_newer_reread() {
    let mut older = reset();
    older.session_id = "session-a".into();
    ACTIVE_SESSION_ID.set("session-a".into());
    // 后开始的重读领取更大的起始序号。
    let newer = recapture_cron_query(&older);

    let projection = |phase, error: Option<&str>| super::CronProjection {
        phase,
        error: error.map(str::to_string),
        session_id: "session-a".into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    };
    let newer_jobs = vec![super::CronJobSummary {
        id: "job-new".into(),
        ..Default::default()
    }];
    let older_jobs = vec![super::CronJobSummary {
        id: "job-old".into(),
        ..Default::default()
    }];
    // 较新的重读先返回并发布。
    assert!(super::publish_cron_projection(
        None,
        &newer,
        projection(crate::kit::atoms::CronProjectionPhase::Ready, None),
        newer_jobs.clone(),
    ));
    // 较早的重读后返回：不得覆盖较新结果。
    assert!(!super::publish_cron_projection(
        None,
        &older,
        projection(
            crate::kit::atoms::CronProjectionPhase::Stale,
            Some("cron/list: timeout"),
        ),
        older_jobs,
    ));
    assert_eq!(CRON_JOBS.state().read().as_slice(), newer_jobs.as_slice());
    assert_eq!(
        CRON_PROJECTION.state().read().phase,
        crate::kit::atoms::CronProjectionPhase::Ready
    );
    reset();
    *CRON_JOBS.state().write() = Vec::new();
    CRON_PROJECTION.set(super::CronProjection::default());
}

/// 更晚发起的周期批成功发布后，更早发起、更晚返回的重读成功不得覆盖它。
///
/// 时序：重读先领取起始序号 R 并发出请求 → 周期 tick 随后开始、领取更大的序号 P
/// → 周期响应先返回并发布 Ready(B) → 重读带着旧列表 A 晚到。发布门按领取序号
/// 而不是到达顺序判定，因此旧重读在被拒。
#[test]
#[serial]
fn newer_periodic_success_drops_an_older_reread_result() {
    let mut reread = reset();
    reread.session_id = "session-a".into();
    ACTIVE_SESSION_ID.set("session-a".into());
    // 周期 tick 在重读之后开始：领取更大的起始序号。
    let periodic = recapture_cron_query(&reread);
    assert!(
        periodic.cron_query_seq > reread.cron_query_seq,
        "后发起的周期批必须拿到更大的查询起始序号"
    );

    let ready = super::CronProjection {
        phase: crate::kit::atoms::CronProjectionPhase::Ready,
        error: None,
        session_id: "session-a".into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    };
    let periodic_jobs = vec![super::CronJobSummary {
        id: "job-periodic".into(),
        ..Default::default()
    }];
    let stale_jobs = vec![super::CronJobSummary {
        id: "job-reread".into(),
        ..Default::default()
    }];
    assert!(super::commit_projection(
        None,
        &periodic,
        &[],
        ProjectionAtoms {
            cron_jobs: periodic_jobs.clone(),
            cron: ready.clone(),
            ..ProjectionAtoms::default()
        },
    ));

    assert!(
        !super::publish_cron_projection(None, &reread, ready.clone(), stale_jobs),
        "更早发起的重读成功不得覆盖更新的周期成功"
    );
    assert_eq!(
        CRON_JOBS.state().read().as_slice(),
        periodic_jobs.as_slice(),
        "列表必须保持周期批发布的版本"
    );
    assert_eq!(*CRON_PROJECTION.state().read(), ready);
    reset();
    *CRON_JOBS.state().write() = Vec::new();
    CRON_PROJECTION.set(super::CronProjection::default());
}

/// 更早发起的重读先返回并发布时，后发起的周期成功晚到仍必须发布。
///
/// 时序：重读领取序号 R 并先发布 Ready(A) → 周期 tick 之后开始、领取更大的 P，
/// 其响应晚到。已发布序号虽已推进到 R，但 P > R，因此周期结果不是旧批次，必须
/// 发布；「先到者胜」不能淘汰更晚发起的结果。
#[test]
#[serial]
fn later_periodic_success_overrides_an_earlier_reread_result() {
    let mut reread = reset();
    reread.session_id = "session-a".into();
    ACTIVE_SESSION_ID.set("session-a".into());
    let periodic = recapture_cron_query(&reread);
    assert!(periodic.cron_query_seq > reread.cron_query_seq);

    let ready = super::CronProjection {
        phase: crate::kit::atoms::CronProjectionPhase::Ready,
        error: None,
        session_id: "session-a".into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    };
    let reread_jobs = vec![super::CronJobSummary {
        id: "job-reread".into(),
        ..Default::default()
    }];
    let periodic_jobs = vec![super::CronJobSummary {
        id: "job-periodic".into(),
        ..Default::default()
    }];
    assert!(super::publish_cron_projection(
        None,
        &reread,
        ready.clone(),
        reread_jobs
    ));

    assert!(
        super::commit_projection(
            None,
            &periodic,
            &[],
            ProjectionAtoms {
                cron_jobs: periodic_jobs.clone(),
                cron: ready.clone(),
                ..ProjectionAtoms::default()
            },
        ),
        "更晚发起的周期成功即使晚到也必须发布"
    );
    assert_eq!(
        CRON_JOBS.state().read().as_slice(),
        periodic_jobs.as_slice(),
        "周期批必须覆盖更早的重读结果"
    );
    assert_eq!(*CRON_PROJECTION.state().read(), ready);
    reset();
    *CRON_JOBS.state().write() = Vec::new();
    CRON_PROJECTION.set(super::CronProjection::default());
}

/// 周期批成功发布后，更早发起、更晚返回的重读失败不得把 Ready 降级为 Stale。
#[test]
#[serial]
fn newer_periodic_success_keeps_a_late_reread_failure_from_marking_stale() {
    let mut reread = reset();
    reread.session_id = "session-a".into();
    ACTIVE_SESSION_ID.set("session-a".into());
    let periodic = recapture_cron_query(&reread);

    let ready = super::CronProjection {
        phase: crate::kit::atoms::CronProjectionPhase::Ready,
        error: None,
        session_id: "session-a".into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    };
    let periodic_jobs = vec![super::CronJobSummary {
        id: "job-periodic".into(),
        ..Default::default()
    }];
    assert!(super::commit_projection(
        None,
        &periodic,
        &[],
        ProjectionAtoms {
            cron_jobs: periodic_jobs.clone(),
            cron: ready.clone(),
            ..ProjectionAtoms::default()
        },
    ));

    assert!(
        !super::publish_cron_failure(None, &reread, "cron/list: timeout".into()),
        "更早发起的重读失败不得把更新的 Ready 降级为 Stale"
    );
    assert_eq!(*CRON_PROJECTION.state().read(), ready);
    assert_eq!(
        CRON_JOBS.state().read().as_slice(),
        periodic_jobs.as_slice(),
        "失败发布不得改写列表"
    );
    reset();
    *CRON_JOBS.state().write() = Vec::new();
    CRON_PROJECTION.set(super::CronProjection::default());
}

/// 各来源错误分开发布：会话级不可用不冒充某个来源的失败，来源失败也不写会话级。
#[test]
#[serial]
fn source_errors_publish_to_their_own_atoms_only() {
    let identity = reset();
    assert!(super::commit_projection(
        None,
        &identity,
        &[],
        ProjectionAtoms {
            projection_error: None,
            plugin_error: Some("plugin/list: boom".into()),
            mcp_error: Some("mcp/list: boom".into()),
            ..ProjectionAtoms::default()
        },
    ));
    assert!(
        SERVICE_PROJECTION_ERROR.state().read().is_none(),
        "来源失败不得写成会话级不可用"
    );
    assert_eq!(
        PLUGIN_PROJECTION_ERROR.state().read().as_deref(),
        Some("plugin/list: boom")
    );
    assert_eq!(
        MCP_PROJECTION_ERROR.state().read().as_deref(),
        Some("mcp/list: boom")
    );

    assert!(super::commit_projection(
        None,
        &recapture_cron_query(&identity),
        &[],
        ProjectionAtoms {
            projection_error: Some("session unavailable".into()),
            plugin_error: None,
            mcp_error: None,
            ..ProjectionAtoms::default()
        },
    ));
    assert_eq!(
        SERVICE_PROJECTION_ERROR.state().read().as_deref(),
        Some("session unavailable")
    );
    assert!(
        PLUGIN_PROJECTION_ERROR.state().read().is_none(),
        "会话级错误不写来源失败"
    );
    assert!(MCP_PROJECTION_ERROR.state().read().is_none());
    reset();
}

use crate::kit::atoms::McpInitPhase;

/// 迟到批次（重置代次已前进）必须整批丢弃：它不能清空当前有效的计划列表，
/// 也不能把读取阶段改回未就绪。
#[test]
#[serial]
fn late_batch_cannot_clear_the_current_cron_view() {
    let identity = reset();
    let ready = super::CronProjection {
        phase: crate::kit::atoms::CronProjectionPhase::Ready,
        error: None,
        session_id: identity.session_id.clone(),
        bridge_reset: identity.bridge_reset,
    };
    *CRON_JOBS.state().write() = vec![super::CronJobSummary {
        id: "job-a".into(),
        expression: "5 1 * * *".into(),
        enabled: true,
        ..Default::default()
    }];
    CRON_PROJECTION.set(ready.clone());
    BRIDGE_RESET_COUNTER.set(identity.bridge_reset.wrapping_add(1));
    assert!(
        !super::commit_projection(
            None,
            &identity,
            &[SnapshotPatch::Cwd("stale".into())],
            ProjectionAtoms {
                cron_jobs: Vec::new(),
                cron: super::CronProjection::default(),
                ..ProjectionAtoms::default()
            },
        ),
        "身份失效门必须拒绝迟到整批"
    );
    assert_eq!(
        CRON_JOBS.state().read().len(),
        1,
        "迟到响应不能清除当前有效视图"
    );
    assert_eq!(
        *CRON_PROJECTION.state().read(),
        ready,
        "迟到响应不能改写当前读取阶段"
    );
    reset();
    *CRON_JOBS.state().write() = Vec::new();
    CRON_PROJECTION.set(super::CronProjection::default());
}
