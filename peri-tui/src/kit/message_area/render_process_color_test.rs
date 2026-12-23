use super::{EntryStatus, FoldState, TuiAssistantBubble, TuiReasoningBlock, TuiRenderUnit};
use crate::kit::message_area::{grid::GridSpec, render};
use peri_theme::atoms::THEME_ATOM;

#[test]
fn process_text_separates_labels_and_body_without_tinting_text_zone() {
    let (muted, body_gray, markdown) = {
        let state = THEME_ATOM.state();
        let theme = state.read();
        (
            theme.semantic.text.muted,
            render::process_body_color(&theme.semantic.text),
            theme.component.markdown.text,
        )
    };
    let grid = GridSpec::grid_for(100);
    let assistant = |text: String| {
        TuiRenderUnit::TuiAssistantBubble(
            TuiAssistantBubble {
                text,
                reasoning: Some(TuiReasoningBlock {
                    text: "example reasoning".into(),
                    fold: FoldState::Expanded,
                    status: EntryStatus::Completed,
                    is_running: false,
                    started_at: None,
                    duration_ms: Some(1000),
                }),
                message_id: None,
                started_at: None,
                duration_ms: None,
                content_hash: 0,
            }
            .into(),
        )
    };
    let process = render::vm_to_lines(&assistant("过程 **已检查** `inline`".into()), &grid);
    for (needle, color) in [
        ("Thought", muted),
        ("example reasoning", body_gray),
        ("过程", body_gray),
        ("已检查", body_gray),
        ("inline", body_gray),
    ] {
        let span = process
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content.contains(needle))
            .expect(needle);
        assert_eq!(span.style.fg, Some(color), "{needle}");
    }
    let lines = render::vm_to_lines(
        &assistant(format!("正文 {}", "ordinary response ".repeat(10))),
        &grid,
    );
    let span = lines
        .iter()
        .flat_map(|line| &line.spans)
        .find(|span| span.content.contains('正'))
        .expect("正文");
    assert_eq!(span.style.fg, Some(markdown));
}

#[test]
fn process_agent_and_tool_names_use_the_same_muted_foreground() {
    let muted = THEME_ATOM.state().read().semantic.text.muted;
    let grid = GridSpec::grid_for(100);
    let agent = super::subagent_group(im::Vector::new(), true, false, None);
    let TuiRenderUnit::TuiSubAgentGroup(group) = &agent else {
        panic!("expected sub-agent group");
    };
    let expected_name = if group.agent_name.trim().is_empty() {
        &group.agent_id
    } else {
        &group.agent_name
    };
    for (entry, needle) in [
        (agent.clone(), expected_name.as_str()),
        (
            TuiRenderUnit::TuiToolCard(super::tool_card(
                "mcp__example__list",
                "updated",
                false,
                false,
            )),
            "mcp__example__list",
        ),
    ] {
        let lines = render::vm_to_lines(&entry, &grid);
        assert!(
            lines
                .iter()
                .flat_map(|line| &line.spans)
                .any(|span| { span.content == needle && span.style.fg == Some(muted) }),
            "{needle}"
        );
    }
}

#[test]
fn process_body_uses_neutral_gray_between_metadata_and_primary() {
    use ratatui_kit::ratatui::style::Color;
    for (theme, gray) in [
        (peri_theme::builtin::dark_theme(), 179),
        (peri_theme::builtin::light_theme(), 98),
    ] {
        assert_eq!(
            render::process_body_color(&theme.semantic.text),
            Color::Rgb(gray, gray, gray)
        );
    }
}

#[test]
fn process_tool_header_stays_muted_while_expanded_output_uses_body_gray() {
    let grid = GridSpec::grid_for(100);
    let mut data = super::tool_card("mcp__example__list", "brief summary", false, false);
    data.fold = FoldState::Expanded;
    data.output_summary = "body output".into();
    let lines = render::vm_to_lines(&TuiRenderUnit::TuiToolCard(data), &grid);
    let env = crate::kit::entry_render_cache::RenderEnv::current();
    let text = &env.theme.semantic.text;
    for (needle, color) in [
        ("mcp__example__list", text.muted),
        ("brief summary", text.muted),
        ("body output", render::process_body_color(text)),
    ] {
        assert!(
            lines
                .iter()
                .flat_map(|line| &line.spans)
                .any(|span| span.content.contains(needle) && span.style.fg == Some(color)),
            "{needle}"
        );
    }
}
