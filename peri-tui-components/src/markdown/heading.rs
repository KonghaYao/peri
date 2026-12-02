use pulldown_cmark_012::HeadingLevel;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui_kit_markdown::MarkdownTheme;

pub(crate) fn heading_line(
    _level: &HeadingLevel,
    line: &Line<'static>,
    theme: &MarkdownTheme,
    foreground: ratatui::style::Color,
) -> Line<'static> {
    // [Slice 3] 标题去高饱和彩虹色（§6.2：heading 主要依靠 bold 与空行）——
    // 覆盖 kit 默认的 palette.warning 黄色，改用 text.primary + BOLD。
    let heading_style = Style::default().fg(foreground).add_modifier(Modifier::BOLD);
    // 不渲染 # 前缀，但应用标题样式
    Line::from(super::span_style::apply_span_styles(
        &line.spans,
        theme,
        Some(heading_style),
    ))
}
