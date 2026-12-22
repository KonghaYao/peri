//! Interactive Linux PTY fixture. Simulate the host and provider, keeping AppShell,
//! input submission, ACP reduction, rendering and terminal events intact.
use crate::kit::acp_events::{
    BridgeState, SubmitRequest, acp_events_test::make_fold_test_state, dispatch_and_notify,
};
use crate::kit::acp_types::AcpEventData;
use crate::kit::stream_data::TuiTextChunk;
use crate::kit::{AppShell, atoms, quest};
use ratatui_kit::prelude::*;
use std::sync::Arc;
use tokio::sync::mpsc::unbounded_channel;

async fn publish(state: &mut BridgeState, request: &str, chunks: &[&str]) {
    dispatch_and_notify(
        state,
        &AcpEventData::PromptSubmitted {
            request_id: Some(request.into()),
        },
    );
    for (index, chunk) in chunks.iter().enumerate() {
        dispatch_and_notify(
            state,
            &AcpEventData::TextChunk(TuiTextChunk {
                text: (*chunk).into(),
                message_id: Some(request.into()),
                agent_id: None,
            }),
        );
        if index + 1 < chunks.len() {
            // Hold the exact frame until the terminal emulator has verified it.
            let path = std::env::var_os("PERI_PTY_CONTROL").expect("PTY control path");
            let expected = format!("next-{index}");
            tokio::time::timeout(std::time::Duration::from_secs(15), async {
                while !std::fs::read_to_string(&path).is_ok_and(|value| value == expected) {
                    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                }
            })
            .await
            .expect("PTY did not advance");
        }
    }
    dispatch_and_notify(
        state,
        &AcpEventData::AgentDone {
            request_id: Some(request.into()),
        },
    );
}

#[tokio::test]
#[serial_test::serial]
#[ignore = "interactive real terminal; run scripts/test-quest-pty.py"]
async fn quest_app_shell_pty() {
    assert!(quest::enabled());
    crate::i18n::init(Some("zh-CN"));
    let mut bridge = make_fold_test_state();
    peri_theme::atoms::init_theme_atoms(Arc::new(peri_theme::builtin::dark_theme()));
    atoms::TERMINAL_CAPS.set(crate::kit::terminal_caps::detect_caps());
    atoms::ACTIVE_SESSION_ID.set("quest-pty".into());
    atoms::ACTIVE_EXECUTION_CWD.set(Some("quest-pty".into()));
    atoms::SERVICE_SNAPSHOT.set(atoms::ServiceSnapshot {
        cwd: "quest-pty".into(),
        permission_mode: "auto-mode".into(),
        model_name: "模拟回复".into(),
        ..Default::default()
    });
    let (tx, mut requests) = unbounded_channel();
    atoms::SUBMIT_TX.set(tx).unwrap();
    let (local, mut bubbles) = unbounded_channel();
    atoms::install_local_event_tx(local);

    let provider = async move {
        let mut first: Option<(String, String)> = None;
        while let Some(SubmitRequest::AgentText { text, .. }) = requests.recv().await {
            let event = bubbles.recv().await.unwrap().event;
            assert!(
                matches!(&event, AcpEventData::LocalUserBubble { text: shown, .. } if shown == &text)
            );
            dispatch_and_notify(&mut bridge, &event);
            let (id, body) = quest::parse_user(&text).expect("missing Quest ID");
            let Some((root, prompt)) = &first else {
                first = Some((id.to_owned(), body.to_owned()));
                continue;
            };
            let answer = "Markdown 适合阅读，JSONL 适合逐条处理。";
            if quest::is_reply(&text) {
                assert_eq!(
                    text,
                    quest::Quote::new(root, prompt, Some(answer)).wire(body)
                );
                let example = r#"{"role":"user","text":"你好"}"#;
                let msg = format!("[replay:{root}] 每行一条消息，例如 `{example}`。");
                publish(&mut bridge, "follow", &[&msg]).await;
            } else {
                assert_ne!(root, id);
                publish(&mut bridge, "noise", &["UNMARKED"]).await;
                publish(
                    &mut bridge,
                    "second",
                    &[&format!(
                        "[replay:{id}] 先测首屏绘制时间，再测首次可输入时间。"
                    )],
                )
                .await;
                // A late response for the first task, split across its router prefix and body.
                publish(
                    &mut bridge,
                    "first",
                    &[
                        "[rep",
                        &format!("lay:{root}] Markdown 适合阅读，"),
                        "JSONL 适合逐条处理。",
                    ],
                )
                .await;
            }
        }
    };
    let shutdown = tokio_util::sync::CancellationToken::new();
    let heartbeat = crate::kit::entry::spawn_render_heartbeat(shutdown.clone());
    ratatui_kit::crossterm::execute!(
        std::io::stdout(),
        ratatui_kit::crossterm::event::EnableMouseCapture,
        ratatui_kit::crossterm::event::EnableBracketedPaste
    )
    .unwrap();
    let mut shell = element!(AppShell);
    tokio::select! {
        _ = provider => panic!("submission channel closed"),
        result = shell.fullscreen() => result.expect("fullscreen fixture"),
    }
    shutdown.cancel();
    let _ = heartbeat.await;
}
