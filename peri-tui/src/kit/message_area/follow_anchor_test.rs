//! follow 锚点与 Kanban footer：跟随视口/浏览边界回归。

use std::collections::HashSet;

use peri_acp_types::kanban::{KanbanItem, KanbanSnapshot, KanbanTask};
use ratatui_kit::ratatui::layout::Rect;
use ratatui_kit::ratatui::text::Line;
use serial_test::serial;

use super::footer_kanban::KanbanClickTarget;
use super::footer_kanban::KanbanFooterTargetLine;
use super::grid::GridSpec;
use super::selection::WrappedLineInfo;
use crate::kit::atoms::{
    ACP_STATE, ACTIVE_SESSION_ID, COORDINATOR_ACTIVE, KANBAN_FOOTER_EXPANDED_TASKS, KANBAN_PANEL,
    SESSION_RESTORING, VIEW_MODELS, ViewModelsSnapshot,
};
use crate::kit::kanban_snapshot::KanbanPanelState;
use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiRenderUnit};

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

fn snapshot(tasks: Vec<KanbanTask>) -> KanbanSnapshot {
    KanbanSnapshot { revision: 1, tasks }
}

// ── follow 锚点与 Kanban footer：跟随视口/浏览边界回归 ────────────────────

const FOLLOW_VIEW_WIDTH: u16 = 39;

fn line_text(line: &Line<'static>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

/// 50 个待展开任务（默认折叠），每个带 3 个验收子项；展开/收起会显著改变 footer 高度。
fn fifty_task_state() -> KanbanPanelState {
    let tasks: Vec<KanbanTask> = (0..50)
        .map(|index| {
            task_with_items(
                &format!("task-{index}"),
                &format!("Task {index}"),
                "pending",
                vec![
                    item("item-1", "check", "pending"),
                    item("item-2", "verify", "pending"),
                    item("item-3", "ship", "pending"),
                ],
            )
        })
        .collect();
    KanbanPanelState::Ready(snapshot(tasks))
}

/// 与生产 footer 同形：两个空行 + 实时状态行 + 看板块（自带前置空行）+ 尾部空行。
fn footer_with_prefix(
    state: &KanbanPanelState,
) -> (Vec<Line<'static>>, usize, Vec<KanbanFooterTargetLine>) {
    let mut lines = vec![
        Line::from(""),
        Line::from(""),
        Line::from("status: running"),
    ];
    let kanban_start = lines.len();
    let targets = super::footer::push_kanban_lines(&mut lines, state);
    lines.push(Line::from(""));
    (lines, kanban_start, targets)
}

fn footer_map(lines: &[Line<'static>]) -> (usize, Vec<WrappedLineInfo>) {
    super::selection::build_wrap_map(lines, FOLLOW_VIEW_WIDTH)
}

fn core_lines(count: usize) -> Vec<String> {
    let mut lines: Vec<String> = (0..count).map(|index| format!("core-{index}")).collect();
    lines[count - 1] = "assistant-latest".to_string();
    lines
}

fn visible_labels(
    core: &[String],
    footer_lines: &[Line<'static>],
    footer_map: &[WrappedLineInfo],
    scroll_y: usize,
    viewport_height: usize,
) -> Vec<String> {
    let core_rows = core.len();
    let mut labels = Vec::with_capacity(viewport_height);
    for row in scroll_y..scroll_y.saturating_add(viewport_height) {
        if row < core_rows {
            labels.push(core[row].clone());
            continue;
        }
        let footer_row = row - core_rows;
        let Some(entry) = footer_map
            .iter()
            .find(|entry| footer_row >= entry.visual_start && footer_row < entry.visual_end)
        else {
            labels.push(String::new());
            continue;
        };
        labels.push(line_text(&footer_lines[entry.logical_idx]));
    }
    labels
}

#[test]
#[serial]
fn follow_viewport_shows_latest_output_and_status_not_footer_only() {
    use_english();
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = fifty_task_state();
    let (footer_lines, kanban_start, _targets) = footer_with_prefix(&state);
    let (footer_rows, map) = footer_map(&footer_lines);
    let core = core_lines(30);
    let core_rows = core.len();
    let total = super::total_visual_rows(core_rows, footer_rows, false);
    let anchor =
        super::footer::follow_anchor(core_rows, footer_rows, &map, Some(kanban_start), total);
    assert_eq!(
        anchor.content_rows,
        core_rows + 3,
        "锚点只含 core + Kanban 块之前的 footer 前缀"
    );
    assert_eq!(
        anchor.visual_rows, anchor.content_rows,
        "看板存在时 follow 锚点不追加滚动 padding，避免把看板首行拉进跟随视口"
    );

    let viewport_height = 20usize;
    let follow_max = crate::kit::message_area::viewport_policy::scroll_limit(
        true,
        anchor.visual_rows,
        total,
        viewport_height,
    );
    let sentinel_top = crate::kit::message_area::viewport_policy::clamp_top(
        usize::MAX,
        crate::kit::message_area::viewport_policy::scroll_height(true, anchor.visual_rows, total),
        viewport_height,
    );
    assert_eq!(
        sentinel_top, follow_max,
        "usize::MAX 哨兵解析为 follow 锚点底"
    );

    let labels = visible_labels(&core, &footer_lines, &map, sentinel_top, viewport_height);
    assert!(
        labels.iter().any(|label| label == "assistant-latest"),
        "跟随视口必须包含最新 assistant 输出: {labels:?}"
    );
    assert!(
        labels.iter().any(|label| label.contains("status: running")),
        "跟随视口必须包含实时状态行: {labels:?}"
    );
    assert!(
        !labels.iter().any(|label| label.contains("Task 0")),
        "跟随视口不得被 Kanban footer 占满: {labels:?}"
    );

    // 非 follow 时完整 footer 仍可滚到 total 最底并看到最后一条任务。
    let total_max = crate::kit::message_area::viewport_policy::scroll_limit(
        false,
        anchor.visual_rows,
        total,
        viewport_height,
    );
    assert!(total_max > follow_max, "浏览态必须有更大的滚动范围");
    let browsing_labels = visible_labels(&core, &footer_lines, &map, total_max, viewport_height);
    assert!(
        browsing_labels
            .iter()
            .any(|label| label.contains("Task 49")),
        "浏览态滚到 total 底部必须能完整查看最后一条任务: {browsing_labels:?}"
    );
}

#[test]
#[serial]
fn expand_and_collapse_do_not_move_follow_viewport() {
    use_english();
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = fifty_task_state();
    let (footer_lines, kanban_start, _targets) = footer_with_prefix(&state);
    let (footer_rows, map) = footer_map(&footer_lines);
    let core_rows = 30usize;
    let viewport_height = 20usize;
    let total = super::total_visual_rows(core_rows, footer_rows, false);
    let anchor =
        super::footer::follow_anchor(core_rows, footer_rows, &map, Some(kanban_start), total);
    let follow_top = crate::kit::message_area::viewport_policy::clamp_top(
        usize::MAX,
        crate::kit::message_area::viewport_policy::scroll_height(true, anchor.visual_rows, total),
        viewport_height,
    );

    // 展开 task-0：footer 变高、total 增大，但 follow 锚点不变，跟随视口 offset 不移动。
    let mut expanded = HashSet::new();
    expanded.insert("task-0".to_string());
    KANBAN_FOOTER_EXPANDED_TASKS.set(expanded.clone());
    let (expanded_lines, expanded_start, _) = footer_with_prefix(&state);
    let (expanded_rows, expanded_map) = footer_map(&expanded_lines);
    assert!(
        expanded_rows > footer_rows,
        "测试前提：展开后 footer 行数必须增长"
    );
    let expanded_total = super::total_visual_rows(core_rows, expanded_rows, false);
    let expanded_anchor = super::footer::follow_anchor(
        core_rows,
        expanded_rows,
        &expanded_map,
        Some(expanded_start),
        expanded_total,
    );
    assert_eq!(
        expanded_anchor, anchor,
        "展开任务不得改变 follow 锚点（含 content_rows）"
    );
    let expanded_follow_top = crate::kit::message_area::viewport_policy::clamp_top(
        follow_top,
        crate::kit::message_area::viewport_policy::scroll_height(
            true,
            expanded_anchor.visual_rows,
            expanded_total,
        ),
        viewport_height,
    );
    assert_eq!(
        expanded_follow_top, follow_top,
        "展开任务不得移动跟随视口 offset"
    );

    // 收起 task-0：锚点与跟随 offset 仍保持不变。
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let (collapsed_lines, collapsed_start, _) = footer_with_prefix(&state);
    let (collapsed_rows, collapsed_map) = footer_map(&collapsed_lines);
    let collapsed_total = super::total_visual_rows(core_rows, collapsed_rows, false);
    let collapsed_anchor = super::footer::follow_anchor(
        core_rows,
        collapsed_rows,
        &collapsed_map,
        Some(collapsed_start),
        collapsed_total,
    );
    assert_eq!(collapsed_anchor, anchor, "收起任务不得改变 follow 锚点");
    assert_eq!(
        crate::kit::message_area::viewport_policy::clamp_top(
            expanded_follow_top,
            crate::kit::message_area::viewport_policy::scroll_height(
                true,
                collapsed_anchor.visual_rows,
                collapsed_total,
            ),
            viewport_height,
        ),
        follow_top,
        "收起任务不得移动跟随视口 offset"
    );

    // footer 数据刷新（任务状态变化）只改看板内容，不改前缀锚点。
    let mut refreshed_tasks = match state {
        KanbanPanelState::Ready(snapshot) => snapshot.tasks,
        _ => unreachable!(),
    };
    refreshed_tasks[0].status = "running".into();
    let refreshed_state = KanbanPanelState::Ready(KanbanSnapshot {
        revision: 2,
        tasks: refreshed_tasks,
    });
    let (refreshed_lines, refreshed_start, _) = footer_with_prefix(&refreshed_state);
    let (refreshed_rows, refreshed_map) = footer_map(&refreshed_lines);
    let refreshed_total = super::total_visual_rows(core_rows, refreshed_rows, false);
    let refreshed_anchor = super::footer::follow_anchor(
        core_rows,
        refreshed_rows,
        &refreshed_map,
        Some(refreshed_start),
        refreshed_total,
    );
    assert_eq!(
        refreshed_anchor, anchor,
        "Kanban 数据刷新不得改变 follow 锚点或触发吸底移动"
    );
}

#[test]
#[serial]
fn browsing_click_expand_keeps_row_visible_and_reclickable() {
    use_english();
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = fifty_task_state();
    let core_rows = 30usize;
    let width = FOLLOW_VIEW_WIDTH;
    let viewport_height = 20u16;
    let area = Rect::new(0, 0, width + 1, viewport_height);

    let (footer_lines, kanban_start, targets) = footer_with_prefix(&state);
    let (footer_rows, map) = footer_map(&footer_lines);
    let total = super::total_visual_rows(core_rows, footer_rows, false);
    let anchor =
        super::footer::follow_anchor(core_rows, footer_rows, &map, Some(kanban_start), total);
    let scroll_y = 25usize;
    let paragraph_offset =
        crate::kit::message_area::viewport_policy::paragraph_scroll_offset(core_rows, scroll_y, 0);
    let hits = super::hits::compute_kanban_footer_hits(
        &targets,
        &map,
        super::hits::KanbanFooterViewport {
            empty: false,
            area: Some(area),
            core_total_visual_rows: core_rows,
            scroll_y,
            viewport_height,
            vis_width: width,
            paragraph_scroll_offset: paragraph_offset,
        },
    );
    let before_row = hits
        .iter()
        .find(|hit| matches!(&hit.target, KanbanClickTarget::Task(id) if id == "task-0"))
        .expect("浏览态下 task-0 必须可见且可点击")
        .row_start;

    // 点击展开 task-0：浏览 offset 不变（仍在有效范围内），点击行屏幕位置不变。
    let mut expanded = HashSet::new();
    expanded.insert("task-0".to_string());
    KANBAN_FOOTER_EXPANDED_TASKS.set(expanded);
    let (expanded_lines, expanded_start, expanded_targets) = footer_with_prefix(&state);
    let (expanded_rows, expanded_map) = footer_map(&expanded_lines);
    let expanded_total = super::total_visual_rows(core_rows, expanded_rows, false);
    assert!(expanded_total > total, "测试前提：展开后完整内容高度增长");
    let expanded_scroll_y = crate::kit::message_area::viewport_policy::clamp_top(
        scroll_y,
        crate::kit::message_area::viewport_policy::scroll_height(
            false,
            anchor.visual_rows,
            expanded_total,
        ),
        usize::from(viewport_height),
    );
    assert_eq!(
        expanded_scroll_y, scroll_y,
        "浏览态展开任务不得移动视口 offset"
    );
    let expanded_offset = crate::kit::message_area::viewport_policy::paragraph_scroll_offset(
        core_rows,
        expanded_scroll_y,
        0,
    );
    let expanded_hits = super::hits::compute_kanban_footer_hits(
        &expanded_targets,
        &expanded_map,
        super::hits::KanbanFooterViewport {
            empty: false,
            area: Some(area),
            core_total_visual_rows: core_rows,
            scroll_y: expanded_scroll_y,
            viewport_height,
            vis_width: width,
            paragraph_scroll_offset: expanded_offset,
        },
    );
    let expanded_row = expanded_hits
        .iter()
        .find(|hit| matches!(&hit.target, KanbanClickTarget::Task(id) if id == "task-0"))
        .expect("展开后 task-0 仍留在视口内，应可再次点击收起")
        .row_start;
    assert_eq!(
        expanded_row, before_row,
        "展开后点击行必须停留在原屏幕行，用户可再次点击收起"
    );
    assert!(
        expanded_row >= area.y && expanded_row < area.y + viewport_height,
        "点击行必须仍在视口内"
    );
    let expanded_anchor = super::footer::follow_anchor(
        core_rows,
        expanded_rows,
        &expanded_map,
        Some(expanded_start),
        expanded_total,
    );
    assert_eq!(expanded_anchor, anchor, "展开不得改变 follow 锚点");

    // 再次点击收起：offset 与点击行屏幕位置仍保持。
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let (collapsed_lines, collapsed_start, collapsed_targets) = footer_with_prefix(&state);
    let (collapsed_rows, collapsed_map) = footer_map(&collapsed_lines);
    let collapsed_total = super::total_visual_rows(core_rows, collapsed_rows, false);
    let collapsed_scroll_y = crate::kit::message_area::viewport_policy::clamp_top(
        expanded_scroll_y,
        crate::kit::message_area::viewport_policy::scroll_height(
            false,
            expanded_anchor.visual_rows,
            collapsed_total,
        ),
        usize::from(viewport_height),
    );
    assert_eq!(
        collapsed_scroll_y, scroll_y,
        "收起任务不得移动浏览视口 offset"
    );
    let collapsed_offset = crate::kit::message_area::viewport_policy::paragraph_scroll_offset(
        core_rows,
        collapsed_scroll_y,
        0,
    );
    let collapsed_hits = super::hits::compute_kanban_footer_hits(
        &collapsed_targets,
        &collapsed_map,
        super::hits::KanbanFooterViewport {
            empty: false,
            area: Some(area),
            core_total_visual_rows: core_rows,
            scroll_y: collapsed_scroll_y,
            viewport_height,
            vis_width: width,
            paragraph_scroll_offset: collapsed_offset,
        },
    );
    let collapsed_row = collapsed_hits
        .iter()
        .find(|hit| matches!(&hit.target, KanbanClickTarget::Task(id) if id == "task-0"))
        .expect("收起后 task-0 仍可点击")
        .row_start;
    assert_eq!(collapsed_row, before_row);
    let collapsed_anchor = super::footer::follow_anchor(
        core_rows,
        collapsed_rows,
        &collapsed_map,
        Some(collapsed_start),
        collapsed_total,
    );
    assert_eq!(collapsed_anchor, anchor, "收起不得改变 follow 锚点");
}

#[test]
#[serial]
fn scrolling_into_kanban_closes_follow_without_snap_back() {
    use_english();
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = fifty_task_state();
    let (footer_lines, kanban_start, _targets) = footer_with_prefix(&state);
    let (footer_rows, map) = footer_map(&footer_lines);
    let core_rows = 30usize;
    let viewport_height = 20usize;
    let total = super::total_visual_rows(core_rows, footer_rows, false);
    let anchor =
        super::footer::follow_anchor(core_rows, footer_rows, &map, Some(kanban_start), total);
    let follow_max = crate::kit::message_area::viewport_policy::scroll_limit(
        true,
        anchor.visual_rows,
        total,
        viewport_height,
    );
    let total_max = crate::kit::message_area::viewport_policy::scroll_limit(
        false,
        anchor.visual_rows,
        total,
        viewport_height,
    );
    assert!(total_max > follow_max);

    let scroll = crate::kit::message_area::scroll::should_follow_in_scroll_range;
    assert!(
        scroll(follow_max, total_max, follow_max),
        "停在锚点底仍为跟随态"
    );
    assert!(
        !scroll(follow_max, total_max, follow_max + 1),
        "有限偏移严格越过锚点进入 Kanban 区域即退出跟随"
    );
    assert!(
        scroll(follow_max, total_max, follow_max.saturating_sub(1)),
        "锚点 padding 附近按现有粘性语义恢复跟随"
    );
    assert!(
        !scroll(follow_max, total_max, total_max),
        "滚动条跳到底部属于浏览态"
    );
    assert!(
        scroll(follow_max, total_max, usize::MAX),
        "End 哨兵解析为跟随锚点底"
    );
    let next_follow = crate::kit::message_area::scroll::next_follow_after_user_scroll;
    assert!(
        next_follow(true, follow_max, total_max, usize::MAX),
        "跟随态按 End 保持跟随并解析到锚点底"
    );
    assert!(
        !next_follow(false, follow_max, total_max, usize::MAX),
        "浏览态按 End 仍停在完整内容底，不恢复跟随形成回跳"
    );

    // 用户滚入 Kanban 后，新输出到达：浏览 offset 不移动、不跳回锚点。
    let browse_offset = (follow_max + 8).min(total_max);
    let grew_core = core_rows + 5;
    let grew_total = super::total_visual_rows(grew_core, footer_rows, false);
    let grew_anchor =
        super::footer::follow_anchor(grew_core, footer_rows, &map, Some(kanban_start), grew_total);
    assert!(grew_anchor.visual_rows > anchor.visual_rows);
    let browsing_scroll_y = crate::kit::message_area::viewport_policy::clamp_top(
        browse_offset,
        crate::kit::message_area::viewport_policy::scroll_height(
            false,
            grew_anchor.visual_rows,
            grew_total,
        ),
        viewport_height,
    );
    assert_eq!(browsing_scroll_y, browse_offset, "浏览态新输出到达不得回跳");
    assert!(
        !scroll(
            crate::kit::message_area::viewport_policy::scroll_limit(
                true,
                grew_anchor.visual_rows,
                grew_total,
                viewport_height,
            ),
            crate::kit::message_area::viewport_policy::scroll_limit(
                false,
                grew_anchor.visual_rows,
                grew_total,
                viewport_height,
            ),
            browsing_scroll_y,
        ),
        "新输出后浏览 offset 仍位于锚点下方，不得恢复跟随形成 snap-back"
    );

    // 用户滚回新锚点附近：恢复跟随并把视口解析到新锚点底（不循环）。
    let followed_max = crate::kit::message_area::viewport_policy::scroll_limit(
        true,
        grew_anchor.visual_rows,
        grew_total,
        viewport_height,
    );
    assert!(
        scroll(
            followed_max,
            crate::kit::message_area::viewport_policy::scroll_limit(
                false,
                grew_anchor.visual_rows,
                grew_total,
                viewport_height,
            ),
            followed_max,
        ),
        "滚回锚点附近恢复跟随"
    );
    assert_eq!(
        crate::kit::message_area::viewport_policy::clamp_top(
            usize::MAX,
            crate::kit::message_area::viewport_policy::scroll_height(
                true,
                grew_anchor.visual_rows,
                grew_total,
            ),
            viewport_height,
        ),
        followed_max
    );
}

#[test]
#[serial]
fn browsing_can_scroll_full_footer_to_total_bottom() {
    use_english();
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = fifty_task_state();
    let (footer_lines, kanban_start, targets) = footer_with_prefix(&state);
    let width = FOLLOW_VIEW_WIDTH;
    let (footer_rows, map) = footer_map(&footer_lines);
    let core_rows = 30usize;
    let viewport_height = 20usize;
    let total = super::total_visual_rows(core_rows, footer_rows, false);
    let anchor =
        super::footer::follow_anchor(core_rows, footer_rows, &map, Some(kanban_start), total);
    let total_max = crate::kit::message_area::viewport_policy::scroll_limit(
        false,
        anchor.visual_rows,
        total,
        viewport_height,
    );
    assert_eq!(
        crate::kit::message_area::viewport_policy::clamp_top(
            usize::MAX,
            crate::kit::message_area::viewport_policy::scroll_height(
                false,
                anchor.visual_rows,
                total,
            ),
            viewport_height,
        ),
        total_max,
        "浏览态可滚到 total 最底"
    );
    let area = Rect::new(0, 0, width + 1, viewport_height as u16);
    let paragraph_offset =
        crate::kit::message_area::viewport_policy::paragraph_scroll_offset(core_rows, total_max, 0);
    let hits = super::hits::compute_kanban_footer_hits(
        &targets,
        &map,
        super::hits::KanbanFooterViewport {
            empty: false,
            area: Some(area),
            core_total_visual_rows: core_rows,
            scroll_y: total_max,
            viewport_height: viewport_height as u16,
            vis_width: width,
            paragraph_scroll_offset: paragraph_offset,
        },
    );
    let last_task = hits
        .iter()
        .find(|hit| matches!(&hit.target, KanbanClickTarget::Task(id) if id == "task-49"))
        .expect("滚到 total 最底时末条任务必须可见且可命中");
    assert!(
        last_task.row_start >= area.y && last_task.row_start < area.y + area.height,
        "末条任务必须落在视口内"
    );
}

/// 挂载真实 MessageArea：50 个折叠任务 + 20 行视口 + follow 模式，最终 Buffer
/// 必须显示最新 assistant 输出与状态行，而不是只剩 Kanban footer。

#[test]
fn non_kanban_footer_keeps_existing_follow_height() {
    let footer_lines = vec![
        Line::from(""),
        Line::from(""),
        Line::from("todo: one"),
        Line::from(""),
    ];
    let (footer_rows, map) = footer_map(&footer_lines);
    let core_rows = 12usize;
    let total = super::total_visual_rows(core_rows, footer_rows, false);
    let anchor = super::footer::follow_anchor(core_rows, footer_rows, &map, None, total);
    assert_eq!(
        anchor.visual_rows, total,
        "无看板 footer 时 follow 锚点必须等于含 padding 的完整总高度（既有行为）"
    );
    assert_eq!(
        anchor.content_rows,
        core_rows + footer_rows,
        "无看板 footer 时锚点内容底仍为 core + 完整 footer"
    );
    let viewport_height = 6usize;
    assert_eq!(
        crate::kit::message_area::viewport_policy::scroll_limit(
            true,
            anchor.visual_rows,
            total,
            viewport_height,
        ),
        crate::kit::message_area::viewport_policy::max_scroll(total, viewport_height),
        "无看板时跟随上限与旧 max_scroll(total) 完全一致"
    );
    let max = crate::kit::message_area::viewport_policy::max_scroll(total, viewport_height);
    assert!(
        crate::kit::message_area::scroll::should_follow_in_scroll_range(max, max, max + 1),
        "无看板时越界有限偏移仍按既有语义视为跟随"
    );
}

#[test]
#[serial]
fn mounted_message_area_keeps_latest_output_and_status_in_follow_view() {
    crate::kit::atoms::init_atoms();
    use_english();
    struct SavedAtoms {
        session: String,
        vms: ViewModelsSnapshot,
        acp: crate::kit::atoms::AcpStateSnapshot,
        coordinator: bool,
        kanban: KanbanPanelState,
        expanded: HashSet<String>,
        restoring: bool,
    }
    let saved = SavedAtoms {
        session: ACTIVE_SESSION_ID.state().read().clone(),
        vms: VIEW_MODELS.state().read().clone(),
        acp: ACP_STATE.state().read().clone(),
        coordinator: COORDINATOR_ACTIVE.get(),
        kanban: KANBAN_PANEL.state().read().clone(),
        expanded: KANBAN_FOOTER_EXPANDED_TASKS.state().read().clone(),
        restoring: SESSION_RESTORING.get(),
    };
    struct RestoreOnDrop(SavedAtoms);
    impl Drop for RestoreOnDrop {
        fn drop(&mut self) {
            *ACTIVE_SESSION_ID.state().write() = self.0.session.clone();
            *VIEW_MODELS.state().write() = self.0.vms.clone();
            *ACP_STATE.state().write() = self.0.acp.clone();
            COORDINATOR_ACTIVE.set(self.0.coordinator);
            KANBAN_PANEL.set(self.0.kanban.clone());
            KANBAN_FOOTER_EXPANDED_TASKS
                .state()
                .write()
                .clone_from(&self.0.expanded);
            SESSION_RESTORING.set(self.0.restoring);
        }
    }
    let _restore = RestoreOnDrop(saved);

    *ACTIVE_SESSION_ID.state().write() = "kanban-follow-test".to_string();
    let mut acp = ACP_STATE.state().read().clone();
    acp.is_loading = true;
    *ACP_STATE.state().write() = acp;
    COORDINATOR_ACTIVE.set(true);
    KANBAN_PANEL.set(fifty_task_state());
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    SESSION_RESTORING.set(false);

    let mut text = String::from("```text\n");
    for index in 0..30 {
        text.push_str(&format!("line-{index}\n"));
    }
    text.push_str("assistant-latest\n```");
    let bubble = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text,
            reasoning: None,
            message_id: Some("kanban-follow-test".to_string()),
            content_hash: 13,
        }
        .into(),
    );
    *VIEW_MODELS.state().write() = ViewModelsSnapshot {
        generation: 1,
        items: vec![bubble].into(),
    };

    let grid = GridSpec::grid_for(80);
    let buffer = ratatui_kit::test_util::render_frames(
        ratatui_kit::element!(super::MessageArea(grid: grid)),
        80,
        20,
        5,
    );
    let rows: Vec<String> = (0..buffer.area.height)
        .map(|row| {
            (0..buffer.area.width)
                .map(|column| buffer[(column, row)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect();
    let joined = rows.join("\n");
    assert!(
        joined.contains("assistant-latest"),
        "跟随视口必须显示最新 assistant 输出: {joined:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("s)") || row.contains("s ·")),
        "跟随视口必须保留 loading 状态行: {joined:?}"
    );
    assert!(
        !joined.contains("Task 0") && !joined.contains("Task 49"),
        "跟随视口不得被 Kanban footer 占满: {joined:?}"
    );
}
