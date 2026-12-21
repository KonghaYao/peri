//! Board 与待发送队列的垂直顺序回归：待发送在上、Board 在下，composer 仍在其下。

use super::*;
use crate::app::panel_types::PanelKind;
use crate::kit::atoms::{
    ACP_STATE, ACTIVE_PANEL, ACTIVE_SESSION_ID, BRIDGE_RESET_COUNTER, COORDINATOR_ACTIVE,
    INPUT_BUFFER, OPEN_PANELS, PENDING_ATTACHMENTS, PendingAttachment, TERMINAL_CAPS, VIEW_MODELS,
    ViewModelsSnapshot,
};
use crate::kit::steer_state::{STEERS, SteerState};
use crate::kit::terminal_caps::{GraphicsProtocol, TerminalCaps};
use base64::Engine as _;
use image::{DynamicImage, Rgba, RgbaImage};
use peri_acp_types::messages::MessageContent;
use peri_acp_types::session::{UserInputQueueItem, UserInputQueueSnapshot, UserInputState};
use ratatui_kit::crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui_kit::prelude::EventResult;
use ratatui_kit::ratatui::buffer::Buffer;
use ratatui_kit::ratatui::layout::Rect;
use serial_test::serial;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

const SESSION: &str = "board-layout-session";
const TERM_W: u16 = 100;
const TERM_H: u16 = 36;

fn fixture(expanded: bool) -> View {
    let task = Task {
        id: "42".into(),
        text: "核验布局".into(),
        state: "failed".into(),
        reason: Some("等待修复".into()),
        ..Default::default()
    };
    let mut view = View {
        expanded,
        summary: Some(Summary {
            global: false,
            channel: "work/layout".into(),
            counts: Counts {
                total: 3,
                completed: 1,
                failed: 1,
                claimed: 1,
                ..Default::default()
            },
            tasks: vec![task.clone()],
        }),
        selected: Some(task.id.clone()),
        ..Default::default()
    };
    view.tasks.tasks.push(task);
    view.tasks.tasks.push(Task {
        id: "43".into(),
        state: "claimed".into(),
        text: "进行中任务".into(),
        ..Default::default()
    });
    view
}

struct LayoutAtomsGuard {
    coordinator: bool,
    board: View,
    steers: SteerState,
    session: String,
    reset: u64,
    panel: Option<crate::app::panel_types::PanelKind>,
    open_panels: Vec<crate::app::panel_types::PanelKind>,
    input_buffer: std::collections::VecDeque<crate::kit::atoms::BufferedInput>,
    attachments: Vec<crate::kit::atoms::PendingAttachment>,
    view_models: ViewModelsSnapshot,
    loading: bool,
}

impl LayoutAtomsGuard {
    fn install() -> Self {
        let guard = Self {
            coordinator: COORDINATOR_ACTIVE.get(),
            board: BOARD.state().read().clone(),
            steers: STEERS.state().read().clone(),
            session: ACTIVE_SESSION_ID.state().read().clone(),
            reset: BRIDGE_RESET_COUNTER.get(),
            panel: *ACTIVE_PANEL.state().read(),
            open_panels: OPEN_PANELS.state().read().clone(),
            input_buffer: INPUT_BUFFER.state().read().clone(),
            attachments: PENDING_ATTACHMENTS.state().read().clone(),
            view_models: VIEW_MODELS.state().read().clone(),
            loading: ACP_STATE.state().read().is_loading,
        };
        COORDINATOR_ACTIVE.set(true);
        ACTIVE_SESSION_ID.set(SESSION.into());
        BRIDGE_RESET_COUNTER.set(guard.reset.wrapping_add(1));
        *ACTIVE_PANEL.state().write() = None;
        *OPEN_PANELS.state().write() = Vec::new();
        INPUT_BUFFER.state().write().clear();
        PENDING_ATTACHMENTS.state().write().clear();
        *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
        ACP_STATE.state().write().is_loading = false;
        guard
    }
}

impl Drop for LayoutAtomsGuard {
    fn drop(&mut self) {
        COORDINATOR_ACTIVE.set(self.coordinator);
        *BOARD.state().write() = self.board.clone();
        STEERS.set(self.steers.clone());
        ACTIVE_SESSION_ID.set(std::mem::take(&mut self.session));
        BRIDGE_RESET_COUNTER.set(self.reset);
        *ACTIVE_PANEL.state().write() = self.panel;
        *OPEN_PANELS.state().write() = std::mem::take(&mut self.open_panels);
        *INPUT_BUFFER.state().write() = std::mem::take(&mut self.input_buffer);
        *PENDING_ATTACHMENTS.state().write() = std::mem::take(&mut self.attachments);
        *VIEW_MODELS.state().write() = self.view_models.clone();
        ACP_STATE.state().write().is_loading = self.loading;
    }
}

fn queued_item(index: usize) -> UserInputQueueItem {
    let draft = format!("排队消息-{index}");
    UserInputQueueItem {
        input_id: format!("pending-{index}"),
        content: MessageContent::text(&draft),
        original_draft: draft,
        plugin_selections: Vec::new(),
        state: UserInputState::Queued,
    }
}

fn install_steers(items: Vec<UserInputQueueItem>) {
    let epoch = BRIDGE_RESET_COUNTER.get();
    let atom = STEERS.state();
    let mut steers = atom.write();
    *steers = SteerState::default();
    steers.enabled = true;
    steers.reset_session(SESSION, epoch);
    assert!(steers.accept_snapshot(
        UserInputQueueSnapshot {
            session_id: SESSION.into(),
            generation: "g".into(),
            revision: 1,
            active_request_id: None,
            items,
            terminal_items: vec![],
        },
        epoch,
        true,
    ));
}

fn render_column_with(
    term_w: u16,
    term_h: u16,
    board: View,
    items: Vec<UserInputQueueItem>,
) -> Buffer {
    *BOARD.state().write() = board;
    install_steers(items);
    let plan = crate::kit::layout::layout_plan(term_h);
    ratatui_kit::test_util::render_frames(
        ratatui_kit::element!(crate::kit::layout::SessionColumn(
            plan: plan,
            bottom_rows: 0u16,
            term_h: term_h,
            grid: crate::kit::message_area::grid::GridSpec::grid_for(term_w),
        )),
        term_w,
        term_h,
        3,
    )
}

fn render_column_buffer(
    term_w: u16,
    term_h: u16,
    expanded: bool,
    items: Vec<UserInputQueueItem>,
) -> Buffer {
    render_column_with(term_w, term_h, fixture(expanded), items)
}

fn buffer_lines(buf: &Buffer, w: u16, h: u16) -> Vec<String> {
    (0..h)
        .map(|y| {
            use unicode_width::UnicodeWidthStr;
            // A terminal skips the continuation cells of a wide glyph.
            // Their old symbols may still be present after a layout shift.
            let mut x = 0;
            let mut line = String::new();
            while x < w {
                let symbol = buf[(x, y)].symbol();
                line.push_str(symbol);
                x = x.saturating_add(symbol.width().max(1) as u16);
            }
            line
        })
        .collect()
}

fn compact(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>()
}

fn compact_lines(lines: &[String]) -> Vec<String> {
    lines.iter().map(|line| compact(line)).collect()
}

fn row_of(compact_lines: &[String], lines: &[String], needle: &str) -> usize {
    let needle = compact(needle);
    compact_lines
        .iter()
        .position(|line| line.contains(&needle))
        .unwrap_or_else(|| panic!("missing {needle:?}: {lines:#?}"))
}

fn row_has_protocol_marker(buf: &Buffer, y: u16) -> bool {
    let area = buf.area;
    (area.x..area.right()).any(|x| {
        let symbol = buf[(x, y)].symbol();
        symbol.contains("\x1b_G") || symbol.contains('\u{10EEEE}') || symbol.contains("\x1bP")
    })
}

fn png_base64(width: u32, height: u32) -> String {
    let img = DynamicImage::ImageRgba8(RgbaImage::from_pixel(
        width,
        height,
        Rgba([30, 120, 200, 255]),
    ));
    let mut bytes = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut bytes),
        image::ImageFormat::Png,
    )
    .expect("测试图片应可编码为 PNG");
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn push_image_attachment() {
    let attachment = PendingAttachment::image("image/png", png_base64(64, 64));
    crate::kit::steer_state::retain_attachment_uploads(std::slice::from_ref(&attachment));
    PENDING_ATTACHMENTS.state().write().push(attachment);
}

struct CapsGuard(TerminalCaps);

impl CapsGuard {
    fn kitty() -> Self {
        let saved = *TERMINAL_CAPS.state().read();
        TERMINAL_CAPS.set(TerminalCaps {
            graphics: GraphicsProtocol::Kitty,
            ..saved
        });
        Self(saved)
    }
}

impl Drop for CapsGuard {
    fn drop(&mut self) {
        TERMINAL_CAPS.set(self.0);
    }
}

struct ReleaseUploadsGuard;

impl Drop for ReleaseUploadsGuard {
    fn drop(&mut self) {
        crate::kit::image_view::release_all_uploads();
    }
}

type BoardCapture = Rc<RefCell<Option<(Rc<Cell<Option<Rect>>>, render::Targets)>>>;

struct BoardProbeGuard {
    captured: BoardCapture,
}

impl BoardProbeGuard {
    fn install() -> Self {
        let captured = Rc::new(RefCell::new(None));
        let slot = Rc::clone(&captured);
        panel::install_probe(Box::new(move |board: panel::MountedBoard| {
            let targets = (*board.targets.read()).clone();
            *slot.borrow_mut() = Some((board.area.clone(), targets));
        }));
        Self { captured }
    }

    fn area(&self) -> Option<Rect> {
        self.captured
            .borrow()
            .as_ref()
            .and_then(|(area, _)| area.get())
    }

    fn targets(&self) -> Option<render::Targets> {
        self.captured
            .borrow()
            .as_ref()
            .map(|(_, targets)| targets.clone())
    }
}

impl Drop for BoardProbeGuard {
    fn drop(&mut self) {
        panel::clear_probe();
    }
}

fn render_session_column(expanded: bool, items: Vec<UserInputQueueItem>) -> Vec<String> {
    let expected_pending = items.len();
    let buffer = render_column_buffer(TERM_W, TERM_H, expanded, items);
    let lines = buffer_lines(&buffer, TERM_W, TERM_H);
    // 宽字符 cell 的 symbol 在逐 cell 收集后带间隔；匹配前统一去掉空白。
    let compact_lines = compact_lines(&lines);
    let board_row = row_of(
        &compact_lines,
        &lines,
        if expanded { "▾ Board" } else { "▸ Board" },
    );
    let composer_row = row_of(&compact_lines, &lines, "\u{276f}");
    assert_eq!(
        composer_row,
        usize::from(TERM_H - 2),
        "composer 仍固定在输入区底部，总高度不得因 Board 顺序变化而漂移：{lines:#?}"
    );
    assert!(
        board_row < composer_row,
        "Board 必须位于 composer 上方：{lines:#?}"
    );
    if expected_pending > 0 {
        let title = format!("待发送 {expected_pending}");
        let pending_row = row_of(&compact_lines, &lines, &title);
        assert!(
            pending_row < board_row,
            "待发送区必须在 Board 上方：{lines:#?}"
        );
        for index in 0..expected_pending {
            let item_row = row_of(&compact_lines, &lines, &format!("排队消息-{index}"));
            assert!(
                item_row < board_row,
                "第 {index} 条待发送项必须在 Board 上方：{lines:#?}"
            );
        }
    } else {
        assert!(
            !compact_lines.iter().any(|line| line.contains("待发送")),
            "待发送为空时不得残留标题行：{lines:#?}"
        );
    }
    lines
}

#[test]
#[serial]
fn pending_send_renders_above_board_in_collapsed_and_expanded_states() {
    let _guard = LayoutAtomsGuard::install();
    crate::i18n::init(Some("zh-CN"));
    for expanded in [false, true] {
        for count in [0usize, 1, 3] {
            let items = (0..count).map(queued_item).collect();
            let _ = render_session_column(expanded, items);
        }
    }
}

fn board_geometry(expanded: bool, term_w: u16, term_h: u16) -> (u16, u16) {
    let view = fixture(expanded);
    let plan = crate::kit::layout::layout_plan(term_h);
    let shared = crate::kit::layout::input_height_budget(term_h, plan.status_bar.height(), 0);
    let board_rows = crate::kit::board::height(
        &view,
        term_h,
        shared.saturating_sub(crate::kit::bg_task_area::rows::RESERVED_COMPOSER_ROWS),
    );
    let semantic = peri_theme::atoms::THEME_ATOM.state().read().semantic;
    let board_height = crate::kit::board::rendered_height(
        &view,
        crate::kit::message_area::grid::GridSpec::grid_for(term_w).band_width,
        board_rows,
        semantic,
    );
    (board_rows, board_height)
}

fn board_titles() -> [String; 2] {
    [compact("▸ Board"), compact("▾ Board")]
}

fn board_title_count(compact_lines: &[String]) -> usize {
    let titles = board_titles();
    compact_lines
        .iter()
        .filter(|line| titles.iter().any(|title| line.contains(title)))
        .count()
}

#[test]
#[serial]
fn queue_board_and_composer_are_visibly_adjacent() {
    let _guard = LayoutAtomsGuard::install();
    crate::i18n::init(Some("zh-CN"));
    for expanded in [false, true] {
        let (_, board_height) = board_geometry(expanded, TERM_W, TERM_H);
        assert!(board_height > 0);
        for count in [0usize, 1, 3] {
            let items: Vec<_> = (0..count).map(queued_item).collect();
            let buffer = render_column_buffer(TERM_W, TERM_H, expanded, items);
            let lines = buffer_lines(&buffer, TERM_W, TERM_H);
            let compact_lines = compact_lines(&lines);
            assert_eq!(
                board_title_count(&compact_lines),
                1,
                "Board 标题在收起/展开态都只应出现一次：{lines:#?}"
            );
            let title = if expanded { "▾ Board" } else { "▸ Board" };
            let board_row = row_of(&compact_lines, &lines, title);
            let composer_row = row_of(&compact_lines, &lines, "\u{276f}");
            assert_eq!(composer_row, usize::from(TERM_H - 2));
            let border_row = composer_row - 1;
            assert!(
                compact(&lines[border_row]).contains('─'),
                "composer 顶边框应紧贴 prompt 上方：{lines:#?}"
            );
            assert_eq!(
                border_row,
                board_row + usize::from(board_height),
                "Board 最后一行与 composer 顶边框之间不得有异常空行：{lines:#?}"
            );
            if count > 0 {
                let last_item_row = (0..count)
                    .map(|index| row_of(&compact_lines, &lines, &format!("排队消息-{index}")))
                    .max()
                    .expect("至少有一条待发送项");
                assert_eq!(
                    board_row,
                    last_item_row + 2,
                    "待发送最后一行与 Board 标题之间只应保留队列底部间隔：{lines:#?}"
                );
                assert!(
                    compact_lines[last_item_row + 1].is_empty(),
                    "待发送最后一行与 Board 之间只允许一行队列底部空白：{lines:#?}"
                );
            }
        }
    }
}

#[test]
#[serial]
fn attachment_preview_renders_between_board_and_composer() {
    let _guard = LayoutAtomsGuard::install();
    let _caps = CapsGuard::kitty();
    let _uploads = ReleaseUploadsGuard;
    crate::i18n::init(Some("zh-CN"));
    crate::kit::image_view::release_all_uploads();
    push_image_attachment();

    let (_, board_height) = board_geometry(false, TERM_W, TERM_H);
    let deadline = Instant::now() + Duration::from_secs(10);
    let (board_row, marker_row, border_row) = loop {
        let buffer = render_column_buffer(TERM_W, TERM_H, false, vec![]);
        let lines = buffer_lines(&buffer, TERM_W, TERM_H);
        let compact_lines = compact_lines(&lines);
        let board_row = row_of(&compact_lines, &lines, "▸ Board");
        let composer_row = row_of(&compact_lines, &lines, "\u{276f}");
        assert_eq!(
            composer_row,
            usize::from(TERM_H - 2),
            "预览出现后 composer 仍固定在输入区底部：{lines:#?}"
        );
        let border_row = composer_row - 1;
        assert!(
            compact(&lines[border_row]).contains('─'),
            "composer 顶边框应紧贴 prompt 上方：{lines:#?}"
        );
        let board_last = board_row + usize::from(board_height) - 1;
        let preview_rows = (board_last + 1)..border_row;
        if let Some(marker_row) = preview_rows
            .clone()
            .find(|&y| row_has_protocol_marker(&buffer, y as u16))
        {
            assert!(
                !preview_rows.is_empty(),
                "预览应在 Board 与 composer 之间占据可见行：{lines:#?}"
            );
            assert!(
                !(border_row..usize::from(TERM_H))
                    .any(|y| row_has_protocol_marker(&buffer, y as u16)),
                "预览不得覆盖 composer 区域：{lines:#?}"
            );
            break (board_row, marker_row, border_row);
        }
        assert!(
            Instant::now() < deadline,
            "编码完成后附件预览应出现在 Board 与 composer 之间：{lines:#?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        board_row + usize::from(board_height) <= marker_row && marker_row < border_row,
        "预览必须位于 Board 之后、composer 之前：{board_row} {board_height} {marker_row} {border_row}"
    );
}

#[test]
#[serial]
fn board_hidden_when_coordinator_inactive_or_panel_open() {
    let _guard = LayoutAtomsGuard::install();
    crate::i18n::init(Some("zh-CN"));
    for expanded in [false, true] {
        for count in [0usize, 1, 3] {
            COORDINATOR_ACTIVE.set(false);
            let items: Vec<_> = (0..count).map(queued_item).collect();
            let buffer = render_column_buffer(TERM_W, TERM_H, expanded, items);
            let lines = buffer_lines(&buffer, TERM_W, TERM_H);
            let compact_lines = compact_lines(&lines);
            assert_eq!(
                board_title_count(&compact_lines),
                0,
                "关闭协调器时不得渲染 Board 标题：{lines:#?}"
            );
            let composer_row = row_of(&compact_lines, &lines, "\u{276f}");
            assert_eq!(composer_row, usize::from(TERM_H - 2));
            let border_row = composer_row - 1;
            assert!(compact(&lines[border_row]).contains('─'));
            if count > 0 {
                let last_item_row = (0..count)
                    .map(|index| row_of(&compact_lines, &lines, &format!("排队消息-{index}")))
                    .max()
                    .expect("至少有一条待发送项");
                assert_eq!(
                    border_row,
                    last_item_row + 2,
                    "Board 隐藏后 composer 应紧接队列底部间隔，不得残留空行：{lines:#?}"
                );
                assert!(compact_lines[last_item_row + 1].is_empty());
            } else {
                assert_eq!(
                    border_row,
                    usize::from(TERM_H - 3),
                    "Board 隐藏且无队列时输入区只保留 composer 三行：{lines:#?}"
                );
            }
        }
    }

    COORDINATOR_ACTIVE.set(true);
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Status);
    let probe = BoardProbeGuard::install();
    let buffer = render_column_buffer(TERM_W, TERM_H, false, vec![]);
    let lines = buffer_lines(&buffer, TERM_W, TERM_H);
    let compact_lines = compact_lines(&lines);
    assert_eq!(
        board_title_count(&compact_lines),
        0,
        "面板打开时不得残留 Board 标题：{lines:#?}"
    );
    assert!(
        !compact_lines.iter().any(|line| line.contains('\u{276f}')),
        "面板打开时输入区应隐藏：{lines:#?}"
    );
    assert!(
        probe.area().is_none(),
        "面板打开时 BoardPanel 不应挂载（不得留下 LiveArea）：{lines:#?}"
    );
}

#[test]
#[serial]
fn small_terminal_keeps_board_and_composer_within_budget() {
    let _guard = LayoutAtomsGuard::install();
    crate::i18n::init(Some("zh-CN"));
    for expanded in [false, true] {
        for count in [0usize, 3] {
            let items: Vec<_> = (0..count).map(queued_item).collect();
            let buffer = render_column_buffer(40, 8, expanded, items);
            let lines = buffer_lines(&buffer, 40, 8);
            let compact_lines = compact_lines(&lines);
            assert_eq!(
                row_of(&compact_lines, &lines, "\u{276f}"),
                6,
                "40×8 下 composer 仍固定在底行上方：{lines:#?}"
            );
            assert!(
                compact(&lines[5]).contains('─'),
                "40×8 下 composer 顶边框应在第 5 行且不被覆盖：{lines:#?}"
            );
            assert_eq!(
                board_title_count(&compact_lines),
                0,
                "40×8 预算为 0 时 Board 应让位：{lines:#?}"
            );
            assert!(
                !compact_lines
                    .iter()
                    .any(|line| line.contains("待发送") || line.contains("排队消息")),
                "40×8 下队列预算为 0，不得越界渲染：{lines:#?}"
            );
        }
    }

    for expanded in [false, true] {
        let (_, board_height) = board_geometry(expanded, 40, 12);
        assert!(board_height > 0);
        for count in [0usize, 3] {
            let items: Vec<_> = (0..count).map(queued_item).collect();
            let buffer = render_column_buffer(40, 12, expanded, items);
            let lines = buffer_lines(&buffer, 40, 12);
            let compact_lines = compact_lines(&lines);
            let composer_row = row_of(&compact_lines, &lines, "\u{276f}");
            assert_eq!(
                composer_row, 10,
                "40×12 下 composer 仍固定在底行上方：{lines:#?}"
            );
            let border_row = composer_row - 1;
            assert!(compact(&lines[border_row]).contains('─'));
            let title = if expanded { "▾ Board" } else { "▸ Board" };
            let board_row = row_of(&compact_lines, &lines, title);
            assert!(
                board_row < border_row,
                "40×12 下 Board 必须在 composer 上方：{lines:#?}"
            );
            assert_eq!(
                border_row,
                board_row + usize::from(board_height),
                "40×12 下 Board 实际渲染行数不得越过 composer 预算：{lines:#?}"
            );
            for (row, line) in compact_lines.iter().enumerate() {
                if line.contains("待发送") || line.contains("排队消息") {
                    assert!(
                        row < board_row,
                        "小终端下队列必须位于 Board 上方且不覆盖它：{lines:#?}"
                    );
                }
            }
            assert!(
                compact(&lines[11]).contains('─'),
                "40×12 下 composer 底边框应落在最后一行：{lines:#?}"
            );
        }
    }
}

#[test]
#[serial]
fn mounted_board_click_and_wheel_use_live_area_after_queue() {
    let _guard = LayoutAtomsGuard::install();
    crate::i18n::init(Some("zh-CN"));
    let probe = BoardProbeGuard::install();

    let buffer = render_column_buffer(TERM_W, TERM_H, false, vec![queued_item(0)]);
    let lines = buffer_lines(&buffer, TERM_W, TERM_H);
    let pending_compact = compact_lines(&lines);
    let queued_row = row_of(&pending_compact, &lines, "排队消息-0");
    let board_row = row_of(&pending_compact, &lines, "▸ Board");
    let area = probe.area().expect("BoardPanel 挂载应记录实时区域");
    let targets = probe.targets().expect("BoardPanel 挂载应记录命中表");
    assert_eq!(
        usize::from(area.y),
        board_row,
        "BoardPanel LiveArea 行必须与整列渲染行一致：{lines:#?}"
    );
    assert!(queued_row < board_row, "队列在 Board 上方：{lines:#?}");
    let composer_row = row_of(&pending_compact, &lines, "\u{276f}");
    assert_eq!(
        usize::from(area.y + area.height),
        composer_row - 1,
        "BoardPanel LiveArea 下沿必须紧贴 composer 顶边框：{lines:#?}"
    );
    assert!(
        area.x + area.width <= TERM_W && area.y + area.height <= TERM_H,
        "LiveArea 不得越出终端范围：{area:?}"
    );
    assert_eq!(
        targets.generation,
        BOARD.state().read().generation,
        "命中表代次应与当前 BOARD 快照一致"
    );

    let click = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x + 10,
        row: area.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(
        panel::handle_event(Some(area), &targets, click),
        EventResult::Consumed,
        "命中 Board 标题行的点击应被消费"
    );
    assert!(
        BOARD.state().read().expanded,
        "点击 Board 标题行应展开 Board"
    );

    let outside = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x + 10,
        row: area.y - 1,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(
        panel::handle_event(Some(area), &targets, outside),
        EventResult::Ignored,
        "Board 区域外的行不得被相对坐标误命中"
    );

    let mut view = fixture(true);
    for id in 44..74u32 {
        view.tasks.tasks.push(Task {
            id: id.to_string(),
            state: "claimed".into(),
            text: format!("滚动任务-{id}"),
            ..Default::default()
        });
    }
    let buffer = render_column_with(TERM_W, TERM_H, view, vec![]);
    let lines = buffer_lines(&buffer, TERM_W, TERM_H);
    let expanded_compact = compact_lines(&lines);
    let board_row = row_of(&expanded_compact, &lines, "▾ Board");
    let area = probe.area().expect("展开后 BoardPanel 应记录实时区域");
    let targets = probe.targets().expect("展开后 BoardPanel 应记录命中表");
    assert_eq!(
        usize::from(area.y),
        board_row,
        "展开态 LiveArea 行必须与整列渲染行一致：{lines:#?}"
    );
    let composer_row = row_of(&expanded_compact, &lines, "\u{276f}");
    assert_eq!(
        usize::from(area.y + area.height),
        composer_row - 1,
        "展开态 LiveArea 下沿必须紧贴 composer 顶边框：{lines:#?}"
    );
    assert!(crate::kit::mouse_router::over_board(area.x + 2, area.y + 5));
    assert!(!crate::kit::mouse_router::over_board(
        area.x + 2,
        area.bottom()
    ));
    let before = BOARD.state().read().page.offset;
    let scroll = Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: area.x + 2,
        row: area.y + 5,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(
        panel::handle_event(Some(area), &targets, scroll),
        EventResult::Consumed,
        "列表行滚轮命中应被消费"
    );
    let after = BOARD.state().read().page.offset;
    assert!(
        after > before,
        "列表行滚轮下移应推进翻页偏移（before={before}, after={after}）：{lines:#?}"
    );
    let header_scroll = Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: area.x + 2,
        row: area.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(
        panel::handle_event(Some(area), &targets, header_scroll),
        EventResult::Consumed,
        "Board 区域内滚轮事件应被消费"
    );
    assert_eq!(
        BOARD.state().read().page.offset,
        after,
        "标题行滚轮不在列表滚动区间内，不得改变偏移"
    );
}

#[test]
#[serial]
fn mounted_activity_click_routes_to_thread_without_replacing_primary_session() {
    use peri_acp_types::board::{ActivityEvent, Message};
    let _guard = LayoutAtomsGuard::install();
    crate::i18n::init(Some("zh-CN"));
    let probe = BoardProbeGuard::install();
    let mut board = fixture(true);
    board.tab = Tab::Activity;
    board.activity.events.push(ActivityEvent {
        kind: "task.revised".into(),
        task_id: "831".into(),
        actor: Some("local:user:1+reviewer".into()),
        text: "证据缺失".into(),
        ..Default::default()
    });
    let buffer = render_column_with(TERM_W, TERM_H, board, vec![queued_item(0)]);
    let lines = buffer_lines(&buffer, TERM_W, TERM_H);
    let row = row_of(&compact_lines(&lines), &lines, "#831 已打回 reviewer");
    let area = probe.area().unwrap();
    let targets = probe.targets().unwrap();
    let click = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x + 4,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(
        panel::handle_event(Some(area), &targets, click),
        EventResult::Consumed
    );
    let mut thread = BOARD.state().read().clone();
    assert_eq!(thread.tab, Tab::Thread);
    assert_eq!(thread.selected.as_deref(), Some("831"));
    thread.loading = false;
    thread.error = None;
    thread.thread.task = Some(Task {
        id: "831".into(),
        result: Some("新增两条测试".into()),
        ..Default::default()
    });
    thread.thread.messages.push(Message {
        actor: "worker".into(),
        text: "evidence.log".into(),
        ..Default::default()
    });
    let buffer = render_column_with(TERM_W, TERM_H, thread, vec![queued_item(0)]);
    let lines = buffer_lines(&buffer, TERM_W, TERM_H);
    let screen = compact_lines(&lines).join("\n");
    assert!(
        screen.contains("结果·新增两条测试") && screen.contains("evidence.log"),
        "{screen}"
    );
    assert!(
        screen.contains("排队消息-0") && screen.contains('❯'),
        "{screen}"
    );
    assert_eq!(*ACTIVE_SESSION_ID.state().read(), SESSION);
}
