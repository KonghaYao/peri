//! OpenUI auto-closes expressions for prose previews. For measurements, keep
//! the original source but parse only through the last stable data boundary.

struct View {
    depth: usize,
    end: usize,
    array_args: usize,
    arg: usize,
    in_array: bool,
}

impl View {
    fn open(name: &str, depth: usize, end: usize) -> Option<Self> {
        let array_args = match name {
            "Table" | "Heatmap" => 2, // column headers, then rows
            "Changes" | "BarChart" | "Sparkline" | "KeyValue" | "Timeline" | "Trends" => 1,
            "Progress" => 0,
            _ => return None,
        };
        Some(Self {
            depth,
            end,
            array_args,
            arg: 0,
            in_array: false,
        })
    }

    fn observe(&mut self, depth: usize, c: char, previous: &str, end: usize) {
        // Progress has no independently useful rows. Even a complete
        // numerator gives no evidence of the denominator.
        if self.array_args == 0 {
            return;
        }
        if depth == self.depth {
            // Only open a literal at the start of a data argument. A postfix
            // index, or an array inside the optional max, is an expression.
            if c == '[' && self.arg < self.array_args && previous.ends_with(['(', ',']) {
                self.in_array = true;
                self.end = end;
            } else if c == ',' {
                self.arg += 1;
                self.end = end;
            }
        } else if self.in_array && depth == self.depth + 1 && matches!(c, ',' | ']') {
            // A nested ']' or '}' can still be followed by [index], .field
            // or arithmetic. Only the surrounding array confirms the item.
            self.in_array = c != ']';
            self.end = end;
        }
    }
}

pub(super) fn stable_prefix(source: &str) -> &str {
    let mut depth = 0usize;
    let mut quote = None;
    let mut chars = source.char_indices().peekable();
    let mut view: Option<View> = None;
    // A view may refer to a named array declared after the view. The
    // parser would otherwise auto-close the last partial sample in it.
    let mut array_end = None;
    let mut number_start = None;
    let mut previous = 0;
    while let Some((i, c)) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' {
                chars.next();
            } else if c == q {
                quote = None;
                previous = i + 1;
            }
            continue;
        }
        if depth == 0 && c == '\n' {
            number_start = None;
        }
        if c.is_whitespace() {
            continue;
        }
        if c == '#' || (c == '/' && matches!(chars.peek(), Some((_, '/')))) {
            number_start = None;
            chars.by_ref().find(|(_, c)| *c == '\n');
            continue;
        }
        let end = i + c.len_utf8();
        match (depth, c) {
            // A numeric binding such as "total = 4" at EOF could become
            // "total = 48". A newline, comment or closed fence confirms it.
            (0, '0'..='9' | '-' | '+' | '.') if source[..previous].ends_with('=') => {
                number_start = Some(previous);
            }
            (0, '[') if source[..previous].ends_with('=') => array_end = Some(end),
            (1, ',') if array_end.is_some() => array_end = Some(end),
            (1, ']') => array_end = None,
            _ => {}
        }
        if let Some(open) = &mut view {
            if c == ')' && depth == open.depth {
                view = None;
            } else {
                open.observe(depth, c, &source[..previous], end);
            }
        } else if c == '(' {
            let name = source[..previous]
                .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
                .next()
                .unwrap_or_default();
            view = View::open(name, depth + 1, end);
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        previous = end;
    }
    let cutoff = number_start
        .or(array_end)
        .or_else(|| view.map(|open| open.end));
    &source[..cutoff.unwrap_or(source.len())]
}

#[cfg(test)]
#[path = "preview_test.rs"]
mod tests;
