//! Linux PTY acceptance fixture: real AppShell, layout, event routing and terminal backend.
//! Run only through scripts/test-transcript-pty.py; no model or durable store is required.
use crate::kit::tui_render_unit::*;
use crate::kit::{AppShell, atoms};
use ratatui_kit::prelude::*;
use std::sync::Arc;

fn assistant(text: String) -> TuiRenderUnit {
    TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            text,
            reasoning: None,
            message_id: None,
            started_at: None,
            duration_ms: Some(250),
            content_hash: 1,
        }
        .into(),
    )
}

fn init_background_child() {
    atoms::BG_TASK_IDENTITY.state().write().insert(
        "pty-bg".into(),
        atoms::BgTaskIdentity {
            kind: "agent".into(),
            agent_id: Some("pty-child".into()),
            agent_name: Some("Acceptance child".into()),
            ..Default::default()
        },
    );
    crate::kit::bg_task_live::init_agent_live_detail(
        "pty-bg",
        "pty-child",
        "Acceptance child",
        Some("pty-child-run"),
    );
}

fn seed_process_group() {
    use crate::kit::acp_events::{acp_events_test::make_fold_test_state, push_view_models};
    use crate::kit::bg_task_live as live;
    use crate::kit::stream_data::{TuiReasoningChunk, TuiTextChunk, TuiToolEnded, TuiToolStarted};

    let mut state = make_fold_test_state();
    atoms::BG_LIVE_DETAIL.state().write().remove("pty-bg");
    init_background_child();
    let thought = |text: &str| {
        live::append_bg_reasoning_chunk(
            "pty-child",
            &TuiReasoningChunk {
                message_id: None,
                agent_id: Some("pty-child".into()),
                text: text.into(),
            },
        );
        live::publish_pending_streams();
    };
    thought("First private fixture marker");
    live::handle_bg_tool_started(
        "pty-child",
        &TuiToolStarted {
            tool_id: "pty-process-tool".into(),
            tool_name: "Read".into(),
            input_summary: "fixture.txt".into(),
            raw_input: serde_json::json!({}),
            origin_message_id: None,
            origin_readable: Some(false),
            agent_id: Some("pty-child".into()),
        },
        None,
        false,
    );
    live::handle_bg_tool_ended(
        "pty-child",
        &TuiToolEnded {
            tool_id: "pty-process-tool".into(),
            output_summary: "Tool result marker".into(),
            is_error: false,
            agent_id: Some("pty-child".into()),
            images_omitted: 0,
            images: vec![],
        },
    );
    thought("Second private fixture marker");
    live::append_bg_text_chunk(
        "pty-child",
        &TuiTextChunk {
            message_id: None,
            agent_id: Some("pty-child".into()),
            text: "Visible final prose".into(),
        },
    );
    live::publish_pending_streams();
    // Feed exactly the same pre-fold units to chat's production publication path.
    state.committed = atoms::BG_LIVE_DETAIL.state().read()["pty-bg"]
        .nested_units
        .clone();
    push_view_models(&mut state);
}

fn seed_tool_image_event(path: &std::path::Path) {
    use crate::kit::stream_data::{TuiToolEnded, TuiToolImage, TuiToolStarted};
    use base64::Engine as _;

    init_background_child();
    crate::kit::bg_task_live::handle_bg_tool_started(
        "pty-child",
        &TuiToolStarted {
            tool_id: "pty-image-result".into(),
            tool_name: "ReadImage".into(),
            input_summary: "Tool-origin pixel acceptance".into(),
            raw_input: serde_json::json!({}),
            origin_message_id: None,
            origin_readable: Some(false),
            agent_id: Some("pty-child".into()),
        },
        None,
        false,
    );
    crate::kit::bg_task_live::handle_bg_tool_ended(
        "pty-child",
        &TuiToolEnded {
            tool_id: "pty-image-result".into(),
            output_summary: "Image payload returned".into(),
            is_error: false,
            agent_id: Some("pty-child".into()),
            images_omitted: 0,
            images: vec![TuiToolImage {
                mime_type: "image/png".into(),
                base64: base64::engine::general_purpose::STANDARD
                    .encode(std::fs::read(path).expect("tool PNG bytes")),
            }],
        },
    );
    assert!(atoms::BG_LIVE_DETAIL.state().read().get("pty-bg").is_some_and(|detail| {
        detail.nested_units.iter().any(|unit| matches!(unit, TuiRenderUnit::TuiToolCard(card) if card.tool_id == "pty-image-result" && card.images.len() == 1))
    }), "production BG tool event must retain and project the attached PNG");
}

#[tokio::test]
#[ignore = "interactive real-terminal fixture; use scripts/test-transcript-pty.py"]
async fn production_app_shell_pty() {
    let timing_subscriber = std::env::var_os("PERI_PTY_TIMING_LOG").map(|path| {
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_env_filter("perf.render=trace")
            .with_writer(std::sync::Mutex::new(
                std::fs::File::create(path).expect("timing log"),
            ))
            .finish()
    });
    let _timing_guard = timing_subscriber.map(tracing::subscriber::set_default);
    crate::i18n::init(Some("en"));
    atoms::init_atoms();
    crate::kit::mermaid::init_preview_worker();
    peri_theme::atoms::init_theme_atoms(Arc::new(peri_theme::builtin::dark_theme()));
    atoms::TERMINAL_CAPS.set(crate::kit::terminal_caps::detect_caps());
    atoms::ACTIVE_SESSION_ID.set("pty-fixture-session".into());
    let artifacts = "**Acceptance bold** and _italic_ and ~~deleted~~.\n\n```gen-ui\n$count = 1\nroot = Stack([Text(\"count=\" + $count), Button(\"add\", @Set($count, $count + 1))])\n```\n\n```mermaid\ngraph TD\nA-->B\n```\n";
    let history = (0..18).map(|n| format!("Reading row {n:02}: 中文🙂 stable reading anchor and a sufficiently long sentence to wrap at narrow widths.\n\n")).collect::<String>();
    let mut nested: im::Vector<TuiRenderUnit> = vec![
        TuiRenderUnit::TuiUserBubble(TuiUserBubble::new("Inspect nested child transcript".into())),
        assistant(format!("{artifacts}\n{history}")),
        TuiRenderUnit::TuiToolCard(TuiToolCard {
            tool_id: "pty-running".into(),
            tool_name: "Read".into(),
            input_summary: "Inspect 中文🙂 source".into(),
            output_summary: String::new(),
            is_error: false,
            is_running: true,
            running_duration_ms: Some(1234),
            completed_duration_ms: None,
            diff: None,
            presentation: TuiToolPresentation::Generic,
            fold: FoldState::Preview,
            user_modified: false,
            content_hash: 2,
            tool_calls_count: 0,
            images: Vec::new(),
            images_omitted: 0,
        }),
    ]
    .into();
    if std::env::var_os("PERI_PTY_RICH").is_some() {
        nested.push_back(assistant("Wide diagram acceptance\n\n```mermaid\ngraph LR\nA[Wide Alpha Acceptance Node]-->B[Wide Beta Acceptance Node]-->C[Wide Gamma Acceptance Node]-->D[Wide Delta Acceptance Node]\n```".into()));
        nested.push_back(TuiRenderUnit::TuiSubAgentGroup(TuiSubAgentGroup {
            instance_id: "pty-grandchild-run".into(),
            agent_id: "pty-grandchild".into(),
            agent_name: "Nested acceptance grandchild".into(),
            view_models: vec![assistant("Grandchild unique nested body marker".into())].into(),
            collapsed: true,
            is_running: false,
            is_background: false,
            is_error: false,
            error_reason: None,
            preview_omitted: false,
            fold: FoldState::Collapsed,
            user_modified: false,
            content_hash: 99,
        }));
    }
    let tool_image = std::env::var("PERI_PTY_IMAGE_ORIGIN").is_ok_and(|value| value == "tool");
    if let Some(path) = std::env::var_os("PERI_PTY_IMAGE").filter(|_| !tool_image) {
        nested.push_back(assistant(format!(
            "Panel pixel acceptance: this standalone local image belongs to this child transcript and must use the real pixel draw hook.\n\n![pixel]({})\n\nImage end marker",
            std::path::Path::new(&path).display()
        )));
    }
    let group = TuiSubAgentGroup {
        instance_id: "pty-child-run".into(),
        agent_id: "pty-child".into(),
        agent_name: "Acceptance child".into(),
        view_models: nested.clone(),
        collapsed: true,
        is_running: true,
        is_background: false,
        is_error: false,
        error_reason: None,
        preview_omitted: false,
        fold: FoldState::Collapsed,
        user_modified: false,
        content_hash: 3,
    };
    atoms::VIEW_MODELS.set(atoms::ViewModelsSnapshot {
        generation: 1,
        items: vec![
            TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(
                "Inspect transcript integration".into(),
            )),
            assistant(format!("{artifacts}\n{history}")),
            TuiRenderUnit::TuiSubAgentGroup(group),
        ]
        .into(),
    });
    atoms::BG_DISPLAY.set(vec![atoms::BgDisplayEntry {
        id: "pty-bg".into(),
        linked_agent_id: Some("pty-child".into()),
        agent_type: "agent".into(),
        desc: "Background-only acceptance".into(),
        current_tool: Some("Read".into()),
        tool_count: 1,
        is_active: true,
        is_error: false,
        created_at: peri_time::monotonic_now(),
        completed_at: None,
    }]);
    let mut active_read = crate::kit::acp_types::ToolCardAccumulator::new(
        "pty-running".into(),
        "Read".into(),
        "Inspect 中文🙂 source".into(),
    );
    active_read.started_at -= std::time::Duration::from_millis(1234);
    atoms::BG_LIVE_DETAIL.state().write().insert(
        "pty-bg".into(),
        atoms::BgLiveDetail {
            status: atoms::BgLiveStatus::Running,
            agent_id: Some("pty-child".into()),
            agent_name: Some("Acceptance child".into()),
            subagent_instance_id: Some("pty-child-run".into()),
            tool_cards: vec![active_read],
            nested_units: nested,
            ..Default::default()
        },
    );
    let process = std::env::var_os("PERI_PTY_PROCESS").is_some();
    if process {
        seed_process_group();
    } else if tool_image {
        seed_tool_image_event(&std::path::PathBuf::from(
            std::env::var_os("PERI_PTY_IMAGE").expect("tool image fixture"),
        ));
    }
    if std::env::var_os("PERI_PTY_DETAIL").is_some() {
        atoms::SELECTED_SUBAGENT_ID.set(Some(
            if tool_image || process {
                "pty-bg"
            } else {
                "pty-child-run"
            }
            .into(),
        ));
        crate::kit::panel_registry::open_panel(crate::app::panel_types::PanelKind::SubAgentDetail);
    }
    let shutdown = tokio_util::sync::CancellationToken::new();
    let heartbeat = crate::kit::entry::spawn_render_heartbeat(shutdown.clone());
    // Test input is an incoming publication boundary, never an alternate renderer
    // or interaction path. The control file lets PTY acceptance publish while read-scrolled.
    let publication = std::env::var_os("PERI_PTY_CONTROL").map(|path| {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {
                        if std::fs::read_to_string(&path).is_ok_and(|value| value == "append") {
                            let _ = std::fs::remove_file(&path);
                            let fresh = assistant("PTY appended child output marker".into());
                            let mut snapshot = atoms::VIEW_MODELS.state().read().clone();
                            let previous_generation = snapshot.generation;
                            let group_slot = snapshot.items.len().saturating_sub(1);
                            if let Some(TuiRenderUnit::TuiSubAgentGroup(group)) = snapshot.items.get(group_slot) {
                                let mut group = group.clone();
                                group.view_models.push_back(fresh.clone());
                                group.recompute_hash();
                                snapshot.items.set(group_slot, TuiRenderUnit::TuiSubAgentGroup(group));
                            }
                            snapshot.items.push_back(fresh.clone());
                            snapshot.generation = previous_generation.wrapping_add(1);
                            atoms::TRANSCRIPT_PUBLICATION.set(atoms::TranscriptPublication {
                                generation: snapshot.generation, previous_generation,
                                changed_from: group_slot, ..Default::default()
                            });
                            atoms::VIEW_MODELS.set(snapshot);
                            if let Some(detail) = atoms::BG_LIVE_DETAIL.state().write().get_mut("pty-bg") {
                                detail.nested_units.push_back(fresh);
                                detail.preview_updated = detail.preview_updated.wrapping_add(1);
                            }
                            atoms::RENDER_HEARTBEAT.set(atoms::RENDER_HEARTBEAT.get().wrapping_add(1));
                        }
                    }
                }
            }
        })
    });

    let _ = ratatui_kit::crossterm::execute!(
        std::io::stdout(),
        ratatui_kit::crossterm::event::EnableMouseCapture
    );
    element!(AppShell)
        .fullscreen()
        .await
        .expect("fullscreen fixture");
    shutdown.cancel();
    let _ = heartbeat.await;
    if let Some(publication) = publication {
        let _ = publication.await;
    }
}
