use super::*;
use peri_acp_types::board::{Counts, Message, Task};
use ratatui_kit::ratatui::layout::Rect;
use serial_test::serial;

fn fixture() -> View {
    let task = Task {
        id: "42".into(),
        text: "核验 CLI · README 🌐".into(),
        state: "failed".into(),
        actor: Some("alice".into()),
        needs: vec!["41".into()],
        reason: Some("Missing CLI instructions".into()),
        ..Default::default()
    };
    let mut view = View {
        summary: Some(Summary {
            channel: "work/skills".into(),
            counts: Counts {
                total: 11,
                completed: 4,
                claimed: 4,
                waiting: 2,
                failed: 1,
                ..Default::default()
            },
            tasks: vec![task.clone()],
        }),
        selected: Some(task.id.clone()),
        ..Default::default()
    };
    view.discussion.tasks.push(task.clone());
    view.tasks.tasks.push(task);
    for i in 43..53 {
        view.tasks.tasks.push(Task {
            id: i.to_string(),
            state: "claimed".into(),
            text: "正在执行 · task".into(),
            ..Default::default()
        });
        view.discussion.messages.push(Message {
            id: i.to_string(),
            actor: "alice".into(),
            text: "Review".into(),
            ..Default::default()
        });
    }
    view
}

fn draw(view: &View, width: usize, height: usize) -> render::Frame {
    let frame = render::frame(
        view,
        width,
        height,
        peri_theme::builtin::dark_theme().semantic,
    );
    assert!(frame.lines.len() <= height);
    assert!(frame.lines.iter().all(|line| line.width() <= width));
    frame
}

#[test]
#[serial]
fn whole_header_toggles_and_issue_opens_only_the_correct_thread() {
    crate::i18n::init(Some("zh-CN"));
    let mut view = fixture();
    assert_eq!(height(&view, 8, 2), 1);
    assert_eq!(height(&view, 30, 18), 2);
    for width in [40, 78, 106, 174] {
        let frame = draw(&view, width, 2);
        assert!(frame.lines[0].to_string().contains("Board"));
        for x in 0..width {
            assert_eq!(frame.targets.click(x, 0), Some(Action::Toggle));
            assert_eq!(frame.targets.click(x, 1), Some(Action::Jump("42".into())));
        }
        assert_eq!(frame.targets.click(width, 0), None);
        assert!(view.change(frame.targets.click(width / 2, 0).unwrap()));
        let expanded = draw(&view, width, 14);
        assert!(expanded.lines[0].to_string().contains("▾ Board"));
        for x in 0..width {
            assert_eq!(expanded.targets.click(x, 0), Some(Action::Toggle));
        }
        assert!(view.change(Action::Toggle));
    }
    let frame = draw(&view, 106, 2);
    assert!(view.change(frame.targets.click(20, 1).unwrap()));
    assert!(view.expanded);
    assert_eq!(view.tab, Tab::Discussion);
    assert_eq!(view.selected.as_deref(), Some("42"));
}

#[test]
#[serial]
fn centered_pointer_hit_boxes_and_independent_scroll_regions() {
    crate::i18n::init(Some("en"));
    let mut view = fixture();
    view.change(Action::Toggle);
    let rect = Rect::new(37, 8, 106, 14);
    assert_eq!(panel::relative(rect, 36, 8), None);
    assert_eq!(panel::relative(rect, 143, 8), None);
    assert_eq!(panel::relative(rect, 37, 22), None);
    assert_eq!(panel::relative(rect, 142, 21), Some((105, 13)));
    let frame = draw(&view, 106, 14);
    let hit = |y| {
        (0..106)
            .filter_map(|x| frame.targets.click(x, y))
            .collect::<Vec<_>>()
    };
    assert!(hit(3).contains(&Action::Select("42".into())));
    assert!(hit(3).contains(&Action::Jump("41".into())));
    assert!(hit(13).contains(&Action::Reply("42".into())));
    for tab in [Tab::Tasks, Tab::Discussion, Tab::Members, Tab::Inbox] {
        assert!(hit(1).contains(&Action::Tab(tab)));
    }
    frame.targets.scroll(&mut view, 3, true);
    assert_eq!((view.page.offset, view.thread.offset), (2, 0));
    frame.targets.scroll(&mut view, 12, true);
    assert_eq!((view.page.offset, view.thread.offset), (2, 2));
    frame.targets.scroll(&mut view, 0, false);
    assert_eq!((view.page.offset, view.thread.offset), (2, 2));
    assert_eq!(view.selected.as_deref(), Some("42"));
}

#[test]
#[serial]
fn reply_hint_explains_direct_addressing_without_editing_the_draft() {
    crate::i18n::init(Some("en"));
    let mut view = fixture();
    view.change(Action::Toggle);
    view.change(Action::Reply("42".into()));
    let frame = draw(&view, 106, 14);
    assert!(frame.lines.iter().any(|l| l.to_string().contains("@name")));
    assert_eq!(view.reply.as_ref().unwrap().text, "");
}

#[test]
fn navigation_preserves_identity_and_never_retargets_a_reply() {
    let mut view = fixture();
    view.change(Action::Toggle);
    view.change(Action::Reply("42".into()));
    view.edit(Some("修复了 e\u{301}"));
    view.edit(None);
    assert_eq!(view.reply.as_ref().unwrap().text, "修复了 ");
    let before = view.reply.clone();
    assert!(!view.change(Action::Select("43".into())));
    view.change(Action::Toggle);
    assert!(!view.editing);
    view.change(Action::Toggle);
    view.change(Action::Reply("42".into()));
    assert_eq!(view.reply, before);
    view.change(Action::Dismiss);
    assert!(view.reply.is_none());
    view.change(Action::Filter);
    assert_eq!(STATES[view.filter], "failed");
    assert!(view.selected.is_none());
    view.page.next = "opaque-next".into();
    assert!(view.change(Action::Next(true)));
    assert_eq!(view.page.cursor, "opaque-next");
    assert!(view.change(Action::Next(false)));
    assert!(view.page.cursor.is_empty());
    assert!(!view.change(Action::Next(false)));
}

#[test]
#[serial]
fn mounted_board_resizes_without_consuming_the_composer() {
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    let original = BOARD.state().read().clone();
    struct Restore(View);
    impl Drop for Restore {
        fn drop(&mut self) {
            *BOARD.state().write() = self.0.clone();
        }
    }
    let _restore = Restore(original);
    for (columns, term, available, expanded) in [
        (40, 8, 2, false),
        (40, 8, 2, true),
        (106, 32, 22, false),
        (106, 32, 22, true),
    ] {
        let view = View {
            expanded,
            ..fixture()
        };
        let rows = height(&view, term, available);
        *BOARD.state().write() = view;
        let buffer = ratatui_kit::test_util::render_frames(
            ratatui_kit::element!(BoardPanel(rows: rows, columns: columns)),
            columns,
            rows,
            3,
        );
        let text: String = (0..columns).map(|x| buffer[(x, 0)].symbol()).collect();
        assert!(
            text.contains(if expanded { "▾ Board" } else { "▸ Board" }),
            "{text:?}"
        );
    }
}

#[test]
fn returning_from_other_tabs_restores_filtered_page_and_task() {
    let mut view = fixture();
    view.filter = 1;
    view.page.cursor = "cursor-A".into();
    view.page.offset = 3;
    view.change(Action::Jump("41".into()));
    assert_eq!(view.selected.as_deref(), Some("41"));
    view.change(Action::Tab(Tab::Members));
    assert_eq!(view.current_page(), &Page::default());
    view.change(Action::Tab(Tab::Inbox));
    view.current_page_mut().next = "inbox-next".into();
    assert!(view.change(Action::Next(true)));
    view.change(Action::Tab(Tab::Tasks));
    assert_eq!(view.current_page().cursor, "cursor-A");
    assert_eq!(view.current_page().offset, 3);
    assert_eq!(view.selected.as_deref(), Some("42"));
    assert_eq!(STATES[view.filter], "failed");
    view.change(Action::Tab(Tab::Inbox));
    assert_eq!(view.current_page().cursor, "inbox-next");
}

#[test]
fn display_timestamps_use_local_time_and_ignore_invalid_input() {
    let utc = render::local_time("2026-12-17T02:45:00Z");
    assert!(utc.is_some());
    assert_eq!(utc, render::local_time("2026-12-17T10:45:00+08:00"));
    assert_eq!(utc, render::local_time("2026-12-16T18:45:00-08:00"));
    assert_eq!(render::local_time("not a time"), None);
}
