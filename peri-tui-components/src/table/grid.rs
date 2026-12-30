//! A single-line table inside a host-owned ScrollView. Unlike the fixed
//! header in a standalone Table, the grid's borders and header scroll with it.
//! The owner supplies column constraints, selection and application actions.

use peri_theme::theme::ThemeDefinition;
use ratatui::layout::{Constraint, Rect};
use ratatui::style::Style;
use ratatui_kit::components::scroll_view::ScrollViewState;
use ratatui_kit::components::table::{
    HighlightSpacing, RenderTableRow, Table, TableBorderMode, TableColumn, TableProps,
    TableWrapMode,
};
use ratatui_kit::{AnyElement, Element, ElementKey};

use crate::panel_layout::content_rows_for_height;
use crate::scroll_area::reveal_row;

/// View, hit testing and selection scrolling share the grid's row geometry.
pub struct Grid {
    pub element: AnyElement<'static>,
    pub height: u16,
}

impl Grid {
    /// Top border, column labels and separator.
    pub const HEADER: usize = 3;
    const FOOTER: usize = 1;

    fn height_for(count: usize) -> usize {
        count.saturating_add(Self::HEADER + Self::FOOTER)
    }

    /// The host retains keyboard focus. Pass None if the cells already show
    /// the cursor and status colors must not be covered by a row highlight.
    pub fn new<T: Clone + Send + Sync + Unpin + 'static>(
        columns: Vec<TableColumn>,
        rows: Vec<T>,
        render_row: RenderTableRow<T>,
        selected: Option<usize>,
        theme: &ThemeDefinition,
    ) -> Self {
        let height = u16::try_from(Self::height_for(rows.len())).unwrap_or(u16::MAX);
        // Keep the kit's internal selection state separate across different row types.
        let element = Element::<Table<T>> {
            key: ElementKey::user(std::any::TypeId::of::<Table<T>>()),
            props: TableProps {
                columns,
                rows,
                render_row: Some(render_row),
                active: false,
                default_index: selected,
                width: Constraint::Fill(1),
                height: Constraint::Length(height),
                highlight_symbol: None,
                highlight_spacing: HighlightSpacing::Never,
                highlight_style: Some(crate::list::selection_fill(theme)),
                border_mode: TableBorderMode::Grid,
                border_style: Some(Style::new().fg(theme.semantic.border.dim)),
                header_style: Some(Style::new().fg(theme.semantic.text.dim)),
                wrap_mode: TableWrapMode::Truncate,
                cell_padding: 0u16,
                header_separator: true,
                row_separator: false,
                ..Default::default()
            },
        }
        .into_any();
        Self { element, height }
    }

    /// Remove the panel shell and its fixed rows outside the scrolling region.
    #[must_use]
    pub fn body(panel: Rect, header: usize, footer: usize) -> Rect {
        let content = content_rows_for_height(panel.height);
        let before = u16::try_from(header).unwrap_or(u16::MAX).min(content);
        let after = u16::try_from(footer).unwrap_or(u16::MAX);
        Rect {
            y: panel.y.saturating_add(1).saturating_add(before),
            height: content.saturating_sub(before).saturating_sub(after),
            ..panel
        }
    }

    /// Map a screen row after the host has routed the pointer to this view.
    #[must_use]
    pub fn item_at(row: u16, body: Rect, offset: usize, count: usize) -> Option<usize> {
        let local = row.checked_sub(body.y)?;
        if body.is_empty() || local >= body.height {
            return None;
        }
        let item = offset
            .checked_add(local.into())?
            .checked_sub(Self::HEADER)?;
        (item < count).then_some(item)
    }

    pub fn reveal(state: &mut ScrollViewState, selected: usize, count: usize, body: Rect) {
        if count != 0 && !body.is_empty() {
            reveal_row(
                state,
                selected.min(count - 1).saturating_add(Self::HEADER),
                Self::height_for(count),
                body.height.into(),
            );
        }
    }
}
