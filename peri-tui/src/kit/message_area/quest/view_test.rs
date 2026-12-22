use super::*;
use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiUserBubble};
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
    let rows = render(&data, &state);
    let body = text(&rows);
    let order = ["export", "second one", "JSONL example", "startup", "timer"];
    let positions = order.map(|s| body.find(s).unwrap());
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{body}");
    state.action(Action::Read("Q1".into()));
    let full = text(&render(&data, &state));
    assert_eq!(full.matches("Markdown or JSONL").count(), 1);
    assert!(full.find("Markdown or JSONL").unwrap() < full.find("second one").unwrap());
    assert!(!full.contains("startup"));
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
    assert!(actions(&rows).any(|a| a == &Action::Fold("Q1".into(), 0)));
    assert!(actions(&rows).any(|a| a == &Action::Reply(Quote::new("Q1", "visible", None))));
}

#[test]
fn streaming_bubble_replaces_its_tail_then_freezes_without_retargeting_body_text() {
    let state = StateData::default();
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
        assert!(actions(&rows).any(|a| a == &Action::Fold("Q1".into(), replies)));
        assert!(actions(&rows).any(|a| a == &Action::Fold("Q2".into(), 0)));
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
    let rows = render(&data, &StateData::default());
    for (id, prompt) in [(a, "A"), (b, "B")] {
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
    state.folded.insert("Q1".into(), 1);
    let data = snapshot(vec![
        user("[Q1] start"),
        answer("[replay:Q1] hidden"),
        user("[Q1] hidden follow up"),
        answer("[replay:Q1] also hidden"),
    ]);
    let rows = render(&data, &state);
    assert!(!text(&rows).contains("hidden"));
    assert!(text(&rows).contains(&tr_args("quest-unread", &[("count".into(), "1".into())])));
    assert!(actions(&rows).any(|a| a == &Action::Fold("Q1".into(), 2)));
}

#[test]
fn resumed_draft_still_quotes_its_original_answer_after_another_arrives() {
    let data = snapshot(vec![
        user("[Q1] original"),
        answer("[replay:Q1] previous"),
        answer("[replay:Q1] newer"),
    ]);
    let mut state = StateData::default();
    let quote = Quote::new("Q1", "original", Some("previous"));
    let mut input = peri_tui_components::textarea::TextAreaState::default();
    input.insert_str(&"换行 abc\n".repeat(9));
    state.drafts.insert(
        "Q1".into(),
        super::super::Draft {
            input,
            quote: quote.clone(),
        },
    );
    let rows = render(&data, &state);
    assert!(actions(&rows).any(|a| a == &Action::Reply(quote.clone())));
    assert!(text(&rows).contains(&tr("quest-resume")));
    state.action(Action::Read("Q1".into()));
    state.editing = Some("Q1".into());
    let rows = render(&data, &state);
    assert_eq!(rows.iter().filter(|r| r.cursor).count(), 1);
    assert_eq!(text(&rows).matches("previous").count(), 2);
    for action in [Action::Send, Action::Cancel] {
        assert!(actions(&rows).any(|a| *a == action));
    }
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
    let mut state = StateData::default();
    state.action(Action::Read("Q1".into()));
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
    let mut state = StateData::default();
    state.action(Action::Read("Q1".into()));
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
    state.folded.insert("Q2".into(), 0);
    for theme in [dark_theme(), light_theme()] {
        for width in [20, 54, 96] {
            let rows = draw(&data, &state, width, &theme, &mut Cache::default());
            let surface = Some(theme.semantic.surface.user);
            for row in &rows {
                let header = row.line.to_string().contains("continued")
                    || row.hits.iter().any(|(_, _, action)| {
                        matches!(
                            action,
                            Action::Fold(..) | Action::Star(_) | Action::Archive(_)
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
fn prompt_preview_uses_two_lines_and_keeps_the_complete_original_in_the_reader() {
    let data = snapshot(vec![user("[Q1] 问题\n预览\n完整原问")]);
    let theme = dark_theme();
    for (width, height) in [(20, 3), (54, 2), (96, 2)] {
        let mut state = StateData::default();
        let mut cache = Cache::default();
        let rows = draw(&data, &state, width, &theme, &mut cache);
        let title = rows
            .iter()
            .filter(|row| row.line.style.bg == Some(theme.semantic.surface.user))
            .collect::<Vec<_>>();
        assert_eq!(title.len(), height);
        assert!(title[0].line.to_string().contains("问题"));
        assert!(title[1].line.to_string().contains("预览…"));
        assert!(!text(&rows).contains("完整原问"));
        for action in [
            Action::Star("Q1".into()),
            Action::Archive("Q1".into()),
            Action::Read("Q1".into()),
        ] {
            assert!(actions(&rows).any(|a| a == &action), "{action:?}");
        }
        state.action(Action::Read("Q1".into()));
        let full = draw(&data, &state, width, &theme, &mut cache);
        assert!(text(&full).contains("完整原问"));
        assert!(!text(&full).contains("预览…"));
    }
}

#[test]
fn second_line_only_signals_truncation_when_content_is_hidden() {
    assert_eq!(header_tail("预览", 4, true), (vec!["预览".into()], false));
    assert_eq!(header_tail("预览完", 4, true), (vec!["预…".into()], true));
    assert_eq!(header_tail("abcde", 4, true), (vec!["abc…".into()], true));
}

#[test]
fn list_caps_each_quest_including_its_controls_and_keeps_the_latest_turn() {
    let mut items = vec![];
    for i in 1..=5 {
        items.extend([
            user(&format!("[Q{i}] topic {i}")),
            answer(&format!("[replay:Q{i}] {}", "content ".repeat(200))),
            user(&format!("[Q{i}] follow {i}")),
            answer(&format!(
                "[replay:Q{i}] answer {i} {}",
                "more text ".repeat(99)
            )),
        ]);
    }
    let data = snapshot(items);
    let mut state = StateData::default();
    let rows = render(&data, &state);
    for i in 1..=5 {
        let id = format!("Q{i}");
        let visible = rows
            .iter()
            .filter(|r| r.owner.as_ref() == Some(&id))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(visible.len(), LIST_ROWS);
        let lines = text(&visible);
        for prefix in ["topic", "follow", "answer"] {
            assert!(lines.contains(&format!("{prefix} {i}")));
        }
        assert!(actions(&visible).any(|a| *a == Action::Read(id.clone())));
        assert!(actions(&visible).any(|a| matches!(a, Action::Reply(q) if q.id == id)));
    }
    state.scroll.jump(9, 30, true);
    let before = state.scroll.frame(rows, 16);
    state.action(Action::Read("Q3".into()));
    let full = render(&data, &state);
    assert!(text(&full).contains("content"));
    assert!(actions(&full).any(|a| *a == Action::Back));
    assert_eq!(state.scroll.frame(full, 16).fields.offset, 0);
    state.action(Action::Back);
    let rows = render(&data, &state);
    let after = state.scroll.frame(rows, 16);
    assert_eq!(before.lines, after.lines);
    assert_eq!(before.hits, after.hits);
}

#[test]
fn archived_preview_has_a_reader_but_no_reply_and_a_long_draft_stays_editable() {
    let data = snapshot(vec![
        user("[Q1] long question\nsecond line\nthird line"),
        answer(&format!("[replay:Q1] {}", "x".repeat(1500))),
    ]);
    let mut state = StateData::default();
    let mut cache = Cache::default();
    state.open(Quote::new("Q1", "long question", None));
    state
        .drafts
        .get_mut("Q1")
        .unwrap()
        .input
        .insert_str(&"draft\n".repeat(10));
    for width in [20, 54, 100] {
        let rows = draw(&data, &state, width, &dark_theme(), &mut cache);
        assert!(rows.len() <= LIST_ROWS + 1);
        assert!(rows.iter().any(|r| r.cursor));
        assert!(actions(&rows).any(|a| *a == Action::Send));
    }
    state.close();
    state.filter = Filter::Archived;
    state.marks.entry("Q1".into()).or_default().archived = true;
    let rows = render(&data, &state);
    assert!(rows.len() <= LIST_ROWS + 1);
    assert!(actions(&rows).any(|a| *a == Action::Read("Q1".into())));
    assert!(!actions(&rows).any(|a| matches!(a, Action::Reply(_))));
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
        let rows = draw(&data, &StateData::default(), 80, &theme, &mut cache);
        let body = text(&rows);
        assert!(!body.contains('['), "{body}");
        assert_eq!(body.matches("first").count(), 1);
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
        if tail.ends_with("next") {
            assert_eq!(cache.finished.len(), 1);
        }
        if done {
            assert_eq!(cache.finished.len(), 2);
            assert!(
                actions(&rows).any(|a| a == &Action::Reply(Quote::new("Q1", "one", Some("first"))))
            );
            assert!(
                actions(&rows)
                    .any(|a| a == &Action::Reply(Quote::new("Q2", "two", Some("next answer"))))
            );
        }
    }
}
