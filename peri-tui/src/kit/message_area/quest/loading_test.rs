use super::*;
use crate::kit::acp_events::{acp_events_test::make_fold_test_state, dispatch_and_notify};
use crate::kit::acp_types::AcpEventData;
use crate::kit::atoms::ViewModelsSnapshot;
use crate::kit::message_area::grid::GridSpec;
use crate::kit::stream_data::{TuiTextChunk, TuiToolEnded, TuiToolStarted};
use crate::kit::tool_display::format_tool_name;
use crate::kit::tui_render_unit::{
    EntryStatus, FoldState, TuiAssistantBubble, TuiCollapsedGroup, TuiReasoningBlock,
    TuiRenderUnit, TuiSubAgentGroup, TuiToolCard, TuiToolPresentation, TuiUserBubble,
};
use peri_theme::builtin::dark_theme;
use ratatui_kit::ratatui::buffer::Buffer;
use serial_test::serial;
use std::sync::Arc;
use std::time::Instant;
use unicode_width::UnicodeWidthStr;

fn snapshot(items: Vec<TuiRenderUnit>) -> ViewModelsSnapshot {
    ViewModelsSnapshot {
        items: items.into_iter().collect(),
        generation: 1,
    }
}

fn tool_card(id: &str, name: &str, is_running: bool) -> TuiRenderUnit {
    TuiRenderUnit::TuiToolCard(TuiToolCard {
        tool_id: id.into(),
        tool_name: name.into(),
        input_summary: String::new(),
        output_summary: String::new(),
        is_error: false,
        is_running,
        running_duration_ms: None,
        completed_duration_ms: None,
        diff: None,
        presentation: TuiToolPresentation::Generic,
        fold: FoldState::Collapsed,
        user_modified: false,
        content_hash: 0,
        tool_calls_count: 0,
        images: Vec::new(),
        images_omitted: 0,
    })
}

fn bubble(started_at: Option<Instant>, reasoning_running: bool) -> TuiRenderUnit {
    let reasoning = reasoning_running.then(|| TuiReasoningBlock {
        text: "thinking".into(),
        fold: FoldState::Collapsed,
        status: EntryStatus::Running,
        is_running: true,
        started_at: Some(Instant::now()),
        duration_ms: None,
    });
    TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
        text: "answer".into(),
        reasoning,
        message_id: None,
        started_at,
        duration_ms: None,
        content_hash: 0,
    }))
}

fn collapsed(children: Vec<TuiRenderUnit>) -> TuiRenderUnit {
    TuiRenderUnit::TuiCollapsedGroup(TuiCollapsedGroup {
        key: "group".into(),
        title: "group".into(),
        count: children.len() as u32,
        failed_count: 0,
        view_models: children,
        fold: FoldState::Collapsed,
        is_working: true,
        content_hash: 0,
    })
}

fn user(text: &str) -> TuiRenderUnit {
    TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(text.into()))
}

fn subagent(children: Vec<TuiRenderUnit>, name: &str) -> TuiRenderUnit {
    TuiRenderUnit::TuiSubAgentGroup(TuiSubAgentGroup::new(
        "instance".into(),
        "agent".into(),
        name.into(),
        children.into_iter().collect(),
        false,
        EntryStatus::Running,
        false,
        None,
    ))
}

#[test]
fn empty_snapshot_is_thinking_and_completed_tools_are_ignored() {
    assert_eq!(
        activity::activity(&snapshot(Vec::new())),
        activity::Activity::Thinking
    );
    let historical = snapshot(vec![tool_card("tool-1", "Bash", false)]);
    assert_eq!(
        activity::activity(&historical),
        activity::Activity::Thinking
    );
}

#[test]
fn running_tool_wins_over_streaming_answer() {
    let data = snapshot(vec![
        tool_card("tool-old", "Read", false),
        bubble(Some(Instant::now()), false),
        tool_card("tool-1", "Bash", true),
    ]);
    assert_eq!(
        activity::activity(&data),
        activity::Activity::Tool(format_tool_name("Bash"))
    );
}

#[test]
fn running_tool_found_inside_collapsed_group_and_subagent() {
    let grouped = snapshot(vec![collapsed(vec![
        tool_card("tool-old", "Read", false),
        tool_card("tool-2", "folder_operations", true),
    ])]);
    assert_eq!(
        activity::activity(&grouped),
        activity::Activity::Tool(format_tool_name("folder_operations"))
    );

    let nested = snapshot(vec![subagent(
        vec![tool_card("tool-3", "Bash", true)],
        "coder",
    )]);
    assert_eq!(
        activity::activity(&nested),
        activity::Activity::Tool(format_tool_name("Bash"))
    );

    let running_subagent = snapshot(vec![subagent(Vec::new(), "coder")]);
    assert_eq!(
        activity::activity(&running_subagent),
        activity::Activity::Tool("coder".into())
    );
}

#[test]
fn streaming_bubble_and_running_reasoning_are_answering() {
    assert_eq!(
        activity::activity(&snapshot(vec![bubble(Some(Instant::now()), false)])),
        activity::Activity::Answering
    );
    assert_eq!(
        activity::activity(&snapshot(vec![bubble(None, true)])),
        activity::Activity::Answering
    );
    assert_eq!(
        activity::activity(&snapshot(vec![bubble(None, false)])),
        activity::Activity::Thinking
    );
}

#[test]
fn stale_running_entries_before_the_last_turn_do_not_override_current_answer() {
    let mut items = vec![
        user("[Q1] earlier"),
        tool_card("old-tool", "Bash", true),
        subagent(Vec::new(), "coder"),
    ];
    items.extend((0..2_000).map(|index| tool_card(&format!("old-{index}"), "Read", false)));
    items.push(user("[Q2] current"));
    items.push(bubble(Some(Instant::now()), false));
    assert_eq!(
        activity::activity(&snapshot(items)),
        activity::Activity::Answering
    );

    let stale_only = snapshot(vec![
        subagent(Vec::new(), "coder"),
        tool_card("old-tool", "Bash", true),
        user("[Q2] current"),
    ]);
    assert_eq!(
        activity::activity(&stale_only),
        activity::Activity::Thinking
    );
}

#[test]
fn current_turn_running_tools_in_roots_groups_and_subagents_still_win() {
    let root = snapshot(vec![
        user("[Q1] earlier"),
        tool_card("old-tool", "Read", true),
        user("[Q2] current"),
        bubble(Some(Instant::now()), false),
        tool_card("current-tool", "Bash", true),
    ]);
    assert_eq!(
        activity::activity(&root),
        activity::Activity::Tool(format_tool_name("Bash"))
    );

    let grouped = snapshot(vec![
        user("[Q1] earlier"),
        tool_card("old-tool", "Read", true),
        user("[Q2] current"),
        collapsed(vec![
            tool_card("done", "Read", false),
            tool_card("current-tool", "folder_operations", true),
        ]),
    ]);
    assert_eq!(
        activity::activity(&grouped),
        activity::Activity::Tool(format_tool_name("folder_operations"))
    );

    let nested = snapshot(vec![
        user("[Q1] earlier"),
        subagent(vec![tool_card("old-child", "Read", true)], "old"),
        user("[Q2] current"),
        subagent(vec![tool_card("current-child", "Bash", true)], "coder"),
    ]);
    assert_eq!(
        activity::activity(&nested),
        activity::Activity::Tool(format_tool_name("Bash"))
    );

    let running_subagent = snapshot(vec![
        user("[Q1] earlier"),
        subagent(Vec::new(), "old"),
        user("[Q2] current"),
        subagent(Vec::new(), "coder"),
    ]);
    assert_eq!(
        activity::activity(&running_subagent),
        activity::Activity::Tool("coder".into())
    );
}

#[test]
fn activity_cache_reuses_the_scan_for_the_same_snapshot_generation() {
    let mut cache = activity::Cache::default();
    let first = snapshot(vec![bubble(Some(Instant::now()), false)]);
    assert_eq!(cache.activity(&first), &activity::Activity::Answering);

    // Same generation means the same published snapshot; heartbeat frames
    // must not rescan even if a different snapshot value is on hand.
    let same_generation = snapshot(vec![tool_card("tool-2", "Bash", true)]);
    assert_eq!(same_generation.generation, first.generation);
    assert_eq!(
        cache.activity(&same_generation),
        &activity::Activity::Answering
    );

    let next = ViewModelsSnapshot {
        items: same_generation.items.clone(),
        generation: first.generation + 1,
    };
    assert_eq!(
        cache.activity(&next),
        &activity::Activity::Tool(format_tool_name("Bash"))
    );
}

#[test]
fn loading_line_truncates_to_narrow_width() {
    crate::i18n::init(Some("en"));
    let theme = dark_theme();
    let line = activity::loading_line(
        &activity::Activity::Tool("super_long_tool_name_that_cannot_fit".into()),
        &theme,
        0,
        37,
    );
    assert!(line.width() <= 37, "{line:?}");
    let text = line.to_string();
    assert!(text.contains("Running tool"), "{text}");
    assert!(text.contains('…'), "{text}");
    assert!(!text.contains("cannot_fit"), "{text}");
}

fn spawn_isolated(name: &str, flag: &str) -> bool {
    if std::env::var_os(flag).is_some() {
        crate::i18n::init(Some("en"));
        atoms::init_atoms();
        quest::apply_quest_mode_beta(true);
        atoms::ACTIVE_SESSION_ID.set("quest-loading".to_owned());
        atoms::ACTIVE_EXECUTION_CWD.set(Some("workspace".to_owned()));
        return false;
    }
    let home = tempfile::tempdir().unwrap();
    let test = format!("{}::{name}", module_path!().split_once("::").unwrap().1);
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env(flag, "1")
        .output()
        .unwrap();
    assert!(
        result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
        "{result:?}"
    );
    true
}

fn buffer_text(buffer: &Buffer) -> String {
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_quest(width: u16, height: u16) -> String {
    let grid = GridSpec::grid_for(width);
    let buffer =
        ratatui_kit::test_util::render_frames(element!(QuestArea(grid: grid)), width, height, 4);
    buffer_text(&buffer)
}

#[test]
#[serial]
fn mounted_quest_loading_line_tracks_turn_stages_and_restores_height() {
    const TEST: &str = "mounted_quest_loading_line_tracks_turn_stages_and_restores_height";
    if spawn_isolated(TEST, "PERI_QUEST_LOADING_TEST") {
        return;
    }
    let mut bridge = make_fold_test_state();
    for index in 1..=12 {
        dispatch_and_notify(
            &mut bridge,
            &AcpEventData::LocalUserBubble {
                text: format!("[Q{index}] task {index}"),
                attachments: Vec::new(),
            },
        );
    }
    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::PromptSubmitted {
            request_id: Some("req".into()),
        },
    );
    assert!(atoms::ACP_STATE.state().read().is_loading);

    let thinking = crate::i18n::tr("quest-loading-thinking");
    let answering = crate::i18n::tr("quest-loading-answer");
    let tools_label = |tool: &str| {
        crate::i18n::tr_args("quest-loading-tools", &[("tool".to_string(), tool.into())])
    };

    let screen = render_quest(78, 17);
    assert!(
        screen
            .lines()
            .last()
            .is_some_and(|line| line.contains(&thinking)),
        "{screen}"
    );
    assert!(
        !screen.contains("Tools · last") && !screen.contains("工具 · 最近"),
        "{screen}"
    );
    assert!(!screen.contains("Brewed for"), "{screen}");

    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::ToolStarted(TuiToolStarted {
            tool_id: "tool-1".into(),
            tool_name: "Bash".into(),
            input_summary: "ls".into(),
            raw_input: serde_json::json!({"command": "ls"}),
            agent_id: None,
            origin_message_id: None,
            origin_readable: None,
        }),
    );
    let screen = render_quest(78, 17);
    let expected_tool = tools_label(&format_tool_name("Bash"));
    let bottom = screen.lines().last().unwrap_or_default();
    assert!(bottom.contains(&expected_tool), "{screen}");
    assert!(
        !screen.contains("Tools · last") && !screen.contains("工具 · 最近"),
        "{screen}"
    );

    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::ToolEnded(TuiToolEnded {
            images: Vec::new(),
            images_omitted: 0,
            tool_id: "tool-1".into(),
            output_summary: "output".into(),
            is_error: false,
            agent_id: None,
        }),
    );
    let screen = render_quest(78, 17);
    let bottom = screen.lines().last().unwrap_or_default();
    assert!(!bottom.contains(&format_tool_name("Bash")), "{screen}");
    assert!(bottom.contains(&thinking), "{screen}");

    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::TextChunk(TuiTextChunk {
            text: "[replay:Q12] streaming answer".into(),
            message_id: Some("msg".into()),
            agent_id: None,
        }),
    );
    let screen = render_quest(78, 17);
    assert!(screen.contains("streaming answer"), "{screen}");
    let bottom = screen.lines().last().unwrap_or_default();
    assert!(bottom.contains(&answering), "{screen}");
    assert!(!bottom.contains(&thinking), "{screen}");

    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::AgentDone {
            request_id: Some("req".into()),
        },
    );
    assert!(!atoms::ACP_STATE.state().read().is_loading);
    let screen = render_quest(78, 17);
    assert!(!screen.contains(&thinking), "{screen}");
    assert!(!screen.contains(&answering), "{screen}");
    assert!(
        screen
            .lines()
            .last()
            .is_some_and(|line| !line.trim().is_empty() && !line.contains("Thinking")),
        "{screen}"
    );

    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::PromptSubmitted {
            request_id: Some("req-suspend".into()),
        },
    );
    assert!(atoms::ACP_STATE.state().read().is_loading);
    dispatch_and_notify(&mut bridge, &AcpEventData::TurnSuspended);
    assert!(!atoms::ACP_STATE.state().read().is_loading);
    let screen = render_quest(78, 17);
    assert!(!screen.contains(&thinking), "{screen}");

    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::PromptSubmitted {
            request_id: Some("req-interrupt".into()),
        },
    );
    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::TurnInterrupted {
            reason: "user_cancel".into(),
            request_id: Some("req-interrupt".into()),
        },
    );
    assert!(!atoms::ACP_STATE.state().read().is_loading);
    let screen = render_quest(78, 17);
    assert!(!screen.contains(&thinking), "{screen}");

    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::PromptSubmitted {
            request_id: Some("req-narrow".into()),
        },
    );
    let long_name = "super_long_tool_name_that_will_not_fit_on_a_narrow_terminal_screen";
    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::ToolStarted(TuiToolStarted {
            tool_id: "tool-long".into(),
            tool_name: long_name.into(),
            input_summary: String::new(),
            raw_input: serde_json::json!({}),
            agent_id: None,
            origin_message_id: None,
            origin_readable: None,
        }),
    );
    let screen = render_quest(38, 17);
    let rows: Vec<_> = screen.lines().collect();
    let bottom = rows.last().copied().unwrap_or_default();
    assert!(bottom.contains("Running tool"), "{screen}");
    // 无 TTY 时终端尺寸回退为 0，滚动条落到窗口最右列，`▼` 会紧跟在加载条后。
    assert!(bottom.trim_end_matches('▼').ends_with('…'), "{screen}");
    assert!(!screen.contains(long_name), "{screen}");
    assert_eq!(screen.matches("Running tool").count(), 1, "{screen}");
    for row in rows {
        assert!(UnicodeWidthStr::width(row) <= 38, "row overflows: {row:?}");
    }
}

#[test]
#[serial]
fn tiny_quest_window_keeps_toolbar_above_the_loading_line() {
    const TEST: &str = "tiny_quest_window_keeps_toolbar_above_the_loading_line";
    if spawn_isolated(TEST, "PERI_QUEST_TINY_LOADING_TEST") {
        return;
    }
    let mut bridge = make_fold_test_state();
    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::LocalUserBubble {
            text: "[Q1] tiny task".into(),
            attachments: Vec::new(),
        },
    );
    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::PromptSubmitted {
            request_id: Some("req".into()),
        },
    );
    let thinking = crate::i18n::tr("quest-loading-thinking");
    let screen = render_quest(78, 2);
    let rows: Vec<_> = screen.lines().collect();
    assert_eq!(rows.len(), 2, "{screen}");
    assert!(
        rows[0].contains("Quest") && rows[0].contains("Chat") && rows[0].contains("All"),
        "{screen}"
    );
    assert!(rows[1].contains(&thinking), "{screen}");
}

#[test]
#[serial]
fn chat_tab_keeps_its_own_footer_without_quest_loading_line() {
    const TEST: &str = "chat_tab_keeps_its_own_footer_without_quest_loading_line";
    if spawn_isolated(TEST, "PERI_QUEST_CHAT_LOADING_TEST") {
        return;
    }
    let mut bridge = make_fold_test_state();
    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::LocalUserBubble {
            text: "[Q1] chat tab task".into(),
            attachments: Vec::new(),
        },
    );
    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::PromptSubmitted {
            request_id: Some("req".into()),
        },
    );
    let thinking = crate::i18n::tr("quest-loading-thinking");
    let answering = crate::i18n::tr("quest-loading-answer");
    let quest_screen = render_quest(78, 17);
    assert!(quest_screen.contains(&thinking), "{quest_screen}");

    super::probe::install(Box::new(|state, phase| {
        if matches!(phase, super::probe::Phase::Before) {
            state.write_no_update().chat = true;
        }
    }));
    let grid = GridSpec::grid_for(78);
    let buffer = ratatui_kit::test_util::render_frames(element!(QuestArea(grid: grid)), 78, 17, 4);
    super::probe::clear();
    let chat_screen = buffer_text(&buffer);
    assert!(chat_screen.contains("[Q1] chat tab task"), "{chat_screen}");
    assert!(!chat_screen.contains(&thinking), "{chat_screen}");
    assert!(!chat_screen.contains(&answering), "{chat_screen}");
    assert!(!chat_screen.contains("Running tool"), "{chat_screen}");
    assert!(
        crate::components::spinner::animation::BRAILLE_FRAMES
            .iter()
            .any(|frame| chat_screen.contains(*frame)),
        "Chat MessageArea footer spinner must still render: {chat_screen}"
    );
}
