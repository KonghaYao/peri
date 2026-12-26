//! Test adapter. Each lock covers the same scope and revision check as a
//! single SQL statement in the persistent adapter.
use std::collections::{BTreeMap, HashMap};

use async_trait::async_trait;

use super::MemorySwarmStore;
use crate::domain::catalog::{
    MemoryNote, NoteMetadata, StoreCursor, StoreInfo, StoreKind, StoreMember, StorePatch,
};
use crate::domain::UpdateField;
use crate::store::{AgentStoreCatalog, StoreError};

#[derive(Debug, Default)]
pub(super) struct MemoryCatalog {
    stores: HashMap<String, (StoreKind, StoreInfo)>,
    members: HashMap<String, HashMap<String, i64>>,
    notes: BTreeMap<String, (String, MemoryNote)>,
}

fn missing() -> StoreError {
    StoreError::NotFound("agent store resource".into())
}
fn conflict() -> StoreError {
    StoreError::Conflict("agent store resource".into())
}

impl MemoryCatalog {
    pub(super) fn remove_session(&mut self, id: &str) {
        for members in self.members.values_mut() {
            members.remove(id);
        }
    }
    fn check(&self, kind: StoreKind, id: &str) -> Result<&StoreInfo, StoreError> {
        self.stores
            .get(id)
            .filter(|(k, _)| *k == kind)
            .map(|(_, s)| s)
            .ok_or_else(missing)
    }
    fn compare(
        &mut self,
        store: &str,
        id: &str,
        expected: i64,
    ) -> Result<&mut MemoryNote, StoreError> {
        let (_, note) = self
            .notes
            .get_mut(id)
            .filter(|(s, _)| s == store)
            .ok_or_else(missing)?;
        if note.meta.revision != expected {
            return Err(conflict());
        }
        Ok(note)
    }
}

fn apply<T>(value: &mut Option<T>, field: UpdateField<T>) {
    match field {
        UpdateField::Keep => {}
        UpdateField::Clear => *value = None,
        UpdateField::Set(new) => *value = Some(new),
    }
}

#[async_trait]
impl AgentStoreCatalog for MemorySwarmStore {
    async fn create_store(
        &self,
        kind: StoreKind,
        info: StoreInfo,
    ) -> Result<StoreInfo, StoreError> {
        let mut state = self.lock();
        if state.catalog.stores.contains_key(&info.id) {
            return Err(conflict());
        }
        state
            .catalog
            .stores
            .insert(info.id.clone(), (kind, info.clone()));
        Ok(info)
    }
    async fn get_store(&self, kind: StoreKind, id: &str) -> Result<StoreInfo, StoreError> {
        self.lock().catalog.check(kind, id).cloned()
    }
    async fn list_stores(
        &self,
        kind: StoreKind,
        after: Option<&StoreCursor>,
        limit: u32,
    ) -> Result<Vec<StoreInfo>, StoreError> {
        let state = self.lock();
        let mut rows: Vec<_> = state
            .catalog
            .stores
            .values()
            .filter(|(k, s)| {
                *k == kind && after.is_none_or(|c| (s.created_at, &s.id) < (c.at, &c.id))
            })
            .map(|(_, s)| s.clone())
            .collect();
        rows.sort_by(|a, b| (b.created_at, &b.id).cmp(&(a.created_at, &a.id)));
        rows.truncate(limit as usize + 1);
        Ok(rows)
    }
    async fn update_store(
        &self,
        kind: StoreKind,
        id: &str,
        patch: StorePatch,
    ) -> Result<StoreInfo, StoreError> {
        let mut state = self.lock();
        let (_, s) = state
            .catalog
            .stores
            .get_mut(id)
            .filter(|(k, _)| *k == kind)
            .ok_or_else(missing)?;
        apply(&mut s.name, patch.name);
        apply(&mut s.metadata, patch.metadata);
        Ok(s.clone())
    }
    async fn delete_history_store(&self, id: &str) -> Result<(), StoreError> {
        let mut state = self.lock();
        state.catalog.check(StoreKind::History, id)?;
        state.catalog.stores.remove(id);
        state.catalog.members.remove(id);
        Ok(())
    }
    async fn enroll_session(
        &self,
        store: &str,
        logical_id: &str,
        root_session_id: &str,
        enrolled_at: i64,
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        state.catalog.check(StoreKind::History, store)?;
        state
            .sessions
            .get(logical_id)
            .filter(|s| s.root_session_id == root_session_id)
            .ok_or_else(missing)?;
        state
            .catalog
            .members
            .entry(store.to_owned())
            .or_default()
            .entry(logical_id.to_owned())
            .or_insert(enrolled_at);
        Ok(())
    }
    async fn list_members(
        &self,
        store: &str,
        after: Option<&StoreCursor>,
        limit: u32,
    ) -> Result<Vec<StoreMember>, StoreError> {
        let state = self.lock();
        state.catalog.check(StoreKind::History, store)?;
        let mut rows: Vec<_> = state
            .catalog
            .members
            .get(store)
            .into_iter()
            .flatten()
            .filter_map(|(id, at)| {
                let cursor = StoreCursor {
                    id: id.clone(),
                    at: *at,
                };
                if after.is_some_and(|a| cursor >= *a) {
                    return None;
                }
                Some(StoreMember {
                    cursor,
                    root_session_id: state.sessions.get(id)?.root_session_id.clone(),
                })
            })
            .collect();
        rows.sort_by(|a, b| b.cursor.cmp(&a.cursor));
        rows.truncate(limit as usize + 1);
        Ok(rows)
    }
    async fn create_note(&self, store: &str, note: MemoryNote) -> Result<MemoryNote, StoreError> {
        let mut state = self.lock();
        state.catalog.check(StoreKind::Memory, store)?;
        if state.catalog.notes.contains_key(&note.meta.id)
            || state
                .catalog
                .notes
                .values()
                .any(|(s, n)| s == store && n.meta.path == note.meta.path)
        {
            return Err(conflict());
        }
        state
            .catalog
            .notes
            .insert(note.meta.id.clone(), (store.to_owned(), note.clone()));
        Ok(note)
    }
    async fn get_note(&self, store: &str, id: &str) -> Result<MemoryNote, StoreError> {
        self.lock()
            .catalog
            .notes
            .get(id)
            .filter(|(s, _)| s == store)
            .map(|(_, n)| n.clone())
            .ok_or_else(missing)
    }
    async fn get_note_by_path(&self, store: &str, path: &str) -> Result<MemoryNote, StoreError> {
        self.lock()
            .catalog
            .notes
            .values()
            .find(|(owner, note)| owner == store && note.meta.path == path)
            .map(|(_, note)| note.clone())
            .ok_or_else(missing)
    }
    async fn list_notes(
        &self,
        store: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<NoteMetadata>, StoreError> {
        let state = self.lock();
        state.catalog.check(StoreKind::Memory, store)?;
        Ok(state
            .catalog
            .notes
            .iter()
            .rev()
            .filter(|(id, (s, _))| s == store && after.is_none_or(|a| id.as_str() < a))
            .take(limit as usize + 1)
            .map(|(_, (_, n))| n.meta.clone())
            .collect())
    }
    async fn update_note(
        &self,
        store: &str,
        id: &str,
        expected: i64,
        content: &str,
        now: i64,
    ) -> Result<MemoryNote, StoreError> {
        let mut state = self.lock();
        let note = state.catalog.compare(store, id, expected)?;
        note.meta.revision = expected.checked_add(1).ok_or_else(conflict)?;
        note.meta.updated_at = note.meta.updated_at.max(now);
        content.clone_into(&mut note.content);
        Ok(note.clone())
    }
    async fn delete_note(&self, store: &str, id: &str, expected: i64) -> Result<(), StoreError> {
        let mut state = self.lock();
        state.catalog.compare(store, id, expected)?;
        state.catalog.notes.remove(id);
        Ok(())
    }
}
