//! Production ACP question mapper → actor reader → events parser → actor → same RPC.
use super::*;
use crate::domain::elicitation::{ElicitationResponse, REQUEST_TYPE, RESULT_EVENT};
use crate::http::request::{resolve_event, ApprovalAnswer, SubmitEvent};
use axum::http::HeaderMap;
use peri_acp::broker::AcpTransportBroker;
use peri_acp::transport::AcpRequestBridge;
use peri_acp_types::interaction::{
    InteractionContext, InteractionResponse, QuestionItem, QuestionOption, TrustedInteractionOwner,
    UserInteractionBroker,
};

const ROOT: &str = "sess-approval-test";

fn submitted(id: &str, response: Value) -> Result<ApprovalAnswer, SwarmError> {
    let body = serde_json::from_value(json!({"events": [{
        "type": RESULT_EVENT, "request_id": id, "response": response
    }]}))
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("idempotency-key", "answer-key".parse().unwrap());
    let SubmitEvent::Approval(answer) = resolve_event(&logical_id(), body, &headers)? else {
        panic!("a form response cannot open another turn");
    };
    Ok(answer)
}

fn read(runtime: Arc<SessionRuntime>) -> JoinHandle<()> {
    tokio::spawn(async move { runtime.child.read_for_test(Arc::clone(&runtime.log)).await })
}

async fn next_actions(receiver: &mut tokio::sync::broadcast::Receiver<StreamEvent>) -> Vec<Value> {
    loop {
        if let StreamEvent::Official(OfficialEvent::RequiresAction { session, .. }) =
            bounded(receiver.recv(), "expected a requires_action frame")
                .await
                .unwrap()
        {
            return session.required_actions;
        }
    }
}

fn questions() -> InteractionContext {
    InteractionContext::Questions {
        requests: (0..3)
            .map(|index| QuestionItem {
                id: format!("ask_user_question_{index}"),
                question: format!("Question {index}?"),
                header: format!("Title {index}"),
                options: if index == 2 {
                    Vec::new()
                } else {
                    ["A", "B"]
                        .into_iter()
                        .map(|label| QuestionOption {
                            label: label.into(),
                            description: Some(format!("description {label}")),
                        })
                        .collect()
                },
                multi_select: index == 1,
            })
            .collect(),
    }
}

#[tokio::test]
async fn ask_user_question_roundtrips_real_acp_form_and_text_via_events() {
    let Fixture {
        service,
        log,
        runtime,
        server,
        store,
        ..
    } = fixture(false).await;
    let reader = read(runtime);
    log.begin_turn("prompt-1", "turn_1").await.unwrap();
    let mut receiver = log.channel().subscribe();

    // Even an ACP broker that automatically approves permissions must ask.
    let broker = AcpTransportBroker::new(
        Arc::new(AcpRequestBridge(Arc::new(server))),
        serde_json::from_value(json!(ROOT)).unwrap(),
        Arc::new(tokio::sync::Mutex::new(())),
    )
    .with_auto_approve();
    let owner = TrustedInteractionOwner::model(
        ROOT,
        peri_acp_types::session::ExecutionBinding {
            turn_id: peri_acp_types::session::TurnId::new(),
            attempt_id: peri_acp_types::identity::AttemptId::new(),
        },
    );
    let waiting = tokio::spawn(async move { broker.request(owner, questions()).await });
    let actions = next_actions(&mut receiver).await;
    assert_eq!(actions.len(), 1);
    let action = &actions[0];
    assert_eq!(action["type"], REQUEST_TYPE);
    assert_eq!(action["turn_id"], "turn_1");
    let id = action["request_id"].as_str().unwrap();
    assert!(id.starts_with("elicit_"));
    let fields = &action["request"]["requestedSchema"]["properties"];
    assert_eq!(
        fields["ask_user_question_0"]["oneOf"][0]["description"],
        "description A"
    );
    assert_eq!(
        fields["ask_user_question_1"]["items"]["anyOf"][1]["const"],
        "B"
    );
    assert_eq!(fields["ask_user_question_2"]["type"], "string");
    assert!(!action.to_string().contains(ROOT));

    let replay = service
        .subscribe_backlog(&logical_id(), EventCursor::START)
        .await
        .unwrap();
    assert_eq!(requires_action_snapshot(&replay).unwrap().1, actions);
    let decision = json!({"action": "accept", "content": {
        "ask_user_question_0": "B",
        "ask_user_question_1": ["A", "custom answer"],
        "ask_user_question_2": "private text feedback",
    }});
    service
        .respond_required_action(&logical_id(), id, ApprovalDecision::Approve, None)
        .await
        .expect_err("an MCP approval cannot answer a question");
    for (key, value) in [
        ("ask_user_question_0", json!(["A"])),
        ("ask_user_question_1", json!("B")),
        ("ask_user_question_1", json!([])),
        ("ask_user_question_2", json!("  ")),
        ("unknown", json!("extra")),
    ] {
        let mut bad = decision.clone();
        bad["content"][key] = value;
        let answer = submitted(id, bad).unwrap();
        service
            .respond_required_action(&logical_id(), id, answer.decision, answer.input_id)
            .await
            .expect_err("invalid input must leave the form open");
    }
    assert_eq!(log.required_actions(), actions);
    assert!(!waiting.is_finished());
    for disposition in ["inserted", "duplicate"] {
        let answer = submitted(id, decision.clone()).unwrap();
        let receipt = service
            .respond_required_action(
                &logical_id(),
                &answer.request_id,
                answer.decision,
                answer.input_id,
            )
            .await
            .unwrap();
        assert_eq!(receipt.disposition, disposition);
        assert_eq!(receipt.decision.as_deref(), Some("accept"));
    }
    let actual = bounded(waiting, "original question waiter").await.unwrap();
    let InteractionResponse::Answers(answers) = actual else {
        panic!("unexpected interaction result: {actual:?}");
    };
    assert_eq!(answers[0].text.as_deref(), Some("B"));
    assert_eq!(answers[1].selected, ["A", "custom answer"]);
    assert_eq!(answers[2].text.as_deref(), Some("private text feedback"));
    assert!(next_actions(&mut receiver).await.is_empty());
    let rows = store.swarm_items_after(LOGICAL_ID, 0, 50).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].payload["type"], REQUEST_TYPE);
    assert_eq!(rows[1].payload["decision"], "accept");
    assert!(!rows[1]
        .payload
        .to_string()
        .contains("private text feedback"));
    reader.abort();
}

fn form() -> Value {
    json!({
        "sessionId": ROOT, "mode": "form", "message": "Please answer",
        "requestedSchema": {"type":"object", "properties": {
            "ask_user_question_0": {"type":"string", "title":"Plan", "description":"Feedback?"}
        }}
    })
}

#[tokio::test]
async fn unsupported_or_foreign_forms_fail_explicitly_and_cannot_answer_mcp() {
    let fixture = fixture(false).await;
    let reader = read(Arc::clone(&fixture.runtime));
    let ask = |params| fixture.server.send_request("elicitation/create", params);
    let error = bounded(ask(form()), "no active turn").await.unwrap_err();
    assert_eq!(error.code, -32603);
    let approval_id = pending_approval(&fixture).await;
    for (field, value, code) in [
        ("sessionId", json!("other-root"), -32602),
        ("mode", json!("url"), -32601),
        (
            "requestedSchema",
            json!({"type":"object", "properties":{}}),
            -32601,
        ),
        (
            "_meta",
            json!({"io.peri/mcpElicitation": {"server":"x","tool":"y"}}),
            -32601,
        ),
    ] {
        let mut params = form();
        params[field] = value;
        let error = bounded(ask(params), "unsupported form").await.unwrap_err();
        assert_eq!(error.code, code);
    }
    assert!(submitted(&approval_id, json!({"action":"cancel"})).is_err());
    fixture
        .service
        .respond_required_action(
            &logical_id(),
            &approval_id,
            ApprovalDecision::Elicitation(ElicitationResponse::Cancel {}),
            None,
        )
        .await
        .expect_err("cannot submit a form to a permission RPC");
    assert_eq!(fixture.log.required_actions().len(), 1);
    reader.abort();
}

#[tokio::test]
async fn explicit_decline_cancel_and_host_withdrawal_are_distinct() {
    let fixture = fixture(false).await;
    let reader = read(Arc::clone(&fixture.runtime));
    fixture.log.begin_turn("prompt-1", "turn_1").await.unwrap();
    let mut receiver = fixture.log.channel().subscribe();
    for action in ["decline", "cancel", "withdrawn"] {
        let id = {
            let request = fixture.server.send_request("elicitation/create", form());
            tokio::pin!(request);
            let actions = tokio::select! {
                result = &mut request => panic!("form answered automatically: {result:?}"),
                actions = next_actions(&mut receiver) => actions,
            };
            let id = actions[0]["request_id"].as_str().unwrap().to_owned();
            if action != "withdrawn" {
                let response = json!({"action": action});
                let answer = submitted(&id, response.clone()).unwrap();
                fixture
                    .service
                    .respond_required_action(&logical_id(), &id, answer.decision, None)
                    .await
                    .unwrap();
                assert_eq!(
                    bounded(request, "explicit decision").await.unwrap(),
                    response
                );
            }
            id
        };
        assert!(next_actions(&mut receiver).await.is_empty());
        let rows = approval_rows(&fixture, &id).await;
        if action == "withdrawn" {
            assert_eq!(rows[1].payload["reason"], "withdrawn");
            assert!(rows[1].payload["decision"].is_null());
        } else {
            assert_eq!(rows[1].payload["decision"], action);
        }
    }
    reader.abort();
}

#[test]
fn invalid_response_shapes_are_rejected_at_the_http_boundary() {
    for bad in [
        json!({"action":"accept"}),
        json!({"action":"approve"}),
        json!({"action":"accept","content":{"ask_user_question_0":42}}),
        json!({"action":"cancel","content":{}}),
        json!({"action":"decline","decision":"approve"}),
    ] {
        assert!(submitted("elicit_question", bad).is_err());
    }
}
