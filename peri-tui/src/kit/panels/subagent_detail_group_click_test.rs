use super::*;
use crate::kit::tui_render_unit::fold_state_of;

#[test]
#[serial_test::serial]
fn detail_group_clicks_follow_rendered_rows_and_preserve_member_choices() {
    let mut transcript = group_with_tool();
    let mut thought = TuiAssistantBubble {
        text: String::new(),
        reasoning: Some(TuiReasoningBlock {
            text: "first line\nsecond line".into(),
            fold: FoldState::Expanded,
            status: EntryStatus::Completed,
            is_running: false,
            started_at: None,
            duration_ms: Some(1200),
        }),
        message_id: Some("r1".into()),
        started_at: None,
        duration_ms: None,
        content_hash: 0,
    };
    thought.recompute_hash();
    transcript
        .view_models
        .push_back(TuiRenderUnit::TuiAssistantBubble(thought.into()));
    let mut cache = DetailRenderCache::default();
    let grid = GridSpec::grid_for(48);
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    let prepare = |cache: &mut DetailRenderCache, transcript: &TuiSubAgentGroup| {
        cache.prepare(
            transcript,
            &grid,
            theme.clone(),
            0,
            vec![Line::from("child")],
        );
    };
    prepare(&mut cache, &transcript);
    let header = cache.focus_next(false).expect("process group");
    assert!(!cache.click_fold_header(0));
    assert!(cache.click_fold_header(header));
    prepare(&mut cache, &transcript);
    // Two completed members each occupy one title row until explicitly opened.
    assert!(cache.click_fold_header(header + 2));
    prepare(&mut cache, &transcript);
    assert!(!cache.click_fold_header(header + 3));
    assert!(cache.click_fold_header(header));
    prepare(&mut cache, &transcript);
    assert!(cache.toggle_focused(false));
    transcript
        .view_models
        .push_back(transcript.view_models[0].clone());
    prepare(&mut cache, &transcript);
    let TuiRenderUnit::TuiCollapsedGroup(group) = &cache.snapshot.items[1] else {
        panic!("expected a single process group between the two prose blocks");
    };
    assert_eq!(group.fold, FoldState::Expanded);
    assert_eq!(
        fold_state_of(&group.view_models[0]),
        Some(FoldState::Collapsed)
    );
    assert_eq!(
        fold_state_of(&group.view_models[1]),
        Some(FoldState::Expanded)
    );
    assert!(!group.is_working);
    assert!(cache.click_fold_header(header + 1));
    prepare(&mut cache, &transcript);
    assert_eq!(
        cache.folds.get(&FoldKey::Tool("tool-1".into())),
        Some(&FoldState::Expanded)
    );
    assert_eq!(
        fold_state_of(&transcript.view_models[1]),
        Some(FoldState::Collapsed)
    );
}
