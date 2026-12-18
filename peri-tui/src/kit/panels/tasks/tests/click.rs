//! 鼠标语义（click as enter）回归：点击任务行 = 选中该行并执行其 Enter 语义。

use super::BgTasksGuard;
use super::CancelGuard;
use super::CancelTarget;
use super::Event;
use super::MouseEventKind;
use super::PanelStackGuard;
use super::SessionGuard;
use super::TEST_WIDTH;
use super::TasksSourcesGuard;
use super::bg_task;
use super::buffer_text;
use super::left_down;
use super::mount_and_act;

use ratatui_kit::crossterm::event::{KeyModifiers, MouseEvent};
use ratatui_kit::prelude::*;
use serial_test::serial;

/// 点击任务行 = 选中该行并执行其 Enter 语义。
#[test]
#[serial]
fn click_on_background_row_selects_and_cancels_it() {
    let _sources = TasksSourcesGuard::empty();
    let _bg = BgTasksGuard::install(vec![bg_task("bg0"), bg_task("bg1"), bg_task("bg2")]);
    let _panels = PanelStackGuard::install();
    let _cancel = CancelGuard::install();
    let _session = SessionGuard::install(Some("s-1"));

    let (buf, rx) = mount_and_act(2, move |frame, panel| {
        if frame == 0 {
            return None;
        }
        // 内容行 0 起：摘要、空行、段标题、bg0、bg1、bg2 → bg1 在内容行 4
        let result = panel.event(left_down(5, 5));
        Some((result, *panel.selected.read()))
    });

    assert_eq!(
        rx.try_recv().ok(),
        Some((EventResult::Consumed, 1)),
        "点击选中被点的那一行"
    );
    assert_eq!(
        CancelGuard::requests(),
        vec![(
            "s-1".to_string(),
            CancelTarget {
                task_id: "bg1".to_string(),
                kind: "shell".to_string(),
            }
        )]
    );
    assert!(buffer_text(&buf).contains("bg1"));
    assert!(
        !PanelStackGuard::panel_is_open(),
        "click as enter：与 Enter 同语义"
    );
}

/// 滚动条列不参与命中。
#[test]
#[serial]
fn click_on_scrollbar_column_does_not_act() {
    let _sources = TasksSourcesGuard::empty();
    let _bg = BgTasksGuard::install(vec![bg_task("bg0"), bg_task("bg1"), bg_task("bg2")]);
    let _panels = PanelStackGuard::install();
    let _cancel = CancelGuard::install();
    let _session = SessionGuard::install(Some("s-1"));

    let (_, rx) = mount_and_act(2, move |frame, panel| {
        if frame == 0 {
            return None;
        }
        let result = panel.event(left_down(5, TEST_WIDTH - 1));
        Some((result, *panel.selected.read()))
    });

    assert_eq!(rx.try_recv().ok(), Some((EventResult::Consumed, 0)));
    assert!(CancelGuard::requests().is_empty(), "滚动条列不得触发取消");
    assert!(PanelStackGuard::panel_is_open(), "滚动条列不得关闭面板");
}

/// 面板内其他左键消费但不动作；非左键忽略。
#[test]
#[serial]
fn click_outside_rows_consumes_without_action() {
    let _sources = TasksSourcesGuard::empty();
    let _bg = BgTasksGuard::install(vec![bg_task("bg0"), bg_task("bg1")]);
    let _panels = PanelStackGuard::install();
    let _cancel = CancelGuard::install();
    let _session = SessionGuard::install(Some("s-1"));

    let (_, rx) = mount_and_act(2, move |frame, panel| {
        if frame == 0 {
            return None;
        }
        // 内容行 0/1 = 摘要与空行，内容行 2 = 段标题
        let header = panel.event(left_down(3, 5));
        let scrolled = panel.event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        }));
        Some((header, scrolled, *panel.selected.read()))
    });

    assert_eq!(
        rx.try_recv().ok(),
        Some((EventResult::Consumed, EventResult::Ignored, 0))
    );
    assert!(CancelGuard::requests().is_empty());
    assert!(PanelStackGuard::panel_is_open(), "非任务行不得关闭面板");
}
