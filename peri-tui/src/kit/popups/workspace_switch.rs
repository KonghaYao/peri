//! The picker only sends a selection after an explicit click on the action.
//! The same rows and button geometry drive layout, keyboard and mouse handling.
use peri_theme::atoms::THEME_ATOM;
use peri_theme::theme::ThemeDefinition;
use peri_tui_components::{
    list::{ListMetrics, ListRowStyles, ListViewport},
    list_nav::{self, ListNavAction},
    overlay::{self, OverlayAction, OverlayActions, OverlayHit},
    panel_mouse,
    text::{truncate_to_width, wrap_by_width},
};
use ratatui_kit::components::table::{
    HighlightSpacing, RenderTableRow, Table, TableBorderMode, TableCell, TableColumn, TableWrapMode,
};
use ratatui_kit::crossterm::event::{Event, KeyEventKind, MouseEventKind};
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::{
    layout::{Constraint, Direction, Rect},
    style::{Style, Stylize},
    text::Line,
    widgets::{Padding, Paragraph},
};
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

use crate::acp_client::client::execution_targets::Target;
use crate::i18n;
use crate::kit::{atoms, popup_overlay, workspace_switch as workspace};

#[derive(PartialEq, Eq, Debug, Clone, Copy)]
enum Action {
    Select(usize),
    Switch,
    Retry,
    Close,
}

// Border + one column of padding on each side. Grid draws top/header/rule + bottom.
const INSET: u16 = 2;
const GRID_HEAD: u16 = 3;
const GRID_FOOT: u16 = 1;
const MIN_WIDTH: u16 = 32;

struct Layout {
    area: Rect,
    columns: Columns,
    footer: Vec<Line<'static>>,
    table: Vec<TargetRow>,
    list: panel_mouse::ListLayout,
    selected: usize,
    primary: Option<Action>,
    controls: OverlayActions,
    action_row: u16,
}

impl Layout {
    fn handle(&self, event: &Event) -> Option<Action> {
        let area = self.area;
        let movement = match event {
            Event::Mouse(mouse) => {
                let inside = overlay::hit(mouse, area);
                if inside == OverlayHit::Outside {
                    return panel_mouse::left_down(mouse).map(|_| Action::Close);
                }
                if inside == OverlayHit::Border {
                    return None;
                }
                if mouse.column > area.x.saturating_add(INSET)
                    && mouse.column < area.right().saturating_sub(INSET + 1)
                    && let Some(index) = panel_mouse::hit_item(mouse, area, self.list)
                {
                    return Some(Action::Select(index));
                }
                if let Some((row, column)) = panel_mouse::left_down(mouse)
                    && row == area.y.saturating_add(self.action_row)
                {
                    return match self
                        .controls
                        .action_at(column.saturating_sub(area.x + INSET))
                    {
                        Some(OverlayAction::Confirm) => self.primary,
                        Some(OverlayAction::Back) => Some(Action::Close),
                        _ => None,
                    };
                }
                match mouse.kind {
                    MouseEventKind::ScrollUp => ListNavAction::MoveUp,
                    MouseEventKind::ScrollDown => ListNavAction::MoveDown,
                    _ => return None,
                }
            }
            Event::Key(key) if key.kind == KeyEventKind::Press => list_nav::classify_list_nav(key)?,
            _ => return None,
        };
        match movement {
            ListNavAction::MoveUp | ListNavAction::CycleBackward => {
                Some(Action::Select(list_nav::previous_selection(self.selected)))
            }
            ListNavAction::MoveDown | ListNavAction::CycleForward => Some(Action::Select(
                list_nav::next_selection(self.selected, self.list.item_count),
            )),
            ListNavAction::Confirm => self.primary,
            ListNavAction::Cancel => Some(Action::Close),
        }
    }
}

fn location(row: &Target) -> String {
    if row.start_dir.is_empty() || row.start_dir == "." {
        row.root.clone()
    } else {
        format!("{}/{}", row.root.trim_end_matches('/'), row.start_dir)
    }
}

#[derive(Clone)]
struct TargetRow {
    status: String,
    target: String,
    connection: String,
    directory: String,
}

// On narrow terminals the full directory moves under the grid. Ratatui's
// grid reserves one separator per column, one outer edge and two padding cells.
struct Columns {
    target: u16,
    connection: u16,
    directory: u16,
}

impl Columns {
    const STATUS: u16 = 9;

    fn new(width: u16) -> Self {
        let show_dir = width >= 58;
        let available = width.saturating_sub(Self::STATUS + if show_dir { 13 } else { 10 });
        let target = (available / 3).clamp(7, 13);
        let rest = available.saturating_sub(target);
        let connection = if show_dir { (rest / 2).min(17) } else { rest };
        Self {
            target,
            connection,
            directory: rest - connection,
        }
    }

    fn headers(&self) -> Vec<TableColumn> {
        [
            ("workspace-status", Self::STATUS),
            ("workspace-target", self.target),
            ("workspace-connection", self.connection),
            ("workspace-directory", self.directory),
        ]
        .into_iter()
        .filter(|(_, width)| *width > 0)
        .map(|(key, width)| TableColumn::new(Line::from(i18n::tr(key)), Constraint::Length(width)))
        .collect()
    }
}

fn layout(
    theme: &ThemeDefinition,
    screen: Rect,
    view: &workspace::ViewState,
    selection: Option<&str>,
    blocked: Option<&str>,
) -> Layout {
    let accent = Style::new().fg(theme.semantic.accent);
    let warning = Style::new().fg(theme.semantic.status.warning);
    let muted = Style::new().fg(theme.semantic.text.muted);
    let popup = &theme.component.popup;
    let width = screen.width.saturating_sub(4).min(popup.modal_max_width);
    let height = screen.height.saturating_sub(2).min(popup.modal_max_height);
    let inner = width.saturating_sub(INSET * 2);
    let columns = Columns::new(inner);
    let content = height.saturating_sub(overlay::BORDER_ROWS);
    let page = view.page.as_deref();
    let active = page.map_or("", |p| p.active_target.as_str());
    // A failed refresh leaves the last snapshot in memory. Do not present
    // stale rows as selectable, or let a long stale path hide Retry.
    let targets = page
        .filter(|_| view.error.is_none())
        .map_or(&[][..], |p| p.targets.as_slice());
    let proposal = page
        .and_then(|p| p.proposal.as_ref())
        .map(|p| p.target_id.as_str());
    let selected = targets
        .iter()
        .position(|row| selection.or(proposal).unwrap_or(active) == row.target_id)
        .unwrap_or(0);
    let row = targets.get(selected);
    let mut primary = None;
    let (hint, style) = if view.switching {
        (i18n::tr("workspace-switching"), accent)
    } else if view.pending.is_some() {
        (i18n::tr("workspace-reading"), muted)
    } else if let Some(error) = &view.error {
        primary = Some(Action::Retry);
        (error.clone(), warning)
    } else if !page.is_some_and(|p| p.enabled) || targets.len() < 2 {
        (i18n::tr("workspace-disabled"), muted)
    } else if let Some(key) = blocked {
        (i18n::tr(key), warning)
    } else if row.is_some_and(|row| row.target_id != active) {
        primary = Some(Action::Switch);
        (i18n::tr("workspace-keep-history"), muted)
    } else {
        (i18n::tr("workspace-choose"), muted)
    };
    let caption = if primary == Some(Action::Retry) {
        "workspace-retry"
    } else {
        "workspace-confirm"
    };
    let mut controls = overlay::actions(&i18n::tr(caption), &i18n::tr("workspace-cancel"), theme);
    let mut footer = Vec::new();
    let mut detail = |text: String, style| {
        footer.extend(
            wrap_by_width(&text, usize::from(inner))
                .into_iter()
                .map(|s| Line::styled(s, style)),
        );
    };
    if let Some(row) = row {
        let endpoint = workspace::endpoint(row);
        let path = location(row);
        if row.target_id.width() + 2 > usize::from(columns.target)
            || endpoint.width() > usize::from(columns.connection)
        {
            detail(format!("{} · {}", row.target_id, endpoint), accent);
        }
        if path.width() > usize::from(columns.directory) {
            detail(
                format!("{}  {path}", i18n::tr("workspace-directory")),
                accent,
            );
        }
        if row.start_dir != "." && !row.start_dir.is_empty() {
            detail(
                format!("{}  {}", i18n::tr("workspace-root"), row.root),
                muted,
            );
        }
    }
    detail(hint, style);
    // Only reserve spacing when it leaves space for at least one complete row.
    let overhead = if targets.is_empty() {
        0
    } else {
        GRID_HEAD + GRID_FOOT + 1
    };
    if usize::from(content.saturating_sub(overhead)) >= footer.len() + 2 {
        footer.push(Line::default());
    }
    let footer_rows = u16::try_from(footer.len() + 1).unwrap_or(u16::MAX);
    let metrics = ListMetrics::new(GRID_HEAD, 1, GRID_FOOT.saturating_add(footer_rows));
    let visible = ListViewport::for_content_rows(content, metrics, targets.len(), selected);
    let mut list = visible.hit_layout();
    let mut table = Vec::new();
    // No hidden destination or clipped action can be confirmed, even with Enter.
    if inner < MIN_WIDTH
        || footer_rows > content
        || (primary.is_some() && controls.back.1 > inner)
        || (!targets.is_empty() && visible.visible_items == 0)
    {
        primary = None;
        list.visible_items = 0;
        footer = wrap_by_width(&i18n::tr("workspace-small"), inner.into())
            .into_iter()
            .take(usize::from(content.saturating_sub(1)))
            .map(|line| Line::styled(line, warning))
            .collect();
    } else {
        for (index, row) in visible.window(targets) {
            let status = if row.target_id == active {
                format!("✓ {}", i18n::tr("workspace-current"))
            } else if Some(row.target_id.as_str()) == proposal {
                i18n::tr("workspace-suggested")
            } else {
                String::new()
            };
            let marker = if index == selected { "› " } else { "  " };
            table.push(TargetRow {
                status,
                target: truncate_to_width(
                    &format!("{marker}{}", row.target_id),
                    columns.target.into(),
                ),
                connection: truncate_to_width(&workspace::endpoint(row), columns.connection.into()),
                directory: crate::truncate::middle_truncate_by_width(
                    &location(row),
                    columns.directory.into(),
                ),
            });
        }
    }
    if primary.is_none() {
        let back_width = controls.back.1.saturating_sub(controls.back.0);
        controls.confirm = (0, 0);
        controls.back = (2, 2 + back_width);
        controls.line = Line::from(vec![
            "  ".into(),
            controls.line.spans.last().cloned().unwrap_or_default(),
        ]);
    }
    footer.push(controls.line.clone());
    let grid_height = if table.is_empty() {
        0
    } else {
        GRID_HEAD + table.len() as u16 + GRID_FOOT
    };
    let action_row = grid_height + footer.len() as u16;
    let height = height.min(action_row.saturating_add(overlay::BORDER_ROWS));
    let area = Rect::new(
        (screen.width - width) / 2,
        (screen.height - height) / 2,
        width,
        height,
    );
    Layout {
        area,
        columns,
        footer,
        table,
        action_row,
        list,
        selected,
        primary,
        controls,
    }
}

fn dialog(screen: Rect, layout: &mut Layout, theme: &ThemeDefinition) -> AnyElement<'static> {
    let popup = theme.component.popup;
    let area = layout.area;
    let columns = layout.columns.headers();
    let selected = layout.selected.saturating_sub(layout.list.scroll_start);
    let rows = std::mem::take(&mut layout.table);
    let grid_height = GRID_HEAD + rows.len() as u16 + GRID_FOOT;
    let range = (!rows.is_empty() && rows.len() < layout.list.item_count).then(|| {
        let start = layout.list.scroll_start;
        Line::from(format!(
            " {}–{} / {} ",
            start + 1,
            start + rows.len(),
            layout.list.item_count
        ))
        .fg(theme.semantic.text.muted)
        .right_aligned()
    });
    let render: RenderTableRow<TargetRow> = Arc::new(|row, _| {
        [&row.status, &row.target, &row.connection, &row.directory]
            .into_iter()
            .map(|cell| TableCell::new(Line::from(cell.clone())))
            .collect()
    });
    let border = Style::new().fg(theme.semantic.border.dim);
    let footer = Paragraph::new(std::mem::take(&mut layout.footer));
    let title = Line::from(format!(" {} ", i18n::tr("workspace-title")))
        .fg(popup.action_primary)
        .bold()
        .centered();
    // Clear the whole previous frame, including both sides of the dialog and
    // any cells vacated when a long selection is replaced by a shorter one.
    element!(
        Positioned(x: 0u16, y: 0u16, width: screen.width, height: screen.height, clear: true) {
            Positioned(x: area.x, y: area.y, width: area.width, height: area.height) {
                Border(
                    flex_direction: Direction::Vertical,
                    width: Constraint::Fill(1), height: Constraint::Fill(1),
                    padding: Padding::horizontal(1),
                    top_title: Some(title),
                    bottom_title: range,
                    border_style: Style::new().fg(popup.border),
                    style: Style::new().fg(theme.semantic.text.primary).bg(popup.bg),
                ) {
                    if !rows.is_empty() {
                        Table<TargetRow>(
                            columns: columns, rows: rows, render_row: Some(render),
                            active: false, default_index: Some(selected),
                            width: Constraint::Fill(1), height: Constraint::Length(grid_height),
                            highlight_symbol: None, highlight_spacing: HighlightSpacing::Never,
                            highlight_style: Some(ListRowStyles::filled(theme).row(true).label),
                            row_style: Some(Style::new().fg(theme.semantic.text.primary)),
                            border_mode: TableBorderMode::Grid,
                            border_style: Some(border), horizontal_line_style: Some(border),
                            header_style: Some(Style::new().fg(theme.semantic.text.muted).bold()),
                            wrap_mode: TableWrapMode::Truncate, cell_padding: 1u16,
                            header_separator: true, row_separator: false,
                        )
                    }
                    Text(text: footer)
                }
            }
        }
    )
    .into()
}

#[component]
pub fn WorkspaceSwitchPopup(mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let theme = hooks.use_atom(&THEME_ATOM);
    let _lang = hooks.use_atom(&atoms::LANG_VERSION);
    let projection = hooks.use_atom(&workspace::VIEW);
    let _loading = hooks.use_atom(&atoms::ACP_STATE);
    let _tasks = hooks.use_atom(&atoms::BG_DISPLAY);
    let _suspended = hooks.use_atom(&workspace::SUSPENDED);
    let _queue = hooks.use_atom(&crate::kit::steer_state::STEERS);
    let _buffer = hooks.use_atom(&atoms::INPUT_BUFFER);
    let _draft = hooks.use_atom(&atoms::INPUT_SNAPSHOT);
    let selection = hooks.use_state(|| None::<String>);
    let (width, height) = hooks.use_terminal_size();
    let screen = Rect::new(0, 0, width, height);
    let seen = projection.read().clone();
    let mut rendered = layout(
        &theme.read(),
        screen,
        &seen,
        selection.read().as_deref(),
        if workspace::busy() {
            Some("workspace-busy")
        } else if workspace::has_draft_mentions() {
            Some("workspace-draft-mentions")
        } else {
            None
        },
    );
    let popup = dialog(screen, &mut rendered, &theme.read());

    hooks.use_event_handler(EventScope::Global, EventPriority::High, move |event| {
        if atoms::POPUP_KIND.get() != Some(atoms::PopupKind::WorkspaceSwitch)
            || !matches!(event, Event::Key(_) | Event::Mouse(_))
        {
            return EventResult::Ignored;
        }
        if let Some(action) = rendered.handle(&event) {
            match action {
                Action::Select(index) => {
                    if let Some(row) = seen.page.as_ref().and_then(|p| p.targets.get(index)) {
                        *selection.write() = Some(row.target_id.clone());
                    }
                }
                Action::Switch => workspace::submit(&seen, rendered.selected),
                Action::Retry => workspace::refresh(),
                Action::Close => {
                    popup_overlay::close_popup();
                }
            }
        }
        EventResult::Consumed
    });
    popup
}

#[cfg(test)]
#[path = "workspace_switch_test.rs"]
mod tests;
