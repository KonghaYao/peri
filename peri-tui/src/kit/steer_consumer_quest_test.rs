//! Steer 入队受理后的 Quest 模式固定回归。
//!
//! 模式落盘写 HOME，使用独立子进程 + 临时 HOME，避免并行测试污染。

use super::super::atoms;
use super::super::quest::QuestRequestMode;
use super::super::steer_state::{STEERS, SteerCommand, SteerCommandKind, SteerState};
use super::{CancellationToken, spawn_steer_consumer};
use peri_acp::transport::AcpTransport;
use peri_acp::transport::mpsc::MpscServerTransport;
use peri_acp::transport::types::{AcpError, IncomingMessage, RequestId};
use peri_acp_types::messages::MessageContent;
use peri_acp_types::session::{UserInput, UserInputQueueSnapshot};
use serde_json::json;
use std::time::Duration;
use tokio::sync::mpsc::unbounded_channel;

fn isolated(name: &str, scenario: fn()) {
    const CASE: &str = "PERI_QUEST_STEER_CASE";
    if std::env::var(CASE).as_deref() == Ok(name) {
        atoms::init_atoms();
        scenario();
        return;
    }
    let home = tempfile::tempdir().expect("临时 HOME");
    let (_, module) = module_path!().split_once("::").expect("测试模块路径");
    let test = format!("{module}::{name}");
    let child = std::process::Command::new(std::env::current_exe().expect("当前测试程序"))
        .args(["--exact", &test, "--nocapture"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env(CASE, name)
        .output()
        .expect("应运行独立子进程");
    assert!(
        child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
        "未成功执行 {test}: {child:?}"
    );
}

fn marker_quest(session: &str) -> Option<bool> {
    let path = crate::kit::quest::session::mark_path(&dirs::home_dir()?, session);
    let text = std::fs::read_to_string(path).ok()?;
    Some(text.contains("\"quest\":true"))
}

async fn expect_enqueue(server: &MpscServerTransport) -> (RequestId, serde_json::Value) {
    let incoming = tokio::time::timeout(Duration::from_secs(2), server.recv())
        .await
        .expect("expect enqueue rpc")
        .expect("transport open");
    let IncomingMessage::Request { id, method, params } = incoming else {
        panic!("expected enqueue, got {incoming:?}");
    };
    assert_eq!(method, "session/input/enqueue");
    (id, params)
}

fn command(command_id: &str, input_id: &str, draft: &str) -> SteerCommand {
    SteerCommand {
        session_id: "steer-mode".into(),
        epoch: 7,
        command_id: command_id.into(),
        generation: None,
        auto_dispatch: false,
        kind: SteerCommandKind::Enqueue(UserInput {
            input_id: input_id.into(),
            original_draft: draft.into(),
            content: MessageContent::text(draft),
            plugin_selections: Vec::new(),
        }),
    }
}

#[test]
fn steer_enqueue_pins_mode_only_after_receipt() {
    isolated("steer_enqueue_pins_mode_only_after_receipt", || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        runtime.block_on(async {
            crate::kit::quest::apply_quest_mode_beta(false);
            atoms::ACTIVE_SESSION_ID.set("steer-mode".into());
            atoms::BRIDGE_RESET_COUNTER.set(7);
            let mut state = SteerState::default();
            state.reset_session("steer-mode", 7);
            state.accept_snapshot(
                UserInputQueueSnapshot {
                    session_id: "steer-mode".into(),
                    generation: "g".into(),
                    revision: 1,
                    active_request_id: None,
                    items: vec![],
                    terminal_items: vec![],
                },
                7,
                true,
            );
            let rejected = command("rejected", "input-rejected", "拒绝的输入");
            let accepted = command("accepted", "input-accepted", "接受的输入");
            for item in [&rejected, &accepted] {
                state.begin(item.clone());
                state.remember_quest_mode(
                    &item.command_id,
                    QuestRequestMode {
                        session: "steer-mode".into(),
                        epoch: 7,
                        quest: true,
                    },
                );
            }
            STEERS.set(state);

            let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
            let (client, notifications, _) = super::AcpTuiClient::new(transport);
            client.force_stable_for_test("steer-mode", false);
            client.spawn_pump(notifications);
            let (tx, rx) = unbounded_channel();
            let shutdown = CancellationToken::new();
            let consumer = spawn_steer_consumer(client, rx, "/tmp".into(), shutdown.clone());

            tx.send(rejected).expect("send rejected");
            let (id, _) = expect_enqueue(&server).await;
            assert_eq!(
                atoms::SESSION_QUEST_MODE.state().read().mode,
                None,
                "回执前不得固定"
            );
            assert_eq!(marker_quest("steer-mode"), None);
            server
                .send_response(id, Err(AcpError::new(-32602, "rejected")))
                .await
                .expect("send rejection");

            tx.send(accepted).expect("send accepted");
            let (id, params) = expect_enqueue(&server).await;
            assert_eq!(params["commandId"], "accepted");
            assert_eq!(
                atoms::SESSION_QUEST_MODE.state().read().mode,
                None,
                "拒绝后仍不得固定"
            );
            assert_eq!(marker_quest("steer-mode"), None);
            server
                .send_response(
                    id,
                    Ok(json!({
                        "snapshot": {
                            "sessionId": "steer-mode",
                            "generation": "g",
                            "revision": 2,
                            "items": [{
                                "inputId": "input-accepted",
                                "originalDraft": "接受的输入",
                                "content": MessageContent::text("接受的输入"),
                                "state": "queued"
                            }]
                        },
                        "results": []
                    })),
                )
                .await
                .expect("send acceptance");
            tokio::time::timeout(Duration::from_secs(2), async {
                while atoms::SESSION_QUEST_MODE.state().read().mode != Some(true)
                    || marker_quest("steer-mode") != Some(true)
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("受理后应固定并落盘");
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(true));
            shutdown.cancel();
            let _ = tokio::time::timeout(Duration::from_millis(500), consumer).await;
        });
    });
}
