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
    let rows = render(&data, &StateData::default());
    let body = text(&rows);
    let order = [
        "export",
        "Markdown or JSONL",
        "second one",
        "JSONL example",
        "startup",
        "timer",
    ];
    let positions = order.map(|s| body.find(s).unwrap());
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{body}");
    assert_eq!(body.matches("Markdown or JSONL").count(), 1);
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
                    assert_eq!(rows[0].hits.len(), 3);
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
