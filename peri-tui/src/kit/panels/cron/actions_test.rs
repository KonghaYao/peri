use super::ACTIVE_SESSION_ID;
use super::AcpTuiClient;
use super::BRIDGE_RESET_COUNTER;
use super::CRON_ACTION_ERROR;
use super::OperationTicket;
use super::i18n;
use super::json;

use peri_acp::transport::AcpTransport;
use peri_acp::transport::types::AcpError;
use peri_acp::transport::types::IncomingMessage;

use serial_test::serial;
use std::cell::RefCell;

thread_local! {
    static REQUESTS: RefCell<Option<Vec<OperationTicket>>> = const { RefCell::new(None) };
    static REREADS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static REREAD_ARMED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static GATES: RefCell<Option<ratatui_kit::prelude::State<super::ActionGates>>> = const { RefCell::new(None) };
}

/// 测试接缝：接管一次结果未知后的回读，不真正发起 RPC。
pub(super) fn intercept_reread() -> bool {
    if !REREAD_ARMED.with(std::cell::Cell::get) {
        return false;
    }
    REREADS.with(|count| count.set(count.get() + 1));
    true
}

fn rereads() -> u32 {
    REREADS.with(std::cell::Cell::get)
}

pub(super) fn intercept_request(ticket: &OperationTicket) -> bool {
    REQUESTS.with(|requests| {
        let mut requests = requests.borrow_mut();
        let Some(requests) = requests.as_mut() else {
            return false;
        };
        requests.push(ticket.clone());
        true
    })
}

struct ScopeGuard {
    session: String,
    reset: u64,
    error: Option<String>,
    notice: Option<crate::kit::atoms::Notification>,
}

impl ScopeGuard {
    fn install() -> Self {
        let guard = Self {
            session: ACTIVE_SESSION_ID.state().read().clone(),
            reset: BRIDGE_RESET_COUNTER.get(),
            error: CRON_ACTION_ERROR.state().read().clone(),
            notice: crate::kit::atoms::NOTIFICATION.state().write().take(),
        };
        ACTIVE_SESSION_ID.set("session-a".to_string());
        CRON_ACTION_ERROR.set(None);
        REQUESTS.with(|requests| *requests.borrow_mut() = Some(Vec::new()));
        REREADS.with(|count| count.set(0));
        REREAD_ARMED.with(|armed| armed.set(true));
        guard
    }
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        ACTIVE_SESSION_ID.set(std::mem::take(&mut self.session));
        BRIDGE_RESET_COUNTER.set(self.reset);
        CRON_ACTION_ERROR.set(self.error.take());
        crate::kit::atoms::NOTIFICATION.set(self.notice.take());
        REQUESTS.with(|requests| *requests.borrow_mut() = None);
        REREAD_ARMED.with(|armed| armed.set(false));
        REREADS.with(|count| count.set(0));
    }
}

#[tokio::test]
#[serial]
async fn duplicate_target_dispatch_has_one_pending_request() {
    let _guard = ScopeGuard::install();
    let (transport, _server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test("session-a", false);
    super::super::tests::mount_panel_frames(2, move |frame, panel| {
        if frame != 1 {
            return;
        }
        let scope = super::current_scope();
        for method in ["cron/remove", "cron/toggle"] {
            super::dispatch_with_client(
                client.clone().into(),
                method,
                "job-a",
                scope.clone(),
                panel.action_gates,
            );
        }
        assert_eq!(
            REQUESTS.with(|requests| requests.borrow().as_ref().expect("duplicate target dispatch has one pending request: the fixture must retain its expected variant").len()),
            1
        );
        assert!(panel.action_gates.read()["job-a"].is_pending());
    });
}

#[test]
#[serial]
fn stale_scope_or_reset_completion_does_not_publish() {
    let _guard = ScopeGuard::install();
    for change_session in [false, true] {
        super::super::tests::mount_panel_frames(2, move |frame, panel| {
            if frame != 1 {
                return;
            }
            let ticket = panel
                .action_gates
                .write()
                .entry("job-a".into())
                .or_default()
                .begin(super::current_scope());
            CRON_ACTION_ERROR.set(Some("current error".into()));
            if change_session {
                ACTIVE_SESSION_ID.set("session-b".into());
            } else {
                BRIDGE_RESET_COUNTER.set(BRIDGE_RESET_COUNTER.get() + 1);
            }
            // 新帧尚未运行时也应拒收，不能依赖 effect 的时序。
            assert!(!super::complete(
                panel.action_gates,
                &ticket,
                "job-a",
                Err(AcpError::new(-32603, "late failure"))
            ));
            assert_eq!(
                CRON_ACTION_ERROR.state().read().clone().as_deref(),
                Some("current error")
            );
            assert!(crate::kit::atoms::NOTIFICATION.state().read().is_none());
            super::reset_scope(&mut panel.action_gates.write(), super::current_scope());
            assert!(ticket.is_cancelled());
            assert!(!super::complete(
                panel.action_gates,
                &ticket,
                "job-a",
                Ok(())
            ));
            assert_eq!(
                CRON_ACTION_ERROR.state().read().clone().as_deref(),
                Some("current error")
            );
        });
    }
}

#[tokio::test]
#[serial]
async fn dispatch_without_session_keeps_existing_no_session_hint() {
    let _guard = ScopeGuard::install();
    let (transport, _server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    super::super::tests::mount_panel_frames(2, move |frame, panel| {
        if frame != 1 {
            return;
        }
        super::dispatch_with_client(
            client.clone().into(),
            "cron/toggle",
            "job-a",
            super::current_scope(),
            panel.action_gates,
        );
        assert_eq!(
            CRON_ACTION_ERROR.state().read().as_deref(),
            Some(i18n::tr("panel-cron-no-session").as_str())
        );
        assert!(REQUESTS.with(|requests| requests.borrow().as_ref().expect("dispatch without session keeps existing no session hint: the fixture must retain its expected variant").is_empty()));
        assert!(panel.action_gates.read().is_empty());
    });
}

#[test]
#[serial]
fn completed_ticket_cannot_publish_over_next_request() {
    let _guard = ScopeGuard::install();
    super::super::tests::mount_panel_frames(2, |frame, panel| {
        if frame != 1 {
            return;
        }
        let old = panel
            .action_gates
            .write()
            .entry("job-a".into())
            .or_default()
            .begin(super::current_scope());
        assert!(super::complete(panel.action_gates, &old, "job-a", Ok(())));
        super::reset_scope(&mut panel.action_gates.write(), super::current_scope());
        let next = panel
            .action_gates
            .write()
            .get_mut("job-a")
            .expect("completed ticket cannot publish over next request: fixture must contain the requested entry")
            .begin(super::current_scope());
        CRON_ACTION_ERROR.set(Some("keep".into()));
        assert!(!super::complete(panel.action_gates, &old, "job-a", Ok(())));
        assert!(panel.action_gates.read()["job-a"].is_pending());
        assert_eq!(CRON_ACTION_ERROR.state().read().as_deref(), Some("keep"));
        assert!(super::complete(
            panel.action_gates,
            &next,
            "job-a",
            Err(AcpError::new(-32603, "failure"))
        ));
        assert!(
            CRON_ACTION_ERROR
                .state()
                .read()
                .as_ref()
                .expect("completed ticket cannot publish over next request: the fixture storage and layout must support the requested operation")
                .contains("failure")
        );
    });
}

#[test]
#[serial]
fn cancelled_ticket_cannot_clear_existing_error() {
    let _guard = ScopeGuard::install();
    super::super::tests::mount_panel_frames(2, |frame, panel| {
        if frame != 1 {
            return;
        }
        let ticket = panel
            .action_gates
            .write()
            .entry("job-a".into())
            .or_default()
            .begin(super::current_scope());
        panel
            .action_gates
            .write()
            .get_mut("job-a")
            .expect("cancelled ticket cannot clear existing error: fixture must contain the requested entry")
            .cancel();
        CRON_ACTION_ERROR.set(Some("keep".into()));
        assert!(!super::complete(
            panel.action_gates,
            &ticket,
            "job-a",
            Ok(())
        ));
        assert_eq!(
            CRON_ACTION_ERROR.state().read().clone().as_deref(),
            Some("keep")
        );
    });
}

#[tokio::test]
async fn mutations_send_session_and_job_identity_and_surface_server_failure() {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test("session-a", false);
    let identity = client.stable_session_identity().expect("mutations send session and job identity and surface server failure: the stable_session_identity fixture operation uses valid inputs");
    let server_task = tokio::spawn(async move {
        for expected in ["cron/toggle", "cron/remove"] {
            let Some(IncomingMessage::Request { id, method, params }) = server.recv().await else {
                panic!("expected cron wire request");
            };
            assert_eq!(method, expected);
            assert_eq!(params, json!({"sessionId":"session-a","id":"job-a"}));
            let response = if expected == "cron/toggle" {
                Ok(json!({"id":"job-a","success":true}))
            } else {
                Err(AcpError::new(-32602, "job not found"))
            };
            server.send_response(id, response).await.expect("mutations send session and job identity and surface server failure: fixture task and request must complete successfully");
        }
    });
    super::request(&client, &identity, "cron/toggle", "job-a")
        .await
        .expect("mutations send session and job identity and surface server failure: fixture task and request must complete successfully");
    assert_eq!(
        super::request(&client, &identity, "cron/remove", "job-a")
            .await
            .expect_err("mutations send session and job identity and surface server failure: the invalid fixture must be rejected")
            .code,
        -32602
    );
    server_task.await.expect("mutations send session and job identity and surface server failure: fixture task and request must complete successfully");
}

#[tokio::test]
async fn stale_generation_is_rejected_before_sending_even_for_same_session() {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test("session-a", false);
    let mut identity = client.stable_session_identity().expect("stale generation is rejected before sending even for same session: the stable_session_identity fixture operation uses valid inputs");
    identity.1 += 1;
    assert_eq!(
        super::request(&client, &identity, "cron/remove", "job-a")
            .await
            .expect_err("stale generation is rejected before sending even for same session: the invalid fixture must be rejected")
            .code,
        -32602
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), server.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn malformed_success_cannot_be_reported_as_mutation_success() {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test("session-a", false);
    let identity = client.stable_session_identity().expect("malformed success cannot be reported as mutation success: the stable_session_identity fixture operation uses valid inputs");
    tokio::spawn(async move {
        let Some(IncomingMessage::Request { id, .. }) = server.recv().await else {
            panic!("request")
        };
        server
            .send_response(id, Ok(json!({"id":"other","success":true})))
            .await
            .expect("malformed success cannot be reported as mutation success: fixture task and request must complete successfully");
    });
    assert_eq!(
        super::request(&client, &identity, "cron/toggle", "job-a")
            .await
            .expect_err("malformed success cannot be reported as mutation success: the invalid fixture must be rejected")
            .code,
        -32603
    );
}

/// 超时/放弃等待时结果未知：反馈必须与明确失败分开。
#[test]
#[serial]
fn timeout_outcome_is_reported_as_unknown_not_failure() {
    let _guard = ScopeGuard::install();
    super::super::tests::mount_panel_frames(2, |frame, panel| {
        if frame != 1 {
            return;
        }
        let ticket = panel
            .action_gates
            .write()
            .entry("job-a".into())
            .or_default()
            .begin(super::current_scope());
        let error = AcpError::new(-32603, "session RPC outcome unknown: timed out")
            .with_data(json!({"kind":"request_timeout"}));
        let detail = error.to_string();
        assert!(super::complete(
            panel.action_gates,
            &ticket,
            "job-a",
            Err(error)
        ));
        assert_eq!(
            CRON_ACTION_ERROR.state().read().clone(),
            Some(i18n::tr_args(
                "panel-cron-outcome-unknown",
                &[("detail".into(), fluent_bundle::FluentValue::from(detail))]
            )),
            "回执未到不能写成失败"
        );
    });
}

#[test]
#[serial]
fn explicit_failure_is_reported_as_failure() {
    let _guard = ScopeGuard::install();
    super::super::tests::mount_panel_frames(2, |frame, panel| {
        if frame != 1 {
            return;
        }
        let ticket = panel
            .action_gates
            .write()
            .entry("job-a".into())
            .or_default()
            .begin(super::current_scope());
        let error = AcpError::new(-32602, "cron target no longer available");
        let detail = error.to_string();
        assert!(super::complete(
            panel.action_gates,
            &ticket,
            "job-a",
            Err(error)
        ));
        assert_eq!(
            CRON_ACTION_ERROR.state().read().clone(),
            Some(i18n::tr_args(
                "panel-cron-action-failed",
                &[("detail".into(), fluent_bundle::FluentValue::from(detail))]
            )),
        );
    });
}

#[tokio::test]
#[serial]
async fn unknown_outcome_triggers_a_read_back() {
    let _guard = ScopeGuard::install();
    let (transport, _server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test("session-a", false);
    let identity = client
        .stable_session_identity()
        .expect("forced identity is available");
    let before = rereads();
    super::reread_projection(&client, &identity).await;
    assert_eq!(rereads() - before, 1, "超时后必须先回读当前列表");
}

/// 超时分支的端到端接线：请求停在未应答的传输上，时钟推进到期限之后必须先回读
/// 再报告「结果未知」。
///
/// 直接调用 `reread_projection` 只能证明回读函数可用，证明不了超时分支是否真的
/// 接上了它——漏接时用户只会看到「结果未知」而列表永久停在旧值。
///
/// [Why 直接驱动 `run_cron_action`] 面板卸载会取消在途票（`Drop for CompletionGate`），
/// 挂载式测试里请求活不过一帧。这里用独立的门取票，驱动与生产 spawn 完全相同的
/// 函数；完成门在卸载后取不到写句柄不影响本用例的断言对象（回读发生在它之前）。
#[tokio::test(start_paused = true)]
#[serial]
async fn dispatch_timeout_triggers_a_read_back() {
    use crate::application::operations::CompletionGate;
    use crate::application::operations::OperationScope;
    use crate::kit::atoms::CronJobSummary;

    let _guard = ScopeGuard::install();
    // 本用例要真实发送请求：关闭请求接缝，只保留回读接缝。
    REQUESTS.with(|requests| *requests.borrow_mut() = None);
    let previous_jobs = crate::kit::atoms::CRON_JOBS.state().read().clone();
    *crate::kit::atoms::CRON_JOBS.state().write() = vec![CronJobSummary {
        id: "job-a".into(),
        enabled: true,
        ..Default::default()
    }];

    let (transport, _server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    client.force_stable_for_test("session-a", false);
    let identity = client
        .stable_session_identity()
        .expect("forced identity is available");
    let mut gate = CompletionGate::<OperationScope>::default();
    let ticket = gate.begin(super::current_scope());
    let gates = std::rc::Rc::new(std::cell::RefCell::new(None));
    super::super::tests::mount_panel_frames(1, {
        let gates = gates.clone();
        move |_, panel| *gates.borrow_mut() = Some(panel.action_gates)
    });
    let gates = gates
        .borrow()
        .expect("mounted panel exposes its action gates");

    let before = rereads();
    let task = tokio::spawn(super::run_cron_action(
        client.clone().into(),
        identity,
        super::super::CRON_TOGGLE_METHOD,
        "job-a".into(),
        ticket,
        gates,
    ));
    // 服务端保持静默：逐秒推进时钟直到越过 10 秒期限。
    for _ in 0..12 {
        tokio::task::yield_now().await;
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        if rereads() > before {
            break;
        }
    }
    task.await.expect("action task completes without panicking");

    assert_eq!(
        rereads() - before,
        1,
        "超时结果未知时必须先回读当前列表，而不是只报告未知"
    );
    *crate::kit::atoms::CRON_JOBS.state().write() = previous_jobs;
}
