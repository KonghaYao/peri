use super::*;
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
            global: false,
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
    view.tasks.tasks.push(task);
    for i in 43..53 {
        view.tasks.tasks.push(Task {
            id: i.to_string(),
            state: "claimed".into(),
            text: "正在执行 · task".into(),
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
fn whole_header_toggles_and_issue_opens_task() {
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
    assert_eq!(view.tab, Tab::Tasks);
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
    assert!(hit(13).contains(&Action::More));
    let tab_hits = hit(1)
        .into_iter()
        .filter(|action| matches!(action, Action::Tab(_)))
        .collect::<Vec<_>>();
    assert!(!tab_hits.is_empty());
    assert!(
        tab_hits
            .iter()
            .all(|action| *action == Action::Tab(Tab::Tasks))
    );
    assert!(
        frame.lines[1]
            .to_string()
            .split_whitespace()
            .all(|word| !matches!(word, "Activity" | "Thread" | "Inbox"))
    );
    frame.targets.scroll(&mut view, 3, true);
    assert_eq!((view.page.offset, view.detail_page.offset), (2, 0));
    frame.targets.scroll(&mut view, 12, true);
    assert_eq!((view.page.offset, view.detail_page.offset), (2, 2));
    frame.targets.scroll(&mut view, 0, false);
    assert_eq!((view.page.offset, view.detail_page.offset), (2, 2));
    assert_eq!(view.selected.as_deref(), Some("42"));
}

#[test]
#[serial]
fn task_header_click_sorts_without_top_right_sort_control() {
    crate::i18n::init(Some("zh-CN"));
    let mut view = fixture();
    view.change(Action::Toggle);
    let frame = draw(&view, 106, 14);
    let tabs = frame.lines[1].to_string();
    assert!(tabs.contains("任务"));
    assert!(!tabs.contains("活动"));
    assert!(!tabs.contains("讨论"));
    assert!(!tabs.contains("收件箱"));
    assert!(tabs.contains("待处理"));
    assert!(!tabs.contains("按状态排序"));
    assert!(!tabs.contains("按编号排序"));
    assert!(frame.lines[2].to_string().contains("状态 ▾"));
    assert!(frame.lines[2].to_string().contains("编号 ↕"));
    assert_eq!(
        frame.targets.click(2, 2),
        Some(Action::Sort(TaskSort::State))
    );
    assert_eq!(frame.targets.click(12, 2), Some(Action::Sort(TaskSort::Id)));
    assert_eq!(frame.targets.click(25, 2), None);
    assert!(view.change(Action::Sort(TaskSort::Id)));
    assert_eq!(view.sort, TaskSort::Id);
    assert_eq!(view.selected.as_deref(), Some("42"));
    assert!(view.page.cursor.is_empty());
    assert!(!view.change(Action::Sort(TaskSort::Id)));
    assert!(view.change(Action::Sort(TaskSort::State)));
}

#[test]
#[serial]
fn single_row_detail_viewport_scrolls_one_row_at_a_time() {
    crate::i18n::init(Some("en"));
    let mut view = fixture();
    view.change(Action::Toggle);
    let frame = draw(&view, 40, 8);
    // 40x8 leaves one body row for the detail pane (line 6).
    let mut offsets = Vec::new();
    for _ in 0..4 {
        frame.targets.scroll(&mut view, 6, true);
        offsets.push(view.detail_page.offset);
    }
    assert_eq!(offsets, vec![1, 2, 3, 3]);
    assert_eq!(view.page.offset, 0);
    let mut up = Vec::new();
    for _ in 0..4 {
        frame.targets.scroll(&mut view, 6, false);
        up.push(view.detail_page.offset);
    }
    assert_eq!(up, vec![2, 1, 0, 0]);
}

#[test]
#[serial]
fn task_detail_renders_without_removed_surfaces() {
    crate::i18n::init(Some("zh-CN"));
    let mut view = fixture();
    view.change(Action::Toggle);
    let frame = draw(&view, 106, 18);
    let text = frame
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    for removed in ["活动", "讨论", "收件箱", "结果与证据", "✉"] {
        assert!(!text.contains(removed), "{removed}: {text}");
    }
    assert!(text.contains("任务详情"), "{text}");
    assert!(text.contains("核验 CLI · README 🌐"), "{text}");
    assert!(text.contains("Missing CLI instructions"), "{text}");
}

#[test]
#[serial]
fn task_detail_is_rendered_without_reply_controls() {
    crate::i18n::init(Some("en"));
    let mut view = fixture();
    view.change(Action::Toggle);
    let frame = draw(&view, 106, 18);
    let tabs = frame.lines[1].to_string();
    assert!(tabs.contains("Tasks"));
    for removed in ["Activity", "Thread", "Inbox"] {
        assert!(!tabs.contains(removed), "{tabs}");
    }
    let footer = frame.lines[17].to_string();
    assert!(!footer.contains("Reply"));
    assert!(!footer.contains("Full thread"));
    assert!(!footer.contains("Evidence"));
    assert!(footer.contains("More"));
}

#[test]
#[serial]
fn task_detail_summarizes_long_bodies_into_single_lines() {
    crate::i18n::init(Some("zh-CN"));
    let mut view = fixture();
    let task = &mut view.tasks.tasks[0];
    task.created_at = Some("2026-12-17T09:48:00+08:00".into());
    task.text = format!("长任务说明起点{}终点标记", "很长说明".repeat(60));
    task.reason = Some(format!("阻塞原因起点{}原因终点", "阻塞原因".repeat(60)));
    task.result = Some(format!("结果起点{}结果终点", "结果内容".repeat(60)));
    view.change(Action::Toggle);
    let frame = draw(&view, 100, 24);
    let lines: Vec<String> = frame.lines.iter().map(ToString::to_string).collect();
    let text = lines.join("\n");
    let time = render::local_time("2026-12-17T09:48:00+08:00").unwrap();
    assert!(
        lines
            .iter()
            .any(|line| line.contains(&time) && line.contains("失败") && line.contains("alice")),
        "{lines:#?}"
    );
    let detail = lines
        .iter()
        .position(|line| line.contains("任务详情"))
        .map(|title| &lines[title + 1..])
        .unwrap_or_else(|| panic!("{lines:#?}"));
    for (needle, tail) in [
        ("长任务说明起点", "终点标记"),
        ("阻塞原因起点", "原因终点"),
        ("结果起点", "结果终点"),
    ] {
        let matches: Vec<_> = detail.iter().filter(|line| line.contains(needle)).collect();
        assert_eq!(matches.len(), 1, "{needle}: {lines:#?}");
        assert!(matches[0].trim_end().ends_with('…'), "{needle}: {lines:#?}");
        assert!(!text.contains(tail), "{tail}: {lines:#?}");
    }
}

#[test]
#[serial]
fn task_detail_title_is_separated_and_collapsed_bar_has_no_blank_rows() {
    crate::i18n::init(Some("zh-CN"));
    let mut view = fixture();
    let collapsed = draw(&view, 106, 2);
    assert_eq!(collapsed.lines.len(), 2);
    assert!(
        collapsed
            .lines
            .iter()
            .all(|line| !line.to_string().trim().is_empty())
    );
    view.change(Action::Toggle);
    let frame = draw(&view, 106, 18);
    let lines: Vec<String> = frame.lines.iter().map(ToString::to_string).collect();
    let title = lines
        .iter()
        .position(|line| line.contains("任务详情"))
        .unwrap_or_else(|| panic!("{lines:#?}"));
    assert!(title >= 2, "{lines:#?}");
    assert!(lines[title - 1].trim().is_empty(), "{lines:#?}");
    assert!(lines[title - 2].contains('#'), "{lines:#?}");
    assert_eq!(
        lines.iter().filter(|line| line.trim().is_empty()).count(),
        1,
        "{lines:#?}"
    );
    view.selected = None;
    let plain = draw(&view, 106, 18);
    let plain: Vec<String> = plain.lines.iter().map(ToString::to_string).collect();
    assert!(
        plain.iter().all(|line| !line.contains("任务详情")),
        "{plain:#?}"
    );
    assert!(
        plain.iter().all(|line| !line.trim().is_empty()),
        "{plain:#?}"
    );
}

#[test]
fn navigation_preserves_identity_and_selection() {
    let mut view = fixture();
    view.change(Action::Toggle);
    assert!(view.expanded);
    view.change(Action::Select("43".into()));
    assert_eq!(view.selected.as_deref(), Some("43"));
    view.change(Action::Toggle);
    assert!(!view.expanded);
    assert_eq!(view.selected.as_deref(), Some("43"));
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
fn jump_focuses_task_in_tasks_tab() {
    let mut view = fixture();
    view.filter = 1;
    view.page.cursor = "cursor-A".into();
    view.change(Action::Jump("41".into()));
    assert!(view.expanded);
    assert_eq!(view.tab, Tab::Tasks);
    assert_eq!(view.filter, 1);
    assert_eq!(view.page.cursor, "cursor-A");
    assert_eq!(view.selected.as_deref(), Some("41"));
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
fn returning_from_history_restores_filtered_page_and_task() {
    let mut view = fixture();
    view.filter = 1;
    view.selected = Some("44".into());
    view.page.cursor = "cursor-A".into();
    view.page.offset = 3;
    view.change(Action::Tab(Tab::History));
    assert_eq!(view.current_page(), &Page::default());
    view.current_page_mut().next = "history-next".into();
    assert!(view.change(Action::Next(true)));
    assert_eq!(view.current_page().cursor, "history-next");
    view.change(Action::Tab(Tab::Tasks));
    assert_eq!(view.current_page().cursor, "cursor-A");
    assert_eq!(view.current_page().offset, 3);
    assert_eq!(view.selected.as_deref(), Some("44"));
    assert_eq!(STATES[view.filter], "failed");
    view.change(Action::Tab(Tab::History));
    assert_eq!(view.current_page(), &Page::default());
}

#[test]
#[serial]
fn collapsed_header_shows_blocked_and_claimed_with_expanded_colors() {
    crate::i18n::init(Some("zh-CN"));
    let mut view = fixture();
    view.summary.as_mut().unwrap().counts.blocked = 1;
    let sem = peri_theme::builtin::dark_theme().semantic;
    let frame = draw(&view, 106, 2);
    let header = &frame.lines[0];
    let text = header.to_string();
    let blocked = text.find("1 阻塞").unwrap_or_else(|| panic!("{text}"));
    let claimed = text.find("4 进行中").unwrap_or_else(|| panic!("{text}"));
    assert!(blocked < claimed, "{text}");
    for (needle, color) in [("阻塞", sem.status.warning), ("进行中", sem.accent)] {
        let span = header
            .spans
            .iter()
            .find(|span| span.content.contains(needle))
            .unwrap_or_else(|| panic!("missing {needle}: {text}"));
        assert_eq!(span.style.fg, Some(color), "{needle}: {text}");
    }
}

#[test]
#[serial]
fn collapsed_header_keeps_blocked_and_claimed_visible_when_narrow() {
    crate::i18n::init(Some("zh-CN"));
    let mut view = fixture();
    view.summary.as_mut().unwrap().counts.blocked = 1;
    let text = draw(&view, 40, 2).lines[0].to_string();
    assert!(text.contains("1 阻塞"), "{text}");
    assert!(text.contains("4 进行中"), "{text}");

    crate::i18n::init(Some("en"));
    let sem = peri_theme::builtin::dark_theme().semantic;
    let frame = draw(&view, 40, 2);
    let header = &frame.lines[0];
    let text = header.to_string();
    assert!(text.contains("! 1"), "{text}");
    assert!(text.contains("◐ 4"), "{text}");
    for (needle, color) in [("!", sem.status.warning), ("◐", sem.accent)] {
        let span = header
            .spans
            .iter()
            .find(|span| span.content.contains(needle))
            .unwrap_or_else(|| panic!("missing {needle}: {text}"));
        assert_eq!(span.style.fg, Some(color), "{needle}: {text}");
    }
}

#[test]
#[serial]
fn collapsed_header_hides_zero_blocked_and_claimed_counts() {
    crate::i18n::init(Some("zh-CN"));
    let mut view = fixture();
    view.summary.as_mut().unwrap().counts = Counts {
        total: 5,
        completed: 5,
        ..Default::default()
    };
    let text = draw(&view, 106, 2).lines[0].to_string();
    assert!(!text.contains("阻塞"), "{text}");
    assert!(!text.contains("进行中"), "{text}");
    assert!(text.contains("5 已完成"), "{text}");
}

#[test]
#[serial]
fn expanded_header_keeps_existing_count_order() {
    crate::i18n::init(Some("zh-CN"));
    let mut view = fixture();
    view.change(Action::Toggle);
    let text = draw(&view, 106, 14).lines[0].to_string();
    assert!(
        text.contains(" · 4 已完成 · 4 进行中 · 2 等待 · 1 失败"),
        "{text}"
    );
}

fn exception_task(id: &str, state: &str, text: &str, reason: Option<&str>) -> Task {
    Task {
        id: id.into(),
        text: text.into(),
        state: state.into(),
        reason: reason.map(str::to_owned),
        ..Default::default()
    }
}

#[test]
#[serial]
fn collapsed_lists_ordered_exception_rows_with_expanded_style() {
    crate::i18n::init(Some("zh-CN"));
    let mut view = fixture();
    view.summary.as_mut().unwrap().tasks = vec![
        exception_task("51", "claimed", "进行中 A", None),
        exception_task("53", "ready", "可领取任务", None),
        exception_task("54", "blocked", "阻塞 A", Some("等待输入")),
        exception_task("55", "failed", "失败 A", Some("Missing CLI")),
        exception_task("56", "waiting", "等待任务", None),
        exception_task("57", "completed", "完成任务", None),
        exception_task("58", "canceled", "取消任务", None),
        exception_task("59", "blocked", "阻塞 B", Some("等待权限")),
        exception_task("60", "claimed", "进行中 B", None),
    ];
    let sem = peri_theme::builtin::dark_theme().semantic;
    let expected = [
        ("55", "×", "失败", "失败 A", sem.status.error),
        ("54", "!", "阻塞", "阻塞 A", sem.status.warning),
        ("59", "!", "阻塞", "阻塞 B", sem.status.warning),
        ("51", "◐", "进行中", "进行中 A", sem.accent),
        ("60", "◐", "进行中", "进行中 B", sem.accent),
    ];
    assert_eq!(height(&view, 30, 18), 6);
    let frame = draw(&view, 106, 6);
    assert_eq!(frame.lines.len(), 1 + expected.len());
    assert!(
        frame
            .lines
            .iter()
            .all(|line| !line.to_string().trim().is_empty())
    );
    let text = frame
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    for hidden in [
        "53",
        "56",
        "57",
        "58",
        "可领取任务",
        "等待任务",
        "完成任务",
        "取消任务",
    ] {
        assert!(!text.contains(hidden), "{hidden}: {text}");
    }
    for (line, (id, icon, label, title, color)) in frame.lines[1..].iter().zip(expected) {
        let row = line.to_string();
        assert!(row.contains(&format!("#{id}")), "{row}");
        let label_span = line
            .spans
            .iter()
            .find(|span| span.content.contains(icon))
            .unwrap_or_else(|| panic!("missing icon {icon}: {row}"));
        assert_eq!(label_span.style.fg, Some(color), "{id}: {row}");
        if label == "进行中" {
            assert!(!label_span.content.contains(label), "{id}: {row}");
        } else {
            assert!(label_span.content.contains(label), "{id}: {row}");
        }
        let id_span = line
            .spans
            .iter()
            .find(|span| span.content.contains(&format!("#{id}")))
            .unwrap();
        assert_eq!(id_span.style.fg, Some(color), "{id}: {row}");
        let title_span = line
            .spans
            .iter()
            .find(|span| span.content.contains(title))
            .unwrap_or_else(|| panic!("missing title {title}: {row}"));
        assert_eq!(title_span.style.fg, Some(sem.text.primary), "{id}: {row}");
        assert!(!row.contains("查看任务"), "{row}");
    }
    assert!(frame.lines[1].to_string().contains("Missing CLI"));
    assert!(frame.lines[2].to_string().contains("等待输入"));

    let narrow = draw(&view, 40, 6);
    assert_eq!(narrow.lines.len(), 6);
    for (line, (id, icon, _, _, color)) in narrow.lines[1..].iter().zip(expected) {
        let row = line.to_string();
        assert!(
            row.contains(icon) && row.contains(&format!("#{id}")),
            "{row}"
        );
        let span = line
            .spans
            .iter()
            .find(|span| span.content.contains(icon))
            .unwrap();
        assert_eq!(span.style.fg, Some(color), "{id}: {row}");
    }

    let mut expanded = view.clone();
    expanded.selected = None;
    expanded.expanded = true;
    expanded.tasks.tasks = view.summary.as_ref().unwrap().tasks.clone();
    let expanded = draw(&expanded, 106, 18);
    for (id, icon, label, title, color) in expected {
        let line = expanded
            .lines
            .iter()
            .find(|line| line.to_string().contains(&format!("#{id}")))
            .unwrap_or_else(|| panic!("missing expanded row #{id}"));
        let row = line.to_string();
        let label_span = line
            .spans
            .iter()
            .find(|span| span.content.contains(icon))
            .unwrap_or_else(|| panic!("missing expanded icon {icon}: {row}"));
        assert_eq!(label_span.style.fg, Some(color), "{id}: {row}");
        assert!(label_span.content.contains(label), "{id}: {row}");
        let id_span = line
            .spans
            .iter()
            .find(|span| span.content.contains(&format!("#{id}")))
            .unwrap();
        assert_eq!(id_span.style.fg, Some(color), "{id}: {row}");
        let title_span = line
            .spans
            .iter()
            .find(|span| span.content.contains(title))
            .unwrap_or_else(|| panic!("missing expanded title {title}: {row}"));
        assert_eq!(title_span.style.fg, Some(sem.text.primary), "{id}: {row}");
    }
}

#[test]
#[serial]
fn collapsed_row_omits_tool_and_attempt_but_keeps_worker_id_and_elapsed() {
    crate::i18n::init(Some("zh-CN"));
    let mut view = fixture();
    let mut running = exception_task("192", "claimed", "Independent review of the G…", None);
    running.epoch = 1;
    running.worker = Some(peri_acp_types::board::Worker {
        agent_id: "11626180469".into(),
        attempt: 1,
        active: true,
        elapsed_ms: 61_000,
        activity: Some("Bash".into()),
        ..Default::default()
    });
    view.summary.as_mut().unwrap().tasks = vec![
        running,
        exception_task("54", "blocked", "阻塞任务", Some("等待输入")),
        exception_task("55", "failed", "失败任务", Some("Missing CLI")),
    ];
    let frame = draw(&view, 106, 4);
    let lines: Vec<String> = frame.lines.iter().map(ToString::to_string).collect();
    let row = lines
        .iter()
        .find(|line| line.contains("#192"))
        .unwrap_or_else(|| panic!("missing row #192: {lines:#?}"));
    assert!(row.contains("◐ #192"), "{row}");
    assert!(row.contains("Independent review"), "{row}");
    assert!(!row.contains("进行中"), "{row}");
    assert!(!row.contains("查看任务"), "{row}");
    assert!(!row.contains('›'), "{row}");
    assert!(!row.contains("11626180469"), "{row}");
    assert!(!row.contains("Bash"), "{row}");
    assert!(!row.contains("尝试"), "{row}");
    assert!(row.contains("…6180469 · 01:01"), "{row}");
    assert!(row.trim_end().ends_with("01:01"), "{row}");
    assert!(
        lines
            .iter()
            .any(|line| line.contains("× 失败") && line.contains("失败任务")),
        "{lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("! 阻塞") && line.contains("阻塞任务")),
        "{lines:#?}"
    );
    assert!(
        lines.iter().all(|line| !line.contains("查看任务")),
        "{lines:#?}"
    );
}

#[test]
#[serial]
fn expanded_task_table_and_detail_omit_tool_and_attempt_but_keep_live_progress() {
    crate::i18n::init(Some("zh-CN"));
    let mut running = exception_task("192", "claimed", "Independent review", None);
    running.epoch = 1;
    running.worker = Some(peri_acp_types::board::Worker {
        agent_id: "11626180469".into(),
        attempt: 1,
        active: true,
        elapsed_ms: 61_000,
        activity: Some("Bash".into()),
        ..Default::default()
    });
    let mut view = fixture();
    view.expanded = true;
    view.tab = Tab::Tasks;
    view.selected = Some("192".into());
    view.tasks.tasks = vec![running];
    let frame = draw(&view, 106, 18);
    let lines: Vec<String> = frame.lines.iter().map(ToString::to_string).collect();
    let table = lines
        .iter()
        .find(|line| line.contains("#192") && line.contains("Independent review"))
        .unwrap_or_else(|| panic!("missing #192 table row: {lines:#?}"));
    assert!(table.contains("进行中"), "{table}");
    assert!(table.contains("01:01"), "{table}");
    assert!(!table.contains("Bash"), "{table}");
    assert!(!table.contains("尝试"), "{table}");
    assert!(!table.contains("×1"), "{table}");
    let detail = lines
        .iter()
        .position(|line| line.contains("任务详情"))
        .map(|title| lines[title + 1..].join("\n"))
        .unwrap_or_else(|| panic!("missing task detail: {lines:#?}"));
    assert!(detail.contains("…6180469 · 01:01"), "{detail}");
    assert!(detail.contains("Agent 11626180469"), "{detail}");
    assert!(!detail.contains("Bash"), "{detail}");
    assert!(!detail.contains("尝试"), "{detail}");
}

#[test]
#[serial]
fn collapsed_height_is_bounded_and_short_or_empty_boards_keep_header_only() {
    crate::i18n::init(Some("zh-CN"));
    let mut view = fixture();
    view.summary.as_mut().unwrap().tasks = (0..20)
        .map(|i| {
            exception_task(
                &format!("{}", 100 + i),
                if i % 2 == 0 { "claimed" } else { "blocked" },
                "任务",
                None,
            )
        })
        .collect();
    assert_eq!(height(&view, 8, 2), 1);
    assert_eq!(height(&view, 13, 10), 1);
    assert_eq!(height(&view, 14, 20), 1 + SUMMARY_TASK_LIMIT as u16);
    assert_eq!(height(&view, 14, 3), 3);
    assert_eq!(height(&view, 14, 0), 0);
    let frame = draw(&view, 40, 14);
    assert_eq!(frame.lines.len(), 1 + SUMMARY_TASK_LIMIT);
    assert!(frame.lines[1].to_string().contains("#101"));
    assert!(frame.lines[6].to_string().contains("#111"));
    let all = frame
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!all.contains("#100"), "{all}");
    let short = draw(&view, 40, height(&view, 8, 2) as usize);
    assert_eq!(short.lines.len(), 1);
    assert!(short.lines[0].to_string().contains("▸ Board"));
    assert!(short.targets.click(0, 1).is_none());

    view.summary.as_mut().unwrap().tasks = vec![
        exception_task("1", "ready", "ready", None),
        exception_task("2", "waiting", "waiting", None),
        exception_task("3", "completed", "completed", None),
        exception_task("4", "canceled", "canceled", None),
    ];
    assert_eq!(height(&view, 40, 24), 1);
    let finished = draw(&view, 106, 1);
    assert_eq!(finished.lines.len(), 1);
    assert!(!finished.lines[0].to_string().contains('└'));
    view.summary = None;
    assert_eq!(height(&view, 40, 24), 1);
    assert_eq!(draw(&view, 106, 4).lines.len(), 1);
}

#[test]
#[serial]
fn collapsed_exception_rows_click_only_jumps_and_toggles() {
    crate::i18n::init(Some("zh-CN"));
    let mut view = fixture();
    let mut failed = exception_task("55", "failed", "失败", Some("原因"));
    failed.needs = vec!["41".into()];
    view.summary.as_mut().unwrap().tasks = vec![
        exception_task("51", "claimed", "进行中", None),
        exception_task("54", "blocked", "阻塞", Some("等待")),
        failed,
    ];
    assert_eq!(height(&view, 30, 18), 4);
    let frame = draw(&view, 106, 4);
    for x in 0..106 {
        assert_eq!(frame.targets.click(x, 0), Some(Action::Toggle));
    }
    for (y, id) in [(1, "55"), (2, "54"), (3, "51")] {
        for x in 0..106 {
            assert_eq!(
                frame.targets.click(x, y),
                Some(Action::Jump(id.into())),
                "x={x} y={y}"
            );
        }
    }
    assert!(view.change(frame.targets.click(50, 3).unwrap()));
    assert!(view.expanded);
    assert_eq!(view.selected.as_deref(), Some("51"));
    assert_eq!(view.tab, Tab::Tasks);
    assert!(view.change(Action::Toggle));
    assert!(!view.expanded);
    assert_eq!(height(&view, 30, 18), 4);
    let frame = draw(&view, 106, 4);
    assert_eq!(frame.lines.len(), 4);
    assert_eq!(frame.targets.click(100, 2), Some(Action::Jump("54".into())));
}

#[test]
#[serial]
fn header_count_colors_derive_from_state_marker_map() {
    crate::i18n::init(Some("zh-CN"));
    let mut view = fixture();
    let summary = view.summary.as_mut().unwrap();
    summary.channel.clear();
    summary.counts = Counts {
        total: 20,
        completed: 2,
        claimed: 3,
        waiting: 4,
        ready: 5,
        blocked: 1,
        failed: 1,
        canceled: 4,
    };
    let sem = peri_theme::builtin::dark_theme().semantic;
    let expected = [
        ("2 已完成", sem.text.muted),
        ("3 进行中", sem.accent),
        ("4 等待", sem.text.secondary),
        ("5 可领取", sem.status.success),
        ("1 阻塞", sem.status.warning),
        ("1 失败", sem.status.error),
        ("4 已取消", sem.text.dim),
    ];
    for expanded in [false, true] {
        view.expanded = expanded;
        let frame = draw(&view, 160, 14);
        let header = &frame.lines[0];
        let text = header.to_string();
        for (needle, color) in expected {
            let span = header
                .spans
                .iter()
                .find(|span| span.content.contains(needle))
                .unwrap_or_else(|| panic!("missing {needle}: {text}"));
            assert_eq!(span.style.fg, Some(color), "{needle}: {text}");
        }
    }
}

#[test]
#[serial]
fn mounted_collapsed_board_renders_bounded_exception_rows() {
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("zh-CN"));
    let original = BOARD.state().read().clone();
    struct Restore(View);
    impl Drop for Restore {
        fn drop(&mut self) {
            *BOARD.state().write() = self.0.clone();
        }
    }
    let _restore = Restore(original);
    let mut view = fixture();
    view.summary.as_mut().unwrap().tasks = vec![
        exception_task("51", "claimed", "进行中任务", None),
        exception_task("52", "claimed", "进行中任务二", None),
        exception_task("54", "blocked", "阻塞任务", Some("等待")),
        exception_task("55", "failed", "失败任务", Some("原因")),
    ];
    let rows = height(&view, 30, 30);
    assert_eq!(rows, 5);
    *BOARD.state().write() = view.clone();
    let buffer = ratatui_kit::test_util::render_frames(
        ratatui_kit::element!(BoardPanel(rows: rows, columns: 106u16)),
        106,
        rows,
        3,
    );
    let screen: Vec<String> = (0..rows)
        .map(|y| {
            (0..106u16)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .replace(' ', "")
        })
        .collect();
    assert!(screen[0].contains("▸Board"), "{screen:#?}");
    assert!(
        screen[1].contains("×失败#55失败任务") && screen[1].contains("原因"),
        "{screen:#?}"
    );
    assert!(
        screen[2].contains("!阻塞#54阻塞任务") && screen[2].contains("等待"),
        "{screen:#?}"
    );
    assert!(screen[3].contains("◐#51进行中任务"), "{screen:#?}");
    assert!(screen[4].contains("◐#52进行中任务二"), "{screen:#?}");
    assert!(
        screen.iter().all(|line| !line.contains("查看任务")),
        "{screen:#?}"
    );
    assert!(
        screen.iter().all(|line| !line.trim().is_empty()),
        "{screen:#?}"
    );
    let narrow_rows = height(&view, 8, 2);
    assert_eq!(narrow_rows, 1);
    *BOARD.state().write() = view;
    let narrow = ratatui_kit::test_util::render_frames(
        ratatui_kit::element!(BoardPanel(rows: narrow_rows, columns: 40u16)),
        40,
        narrow_rows,
        3,
    );
    let line: String = (0..40u16)
        .map(|x| narrow[(x, 0)].symbol())
        .collect::<String>()
        .replace(' ', "");
    assert!(line.contains("▸Board"), "{line:?}");
    assert!(!line.contains("失败"), "{line:?}");
}

#[test]
fn display_timestamps_use_local_time_and_ignore_invalid_input() {
    let utc = render::local_time("2026-12-17T02:45:00Z");
    assert!(utc.is_some());
    assert_eq!(utc, render::local_time("2026-12-17T10:45:00+08:00"));
    assert_eq!(utc, render::local_time("2026-12-16T18:45:00-08:00"));
    assert_eq!(render::local_time("not a time"), None);
}

#[test]
#[serial]
fn removed_board_surfaces_are_not_rendered_or_navigable() {
    for (locale, removed) in [
        ("zh-CN", ["活动", "讨论", "收件箱", "结果与证据"]),
        ("en", ["Activity", "Thread", "Inbox", "Evidence"]),
    ] {
        crate::i18n::init(Some(locale));
        let mut view = fixture();
        let collapsed = draw(&view, 106, 2);
        let collapsed_text = collapsed.lines[0].to_string();
        for label in removed {
            assert!(
                !collapsed_text.contains(label),
                "{locale}: {label}: {collapsed_text}"
            );
        }
        assert!(!collapsed_text.contains('✉'), "{locale}: {collapsed_text}");
        view.change(Action::Toggle);
        for width in [40, 60, 80, 106] {
            let frame = draw(&view, width, 18);
            let text = frame
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            for label in removed {
                assert!(!text.contains(label), "{locale} w={width}: {label}: {text}");
            }
            assert!(!text.contains('✉'), "{locale} w={width}: {text}");
            let tab_hits = (0..width)
                .filter_map(|x| frame.targets.click(x, 1))
                .filter(|action| matches!(action, Action::Tab(_)))
                .collect::<Vec<_>>();
            assert!(
                !tab_hits.is_empty()
                    && tab_hits
                        .iter()
                        .all(|action| *action == Action::Tab(Tab::Tasks)),
                "{locale} w={width}: {tab_hits:?}"
            );
        }
    }
}

#[test]
#[serial]
fn history_scroll_is_bounded_for_dense_line_breaks_and_clamps_after_resize() {
    crate::i18n::init(Some("en"));
    let mut view = fixture();
    view.change(Action::Toggle);
    view.change(Action::Tab(Tab::History));
    view.history.messages.push(peri_acp_types::board::Message {
        actor: "runner".into(),
        text: format!("🌐\n{}tail", "\n".repeat(9990)),
        ..Default::default()
    });
    for width in [1, 2, 12, 52] {
        view.history_page.offset = 0;
        let first = draw(&view, width, 10);
        first.targets.scroll(&mut view, 2, true);
        assert_eq!(view.history_page.offset, 2);
    }
    view.history.messages[0].text = "start\n🌐\ntail".into();
    view.history_page.offset = 9990;
    let resized = draw(&view, 60, 10);
    assert!(resized.lines.iter().any(|l| l.to_string().contains("tail")));
    resized.targets.scroll(&mut view, 2, false);
    assert_eq!(view.history_page.offset, 0);
}

#[path = "observation_test.rs"]
mod observation;
