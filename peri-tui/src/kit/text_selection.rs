//! 消息区文本拖拽选中——鼠标拖拽选中文本并自动复制到剪贴板。
//!
//! 移植自旧 v1 架构 `peri-tui/src/app/text_selection.rs`，简化为仅消息区用。
//! 新 kit 架构无 wrap_map，直接基于已换行的 `Line<'static>` 做字符级文本提取。

use peri_tui_components::selection::{SelectionPoint, highlight_range, highlight_style};
use ratatui::text::Line;

/// 选区起点的稳定身份：渲染单元 token + 单元内视觉行偏移 + 列。
///
/// \[Why\] 历史页前插会改变视觉行号，但原单元的内容身份不变。选区起点必须按
/// 身份重新解析，不能把旧行号直接解释成前插后的新内容（F5）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionAnchor {
    pub unit_kind: u8,
    pub unit_hash: u64,
    /// 起点相对单元视觉首行的偏移（≥ 0）。
    pub row_offset: usize,
    pub column: u16,
}

/// 文本选区状态（消息区用）
#[derive(Debug, Clone)]
pub struct TextSelection {
    /// 选区起始视觉坐标（相对于消息内容左上角，已含 scroll offset）。
    /// 视觉行用 usize（内容可超 65535 视觉行），列保持 u16（≤ 终端宽度）。
    pub start: Option<(usize, u16)>, // (visual_row, visual_col)
    /// 选区结束视觉坐标
    pub end: Option<(usize, u16)>,
    /// 是否正在拖拽中
    pub dragging: bool,
    /// 选区对应的纯文本内容（松开鼠标后计算）
    pub selected_text: Option<String>,
    /// 起点单元的稳定身份；结构变化（历史前插）后按它重解析起点。
    pub anchor: Option<SelectionAnchor>,
}

impl Default for TextSelection {
    fn default() -> Self {
        Self::new()
    }
}

impl TextSelection {
    #[must_use]
    pub fn new() -> Self {
        Self {
            start: None,
            end: None,
            dragging: false,
            selected_text: None,
            anchor: None,
        }
    }

    /// 开始拖拽：记录起始坐标，清除旧选区
    pub fn start_drag(&mut self, row: usize, col: u16) {
        self.start_drag_anchored(row, col, None);
    }

    /// 开始拖拽，并记录起点的稳定身份（无身份时传 `None`，退回纯视觉坐标）。
    pub fn start_drag_anchored(&mut self, row: usize, col: u16, anchor: Option<SelectionAnchor>) {
        self.start = Some((row, col));
        self.end = Some((row, col));
        self.dragging = true;
        self.selected_text = None;
        self.anchor = anchor;
    }

    /// 更新拖拽：更新结束坐标
    pub fn update_drag(&mut self, row: usize, col: u16) {
        if self.dragging {
            self.end = Some((row, col));
        }
    }

    /// 结束拖拽：标记拖拽结束
    pub fn end_drag(&mut self) {
        self.dragging = false;
    }

    /// 设置提取后的选区文本
    pub fn set_selected_text(&mut self, text: Option<String>) {
        self.selected_text = text;
    }

    /// 清除选区
    pub fn clear(&mut self) {
        self.start = None;
        self.end = None;
        self.dragging = false;
        self.selected_text = None;
        self.anchor = None;
    }

    /// 是否有活跃的选区（正在拖拽或已选中文字）
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.dragging || self.selected_text.is_some()
    }

    /// 返回规范化的选区范围（start ≤ end）
    pub fn normalized_bounds(&self) -> Option<((usize, u16), (usize, u16))> {
        let start = self.start?;
        let end = self.end?;
        if start <= end {
            Some((start, end))
        } else {
            Some((end, start))
        }
    }
}

// ── 文本提取（基于已换行的 Line<'static>）─────────────────────────────────

// 通用文本切片由组件持有；这两个名字保留为本模块的公开兼容入口。
pub use peri_tui_components::selection::line_plain_text as line_to_plain_text;
pub use peri_tui_components::selection::visual_col_to_byte_offset;

/// 从消息区已换行的 lines 中提取选区文本（字符级精度）。
///
/// start/end 为内容空间坐标 (visual_row, visual_col)，直接索引 lines。
/// 自动处理 start > end（swap）。首行从 start_col 截取，末行到 end_col 截取，中间行整行。
pub fn extract_selected_text(
    start: (usize, u16),
    end: (usize, u16),
    lines: &[Line<'static>],
) -> Option<String> {
    let ((sr, sc), (er, ec)) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };

    if sr >= lines.len() {
        return None;
    }
    let er = er.min(lines.len() - 1);

    let mut parts: Vec<String> = Vec::new();

    for i in sr..=er {
        let text = line_to_plain_text(&lines[i]);

        if sr == er {
            // 同一行：截取 [sc, ec)
            let b_start = visual_col_to_byte_offset(&text, sc);
            let b_end = visual_col_to_byte_offset(&text, ec);
            if b_start >= b_end {
                return None;
            }
            parts.push(text[b_start..b_end].to_string());
        } else if i == sr {
            // 首行：从 sc 到行尾
            let b_start = visual_col_to_byte_offset(&text, sc);
            parts.push(text[b_start..].to_string());
        } else if i == er {
            // 末行：从行首到 ec
            let b_end = visual_col_to_byte_offset(&text, ec);
            parts.push(text[..b_end].to_string());
        } else {
            // 中间行：整行
            parts.push(text);
        }
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

// ── 选区高亮 ─────────────────────────────────────────────────────────────

/// 在已经换行的内容中高亮选区。保留原行的语法高亮、对齐和修饰符。
pub fn highlight_selected_lines(
    lines: &[Line<'static>],
    start_row: usize,
    start_col: u16,
    end_row: usize,
    end_col: u16,
) -> Vec<Line<'static>> {
    let (start, end) = SelectionPoint::ordered(
        SelectionPoint::new(start_row, start_col),
        SelectionPoint::new(end_row, end_col),
    );
    let last = end.row.min(lines.len().saturating_sub(1));
    let theme = peri_theme::atoms::THEME_ATOM.state();
    let background = theme.read().semantic.surface.selection;
    let style = highlight_style(background, crate::kit::atoms::TERMINAL_CAPS.get().color);
    lines
        .iter()
        .enumerate()
        .map(|(row, line)| {
            if !(start.row..=last).contains(&row) {
                return line.clone();
            }
            let text = line_to_plain_text(line);
            let begin = if row == start.row {
                visual_col_to_byte_offset(&text, start.column)
            } else {
                0
            };
            let finish = if row == last {
                visual_col_to_byte_offset(&text, end.column)
            } else {
                text.len()
            };
            highlight_range(line, begin..finish, style)
        })
        .collect()
}
