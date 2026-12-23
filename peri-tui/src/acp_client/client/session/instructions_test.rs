//! 交互式 TUI 会话指令（`_meta["peri.instructions"]`）的注入边界。

use super::AcpTuiClient;

use peri_acp::transport::AcpTransport;
use peri_acp::transport::mpsc::MpscServerTransport;
use peri_acp::transport::types::IncomingMessage;
use peri_acp::transport::types::RequestId;
use serde_json::Value;
use std::time::Duration;

const INSTRUCTIONS_KEY: &str = "peri.instructions";

#[test]
fn test_quest_instructions_are_opt_in_and_fit_server_admission() {
    let chat = super::transition::interactive_instructions(false);
    let quest = super::transition::interactive_instructions(true);
    assert_eq!(chat, crate::acp_client::TUI_SESSION_INSTRUCTIONS);
    assert!(!chat.contains("[replay:"));
    assert!(quest.starts_with(chat.as_ref()));
    assert!(quest.contains("## Quest mode"));
    assert!(quest.contains("## Task handling"));
    assert!(quest.contains("[replay:{id}]"));
    assert!(quest.contains("[replay:Qabc123]"));
    assert!(quest.contains("multitask"));
    assert!(quest.contains("DiscoverSkillsTool"));
    assert!(quest.contains("SkillTool"));
    assert!(quest.contains("contract"));
    assert!(quest.contains("dispatch"));
    assert!(quest.contains("evidence"));
    assert!(
        quest
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .contains("track each task by its Quest ID")
    );
    assert!(!chat.contains("## Task handling"));
    assert!(!chat.contains("multitask"));
    assert!(!chat.contains("DiscoverSkillsTool"));
    assert!(quest.len() <= 64 * 1024);
    assert!(!quest.contains(peri_acp_types::model::SYSTEM_PROMPT_DYNAMIC_BOUNDARY));
}

fn interactive_client() -> (AcpTuiClient, MpscServerTransport) {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new_interactive(transport);
    (client, server)
}

fn headless_client() -> (AcpTuiClient, MpscServerTransport) {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _, _) = AcpTuiClient::new(transport);
    (client, server)
}

async fn next_request(server: &MpscServerTransport) -> (RequestId, String, Value) {
    let message = tokio::time::timeout(Duration::from_secs(5), server.recv())
        .await
        .expect("expected a client request")
        .expect("transport must stay open");
    let IncomingMessage::Request { id, method, params } = message else {
        panic!("expected request, got {message:?}")
    };
    (id, method, params)
}

/// 正文本身必须满足服务端准入：非空、≤64 KiB、不含保留的 cache 边界控制字。
#[test]
fn tui_session_instructions_fit_server_admission() {
    let instructions = crate::acp_client::TUI_SESSION_INSTRUCTIONS;
    assert!(!instructions.trim().is_empty(), "指令正文不得为空");
    assert!(
        instructions.len() <= 64 * 1024,
        "指令正文 {} 字节超过服务端 64 KiB 准入上限",
        instructions.len()
    );
    assert!(
        !instructions.contains(peri_acp_types::model::SYSTEM_PROMPT_DYNAMIC_BOUNDARY),
        "指令正文不得含保留的 cache boundary 控制字"
    );
}

/// 交互式 `session/new` 冻结指令，Headless 不注入。
#[tokio::test]
#[serial_test::serial]
async fn interactive_new_session_carries_instructions_and_headless_does_not() {
    crate::kit::atoms::init_atoms();

    let (interactive, interactive_server) = interactive_client();
    let opener = interactive.clone();
    let create = tokio::spawn(async move { opener.new_session("/tmp", None).await });
    let (id, method, params) = next_request(&interactive_server).await;
    assert_eq!(method, "session/new");
    assert_eq!(
        params["_meta"][INSTRUCTIONS_KEY],
        crate::acp_client::TUI_SESSION_INSTRUCTIONS
    );
    interactive_server
        .send_response(id, Ok(serde_json::json!({"sessionId": "interactive"})))
        .await
        .expect("interactive session/new response must be delivered");
    assert_eq!(
        create
            .await
            .expect("interactive new session task must not panic")
            .expect("interactive new session must succeed"),
        "interactive"
    );

    let (headless, headless_server) = headless_client();
    let opener = headless.clone();
    let create = tokio::spawn(async move { opener.new_session("/tmp", None).await });
    let (id, method, params) = next_request(&headless_server).await;
    assert_eq!(method, "session/new");
    assert!(
        params.get("_meta").is_none(),
        "Headless session/new 不得带 _meta：{params}"
    );
    headless_server
        .send_response(id, Ok(serde_json::json!({"sessionId": "headless"})))
        .await
        .expect("headless session/new response must be delivered");
    assert_eq!(
        create
            .await
            .expect("headless new session task must not panic")
            .expect("headless new session must succeed"),
        "headless"
    );
}

/// `session/resume` 恢复服务端已冻结的旧值，客户端不补注入。
#[tokio::test]
#[serial_test::serial]
async fn session_load_does_not_carry_instructions() {
    crate::kit::atoms::init_atoms();

    let (client, server) = interactive_client();
    let loader = client.clone();
    let load = tokio::spawn(async move { loader.load_session("existing", "/tmp", None).await });
    let (id, method, params) = next_request(&server).await;
    assert_eq!(method, "session/resume");
    assert!(
        params
            .get("_meta")
            .and_then(|meta| meta.get(INSTRUCTIONS_KEY))
            .is_none(),
        "session/resume 不得补注入 peri.instructions：{params}"
    );
    server
        .send_response(id, Ok(serde_json::json!({})))
        .await
        .expect("session/resume response must be delivered");
    assert_eq!(
        load.await
            .expect("load session task must not panic")
            .expect("load session must succeed"),
        "existing"
    );
}

#[test]
fn tui_mermaid_prompt_example_passes_both_renderers() {
    use peri_tui_components::mermaid::engine::{RenderEngine, render_final_with, render_full_with};
    use peri_tui_components::mermaid::stream::DiagramMode;
    // Windows 检出可能把 include_str! 的换行转成 CRLF，解析前统一回 LF。
    let instructions = crate::acp_client::TUI_SESSION_INSTRUCTIONS.replace("\r\n", "\n");
    let (_, rest) = instructions
        .split_once("```mermaid\n")
        .expect("the prompt contains a Mermaid example");
    let (source, _) = rest
        .split_once("\n```")
        .expect("the example fence is closed");
    for engine in [RenderEngine::Limu, RenderEngine::MermaidText] {
        let inline = render_final_with(engine, source, DiagramMode::Flowchart, 40)
            .expect("the proposed authoring syntax must render at TUI width");
        assert!(!inline.lines().is_empty(), "{engine:?}");
        let full = render_full_with(engine, source, DiagramMode::Flowchart, 100)
            .expect("the same source must open in the full viewer");
        assert!(!full.lines().is_empty(), "{engine:?}");
    }
}

/// Exercise the shipped sample, including its hidden branch, through the same
/// Markdown and state evaluator used to render assistant messages.
#[test]
fn tui_genui_prompt_examples_render_and_toggle_at_terminal_widths() {
    use peri_genui::EvalContext;
    use peri_tui_components::genui::{GenUiAction, render};
    use peri_tui_components::markdown::{MarkdownSegment, parse_markdown};
    use ratatui::style::Color;
    use ratatui_kit::prelude::Palette;

    let instructions = crate::acp_client::TUI_SESSION_INSTRUCTIONS.replace("\r\n", "\n");
    let segments = parse_markdown(&instructions, 80, Palette::default(), Color::Reset);
    let mut examples = 0;
    let mut toggles = 0;
    for segment in &segments {
        let MarkdownSegment::GenUi(segment) = segment else {
            continue;
        };
        examples += 1;
        assert!(!segment.partial && !segment.parsed.incomplete);
        assert!(
            segment.parsed.errors.is_empty(),
            "{:?}",
            segment.parsed.errors
        );
        let theme = peri_theme::builtin::dark_theme();
        for width in [24, 40, 80, 120] {
            let mut context = EvalContext::default();
            let draw = |context: &EvalContext| {
                let result = render(segment, width, &theme, Some(context));
                assert!(!result.lines.is_empty());
                assert!(result.lines.iter().all(|line| line.width() <= width));
                let text = result
                    .lines
                    .iter()
                    .map(ToString::to_string)
                    .collect::<String>();
                assert!(!text.contains("gen-ui:"), "{text}");
                (result.buttons, text)
            };
            let (buttons, text) = draw(&context);
            for button in buttons {
                let GenUiAction::Set(name, expr) = &button.action else {
                    continue;
                };
                toggles += 1;
                assert!(text.contains("0–12") && text.contains("4–9"), "{text}");
                assert!(!text.contains("Workers"));
                for expanded in [true, false] {
                    let value = context.evaluate_expression(&segment.parsed, expr).unwrap();
                    context.state.insert(name.clone(), value);
                    let (buttons, changed) = draw(&context);
                    assert_eq!(changed.contains("Workers: 4"), expanded, "{changed}");
                    assert_eq!(
                        buttons[0].label,
                        if expanded {
                            "Hide details"
                        } else {
                            "Show details"
                        }
                    );
                    if !expanded {
                        assert_eq!(text, changed);
                    }
                }
            }
        }
    }
    assert_eq!(examples, instructions.matches("```gen-ui\n").count());
    assert!(
        toggles > 0,
        "the local disclosure example must be executable"
    );
}

#[test]
fn exact_comparisons_keep_the_native_markdown_path() {
    use peri_tui_components::markdown::{MarkdownSegment, parse_markdown};
    use ratatui::style::Color;
    use ratatui_kit::prelude::Palette;
    let prompt = crate::acp_client::TUI_SESSION_INSTRUCTIONS;
    assert!(prompt.contains("native Markdown pipe table"));
    assert!(!prompt.contains("Table("));
    let table = "| 方案 | p95 ms | MiB |\n| --- | ---: | ---: |\n| 基线 | 156 | 312 |\n| 缓存 | 103 | 338 |";
    for width in [24, 40, 80, 120] {
        let parts = parse_markdown(table, width, Palette::default(), Color::Reset);
        assert!(matches!(parts.as_slice(), [MarkdownSegment::Table(_)]));
    }
}
