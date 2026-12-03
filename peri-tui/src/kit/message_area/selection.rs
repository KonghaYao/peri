//! 文本选区 + 折行映射：wrap_map 构建、视觉→逻辑行转换、选区提取、剪贴板复制。

#[cfg(test)]
use std::cmp::Ordering;
use std::sync::Arc;
use std::time::Duration;

use crate::kit::message_area::grid::GridSpec;
use crate::kit::text_selection::{SelectionAnchor, TextSelection};
use peri_tui_components::selection::{
    SelectionPoint, line_byte_range, line_plain_text, wrap_row_byte_starts,
};
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::widgets::{Paragraph, Wrap};

// ── wrap_map 类型 ──────────────────────────────────────────────────────────

/// 折行映射条目：逻辑行索引 + 该逻辑行占据的视觉行范围 [visual_start, visual_end)。
/// [Scheme D] slot_index 标识该逻辑行所属的 VmCacheSlot，替换全局 core_lines_arc 索引。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WrappedLineInfo {
    pub(crate) logical_idx: usize,
    pub(crate) visual_start: usize,
    pub(crate) visual_end: usize,
    pub(crate) slot_index: usize,
}

/// 为 all_lines 构建视觉行→逻辑行映射。
/// 返回 (total_visual_rows, wrap_map)。wrap_map 按 visual_start 升序排列，可二分查找。
pub(crate) fn build_wrap_map(lines: &[Line<'static>], width: u16) -> (usize, Vec<WrappedLineInfo>) {
    #[cfg(test)]
    crate::kit::acp_bridge::observe_perf(
        crate::kit::acp_bridge::PerfCounter::WrapRecalculatedLines,
        lines.len() as u64,
    );
    let mut wrap_map = Vec::with_capacity(lines.len());
    let mut visual_row = 0usize;
    {
        let iteration_items = lines.iter().enumerate();
        for (idx, line) in iteration_items {
            // UTF-8 byte length is an upper bound on terminal cells, including
            // wide glyphs and combined graphemes. A line this short is one row
            // without cloning its spans or allocating ratatui's word wrapper.
            let bytes: usize = line.spans.iter().map(|span| span.content.len()).sum();
            // 字节数超限不等于显示宽度超限（CJK 3 字节/2 列）：先比一次显示宽度，
            // 让「正好放得下」的长行（例如宽表的每一行）跳过 Paragraph 折行计算。
            let rows = if width == 0 || bytes <= usize::from(width) {
                1
            } else {
                let cells = line.width();
                if cells <= usize::from(width) {
                    1
                } else {
                    Paragraph::new(line.clone())
                        .wrap(Wrap { trim: false })
                        .line_count(width)
                        .max(1)
                }
            };
            wrap_map.push(WrappedLineInfo {
                logical_idx: idx,
                visual_start: visual_row,
                visual_end: visual_row + rows,
                slot_index: 0,
            });
            visual_row += rows;
        }
    }
    (visual_row, wrap_map)
}

#[derive(Debug, Clone)]
struct SlotLinePart {
    lines: Arc<Vec<Line<'static>>>,
    start: usize,
    end: usize,
}

#[derive(Debug, Clone)]
enum SlotRows {
    Single(Arc<Vec<Line<'static>>>),
    Composite {
        parts: Vec<SlotLinePart>,
        prefix: Vec<usize>,
    },
}

impl SlotRows {
    fn new(
        mutable: Arc<Vec<Line<'static>>>,
        overlay: Option<(usize, Vec<Arc<Vec<Line<'static>>>>)>,
    ) -> Self {
        let Some((stable_start, stable)) = overlay.filter(|(_, parts)| !parts.is_empty()) else {
            return Self::Single(mutable);
        };
        let mut parts = Vec::with_capacity(stable.len() + 2);
        let split = stable_start.min(mutable.len());
        parts.push(SlotLinePart {
            lines: Arc::clone(&mutable),
            start: 0,
            end: split,
        });
        let stable_len = stable.iter().map(|lines| lines.len()).sum::<usize>();
        let suffix_start = split.saturating_add(stable_len).min(mutable.len());
        parts.extend(stable.into_iter().map(|lines| {
            let end = lines.len();
            SlotLinePart {
                lines,
                start: 0,
                end,
            }
        }));
        parts.push(SlotLinePart {
            end: mutable.len(),
            lines: mutable,
            start: suffix_start,
        });
        let mut prefix = Vec::with_capacity(parts.len() + 1);
        let mut total = 0;
        prefix.push(total);
        for part in &parts {
            total += part.end - part.start;
            prefix.push(total);
        }
        Self::Composite { parts, prefix }
    }
}

#[derive(Debug, Clone)]
pub(super) struct SlotLines {
    rows: SlotRows,
    genui_ranges: Vec<std::ops::Range<usize>>,
    copy_button_row: Option<usize>,
    /// 展开的正文空档组：成员标题逻辑行 → 成员 FoldKey（单击热区来源）。
    fold_hits: Arc<Vec<(usize, crate::kit::tui_render_unit::FoldKey)>>,
}

impl SlotLines {
    pub(super) fn from_entry(entry: &crate::kit::entry_render_cache::EntryRenderCache) -> Self {
        let markdown = entry.markdown_lines();
        Self {
            rows: SlotRows::new(Arc::clone(entry.lines()), markdown.stable_overlay()),
            genui_ranges: markdown.genui_ranges.clone(),
            copy_button_row: entry.copy_button().map(|button| button.logical_idx),
            fold_hits: Arc::clone(entry.fold_hits()),
        }
    }

    #[cfg(test)]
    pub(super) fn single(lines: Arc<Vec<Line<'static>>>) -> Self {
        Self::composite(lines, 0, Vec::new())
    }

    #[cfg(test)]
    pub(super) fn composite(
        mutable: Arc<Vec<Line<'static>>>,
        start: usize,
        stable: Vec<Arc<Vec<Line<'static>>>>,
    ) -> Self {
        Self {
            rows: SlotRows::new(mutable, Some((start, stable))),
            genui_ranges: Vec::new(),
            copy_button_row: None,
            fold_hits: Arc::default(),
        }
    }

    #[must_use]
    pub(super) fn len(&self) -> usize {
        match &self.rows {
            SlotRows::Single(lines) => lines.len(),
            SlotRows::Composite { prefix, .. } => *prefix.last().unwrap_or(&0),
        }
    }

    #[cfg(test)]
    pub(super) fn with_fold_hits(
        mut self,
        hits: Arc<Vec<(usize, crate::kit::tui_render_unit::FoldKey)>>,
    ) -> Self {
        self.fold_hits = hits;
        self
    }

    pub(super) fn fold_hits(&self) -> &Arc<Vec<(usize, crate::kit::tui_render_unit::FoldKey)>> {
        &self.fold_hits
    }

    pub(super) fn is_genui_line(&self, logical: usize) -> bool {
        super::render::is_genui_line(&self.genui_ranges, logical)
    }

    pub(super) fn retained_metadata_bytes(&self) -> usize {
        let rows = match &self.rows {
            SlotRows::Single(_) => 0,
            SlotRows::Composite { parts, prefix } => {
                parts.capacity() * std::mem::size_of::<SlotLinePart>()
                    + prefix.capacity() * std::mem::size_of::<usize>()
            }
        };
        // Shared line buffers and fold hits are charged by the owning render entry.
        rows + self.genui_ranges.capacity() * std::mem::size_of::<std::ops::Range<usize>>()
    }

    pub(super) fn get(&self, logical: usize) -> Option<&Line<'static>> {
        match &self.rows {
            SlotRows::Single(lines) => lines.get(logical),
            SlotRows::Composite { parts, prefix } => {
                let index = prefix
                    .partition_point(|&start| start <= logical)
                    .saturating_sub(1);
                let part = parts.get(index)?;
                part.lines.get(part.start + (logical - prefix[index]))
            }
        }
    }

    pub(super) fn line(&self, logical: usize) -> Option<&Line<'static>> {
        self.get(logical)
    }
}

#[cfg(test)]
impl Default for SlotLines {
    fn default() -> Self {
        Self::single(Arc::default())
    }
}

#[cfg(test)]
impl From<Arc<Vec<Line<'static>>>> for SlotLines {
    fn from(lines: Arc<Vec<Line<'static>>>) -> Self {
        Self::single(lines)
    }
}

/// Focus occupies the outer gutter across the entry on either surface. A literal
/// marker survives the root NO_COLOR pass when the background color is stripped.
pub(crate) fn mark_entry_focus(
    line: &mut Line<'static>,
    color: bool,
    background: ratatui_kit::ratatui::style::Color,
) {
    use ratatui_kit::ratatui::{style::Style, text::Span};
    if let Some(first) = line.spans.first_mut()
        && first.content.as_ref() == " "
        && first.style == Style::default()
    {
        *first = Span::styled(
            if color { " " } else { "|" },
            Style::default().bg(background),
        );
    }
}

pub(super) use super::transcript_index::SlotIndex;

#[derive(Debug, Clone, Copy)]
pub(crate) struct SlotLookup {
    pub(crate) slot_index: usize,
    pub(crate) local_logical: usize,
    pub(super) global_logical: usize,
    pub(super) global_visual_start: usize,
    pub(super) global_visual_end: usize,
}

#[cfg(test)]
pub(crate) fn run_synthetic_slot_index(slots: usize) -> (usize, usize) {
    let lines = (0..slots)
        .map(|slot| Arc::new(vec![Line::from(format!("slot-{slot}"))]))
        .collect::<Vec<_>>();
    let maps = (0..slots)
        .map(|_| {
            Arc::new(vec![WrappedLineInfo {
                logical_idx: 0,
                visual_start: 0,
                visual_end: 1,
                slot_index: 0,
            }])
        })
        .collect();
    let index = SlotIndex::new(lines, maps);
    (index.slot_count() + 1, index.slot_count() + 1)
}

/// 拼接多个 VM 的 wrap_map：仅保留为新索引的测试 reference。
#[cfg(test)]
pub(super) fn concat_wrap_maps(
    slots: &[(&[WrappedLineInfo], usize, usize)],
) -> Vec<WrappedLineInfo> {
    let total: usize = slots.iter().map(|(wm, _, _)| wm.len()).sum();
    #[cfg(test)]
    {
        crate::kit::acp_bridge::observe_perf(
            crate::kit::acp_bridge::PerfCounter::AggregateAllocation,
            1,
        );
        crate::kit::acp_bridge::observe_perf(
            crate::kit::acp_bridge::PerfCounter::AggregateCopiedItems,
            total as u64,
        );
    }
    let mut result = Vec::with_capacity(total);
    let mut visual_offset = 0usize;
    for (wm, lines_start, slot_index) in slots {
        for entry in wm.iter() {
            result.push(WrappedLineInfo {
                logical_idx: entry.logical_idx + lines_start,
                visual_start: entry.visual_start + visual_offset,
                visual_end: entry.visual_end + visual_offset,
                slot_index: *slot_index,
            });
        }
        visual_offset += wm.last().map(|e| e.visual_end).unwrap_or(0);
    }
    result
}

/// 二分查找：视觉行 → 逻辑行索引。
#[cfg(test)]
pub(super) fn visual_to_logical(visual_row: usize, wrap_map: &[WrappedLineInfo]) -> Option<usize> {
    let vr = visual_row;
    match wrap_map.binary_search_by(|entry| {
        if vr < entry.visual_start {
            Ordering::Greater
        } else if vr >= entry.visual_end {
            Ordering::Less
        } else {
            Ordering::Equal
        }
    }) {
        Ok(idx) => Some(wrap_map[idx].logical_idx),
        Err(_) => None,
    }
}

// ── 选区起点的稳定身份（历史前插后重定位）────────────────────────────────

/// 记录选区起点所在渲染单元的稳定 token + 单元内偏移。
///
/// 索引没有 canonical items（测试索引 / 首帧）或起点落在 footer 时返回 `None`：
/// 此时退回纯视觉坐标，结构变化无法保护。
pub(super) fn capture_selection_anchor(
    index: &SlotIndex,
    visual: (usize, u16),
) -> Option<SelectionAnchor> {
    let items = index.canonical_items()?;
    let lookup = index.visual_lookup(visual.0)?;
    let vm = items.get(lookup.slot_index)?;
    let start = index.slot_visual_start(lookup.slot_index)?;
    let token = super::window_identity_token(vm);
    Some(SelectionAnchor {
        unit_kind: token.kind,
        unit_hash: token.hash,
        row_offset: visual.0.saturating_sub(start),
        column: visual.1,
    })
}

/// 按稳定身份在新索引里解析选区起点视觉行。
///
/// 身份不存在 / 出现多次（歧义）/ 单元变矮导致偏移越界 → `None`（明确取消，
/// 不把旧行号解释成新内容）。
pub(super) fn resolve_selection_anchor(
    index: &SlotIndex,
    anchor: &SelectionAnchor,
) -> Option<usize> {
    let items = index.canonical_items()?;
    let mut hit: Option<usize> = None;
    {
        let iteration_items = items.iter().enumerate();
        for (slot, vm) in iteration_items {
            let token = super::window_identity_token(vm);
            if token.kind == anchor.unit_kind && token.hash == anchor.unit_hash {
                if hit.is_some() {
                    return None;
                }
                hit = Some(slot);
            }
        }
    }
    let (start, end) = index.slot_visual_range(hit?)?;
    let row = start.checked_add(anchor.row_offset)?;
    (row < end).then_some(row)
}

/// 拖拽/释放时把带身份的起点重定位到当前索引。
pub(super) enum AnchorResolution {
    /// 没有稳定身份：保持纯视觉坐标。
    NotAnchored,
    /// 已按身份写回 `selection.start`。
    Resolved,
    /// 身份在新窗口里认不出：选区应明确取消。
    Lost,
}

pub(super) fn relocate_selection_start(
    index: &SlotIndex,
    selection: &mut TextSelection,
) -> AnchorResolution {
    let Some(anchor) = selection.anchor.clone() else {
        return AnchorResolution::NotAnchored;
    };
    match resolve_selection_anchor(index, &anchor) {
        Some(row) => {
            selection.start = Some((row, anchor.column));
            AnchorResolution::Resolved
        }
        None => AnchorResolution::Lost,
    }
}

/// 渲染/提取共用的选区边界：起点优先按稳定身份解析，终点保持视觉坐标。
pub(super) fn resolved_bounds(
    index: &SlotIndex,
    selection: &TextSelection,
) -> Option<((usize, u16), (usize, u16))> {
    let (sr, sc) = match (&selection.anchor, selection.start) {
        (Some(anchor), _) => (resolve_selection_anchor(index, anchor)?, anchor.column),
        (None, Some(start)) => start,
        (None, None) => return None,
    };
    let (er, ec) = selection.end?;
    Some(if (sr, sc) <= (er, ec) {
        ((sr, sc), (er, ec))
    } else {
        ((er, ec), (sr, sc))
    })
}

// ── 字符级高亮 ────────────────────────────────────────────────────────────

/// Resolve selected rows once per surface. Highlighting consumes the same canonical lines
/// and wrap map as semantic extraction, even when a resize precedes the next mouse event.
pub(crate) struct SelectionPaint {
    bounds: Option<((usize, u16), (usize, u16))>,
    width: u16,
    style: Style,
}

impl SelectionPaint {
    pub(crate) fn new(
        index: &SlotIndex,
        selected: &TextSelection,
        width: u16,
        color: bool,
        background: ratatui_kit::ratatui::style::Color,
    ) -> Self {
        let bounds = resolved_bounds(index, selected).and_then(|((sr, sc), (er, ec))| {
            let disabled = std::env::var("PERI_NO_HIGHLIGHT")
                .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
            let last_row = index.total_visual().checked_sub(1)?;
            (!disabled).then_some(((sr.min(last_row), sc), (er.min(last_row), ec)))
        });
        Self {
            bounds,
            width,
            style: selection_style(background, !color),
        }
    }

    pub(crate) fn line(&self, row: &SlotLookup, line: &Line<'static>) -> Line<'static> {
        let Some(((sr, sc), (er, ec))) = self.bounds else {
            return line.clone();
        };
        if row.global_visual_end <= sr || row.global_visual_start > er {
            return line.clone();
        }
        let entry = WrappedLineInfo {
            logical_idx: row.global_logical,
            visual_start: row.global_visual_start,
            visual_end: row.global_visual_end,
            slot_index: row.slot_index,
        };
        highlight_line_in_selection(line, &entry, sr, er, sc, ec, self.width, self.style)
    }
}

/// Release ends the drag on both surfaces. Cancel an obsolete anchor rather than copying
/// text from the entry that happens to occupy its old row.
pub(super) fn finish_drag(
    index: &SlotIndex,
    selected: &mut TextSelection,
    point: (usize, u16),
    width: u16,
    items: Option<&im::Vector<crate::kit::tui_render_unit::TuiRenderUnit>>,
    grid: Option<GridSpec>,
) -> Option<String> {
    let text = if matches!(
        relocate_selection_start(index, selected),
        AnchorResolution::Lost
    ) {
        None
    } else {
        super::scroll::selection_bounds_on_release(selected, point).and_then(|(start, end)| {
            extract_visual_range_index(index, start, end, width, items, grid)
        })
    };
    selected.clear();
    text
}

pub(super) fn selection_style(
    background: ratatui_kit::ratatui::style::Color,
    no_color: bool,
) -> Style {
    if no_color {
        Style::default().add_modifier(ratatui_kit::ratatui::style::Modifier::REVERSED)
    } else {
        Style::default().bg(background)
    }
}

/// 根据选区高亮单条逻辑行（字符级精度）。
///
/// 调用方已经确保该逻辑行 `li` 在选区 `[first_logical, last_logical]` 内，
/// 通过 `wrap_map.get(li)` 取该行的 `WrappedLineInfo`（含 visual_start/visual_end）。
/// 函数计算该行被选中的 byte 范围 `[b_start, b_end)`，按 byte 范围拆分 spans，
/// 对落在范围内的字符 span 追加 `sel_style`。
///
/// - **首行**（sel_sr 落在该行视觉范围内）：起始 byte = sr_off 行内 col sc
/// - **末行**（sel_er 落在该行视觉范围内）：结束 byte = er_off 行内 col ec
/// - **中间行**（既不是首行也不是末行）：整行高亮 byte = [0, plain.len())
/// - **首+末同行**：byte 范围 = [sr_off 行内 sc, er_off 行内 ec]
///
/// [Why style 而非固定背景色] NO_COLOR 模式由 AppShell 根 hook 在整帧绘制后
/// 剥离所有颜色；选区必须能改用 `REVERSED` 等非颜色 modifier（F3）。
///
/// [Why] 旧实现是整逻辑行高亮（粗粒度），与字符级复制提取不一致——用户看到的高亮
/// 范围比实际复制内容大。改为字符级后高亮范围 = 复制范围，与终端鼠标拖拽选择一致。
/// sel_sr/sel_er 为视觉行（usize，内容可超 65535 视觉行），sel_sc/sel_ec 为视觉列（u16）。
#[allow(clippy::too_many_arguments)]
pub(super) fn highlight_line_in_selection(
    line: &Line<'static>,
    entry: &WrappedLineInfo,
    sel_sr: usize,
    sel_er: usize,
    sel_sc: u16,
    sel_ec: u16,
    width: u16,
    sel_style: Style,
) -> Line<'static> {
    let plain = line_plain_text(line);
    let row_starts = wrap_row_byte_starts(line, &plain, width);
    let Some(range) = line_byte_range(
        &plain,
        &row_starts,
        entry.visual_start..entry.visual_end,
        SelectionPoint::new(sel_sr, sel_sc),
        SelectionPoint::new(sel_er, sel_ec),
    ) else {
        return line.clone();
    };
    split_line_spans_by_byte_range(line, range.start, range.end, sel_style)
}

/// 按字节范围 `[b_start, b_end)` 拆分 line 的 spans，对落在范围内的字符追加 `sel_style`。
///
/// 该函数处理三种情况：
/// - span 完全在范围外：原样保留
/// - span 完全在范围内：整个 span 应用 sel_style
/// - span 部分重叠：拆成前/中/后三段，仅中间段应用 sel_style
fn split_line_spans_by_byte_range(
    line: &Line<'static>,
    b_start: usize,
    b_end: usize,
    sel_style: Style,
) -> Line<'static> {
    use ratatui_kit::ratatui::text::Span;

    let mut cur = 0usize;
    let spans: Vec<Span<'static>> = line
        .spans
        .iter()
        .flat_map(|s| {
            let len = s.content.len();
            let end = cur + len;
            let overlap_start = cur.max(b_start);
            let overlap_end = end.min(b_end);
            let base = cur;
            cur = end;

            if overlap_start >= overlap_end {
                vec![Span::styled(s.content.clone(), s.style)]
            } else if overlap_start == base && overlap_end == end {
                vec![Span::styled(s.content.clone(), s.style.patch(sel_style))]
            } else {
                let mut parts: Vec<Span<'static>> = Vec::new();
                let raw: &str = s.content.as_ref();
                if overlap_start > base {
                    parts.push(Span::styled(
                        raw[..overlap_start - base].to_string(),
                        s.style,
                    ));
                }
                let mid_start = overlap_start - base;
                let mid_end = overlap_end - base;
                parts.push(Span::styled(
                    raw[mid_start..mid_end].to_string(),
                    s.style.patch(sel_style),
                ));
                if overlap_end < end {
                    parts.push(Span::styled(raw[mid_end..].to_string(), s.style));
                }
                parts
            }
        })
        .collect();
    Line::from(spans)
}

// ── 剪贴板复制 ────────────────────────────────────────────────────────────

pub(super) fn copy_to_clipboard(text: String) {
    std::thread::spawn(move || {
        let result = crate::kit::clipboard::copy_text(&text);
        match result {
            Ok(()) => mark_copy_message(text.chars().count()),
            Err(error) => tracing::error!(error = ?error, "Failed to copy text to clipboard"),
        }
    });
}

pub(super) fn mark_copy_message(char_count: usize) {
    COPY_CHAR_COUNT.set(char_count);
    COPY_MESSAGE_UNTIL.set(Some(peri_time::monotonic_now() + Duration::from_secs(2)));
}

/// 从逻辑行中按视觉坐标精确提取选中文本（字符级精度）。
///
/// 每个视觉行的起始 byte 偏移由组件的 `wrap_row_byte_starts` 从真实
/// `Paragraph` 渲染结果推导，避免"width×k"假设在 CJK 文本上累积偏移。
/// 行内列号再由组件的字素切片换算，二者共享同一套宽度语义，保证选区高亮范围
/// 与复制结果一致。
///
/// [TRAP] 选区可能超出 core 范围（footer 区域无 wrap_map）——clamp 到 wrap_map
/// 末尾，确保 footer 行的 visual_to_logical 不返回 None 导致整个提取失败。
/// [Scheme D] 通过 slot_arcs + slot_offsets 按需从 slot 中解析行，不再依赖全量 lines 切片。
/// vis_start/vis_end 为视觉坐标：行 usize（内容可超 65535 视觉行）、列 u16。
///
/// [D3 §9] 语义复制剥离：`view_models`/`grid` 提供时，对每行调用
/// `render::semantic_line_text` 取语义文本（无前缀 chrome/符号/行号）——
/// 完整行直接用语义全文；首/末部分选择行把列范围映射到语义文本上
/// （`plain.find(semantic)` 定位；重建行（tool header）定位失败时回退原始
/// 提取）。`view_models` 为 None 时保持既有行为（列模拟不侵入，剥离只发生
/// 在提取层——wrap_row_byte_starts / 高亮列模型零改动）。
#[allow(clippy::too_many_arguments)] // 选区提取参数组（与既有调用链签名一致）
pub(super) fn extract_visual_range_index(
    index: &SlotIndex,
    vis_start: (usize, u16),
    vis_end: (usize, u16),
    width: u16,
    view_models: Option<&im::Vector<crate::kit::tui_render_unit::TuiRenderUnit>>,
    grid: Option<GridSpec>,
) -> Option<String> {
    let env = index
        .render_inputs()
        .map(|(_, env)| env.clone())
        .unwrap_or_else(crate::kit::entry_render_cache::RenderEnv::current);
    let ((sr, sc), (er, ec)) = if vis_start <= vis_end {
        (vis_start, vis_end)
    } else {
        (vis_end, vis_start)
    };
    // Clamp sr/er 到 core 视觉范围内（footer 区域无映射，避免 None）
    let max_visual = index.total_visual().saturating_sub(1);
    let sr = sr.min(max_visual);
    let er = er.min(max_visual);
    let first_logical = index.visual_lookup(sr)?.global_logical;
    let last_logical = index.visual_lookup(er)?.global_logical;
    let first = first_logical.min(last_logical);
    let last = first_logical.max(last_logical);

    let mut parts: Vec<String> = Vec::new();
    let mut materialized: Option<(usize, Arc<SlotLines>)> = None;
    for li in first..=last {
        let lookup = index.logical_lookup(li)?;
        let entry = WrappedLineInfo {
            logical_idx: li,
            visual_start: lookup.global_visual_start,
            visual_end: lookup.global_visual_end,
            slot_index: lookup.slot_index,
        };
        let local_idx = lookup.local_logical;
        if materialized
            .as_ref()
            .is_none_or(|(slot, _)| *slot != lookup.slot_index)
        {
            materialized = Some((lookup.slot_index, index.materialize(lookup.slot_index)?));
        }
        let slot_lines = &materialized.as_ref()?.1;
        let line = slot_lines.line(local_idx)?;
        let vm = view_models.and_then(|items| items.get(entry.slot_index));
        // The standalone Markdown action is UI chrome. Error-copy targets share a
        // text-bearing tool header instead, which must remain selectable.
        if slot_lines.is_genui_line(local_idx)
            || (slot_lines.copy_button_row == Some(local_idx)
                && matches!(
                    vm,
                    Some(crate::kit::tui_render_unit::TuiRenderUnit::TuiAssistantBubble(_))
                ))
        {
            continue;
        }
        let plain = line_plain_text(line);
        // 台阶行（§6 ` ╰─╮` / ` ╭─╯`）是纯结构 chrome——整行跳过，既不进入
        // 复制文本也不为其保留空行。
        if super::render::is_step_row(line) {
            continue;
        }
        // 过程区转场台阶由 render 层插入 slot 行首（§6）：其后各行的语义索引
        // 顺延 1——`semantic_line_text` 的变体分派按「VM 自身行序」定位
        // tool header / 子 agent 工具行。
        let step_offset = usize::from(
            materialized
                .as_ref()
                .and_then(|(_, lines)| lines.line(0))
                .is_some_and(super::render::is_step_row),
        );
        // [D3 §9] 语义文本（无 UI chrome）——仅提取层替换，列模拟仍基于 plain。
        // [Fix §15] 传入已渲染行而非重渲染 VM：slot 行与渲染缓存同源，
        // 避免 N 行选区 × N 次全量 markdown 解析（旧实现每行新建缓存重渲染）。
        let semantic: Option<(String, usize)> = vm
            .and_then(|vm| {
                grid.and_then(|g| {
                    super::render::semantic_line_text(
                        &env,
                        vm,
                        local_idx.saturating_sub(step_offset),
                        line,
                        &g,
                    )
                })
            })
            .map(|sem| {
                // 语义文本在 plain 中的定位（重建行如 tool header 可能不是
                // 连续子串——find 失败时映射回退原始提取）。
                let p = plain.find(sem.as_str()).unwrap_or(0);
                (sem, p)
            });
        // 中间逻辑行（完整选中）：直接用语义全文。空行也是选区的一部分，
        // 不能因 `line_byte_range` 返回 None 而跳过（否则 "a\n\nb" 变 "a\nb"）。
        if li != first && li != last {
            match &semantic {
                Some((sem, _)) => parts.push(sem.clone()),
                None => parts.push(plain),
            }
            continue;
        }
        // 每个视觉行在该逻辑行 plain text 中的 byte 起始偏移（仅首/末行需要）。
        let row_starts = wrap_row_byte_starts(line, &plain, width);
        // 首/末行取端点列。
        let Some(range) = line_byte_range(
            &plain,
            &row_starts,
            entry.visual_start..entry.visual_end,
            SelectionPoint::new(sr, sc),
            SelectionPoint::new(er, ec),
        ) else {
            continue;
        };
        parts.push(map_slice_to_semantic(
            &plain,
            range.start,
            range.end,
            semantic.as_ref(),
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn extract_visual_range(
    slots: &[Arc<Vec<Line<'static>>>],
    slot_offsets: &[usize],
    wrap_map: &[WrappedLineInfo],
    vis_start: (usize, u16),
    vis_end: (usize, u16),
    width: u16,
    view_models: Option<&im::Vector<crate::kit::tui_render_unit::TuiRenderUnit>>,
    grid: Option<GridSpec>,
) -> Option<String> {
    let mut visual_start = 0usize;
    let local_maps = slots
        .iter()
        .enumerate()
        .map(|(slot, _)| {
            let logical_start = slot_offsets.get(slot).copied().unwrap_or(0);
            let first_visual = visual_start;
            let entries: Vec<_> = wrap_map
                .iter()
                .filter(|entry| entry.slot_index == slot)
                .map(|entry| WrappedLineInfo {
                    logical_idx: entry.logical_idx.saturating_sub(logical_start),
                    visual_start: entry.visual_start.saturating_sub(first_visual),
                    visual_end: entry.visual_end.saturating_sub(first_visual),
                    slot_index: 0,
                })
                .collect();
            visual_start = entries.last().map_or(first_visual, |entry| {
                first_visual.saturating_add(entry.visual_end)
            });
            Arc::new(entries)
        })
        .collect();
    let index = SlotIndex::new(slots.to_vec(), local_maps);
    extract_visual_range_index(&index, vis_start, vis_end, width, view_models, grid)
}

/// [D3 §9] 把 plain 的 byte 片段 [b0..b1) 映射到语义文本上。
///
/// 语义文本是 plain 去掉前缀 chrome 的结果（连续子串）时偏移直接换算；
/// 重建行（tool header）或定位失败时回退原始片段（部分选择边界场景）。
fn map_slice_to_semantic(
    plain: &str,
    b0: usize,
    b1: usize,
    semantic: Option<&(String, usize)>,
) -> String {
    let Some((sem, p)) = semantic else {
        return plain[b0..b1].to_string();
    };
    if *p == 0 && !plain.starts_with(sem.as_str()) && !sem.is_empty() {
        // find 定位失败（semantic 非 plain 子串）——回退原始提取。
        return plain[b0..b1].to_string();
    }
    let s0 = b0.saturating_sub(*p).min(sem.len());
    let e0 = b1.saturating_sub(*p).min(sem.len());
    if s0 >= e0 {
        String::new()
    } else {
        sem[s0..e0].to_string()
    }
}

// ── 测试 ─────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "selection_test.rs"]
mod tests;

#[cfg(test)]
#[path = "selection_grapheme_test.rs"]
mod grapheme_tests;

#[cfg(test)]
#[path = "selection_anchor_test.rs"]
mod anchor_tests;

use crate::kit::atoms::COPY_CHAR_COUNT;

use crate::kit::atoms::COPY_MESSAGE_UNTIL;
