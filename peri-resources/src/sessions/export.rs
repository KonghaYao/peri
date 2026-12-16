//! Storage-independent subtree checks. Validate the whole scope before emitting any bodies.
use peri_acp_types::session_export::ExportThread;
use peri_acp_types::session_resources::{
    SessionResourceError, SessionResourceErrorKind, SessionResourceResult,
};
use std::collections::HashMap;

pub(super) fn closed() -> SessionResourceError {
    SessionResourceError::new(SessionResourceErrorKind::Unavailable {
        detail: "session export receiver closed".into(),
    })
}

fn invalid(detail: &str) -> SessionResourceError {
    SessionResourceError::new(SessionResourceErrorKind::Corrupt {
        detail: detail.to_owned(),
    })
}

pub(super) fn validate_tree(root: &str, threads: &[ExportThread]) -> SessionResourceResult<()> {
    let by_id: HashMap<_, _> = threads.iter().map(|t| (t.id.as_str(), t)).collect();
    let start = by_id
        .get(root)
        .ok_or_else(|| SessionResourceError::new(SessionResourceErrorKind::NotFound))?;
    if by_id.len() != threads.len()
        || start
            .parent_thread_id
            .as_deref()
            .is_some_and(|p| by_id.contains_key(p))
    {
        return Err(invalid("duplicate or cyclic session export root"));
    }
    // A selected child may have a parent outside the selected subtree. All other
    // nodes must lead to the selected ID. Memoize paths to keep deep trees linear.
    let mut linked = HashMap::from([(root, true)]);
    let mut path = Vec::new();
    for entry in threads {
        if entry.id.is_empty()
            || entry.parent_thread_id.as_deref() == Some("")
            || entry.message_count < 0
        {
            return Err(invalid("invalid session export metadata"));
        }
        if entry.workspace_id != start.workspace_id || entry.workspace_id.is_empty() {
            return Err(invalid("session export crosses workspace ownership"));
        }
        let mut id = entry.id.as_str();
        loop {
            match linked.get(id) {
                Some(true) => break,
                Some(false) => return Err(invalid("cyclic session export ancestry")),
                None => {
                    linked.insert(id, false);
                }
            }
            path.push(id);
            id = by_id
                .get(id)
                .and_then(|node| node.parent_thread_id.as_deref())
                .ok_or_else(|| invalid("missing session export parent"))?;
        }
        linked.extend(path.drain(..).map(|id| (id, true)));
    }
    Ok(())
}

#[cfg(test)]
#[path = "export_test.rs"]
mod tests;
