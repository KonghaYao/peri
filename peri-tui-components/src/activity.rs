//! 活动行的视觉层。宿主负责状态裁决、符号集、文案、时钟和网格前缀。

use peri_theme::semantic::{SemanticTokens, TextTokens};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::shimmer::{ShimmerStyle, shimmer_spans};
use crate::text::truncate_to_width;

/// 状态色只用于标记。正文保持可读，去色时仍保留符号和错误词。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityStatus {
    Running,
    Success,
    Warning,
    Error,
    Muted,
}

impl ActivityStatus {
    #[must_use]
    pub fn color(self, sem: &SemanticTokens) -> Color {
        match self {
            Self::Running => sem.status.running,
            Self::Success => sem.status.success,
            Self::Warning => sem.status.warning,
            Self::Error => sem.status.error,
            Self::Muted => sem.text.muted,
        }
    }
}

/// 过程正文比行内元数据更接近主文字，保留无色相的灰阶。索引色与终端命名色
/// 没有可供插值的 RGB 值，此时遵循主题的次级正文色。
#[must_use]
pub fn process_body_color(text: &TextTokens) -> Color {
    let luma =
        |r: u8, g: u8, b: u8| (u16::from(r) * 54 + u16::from(g) * 183 + u16::from(b) * 19) / 256;
    if let (Color::Rgb(mr, mg, mb), Color::Rgb(pr, pg, pb)) = (text.muted, text.primary) {
        let gray = ((luma(mr, mg, mb) * 3 + luma(pr, pg, pb) + 2) / 4) as u8;
        Color::Rgb(gray, gray, gray)
    } else {
        text.secondary
    }
}

/// 后台活动和计划共用的单行布局，右缘时间可选。
pub struct ActivityRow<'a> {
    pub symbol: &'a str,
    pub status: ActivityStatus,
    pub label: &'a str,
    pub description: &'a str,
    pub elapsed: Option<String>,
}

impl ActivityRow<'_> {
    /// 先保证标记和标签，留不下完整时间时隐藏时间。描述按剩余显示列截断。
    #[must_use]
    pub fn line(self, width: usize, sem: &SemanticTokens) -> Line<'static> {
        if width == 0 || self.symbol.width() > width {
            return Line::default();
        }
        let meta = Style::new().fg(sem.text.muted).add_modifier(Modifier::DIM);
        let mut spans = Vec::with_capacity(7);
        spans.push(Span::styled(
            self.symbol.to_owned(),
            Style::new().fg(self.status.color(sem)),
        ));
        let remaining = width.saturating_sub(self.symbol.width() + 1);
        if remaining == 0 {
            return Line::from(spans);
        }
        let label = truncate_to_width(self.label, remaining);
        let remaining = remaining.saturating_sub(label.width());
        spans.push(Span::raw(" "));
        spans.push(Span::styled(label, meta));
        if remaining == 0 {
            return Line::from(spans);
        }
        let elapsed = self.elapsed.filter(|time| time.width() + 2 <= remaining);
        let time_width = elapsed.as_deref().map_or(0, UnicodeWidthStr::width);
        let budget = remaining.saturating_sub(2 + time_width + usize::from(elapsed.is_some()));
        let body = truncate_to_width(self.description, budget);
        let pad = remaining.saturating_sub(time_width + body.width() + 2);
        spans.push(Span::raw(if remaining == 1 { " " } else { "  " }));
        spans.push(Span::styled(body, Style::new().fg(sem.text.primary)));
        if pad > 0 {
            spans.push(Span::raw(" ".repeat(pad)));
        }
        if let Some(time) = elapsed {
            spans.push(Span::styled(time, meta));
        }
        Line::from(spans)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityLevel {
    Primary,
    Nested,
}

/// 主活动与从属活动共用的标题正文。状态标记、左侧缩进和右侧时间由宿主放置。
pub struct ActivitySummary<'a> {
    pub level: ActivityLevel,
    pub label: &'a str,
    pub summary: &'a str,
    /// 包含前置间隔和分隔符的完成计数。
    pub suffix: &'a str,
}

impl ActivitySummary<'_> {
    /// 将正文直接写入已有前缀之后，避免为每行分配临时行。错误词优先于摘要，
    /// 只在仍能展示标签时保留，极窄屏由前缀标记提示错误。
    pub fn append_to(
        self,
        spans: &mut Vec<Span<'static>>,
        width: usize,
        failure: Option<&str>,
        sem: &SemanticTokens,
    ) {
        let muted = Style::new().fg(sem.text.muted);
        let (label_style, gap) = match self.level {
            ActivityLevel::Primary => (muted.add_modifier(Modifier::BOLD), " "),
            ActivityLevel::Nested => (muted, "  "),
        };
        let error = failure
            .map(|word| format!(" — {word}"))
            .filter(|s| s.width() < width);
        let budget = width.saturating_sub(error.as_deref().map_or(0, UnicodeWidthStr::width));
        let label = truncate_to_width(self.label, budget);
        let remaining = budget.saturating_sub(label.width());
        spans.push(Span::styled(label, label_style));
        let suffix = truncate_to_width(self.suffix, remaining);
        let summary = truncate_to_width(
            self.summary,
            remaining.saturating_sub(gap.width() + suffix.width()),
        );
        if !summary.is_empty() {
            spans.push(Span::styled(format!("{gap}{summary}"), muted));
        }
        if !suffix.is_empty() {
            spans.push(Span::styled(suffix, muted));
        }
        if let Some(error) = error {
            spans.push(Span::styled(
                error,
                Style::new()
                    .fg(sem.status.error)
                    .add_modifier(Modifier::BOLD),
            ));
        }
    }
}

/// 折叠组标题按字重扫光，失败计数保持静态。关闭动画时传入 `None`。
#[must_use]
pub fn group_heading(
    title: &str,
    failure_suffix: &str,
    width: usize,
    phase_ms: Option<u64>,
    sem: &SemanticTokens,
) -> Vec<Span<'static>> {
    let suffix = truncate_to_width(failure_suffix, width);
    let title = truncate_to_width(title, width.saturating_sub(suffix.width()));
    let mut spans = if let Some(phase) = phase_ms {
        let mut spans = shimmer_spans(
            &title,
            phase,
            ShimmerStyle {
                base: sem.text.muted,
                highlight: sem.text.muted,
                truecolor: false,
                animated: true,
            },
        );
        for span in &mut spans {
            span.style = span.style.remove_modifier(Modifier::DIM);
        }
        spans
    } else {
        vec![Span::styled(title, Style::new().fg(sem.text.muted))]
    };
    if !suffix.is_empty() {
        spans.push(Span::styled(suffix, Style::new().fg(sem.status.error)));
    }
    spans
}

#[cfg(test)]
#[path = "activity_test.rs"]
mod tests;
