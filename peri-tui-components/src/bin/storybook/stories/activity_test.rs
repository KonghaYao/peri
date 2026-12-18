use std::time::Duration;

use ratatui::crossterm::event::KeyModifiers;

use super::*;

fn sample(key: &str) -> ActivityState {
    let variant = VARIANTS.iter().find(|v| v.key == key).unwrap();
    let StoryState::Activity(state) = (variant.initial)() else {
        panic!("expected an activity");
    };
    state
}

fn click(column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn snapshot(state: &mut ActivityState, area: Rect) -> String {
    let mut buf = Buffer::empty(area);
    render(state, area, &mut buf);
    buf.content.iter().map(|cell| cell.symbol()).collect()
}

#[test]
fn only_the_group_header_expands_a_finished_turn() {
    let mut state = sample("passed");
    let area = Rect::new(4, 2, 68, 15);
    let folded = snapshot(&mut state, area);
    assert!(folded.contains("▸ Read · Edit · Shell"));
    assert!(!folded.contains("src/text.rs"));
    let title = state.title;
    assert!(!mouse(&mut state, &click(title.x, title.y - 1), area));
    assert!(mouse(&mut state, &click(title.x, title.y), area));
    assert!(snapshot(&mut state, area).contains("✓ Edit src/text.rs"));
    assert!(!is_animating(&state));
    assert!(mouse(&mut state, &click(title.x, title.y), area));
    assert_eq!(snapshot(&mut state, area), folded);
}

#[test]
fn compact_failure_keeps_retry_visible_and_stops_after_replay() {
    let mut state = sample("retry");
    let area = Rect::new(31, 3, 18, 5);
    let failed = snapshot(&mut state, area);
    for label in ["1 failed", "× Shell", "Retry"] {
        assert!(failed.contains(label), "{failed}");
    }
    let retry = state.retry;
    assert!(!mouse(&mut state, &click(retry.right(), retry.y), area));
    assert!(mouse(&mut state, &click(retry.x, retry.y), area));
    assert!(is_animating(&state));
    let started = state.clock.last_tick();
    let first = snapshot(&mut state, area);
    tick_at(&mut state, started + Duration::from_millis(100));
    assert_ne!(snapshot(&mut state, area), first);
    tick_at(&mut state, started + Duration::from_secs(2));
    assert!(!is_animating(&state));
    assert!(snapshot(&mut state, area).contains("12 passed"));
    assert!(!mouse(&mut state, &click(retry.x, retry.y), area));
    let title = state.title;
    assert!(mouse(&mut state, &click(title.x, title.y), area));
    assert!(snapshot(&mut state, area).contains("12 passed"));
}

#[test]
fn running_snapshot_is_deterministic_and_resize_clears_stale_targets() {
    let area = Rect::new(1, 2, 68, 15);
    let first = snapshot(&mut sample("running"), area);
    assert_eq!(snapshot(&mut sample("running"), area), first);
    let mut state = sample("retry");
    snapshot(&mut state, area);
    let old = state.retry;
    snapshot(&mut state, Rect::new(1, 2, 18, 1));
    assert!(!mouse(&mut state, &click(old.x, old.y), area));
}
