use super::AcpTuiClient;
use super::CronJobSummary;
use super::McpInitPhase;
use super::SessionServices;
use super::json;

use peri_acp::transport::AcpTransport;
use peri_acp::transport::types::AcpError;
use peri_acp::transport::types::IncomingMessage;
use serial_test::serial;

#[tokio::test]
async fn successful_projection_then_partial_failure_preserves_last_good_and_reports_errors() {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    let server_task = tokio::spawn(async move {
        for round in 0..2 {
            for _ in 0..3 {
                let Some(IncomingMessage::Request { id, method, params }) = server.recv().await
                else {
                    panic!("expected projection request");
                };
                assert_eq!(params["sessionId"], "session-a");
                let response = match (round, method.as_str()) {
                    (0, "plugin/list") => Ok(
                        json!({"hooks":[{"event":"PreToolUse","plugin_name":"first","command":"echo","matcher":null}],"plugins":[]}),
                    ),
                    (0, "mcp/list") => Ok(json!({"servers":[
                        {"name":"first","transport":"stdio","connectionStatus":"connected","oauthStatus":"none","toolsCount":1,"resourcesCount":1,"tools":[{"name":"search","description":"Find things"}],"resources":[{"uri":"agent://builtin/reviewer/agent.md","name":"reviewer","description":"Review code"}],"subscriptions":{"resources":["file:///a.md"],"toolsListChanged":true,"promptsListChanged":false,"resourcesListChanged":true},"version":"1.2.3","connectedAt":"2026-10-11T06:32:05Z","protocolVersion":"2026-07-28","url":"http://127.0.0.1:8080/mcp"},
                        {"name":"second","transport":"http","connectionStatus":"failed","oauthStatus":"none","toolsCount":0,"errorSummary":"connect error: Connection refused (os error 61)","url":"http://127.0.0.1:9/mcp"}
                    ]})),
                    (0, "cron/list") => Ok(
                        json!({"jobs":[{"id":"job-a","expression":"*/5 * * * *","prompt":"scheduled","enabled":true,"next_fire":null}]}),
                    ),
                    (1, "plugin/list") => Ok(json!({"hooks":"malformed"})),
                    (1, "mcp/list") => Ok(json!({"servers":[]})),
                    (1, "cron/list") => Err(AcpError::new(-32603, "unsupported cron")),
                    other => panic!("unexpected projection: {other:?}"),
                };
                server.send_response(id, response).await.expect("successful projection then partial failure preserves last good and reports errors: fixture task and request must complete successfully");
            }
        }
    });
    let mut services = SessionServices::default();
    let errors = super::query(&client, "session-a", &mut services).await;
    assert!(errors.plugin.is_none(), "首次采样 plugin/list 成功");
    assert!(errors.mcp.is_none(), "首次采样 mcp/list 成功");
    assert_eq!(services.cron.phase, super::CronProjectionPhase::Ready);
    assert_eq!(services.hooks[0].event, "pretooluse");
    assert_eq!(services.mcp.connected, 1);
    assert_eq!(services.mcp_servers[0].version.as_deref(), Some("1.2.3"));
    assert_eq!(
        services.mcp_servers[0].connected_at.as_deref(),
        Some("2026-10-11T06:32:05Z")
    );
    assert_eq!(
        services.mcp_servers[0].protocol_version.as_deref(),
        Some("2026-07-28")
    );
    // 排障字段映射：URL 透传；非 Failed 无摘要。
    assert_eq!(
        services.mcp_servers[0].url.as_deref(),
        Some("http://127.0.0.1:8080/mcp")
    );
    assert_eq!(services.mcp_servers[0].error_summary, None);
    // failed 服务器：有界失败摘要与 URL 进入详情视图数据。
    assert_eq!(
        services.mcp_servers[1].error_summary.as_deref(),
        Some("connect error: Connection refused (os error 61)")
    );
    assert_eq!(
        services.mcp_servers[1].url.as_deref(),
        Some("http://127.0.0.1:9/mcp")
    );
    // 详情表格数据映射：tools / resources / resourcesCount / subscriptions。
    assert_eq!(services.mcp_servers[0].tools.len(), 1);
    assert_eq!(services.mcp_servers[0].tools[0].name, "search");
    assert_eq!(
        services.mcp_servers[0].tools[0].description.as_deref(),
        Some("Find things")
    );
    assert_eq!(
        services.mcp_servers[0].resources[0].uri,
        "agent://builtin/reviewer/agent.md"
    );
    assert_eq!(
        services.mcp_servers[0].resources[0].name.as_deref(),
        Some("reviewer")
    );
    assert_eq!(services.mcp_servers[0].resources_count, 1);
    let subscriptions = services.mcp_servers[0]
        .subscriptions
        .as_ref()
        .expect("subscriptions 必须映射");
    assert_eq!(subscriptions.resources, vec!["file:///a.md".to_string()]);
    assert!(subscriptions.tools_list_changed);
    assert!(!subscriptions.prompts_list_changed);
    assert!(subscriptions.resources_list_changed);
    // 旧 host 缺字段：serde(default) 保持可用缺省（不丢整条记录）。
    assert!(services.mcp_servers[1].tools.is_empty());
    assert!(services.mcp_servers[1].resources.is_empty());
    assert_eq!(services.mcp_servers[1].resources_count, 0);
    assert!(services.mcp_servers[1].subscriptions.is_none());
    assert_eq!(services.cron.jobs[0].id, "job-a");
    let errors = super::query(&client, "session-a", &mut services).await;
    // 单项失败只影响自己的来源：插件失败不写成 Cron 失败，Cron 失败也不并入插件来源。
    assert!(errors.plugin.is_some());
    assert!(errors.mcp.is_none());
    assert_eq!(services.cron.phase, super::CronProjectionPhase::Stale);
    assert!(services.cron.error.is_some());
    assert_eq!(services.hooks[0].plugin_name, "first");
    assert_eq!(services.cron.jobs[0].id, "job-a");
    assert!(services.mcp_servers.is_empty());
    assert_eq!(services.mcp.init_phase, McpInitPhase::Ready);
    server_task.await.expect("successful projection then partial failure preserves last good and reports errors: fixture task and request must complete successfully");
}

#[tokio::test]
async fn first_read_failure_is_failed_not_empty_and_cron_failure_does_not_fail_other_sources() {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    let server_task = tokio::spawn(async move {
        for _ in 0..3 {
            let Some(IncomingMessage::Request { id, method, .. }) = server.recv().await else {
                panic!("expected projection request");
            };
            let response = match method.as_str() {
                "plugin/list" => Ok(json!({"hooks":[],"plugins":[]})),
                "mcp/list" => Ok(json!({"servers":[]})),
                "cron/list" => Err(AcpError::new(-32603, "cron read failed")),
                other => panic!("unexpected projection: {other}"),
            };
            server.send_response(id, response).await.expect(
                "first read failure is failed not empty and cron failure does not fail other sources: fixture task and request must complete successfully",
            );
        }
    });
    let mut services = SessionServices::default();
    let errors = super::query(&client, "session-a", &mut services).await;
    assert!(
        errors.plugin.is_none(),
        "cron/list 失败不得写成 plugin 失败"
    );
    assert!(errors.mcp.is_none(), "cron/list 失败不得写成 mcp 失败");
    assert!(services.mcp.init_phase == McpInitPhase::Ready);
    assert_eq!(services.cron.phase, super::CronProjectionPhase::Failed);
    assert!(services.cron.jobs.is_empty());
    assert!(
        services
            .cron
            .error
            .as_deref()
            .is_some_and(|error| error.contains("cron/list"))
    );
    server_task.await.expect(
        "first read failure is failed not empty and cron failure does not fail other sources: fixture task and request must complete successfully",
    );
}

#[tokio::test]
async fn disconnect_keeps_same_owner_data_but_marks_mcp_failed() {
    let (transport, _server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.close();
    let mut services = SessionServices::default();
    services.cron.phase = super::CronProjectionPhase::Ready;
    services.cron.jobs.push(CronJobSummary {
        id: "retained".into(),
        ..Default::default()
    });
    let errors = super::query(&client, "session-a", &mut services).await;
    assert!(errors.plugin.is_some());
    assert!(errors.mcp.is_some());
    assert_eq!(services.cron.jobs[0].id, "retained");
    assert_eq!(services.cron.phase, super::CronProjectionPhase::Stale);
    assert_eq!(services.mcp.init_phase, McpInitPhase::Failed);
}

#[test]
fn last_good_projection_is_scoped_to_session_generation_not_only_session_id() {
    let mut refresh = super::super::SlowSnapshotRefresh::default();
    refresh.reset_services(Some(("session-a".into(), 1)).as_ref());
    refresh.services.cron.phase = super::CronProjectionPhase::Ready;
    refresh.services.cron.jobs.push(CronJobSummary {
        id: "last-good".into(),
        ..Default::default()
    });
    refresh.reset_services(Some(("session-a".into(), 1)).as_ref());
    assert_eq!(refresh.services.cron.jobs.len(), 1);
    refresh.reset_services(Some(("session-a".into(), 2)).as_ref());
    assert!(refresh.services.cron.jobs.is_empty());
    assert_eq!(
        refresh.services.cron.phase,
        super::CronProjectionPhase::Unavailable,
        "新实例不得沿用上一实例的读取阶段"
    );
    refresh.services.cron.jobs.push(CronJobSummary::default());
    refresh.reset_services(Some(("session-b".into(), 2)).as_ref());
    assert!(refresh.services.cron.jobs.is_empty());
    refresh.services.cron.jobs.push(CronJobSummary::default());
    refresh.reset_services(None);
    assert!(refresh.services.cron.jobs.is_empty());
}

#[tokio::test]
async fn plugin_projection_keeps_writable_scope_and_read_only_entries_distinct() {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    let server_task = tokio::spawn(async move {
        for _ in 0..3 {
            let Some(IncomingMessage::Request { id, method, .. }) = server.recv().await else {
                panic!("expected service projection request");
            };
            let response = match method.as_str() {
                "plugin/list" => {
                    let plugins = [Some("user"), Some("project"), Some("local"), None]
                        .into_iter()
                        .map(|scope| {
                            json!({
                                "name":"fixture", "version":"1", "enabled":true,
                                "root":"/fixture", "description":"fixture", "marketplace":"tools",
                                "author":null, "skills_count":0, "commands_count":0,
                                "agents_count":0, "mcp_count":0, "source":"session",
                                "install_scope":scope, "toggle_supported":scope.is_some(),
                                "load_error":null,
                                "management_error":scope.is_none().then_some("no writable installation record")
                            })
                        })
                        .collect::<Vec<_>>();
                    json!({"plugins":plugins, "hooks":[]})
                }
                "mcp/list" => json!({"servers":[]}),
                "cron/list" => json!({"jobs":[]}),
                other => panic!("unexpected service request: {other}"),
            };
            server.send_response(id, Ok(response)).await.expect("plugin projection keeps writable scope and read only entries distinct: fixture task and request must complete successfully");
        }
    });
    let mut services = SessionServices::default();
    let errors = super::query(&client, "session-a", &mut services).await;
    assert!(errors.plugin.is_none() && errors.mcp.is_none());
    {
        let iteration_items =
            services
                .plugins
                .iter()
                .zip([Some("user"), Some("project"), Some("local"), None]);
        for (entry, scope) in iteration_items {
            assert_eq!(entry.install_scope.as_deref(), scope);
            assert_eq!(entry.toggle_supported, Some(scope.is_some()));
            assert_eq!(entry.management_error.is_some(), scope.is_none());
        }
    }
    assert_eq!(services.plugins.len(), 4);
    server_task.await.expect("plugin projection keeps writable scope and read only entries distinct: fixture task and request must complete successfully");
}

#[test]
fn test_mcp_management_projection_needs_connection_and_server_capabilities() {
    let value = json!({"servers":[
        {"name":"plugin:docs", "transport":"stdio", "connectionStatus":"connected", "oauthStatus":"none", "toolsCount":0, "control":{"restart":true,"stop":true,"unavailableReason":null}},
        {"name":"workspace", "transport":"stdio", "connectionStatus":"connected", "oauthStatus":"none", "toolsCount":0, "control":{"restart":false,"stop":false,"unavailableReason":"builtin"}},
        {"name":"legacy", "transport":"http", "connectionStatus":"connected", "oauthStatus":"none", "toolsCount":0}
    ]});
    let (_, servers) = super::decode_mcp(value.clone(), true).expect("mcp management projection needs connection and server capabilities: the decode_mcp fixture operation uses valid inputs");
    assert!(servers[0].control.restart && servers[0].control.stop);
    assert!(!servers[1].control.restart && !servers[1].control.stop);
    assert_eq!(
        servers[1].control.unavailable_reason.as_deref(),
        Some("builtin")
    );
    assert!(!servers[2].control.restart && !servers[2].control.stop);
    let (_, servers) = super::decode_mcp(value, false).expect("mcp management projection needs connection and server capabilities: the decode_mcp fixture operation uses valid inputs");
    assert!(
        servers
            .iter()
            .all(|server| !server.control.restart && !server.control.stop)
    );
    assert_eq!(
        servers[0].control.unavailable_reason.as_deref(),
        Some("capability_not_negotiated")
    );
}

#[tokio::test]
async fn plugin_and_mcp_failure_do_not_fail_cron() {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    let server_task = tokio::spawn(async move {
        for _ in 0..3 {
            let Some(IncomingMessage::Request { id, method, .. }) = server.recv().await else {
                panic!("expected projection request");
            };
            let response = match method.as_str() {
                "plugin/list" => Err(AcpError::new(-32601, "plugin unavailable")),
                "mcp/list" => Err(AcpError::new(-32601, "mcp unavailable")),
                "cron/list" => Ok(
                    json!({"jobs":[{"id":"job-a","expression":"*/5 * * * *","prompt":"p","enabled":true,"next_fire":null}]}),
                ),
                other => panic!("unexpected projection: {other}"),
            };
            server.send_response(id, response).await.expect(
                "plugin and mcp failure do not fail cron: fixture task and request must complete successfully",
            );
        }
    });
    let mut services = SessionServices::default();
    let errors = super::query(&client, "session-a", &mut services).await;
    assert!(errors.plugin.is_some() && errors.mcp.is_some());
    assert_eq!(
        services.cron.phase,
        super::CronProjectionPhase::Ready,
        "其它来源失败不能证明 Cron 失败"
    );
    assert_eq!(services.cron.jobs.len(), 1);
    assert!(services.cron.error.is_none());
    server_task.await.expect(
        "plugin and mcp failure do not fail cron: fixture task and request must complete successfully",
    );
}

#[test]
#[serial]
fn periodic_failure_keeps_newer_published_jobs_but_marks_stale() {
    let published = crate::kit::atoms::CronProjection {
        phase: crate::kit::atoms::CronProjectionPhase::Ready,
        error: None,
        session_id: "session-a".into(),
        bridge_reset: 3,
    };
    let published_jobs = vec![CronJobSummary {
        id: "newer".into(),
        ..Default::default()
    }];
    let mut observation = super::CronObservation {
        phase: super::CronProjectionPhase::Stale,
        jobs: vec![CronJobSummary {
            id: "older".into(),
            ..Default::default()
        }],
        error: Some("cron/list: boom".into()),
        capability_unsupported: false,
    };
    super::merge_published_cron(
        &mut observation,
        &published,
        &published_jobs,
        "session-a",
        3,
    );
    assert_eq!(
        observation.jobs[0].id, "newer",
        "显示不得回退到更旧的成功列表"
    );
    assert_eq!(
        observation.phase,
        super::CronProjectionPhase::Stale,
        "能通过修订门的本批失败必须标为过期并报告本次失败，不能把失败藏进 Ready"
    );
    assert_eq!(observation.error.as_deref(), Some("cron/list: boom"));

    // 已发布的 Stale 只读值同样可能比周期缓存新（按需重读失败后保留的列表）。
    let stale_published = crate::kit::atoms::CronProjection {
        phase: crate::kit::atoms::CronProjectionPhase::Stale,
        error: Some("cron/list: timeout".into()),
        session_id: "session-a".into(),
        bridge_reset: 3,
    };
    let mut stale_local = super::CronObservation {
        phase: super::CronProjectionPhase::Stale,
        jobs: vec![CronJobSummary {
            id: "older".into(),
            ..Default::default()
        }],
        error: Some("cron/list: boom".into()),
        capability_unsupported: false,
    };
    super::merge_published_cron(
        &mut stale_local,
        &stale_published,
        &published_jobs,
        "session-a",
        3,
    );
    assert_eq!(
        stale_local.jobs[0].id, "newer",
        "可读的过期发布值也不得被更旧的缓存覆盖"
    );
    assert_eq!(stale_local.phase, super::CronProjectionPhase::Stale);
    assert!(stale_local.error.is_some());

    // 另一个会话实例的发布值不得被采用。
    let mut other = super::CronObservation {
        phase: super::CronProjectionPhase::Failed,
        jobs: Vec::new(),
        error: Some("cron/list: boom".into()),
        capability_unsupported: false,
    };
    super::merge_published_cron(&mut other, &published, &published_jobs, "session-b", 3);
    assert!(other.jobs.is_empty());
    assert_eq!(other.phase, super::CronProjectionPhase::Failed);

    // 本轮查询成功时本地值最新，不合并。
    let mut ready = super::CronObservation {
        phase: super::CronProjectionPhase::Ready,
        jobs: vec![CronJobSummary {
            id: "local".into(),
            ..Default::default()
        }],
        error: None,
        capability_unsupported: false,
    };
    super::merge_published_cron(&mut ready, &published, &published_jobs, "session-a", 3);
    assert_eq!(ready.jobs[0].id, "local");
}

/// 不可用观察值不参与合并：它没有失败原因，不能把已发布值变成「过期 + 空 detail」。
#[test]
#[serial]
fn unavailable_observation_does_not_merge_into_stale() {
    let published = crate::kit::atoms::CronProjection {
        phase: crate::kit::atoms::CronProjectionPhase::Ready,
        error: None,
        session_id: "session-a".into(),
        bridge_reset: 3,
    };
    let published_jobs = vec![CronJobSummary {
        id: "job-a".into(),
        ..Default::default()
    }];
    for phase in [
        super::CronProjectionPhase::Unavailable,
        super::CronProjectionPhase::Loading,
    ] {
        let mut observation = super::CronObservation {
            phase,
            jobs: Vec::new(),
            error: None,
            capability_unsupported: false,
        };
        super::merge_published_cron(
            &mut observation,
            &published,
            &published_jobs,
            "session-a",
            3,
        );
        assert!(observation.jobs.is_empty(), "{phase:?} 不得承接计划列表");
        assert_eq!(observation.phase, phase, "{phase:?} 不得被改成过期");
        assert!(observation.error.is_none(), "不得产出无原因的过期状态");
    }
}

/// `Stale` 必须有本来源原因：已发布值没有原因时也要补上明确说明。
#[test]
#[serial]
fn merged_stale_always_carries_a_reason() {
    let published = crate::kit::atoms::CronProjection {
        phase: crate::kit::atoms::CronProjectionPhase::Stale,
        error: None,
        session_id: "session-a".into(),
        bridge_reset: 3,
    };
    let mut observation = super::CronObservation {
        phase: super::CronProjectionPhase::Failed,
        jobs: Vec::new(),
        error: None,
        capability_unsupported: false,
    };
    super::merge_published_cron(&mut observation, &published, &[], "session-a", 3);
    assert_eq!(observation.phase, super::CronProjectionPhase::Stale);
    assert!(
        observation
            .error
            .as_deref()
            .is_some_and(|reason| !reason.trim().is_empty()),
        "过期状态必须带明确原因，不能渲染成空的『读取失败：』"
    );
}

/// `-32601` 是能力关闭，不是读取失败：进入不可用、撤下旧值，并在同一实例内停止重发。
#[tokio::test]
async fn capability_unsupported_is_unavailable_and_stops_periodic_retry() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    let cron_requests = Arc::new(AtomicUsize::new(0));
    let counter = cron_requests.clone();
    let server_task = tokio::spawn(async move {
        while let Some(IncomingMessage::Request { id, method, .. }) = server.recv().await {
            let response = match method.as_str() {
                "plugin/list" => Ok(json!({"hooks":[],"plugins":[]})),
                "mcp/list" => Ok(json!({"servers":[]})),
                "cron/list" => {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Err(AcpError::new(-32601, "session cron capability unsupported"))
                }
                other => panic!("unexpected projection: {other}"),
            };
            server
                .send_response(id, response)
                .await
                .expect("capability fixture must answer each request");
        }
    });
    let mut services = SessionServices::default();
    let errors = super::query(&client, "session-a", &mut services).await;
    assert!(errors.plugin.is_none() && errors.mcp.is_none());
    assert_eq!(
        services.cron.phase,
        super::CronProjectionPhase::Unavailable,
        "能力关闭必须映射为不可用，而不是 Failed"
    );
    assert!(services.cron.jobs.is_empty(), "不可用时不得保留计划列表");
    assert!(services.cron.error.is_none(), "不可用不是读取失败");
    assert!(services.cron.capability_unsupported);

    // 第二轮采样：只查询其它来源，不再重发 cron/list。
    let errors = super::query(&client, "session-a", &mut services).await;
    assert!(errors.plugin.is_none() && errors.mcp.is_none());
    assert_eq!(services.cron.phase, super::CronProjectionPhase::Unavailable);
    assert_eq!(
        cron_requests.load(Ordering::SeqCst),
        1,
        "能力关闭后不得周期重试 cron/list"
    );
    client.close();
    server_task
        .await
        .expect("capability fixture exits with the client");
}

/// 能力事实按发布纪元定序：更早发起的成功结果不得清掉更新的拒绝。
///
/// 场景：周期批捕获纪元 E，期间按需重读领取 E+1 并记录 `-32601`；周期批随后成功。
/// 记录（E+1）比本批（E）新，必须保留——否则下一 tick 会多发一次 `cron/list`
/// 才重新判定。只有不比记录旧的成功才能清除（自愈仍由下一次成功完成）。
#[test]
#[serial]
fn older_success_does_not_clear_a_newer_capability_denial() {
    let _guard = DenialSnapshot::install();
    let identity = ("session-denial".to_string(), 4);
    let bridge_reset = 11;
    super::mark_cron_capability_denied(&identity, bridge_reset, 9);

    assert!(
        !super::clear_cron_capability_denied_up_to(8),
        "更早发起的成功结果不得清除记录"
    );
    assert!(
        super::cron_capability_denied(&identity, bridge_reset),
        "更新的拒绝必须保留"
    );

    assert!(super::clear_cron_capability_denied_up_to(9));
    assert!(!super::cron_capability_denied(&identity, bridge_reset));
    assert!(
        super::clear_cron_capability_denied_up_to(10),
        "没有记录时清除是幂等的"
    );
}

/// 能力事实的保存/恢复：避免影响同线程后续用例。
struct DenialSnapshot(Option<super::CapabilityDenial>);

impl DenialSnapshot {
    fn install() -> Self {
        let previous = super::snapshot_cron_capability_denied();
        super::clear_cron_capability_denied();
        Self(previous)
    }
}

impl Drop for DenialSnapshot {
    fn drop(&mut self) {
        super::restore_cron_capability_denied(self.0.take());
    }
}

/// 会话边界的 Cron 撤下步骤：列表、阶段、错误、能力事实与计数同步清空。
///
/// `project_session_boundary` 调用同一函数；这里直接验证该步骤，避免为一条断言
/// 改动边界负责的全部进程级状态。
#[test]
#[serial]
fn cron_boundary_withdrawal_clears_capability_denial_and_counts() {
    let _guard = CronBoundaryGuard::install();
    let bridge_reset = 77;
    let identity = ("capability-boundary".to_string(), 21);
    super::mark_cron_capability_denied(
        &identity,
        bridge_reset,
        super::super::claim_cron_query_seq(),
    );
    *crate::kit::atoms::CRON_JOBS.state().write() = vec![CronJobSummary {
        id: "job-a".into(),
        ..Default::default()
    }];
    crate::kit::atoms::CRON_PROJECTION.set(crate::kit::atoms::CronProjection {
        phase: crate::kit::atoms::CronProjectionPhase::Ready,
        error: None,
        session_id: identity.0.clone(),
        bridge_reset,
    });
    {
        let handle = crate::kit::atoms::SERVICE_SNAPSHOT.state();
        let mut snapshot = handle.write();
        snapshot.cron_total = 1;
        snapshot.cron_enabled = 1;
    }
    crate::kit::atoms::CRON_LOCATE_JOB_ID.set(Some("job-a".into()));
    crate::kit::atoms::CRON_ACTION_ERROR.set(Some("boom".into()));
    crate::kit::atoms::PLUGIN_PROJECTION_ERROR.set(Some("plugin/list: boom".into()));
    crate::kit::atoms::MCP_PROJECTION_ERROR.set(Some("mcp/list: boom".into()));

    // 边界前发出、尚未返回的查询：它的起始序号必须在边界后被判为过期。
    let in_flight = super::super::claim_cron_query_seq();
    crate::kit::session_boundary::withdraw_cron_session_state(
        "capability-boundary",
        bridge_reset + 1,
    );

    assert!(
        super::super::cron_published_seq() >= in_flight,
        "边界撤下必须使所有在途查询失效：已发布序号推进到当前查询序号之后"
    );

    assert!(
        !super::cron_capability_denied(&identity, bridge_reset),
        "边界后的新实例必须重新判定能力，不能沿用上一实例的否定记录"
    );
    assert!(crate::kit::atoms::CRON_JOBS.state().read().is_empty());
    let projection = crate::kit::atoms::CRON_PROJECTION.state().read().clone();
    assert_eq!(
        projection.phase,
        crate::kit::atoms::CronProjectionPhase::Loading
    );
    assert_eq!(projection.session_id, "capability-boundary");
    assert_eq!(projection.bridge_reset, bridge_reset + 1);
    assert!(
        crate::kit::atoms::CRON_LOCATE_JOB_ID
            .state()
            .read()
            .is_none()
    );
    assert!(
        crate::kit::atoms::CRON_ACTION_ERROR
            .state()
            .read()
            .is_none()
    );
    assert!(
        crate::kit::atoms::PLUGIN_PROJECTION_ERROR
            .state()
            .read()
            .is_none()
    );
    assert!(
        crate::kit::atoms::MCP_PROJECTION_ERROR
            .state()
            .read()
            .is_none()
    );
    let snapshot = crate::kit::atoms::SERVICE_SNAPSHOT.state().read().clone();
    assert_eq!((snapshot.cron_total, snapshot.cron_enabled), (0, 0));
}

/// 保存/恢复 `withdraw_cron_session_state` 触碰的全局状态（含能力否定记录）。
struct CronBoundaryGuard {
    jobs: Vec<CronJobSummary>,
    projection: crate::kit::atoms::CronProjection,
    locate: Option<String>,
    action_error: Option<String>,
    plugin_error: Option<String>,
    mcp_error: Option<String>,
    cron_total: usize,
    cron_enabled: usize,
    denial: Option<super::CapabilityDenial>,
}

impl CronBoundaryGuard {
    fn install() -> Self {
        let snapshot = crate::kit::atoms::SERVICE_SNAPSHOT.state().read().clone();
        Self {
            jobs: crate::kit::atoms::CRON_JOBS.state().read().clone(),
            projection: crate::kit::atoms::CRON_PROJECTION.state().read().clone(),
            locate: crate::kit::atoms::CRON_LOCATE_JOB_ID.state().read().clone(),
            action_error: crate::kit::atoms::CRON_ACTION_ERROR.state().read().clone(),
            plugin_error: crate::kit::atoms::PLUGIN_PROJECTION_ERROR
                .state()
                .read()
                .clone(),
            mcp_error: crate::kit::atoms::MCP_PROJECTION_ERROR
                .state()
                .read()
                .clone(),
            cron_total: snapshot.cron_total,
            cron_enabled: snapshot.cron_enabled,
            denial: super::snapshot_cron_capability_denied(),
        }
    }
}

impl Drop for CronBoundaryGuard {
    fn drop(&mut self) {
        *crate::kit::atoms::CRON_JOBS.state().write() = std::mem::take(&mut self.jobs);
        crate::kit::atoms::CRON_PROJECTION.set(self.projection.clone());
        *crate::kit::atoms::CRON_LOCATE_JOB_ID.state().write() = self.locate.take();
        crate::kit::atoms::CRON_ACTION_ERROR.set(self.action_error.take());
        crate::kit::atoms::PLUGIN_PROJECTION_ERROR.set(self.plugin_error.take());
        crate::kit::atoms::MCP_PROJECTION_ERROR.set(self.mcp_error.take());
        let handle = crate::kit::atoms::SERVICE_SNAPSHOT.state();
        let mut snapshot = handle.write();
        snapshot.cron_total = self.cron_total;
        snapshot.cron_enabled = self.cron_enabled;
        drop(snapshot);
        super::restore_cron_capability_denied(self.denial.take());
    }
}
