//! Quest 模式只在 consumer 确认受理后固定；失败、取消、命令不落盘。
//!
//! 模式落盘会写 HOME，因此用独立子进程 + 临时 HOME，避免并行测试互相污染。

use super::super::{CancellationToken, SubmitRequest, mpsc};
use crate::kit::atoms;
use crate::kit::quest::{QuestRequestMode, session::mark_path};
use peri_acp::transport::AcpTransport;
use peri_acp::transport::types::AcpError;
use serde_json::json;
use std::time::Duration;

fn isolated(name: &str, scenario: fn()) {
    const CASE: &str = "PERI_QUEST_CONSUMER_CASE";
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

fn marker(session: &str) -> Option<std::path::PathBuf> {
    let home = dirs::home_dir()?;
    Some(mark_path(&home, session))
}

fn marker_exists(session: &str) -> bool {
    marker(session).is_some_and(|path| path.exists())
}

fn mode_decision(session: &str, quest: bool) -> QuestRequestMode {
    QuestRequestMode {
        session: session.to_owned(),
        epoch: atoms::BRIDGE_RESET_COUNTER.get(),
        quest,
    }
}

fn agent_text(text: &str, quest: Option<QuestRequestMode>) -> SubmitRequest {
    SubmitRequest::AgentText {
        text: text.to_owned(),
        attachments: Vec::new(),
        plugin_selections: Vec::new(),
        quest,
    }
}

#[test]
fn quest_mode_rpc_failure_does_not_pin_and_success_pins_after_receipt() {
    isolated(
        "quest_mode_rpc_failure_does_not_pin_and_success_pins_after_receipt",
        || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime");
            runtime.block_on(async {
                crate::kit::session_boundary::project_session_boundary_new(Some("consumer-mode"));
                crate::kit::quest::apply_quest_mode_beta(false);
                let (client, server) = super::support::make_client_without_pump();
                client.force_stable_for_test("consumer-mode", false);
                let (tx, rx) = mpsc::unbounded_channel();
                let shutdown = CancellationToken::new();
                let consumer =
                    super::super::spawn_submit_consumer(client, rx, ".".into(), shutdown.clone());
                let decision = mode_decision("consumer-mode", true);

                tx.send(agent_text("[Qabc] first", Some(decision.clone())))
                    .expect("send first");
                let (first_id, first_session, first_text) =
                    super::support::expect_prompt(&server).await;
                assert_eq!(
                    (first_session.as_str(), first_text.as_str()),
                    ("consumer-mode", "[Qabc] first")
                );
                assert_eq!(
                    atoms::SESSION_QUEST_MODE.state().read().mode,
                    None,
                    "提交到达 consumer 但结果未确认前不得固定"
                );
                assert!(!marker_exists("consumer-mode"), "RPC 未确认前不得落盘");
                server
                    .send_response(first_id, Err(AcpError::new(-32000, "rpc failed")))
                    .await
                    .expect("send failure");

                tx.send(agent_text("[Qabc] second", Some(decision)))
                    .expect("send second");
                let (second_id, _, second_text) = super::support::expect_prompt(&server).await;
                assert_eq!(second_text, "[Qabc] second");
                assert_eq!(
                    atoms::SESSION_QUEST_MODE.state().read().mode,
                    None,
                    "RPC 失败的提交不得 pin 模式"
                );
                assert!(!marker_exists("consumer-mode"), "RPC 失败的提交不得写标记");
                server
                    .send_response(second_id, Ok(json!({"stopReason": "end_turn"})))
                    .await
                    .expect("send success");
                tokio::time::timeout(Duration::from_secs(2), async {
                    while atoms::SESSION_QUEST_MODE.state().read().mode != Some(true)
                        || !marker_exists("consumer-mode")
                    {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("接受成功后应固定模式并落盘");
                assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(true));
                assert!(marker_exists("consumer-mode"), "接受成功后应落盘");
                shutdown.cancel();
                let _ = tokio::time::timeout(Duration::from_millis(500), consumer).await;
            });
        },
    );
}

#[test]
fn quest_mode_empty_prompt_and_cancelled_admission_do_not_pin() {
    isolated(
        "quest_mode_empty_prompt_and_cancelled_admission_do_not_pin",
        || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
                .expect("tokio runtime");
            runtime.block_on(async {
                crate::kit::session_boundary::project_session_boundary_new(Some("empty-mode"));
                crate::kit::quest::apply_quest_mode_beta(false);
                let (client, server) = super::support::make_client_without_pump();
                client.force_stable_for_test("empty-mode", false);
                let (tx, rx) = mpsc::unbounded_channel();
                let shutdown = CancellationToken::new();
                let consumer =
                    super::super::spawn_submit_consumer(client, rx, ".".into(), shutdown.clone());

                tx.send(agent_text("   ", Some(mode_decision("empty-mode", true))))
                    .expect("send empty prompt");
                tx.send(SubmitRequest::KeepGoing).expect("send sentinel");
                let (sentinel_id, _, sentinel_text) = super::support::expect_prompt(&server).await;
                assert_eq!(sentinel_text, "");
                assert_eq!(
                    atoms::SESSION_QUEST_MODE.state().read().mode,
                    None,
                    "空 prompt 不得固定模式"
                );
                assert!(!marker_exists("empty-mode"));
                server
                    .send_response(sentinel_id, Ok(json!({"stopReason": "end_turn"})))
                    .await
                    .expect("send sentinel success");
                shutdown.cancel();
                let _ = tokio::time::timeout(Duration::from_millis(500), consumer).await;

                // 准入期间会话切换：提交被取消，不得把旧判定写到新会话。
                crate::kit::session_boundary::project_session_boundary_new(Some("switch-a"));
                let (client, server) = super::support::make_client_without_pump();
                client.force_stable_for_test("switch-a", false);
                let (probe_tx, mut probe_rx) = mpsc::unbounded_channel();
                super::super::admission_probe::install("switch-a", probe_tx);
                let (tx, rx) = mpsc::unbounded_channel();
                let shutdown = CancellationToken::new();
                let consumer = super::super::spawn_submit_consumer(
                    client.clone(),
                    rx,
                    ".".into(),
                    shutdown.clone(),
                );
                tx.send(agent_text(
                    "[Qabc] cancelled",
                    Some(mode_decision("switch-a", true)),
                ))
                .expect("send cancelled");
                let release = tokio::time::timeout(Duration::from_secs(5), probe_rx.recv())
                    .await
                    .expect("admission paused")
                    .expect("probe open");
                crate::kit::session_boundary::project_session_boundary_new(Some("switch-b"));
                client.force_stable_for_test("switch-b", false);
                release.send(()).expect("release admission");
                tokio::time::timeout(Duration::from_secs(2), async {
                    while !crate::kit::atoms::NOTIFICATION
                        .state()
                        .read()
                        .as_ref()
                        .is_some_and(|notice| {
                            notice.message == crate::i18n::tr("submit-cancelled-session-changed")
                        })
                    {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("取消应有用户可见反馈");
                assert_eq!(atoms::SESSION_QUEST_MODE.state().read().session, "switch-b");
                assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, None);
                assert!(!marker_exists("switch-a"));
                assert!(!marker_exists("switch-b"));
                let stray = tokio::time::timeout(Duration::from_millis(100), server.recv()).await;
                assert!(stray.is_err(), "取消的提交不得发送: {stray:?}");
                super::super::admission_probe::clear();
                shutdown.cancel();
                let _ = tokio::time::timeout(Duration::from_millis(500), consumer).await;
            });
        },
    );
}

/// 首次提交建立会话时，请求模式随交互式 `session/new` 的新边界绑定并固定。
fn assert_created_session_first_request_pins(quest: bool, session: &str) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async {
        crate::kit::quest::apply_quest_mode_beta(!quest);
        crate::kit::session_boundary::project_session_boundary(None);
        let (client, server) = super::support::make_interactive_client_without_pump();
        assert!(!client.has_session());
        let (tx, rx) = mpsc::unbounded_channel();
        let shutdown = CancellationToken::new();
        let consumer =
            super::super::spawn_submit_consumer(client, rx, ".".into(), shutdown.clone());
        let decision = QuestRequestMode {
            session: String::new(),
            epoch: atoms::BRIDGE_RESET_COUNTER.get(),
            quest,
        };
        let text = if quest { "[Qnew] first" } else { "first chat" };
        tx.send(agent_text(text, Some(decision)))
            .expect("send first");

        let (new_id, _) = super::support::expect_request(&server, "session/new").await;
        server
            .send_response(new_id, Ok(json!({"sessionId": session})))
            .await
            .expect("send session/new response");
        let (prompt_id, prompt_session, prompt_text) = super::support::expect_prompt(&server).await;
        assert_eq!(
            (prompt_session.as_str(), prompt_text.as_str()),
            (session, text)
        );
        assert_eq!(
            atoms::SESSION_QUEST_MODE.state().read().mode,
            None,
            "提交到达 consumer 但结果未确认前不得固定"
        );
        assert!(!marker_exists(session), "RPC 未确认前不得落盘");

        server
            .send_response(prompt_id, Ok(json!({"stopReason": "end_turn"})))
            .await
            .expect("send prompt response");
        tokio::time::timeout(Duration::from_secs(2), async {
            while atoms::SESSION_QUEST_MODE.state().read().mode != Some(quest)
                || !marker_exists(session)
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("首请求受理成功后应固定模式并落盘");
        let current = atoms::SESSION_QUEST_MODE.state().read().clone();
        assert_eq!(current.session, session);
        assert_eq!(current.mode, Some(quest));
        assert!(!current.mode_provisional);
        let path = marker(session).expect("marker path");
        let stored: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).expect("marker contents"))
                .expect("marker json");
        assert_eq!(stored, json!({"quest": quest}));
        shutdown.cancel();
        let _ = tokio::time::timeout(Duration::from_millis(500), consumer).await;
    });
}

#[test]
fn quest_mode_first_request_creating_session_pins_quest() {
    isolated(
        "quest_mode_first_request_creating_session_pins_quest",
        || {
            assert_created_session_first_request_pins(true, "created-quest");
        },
    );
}

#[test]
fn quest_mode_first_request_creating_session_pins_chat() {
    isolated(
        "quest_mode_first_request_creating_session_pins_chat",
        || {
            assert_created_session_first_request_pins(false, "created-chat");
        },
    );
}
