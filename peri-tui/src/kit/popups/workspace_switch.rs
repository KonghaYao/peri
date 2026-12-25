//! The picker only sends a selection after an explicit click on the action.
//! The same rows and button geometry drive layout, keyboard and mouse handling.
use peri_theme::atoms::THEME_ATOM;
use peri_theme::theme::ThemeDefinition;
use peri_tui_components::{
    list::{ListMetrics, ListRowStyles, ListViewport},
    list_nav::{self, ListNavAction},
    overlay::{self, OverlayAction, OverlayActions, OverlayFrame, OverlayHit},
    panel_mouse::{self, AreaTracker},
    text::{truncate_to_width, wrap_by_width},
};
use ratatui_kit::crossterm::event::{Event, KeyEventKind, MouseEventKind};
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::{layout::Rect, style::Style, text::Line};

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

struct Layout {
    rows: Vec<Line<'static>>,
    list: panel_mouse::ListLayout,
    selected: usize,
    primary: Option<Action>,
    controls: OverlayActions,
    action_row: u16,
}

impl Layout {
    fn handle(&self, event: &Event, area: Rect) -> Option<Action> {
        let movement = match event {
            Event::Mouse(mouse) => {
                let inside = overlay::hit(mouse, area);
                if inside == OverlayHit::Outside {
                    return panel_mouse::left_down(mouse).map(|_| Action::Close);
                }
                if inside == OverlayHit::Border {
                    return None;
                }
                if let Some(index) = panel_mouse::hit_item(mouse, area, self.list) {
                    return Some(Action::Select(index));
                }
                if let Some((row, column)) = panel_mouse::left_down(mouse)
                    && row == area.y.saturating_add(self.action_row)
                {
                    return match self.controls.action_at(column.saturating_sub(area.x)) {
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

fn layout(
    theme: &ThemeDefinition,
    area: Rect,
    view: &workspace::ViewState,
    selection: Option<&str>,
    blocked: Option<&str>,
) -> Layout {
    let accent = Style::new().fg(theme.semantic.accent);
    let warning = Style::new().fg(theme.semantic.status.warning);
    let muted = Style::new().fg(theme.semantic.text.muted);
    let styles = ListRowStyles::filled(theme);
    let width = usize::from(area.width);
    let height = area.height.saturating_sub(overlay::BORDER_ROWS);
    let page = view.page.as_deref();
    let active = page.map_or("", |p| p.active_target.as_str());
    let targets = page.map_or(&[][..], |p| p.targets.as_slice());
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
    if let Some(row) = row {
        let destination = format!(
            "→ {} · {} · {}",
            row.target_id,
            workspace::endpoint(row),
            location(row)
        );
        for line in wrap_by_width(&destination, width) {
            footer.push(Line::styled(line, accent));
        }
        if row.start_dir != "." && !row.start_dir.is_empty() {
            let root = format!("{}  {}", i18n::tr("workspace-root"), row.root);
            for line in wrap_by_width(&root, width) {
                footer.push(Line::styled(line, muted));
            }
        }
    }
    if primary == Some(Action::Retry) {
        footer.push(Line::styled(truncate_to_width(&hint, width), style));
    } else {
        for line in wrap_by_width(&hint, width) {
            footer.push(Line::styled(line, style));
        }
    }
    let metrics = ListMetrics::new(1, 1, u16::try_from(footer.len() + 1).unwrap_or(u16::MAX));
    let visible = ListViewport::for_content_rows(height, metrics, targets.len(), selected);
    let mut lines = vec![Line::styled(
        truncate_to_width(
            &format!(
                "{}  {}",
                i18n::tr("workspace-current"),
                view.status_label().unwrap_or_else(|| "…".to_owned())
            ),
            width,
        ),
        muted,
    )];
    for (index, row) in visible.window(targets) {
        let marker = if row.target_id == active {
            "✓"
        } else if Some(row.target_id.as_str()) == proposal {
            "→"
        } else {
            " "
        };
        let label = format!(
            " {marker} {} · {} · {}",
            row.target_id,
            workspace::endpoint(row),
            location(row)
        );
        lines.push(Line::styled(
            truncate_to_width(&label, width),
            styles.choice(row.target_id == active, index == selected),
        ));
    }
    lines.extend(footer);
    let mut list = visible.hit_layout();
    // Do not let Enter submit an unseen / partially clipped destination.
    if lines.len() >= usize::from(height)
        || (primary.is_some() && controls.back.1 > area.width)
        || (visible.visible_items == 0 && primary == Some(Action::Switch))
    {
        primary = None;
        list.visible_items = 0;
        lines = vec![Line::styled(i18n::tr("workspace-small"), warning)];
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
    lines.push(controls.line.clone());
    Layout {
        action_row: lines.len() as u16,
        rows: lines,
        list,
        selected,
        primary,
        controls,
    }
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
    let drawn = hooks.use_hook(AreaTracker::new).rect;
    let area = atoms::POPUP_AREA.get().or(drawn).unwrap_or_default();
    let seen = projection.read().clone();
    let mut rendered = layout(
        &theme.read(),
        area,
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
    let lines = std::mem::take(&mut rendered.rows);

    hooks.use_event_handler(EventScope::Global, EventPriority::High, move |event| {
        if atoms::POPUP_KIND.get() != Some(atoms::PopupKind::WorkspaceSwitch)
            || !matches!(event, Event::Key(_) | Event::Mouse(_))
        {
            return EventResult::Ignored;
        }
        if let Some(action) = rendered.handle(&event, area) {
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
    let frame = OverlayFrame::themed(i18n::tr("workspace-title"), &theme.read());
    super::popup_text_shell(frame, lines)
}

#[cfg(test)]
#[path = "workspace_switch_test.rs"]
mod tests;
