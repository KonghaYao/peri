//! Swarm 65 P3 S4：`update_session` 替换宿主时订阅连续。
//!
//! 模型/MCP 只在 `session/new` 固定，更新后旧宿主必须被替换；同一个订阅
//! 继续接收下一 turn。若替换后无法再附着，订阅会收到明确 gap 后 EOF；
//! 删除则终止代次，重连得到未知会话。

use super::*;
use peri_swarm::domain::ApprovalDecision;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn updating_the_model_replaces_the_host_and_keeps_the_subscription() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let service = Arc::new(AcpSwarmService::new(
        Arc::new(MemorySwarmStore::new()),
        service_config(&base_url, &tmp),
    ));
    let logical = LogicalId::parse("agent-p3-host-replacement").expect("logical id");

    let created = service
        .create_session(create_command(&logical, &cwd, Some("first")))
        .await
        .expect("create session");
    assert!(created.created);
    assert_eq!(stub.main_calls(), 1, "the first turn reached the model");
    // Registered after the first turn: only events from here on are observed.
    let (_, mut live) = service
        .subscribe(&logical, EventCursor::Tail)
        .await
        .expect("subscribe")
        .into_parts();

    let update = SessionUpdateCommand {
        model: Some("replacement-model".to_owned()),
        mcp_tools: None,
        metadata: UpdateField::Keep,
        prompt_cache_options: UpdateField::Keep,
        vault_ids: peri_swarm::vaults::session::VaultIds::Keep,
    };
    let view = service
        .update_session(&logical, update)
        .await
        .expect("update model");
    assert_eq!(view.state, SessionState::Idle);
    assert!(
        !service.is_live(&logical),
        "the configured model is fixed at session/new; the old host is replaced"
    );

    // The pre-existing subscription follows the replacement without a gap.
    let accepted = service
        .submit_input(
            &logical,
            user_input(&uuid(201), InputMode::Turn, "after replacement"),
        )
        .await
        .expect("the replacement host accepts the next turn");
    assert!(accepted.accepted);
    let second = collect_until_terminal(&mut live, Duration::from_secs(30)).await;
    assert!(
        matches!(&second.terminal, Some(TurnEvent::Completed { .. })),
        "the same stream must carry the next turn: {:?}",
        second.terminal
    );
    let requests = stub.requests();
    assert_eq!(requests.len(), 2, "one provider request per turn");
    assert_eq!(
        requests[1].get("model").and_then(Value::as_str),
        Some("replacement-model"),
        "the next turn uses the updated model"
    );
    assert!(
        requests[1]
            .get("messages")
            .and_then(Value::as_array)
            .is_some_and(|messages| messages.iter().any(|message| {
                message_content_text(&message["content"]).contains("after replacement")
            })),
        "the next turn carries its own input: {}",
        requests[1]
    );

    // Draining to Empty (not Closed) proves the generation stayed open.
    loop {
        match live.try_recv() {
            Err(broadcast::error::TryRecvError::Empty) => break,
            Err(broadcast::error::TryRecvError::Closed) => {
                panic!("a host replacement must not close the stream")
            }
            Err(broadcast::error::TryRecvError::Lagged(_)) | Ok(_) => {}
        }
    }

    // An old required action belongs to the retired generation: it is unknown
    // in the new one and cannot start a turn.
    let stale = service
        .respond_required_action(&logical, "mcp_req_old", ApprovalDecision::Approve, None)
        .await
        .expect_err("the old approval no longer exists");
    assert_eq!(stale.code(), ErrorCode::UnknownRequiredAction);
    assert_eq!(stub.main_calls(), 2, "the stale approval starts no turn");

    // Delete ends the retained generation with an explicit terminal.
    service.delete_session(&logical).await.expect("delete");
    let closed = timeout(Duration::from_secs(5), live.recv())
        .await
        .expect("delete ends the stream");
    assert!(matches!(closed, Err(broadcast::error::RecvError::Closed)));
    let error = service
        .subscribe(&logical, EventCursor::START)
        .await
        .expect_err("a deleted session cannot be re-subscribed");
    assert_eq!(error.code(), ErrorCode::UnknownAgent);
}
