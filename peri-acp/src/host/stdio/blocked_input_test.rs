//! 恢复受阻后，标准 prompt 和队列扩展都要在写入前答复。

use super::*;
use peri_acp_types::recovery::{RecoveryErrorKind, RecoveryFailureView};
use peri_acp_types::session::EnqueueUserInputRequest;

async fn request(
    input: &mut DuplexStream,
    output: &mut DuplexStream,
    id: i64,
    method: &str,
    params: Value,
) -> Value {
    write_line(
        input,
        &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string(),
    )
    .await;
    loop {
        let frame: Value = serde_json::from_str(&read_line(output).await).unwrap();
        if frame.get("id").is_some() {
            assert_eq!(frame["id"], id, "{frame}");
            return frame;
        }
        assert_ne!(frame["params"]["update"]["state"], "running", "{frame}");
    }
}

#[tokio::test]
async fn blocked_recovery_rejects_new_inputs_but_keeps_receipts_and_drafts_accessible() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = test_config(&tmp).await;
    let manager = cfg.session_manager.clone();
    let (transport, mut input, mut output) = duplex_transport();
    let wire =
        super::super::v2::V2Stdio::new(Arc::new(transport), Arc::clone(&cfg.permission_mode));
    let task = tokio::spawn(host::run_acp_server(Arc::new(wire), cfg));
    send_request_and_read_result(
        &mut input, &mut output, 1, "initialize",
        json!({"protocolVersion":2,"info":{"name":"test","version":"1"},
            "capabilities":{"_meta":{"peri.extensions":true,"peri.eventSchema":2,"peri.userInputQueue":true}}}),
    ).await;
    let session = send_request_and_read_result(
        &mut input,
        &mut output,
        2,
        "session/new",
        json!({"cwd":tmp.path()}),
    )
    .await;
    let sid = session["sessionId"].as_str().unwrap();
    let snapshot = request(
        &mut input,
        &mut output,
        3,
        "session/input/snapshot",
        json!({"sessionId":sid}),
    )
    .await;
    let generation = snapshot["result"]["generation"].as_str().unwrap();
    let mailbox = manager.user_input_mailbox_for(sid).unwrap();
    let draft = json!({
        "sessionId":sid, "generation":generation, "inputId":uuid::Uuid::now_v7().to_string(),
        "commandId":"saved", "content":"pending", "originalDraft":"pending",
    });
    // 留下一份已受理、未进入历史的草稿，随后会话变为只可查看。
    let original: EnqueueUserInputRequest = serde_json::from_value(draft.clone()).unwrap();
    mailbox.enqueue(&original).await.unwrap();
    mailbox.stop().await;
    manager
        .get_session(sid)
        .unwrap()
        .set_recovery_execution_block(RecoveryFailureView {
            thread_id: sid.to_owned(),
            kind: RecoveryErrorKind::Corrupt,
            detail: "missing parent".into(),
            execution_blocked: true,
        });

    let mut fresh = draft.clone();
    fresh["commandId"] = json!("fresh");
    fresh["inputId"] = json!(uuid::Uuid::now_v7().to_string());
    let send = json!({"sessionId":sid,"generation":generation,"commandId":"send","inputIds":[draft["inputId"]]});
    let prompt = json!({"sessionId":sid,"idempotencyKey":"same-key","prompt":[{"type":"text","text":"blocked"}]});
    for (id, method, params) in [
        (4, "session/input/enqueue", fresh),
        (5, "session/input/dispatch", send),
        (6, "session/prompt", prompt.clone()),
        (7, "session/prompt", prompt),
    ] {
        let reply = request(&mut input, &mut output, id, method, params).await;
        assert_eq!(reply["error"]["code"], -32017, "{method}: {reply}");
        assert_eq!(
            reply["error"]["data"]["reason"],
            "recovery_execution_blocked"
        );
        assert_eq!(reply["error"]["data"]["kind"], "corrupt");
    }
    let replay = request(&mut input, &mut output, 8, "session/input/enqueue", draft).await;
    assert_eq!(
        replay["result"]["results"][0]["state"], "dispatching",
        "{replay}"
    );
    let current = request(
        &mut input,
        &mut output,
        9,
        "session/input/snapshot",
        json!({"sessionId":sid}),
    )
    .await;
    assert_eq!(
        current["result"]["items"][0]["state"], "queued",
        "{current}"
    );
    let queue = manager.v2_queue_for(sid).unwrap();
    assert_eq!(queue.len().await.unwrap(), 1);
    assert!(queue.producer().selected_input_ids().is_empty());
    let taken = request(
        &mut input, &mut output, 10, "session/input/takeback",
        json!({"sessionId":sid,"generation":generation,"commandId":"take","inputId":original.input_id}),
    ).await;
    assert_eq!(
        taken["result"]["takenBack"]["originalDraft"], "pending",
        "{taken}"
    );
    assert!(queue.is_empty().await.unwrap());
    await_server_exit(task, input).await;
}
