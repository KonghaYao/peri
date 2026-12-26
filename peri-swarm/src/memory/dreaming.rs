//! Consolidate explicit root-user preferences into one revisioned note per
//! memory/history pair. The source adapter owns root role and completed-turn
//! checks. This layer verifies enrollment and never receives a transcript.

mod facts;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::domain::catalog::{MemoryNote, NoteMetadata, StoreKind};
use crate::domain::LogicalId;
use crate::store::{AgentStoreCatalog, StoreError};

use facts::{Change, Fact};

pub(super) const MAX_NEW: usize = 128;
pub(super) const MAX_BYTES: usize = 64 * 1024;
pub(super) const MAX_MESSAGE: usize = 4096;
const MAX_SESSIONS: usize = 1024;
const MAX_FACTS: usize = 64;
const MAX_RECALL_BYTES: usize = 8192;
const SCHEMA: u8 = 1;

/// Caller supplies chronological user inputs, in increasing seq per session.
/// Never derive Debug or Serialize for raw inputs.
pub(crate) struct DreamSource {
    pub(crate) session_id: String,
    pub(crate) root_session_id: String,
    pub(crate) turn_id: String,
    pub(crate) seq: u64,
    pub(crate) text: String,
}

#[derive(Clone, Copy)]
pub(crate) struct DreamPolicy {
    minimum: usize,
    cooldown_secs: i64,
    preview: bool,
}

impl Default for DreamPolicy {
    fn default() -> Self {
        Self {
            minimum: 3,
            cooldown_secs: 3600,
            preview: false,
        }
    }
}

impl DreamPolicy {
    pub(crate) fn preview() -> Self {
        Self {
            preview: true,
            ..Self::manual()
        }
    }

    pub(crate) fn manual() -> Self {
        Self {
            minimum: 1,
            cooldown_secs: 0,
            preview: false,
        }
    }
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct DreamReport {
    pub(crate) status: &'static str,
    pub(crate) note_id: Option<String>,
    pub(crate) revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) preview: Option<Vec<String>>,
    pub(crate) processed: usize,
    pub(crate) input_bytes: usize,
    pub(crate) remembered: usize,
    pub(crate) corrected: usize,
    pub(crate) forgotten: usize,
    pub(crate) duplicates: usize,
    pub(crate) rejected: usize,
    pub(crate) ignored: usize,
    pub(crate) full: usize,
    pub(crate) budget_exhausted: bool,
}

// Never hold a mutex across an await. Drop also releases the slot if the
// scheduler aborts a job. Other processes compete only on catalog revision.
static ACTIVE: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

struct Lease(String);

impl Lease {
    fn acquire(id: &str) -> Option<Self> {
        ACTIVE
            .lock()
            .insert(id.to_owned())
            .then(|| Self(id.to_owned()))
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        ACTIVE.lock().remove(&self.0);
    }
}

struct Scope<'a> {
    memory: &'a str,
    history: &'a str,
    path: String,
}

fn digest_hex(bytes: impl AsRef<[u8]>) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl<'a> Scope<'a> {
    fn new(memory: &'a str, history: &'a str) -> Self {
        let digest = digest_hex(format!("{memory}\0{history}"));
        Self {
            memory,
            history,
            path: format!(".dreaming/{}.json", &digest[..32]),
        }
    }

    async fn load(&self, catalog: &dyn AgentStoreCatalog) -> Result<Document, StoreError> {
        catalog.get_store(StoreKind::Memory, self.memory).await?;
        catalog.get_store(StoreKind::History, self.history).await?;
        let note = match catalog.get_note_by_path(self.memory, &self.path).await {
            Ok(note) => note,
            Err(StoreError::NotFound(_)) => return Ok(Document::default()),
            Err(error) => return Err(error),
        };
        let conflict =
            || StoreError::Conflict("dream note was edited or belongs to a different scope".into());
        let doc: Document = serde_json::from_str(&note.content).map_err(|_| conflict())?;
        // The digest detects edits, not authorship. Bind the revision too so
        // even an identical manual rewrite takes precedence over auto updates.
        if note.meta.path != self.path
            || doc.state.note_id != note.meta.id
            || doc.state.schema != SCHEMA
            || doc.state.revision != note.meta.revision
            || doc.state.revision < 1
            || doc.state.published_at != note.meta.updated_at
            || doc.state.facts.len() > MAX_FACTS
            || doc.state.cursors.len() > MAX_SESSIONS
            || doc.state.changes.len() > MAX_NEW
            || doc.state.facts.iter().any(|fact| !fact.valid())
            || doc.checksum != doc.state.digest()?
        {
            return Err(conflict());
        }
        Ok(doc)
    }

    async fn publish(
        &self,
        catalog: &dyn AgentStoreCatalog,
        mut state: State,
        now: i64,
    ) -> Result<MemoryNote, StoreError> {
        let expected = state.revision;
        state.revision = expected
            .checked_add(1)
            .ok_or_else(|| StoreError::Conflict("dream note revision exhausted".into()))?;
        // A recreated path starts at revision one again. Give each lifetime
        // a new identity so a stale writer cannot match its replacement.
        if expected == 0 {
            state.note_id = MemoryNote::new_id();
        }
        state.schema = SCHEMA;
        state.published_at = now;
        let doc = Document {
            checksum: state.digest()?,
            state,
        };
        let content = serde_json::to_string(&doc).map_err(encoding_error)?;
        crate::domain::catalog::validation::validate_content(&content)
            .map_err(|_| StoreError::Conflict("dream note exceeds catalog limits".into()))?;
        if expected > 0 {
            return catalog
                .update_note(self.memory, &doc.state.note_id, expected, &content, now)
                .await;
        }
        catalog
            .create_note(
                self.memory,
                MemoryNote {
                    meta: NoteMetadata {
                        id: doc.state.note_id,
                        path: self.path.clone(),
                        revision: 1,
                        created_at: now,
                        updated_at: now,
                    },
                    content,
                },
            )
            .await
    }

    async fn verify_members(
        &self,
        catalog: &dyn AgentStoreCatalog,
        mut needed: BTreeSet<(String, String)>,
    ) -> Result<(), StoreError> {
        let mut after = None;
        for _ in 0..16 {
            if needed.is_empty() {
                return Ok(());
            }
            let page = catalog
                .list_members(self.history, after.as_ref(), 100)
                .await?;
            let has_more = page.len() > 100;
            if has_more {
                after = Some(page[99].cursor.clone());
            }
            for member in page.into_iter().take(100) {
                needed.remove(&(member.cursor.id, member.root_session_id));
            }
            if !has_more {
                break;
            }
        }
        if !needed.is_empty() {
            return Err(StoreError::Conflict(
                "dream source not enrolled within history scan limit".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    state: State,
    checksum: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    schema: u8,
    // The v1 document already stores the note's identity under "scope".
    #[serde(rename = "scope")]
    note_id: String,
    revision: i64,
    published_at: i64,
    cursors: BTreeMap<String, u64>,
    facts: Vec<Fact>,
    changes: Vec<Change>,
}

fn encoding_error(error: serde_json::Error) -> StoreError {
    StoreError::Unavailable(format!("failed to encode dream note: {error}"))
}

impl State {
    fn digest(&self) -> Result<String, StoreError> {
        let bytes = serde_json::to_vec(self).map_err(encoding_error)?;
        Ok(digest_hex(bytes))
    }

    fn select<'a>(
        &self,
        sources: &'a [DreamSource],
        report: &mut DreamReport,
    ) -> Result<Vec<&'a DreamSource>, StoreError> {
        let mut seen = BTreeMap::<&str, &DreamSource>::new();
        let mut selected = Vec::new();
        for source in sources {
            if source.seq == 0
                || LogicalId::parse(&source.session_id).is_err()
                || source.root_session_id.is_empty()
                || source.root_session_id.len() > 128
                || source.root_session_id.chars().any(char::is_control)
                || !source.turn_id.starts_with("turn_")
                || source.turn_id.len() > 512
                || source.turn_id.chars().any(char::is_control)
            {
                return Err(StoreError::Conflict("invalid dream source identity".into()));
            }
            if self
                .cursors
                .get(&source.root_session_id)
                .is_some_and(|seq| *seq >= source.seq)
            {
                continue;
            }
            if let Some(prev) = seen.insert(&source.root_session_id, source) {
                if prev.session_id != source.session_id {
                    return Err(StoreError::Conflict(
                        "ambiguous dream session identity".into(),
                    ));
                }
                if prev.seq == source.seq
                    && prev.turn_id == source.turn_id
                    && prev.text == source.text
                {
                    continue;
                }
                if prev.seq >= source.seq {
                    return Err(StoreError::Conflict(
                        "ambiguous dream source ordering".into(),
                    ));
                }
            }
            // Oversized messages are rejected without examining their body.
            // Consume their sequence so one huge message cannot block the queue.
            let bytes = if source.text.len() > MAX_MESSAGE {
                0
            } else {
                source.text.len()
            };
            if selected.len() == MAX_NEW || report.input_bytes + bytes > MAX_BYTES {
                report.budget_exhausted = true;
                break;
            }
            report.input_bytes += bytes;
            selected.push(source);
        }
        Ok(selected)
    }
}

pub(crate) async fn consolidate(
    catalog: &dyn AgentStoreCatalog,
    memory_store_id: &str,
    history_store_id: &str,
    sources: &[DreamSource],
    now: i64,
    policy: DreamPolicy,
) -> Result<DreamReport, StoreError> {
    let scope = Scope::new(memory_store_id, history_store_id);
    let mut report = DreamReport {
        status: "busy",
        ..Default::default()
    };
    let Some(_lease) = Lease::acquire(&scope.path) else {
        return Ok(report);
    };
    let mut state = scope.load(catalog).await?.state;
    if state.revision > 0 {
        report.revision = Some(state.revision);
        report.note_id = Some(state.note_id.clone());
    }
    if now < state.published_at {
        return Err(StoreError::Conflict(
            "dream clock precedes last publication".into(),
        ));
    }
    let selected = state.select(sources, &mut report)?;
    if selected.is_empty() {
        report.status = "unchanged";
        return Ok(report);
    }
    if selected.len() < policy.minimum {
        report.status = "insufficient";
        return Ok(report);
    }
    if state.revision > 0 && now - state.published_at < policy.cooldown_secs {
        report.status = "cooldown";
        return Ok(report);
    }

    scope
        .verify_members(
            catalog,
            selected
                .iter()
                .map(|s| (s.session_id.clone(), s.root_session_id.clone()))
                .collect(),
        )
        .await?;
    state.changes.clear();
    for source in selected {
        state.apply(source, &mut report);
        state
            .cursors
            .insert(source.root_session_id.clone(), source.seq);
        report.processed += 1;
    }
    if state.cursors.len() > MAX_SESSIONS {
        return Err(StoreError::Conflict(
            "dream session cursor limit reached".into(),
        ));
    }
    if policy.preview {
        report.status = "preview";
        report.preview = Some(recalled_values(&state));
        return Ok(report);
    }
    // Facts and cursors are committed together. A stale write or failed
    // publication leaves the old cursor intact for a fresh read on retry.
    let note = scope.publish(catalog, state, now).await?;
    report.note_id = Some(note.meta.id);
    report.revision = Some(note.meta.revision);
    report.status = "published";
    Ok(report)
}

/// Return the highest committed input sequence per immutable root. A logical
/// session id may be reused after deletion and cannot serve as this key.
pub(crate) async fn cursors(
    catalog: &dyn AgentStoreCatalog,
    memory_store_id: &str,
    history_store_id: &str,
) -> Result<BTreeMap<String, u64>, StoreError> {
    Ok(Scope::new(memory_store_id, history_store_id)
        .load(catalog)
        .await?
        .state
        .cursors)
}

pub(crate) async fn recall(
    catalog: &dyn AgentStoreCatalog,
    memory_store_id: &str,
    history_store_id: &str,
) -> Result<Vec<String>, StoreError> {
    let scope = Scope::new(memory_store_id, history_store_id);
    let state = scope.load(catalog).await?.state;
    Ok(recalled_values(&state))
}

fn recalled_values(state: &State) -> Vec<String> {
    let mut bytes = 0;
    let mut values = Vec::new();
    for fact in state.facts.iter().rev() {
        let text = fact.render();
        if bytes + text.len() > MAX_RECALL_BYTES {
            break;
        }
        bytes += text.len();
        values.push(text);
    }
    values
}
