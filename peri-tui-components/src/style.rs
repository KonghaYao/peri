//! Theme-dependent styles and degradation for `NO_COLOR` output.
//!
//! Only color fields are removed: modifiers, symbols, text and alignment survive so
//! state never depends on color alone. The host decides when to apply this pass.

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Label on a palette swatch. Choose the higher contrast of the theme's normal
/// foreground and background instead of assuming that the terminal is dark.
#[must_use]
pub fn badge_style(bg: Color, theme: &peri_theme::theme::ThemeDefinition) -> Style {
    let text = theme.semantic.text.primary;
    let surface = theme.semantic.surface.popup;
    let foreground = match (luminance(bg), luminance(text), luminance(surface)) {
        (Some(bg), Some(a), Some(b)) => {
            let contrast = |v: f64| (v.max(bg) + 0.05) / (v.min(bg) + 0.05);
            if contrast(b) > contrast(a) {
                surface
            } else {
                text
            }
        }
        _ if text == bg => surface,
        _ => text,
    };
    Style::new()
        .fg(foreground)
        .bg(bg)
        .add_modifier(Modifier::BOLD)
}

fn luminance(color: Color) -> Option<f64> {
    let Color::Rgb(r, g, b) = color else {
        return None;
    };
    let channel = |value: u8| {
        let value = f64::from(value) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    Some(0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b))
}

/// Strip fg/bg/underline colors from a line while keeping modifiers and alignment.
#[must_use]
pub fn strip_line_colors(line: &Line<'static>) -> Line<'static> {
    // Line-level and span-level styles follow the same rule: colors out, modifiers in.
    let line_style = strip_style_color(line.style);
    let spans = line
        .spans
        .iter()
        .map(|span| Span::styled(span.content.clone(), strip_style_color(span.style)))
        .collect();
    Line {
        spans,
        alignment: line.alignment,
        style: line_style,
    }
}

/// Strip the color fields of one style, keeping `add_modifier`/`sub_modifier`.
#[must_use]
pub fn strip_style_color(style: Style) -> Style {
    Style {
        fg: None,
        bg: None,
        underline_color: None,
        add_modifier: style.add_modifier,
        sub_modifier: style.sub_modifier,
    }
}

/// Strip fg/bg/underline colors from every cell of `buffer`, keeping modifiers.
///
/// Apply this once per frame after all components have drawn (the root hook), so
/// no surface needs its own color-stripping pass. Cell symbols, modifiers
/// (`BOLD`, `REVERSED`, ...) and diff options survive.
pub fn strip_buffer_colors(buffer: &mut Buffer) {
    for cell in &mut buffer.content {
        cell.fg = Color::Reset;
        cell.bg = Color::Reset;
        cell.underline_color = Color::Reset;
    }
}

#[cfg(test)]
#[path = "style_test.rs"]
mod tests;
