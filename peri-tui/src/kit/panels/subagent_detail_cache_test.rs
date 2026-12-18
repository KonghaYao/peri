use super::Arc;
use super::ComponentDrawer;
use super::DetailRenderCache;
use super::FoldKey;
use super::GridSpec;
use super::Line;
use super::Rect;
use super::ThemeDefinition;
use super::TuiSubAgentGroup;

use crate::kit::tui_render_unit::{
    EntryStatus, FoldState, TuiAssistantBubble, TuiReasoningBlock, TuiRenderUnit, TuiToolCard,
    TuiToolPresentation,
};

pub(super) fn group(instance_id: &str, text: &str) -> TuiSubAgentGroup {
    let mut bubble = TuiAssistantBubble {
        text: text.into(),
        reasoning: None,
        message_id: None,
        started_at: None,
        duration_ms: None,
        content_hash: 0,
    };
    bubble.recompute_hash();
    TuiSubAgentGroup {
        instance_id: instance_id.into(),
        agent_id: "agent".into(),
        agent_name: "coder".into(),
        view_models: im::vector![TuiRenderUnit::TuiAssistantBubble(bubble.into())],
        collapsed: false,
        is_running: false,
        is_background: false,
        is_error: false,
        error_reason: None,
        preview_omitted: false,
        fold: FoldState::Collapsed,
        user_modified: false,
        content_hash: 0,
    }
}

fn group_with_tool() -> TuiSubAgentGroup {
    let mut group = group("tool-run", "intro");
    let mut tool = TuiToolCard {
        images: Vec::new(),
        images_omitted: 0,
        tool_id: "tool-1".into(),
        tool_name: "Bash".into(),
        input_summary: "echo hello".into(),
        output_summary: "hello".into(),
        is_error: false,
        is_running: false,
        running_duration_ms: None,
        completed_duration_ms: None,
        diff: None,
        presentation: TuiToolPresentation::Generic,
        fold: FoldState::Collapsed,
        user_modified: false,
        content_hash: 0,
        tool_calls_count: 0,
    };
    tool.recompute_hash();
    group
        .view_models
        .push_back(TuiRenderUnit::TuiToolCard(tool));
    group
}

#[test]
#[serial_test::serial]
fn replacing_evicted_preview_releases_body_and_obsolete_fold_state() {
    let mut cache = DetailRenderCache::default();
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    let grid = GridSpec::grid_for(60);
    let mut transcript = group_with_tool();
    let weak = match &transcript.view_models[0] {
        TuiRenderUnit::TuiAssistantBubble(body) => Arc::downgrade(body),
        _ => unreachable!(),
    };
    cache.prepare(&transcript, &grid, theme.clone(), 0, Vec::new());
    cache.focus_next(false);
    cache.toggle_focused(false);
    assert!(!cache.folds.is_empty());
    transcript.view_models = im::Vector::new();
    transcript.preview_omitted = true;
    cache.prepare(&transcript, &grid, theme, 0, Vec::new());
    assert!(
        weak.upgrade().is_none(),
        "detail cache kept an evicted preview alive"
    );
    assert!(cache.folds.is_empty());
    assert_eq!(cache.timeline.len(), 0);
    assert_eq!(cache.source.len(), 0);
}

#[test]
#[serial_test::serial]
fn child_viewport_does_not_publish_main_window_measurements() {
    use crate::kit::atoms::{RENDER_ACHIEVED_EPOCH, TUI_RENDER_CACHE_BYTES, WINDOW_VIEWPORT};
    crate::kit::atoms::init_atoms();
    let before = (
        RENDER_ACHIEVED_EPOCH.get(),
        TUI_RENDER_CACHE_BYTES.get(),
        WINDOW_VIEWPORT.state().read().clone(),
    );
    let mut cache = DetailRenderCache::default();
    cache.set_viewport(0, 6);
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    cache.prepare(
        &group("separate", "separate body"),
        &GridSpec::grid_for(80),
        theme,
        0,
        Vec::new(),
    );
    cache.visible_lines(0..6);
    assert_eq!(RENDER_ACHIEVED_EPOCH.get(), before.0);
    assert_eq!(TUI_RENDER_CACHE_BYTES.get(), before.1);
    assert_eq!(*WINDOW_VIEWPORT.state().read(), before.2);
}

#[test]
#[serial_test::serial]
fn resizing_keeps_the_same_markdown_paragraph_in_the_child_body() {
    crate::kit::atoms::init_atoms();
    let mut cache = DetailRenderCache::default();
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    let body = (0..48).map(|n| format!("Reading row {n:02}: 中文🙂 stable reading anchor and a sufficiently long sentence to wrap at narrow widths.")).collect::<Vec<_>>().join("\n\n");
    let widget = r#"```gen-ui
$expanded = false
root = Stack([Button("change viewport fixture", @Set($expanded, true)), $expanded ? Text("A new line above the reader") : null])
```"#;
    let widget = group("widget", widget).view_models[0].clone();
    let mut group = group("reflow", &body);
    group.view_models.push_front(widget);
    let header = vec![Line::from("child header")];
    const HEIGHT: usize = 16;
    cache.set_viewport(0, HEIGHT);
    cache.prepare(
        &group,
        &GridSpec::grid_for(100),
        theme.clone(),
        0,
        header.clone(),
    );
    let marker_row = |cache: &DetailRenderCache, marker: &str| {
        let slot = &cache.timeline[1];
        cache.slot_start(1)
            + slot
                .wrap_map
                .iter()
                .find(|row| {
                    slot.entry
                        .line(row.logical_idx)
                        .is_some_and(|line| line.to_string().contains(marker))
                })
                .unwrap()
                .visual_start
    };
    // First read the paragraph's final wrapped row, then manually scroll to its start.
    // Repeated resizes must not walk backwards from that continuation to the paragraph start.
    for within in [1, 0] {
        let initial_top = header.len() + marker_row(&cache, "Reading row 12") + within;
        let mut top = initial_top;
        for width in [59, 60, 100, 30, 100] {
            cache.set_viewport(top, HEIGHT);
            cache.prepare(
                &group,
                &GridSpec::grid_for(width),
                theme.clone(),
                0,
                header.clone(),
            );
            top = cache.take_relocated_top().unwrap_or(top);
            if width == 59 && within == 1 {
                // Change the layout in a separate frame, just as a completed diagram/image
                // above the reader can move its screen row between two width changes.
                let old_height = cache.timeline[0].visual_rows;
                let button = &cache.timeline[0].entry.artifacts.genui_buttons[0];
                crate::kit::genui::view_state::apply(
                    button.block.unwrap(),
                    button.parsed.as_deref().unwrap(),
                    &button.action,
                )
                .expect("expand earlier widget");
                cache.set_viewport(top, HEIGHT);
                cache.prepare(
                    &group,
                    &GridSpec::grid_for(width),
                    theme.clone(),
                    0,
                    header.clone(),
                );
                let new_height = cache.timeline[0].visual_rows;
                assert!(new_height > old_height, "the preceding widget grew");
                let moved = cache
                    .take_relocated_top()
                    .expect("widget relocated the text under the reader");
                assert_eq!(moved, top + new_height - old_height);
                top = moved;
            }
            let at = top - header.len();
            let paragraph = marker_row(&cache, "Reading row 12");
            if within == 0 {
                assert_eq!(at, paragraph, "lost paragraph at {width} cols");
            } else {
                assert!(
                    at > paragraph && at < marker_row(&cache, "Reading row 13"),
                    "lost continuation at {width} cols: top={at}, paragraph={paragraph}"
                );
            }
            if width == 100 {
                assert_eq!(
                    at,
                    paragraph + within,
                    "round trip changed the reading position"
                );
            }
        }
    }
}

/// C2：面板与主时间线同用过程区缩进与转场台阶。80 列下面板网格 indent=2，
/// 文本区之后的工具卡片入口绘制共享的进入台阶（`╰─╮`）。
#[test]
#[serial_test::serial]
fn panel_shares_main_timeline_indent_and_zone_transition() {
    let grid = GridSpec::grid_for(80);
    assert_eq!(grid.indent, 2, "80 列网格与主时间线同用过程区缩进");

    let long_text = "这是一段足够长的助手正文，用来确保它落在文本区而不是短回复过程区。\
它需要超过短回复阈值，因此这里再补一段说明：面板与主时间线应当共用同一套 zone 判定，\
后面的工具卡片因此需要由同一套规则生成进入台阶，而不是面板自造的缩进形态。\
再补一句，确保字符数明确越过短回复阈值，避免断言依赖阈值边界。";
    let mut transcript = group("zone-run", long_text);
    transcript
        .view_models
        .push_back(group_with_tool().view_models[1].clone());

    let mut cache = DetailRenderCache::default();
    cache.prepare(
        &transcript,
        &grid,
        Arc::new(peri_theme::builtin::dark_theme()),
        0,
        Vec::new(),
    );
    let rendered: Vec<String> = cache
        .visible_lines(0..cache.height())
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect();
    assert!(
        rendered.iter().any(|line| line.contains("╰─╮")),
        "工具卡片入口应有共享进入台阶：{rendered:#?}"
    );
}

#[test]
#[serial_test::serial]
fn entering_history_releases_the_previous_preview_source() {
    let mut cache = DetailRenderCache::default();
    let transcript = group("old-instance", "large old preview");
    let weak = match &transcript.view_models[0] {
        TuiRenderUnit::TuiAssistantBubble(body) => Arc::downgrade(body),
        _ => unreachable!(),
    };
    cache.prepare(
        &transcript,
        &GridSpec::grid_for(60),
        Arc::new(peri_theme::builtin::dark_theme()),
        0,
        Vec::new(),
    );
    drop(transcript);
    assert!(weak.upgrade().is_some());
    cache.prepare_text(
        vec![Line::from("saved child history")],
        "saved body".into(),
        60,
    );
    assert!(weak.upgrade().is_none());
    assert_eq!(cache.source.len(), 0);
    assert_eq!(cache.height(), 2);
}

#[test]
#[serial_test::serial]
fn forwarded_reminder_can_expand_inside_child_detail_and_expire_its_fold() {
    let mut cache = DetailRenderCache::default();
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    let grid = GridSpec::grid_for(60);
    let mut transcript = group("reminder-instance", "");
    let mut reminder = crate::kit::tui_render_unit::TuiSystemReminder::legacy(
        "child reminder body\nsecond line".into(),
    );
    reminder.summary = "child reminder".into();
    reminder.required = true;
    reminder.recompute_hash();
    let key = FoldKey::SystemReminder(reminder.reminder_id);
    transcript.view_models = im::vector![TuiRenderUnit::TuiSystemReminder(reminder)];
    cache.prepare(&transcript, &grid, theme.clone(), 0, Vec::new());
    cache.focus_next(false);
    assert!(cache.toggle_focused(false));
    assert_eq!(cache.folds.get(&key), Some(&FoldState::Expanded));
    cache.prepare(&transcript, &grid, theme.clone(), 0, Vec::new());
    let expanded = &cache.snapshot.items[0];
    assert!(
        matches!(expanded, TuiRenderUnit::TuiSystemReminder(reminder)
        if reminder.fold == FoldState::Expanded && reminder.body.contains("second line"))
    );
    transcript.view_models = im::Vector::new();
    cache.prepare(&transcript, &grid, theme, 0, Vec::new());
    assert!(cache.folds.is_empty());
    assert!(cache.focused.is_none());
}

#[test]
#[serial_test::serial]
fn detail_fold_is_local_and_survives_stream_update() {
    let mut cache = DetailRenderCache::default();
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    let grid = GridSpec::grid_for(60);
    let mut transcript = group_with_tool();
    cache.prepare(&transcript, &grid, theme.clone(), 0, Vec::new());
    let collapsed_height = cache.height();
    cache.focus_next(false);
    assert_eq!(cache.focused(), Some(1));
    assert!(cache.toggle_focused(false));
    cache.prepare(&transcript, &grid, theme.clone(), 0, Vec::new());
    assert!(cache.height() > collapsed_height);
    assert_eq!(
        crate::kit::tui_render_unit::fold_state_of(&transcript.view_models[1]),
        Some(FoldState::Collapsed)
    );
    transcript
        .view_models
        .push_back(group("tail", "streamed").view_models[0].clone());
    transcript
        .view_models
        .insert(1, group("inserted", "before tool").view_models[0].clone());
    cache.prepare(&transcript, &grid, theme, 0, Vec::new());
    assert_eq!(
        cache.folds.get(&FoldKey::Group("tool:tool-1".into())),
        Some(&FoldState::Expanded)
    );
    assert_eq!(cache.focused(), Some(2));
    assert!(cache.height() > collapsed_height);
}

#[test]
#[serial_test::serial]
fn detail_reasoning_expansion_remeasures_height() {
    let mut cache = DetailRenderCache::default();
    let mut transcript = group("reasoning", "");
    let mut bubble = TuiAssistantBubble {
        text: String::new(),
        reasoning: Some(TuiReasoningBlock {
            text: "first\nsecond\nthird".into(),
            fold: FoldState::Collapsed,
            status: EntryStatus::Completed,
            is_running: false,
            started_at: None,
            duration_ms: None,
        }),
        message_id: Some("message-1".into()),
        started_at: None,
        duration_ms: None,
        content_hash: 0,
    };
    bubble.recompute_hash();
    transcript.view_models = im::vector![TuiRenderUnit::TuiAssistantBubble(bubble.into())];
    let grid = GridSpec::grid_for(60);
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    cache.prepare(&transcript, &grid, theme.clone(), 0, Vec::new());
    let collapsed = cache.height();
    cache.focus_next(false);
    assert!(cache.toggle_focused(false));
    cache.prepare(&transcript, &grid, theme, 0, Vec::new());
    assert!(cache.height() > collapsed);
    assert_eq!(
        crate::kit::tui_render_unit::fold_state_of(&transcript.view_models[0]),
        Some(FoldState::Collapsed)
    );
}

#[test]
#[serial_test::serial]
fn detail_click_toggles_only_foldable_entry_header() {
    let mut cache = DetailRenderCache::default();
    let transcript = group_with_tool();
    let grid = GridSpec::grid_for(30);
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    cache.prepare(
        &transcript,
        &grid,
        theme.clone(),
        0,
        vec![Line::from("header")],
    );
    assert!(!cache.click_fold_header(0));
    assert!(!cache.click_fold_header(1));
    let tool_row = cache.header.len() + cache.header_offset(1);
    assert!(cache.click_fold_header(tool_row));
    cache.prepare(&transcript, &grid, theme, 0, vec![Line::from("header")]);
    assert_eq!(cache.focused(), Some(1));
    assert!(cache.click_fold_header(tool_row + 1));
    assert_eq!(
        cache.folds.get(&FoldKey::Tool("tool-1".into())),
        Some(&FoldState::Expanded)
    );
    assert_eq!(
        cache.folds.get(&FoldKey::Group("tool:tool-1".into())),
        Some(&FoldState::Expanded)
    );
}

fn render(
    cache: &mut DetailRenderCache,
    group: &TuiSubAgentGroup,
    grid: &GridSpec,
    theme: Arc<ThemeDefinition>,
    language: u64,
) -> Vec<Line<'static>> {
    cache.prepare(group, grid, theme, language, Vec::new());
    cache.visible_lines(0..cache.height())
}

#[test]
#[serial_test::serial]
fn unchanged_detail_reuses_parse_and_context_changes_invalidate() {
    let mut cache = DetailRenderCache::default();
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    let group = group("first", "# cached text");
    let grid = GridSpec::with_content(60);
    let first = render(&mut cache, &group, &grid, theme.clone(), 0);
    crate::kit::acp_bridge::reset_perf_counters();
    let second = render(&mut cache, &group, &grid, theme.clone(), 0);
    assert_eq!(first, second);
    assert_eq!(crate::kit::acp_bridge::perf_counters().full_parses, 0);
    render(
        &mut cache,
        &group,
        &GridSpec::with_content(30),
        theme.clone(),
        0,
    );
    assert!(crate::kit::acp_bridge::perf_counters().full_parses > 0);
    crate::kit::acp_bridge::reset_perf_counters();
    render(&mut cache, &group, &grid, theme.clone(), 1);
    assert!(crate::kit::acp_bridge::perf_counters().full_parses > 0);
    crate::kit::acp_bridge::reset_perf_counters();
    render(
        &mut cache,
        &group,
        &grid,
        Arc::new(peri_theme::builtin::light_theme()),
        1,
    );
    assert!(crate::kit::acp_bridge::perf_counters().full_parses > 0);
}

#[test]
#[serial_test::serial]
fn selected_occurrence_cannot_reuse_previous_slots() {
    let mut cache = DetailRenderCache::default();
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    let grid = GridSpec::with_content(60);
    render(
        &mut cache,
        &group("first", "old text"),
        &grid,
        theme.clone(),
        0,
    );
    crate::kit::acp_bridge::reset_perf_counters();
    let result = render(&mut cache, &group("second", "new text"), &grid, theme, 0);
    assert!(crate::kit::acp_bridge::perf_counters().full_parses > 0);
    let text: String = result
        .iter()
        .flat_map(|line| line.spans.iter())
        .map(|span| span.content.as_ref())
        .collect();
    assert!(text.contains("new text"));
    assert!(!text.contains("old text"));
}

#[test]
#[serial_test::serial]
fn visible_range_preserves_full_height_and_excludes_offscreen_history() {
    let mut cache = DetailRenderCache::default();
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    let mut transcript = group("range", "first");
    for index in 1..100 {
        transcript
            .view_models
            .push_back(group("nested", &format!("entry-{index}")).view_models[0].clone());
    }
    cache.prepare(
        &transcript,
        &GridSpec::with_content(60),
        theme.clone(),
        0,
        Vec::new(),
    );
    let total = cache.height();
    let rows = cache.slot_start(50)..cache.slot_start(51);
    crate::kit::acp_bridge::reset_perf_counters();
    cache.prepare(
        &transcript,
        &GridSpec::with_content(60),
        theme,
        0,
        Vec::new(),
    );
    let visible = cache.visible_lines(rows);
    let text: String = visible
        .iter()
        .flat_map(|line| &line.spans)
        .map(|span| span.content.as_ref())
        .collect();
    assert!(text.contains("entry-50"));
    assert!(!text.contains("entry-49"));
    assert!(!text.contains("entry-51"));
    assert_eq!(cache.height(), total);
    assert_eq!(crate::kit::acp_bridge::perf_counters().full_parses, 0);
    assert_eq!(
        crate::kit::acp_bridge::perf_counters().wrap_recalculated_lines,
        0
    );
}

#[test]
#[serial_test::serial]
fn cold_slot_rehydrates_with_copy_artifact_and_stable_height() {
    let mut cache = DetailRenderCache::default();
    let transcript = group("evict", &"long markdown text ".repeat(40));
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    let grid = GridSpec::with_content(60);
    let expected = render(&mut cache, &transcript, &grid, theme, 0);
    let height = cache.height();
    cache.timeline.evict_for_test(0);
    assert!(cache.timeline[0].wrap_map.is_empty());
    assert!(cache.timeline[0].entry.lines().is_empty());
    let actual = cache.visible_lines(0..height);
    assert_eq!(actual, expected);
    assert_eq!(cache.height(), height);
    assert!(cache.timeline[0].entry.copy_button().is_some());
}

#[test]
#[serial_test::serial]
fn same_length_replacement_and_empty_slots_update_prefix() {
    let mut cache = DetailRenderCache::default();
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    let grid = GridSpec::with_content(60);
    let first = group("same", "first");
    render(&mut cache, &first, &grid, theme.clone(), 0);
    let replacement = group("same", "replacement");
    let output = render(&mut cache, &replacement, &grid, theme.clone(), 0);
    assert!(
        output
            .iter()
            .flat_map(|line| &line.spans)
            .any(|span| span.content.contains("replacement"))
    );
    let mut empty = group("same", "");
    empty
        .view_models
        .push_back(group("same", "tail").view_models[0].clone());
    render(&mut cache, &empty, &grid, theme, 0);
    assert_eq!(cache.slot_start(1), 0);
    assert_eq!(cache.slots_for(0..cache.height()), 1..2);
}

/// 面板本地 fold 与主区共用 `FoldKey::of` 键控，但只有「展开会改变可见内容」
/// 的条目才是面板 fold 目标：SubAgent 组在详情渲染下始终是紧凑形态（§6.7），
/// 展开没有可见差异，嵌套导航另案（Q12 未批准）；Interaction 仍可本地展开。
#[test]
#[serial_test::serial]
fn panel_navigates_nested_groups_and_folds_interactions_locally() {
    use crate::kit::tui_render_unit::{FoldKey, InteractionKind, TuiAskUserBlock};

    let mut transcript = group("panel-keys", "");
    transcript.view_models = im::vector![
        TuiRenderUnit::TuiSubAgentGroup(group("nested-1", "child body")),
        TuiRenderUnit::TuiAskUserBlock(TuiAskUserBlock {
            items: vec![],
            is_error: false,
            kind: InteractionKind::AskUser,
            pending: false,
            verb: "AskUser".into(),
            question: "Which one?".into(),
            options: vec!["A".into()],
            result: Some("A".into()),
            request_id: Some("rid-1".into()),
            owner: None,
            question_ids: vec![],
            fold: FoldState::Collapsed,
            user_modified: false,
            content_hash: 0,
        }),
    ];
    let grid = GridSpec::with_content(60);
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    let mut cache = DetailRenderCache::default();
    cache.prepare(&transcript, &grid, theme, 0, Vec::new());

    let subagent_key = FoldKey::of(&transcript.view_models[0]).expect("主区已有 SubAgent fold 键");
    let interaction_key =
        FoldKey::of(&transcript.view_models[1]).expect("interaction 条目应可折叠");
    assert_eq!(subagent_key, FoldKey::SubAgent("nested-1".into()));
    assert_eq!(interaction_key, FoldKey::Interaction("rid-1".into()));

    // 紧凑组不是面板 fold 目标：点击折叠头不认领、不设焦点、不产生 fold。
    assert!(!cache.click_fold_header(cache.header.len() + cache.header_offset(0)));
    assert!(cache.folds.is_empty(), "SubAgent 不产生无可见效果 fold");
    assert!(cache.focused.is_none(), "折叠头点击不得设焦点");

    // 面板 Enter：只切换本地 fold，不写全局选择、不打开嵌套面板。
    let original_selection = crate::kit::atoms::SELECTED_SUBAGENT_ID
        .state()
        .read()
        .clone();
    let previous_selection = Some("outer-agent".to_owned());
    *crate::kit::atoms::SELECTED_SUBAGENT_ID.state().write() = previous_selection.clone();
    let nested_header = cache.header.len() + cache.header_offset(0);
    assert_eq!(cache.focus_next(false), Some(nested_header));
    assert_eq!(cache.focused_subagent().unwrap().instance_id, "nested-1");
    assert_eq!(
        cache.subagent_at(nested_header).unwrap().instance_id,
        "nested-1"
    );
    assert!(!cache.toggle_focused(false));
    assert_eq!(
        cache.focus_next(false),
        Some(cache.header.len() + cache.header_offset(1))
    );
    assert!(cache.toggle_focused(false));
    assert_eq!(
        cache.folds.get(&interaction_key),
        Some(&FoldState::Collapsed)
    );
    assert!(
        !cache.folds.contains_key(&subagent_key),
        "不得记录无可见效果的 SubAgent fold"
    );
    assert_eq!(
        *crate::kit::atoms::SELECTED_SUBAGENT_ID.state().read(),
        previous_selection,
        "面板 fold 不得触发嵌套打开"
    );
    *crate::kit::atoms::SELECTED_SUBAGENT_ID.state().write() = original_selection;
}

/// 面板关闭（`clear`）与 subagent 身份变化必须清空本地 fold——canonical 内容
/// 只读，临时展开不跨面板实例泄漏。
#[test]
#[serial_test::serial]
fn panel_close_and_instance_switch_clear_local_folds() {
    let mut cache = DetailRenderCache::default();
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    let grid = GridSpec::with_content(60);
    let transcript = group_with_tool();

    cache.prepare(&transcript, &grid, theme.clone(), 0, Vec::new());
    cache.focus_next(false);
    assert!(cache.toggle_focused(false));
    let key = FoldKey::Group("tool:tool-1".into());
    assert_eq!(cache.folds.get(&key), Some(&FoldState::Expanded));

    // 身份变化：切到另一个 subagent → 本地 fold 清空。
    cache.prepare(
        &group("other", "other body"),
        &grid,
        theme.clone(),
        0,
        Vec::new(),
    );
    assert!(cache.folds.is_empty(), "身份变化必须清空本地 fold");
    assert!(cache.focused.is_none(), "身份变化必须清空焦点");

    // 重新打开并展开，再关闭面板（clear）→ 本地 fold 清空。
    cache.prepare(&transcript, &grid, theme, 0, Vec::new());
    cache.focus_next(false);
    assert!(cache.toggle_focused(false));
    assert!(!cache.folds.is_empty());
    cache.clear(Vec::new());
    assert!(cache.folds.is_empty(), "面板关闭必须清空本地 fold");
    assert!(cache.focused.is_none());
}

#[test]
#[serial_test::serial]
fn detail_draw_shows_nested_record_in_terminal_buffer() {
    let mut cache = DetailRenderCache::default();
    cache.prepare(
        &group("visible", "nested record"),
        &GridSpec::with_content(58),
        Arc::new(peri_theme::builtin::dark_theme()),
        0,
        vec![Line::from("coder"), Line::from("")],
    );
    let mut terminal = ratatui_kit::ratatui::Terminal::new(
        ratatui_kit::ratatui::backend::TestBackend::new(60, 12),
    )
    .expect("detail draw shows nested record in terminal buffer: fixture parameters must construct a valid value");
    let frame = terminal
        .draw(|frame| {
            let mut drawer = ComponentDrawer::new(frame, Rect::new(0, 0, 60, 12));
            cache.draw(&mut drawer, Rect::new(0, 1, 59, 10), 0, &Default::default());
        })
        .expect("detail draw shows nested record in terminal buffer: fixture parameters must construct a valid value");
    let rendered: String = frame
        .buffer
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(rendered.contains("nested record"), "{rendered}");
}

/// 异步 Mermaid 帧只经 `ensure_visible` 到达槽位：槽位身高变化后，面板的
/// 前缀表与总高必须同步，否则后续条目仍按旧起点绘制、滚动总高偏大或偏小。
#[test]
#[serial_test::serial]
fn panel_prefix_follows_async_mermaid_frame_resize() {
    crate::kit::atoms::init_atoms();
    crate::kit::mermaid::reset_for_test();
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    let grid = GridSpec::with_content(60);

    let mut bubble = TuiAssistantBubble {
        text: "```mermaid\ngraph TD\nA-->B\nB-->C\nC-->D\nD-->E\n```".into(),
        reasoning: None,
        message_id: Some("mermaid-growth".into()),
        // 运行中的消息不冻结预览：帧由排版任务异步到达。
        started_at: Some(std::time::Instant::now()),
        duration_ms: None,
        content_hash: 0,
    };
    bubble.recompute_hash();
    let mut transcript = group("mermaid-growth", "");
    transcript.is_running = true;
    transcript.view_models = im::vector![
        TuiRenderUnit::TuiAssistantBubble(bubble.into()),
        group("mermaid-growth-tail", "tail entry").view_models[0].clone(),
    ];

    let mut cache = DetailRenderCache::default();
    cache.set_viewport(0, 60);
    cache.prepare(&transcript, &grid, theme.clone(), 0, Vec::new());
    let stale_total = cache.height();
    let placeholder = cache.timeline[0].visual_rows;
    // Only visible fences are scheduled; consume the resulting frame on the next render.
    cache.visible_lines(0..stale_total);
    crate::kit::mermaid::drain_preview_jobs_now();
    cache.prepare(&transcript, &grid, theme, 0, Vec::new());
    cache.visible_lines(0..stale_total);
    assert_ne!(
        cache.timeline[0].visual_rows, placeholder,
        "visible frame must replace the placeholder"
    );
    for index in 0..cache.timeline.len() {
        assert_eq!(
            cache.slot_start(index + 1),
            cache.slot_start(index) + cache.timeline[index].visual_rows
        );
    }
    assert_eq!(
        cache.height(),
        cache.header.len() + cache.timeline.layout.index().total_visual()
    );
    assert_ne!(
        cache.height(),
        stale_total,
        "the following slot must use the new diagram height"
    );
}

#[test]
#[serial_test::serial]
fn long_timeline_surface_work_detail() {
    use crate::kit::timeline_work_test::{VIEWPORT, Work, assert_bounded, exercise};

    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    let mut samples = Vec::new();
    for count in [1_000, 5_000] {
        let theme = Arc::new(peri_theme::builtin::dark_theme());
        let mut group = group("worker", "");
        let mut cache = DetailRenderCache::default();
        samples.extend(exercise("detail", count, |snap, _, width, top| {
            group.view_models = snap.items.clone();
            let grid = GridSpec::grid_for(width);
            cache.set_viewport(top, VIEWPORT);
            cache.prepare(&group, &grid, theme.clone(), 0, Vec::new());
            cache.visible_lines(top..top.saturating_add(VIEWPORT));
            Work {
                scanned: cache.timeline.layout.scanned_slots,
                updated: cache.timeline.layout.updated_slots,
                retained: cache.timeline.layout.retained_bytes(),
                height: cache.height(),
            }
        }));
    }
    assert_bounded(
        &samples,
        crate::kit::message_area::TimelineStore::render_cache_budgets().0,
    );
}

#[test]
#[serial_test::serial]
fn long_timeline_surface_work_detail_evicts_and_reopens_cold_rows() {
    use crate::kit::message_area::TimelineStore;

    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    let mut stream = group("worker", "");
    // The 5,000-row sample retains ~5 MiB. Double it to force the 8 MiB cache
    // limit using ordinary transcript messages on every supported test profile.
    stream.view_models = (0..10_000)
        .map(|slot| crate::kit::timeline_work_test::message(slot, "中文🙂 streaming"))
        .collect();
    let grid = GridSpec::grid_for(80);
    let mut cache = DetailRenderCache::default();
    cache.set_viewport(0, 12);
    cache.prepare(
        &stream,
        &grid,
        Arc::new(peri_theme::builtin::dark_theme()),
        0,
        Vec::new(),
    );
    let budget = TimelineStore::render_cache_budgets().0;
    assert!(
        cache.timeline.layout.evictions > 0,
        "fixture must exceed {budget} bytes, retained {}",
        cache.timeline.layout.retained_bytes()
    );
    assert!(cache.timeline.layout.retained_bytes() <= budget);
    let height = cache.height();
    let bottom = cache.visible_lines(height.saturating_sub(12)..height);
    assert!(
        bottom
            .iter()
            .any(|line| line.to_string().contains("streaming"))
    );
    let cold = cache
        .timeline
        .iter()
        .position(|slot| slot.wrap_map.is_empty())
        .expect("pressure evicted a measured message");
    let first_row = cache
        .timeline
        .layout
        .index()
        .slot_visual_start(cold)
        .expect("measured slot");
    let before = cache.timeline.layout.updated_slots;
    let reopened = cache.visible_lines(first_row..first_row + 12);
    let expected = format!("Message {cold} ");
    assert!(
        reopened
            .iter()
            .any(|line| line.to_string().contains(&expected))
    );
    assert!(!cache.timeline[cold].wrap_map.is_empty());
    assert!(cache.timeline.layout.updated_slots > before);
    if crate::kit::timeline_work_test::timing_enabled() {
        eprintln!(
            "timeline-pressure slots={} evicted={} retained_bytes={} rehydrated_slot={cold}",
            cache.timeline.len(),
            cache.timeline.layout.evictions,
            cache.timeline.layout.retained_bytes()
        );
    }
    assert_eq!(cache.height(), height);
    assert!(cache.timeline.layout.retained_bytes() <= budget);
}

#[path = "subagent_detail_group_click_test.rs"]
mod group_click;

#[test]
#[serial_test::serial]
fn image_tool_stays_addressable_when_adjacent_tools_are_grouped() {
    let mut transcript = group_with_tool();
    let TuiRenderUnit::TuiToolCard(mut image) = transcript.view_models[1].clone() else {
        unreachable!();
    };
    image.tool_id = "image".into();
    image
        .images
        .push(crate::kit::image_view::UploadId::from_payload(
            "fixture",
            "image/png",
        ));
    image.recompute_hash();
    transcript
        .view_models
        .push_back(TuiRenderUnit::TuiToolCard(image));
    let mut cache = DetailRenderCache::default();
    cache.prepare(
        &transcript,
        &GridSpec::grid_for(80),
        Arc::new(peri_theme::builtin::dark_theme()),
        0,
        Vec::new(),
    );
    assert!(matches!(
        &cache.snapshot.items[1],
        TuiRenderUnit::TuiCollapsedGroup(_)
    ));
    assert!(
        matches!(&cache.snapshot.items[2], TuiRenderUnit::TuiToolCard(card) if card.tool_id == "image")
    );
}
