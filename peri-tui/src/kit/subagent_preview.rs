//! Shared rules for the disposable child transcript shown by both TUI hosts.

pub(crate) const FIELD_BYTES: usize = 16 * 1024;
pub(crate) const DETAIL_BYTES: usize = 256 * 1024;

pub(crate) struct PreviewBudget {
    pub(crate) pool_bytes: usize,
    pub(crate) terminal_bytes: usize,
    pub(crate) terminal_entries: usize,
}

pub(crate) const TURN: PreviewBudget = PreviewBudget {
    pool_bytes: 2 * 1024 * 1024,
    terminal_bytes: 512 * 1024,
    terminal_entries: 256,
};
pub(crate) const BACKGROUND: PreviewBudget = PreviewBudget {
    pool_bytes: 4 * 1024 * 1024,
    terminal_bytes: 1024 * 1024,
    terminal_entries: 512,
};

/// Borrow the UTF-8 tail before allocating the retained display copy.
pub(crate) fn text(value: &str, limit: usize) -> (&str, bool) {
    let first = value.ceil_char_boundary(value.len().saturating_sub(limit));
    (&value[first..], first != 0)
}

/// A partial JSON value cannot represent the original tool arguments.
pub(crate) fn raw_input(value: &serde_json::Value, omitted: &mut bool) -> serde_json::Value {
    if crate::kit::retained_bytes::json_value_bytes(value).reserved > FIELD_BYTES {
        *omitted = true;
        serde_json::Value::Null
    } else {
        value.clone()
    }
}

/// A child may reuse or omit ACP ids. Keep reasoning followed by its answer
/// together, but never append a later thought to an already answered bubble.
pub(crate) fn starts_new_bubble(
    previous: Option<&str>,
    incoming: Option<&str>,
    has_text: bool,
    reasoning: bool,
) -> bool {
    (reasoning && has_text) || previous.zip(incoming).is_some_and(|(old, new)| old != new)
}
