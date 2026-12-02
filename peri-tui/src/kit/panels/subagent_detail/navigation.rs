//! The panel registry stacks panel kinds; this trail stacks occurrences inside a child transcript.
//! Retain identifiers and offsets across covering image/diagram panels, never transcript bodies.
use parking_lot::Mutex;

use crate::app::panel_types::PanelKind;
use crate::kit::atoms::SELECTED_SUBAGENT_ID;

#[derive(Default)]
struct Trail {
    parents: Vec<Parent>,
    offset: Option<(String, usize)>,
}

struct Parent {
    selected: String,
    occurrence: String,
    top: usize,
}

impl Trail {
    fn enter(&mut self, parent: &str, top: usize, child: &str) -> bool {
        let occurrence = self.offset.as_ref().map_or(parent, |(id, _)| id.as_str());
        if parent == child
            || occurrence == child
            || self.parents.iter().any(|p| p.occurrence == child)
        {
            return false;
        }
        self.parents.push(Parent {
            selected: parent.to_owned(),
            occurrence: occurrence.to_owned(),
            top,
        });
        self.offset = None;
        true
    }

    fn back(&mut self) -> Option<String> {
        let parent = self.parents.pop()?;
        self.offset = Some((parent.occurrence, parent.top));
        Some(parent.selected)
    }

    fn remember(&mut self, id: &str, top: usize) {
        match &mut self.offset {
            Some((previous, offset)) if previous == id => *offset = top,
            _ => self.offset = Some((id.to_owned(), top)),
        }
    }
}

static TRAIL: Mutex<Trail> = Mutex::new(Trail {
    parents: Vec::new(),
    offset: None,
});

pub(crate) fn open_root(id: String) {
    *TRAIL.lock() = Trail::default();
    SELECTED_SUBAGENT_ID.set(Some(id));
    crate::kit::panel_registry::open_panel(PanelKind::SubAgentDetail);
}

pub(super) fn enter(child: &str, top: usize) {
    let Some(parent) = SELECTED_SUBAGENT_ID.state().read().clone() else {
        return;
    };
    if TRAIL.lock().enter(&parent, top, child) {
        SELECTED_SUBAGENT_ID.set(Some(child.to_owned()));
    }
}

pub(super) fn back() -> bool {
    let Some(parent) = TRAIL.lock().back() else {
        return false;
    };
    SELECTED_SUBAGENT_ID.set(Some(parent));
    true
}

pub(super) fn remember(id: &str, top: usize) {
    TRAIL.lock().remember(id, top);
}

pub(super) fn saved_top(id: &str) -> Option<usize> {
    TRAIL
        .lock()
        .offset
        .as_ref()
        .and_then(|(owner, top)| (owner == id).then_some(*top))
}

pub(super) fn background_ancestor<R>(mut find: impl FnMut(&str) -> Option<R>) -> Option<R> {
    TRAIL
        .lock()
        .parents
        .iter()
        .rev()
        .find_map(|parent| find(&parent.occurrence))
}

pub(crate) fn clear_navigation() {
    *TRAIL.lock() = Trail::default();
    if SELECTED_SUBAGENT_ID.state().read().is_some() {
        SELECTED_SUBAGENT_ID.set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::Trail;

    #[test]
    fn nested_back_restores_each_parent_and_rejects_occurrence_cycles() {
        let mut trail = Trail::default();
        assert!(trail.enter("run-a", 71, "run-b"));
        assert!(trail.enter("run-b", 18, "run-c"));
        assert!(!trail.enter("run-c", 0, "run-a"));
        assert!(!trail.enter("run-c", 0, "run-c"));
        trail.remember("run-c", 5);
        assert_eq!(trail.back().as_deref(), Some("run-b"));
        assert_eq!(trail.offset, Some(("run-b".into(), 18)));
        assert_eq!(trail.back().as_deref(), Some("run-a"));
        assert_eq!(trail.offset, Some(("run-a".into(), 71)));
        assert!(trail.back().is_none());
    }

    #[test]
    fn legacy_agent_alias_restores_only_the_original_occurrence() {
        let mut trail = Trail::default();
        trail.remember("original-task", 91);
        assert!(!trail.enter("shared-agent", 91, "original-task"));
        assert!(trail.enter("shared-agent", 91, "child"));
        assert_eq!(trail.back().as_deref(), Some("shared-agent"));
        assert_eq!(trail.offset, Some(("original-task".into(), 91)));
    }
}
