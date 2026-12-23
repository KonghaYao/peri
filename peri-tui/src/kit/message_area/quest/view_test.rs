use super::*;
use crate::kit::message_area::transcript::zone_transition;
use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiDivider, TuiUserBubble};
use peri_theme::builtin::{dark_theme, light_theme};

fn user(text: &str) -> TuiRenderUnit {
    TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(text.to_owned()))
}

fn answer(text: &str) -> TuiRenderUnit {
    TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
        text: text.to_owned(),
        reasoning: None,
        message_id: None,
        started_at: None,
        duration_ms: Some(1),
        content_hash: 0,
    }))
}

fn snapshot(items: Vec<TuiRenderUnit>) -> ViewModelsSnapshot {
    ViewModelsSnapshot {
        items: items.into_iter().collect(),
        generation: 1,
    }
}

fn render(data: &ViewModelsSnapshot, state: &StateData) -> Vec<Row> {
    draw(data, state, 80, &dark_theme(), &mut Cache::default())
}

fn text(rows: &[Row]) -> String {
    rows.iter()
        .map(|row| row.line.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn actions(rows: &[Row]) -> impl Iterator<Item = &Action> {
    rows.iter()
        .flat_map(|row| row.hits.iter().map(|(_, _, action)| action))
}

fn is_quest_gap(row: &Row) -> bool {
    row.owner.is_none() && row.hits.is_empty() && row.line.spans.is_empty() && row.line.width() == 0
}

fn assert_quest_gap(row: &Row, theme: &ThemeDefinition) {
    assert!(is_quest_gap(row), "{:?}", row.line);
    assert_eq!(row.line.style, Style::default());
    assert_ne!(row.line.style.bg, Some(theme.semantic.surface.user));
}

#[test]
fn each_pair_of_visible_quests_is_separated_by_one_blank_default_row() {
    let mut items = vec![];
    for i in 1..=5 {
        items.push(user(&format!("[Q{i}] topic {i}\nsecond line")));
        items.push(answer(&format!("[replay:Q{i}] answer {i}")));
        if i == 4 {
            items.push(user("[Q4] follow up"));
            items.push(answer("[replay:Q4] second answer"));
        }
    }
    let data = snapshot(items);
    let mut state = StateData::default();
    state.marks.entry("Q1".into()).or_default().starred = true;
    state.marks.entry("Q2".into()).or_default().archived = true;
    let q3 = state.marks.entry("Q3".into()).or_default();
    q3.starred = true;
    q3.archived = true;
    for theme in [dark_theme(), light_theme()] {
        for width in [20u16, 80] {
            for (filter, visible, selected) in [
                (Filter::All, vec!["Q1", "Q4", "Q5"], "Q4"),
                (Filter::Starred, vec!["Q1"], "Q1"),
                (Filter::Archived, vec!["Q2", "Q3"], "Q2"),
            ] {
                for expansion in [
                    Expansion::Closed,
                    Expansion::Latest,
                    Expansion::Selected(selected.into()),
                ] {
                    let expansion_label = format!("{expansion:?}");
                    state.filter = filter;
                    state.expansion = expansion;
                    let rows = draw(&data, &state, width, &theme, &mut Cache::default());
                    let gaps: Vec<_> = rows
                        .iter()
                        .enumerate()
                        .filter(|(_, row)| is_quest_gap(row))
                        .collect();
                    assert_eq!(
                        gaps.len(),
                        visible.len().saturating_sub(1),
                        "{filter:?} {width} {expansion_label} {:?}",
                        text(&rows)
                    );
                    assert!(!is_quest_gap(&rows[0]), "toolbar stays first");
                    assert_eq!(rows[1].owner.as_deref(), Some(visible[0]));
                    assert_eq!(
                        rows.last().unwrap().owner.as_deref(),
                        Some(*visible.last().unwrap())
                    );
                    for (index, row) in gaps {
                        assert_quest_gap(row, &theme);
                        assert!(index > 1 && index + 1 < rows.len());
                        assert!(
                            rows[index - 1].owner.is_some(),
                            "{filter:?} {width} {expansion_label} {index} {:?}",
                            text(&rows)
                        );
                        assert!(
                            rows[index + 1].owner.is_some(),
                            "{filter:?} {width} {expansion_label} {index} {:?}",
                            text(&rows)
                        );
                    }
                    let owners: Vec<_> =
                        rows.iter().filter_map(|row| row.owner.as_deref()).collect();
                    for id in &visible {
                        assert!(owners.contains(id), "{filter:?} {id} {:?}", text(&rows));
                    }
                    assert!(owners.iter().all(|id| visible.contains(id)));
                }
            }
        }
    }
    state.filter = Filter::All;
    state.expansion = Expansion::Latest;
    let empty = draw(
        &snapshot(Vec::new()),
        &state,
        80,
        &dark_theme(),
        &mut Cache::default(),
    );
    assert_eq!(empty.iter().filter(|row| is_quest_gap(row)).count(), 0);
    let single = draw(
        &snapshot(vec![user("[Q1] only"), answer("[replay:Q1] answer")]),
        &state,
        80,
        &dark_theme(),
        &mut Cache::default(),
    );
    assert_eq!(single.iter().filter(|row| is_quest_gap(row)).count(), 0);
}

#[test]
fn streaming_and_history_paging_keep_one_gap_between_visible_quests() {
    let theme = dark_theme();
    let state = StateData {
        expansion: Expansion::Selected("Q2".into()),
        ..StateData::default()
    };
    let quest_items = |id: &str| {
        vec![
            user(&format!("[{id}] prompt {id}")),
            answer(&format!("[replay:{id}] answer {id}")),
        ]
    };
    let two = snapshot([quest_items("Q2"), quest_items("Q3")].concat());
    let rows = draw(&two, &state, 80, &theme, &mut Cache::default());
    assert_eq!(rows.iter().filter(|row| is_quest_gap(row)).count(), 1);

    let three = snapshot([quest_items("Q2"), quest_items("Q3"), quest_items("Q4")].concat());
    let rows = draw(&three, &state, 80, &theme, &mut Cache::default());
    assert_eq!(rows.iter().filter(|row| is_quest_gap(row)).count(), 2);
    assert_eq!(rows.last().unwrap().owner.as_deref(), Some("Q4"));
    assert!(!is_quest_gap(rows.last().unwrap()));

    let paged = snapshot(
        [
            quest_items("Q1"),
            quest_items("Q2"),
            quest_items("Q3"),
            quest_items("Q4"),
        ]
        .concat(),
    );
    let rows = draw(&paged, &state, 80, &theme, &mut Cache::default());
    let gaps: Vec<_> = rows.iter().filter(|row| is_quest_gap(row)).collect();
    assert_eq!(gaps.len(), 3);
    assert!(!is_quest_gap(&rows[1]));
    assert_eq!(rows[1].owner.as_deref(), Some("Q1"));
    assert_eq!(rows.last().unwrap().owner.as_deref(), Some("Q4"));
    assert!(!is_quest_gap(rows.last().unwrap()));
    for gap in gaps {
        assert_quest_gap(gap, &theme);
    }

    let single = snapshot(vec![
        user("[Q9] question"),
        answer("[replay:Q9] first"),
        user("[Q9] follow"),
        answer("[replay:Q9] second"),
    ]);
    let rows = draw(
        &single,
        &StateData::default(),
        80,
        &theme,
        &mut Cache::default(),
    );
    assert_eq!(rows.iter().filter(|row| is_quest_gap(row)).count(), 0);
    assert_eq!(divider_rows(&rows).len(), 2);
    assert!(
        divider_rows(&rows)
            .iter()
            .all(|row| row.owner.as_deref() == Some("Q9"))
    );
}

#[test]
fn interleaved_replies_remain_under_their_prompt_in_creation_order() {
    let quote = Quote::new("Q1", "export", Some("Markdown or JSONL"));
    let data = snapshot(vec![
        user("[Q1] export"),
        user("[Q2] startup"),
        answer("[replay:Q2] timer"),
        answer("[replay:Q1] Markdown or JSONL"),
        user(&quote.wire("second one")),
        answer("[replay:Q1] JSONL example"),
    ]);
    let mut state = StateData::default();
    let latest = text(&render(&data, &state));
    assert!(latest.contains("timer") && !latest.contains("Markdown"));
    state.action(Action::Expand("Q1".into()));
    let rows = render(&data, &state);
    let body = text(&rows);
    let order = [
        "export",
        "Markdown or JSONL",
        "second one",
        "JSONL example",
        "startup",
    ];
    let positions = order.map(|s| body.find(s).unwrap());
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{body}");
    assert_eq!(body.matches("Markdown or JSONL").count(), 1);
    assert!(!body.contains("timer"));
    assert!(!body.contains("[replay:"));
    assert!(
        actions(&rows)
            .any(|a| a == &Action::Reply(Quote::new("Q1", "export", Some("JSONL example"))))
    );
}

#[test]
fn window_beginning_with_a_follow_up_uses_its_excerpt_until_the_root_arrives() {
    let quote = Quote::new("Q1", "excerpt", Some("earlier response"));
    let followup = user(&quote.wire("also test this"));
    let state = StateData::default();
    let rows = render(&snapshot(vec![followup.clone()]), &state);
    assert!(rows[1].line.to_string().contains("excerpt"));
    assert_eq!(text(&rows).matches("also test this").count(), 1);
    assert!(!text(&rows).contains("earlier response"));
    let rows = render(
        &snapshot(vec![user("[Q1] full question"), followup]),
        &state,
    );
    assert!(rows[1].line.to_string().contains("full question"));
    assert_eq!(text(&rows).matches("also test this").count(), 1);
    assert!(!text(&rows).contains("excerpt"));
}

#[test]
fn image_only_prompt_has_an_attachment_label_in_the_title_and_quote() {
    let image = crate::kit::tui_render_unit::UserAttachment::for_bytes(42);
    let prompt = TuiUserBubble::with_attachments("[Q1] ".into(), vec![image, image]);
    let data = snapshot(vec![TuiRenderUnit::TuiUserBubble(prompt)]);
    let rows = render(&data, &StateData::default());
    assert!(rows[1].line.to_string().contains('2'));
    assert!(actions(&rows).any(|a| matches!(a, Action::Reply(q) if q.original.contains('2'))));
}

#[test]
fn history_without_attachment_metadata_keeps_an_identifiable_title() {
    let data = snapshot(vec![user("[Q1] "), answer("[replay:Q1] result")]);
    let rows = render(&data, &StateData::default());
    assert!(rows[1].line.to_string().contains(&tr("quest-no-text")));
    assert!(text(&rows).contains("result"));
}

#[test]
fn orphan_partial_unmarked_and_unknown_messages_never_supply_an_answer() {
    let data = snapshot(vec![
        answer("[replay:Q1] orphan"),
        user("unmarked user"),
        user("[Q1] visible"),
        answer("unmarked agent"),
        answer("[replay:Q9] wrong"),
        answer("[replay:Q1"),
        answer("[replay:Q1] "),
    ]);
    let rows = render(&data, &StateData::default());
    let body = text(&rows);
    for forbidden in ["orphan", "unmarked", "wrong", "replay"] {
        assert!(!body.contains(forbidden), "{body}");
    }
    assert!(actions(&rows).any(|a| a == &Action::Fold("Q1".into())));
    assert!(actions(&rows).any(|a| a == &Action::Reply(Quote::new("Q1", "visible", None))));
}

#[test]
fn streaming_bubble_replaces_its_tail_then_freezes_without_retargeting_body_text() {
    let state = StateData {
        expansion: Expansion::Selected("Q1".into()),
        ..StateData::default()
    };
    let mut cache = Cache::default();
    let theme = dark_theme();
    for (wire, live, replies) in [
        ("[re", true, 0),
        ("[replay:Q1]", true, 0),
        ("[replay:Q1] first", true, 1),
        ("[replay:Q1] first\n\nnext [replay:Q2] inline", true, 1),
        ("[replay:Q1] first\n\nnext [replay:Q2] inline", false, 1),
    ] {
        let mut item = answer(wire);
        if live && let TuiRenderUnit::TuiAssistantBubble(b) = &mut item {
            Arc::make_mut(b).started_at = Some(peri_time::monotonic_now());
        }
        let data = snapshot(vec![user("[Q1] export"), user("[Q2] other"), item]);
        let rows = draw(&data, &state, 80, &theme, &mut cache);
        assert_eq!(text(&rows).matches("first").count(), replies);
        assert!(actions(&rows).any(|a| a == &Action::Fold("Q1".into())));
        assert!(actions(&rows).any(|a| a == &Action::Expand("Q2".into())));
        if wire.contains("inline") {
            let row = rows
                .iter()
                .find(|r| r.line.to_string().contains("inline"))
                .unwrap();
            assert_eq!(row.owner.as_deref(), Some("Q1"));
        }
    }
    assert_eq!(cache.finished.len(), 1);
    assert_eq!(cache.streaming.retained_bytes(), 0);
}

#[test]
fn visually_similar_ids_keep_separate_click_targets() {
    let a = "Q123456789abcdef0";
    let b = "Q222222222222def0";
    let data = snapshot(vec![user(&format!("[{a}] A")), user(&format!("[{b}] B"))]);
    for (id, prompt) in [(a, "A"), (b, "B")] {
        let rows = render(
            &data,
            &StateData {
                expansion: Expansion::Selected(id.into()),
                ..StateData::default()
            },
        );
        assert!(
            actions(&rows).any(|action| action == &Action::Reply(Quote::new(id, prompt, None)))
        );
        assert!(actions(&rows).any(|action| action == &Action::Archive(id.to_owned())));
    }
}

#[test]
fn archived_star_is_only_visible_in_archive_and_requires_restore_to_reply() {
    let mut state = StateData::default();
    state.marks.entry("Q1".into()).or_default().starred = true;
    let archived = state.marks.entry("Q2".into()).or_default();
    archived.archived = true;
    archived.starred = true;
    let data = snapshot(vec![user("[Q1] one"), user("[Q2] two"), user("[Q3] three")]);
    for (filter, ids) in [
        (Filter::All, vec!["Q1", "Q3"]),
        (Filter::Starred, vec!["Q1"]),
        (Filter::Archived, vec!["Q2"]),
    ] {
        state.filter = filter;
        let rows = render(&data, &state);
        let mut visible: Vec<_> = rows.iter().filter_map(|r| r.owner.as_deref()).collect();
        visible.dedup();
        assert_eq!(visible, ids);
        if filter == Filter::Archived {
            assert!(actions(&rows).any(|a| a == &Action::Archive("Q2".into())));
            assert!(!actions(&rows).any(|a| matches!(a, Action::Reply(_))));
        }
    }
}

#[test]
fn folded_quest_exposes_unread_count_without_showing_its_posts() {
    let mut state = StateData::default();
    let mut cache = Cache::default();
    let first = snapshot(vec![user("[Q1] start"), answer("[replay:Q1] hidden")]);
    draw(&first, &state, 80, &dark_theme(), &mut cache);
    state.action(Action::Fold("Q1".into()));
    let data = snapshot(vec![
        user("[Q1] start"),
        answer("[replay:Q1] hidden"),
        user("[Q1] hidden follow up"),
        answer("[replay:Q1] also hidden"),
    ]);
    let rows = draw(&data, &state, 90, &dark_theme(), &mut cache);
    assert!(!text(&rows).contains("hidden"));
    assert!(text(&rows).contains(&tr_args("quest-unread", &[("count".into(), "1".into())])));
    assert!(actions(&rows).any(|a| a == &Action::Expand("Q1".into())));
}

#[test]
fn widths_and_hit_intervals_follow_the_drawn_cells_in_both_locales() {
    let data = snapshot(vec![
        user("[Q123456789abcdef0] 你好 👨‍👩‍👧‍👦\nsecond line"),
        answer("[replay:Q123456789abcdef0] **hello** 世界\n\n- nested"),
    ]);
    let mut state = StateData::default();
    state
        .marks
        .entry("Q123456789abcdef0".into())
        .or_default()
        .starred = true;
    for lang in ["en", "zh-CN"] {
        crate::i18n::with_language(lang, || {
            for width in [0, 1, 8, 20, 32, 40, 52, 80, 110] {
                let rows = draw(&data, &state, width, &light_theme(), &mut Cache::default());
                for row in &rows {
                    assert!(row.line.width() <= usize::from(width), "{row:?}");
                    let mut previous = 0;
                    for (start, end, _) in &row.hits {
                        assert!(
                            previous <= *start
                                && start < end
                                && usize::from(*end) <= row.line.width()
                        );
                        previous = *end;
                    }
                }
                if width >= 20 {
                    assert_eq!(rows[0].hits.len(), 4);
                    assert!(matches!(rows[0].hits[0].2, Action::ShowChat(true)));
                    assert!(actions(&rows).any(|a| a == &Action::Star("Q123456789abcdef0".into())));
                    assert!(
                        actions(&rows).any(|a| a == &Action::Archive("Q123456789abcdef0".into()))
                    );
                    assert!(!text(&rows).contains("Q123456789abcdef0"));
                }
            }
        })
        .unwrap();
    }
}

#[test]
fn markdown_is_reparsed_on_resize_and_released_when_the_quest_disappears() {
    let state = StateData::default();
    let mut cache = Cache::default();
    let data = snapshot(vec![
        user("[Q1] start"),
        answer("[replay:Q1] **important** detailed response"),
    ]);
    let wide = draw(&data, &state, 80, &dark_theme(), &mut cache);
    assert!(text(&wide).contains("important"));
    assert!(!text(&wide).contains("**"));
    assert_eq!(cache.finished.len(), 1);
    let narrow = draw(&data, &state, 20, &dark_theme(), &mut cache);
    assert!(narrow.len() > wide.len());
    draw(&snapshot(vec![]), &state, 20, &dark_theme(), &mut cache);
    assert!(cache.finished.is_empty());
}

#[test]
fn body_is_the_actual_chat_rendering_on_both_sides_of_the_brief_threshold() {
    let state = StateData::default();
    let theme = Arc::new(dark_theme());
    let env = RenderEnv::capture(theme.clone(), crate::kit::atoms::LANG_VERSION.get());
    let mut cache = Cache::default();
    for cols in [39, 40, 59, 60, 99, 100, 140] {
        let grid = GridSpec::grid_for(cols);
        for body in [
            "段".repeat(119),
            "段".repeat(120),
            format!(
                "## 短标题\n\n{}\n\n```rust\nlet divider = \"│\";\n```",
                "甲乙。".repeat(90)
            ),
        ] {
            let original = snapshot(vec![user("ask"), answer(&body)]);
            let expected = render::render_entry(
                &env,
                &original.items[1],
                &grid,
                &mut MarkdownRenderCache::default(),
                None,
                EntryRenderOptions::timeline(zone_transition(&original.items, 1), None),
            )
            .lines;
            let tagged = snapshot(vec![
                user("[Q1] ask"),
                answer(&format!("[replay:Q1] {body}")),
            ]);
            let rows = draw_grid(&tagged, &state, grid, theme.clone(), &mut cache);
            let actual: Vec<_> = rows[2..rows.len() - 1]
                .iter()
                .map(|row| row.line.as_ref())
                .collect();
            assert_eq!(
                actual,
                expected.iter().collect::<Vec<_>>(),
                "{cols} cols, {} chars",
                body.chars().count()
            );
        }
    }
}

#[test]
fn many_replies_have_no_role_or_id_columns_and_copy_the_untagged_markdown() {
    let mut items = vec![user("[Q1] title")];
    let paragraph = "**hello** 你好，读到这里。".repeat(45);
    for i in 0..12 {
        if i % 2 == 1 {
            items.push(user(&format!("[Q1] follow {i}")));
        }
        items.push(answer(&format!("[replay:Q1] {i}. {paragraph}")));
    }
    let data = snapshot(items);
    let mut cache = Cache::default();
    let state = StateData::default();
    let theme = Arc::new(dark_theme());
    let grid = GridSpec::grid_for(88);
    let rows = draw_grid(&data, &state, grid, theme.clone(), &mut cache);
    let frame = text(&rows);
    for forbidden in ["Peri", "You ", "我   ", "Q1", "[replay:"] {
        assert!(!frame.contains(forbidden), "{forbidden}");
    }
    let copied = actions(&rows)
        .filter_map(|a| match a {
            Action::Copy(b) => Some(b.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(copied.len(), 12);
    for (i, raw) in copied.iter().enumerate() {
        assert_eq!(*raw, format!("{i}. {paragraph}"));
    }
    let second = draw_grid(&data, &state, grid, theme, &mut cache);
    assert!(Arc::ptr_eq(&rows[2].line, &second[2].line));
}

#[test]
fn identical_markdown_repainted_when_elapsed_time_changes() {
    let mut cache = Cache::default();
    let mut painted = Vec::new();
    for ms in [100, 900] {
        let mut msg = answer("[replay:Q1] done");
        if let TuiRenderUnit::TuiAssistantBubble(b) = &mut msg {
            Arc::make_mut(b).duration_ms = Some(ms);
        }
        let data = snapshot(vec![user("[Q1] ask"), msg]);
        painted.push(text(&draw(
            &data,
            &StateData::default(),
            90,
            &dark_theme(),
            &mut cache,
        )));
    }
    assert_ne!(painted[0], painted[1]);
}

#[test]
fn user_surface_covers_the_full_header_but_not_replies_or_follow_ups() {
    let data = snapshot(vec![
        user("[Q1] 问题\ncontinued"),
        answer("[replay:Q1] body"),
        user("[Q1] again"),
        answer("[replay:Q1] next"),
        user("[Q2] folded"),
    ]);
    let mut state = StateData::default();
    state.marks.entry("Q1".into()).or_default().starred = true;
    state.expansion = Expansion::Selected("Q1".into());
    for theme in [dark_theme(), light_theme()] {
        for width in [20, 54, 96] {
            let rows = draw(&data, &state, width, &theme, &mut Cache::default());
            let surface = Some(theme.semantic.surface.user);
            for row in &rows {
                let header = row.line.to_string().contains("continued")
                    || row.hits.iter().any(|(_, _, action)| {
                        matches!(
                            action,
                            Action::Fold(..)
                                | Action::Expand(_)
                                | Action::Star(_)
                                | Action::Archive(_)
                        )
                    });
                if header {
                    assert_eq!(row.line.width(), usize::from(width));
                }
                for cell in row.line.styled_graphemes(Style::default()) {
                    assert_eq!(cell.style.bg == surface, header, "{:?}", row.line);
                }
            }
        }
    }
}

#[test]
fn one_open_task_keeps_the_whole_question_and_every_reply_in_the_list() {
    let mut items = vec![];
    for i in 1..=5 {
        items.extend([
            user(&format!("[Q{i}] topic {i}\nsecond line\nthird line")),
            answer(&format!(
                "[replay:Q{i}] start {i}\n\n{}\n\nend {i}",
                "message ".repeat(140)
            )),
            user(&format!("[Q{i}] follow {i}")),
            answer(&format!("[replay:Q{i}] last {i}")),
        ]);
    }
    let data = snapshot(items);
    for width in [20, 54, 96] {
        let mut state = StateData::default();
        let mut cache = Cache::default();
        for i in [5, 3, 1, 4] {
            let id = format!("Q{i}");
            if i != 5 {
                state.action(Action::Expand(id.clone()));
            }
            let rows = draw(&data, &state, width, &dark_theme(), &mut cache);
            let frame = text(&rows);
            for prefix in ["start", "end", "follow", "last"] {
                assert!(frame.contains(&format!("{prefix} {i}")), "{frame}");
            }
            assert_eq!(frame.matches("third line").count(), 1);
            assert_eq!(frame.matches('▸').count(), 4);
            assert_eq!(frame.matches('▾').count(), 1);
            assert_eq!(
                actions(&rows)
                    .filter(|a| matches!(a, Action::Reply(_)))
                    .count(),
                1
            );
            assert!(actions(&rows).any(|a| matches!(a, Action::Reply(q) if q.id == id)));
            assert_eq!(cache.finished.len(), 2);
            if i != 5 {
                let visible = state.scroll.frame(rows, 12);
                assert!(visible.lines[1].to_string().contains(&format!("topic {i}")));
            }
        }
        state.action(Action::Fold("Q4".into()));
        let closed = draw(&data, &state, width, &dark_theme(), &mut cache);
        assert_eq!(text(&closed).matches('▸').count(), 5);
        assert!(!text(&closed).contains("message"));
        assert!(cache.finished.is_empty());
    }
}

#[test]
fn one_quest_shows_full_answer_by_default_and_archived_content_is_read_only() {
    let data = snapshot(vec![
        user("[Q1] long question\nsecond line\nthird line"),
        answer(&format!("[replay:Q1] {}\n\nlast line", "x".repeat(1500))),
    ]);
    let mut state = StateData::default();
    for archived in [false, true] {
        if archived {
            state.filter = Filter::Archived;
            state.marks.entry("Q1".into()).or_default().archived = true;
        }
        let rows = render(&data, &state);
        assert!(rows.len() > 8);
        assert!(text(&rows).contains("third line"));
        assert!(text(&rows).contains("last line"));
        assert_eq!(
            actions(&rows).any(|a| matches!(a, Action::Reply(_))),
            !archived
        );
    }
}

#[test]
fn one_stream_can_answer_two_delivered_quests_without_leaking_a_partial_marker() {
    let mut cache = Cache::default();
    let theme = dark_theme();
    let second = "[replay:Q2] ";
    for tail in (0..=second.len())
        .map(|end| &second[..end])
        .chain(["[replay:Q2] next", "[replay:Q2] next answer"])
    {
        let mut item = answer(&format!("[replay:Q1] first\n\n{tail}"));
        let done = tail.ends_with("answer");
        if !done && let TuiRenderUnit::TuiAssistantBubble(b) = &mut item {
            Arc::make_mut(b).started_at = Some(peri_time::monotonic_now());
        }
        let data = snapshot(vec![user("[Q1] one"), user("[Q2] two"), item]);
        let first = StateData {
            expansion: Expansion::Selected("Q1".into()),
            ..StateData::default()
        };
        let earlier = draw(&data, &first, 80, &theme, &mut cache);
        assert_eq!(text(&earlier).matches("first").count(), 1);
        assert!(!text(&earlier).contains('['));
        assert!(!text(&earlier).contains("next"));
        if tail.ends_with("next") {
            assert_eq!(cache.finished.len(), 1);
        }
        let rows = draw(&data, &StateData::default(), 80, &theme, &mut cache);
        let body = text(&rows);
        assert!(!body.contains('[') && !body.contains("first"), "{body}");
        assert_eq!(
            body.matches("next").count(),
            usize::from(tail.contains("next"))
        );
        for row in rows
            .iter()
            .filter(|row| row.line.to_string().contains("next"))
        {
            assert_eq!(row.owner.as_deref(), Some("Q2"));
        }
        if done {
            assert_eq!(cache.finished.len(), 1);
            assert!(
                actions(&earlier)
                    .any(|a| a == &Action::Reply(Quote::new("Q1", "one", Some("first"))))
            );
            assert!(
                actions(&rows)
                    .any(|a| a == &Action::Reply(Quote::new("Q2", "two", Some("next answer"))))
            );
        }
    }
}

fn is_divider_row(row: &Row) -> bool {
    let line = row.line.to_string();
    line.contains('\u{251c}')
        && line
            .chars()
            .all(|c| matches!(c, ' ' | '\u{251c}' | '\u{2500}'))
}

fn divider_rows(rows: &[Row]) -> Vec<&Row> {
    rows.iter().filter(|row| is_divider_row(row)).collect()
}

fn assert_unlabeled_divider(row: &Row, owner: &str, theme: &ThemeDefinition) {
    assert_eq!(row.owner.as_deref(), Some(owner));
    assert!(row.hits.is_empty(), "{:?}", row.hits);
    let line = row.line.to_string();
    assert!(line.starts_with(" \u{251c}\u{2500}\u{2500}"), "{line:?}");
    assert!(
        line.chars()
            .all(|c| matches!(c, ' ' | '\u{251c}' | '\u{2500}')),
        "{line:?}"
    );
    let surface = Some(theme.semantic.surface.user);
    for cell in row.line.styled_graphemes(Style::default()) {
        assert_ne!(cell.style.bg, surface, "{:?}", row.line);
        assert!(
            !cell.style.add_modifier.contains(Modifier::BOLD),
            "{:?}",
            row.line
        );
    }
}

fn row_of<'a>(rows: &'a [Row], needle: &str) -> &'a Row {
    rows.iter()
        .find(|row| row.line.to_string().contains(needle))
        .unwrap_or_else(|| {
            panic!(
                "missing row {needle:?}: {:?}",
                rows.iter().map(|r| r.line.to_string()).collect::<Vec<_>>()
            )
        })
}

fn row_index(rows: &[Row], needle: &str) -> usize {
    rows.iter()
        .position(|row| row.line.to_string().contains(needle))
        .unwrap_or_else(|| panic!("missing row {needle:?}"))
}

#[test]
fn adjacent_answers_get_one_shared_divider_and_reuse_answer_cache() {
    let data = snapshot(vec![
        user("[Q1] ask"),
        answer(&format!("[replay:Q1] {}", vec!["alpha"; 100].join(" "))),
        answer(&format!("[replay:Q1] {}", vec!["beta"; 100].join(" "))),
    ]);
    let state = StateData::default();
    let theme = Arc::new(dark_theme());
    let grid = GridSpec::grid_for(88);
    let mut cache = Cache::default();
    let rows = draw_grid(&data, &state, grid, theme.clone(), &mut cache);
    let dividers = divider_rows(&rows);
    assert_eq!(dividers.len(), 1);
    let divider = dividers[0];
    assert_eq!(divider.owner.as_deref(), Some("Q1"));
    assert!(divider.hits.is_empty());
    let line = divider.line.to_string();
    assert!(line.starts_with(" \u{251c}\u{2500}\u{2500}"), "{line:?}");
    assert!(
        line.chars()
            .all(|c| matches!(c, ' ' | '\u{251c}' | '\u{2500}')),
        "{line:?}"
    );
    let surface = Some(theme.semantic.surface.user);
    for cell in divider.line.styled_graphemes(Style::default()) {
        assert_ne!(cell.style.bg, surface, "{:?}", divider.line);
    }
    let env = RenderEnv::capture(theme.clone(), crate::kit::atoms::LANG_VERSION.get());
    let expected = render::render_entry(
        &env,
        &TuiRenderUnit::TuiDivider(TuiDivider {
            label: None,
            content_hash: 0,
        }),
        &grid,
        &mut MarkdownRenderCache::default(),
        None,
        EntryRenderOptions {
            source_blocks: true,
            inline_images: false,
            ..EntryRenderOptions::timeline(ZoneTransition::None, None)
        },
    )
    .lines;
    assert_eq!(expected.len(), 1);
    assert_eq!(divider.line.as_ref(), &expected[0]);
    assert_eq!(cache.finished.len(), 2);
    assert!(cache.finished.contains_key(&0) && cache.finished.contains_key(&1));
    assert_eq!(
        actions(&rows)
            .filter(|a| matches!(a, Action::Copy(_)))
            .count(),
        2
    );
    assert_eq!(
        actions(&rows)
            .filter(|a| matches!(a, Action::Reply(_)))
            .count(),
        1
    );

    let first = rows
        .iter()
        .find(|r| r.line.to_string().contains("alpha"))
        .unwrap();
    let second = rows
        .iter()
        .find(|r| r.line.to_string().contains("beta"))
        .unwrap();
    let repainted = draw_grid(&data, &state, grid, theme, &mut cache);
    assert_eq!(divider_rows(&repainted).len(), 1);
    let first_again = repainted
        .iter()
        .find(|r| r.line.to_string().contains("alpha"))
        .unwrap();
    let second_again = repainted
        .iter()
        .find(|r| r.line.to_string().contains("beta"))
        .unwrap();
    assert!(Arc::ptr_eq(&first.line, &first_again.line));
    assert!(Arc::ptr_eq(&second.line, &second_again.line));
    assert_eq!(cache.finished.len(), 2);

    let mut folded = StateData::default();
    folded.action(Action::Fold("Q1".into()));
    let collapsed = draw_grid(
        &data,
        &folded,
        grid,
        Arc::new(dark_theme()),
        &mut Cache::default(),
    );
    assert!(divider_rows(&collapsed).is_empty());
    assert!(!text(&collapsed).contains("alpha"));
    assert!(!text(&collapsed).contains("beta"));
}

#[test]
fn single_post_and_follow_up_as_first_post_have_no_leading_divider() {
    let state = StateData::default();
    let theme = dark_theme();
    let single = snapshot(vec![
        user("[Q1] only question"),
        answer("[replay:Q1] only answer"),
    ]);
    let rows = render(&single, &state);
    assert!(
        row_of(&rows, "only question")
            .line
            .to_string()
            .contains("only question")
    );
    assert!(divider_rows(&rows).is_empty(), "{:?}", text(&rows));
    let only_answer = row_index(&rows, "only answer");
    assert!(rows[..only_answer].iter().all(|row| !is_divider_row(row)));

    let quote = Quote::new("Q1", "excerpt", Some("earlier response"));
    let follow_up = user(&quote.wire("also test this"));
    let only_follow_up = snapshot(vec![follow_up.clone()]);
    let rows = render(&only_follow_up, &state);
    assert!(
        row_of(&rows, "excerpt")
            .line
            .to_string()
            .contains("excerpt")
    );
    assert!(text(&rows).contains("also test this"));
    assert!(divider_rows(&rows).is_empty(), "{:?}", text(&rows));

    let quoted_then_answer = snapshot(vec![follow_up, answer("[replay:Q1] answer after quote")]);
    let rows = render(&quoted_then_answer, &state);
    let dividers = divider_rows(&rows);
    assert_eq!(dividers.len(), 1, "{:?}", text(&rows));
    assert_unlabeled_divider(dividers[0], "Q1", &theme);
    let divider_index = rows.iter().position(is_divider_row).unwrap();
    let follow_index = row_index(&rows, "also test this");
    let answer_index = row_index(&rows, "answer after quote");
    assert!(follow_index < divider_index && divider_index < answer_index);
    assert!(
        rows[..follow_index].iter().all(|row| !is_divider_row(row)),
        "标题与首个 FollowUp 之间不得有前导横线"
    );
    assert!(
        rows[answer_index + 1..]
            .iter()
            .all(|row| !is_divider_row(row))
    );
}

#[test]
fn single_answer_and_follow_up_keep_one_divider_per_reply_boundary() {
    let state = StateData::default();
    let theme = Arc::new(dark_theme());
    let grid = GridSpec::grid_for(88);
    let mut cache = Cache::default();
    let single = snapshot(vec![
        user("[Q1] only question"),
        answer("[replay:Q1] only answer"),
    ]);
    let rows = draw_grid(&single, &state, grid, theme.clone(), &mut cache);
    assert!(divider_rows(&rows).is_empty());
    assert_eq!(cache.finished.len(), 1);
    assert_eq!(
        actions(&rows)
            .filter(|a| matches!(a, Action::Reply(_)))
            .count(),
        1
    );

    let thread = snapshot(vec![
        user("[Q1] question"),
        answer(&format!("[replay:Q1] {}", "first reply ".repeat(80))),
        user("[Q1] follow up"),
        answer(&format!("[replay:Q1] {}", "second reply ".repeat(80))),
    ]);
    let mut cache = Cache::default();
    let rows = draw_grid(&thread, &state, grid, theme, &mut cache);
    let dividers = divider_rows(&rows);
    assert_eq!(dividers.len(), 2, "{:?}", text(&rows));
    for divider in &dividers {
        assert_eq!(divider.owner.as_deref(), Some("Q1"));
        assert!(divider.hits.is_empty());
    }
    let divider_indices: Vec<_> = rows
        .iter()
        .enumerate()
        .filter_map(|(index, row)| is_divider_row(row).then_some(index))
        .collect();
    let first_answer = row_index(&rows, "first reply");
    let follow_up = row_index(&rows, "follow up");
    let second_answer = row_index(&rows, "second reply");
    assert!(first_answer < divider_indices[0] && divider_indices[0] < follow_up);
    assert!(follow_up < divider_indices[1] && divider_indices[1] < second_answer);
    assert!(rows[..first_answer].iter().all(|row| !is_divider_row(row)));
    assert_eq!(cache.finished.len(), 2);
    assert_eq!(
        actions(&rows)
            .filter(|a| matches!(a, Action::Copy(_)))
            .count(),
        2
    );
    assert_eq!(
        actions(&rows)
            .filter(|a| matches!(a, Action::Reply(_)))
            .count(),
        1
    );
}

#[test]
fn reply_boundaries_separate_each_adjacent_post_once() {
    let state = StateData::default();
    let theme = dark_theme();
    let data = snapshot(vec![
        user("[Q1] question"),
        answer(&format!("[replay:Q1] {}", "alpha reply ".repeat(40))),
        user("[Q1] follow up"),
        answer(&format!("[replay:Q1] {}", "beta reply ".repeat(40))),
        answer(&format!("[replay:Q1] {}", "gamma reply ".repeat(40))),
    ]);
    let rows = render(&data, &state);
    let dividers = divider_rows(&rows);
    assert_eq!(dividers.len(), 3, "{:?}", text(&rows));
    for divider in &dividers {
        assert_unlabeled_divider(divider, "Q1", &theme);
    }
    let divider_indices: Vec<_> = rows
        .iter()
        .enumerate()
        .filter_map(|(index, row)| is_divider_row(row).then_some(index))
        .collect();
    let alpha = row_index(&rows, "alpha reply");
    let follow_up = row_index(&rows, "follow up");
    let beta = row_index(&rows, "beta reply");
    let gamma = row_index(&rows, "gamma reply");
    let count_between = |start: usize, end: usize| {
        divider_indices
            .iter()
            .filter(|&&index| start < index && index < end)
            .count()
    };
    assert_eq!(count_between(alpha, follow_up), 1);
    assert_eq!(count_between(follow_up, beta), 1);
    assert_eq!(count_between(beta, gamma), 1);
    assert!(rows[..alpha].iter().all(|row| !is_divider_row(row)));
    assert!(rows[gamma + 1..].iter().all(|row| !is_divider_row(row)));
    assert_eq!(
        actions(&rows)
            .filter(|a| matches!(a, Action::Copy(_)))
            .count(),
        3
    );
    assert_eq!(
        actions(&rows)
            .filter(|a| matches!(a, Action::Reply(_)))
            .count(),
        1
    );

    let consecutive_follow_ups = snapshot(vec![
        user("[Q1] q"),
        answer(&format!("[replay:Q1] {}", "first body ".repeat(30))),
        user("[Q1] follow one"),
        user("[Q1] follow two"),
        answer(&format!("[replay:Q1] {}", "last body ".repeat(30))),
    ]);
    let rows = render(&consecutive_follow_ups, &state);
    assert_eq!(divider_rows(&rows).len(), 3, "{:?}", text(&rows));
    assert!(row_index(&rows, "first body") < row_index(&rows, "follow one"));
    assert!(row_index(&rows, "follow one") < row_index(&rows, "follow two"));
    assert!(row_index(&rows, "follow two") < row_index(&rows, "last body"));
}

#[test]
fn follow_up_boundaries_reuse_answer_cache_and_disappear_when_folded() {
    let data = snapshot(vec![
        user("[Q1] ask"),
        answer(&format!("[replay:Q1] {}", vec!["alpha"; 100].join(" "))),
        user("[Q1] follow up"),
        answer(&format!("[replay:Q1] {}", vec!["beta"; 100].join(" "))),
    ]);
    let state = StateData::default();
    let theme = Arc::new(dark_theme());
    let grid = GridSpec::grid_for(88);
    let mut cache = Cache::default();
    let rows = draw_grid(&data, &state, grid, theme.clone(), &mut cache);
    assert_eq!(divider_rows(&rows).len(), 2);
    assert_eq!(cache.finished.len(), 2);
    assert!(cache.finished.contains_key(&0) && cache.finished.contains_key(&1));
    let first = rows
        .iter()
        .find(|row| row.line.to_string().contains("alpha"))
        .unwrap();
    let second = rows
        .iter()
        .find(|row| row.line.to_string().contains("beta"))
        .unwrap();
    let repainted = draw_grid(&data, &state, grid, theme, &mut cache);
    assert_eq!(divider_rows(&repainted).len(), 2);
    let first_again = repainted
        .iter()
        .find(|row| row.line.to_string().contains("alpha"))
        .unwrap();
    let second_again = repainted
        .iter()
        .find(|row| row.line.to_string().contains("beta"))
        .unwrap();
    assert!(Arc::ptr_eq(&first.line, &first_again.line));
    assert!(Arc::ptr_eq(&second.line, &second_again.line));
    assert_eq!(cache.finished.len(), 2);

    let mut folded = StateData::default();
    folded.action(Action::Fold("Q1".into()));
    let collapsed = draw_grid(
        &data,
        &folded,
        grid,
        Arc::new(dark_theme()),
        &mut Cache::default(),
    );
    assert!(divider_rows(&collapsed).is_empty());
    assert!(!text(&collapsed).contains("alpha"));
    assert!(!text(&collapsed).contains("beta"));
    assert!(!text(&collapsed).contains("follow up"));
}

#[test]
fn adjacent_answer_divider_stays_one_row_without_hits_at_narrow_widths() {
    let data = snapshot(vec![
        user("[Q1] narrow"),
        answer(&format!("[replay:Q1] {}", vec!["first"; 40].join(" "))),
        answer(&format!("[replay:Q1] {}", vec!["second"; 40].join(" "))),
    ]);
    let state = StateData::default();
    for width in [0, 1, 2, 3, 4, 5, 6, 7, 8, 20, 32, 38, 40, 52, 54, 80, 110] {
        for theme in [dark_theme(), light_theme()] {
            let rows = draw(&data, &state, width, &theme, &mut Cache::default());
            for row in &rows {
                assert!(
                    row.line.width() <= usize::from(width),
                    "{width}: {:?}",
                    row.line
                );
            }
            if width == 0 {
                assert_eq!(rows.len(), 1);
                continue;
            }
            let dividers = divider_rows(&rows);
            assert_eq!(dividers.len(), 1, "{width}: {:?}", text(&rows));
            let divider = dividers[0];
            assert_eq!(divider.owner.as_deref(), Some("Q1"));
            assert!(divider.hits.is_empty(), "{width}: {:?}", divider.hits);
            let line = divider.line.to_string();
            assert!(line.contains('\u{251c}'), "{width}: {line:?}");
            assert!(
                line.chars()
                    .all(|c| matches!(c, ' ' | '\u{251c}' | '\u{2500}')),
                "{width}: {line:?}"
            );
            if width == 1 {
                assert_eq!(line, "\u{251c}");
            }
            if width >= 4 {
                assert!(
                    line.starts_with(" \u{251c}\u{2500}\u{2500}"),
                    "{width}: {line:?}"
                );
            }
            let surface = Some(theme.semantic.surface.user);
            for cell in divider.line.styled_graphemes(Style::default()) {
                assert_ne!(cell.style.bg, surface, "{width}: {:?}", divider.line);
            }
            let index = rows.iter().position(is_divider_row).unwrap();
            assert!(index > 0 && index + 1 < rows.len());
            if width >= 60 {
                assert!(!rows[index - 1].line.to_string().trim().is_empty());
                assert!(!rows[index + 1].line.to_string().trim().is_empty());
            }
        }
    }
}

#[test]
fn follow_up_reply_divider_stays_one_row_without_hits_at_narrow_widths() {
    let data = snapshot(vec![
        user("[Q1] narrow"),
        answer(&format!(
            "[replay:Q1] ALPHA {}",
            vec!["first"; 40].join(" ")
        )),
        user("[Q1] follow"),
        answer(&format!(
            "[replay:Q1] BETA {}",
            vec!["second"; 40].join(" ")
        )),
    ]);
    let state = StateData::default();
    for width in [0, 1, 2, 3, 4, 5, 6, 7, 8, 20, 32, 38, 40, 52, 54, 80, 110] {
        for theme in [dark_theme(), light_theme()] {
            let rows = draw(&data, &state, width, &theme, &mut Cache::default());
            for row in &rows {
                assert!(
                    row.line.width() <= usize::from(width),
                    "{width}: {:?}",
                    row.line
                );
            }
            if width == 0 {
                assert_eq!(rows.len(), 1);
                continue;
            }
            let dividers = divider_rows(&rows);
            assert_eq!(dividers.len(), 2, "{width}: {:?}", text(&rows));
            assert!(
                rows.iter().all(|row| !render::is_step_row(&row.line)),
                "{width}: {:?}",
                text(&rows)
            );
            for divider in &dividers {
                assert_eq!(divider.owner.as_deref(), Some("Q1"));
                assert!(divider.hits.is_empty(), "{width}: {:?}", divider.hits);
                let line = divider.line.to_string();
                assert!(line.contains('\u{251c}'), "{width}: {line:?}");
                assert!(
                    line.chars()
                        .all(|c| matches!(c, ' ' | '\u{251c}' | '\u{2500}')),
                    "{width}: {line:?}"
                );
                if width == 1 {
                    assert_eq!(line, "\u{251c}");
                }
                if width >= 4 {
                    assert!(
                        line.starts_with(" \u{251c}\u{2500}\u{2500}"),
                        "{width}: {line:?}"
                    );
                }
                let surface = Some(theme.semantic.surface.user);
                for cell in divider.line.styled_graphemes(Style::default()) {
                    assert_ne!(cell.style.bg, surface, "{width}: {:?}", divider.line);
                }
            }
            let divider_indices: Vec<_> = rows
                .iter()
                .enumerate()
                .filter_map(|(index, row)| is_divider_row(row).then_some(index))
                .collect();
            for &index in &divider_indices {
                assert!(index > 0 && index + 1 < rows.len(), "{width}: {index}");
                if width >= 60 {
                    assert!(!rows[index - 1].line.to_string().trim().is_empty());
                    assert!(!rows[index + 1].line.to_string().trim().is_empty());
                }
            }
            if width >= 20 {
                let alpha = rows
                    .iter()
                    .position(|row| row.line.to_string().contains("ALPHA"))
                    .unwrap();
                let follow = rows
                    .iter()
                    .position(|row| row.line.to_string().contains("follow"))
                    .unwrap();
                let beta = rows
                    .iter()
                    .position(|row| row.line.to_string().contains("BETA"))
                    .unwrap();
                assert!(
                    alpha < divider_indices[0]
                        && divider_indices[0] < follow
                        && follow < divider_indices[1]
                        && divider_indices[1] < beta,
                    "{width}: {:?}",
                    text(&rows)
                );
            }
        }
    }
}

#[test]
fn brief_adjacent_answers_keep_the_divider_a_single_non_step_row() {
    let data = snapshot(vec![
        user("[Q1] ask"),
        answer("[replay:Q1] first"),
        answer("[replay:Q1] second"),
    ]);
    let state = StateData::default();
    for width in [80, 96] {
        let grid = GridSpec::grid_for(width + 1);
        let rows = draw_grid(
            &data,
            &state,
            grid,
            Arc::new(dark_theme()),
            &mut Cache::default(),
        );
        let dividers = divider_rows(&rows);
        assert_eq!(dividers.len(), 1, "{width}: {:?}", text(&rows));
        let index = rows.iter().position(is_divider_row).unwrap();
        assert!(!render::is_step_row(&rows[index].line));
        assert!(!render::is_step_row(&rows[index - 1].line));
        assert!(!render::is_step_row(&rows[index + 1].line));
        let line = rows[index].line.to_string();
        assert!(!line.contains('\u{256d}') && !line.contains('\u{2570}'));
        let process_col = usize::from(grid.process_marker_col());
        assert_eq!(connector_col(&rows[index]), Some(process_col), "{line:?}");
        assert_eq!(
            char_at_col(&rows[index - 1], process_col),
            Some('\u{2502}'),
            "{width}: {:?}",
            rows[index - 1].line
        );
        assert_eq!(
            char_at_col(&rows[index + 1], process_col),
            Some('\u{2502}'),
            "{width}: {:?}",
            rows[index + 1].line
        );
        assert_eq!(
            body_pipe_col(&rows, "first"),
            process_col,
            "{width}: first reply"
        );
        assert_eq!(
            body_pipe_col(&rows, "second"),
            process_col,
            "{width}: second reply"
        );
    }
}

#[test]
fn archived_expanded_quest_keeps_the_reply_divider() {
    let mut state = StateData::default();
    state.marks.entry("Q1".into()).or_default().archived = true;
    state.filter = Filter::Archived;
    let data = snapshot(vec![
        user("[Q1] ask"),
        answer("[replay:Q1] archived first"),
        answer("[replay:Q1] archived second"),
    ]);
    let rows = draw(&data, &state, 88, &dark_theme(), &mut Cache::default());
    assert_eq!(divider_rows(&rows).len(), 1);
    let body = text(&rows);
    assert!(body.contains("archived first") && body.contains("archived second"));

    let follow_up = snapshot(vec![
        user("[Q1] archived question"),
        answer("[replay:Q1] archived alpha"),
        user("[Q1] archived follow up"),
        answer("[replay:Q1] archived beta"),
    ]);
    let rows = draw(&follow_up, &state, 88, &dark_theme(), &mut Cache::default());
    assert_eq!(divider_rows(&rows).len(), 2);
    let body = text(&rows);
    assert!(
        body.contains("archived alpha")
            && body.contains("archived follow up")
            && body.contains("archived beta")
    );
}

fn char_at_col(row: &Row, col: usize) -> Option<char> {
    row.line.to_string().chars().nth(col)
}

fn connector_col(row: &Row) -> Option<usize> {
    row.line.to_string().chars().position(|c| c == '\u{251c}')
}

fn first_pipe_col(row: &Row) -> Option<usize> {
    row.line.to_string().chars().position(|c| c == '\u{2502}')
}

fn body_pipe_col(rows: &[Row], needle: &str) -> usize {
    let row = row_of(rows, needle);
    first_pipe_col(row).unwrap_or_else(|| panic!("missing reply vertical in {:?}", row.line))
}

fn assert_divider_shape(row: &Row, expected_col: usize, width: u16, theme: &ThemeDefinition) {
    if width >= 4 {
        assert_eq!(connector_col(row), Some(expected_col), "{:?}", row.line);
    }
    let line = row.line.to_string();
    assert!(
        line.chars()
            .all(|c| matches!(c, ' ' | '\u{251c}' | '\u{2500}')),
        "{width}: {line:?}"
    );
    assert!(row.line.width() <= usize::from(width), "{width}: {line:?}");
    if width >= 4 {
        let prefix = format!("{}\u{251c}\u{2500}\u{2500}", " ".repeat(expected_col));
        assert!(line.starts_with(&prefix), "{width}: {line:?}");
    }
    assert_eq!(row.owner.as_deref(), Some("Q1"));
    assert!(row.hits.is_empty(), "{width}: {:?}", row.hits);
    let surface = Some(theme.semantic.surface.user);
    for cell in row.line.styled_graphemes(Style::default()) {
        assert_ne!(cell.style.bg, surface, "{width}: {:?}", row.line);
        assert!(
            !cell.style.add_modifier.contains(Modifier::BOLD),
            "{width}: {:?}",
            row.line
        );
    }
}

fn assert_divider_joins_track(rows: &[Row], index: usize, grid: &GridSpec) {
    let divider = &rows[index];
    let line = divider.line.to_string();
    let col = connector_col(divider).unwrap_or_else(|| panic!("missing connector: {line:?}"));
    let text_col = usize::from(grid.outer);
    let process_col = usize::from(grid.process_marker_col());
    let above = char_at_col(&rows[index - 1], col);
    let below = char_at_col(&rows[index + 1], col);
    let above_connected = above == Some('\u{2502}')
        || (grid.indent > 0 && col == text_col && above == Some('\u{256d}'));
    let below_connected = below == Some('\u{2502}')
        || (grid.indent > 0 && col == text_col && below == Some('\u{2570}'))
        || (grid.indent > 0 && col == process_col && below == Some('\u{256f}'));
    assert!(
        above_connected && below_connected,
        "divider col {col} not joined: above={above:?} below={below:?}\n{}",
        text(rows)
    );
}

#[test]
fn consecutive_short_answers_align_dividers_with_the_process_track() {
    let data = snapshot(vec![
        user("[Q1] ask"),
        answer("[replay:Q1] ALPHA short"),
        answer("[replay:Q1] BETA short"),
        answer("[replay:Q1] GAMMA short"),
    ]);
    for width in [
        0u16, 1, 2, 3, 4, 5, 6, 7, 8, 20, 32, 38, 40, 52, 54, 80, 110,
    ] {
        let grid = GridSpec::grid_for(width.saturating_add(1));
        let theme = Arc::new(dark_theme());
        let rows = draw_grid(
            &data,
            &StateData::default(),
            grid,
            theme.clone(),
            &mut Cache::default(),
        );
        for row in &rows {
            assert!(
                row.line.width() <= usize::from(width),
                "{width}: {:?}",
                row.line
            );
        }
        if width == 0 {
            assert_eq!(rows.len(), 1);
            continue;
        }
        let dividers: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| is_divider_row(row).then_some(index))
            .collect();
        assert_eq!(dividers.len(), 2, "{width}: {:?}", text(&rows));
        let process_col = usize::from(grid.process_marker_col());
        if width >= 20 {
            for marker in ["ALPHA", "BETA", "GAMMA"] {
                assert_eq!(
                    body_pipe_col(&rows, marker),
                    process_col,
                    "{width}: {marker}"
                );
            }
        }
        for index in dividers {
            assert!(!render::is_step_row(&rows[index].line));
            assert_divider_shape(&rows[index], process_col, width, &theme);
            if width >= 20 {
                assert_divider_joins_track(&rows, index, &grid);
                for adjacent in [index - 1, index + 1] {
                    assert_eq!(
                        char_at_col(&rows[adjacent], process_col),
                        Some('\u{2502}'),
                        "{width}: adjacent reply must share the divider column: {:?}",
                        rows[adjacent].line
                    );
                }
            }
        }
    }
}

#[test]
fn mixed_length_and_follow_up_boundaries_join_the_visible_reply_track() {
    let long = |tag: &str| {
        answer(&format!(
            "[replay:Q1] LONG {tag} {}",
            vec!["alpha"; 40].join(" ")
        ))
    };
    let short = |tag: &str| answer(&format!("[replay:Q1] SHORT {tag}"));
    let follow = |tag: &str| user(&format!("[Q1] follow {tag}"));
    let cases: Vec<(&str, Vec<TuiRenderUnit>, Vec<bool>)> = vec![
        (
            "long-long",
            vec![user("[Q1] ask"), long("A"), long("B")],
            vec![false],
        ),
        (
            "short-short",
            vec![user("[Q1] ask"), short("A"), short("B")],
            vec![true],
        ),
        (
            "long-short",
            vec![user("[Q1] ask"), long("A"), short("B")],
            vec![false],
        ),
        (
            "short-long",
            vec![user("[Q1] ask"), short("A"), long("B")],
            vec![true],
        ),
        (
            "long-short-long",
            vec![user("[Q1] ask"), long("A"), short("B"), long("C")],
            vec![false, true],
        ),
        (
            "short-long-short",
            vec![user("[Q1] ask"), short("A"), long("B"), short("C")],
            vec![true, false],
        ),
        (
            "short-followup-short",
            vec![user("[Q1] ask"), short("A"), follow("A"), short("B")],
            vec![true, false],
        ),
        (
            "long-followup-short",
            vec![user("[Q1] ask"), long("A"), follow("A"), short("B")],
            vec![false, false],
        ),
        (
            "short-followup-long",
            vec![user("[Q1] ask"), short("A"), follow("A"), long("B")],
            vec![true, false],
        ),
        (
            "followup-short",
            vec![user("[Q1] ask"), follow("A"), short("B")],
            vec![false],
        ),
        (
            "followup-long",
            vec![user("[Q1] ask"), follow("A"), long("B")],
            vec![false],
        ),
        (
            "long-followup-long",
            vec![user("[Q1] ask"), long("A"), follow("A"), long("B")],
            vec![false, false],
        ),
    ];
    for width in [
        0u16, 1, 2, 3, 4, 5, 6, 7, 8, 20, 32, 38, 40, 52, 54, 59, 60, 80, 100, 110,
    ] {
        for (name, items, expected_tracks) in &cases {
            let grid = GridSpec::grid_for(width.saturating_add(1));
            let theme = Arc::new(dark_theme());
            let rows = draw_grid(
                &snapshot(items.clone()),
                &StateData::default(),
                grid,
                theme.clone(),
                &mut Cache::default(),
            );
            for row in &rows {
                assert!(
                    row.line.width() <= usize::from(width),
                    "{name} {width}: {:?}",
                    row.line
                );
            }
            if width == 0 {
                assert_eq!(rows.len(), 1);
                continue;
            }
            let dividers: Vec<usize> = rows
                .iter()
                .enumerate()
                .filter_map(|(index, row)| is_divider_row(row).then_some(index))
                .collect();
            assert_eq!(
                dividers.len(),
                expected_tracks.len(),
                "{name} {width}: {:?}",
                text(&rows)
            );
            for (index, process) in dividers.iter().zip(expected_tracks) {
                assert!(*index > 0 && index + 1 < rows.len());
                let expected_col = usize::from(if *process {
                    grid.process_marker_col()
                } else {
                    grid.outer
                });
                assert_divider_shape(&rows[*index], expected_col, width, &theme);
                if width >= 20 {
                    assert_divider_joins_track(&rows, *index, &grid);
                }
            }
            if width >= 20 {
                for row in &rows {
                    let line = row.line.to_string();
                    if line.contains("SHORT") {
                        assert_eq!(
                            first_pipe_col(row),
                            Some(usize::from(grid.process_marker_col())),
                            "{name} {width}: {line:?}"
                        );
                    } else if line.contains("LONG") || line.contains("follow") {
                        assert_eq!(
                            first_pipe_col(row),
                            Some(usize::from(grid.outer)),
                            "{name} {width}: {line:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn streaming_reply_threshold_switches_divider_track_without_disconnecting() {
    let state = StateData {
        expansion: Expansion::Selected("Q1".into()),
        ..StateData::default()
    };
    let theme = dark_theme();
    let mut cache = Cache::default();
    let width = 80;
    let grid = GridSpec::grid_for(width + 1);
    let process_col = usize::from(grid.process_marker_col());
    let text_col = usize::from(grid.outer);
    let second = answer("[replay:Q1] SECOND");
    for (step, body, is_brief) in [
        ("119", "a".repeat(119), true),
        ("120", "a".repeat(120), false),
        ("119-again", "a".repeat(119), true),
    ] {
        let mut live = TuiAssistantBubble {
            text: format!("[replay:Q1] {body}"),
            reasoning: None,
            message_id: Some("m-live".into()),
            started_at: Some(peri_time::monotonic_now()),
            duration_ms: None,
            content_hash: 0,
        };
        live.recompute_hash();
        let data = snapshot(vec![
            user("[Q1] ask"),
            TuiRenderUnit::TuiAssistantBubble(Arc::new(live)),
            second.clone(),
        ]);
        let rows = draw(&data, &state, width, &theme, &mut cache);
        let dividers = divider_rows(&rows);
        assert_eq!(dividers.len(), 1, "{step}: {:?}", text(&rows));
        let index = rows.iter().position(is_divider_row).unwrap();
        let expected_col = if is_brief { process_col } else { text_col };
        assert_eq!(
            connector_col(&rows[index]),
            Some(expected_col),
            "{step}: 流式回复跨越阈值后分隔线应接续上一帖轨道\n{}",
            text(&rows)
        );
        assert_eq!(
            char_at_col(&rows[index - 1], expected_col),
            Some('\u{2502}'),
            "{step}: 上方流式回复竖线应与分隔线同列"
        );
        assert!(!render::is_step_row(&rows[index].line), "{step}");
        if is_brief {
            assert!(
                !render::is_step_row(&rows[index + 1].line),
                "{step}: 短回复后无台阶\n{}",
                text(&rows)
            );
            assert_eq!(
                first_pipe_col(&rows[index + 1]),
                Some(process_col),
                "{step}: 下方短回复直接接住过程区分隔线"
            );
        } else {
            assert!(
                render::is_step_row(&rows[index + 1].line),
                "{step}: 跨越到长回复后由进入台阶接住分隔线\n{}",
                text(&rows)
            );
            assert_eq!(
                char_at_col(&rows[index + 1], text_col),
                Some('\u{2570}'),
                "{step}: 进入台阶在文本区列接住分隔线"
            );
            assert_eq!(
                char_at_col(&rows[index + 1], process_col),
                Some('\u{256e}'),
                "{step}: 进入台阶落到过程区列"
            );
        }
        assert_eq!(
            first_pipe_col(row_of(&rows, "SECOND")),
            Some(process_col),
            "{step}: 后续短回复仍在过程区轨道"
        );
    }
}

#[test]
fn reply_dividers_fill_rule_glyphs_at_four_to_seven_columns() {
    let data = snapshot(vec![
        user("[Q1] ask"),
        answer("[replay:Q1] first"),
        answer("[replay:Q1] second"),
    ]);
    let state = StateData::default();
    for width in 4..=7u16 {
        for theme in [dark_theme(), light_theme()] {
            let rows = draw(&data, &state, width, &theme, &mut Cache::default());
            for row in &rows {
                assert!(
                    row.line.width() <= usize::from(width),
                    "{width}: {:?}",
                    row.line
                );
            }
            let dividers = divider_rows(&rows);
            assert_eq!(dividers.len(), 1, "{width}: {:?}", text(&rows));
            let divider = dividers[0];
            let line = divider.line.to_string();
            assert!(
                !line.contains('\u{2026}'),
                "{width}: 无标签横线不得截断成省略号：{line:?}"
            );
            assert!(
                line.starts_with(" \u{251c}\u{2500}\u{2500}"),
                "{width}: {line:?}"
            );
            assert!(
                line.chars()
                    .all(|c| matches!(c, ' ' | '\u{251c}' | '\u{2500}')),
                "{width}: {line:?}"
            );
            let grid = GridSpec::grid_for(width + 1);
            assert_eq!(
                connector_col(divider),
                Some(usize::from(grid.outer)),
                "{width}"
            );
            assert_eq!(divider.owner.as_deref(), Some("Q1"));
            assert!(divider.hits.is_empty(), "{width}: {:?}", divider.hits);
            let surface = Some(theme.semantic.surface.user);
            for cell in divider.line.styled_graphemes(Style::default()) {
                assert_ne!(cell.style.bg, surface, "{width}: {:?}", divider.line);
            }
        }
    }
}

#[test]
fn reply_dividers_match_adjacent_reply_columns_from_eight_to_wide_columns() {
    struct DividerCase<'a> {
        name: &'a str,
        items: Vec<TuiRenderUnit>,
        tracks: Vec<bool>,
        markers: Vec<(&'a str, bool)>,
    }

    let long = |tag: &str| answer(&format!("[replay:Q1] {tag} {}", vec!["long"; 40].join(" ")));
    let short = |tag: &str| answer(&format!("[replay:Q1] {tag}"));
    let cases = vec![
        DividerCase {
            name: "long-long",
            items: vec![user("[Q1] ask"), long("X"), long("Y")],
            tracks: vec![false],
            markers: vec![("X", false), ("Y", false)],
        },
        DividerCase {
            name: "short-short",
            items: vec![user("[Q1] ask"), short("X"), short("Y")],
            tracks: vec![true],
            markers: vec![("X", true), ("Y", true)],
        },
        DividerCase {
            name: "short-long",
            items: vec![user("[Q1] ask"), short("X"), long("Y")],
            tracks: vec![true],
            markers: vec![("X", true), ("Y", false)],
        },
        DividerCase {
            name: "long-short",
            items: vec![user("[Q1] ask"), long("X"), short("Y")],
            tracks: vec![false],
            markers: vec![("X", false), ("Y", true)],
        },
        DividerCase {
            name: "short-followup-short",
            items: vec![
                user("[Q1] ask"),
                short("X"),
                user("[Q1] follow"),
                short("Y"),
            ],
            tracks: vec![true, false],
            markers: vec![("X", true), ("Y", true)],
        },
        DividerCase {
            name: "followup-short",
            items: vec![user("[Q1] ask"), user("[Q1] follow"), short("X")],
            tracks: vec![false],
            markers: vec![("X", true)],
        },
        DividerCase {
            name: "short-followup-long",
            items: vec![user("[Q1] ask"), short("X"), user("[Q1] follow"), long("Y")],
            tracks: vec![true, false],
            markers: vec![("X", true), ("Y", false)],
        },
    ];
    for width in [
        8u16, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 40, 54, 59, 60, 80,
    ] {
        let grid = GridSpec::grid_for(width + 1);
        if width >= 60 {
            assert!(grid.indent > 0, "{width}: 宽断点应有过程区缩进");
        } else if width <= 54 {
            assert_eq!(grid.indent, 0, "{width}: 中间宽度无过程区缩进");
        }
        let outer_col = usize::from(grid.outer);
        let process_col = usize::from(grid.process_marker_col());
        for case in &cases {
            let DividerCase {
                name,
                items,
                tracks,
                markers,
            } = case;
            let theme = Arc::new(dark_theme());
            let rows = draw_grid(
                &snapshot(items.clone()),
                &StateData::default(),
                grid,
                theme.clone(),
                &mut Cache::default(),
            );
            for row in &rows {
                assert!(
                    row.line.width() <= usize::from(width),
                    "{name} {width}: {:?}",
                    row.line
                );
            }
            let dividers: Vec<usize> = rows
                .iter()
                .enumerate()
                .filter_map(|(index, row)| is_divider_row(row).then_some(index))
                .collect();
            assert_eq!(
                dividers.len(),
                tracks.len(),
                "{name} {width}: {:?}",
                text(&rows)
            );
            for (&index, &process) in dividers.iter().zip(tracks) {
                assert!(index > 0 && index + 1 < rows.len());
                let expected_col = if process { process_col } else { outer_col };
                assert_divider_shape(&rows[index], expected_col, width, &theme);
                let line = rows[index].line.to_string();
                assert!(!line.contains('\u{2026}'), "{name} {width}: {line:?}");
                assert!(!render::is_step_row(&rows[index].line), "{name} {width}");
                assert_eq!(
                    connector_col(&rows[index]),
                    Some(expected_col),
                    "{name} {width}: 分隔线连接列\n{}",
                    text(&rows)
                );
                assert_eq!(
                    first_pipe_col(&rows[index - 1]),
                    Some(expected_col),
                    "{name} {width}: 上方回复竖线应与分隔线同列\n{}",
                    text(&rows)
                );
                let below = char_at_col(&rows[index + 1], expected_col);
                let below_connected = below == Some('\u{2502}')
                    || (grid.indent > 0
                        && ((expected_col == process_col && below == Some('\u{256f}'))
                            || (expected_col == outer_col && below == Some('\u{2570}'))));
                assert!(
                    below_connected,
                    "{name} {width}: 下方 reply/台阶应与分隔线同列（col {expected_col}）：{below:?}\n{}",
                    text(&rows)
                );
            }
            for &(marker, process) in markers {
                let expected_col = if process { process_col } else { outer_col };
                assert_eq!(
                    body_pipe_col(&rows, marker),
                    expected_col,
                    "{name} {width}: {marker} 回复正文竖线应与所属轨道同列\n{}",
                    text(&rows)
                );
            }
        }
    }
}

#[test]
fn short_answer_before_follow_up_joins_process_track_before_step() {
    let data = snapshot(vec![
        user("[Q1] ask"),
        answer("[replay:Q1] first"),
        user("[Q1] follow"),
        answer("[replay:Q1] second"),
    ]);
    for width in [60u16, 80, 110] {
        let grid = GridSpec::grid_for(width + 1);
        let rows = draw_grid(
            &data,
            &StateData::default(),
            grid,
            Arc::new(dark_theme()),
            &mut Cache::default(),
        );
        let dividers: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| is_divider_row(row).then_some(index))
            .collect();
        assert_eq!(dividers.len(), 2, "{width}: {:?}", text(&rows));
        let answer_to_follow = dividers[0];
        let text_col = usize::from(grid.outer);
        let process_col = usize::from(grid.process_marker_col());
        assert_eq!(
            connector_col(&rows[answer_to_follow]),
            Some(process_col),
            "{width}: 上一帖短回复结束在过程区，Answer → FollowUp 分隔线接续过程轨道\n{}",
            text(&rows)
        );
        assert!(
            !render::is_step_row(&rows[answer_to_follow].line),
            "{width}: 分隔线自身不是台阶行"
        );
        assert_eq!(
            char_at_col(&rows[answer_to_follow - 1], process_col),
            Some('\u{2502}'),
            "{width}: 上方短回复竖线应与分隔线同列"
        );
        assert!(
            render::is_step_row(&rows[answer_to_follow + 1].line),
            "{width}: 退出台阶移到分隔线之后，由 FollowUp 承担\n{}",
            text(&rows)
        );
        assert_eq!(
            char_at_col(&rows[answer_to_follow + 1], process_col),
            Some('\u{256f}'),
            "{width}: 退出台阶在过程区列接住分隔线"
        );
        assert_eq!(
            char_at_col(&rows[answer_to_follow + 1], text_col),
            Some('\u{256d}'),
            "{width}: 退出台阶落到文本区列"
        );
        let follow_line = row_of(&rows, "follow");
        assert_eq!(
            first_pipe_col(follow_line),
            Some(text_col),
            "{width}: FollowUp 正文在文本区轨道"
        );
        assert_eq!(
            connector_col(&rows[dividers[1]]),
            Some(text_col),
            "{width}: 上一帖 FollowUp 在文本区，其后的分隔线留在文本区基准列"
        );
    }
}
