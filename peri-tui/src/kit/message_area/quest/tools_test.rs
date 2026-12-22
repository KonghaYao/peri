use super::*;
use crate::kit::acp_types::{ToolCardAccumulator, build_tool_card};
use crate::kit::tui_render_unit::{FoldState, TuiCollapsedGroup, TuiUserBubble};
use peri_theme::builtin::dark_theme;

fn card(id: &str, name: &str, running: bool) -> TuiRenderUnit {
    let mut tool = ToolCardAccumulator::new(id.into(), name.into(), "private arguments".into());
    if !running {
        tool.finish("private output".into(), false, Default::default);
    }
    TuiRenderUnit::TuiToolCard(build_tool_card(&tool, running))
}

fn group(members: Vec<TuiRenderUnit>) -> TuiRenderUnit {
    TuiRenderUnit::TuiCollapsedGroup(TuiCollapsedGroup {
        key: "tool:start".into(),
        title: "unrelated group summary".into(),
        count: members.len() as u32,
        failed_count: 0,
        view_models: members,
        fold: FoldState::Collapsed,
        is_working: false,
        content_hash: 0,
    })
}

fn snapshot(items: Vec<TuiRenderUnit>) -> ViewModelsSnapshot {
    ViewModelsSnapshot {
        items: items.into_iter().collect(),
        generation: 1,
    }
}

#[test]
fn latest_twenty_calls_cross_group_boundaries_but_ignore_duplicate_cards() {
    let mut units = vec![card("old", "Edit", false)];
    units.push(group(
        (1..=18)
            .map(|n| card(&n.to_string(), "Read", false))
            .collect(),
    ));
    units.push(TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(
        "[Q1] task".into(),
    )));
    units.push(card("19", "Grep", true));
    units.push(group(vec![
        card("19", "Grep", false),
        card("20", "Glob", true),
    ]));
    let data = snapshot(units);
    crate::i18n::with_language("zh-CN", || {
        let line = summary(&data, 90, &dark_theme()).unwrap().to_string();
        assert_eq!(line, " 工具 · 最近 20 次  Read ×18  Glob ×1  Grep ×1");
    })
    .unwrap();
}

#[test]
fn no_empty_row_or_leaked_arguments_and_narrow_widths_never_wrap() {
    let theme = dark_theme();
    assert!(summary(&snapshot(vec![]), 80, &theme).is_none());
    let data = snapshot(vec![
        card("", "一段工具名\n\t\u{1b}工具", true),
        card("", "一段工具名\n\t\u{1b}工具", false),
        card("2", "Write", false),
    ]);
    for language in ["en", "zh-CN"] {
        crate::i18n::with_language(language, || {
            for width in 0..=90 {
                if let Some(line) = summary(&data, width, &theme) {
                    assert!(line.width() <= width);
                    assert!(!line.to_string().contains(['\n', '\t', '\u{1b}']));
                    assert!(!line.to_string().contains("private"));
                }
            }
            assert!(
                summary(&data, 90, &theme)
                    .unwrap()
                    .to_string()
                    .contains("工具 ×2")
            );
        })
        .unwrap();
    }
}
