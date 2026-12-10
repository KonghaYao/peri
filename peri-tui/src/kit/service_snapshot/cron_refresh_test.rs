//! 按需重读的测试接缝与状态发布回归：失败必须可见，可读值降级为过期。

use std::cell::Cell;

thread_local! {
    static REFRESH_REQUESTS: Cell<u32> = const { Cell::new(0) };
    static ARMED: Cell<bool> = const { Cell::new(false) };
}

/// 测试接缝：接管一次重试请求并记录；未接管时返回 false（走真实发送分支）。
pub(super) fn intercept_refresh() -> bool {
    if !ARMED.with(Cell::get) {
        return false;
    }
    REFRESH_REQUESTS.with(|count| count.set(count.get() + 1));
    true
}

/// 重试请求记录器：安装期间不真正调用 ACP。
pub struct RefreshGuard;

impl RefreshGuard {
    pub fn install() -> Self {
        ARMED.with(|armed| armed.set(true));
        REFRESH_REQUESTS.with(|count| count.set(0));
        Self
    }

    pub fn requests() -> u32 {
        REFRESH_REQUESTS.with(Cell::get)
    }
}

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        ARMED.with(|armed| armed.set(false));
        REFRESH_REQUESTS.with(|count| count.set(0));
    }
}
use super::*;
use serial_test::serial;

use crate::kit::atoms::ACTIVE_SESSION_ID;
use crate::kit::atoms::BRIDGE_RESET_COUNTER;
use crate::kit::atoms::CRON_JOBS;
use crate::kit::atoms::CRON_PROJECTION;
use crate::kit::atoms::CronJobSummary;
use crate::kit::atoms::CronProjection;
use crate::kit::atoms::CronProjectionPhase;

/// 全局 atoms 的保存/恢复。
struct AtomsGuard {
    jobs: Vec<CronJobSummary>,
    projection: CronProjection,
    session: String,
    reset: u64,
    denial: Option<super::super::session_services::CapabilityDenial>,
}

impl AtomsGuard {
    fn install() -> Self {
        let guard = Self {
            jobs: CRON_JOBS.state().read().clone(),
            projection: CRON_PROJECTION.state().read().clone(),
            session: ACTIVE_SESSION_ID.state().read().clone(),
            reset: BRIDGE_RESET_COUNTER.get(),
            denial: super::super::session_services::snapshot_cron_capability_denied(),
        };
        CRON_JOBS.state().write().clear();
        CRON_PROJECTION.set(CronProjection::default());
        ACTIVE_SESSION_ID.set("session-a".into());
        guard
    }
}

impl Drop for AtomsGuard {
    fn drop(&mut self) {
        *CRON_JOBS.state().write() = std::mem::take(&mut self.jobs);
        CRON_PROJECTION.set(self.projection.clone());
        ACTIVE_SESSION_ID.set(std::mem::take(&mut self.session));
        BRIDGE_RESET_COUNTER.set(self.reset);
        super::super::session_services::restore_cron_capability_denied(self.denial.take());
    }
}

async fn closed_client() -> AcpTuiClient {
    let (transport, _server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test("session-a", false);
    client.close();
    client
}

#[tokio::test]
#[serial]
async fn failed_reread_publishes_the_failure_state() {
    let _guard = AtomsGuard::install();
    let client = closed_client().await;
    let identity = client
        .stable_session_identity()
        .expect("forced identity is available");
    let result =
        super::refresh_cron_projection(&client, &identity, BRIDGE_RESET_COUNTER.get()).await;
    assert!(result.is_err(), "传输错误必须返回给调用方");
    let projection = CRON_PROJECTION.state().read().clone();
    assert_eq!(
        projection.phase,
        CronProjectionPhase::Failed,
        "失败的重试必须发布失败状态，而不是保留旧状态"
    );
    assert!(
        projection
            .error
            .as_deref()
            .is_some_and(|error| error.contains("cron/list")),
        "失败原因必须可见: {projection:?}"
    );
    assert_eq!(projection.session_id, "session-a");
    assert!(CRON_JOBS.state().read().is_empty());
}

#[tokio::test]
#[serial]
async fn failed_reread_keeps_same_scope_readable_value_as_stale() {
    let _guard = AtomsGuard::install();
    *CRON_JOBS.state().write() = vec![CronJobSummary {
        id: "job-a".into(),
        expression: "5 1 * * *".into(),
        enabled: true,
        ..Default::default()
    }];
    CRON_PROJECTION.set(CronProjection {
        phase: CronProjectionPhase::Ready,
        error: None,
        session_id: "session-a".into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    });
    let client = closed_client().await;
    let identity = client
        .stable_session_identity()
        .expect("forced identity is available");
    let result =
        super::refresh_cron_projection(&client, &identity, BRIDGE_RESET_COUNTER.get()).await;
    assert!(result.is_err());
    let projection = CRON_PROJECTION.state().read().clone();
    assert_eq!(projection.phase, CronProjectionPhase::Stale);
    assert_eq!(
        CRON_JOBS.state().read()[0].id,
        "job-a",
        "同作用域的只读值必须保留"
    );
}

/// 迟到的旧实例重读成功不得清除新实例的能力否定记录。
#[tokio::test]
#[serial]
async fn stale_successful_reread_does_not_clear_the_new_capability_fact() {
    use peri_acp::transport::AcpTransport;
    use peri_acp::transport::types::IncomingMessage;

    let _guard = AtomsGuard::install();
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test("session-a", false);
    let old_identity = client
        .stable_session_identity()
        .expect("forced identity is available");
    let old_reset = BRIDGE_RESET_COUNTER.get();
    let new_identity = ("session-b".to_string(), old_identity.1 + 1);
    super::super::session_services::mark_cron_capability_denied(
        &new_identity,
        old_reset + 1,
        super::super::claim_cron_query_seq(),
    );

    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    let server_task = tokio::spawn(async move {
        let mut entered_tx = Some(entered_tx);
        let mut reply_rx = Some(reply_rx);
        while let Some(IncomingMessage::Request { id, method, .. }) = server.recv().await {
            if method == "cron/list" {
                if let Some(entered) = entered_tx.take() {
                    entered.send(()).ok();
                }
                if let Some(reply) = reply_rx.take() {
                    reply.await.ok();
                }
                server
                    .send_response(id, Ok(serde_json::json!({"jobs": []})))
                    .await
                    .expect("stale success fixture must answer the reread");
            }
        }
    });
    let refresh = tokio::spawn({
        let client = client.clone();
        async move { super::refresh_cron_projection(&client, &old_identity, old_reset).await }
    });
    entered_rx
        .await
        .expect("reread request reaches the fixture");
    // 请求在途时切到新实例：旧实例的成功结果不再属于当前实例。
    ACTIVE_SESSION_ID.set("session-b".into());
    BRIDGE_RESET_COUNTER.set(old_reset + 1);
    reply_tx
        .send(())
        .expect("fixture waits for the reply signal");
    let _ = refresh
        .await
        .expect("stale reread task completes without panicking");

    assert!(
        super::super::session_services::cron_capability_denied(&new_identity, old_reset + 1),
        "迟到的旧实例成功结果不得清除新实例的能力事实"
    );
    assert_ne!(
        CRON_PROJECTION.state().read().session_id,
        "session-a",
        "迟到的旧实例结果不得发布"
    );
    client.close();
    server_task
        .await
        .expect("stale success fixture completes when the client closes");
}

/// `-32601` 不是读取失败：能力关闭/失权时进入不可用、撤下旧值，也不提供重试。
#[tokio::test]
#[serial]
async fn capability_unsupported_reread_publishes_unavailable_and_withdraws_values() {
    use peri_acp::transport::AcpTransport;
    use peri_acp::transport::types::AcpError;
    use peri_acp::transport::types::IncomingMessage;

    let _guard = AtomsGuard::install();
    *CRON_JOBS.state().write() = vec![CronJobSummary {
        id: "job-a".into(),
        enabled: true,
        ..Default::default()
    }];
    CRON_PROJECTION.set(CronProjection {
        phase: CronProjectionPhase::Ready,
        error: None,
        session_id: "session-a".into(),
        bridge_reset: BRIDGE_RESET_COUNTER.get(),
    });
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test("session-a", false);
    let server_task = tokio::spawn(async move {
        while let Some(IncomingMessage::Request { id, method, .. }) = server.recv().await {
            if method == "cron/list" {
                server
                    .send_response(
                        id,
                        Err(AcpError::new(-32601, "session cron capability unsupported")),
                    )
                    .await
                    .expect("capability fixture must answer the reread");
            }
        }
    });
    let identity = client
        .stable_session_identity()
        .expect("forced identity is available");
    let result =
        super::refresh_cron_projection(&client, &identity, BRIDGE_RESET_COUNTER.get()).await;
    assert!(result.is_err(), "失败仍要返回给重试调用方");
    let projection = CRON_PROJECTION.state().read().clone();
    assert_eq!(
        projection.phase,
        CronProjectionPhase::Unavailable,
        "能力关闭必须进入不可用，而不是读取失败"
    );
    assert!(projection.error.is_none(), "不可用不是失败，没有失败原因");
    assert!(
        CRON_JOBS.state().read().is_empty(),
        "失权后旧计划值必须撤下"
    );
    assert!(
        super::super::session_services::cron_capability_denied(
            &identity,
            BRIDGE_RESET_COUNTER.get()
        ),
        "能力关闭必须写入共享事实，周期采样据此停止重发"
    );
    client.close();
    server_task
        .await
        .expect("capability fixture completes when the client closes");
}

/// 被发布门拒绝的能力批次不得留下否定事实：否定与发布原子地一起丢弃。
#[tokio::test]
#[serial]
async fn rejected_capability_batch_leaves_no_capability_fact() {
    let _guard = AtomsGuard::install();
    let client = closed_client().await;
    let identity = client
        .stable_session_identity()
        .expect("forced identity is available");
    let bridge_reset = BRIDGE_RESET_COUNTER.get();
    let ready = CronProjection {
        phase: CronProjectionPhase::Ready,
        error: None,
        session_id: identity.0.clone(),
        bridge_reset,
    };
    CRON_PROJECTION.set(ready.clone());
    // 本批在更新的查询之前发起；更新的查询已经通过发布门。
    let stale = super::super::claim_cron_query_seq();
    let newer = super::super::claim_cron_query_seq();
    super::super::accept_cron_query_seq(newer);
    let expected = super::super::commit::ProjectionIdentity {
        active_cwd: super::ACTIVE_EXECUTION_CWD.state().read().clone(),
        session_id: identity.0.clone(),
        session_generation: Some(identity.clone()),
        scope: super::THREAD_BROWSER_SCOPE.get(),
        archived: super::THREAD_BROWSER_ARCHIVED.get(),
        page_count: super::THREAD_LIST_PAGE_COUNT.get(),
        bridge_reset,
        mcp_revision: super::super::mcp_revision(),
        cron_query_seq: stale,
    };

    assert!(
        !super::super::commit::publish_cron_capability_denied(Some(&client), &expected),
        "更早发起的能力批次必须被发布门拒绝"
    );
    assert!(
        !super::super::session_services::cron_capability_denied(&identity, bridge_reset),
        "被拒绝的批次不得留下任何持久副作用"
    );
    assert_eq!(
        *CRON_PROJECTION.state().read(),
        ready,
        "被拒绝的批次不得撤下当前可读视图"
    );
    client.close();
}
