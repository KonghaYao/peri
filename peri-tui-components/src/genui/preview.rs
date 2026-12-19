//! The OpenUI parser auto-closes expressions at the end of a chunk. This is
//! useful for streaming prose, but a partial measurement can look definitive.
//! For the TUI's data views pass only complete literal rows to the parser.
//! Keep the original source for identity, copying and the final parse.

pub(super) fn stable_prefix(source: &str) -> &str {
    let mut depth = 0usize;
    let mut quote = None;
    let mut chars = source.char_indices().peekable();
    let mut view = None;
    let mut boundary = None;
    let mut pending_progress = None;
    while let Some((i, c)) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' {
                chars.next();
            } else if c == q {
                quote = None;
            }
            continue;
        }
        if c == '#' || (c == '/' && matches!(chars.peek(), Some((_, '/')))) {
            chars.by_ref().find(|(_, c)| *c == '\n');
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' => {
                depth += 1;
                if view.is_none() {
                    let name = source[..i]
                        .trim_end()
                        .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
                        .next();
                    match name {
                        // Even a complete numerator gives no evidence of the
                        // denominator. Wait for the real closing parenthesis.
                        Some("Progress") => {
                            view = Some(depth);
                            pending_progress = Some(i + 1);
                        }
                        Some("Table" | "Changes" | "BarChart" | "Sparkline" | "KeyValue") => {
                            view = Some(depth);
                        }
                        _ => {}
                    }
                }
            }
            '[' | '{' => {
                if c == '[' && view == Some(depth) {
                    boundary = Some(i + 1);
                }
                depth += 1;
            }
            ')' | ']' | '}' => {
                if view == Some(depth) {
                    view = None;
                    pending_progress = None;
                    boundary = None;
                }
                depth = depth.saturating_sub(1);
                if let Some(level) = view {
                    if depth == level {
                        boundary = None;
                    } else if depth == level + 1 && matches!(c, ']' | '}') {
                        boundary = Some(i + 1);
                    }
                }
            }
            ',' if view.is_some_and(|level| depth == level + 1) && boundary.is_some() => {
                boundary = Some(i + 1);
            }
            _ => {}
        }
    }
    &source[..pending_progress.or(boundary).unwrap_or(source.len())]
}

#[cfg(test)]
#[path = "preview_test.rs"]
mod tests;
