use super::*;
use crate::acp_client::interaction_lifecycle::TransitionKind;
use peri_acp::transport::{AcpTransport, mpsc::mpsc_transport_pair, types::IncomingMessage};

fn target_page(epoch: u64, active: &str) -> Value {
    json!({
        "enabled": true, "workspaceEpoch": epoch, "activeTarget": active, "cwd": "/work/api",
        "targets": [
            {"targetId":"build","transport":"ssh","host":"box","root":"/work","startDir":"api"},
            {"targetId":"local","transport":"local","host":null,"root":"/work/api","startDir":"."}
        ]
    })
}

#[test]
fn targets_reject_ambiguous_or_incomplete_pages() {
    let mut page = target_page(1, "local");
    assert!(Targets::decode(target_page(1, "unknown")).is_err());
    page["proposal"] = json!({"targetId":"unknown","requestId":"r1"});
    assert!(Targets::decode(page).is_err());
    let mut page = target_page(1, "local");
    page["targets"][0]["targetId"] = json!("local");
    assert!(Targets::decode(page).is_err());
}

#[tokio::test]
async fn hot_switch_rpc_uses_only_the_bound_session_epoch_and_user_selection() {
    let (transport, server) = mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    let start = client
        .lifecycle
        .begin_transition(TransitionKind::New, None)
        .unwrap();
    client
        .lifecycle
        .commit_stable(start.generation, "s".to_owned());
    let id = client.stable_session_identity().unwrap();
    let sid = Uuid::new_v4();
    let request = async {
        let list = client.execution_targets(&id).await.unwrap();
        assert_eq!(list.active().unwrap().transport, "local");
        let switched = client
            .switch_workspace(&id, 7, "build", sid, Some("r1"))
            .await
            .unwrap();
        assert_eq!(switched.workspace_epoch, 8);
        assert_eq!(client.stable_session_identity(), Some(id.clone()));
        let error = client
            .switch_workspace(&id, 8, "local", Uuid::new_v4(), None)
            .await
            .unwrap_err();
        assert_eq!(error.code, -32603, "reject reply for a different target");
    };
    let respond = async {
        for step in 0..3 {
            let IncomingMessage::Request { id, method, params } = server.recv().await.unwrap()
            else {
                panic!("expected ACP call");
            };
            let reply = match step {
                0 => {
                    assert_eq!(method, "_peri/workspace/targets");
                    assert_eq!(params, json!({"sessionId":"s"}));
                    target_page(7, "local")
                }
                1 => {
                    assert_eq!(method, "_peri/workspace/switch");
                    assert_eq!(
                        params,
                        json!({"sessionId":"s","targetId":"build",
                        "workspaceEpoch":7,"switchId":sid.to_string(),"requestId":"r1"})
                    );
                    target_page(8, "build")
                }
                _ => {
                    assert_eq!(method, "_peri/workspace/switch");
                    assert!(params.get("requestId").is_none());
                    target_page(9, "build")
                }
            };
            server.send_response(id, Ok(reply)).await.unwrap();
        }
    };
    tokio::join!(request, respond);
    client.close();
}
