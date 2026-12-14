//! Coordinator footer 看板摘要点击热区与视口滚动测试。

use std::collections::HashSet;

use peri_acp_types::kanban::{KanbanItem, KanbanSnapshot, KanbanTask};
use ratatui_kit::ratatui::layout::Rect;
use ratatui_kit::ratatui::text::Line;
use serial_test::serial;

use super::KanbanClickTarget;
use crate::kit::atoms::KANBAN_FOOTER_EXPANDED_TASKS;
use crate::kit::kanban_snapshot::KanbanPanelState;

fn use_english() {
    crate::i18n::init(Some("en"));
}

fn item(id: &str, text: &str, status: &str) -> KanbanItem {
    KanbanItem {
        id: id.into(),
        text: text.into(),
        status: status.into(),
    }
}

fn task_with_items(id: &str, title: &str, status: &str, items: Vec<KanbanItem>) -> KanbanTask {
    KanbanTask {
        id: id.into(),
        title: title.into(),
        status: status.into(),
        priority: "P2".into(),
        updated: "2026-12-10T02:30:00Z".into(),
        assignee: None,
        depends_on: Vec::new(),
        attempts: 0,
        blocked_by: Vec::new(),
        stale_dispatch: false,
        items,
    }
}

fn task(id: &str, title: &str, status: &str) -> KanbanTask {
    task_with_items(id, title, status, vec![item("item-1", "check", "pending")])
}

fn snapshot(tasks: Vec<KanbanTask>) -> KanbanSnapshot {
    KanbanSnapshot { revision: 1, tasks }
}

#[test]
#[serial]
fn kanban_click_targets_are_absolute_to_footer_lines() {
    use_english();
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = KanbanPanelState::Ready(snapshot(vec![task("task-1", "Render footer", "running")]));
    let mut footer_lines = vec![Line::from("spinner")];
    let targets = super::super::footer::push_kanban_lines(&mut footer_lines, &state);

    assert_eq!(
        targets[0].line_index, 2,
        "已有 footer 行 + 看板空行之后才是 task 行"
    );
    assert_eq!(
        super::super::footer::push_kanban_lines(&mut Vec::new(), &state)[0].line_index,
        1,
        "无前置行时 task 行位于看板空行之后"
    );
}

#[test]
#[serial]
fn stale_footer_hits_are_ignored_after_footer_disappears() {
    use_english();
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let stale = super::super::hits::KanbanFooterHitLayer {
        visible: false,
        hits: vec![super::super::hits::KanbanFooterHit {
            row_start: 8,
            row_end: 9,
            x_start: 0,
            x_end: 40,
            target: KanbanClickTarget::Task("task-1".into()),
        }],
    };

    assert_eq!(
        super::super::hits::kanban_footer_click_target(&stale, 5, 8),
        None,
        "footer 不可见时旧坐标必须未命中（handler 会放行事件）"
    );
    if let Some(target) = super::super::hits::kanban_footer_click_target(&stale, 5, 8) {
        target.toggle();
    }
    assert!(
        KANBAN_FOOTER_EXPANDED_TASKS.state().read().is_empty(),
        "footer 消失后的陈旧热区不得改变展开集合"
    );

    let visible = super::super::hits::KanbanFooterHitLayer {
        visible: true,
        hits: stale.hits.clone(),
    };
    assert_eq!(
        super::super::hits::kanban_footer_click_target(&visible, 5, 8),
        Some(KanbanClickTarget::Task("task-1".into())),
        "同一热区在 footer 可见时必须命中，差异只能来自生命周期标记"
    );
}

#[test]
#[serial]
fn footer_only_viewport_hits_share_render_scroll_offset() {
    use_english();
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let tasks: Vec<KanbanTask> = (0..9)
        .map(|index| {
            task_with_items(
                &format!("task-{index}"),
                &format!("Task {index}"),
                "running",
                vec![item("item-1", "check", "pending")],
            )
        })
        .collect();
    let state = KanbanPanelState::Ready(snapshot(tasks));
    let mut footer_lines = Vec::new();
    let targets = super::super::footer::push_kanban_lines(&mut footer_lines, &state);
    let width = 39;
    let (total_rows, footer_map) = super::super::selection::build_wrap_map(&footer_lines, width);
    assert!(total_rows > 4 + 2, "测试前提：footer 必须高于视口");

    let offset = crate::kit::message_area::viewport_policy::paragraph_scroll_offset(0, 2, 0);
    assert_eq!(offset, 2, "footer-only 渲染必须跟随 scroll_y");
    assert_eq!(
        crate::kit::message_area::viewport_policy::paragraph_scroll_offset(5, 2, 1),
        1,
        "有 core 时仍使用首行剩余偏移"
    );
    assert_eq!(
        crate::kit::message_area::viewport_policy::paragraph_scroll_offset(5, 7, 0),
        2,
        "视口完全在 footer 内时偏移为 scroll_y - core_total"
    );

    let hits = super::super::hits::compute_kanban_footer_hits(
        &targets,
        &footer_map,
        super::super::hits::KanbanFooterViewport {
            empty: false,
            area: Some(Rect::new(0, 10, 40, 4)),
            core_total_visual_rows: 0,
            scroll_y: 2,
            viewport_height: 4,
            vis_width: width,
            paragraph_scroll_offset: offset,
        },
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 5, 9),
        None,
        "被视口上缘裁掉的 task 不产生热区"
    );
    assert!(
        hits.iter()
            .any(|hit| matches!(&hit.target, KanbanClickTarget::Task(_))),
        "视口内的 task 必须产生热区: {hits:?}"
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 5, 15),
        None,
        "视口下缘之外的 task 不产生热区"
    );
}

#[test]
#[serial]
fn tall_footer_scrolls_to_bottom_and_hits_last_task() {
    use_english();
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let tasks: Vec<KanbanTask> = (0..12)
        .map(|index| {
            task_with_items(
                &format!("task-{index}"),
                &format!("Task {index}"),
                "pending",
                vec![item("item-1", "check", "pending")],
            )
        })
        .collect();
    let state = KanbanPanelState::Ready(snapshot(tasks));
    let mut footer_lines = Vec::new();
    let targets = super::super::footer::push_kanban_lines(&mut footer_lines, &state);
    let width = 39;
    let (total_rows, footer_map) = super::super::selection::build_wrap_map(&footer_lines, width);
    let viewport_height = 4usize;
    let max = crate::kit::message_area::viewport_policy::max_scroll(total_rows, viewport_height);
    assert!(max > 0, "测试前提：footer 必须高于视口");
    assert_eq!(
        crate::kit::message_area::viewport_policy::clamp_top(
            usize::MAX,
            total_rows,
            viewport_height
        ),
        max,
        "滚动上缘不得越过 max_scroll"
    );

    let offset = crate::kit::message_area::viewport_policy::paragraph_scroll_offset(0, max, 0);
    assert_eq!(usize::from(offset), max, "footer-only 偏移等于 scroll_y");
    assert_eq!(
        usize::from(offset) + viewport_height,
        total_rows,
        "滚到底后视口下缘对齐内容末行"
    );

    let area = Rect::new(0, 10, 40, viewport_height as u16);
    let hits = super::super::hits::compute_kanban_footer_hits(
        &targets,
        &footer_map,
        super::super::hits::KanbanFooterViewport {
            empty: false,
            area: Some(area),
            core_total_visual_rows: 0,
            scroll_y: max,
            viewport_height: viewport_height as u16,
            vis_width: width,
            paragraph_scroll_offset: offset,
        },
    );
    let last_task = targets
        .iter()
        .find(|line| matches!(&line.target, KanbanClickTarget::Task(id) if id == "task-11"))
        .expect("末条 task 必须有点击目标");
    let last_row = (i64::from(area.y) + footer_map[last_task.line_index].visual_start as i64
        - i64::from(offset)) as u16;
    assert!(
        last_row >= area.y && last_row < area.y + viewport_height as u16,
        "末条 task 行必须落在滚到底后的视口内: {last_row}"
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 5, last_row),
        Some(KanbanClickTarget::Task("task-11".into())),
        "滚到底后末条 task 行必须可命中"
    );
    assert!(
        !hits
            .iter()
            .any(|hit| matches!(&hit.target, KanbanClickTarget::Task(id) if id == "task-0")),
        "滚出视口的首条 task 不产生热区"
    );
}

#[test]
#[serial]
fn footer_click_hits_task_rows_and_rejects_blank_or_outside() {
    use_english();
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = KanbanPanelState::Ready(snapshot(vec![task("task-1", "Render footer", "running")]));
    let mut footer_lines = Vec::new();
    let targets = super::super::footer::push_kanban_lines(&mut footer_lines, &state);
    let (_, footer_map) = super::super::selection::build_wrap_map(&footer_lines, 39);
    let area = Rect::new(10, 5, 40, 20);
    let hits = super::super::hits::compute_kanban_footer_hits(
        &targets,
        &footer_map,
        super::super::hits::KanbanFooterViewport {
            empty: false,
            area: Some(area),
            core_total_visual_rows: 2,
            scroll_y: 0,
            viewport_height: 20,
            vis_width: 39,
            paragraph_scroll_offset: 0,
        },
    );

    assert_eq!(hits.len(), 1, "只有 task 行一个热区");
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 15, 8),
        Some(KanbanClickTarget::Task("task-1".into()))
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 15, 7),
        None,
        "看板上方空行不可点击"
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 15, 9),
        None,
        "统计行不可点击"
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 9, 8),
        None,
        "内容左边界外不可点击"
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 50, 8),
        None,
        "内容右边界外不可点击"
    );

    let scrolled = super::super::hits::compute_kanban_footer_hits(
        &targets,
        &footer_map,
        super::super::hits::KanbanFooterViewport {
            empty: false,
            area: Some(area),
            core_total_visual_rows: 2,
            scroll_y: 3,
            viewport_height: 20,
            vis_width: 39,
            paragraph_scroll_offset: 0,
        },
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&scrolled, 15, 5),
        Some(KanbanClickTarget::Task("task-1".into())),
        "滚动后热区必须随屏幕行移动"
    );

    let offscreen = super::super::hits::compute_kanban_footer_hits(
        &targets,
        &footer_map,
        super::super::hits::KanbanFooterViewport {
            empty: false,
            area: Some(area),
            core_total_visual_rows: 2,
            scroll_y: 30,
            viewport_height: 20,
            vis_width: 39,
            paragraph_scroll_offset: 0,
        },
    );
    assert!(offscreen.is_empty(), "footer 滚出视口后不得残留热区");
}

#[test]
#[serial]
fn footer_click_hit_covers_all_wrapped_rows_of_a_task() {
    use_english();
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = KanbanPanelState::Ready(snapshot(vec![task_with_items(
        "task-1",
        "Task title that wraps onto several rows",
        "running",
        vec![item("item-1", "check", "pending")],
    )]));
    let mut footer_lines = Vec::new();
    let targets = super::super::footer::push_kanban_lines(&mut footer_lines, &state);
    let width = 14;
    let (_, footer_map) = super::super::selection::build_wrap_map(&footer_lines, width);
    let task_visual_rows = footer_map[1].visual_end - footer_map[1].visual_start;
    assert!(task_visual_rows > 1, "测试前提：task 行必须折行");

    let hits = super::super::hits::compute_kanban_footer_hits(
        &targets,
        &footer_map,
        super::super::hits::KanbanFooterViewport {
            empty: false,
            area: Some(Rect::new(0, 0, width, 20)),
            core_total_visual_rows: 0,
            scroll_y: 0,
            viewport_height: 20,
            vis_width: width,
            paragraph_scroll_offset: 0,
        },
    );
    let task_hit = hits
        .iter()
        .find(|hit| matches!(&hit.target, KanbanClickTarget::Task(id) if id == "task-1"))
        .expect("task 行必须有热区");
    assert_eq!(
        usize::from(task_hit.row_end - task_hit.row_start),
        task_visual_rows,
        "折行后的每个视觉行都必须落在同一 task 热区"
    );
    for row in task_hit.row_start..task_hit.row_end {
        assert_eq!(
            super::super::hits::kanban_footer_hit_at(&hits, 1, row),
            Some(KanbanClickTarget::Task("task-1".into()))
        );
    }
}
