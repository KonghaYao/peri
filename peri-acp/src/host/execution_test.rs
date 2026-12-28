use crate::host::requests::tests::activation_tests::ActivationHarness;
use crate::host::requests::tests::MockTransport;
use crate::transport::types::AcpError;
use crate::transport::types::IncomingMessage;
use crate::transport::types::RequestId;
use async_trait::async_trait;
use peri_acp_types::permission::PermissionMode;
use serde_json::json;
use serde_json::Value;
use serial_test::serial;
use std::sync::Arc;

fn execution_identity(events: &[(String, Value)], run_kind: &str) -> Value {
    let starts = events
        .iter()
        .filter(|(method, params)| {
            method == "session/update"
                && params["update"]["state"] == "running"
                && params["_meta"]["peri.runKind"] == run_kind
        })
        .map(|(_, params)| {
            params["_meta"]["peri.requestId"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(starts.len(), 1);
    assert!(!starts[0].is_empty());
    let terminals = events
        .iter()
        .filter(|(method, params)| {
            method == "session/update"
                && params["update"]["sessionUpdate"] == "state_update"
                && params["update"]["state"] == "idle"
        })
        .collect::<Vec<_>>();
    assert_eq!(terminals.len(), 1);
    assert_eq!(terminals[0].1["_meta"]["peri.requestId"], starts[0]);
    terminals[0].1.clone()
}

#[test]
fn run_kind_maps_origin_to_execution_queued_continuation() {
    use crate::host::PromptOrigin;
    for (origin, expected) in [
        (PromptOrigin::User, "execution"),
        (PromptOrigin::Scheduled, "execution"),
        (PromptOrigin::QueuedUser, "queued"),
        (
            PromptOrigin::Continuation {
                mq_steering: true,
                pending_result: false,
                recovery: false,
            },
            "continuation",
        ),
        (
            PromptOrigin::Continuation {
                mq_steering: false,
                pending_result: false,
                recovery: true,
            },
            "continuation",
        ),
    ] {
        assert_eq!(origin.run_kind().as_str(), expected);
    }
}

#[tokio::test]
#[serial]
async fn internal_execution_announces_identity_and_matching_terminal() {
    let harness = ActivationHarness::new().await;
    harness
        .cfg
        .session_manager
        .get_session(&harness.session_id)
        .unwrap()
        .activation
        .allow();
    harness.complete_child("identity-child").await;
    let response = crate::host::dispatch_prompt_turn(
        json!({"sessionId": harness.session_id, "message":{"role":"user", "content":[]}}),
        crate::host::PromptOrigin::Continuation {
            mq_steering: true,
            pending_result: false,
            recovery: false,
        },
        Some(0),
        &harness.sessions,
        &harness.locks,
        &harness.transport,
        &harness.cfg,
        &harness.sender,
    )
    .await
    .unwrap();
    assert_eq!(response["stopReason"], "end_turn");
    let idle = execution_identity(&harness.recorded.notifications(), "continuation");
    assert_eq!(idle["_meta"]["peri.pendingContinuation"], false);
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
}

#[tokio::test]
#[serial]
async fn pending_continuation_is_computed_after_attempt_cleanup_on_assembly_failure() {
    let harness = ActivationHarness::new().await;
    harness
        .cfg
        .session_manager
        .get_session(&harness.session_id)
        .unwrap()
        .activation
        .allow();
    harness.complete_child("failed-child").await;
    harness
        .sessions
        .lock()
        .await
        .get_mut(&harness.session_id)
        .unwrap()
        .frozen = None;
    let error = crate::host::dispatch_prompt_turn(
        json!({"sessionId": harness.session_id, "message":{"role":"user", "content":[]}}),
        crate::host::PromptOrigin::Continuation {
            mq_steering: true,
            pending_result: false,
            recovery: false,
        },
        Some(0),
        &harness.sessions,
        &harness.locks,
        &harness.transport,
        &harness.cfg,
        &harness.sender,
    )
    .await
    .unwrap_err();
    assert!(error.message.contains("frozen"));
    let idle = execution_identity(&harness.recorded.notifications(), "continuation");
    assert_eq!(idle["_meta"]["peri.pendingContinuation"], false);
    let sessions = harness.sessions.lock().await;
    assert!(sessions[&harness.session_id].cancel_token.is_none());
    assert!(!sessions[&harness.session_id].continuation_in_flight);
    drop(sessions);
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
}

struct ApprovalTransport {
    recorded: Arc<MockTransport>,
}

#[async_trait]
impl crate::transport::AcpTransport for ApprovalTransport {
    async fn send_request(&self, method: &str, params: Value) -> Result<Value, AcpError> {
        self.recorded
            .notifications
            .lock()
            .unwrap()
            .push((method.into(), params));
        Ok(json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}}))
    }
    async fn send_notification(&self, method: &str, params: Value) -> Result<(), AcpError> {
        self.recorded.send_notification(method, params).await
    }
    async fn recv(&self) -> Option<IncomingMessage> {
        None
    }
    async fn send_response(
        &self,
        _id: RequestId,
        _result: Result<Value, AcpError>,
    ) -> Result<(), AcpError> {
        Ok(())
    }
}

#[tokio::test]
#[serial]
async fn idle_schedule_approval_is_bracketed_by_its_own_identity() {
    let harness = ActivationHarness::new().await;
    harness.cfg.permission_mode.store(PermissionMode::Default);
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(ApprovalTransport {
        recorded: harness.recorded.clone(),
    });
    let request = peri_acp_types::cron::CronContinuationRequest {
        activity: Arc::new(()),
        session_id: harness.session_id.clone(),
        inbox: harness
            .cfg
            .session_manager
            .v2_queue_for(&harness.session_id)
            .unwrap(),
        trigger: peri_acp_types::cron::CronTrigger {
            task_id: "approval".into(),
            firing_id: "2026-10-07T00:00:00+00:00".into(),
            prompt: "run scheduled work".into(),
        },
    };
    assert!(crate::host::execution::approve_schedule(
        &request,
        &harness.sessions,
        &harness.locks,
        &harness.cfg,
        &transport
    )
    .await
    .unwrap());
    let events = harness.recorded.notifications();
    let idle = execution_identity(&events, "execution");
    assert_eq!(idle["_meta"]["peri.pendingContinuation"], false);
    let start = events
        .iter()
        .position(|(method, params)| {
            method == "session/update"
                && params["update"]["state"] == "running"
                && params["_meta"]["peri.runKind"] == "execution"
        })
        .unwrap();
    let approval = events
        .iter()
        .position(|(method, _)| method == "session/request_permission")
        .unwrap();
    let terminal = events
        .iter()
        .position(|(method, params)| {
            method == "session/update"
                && params["update"]["sessionUpdate"] == "state_update"
                && params["update"]["state"] == "idle"
        })
        .unwrap();
    assert!(start < approval && approval < terminal);
    let sessions = harness.sessions.lock().await;
    assert!(sessions[&harness.session_id].cancel_token.is_none());
    assert!(!sessions[&harness.session_id].continuation_in_flight);
    drop(sessions);
    harness
        .cfg
        .session_manager
        .pre_close_session(&harness.session_id);
}
