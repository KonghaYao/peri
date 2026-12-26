//! Incremental, read-only boundary between the session log and Dreaming.
//! Only gateway user frames which opened their own completed root turn
//! qualify. No assistant, tool, recovery or transcript fallback is used.

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;

use chrono::{DateTime, FixedOffset};
use serde_json::Value;
use uuid::Uuid;

use super::dreaming::{cursors, DreamSource, MAX_BYTES, MAX_MESSAGE, MAX_NEW};
use crate::domain::catalog::StoreMember;
use crate::domain::official::USER_ITEM_PREFIX;
use crate::domain::{
    turn_id_for_item, InputKind, InputMode, InputState, InputSubmission, ItemKind, ItemView,
    TurnStatus,
};
use crate::store::{StoreError, SwarmItemRow, SwarmStore};

const MAX_MEMBERS: u32 = 32;
const MAX_ROWS: usize = 2000;
const MAX_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;
const PAGE: u32 = 16;

fn limit(reason: &'static str) -> StoreError {
    tracing::warn!(reason, "dream source scan exceeds its budget");
    StoreError::Conflict(reason.into())
}

#[derive(Default)]
struct Scan {
    rows: usize,
    payload_bytes: usize,
    candidates: Vec<(DateTime<FixedOffset>, DreamSource)>,
}

impl Scan {
    fn charge(&mut self, row: &SwarmItemRow) -> Result<(), StoreError> {
        self.rows += 1;
        if self.rows > MAX_ROWS {
            return Err(limit("dream source scan exceeds 2000 rows"));
        }
        self.payload_bytes += serde_json::to_vec(&row.payload)
            .map_err(|_| StoreError::Unavailable("dream source payload is unreadable".into()))?
            .len();
        if self.payload_bytes > MAX_PAYLOAD_BYTES {
            return Err(limit("dream source scan exceeds 8 MiB"));
        }
        Ok(())
    }

    async fn read(
        &mut self,
        store: &dyn SwarmStore,
        member: &StoreMember,
        mut after: u64,
    ) -> Result<(), StoreError> {
        let session = member.cursor.id.as_str();
        let mut previous = None;
        let start = self.candidates.len();
        loop {
            let page = store.swarm_items_after(session, after, PAGE).await?;
            let last = page.len() < PAGE as usize;
            for row in page {
                self.charge(&row)?;
                if row.logical_id != session || row.seq <= after {
                    return Err(StoreError::Conflict(
                        "invalid dream source log order".into(),
                    ));
                }
                after = row.seq;
                let source = match project(store, member, &row).await? {
                    Projection::Skip => continue,
                    Projection::Pending => return Ok(()),
                    Projection::Eligible(source) => source,
                };
                let observed = DateTime::parse_from_rfc3339(&row.created_at)
                    .map_err(|_| StoreError::Conflict("invalid dream source timestamp".into()))?;
                // Clock rollback must never let a later correction overtake
                // the earlier item in its own session.
                let at = previous.map_or(observed, |last| observed.max(last));
                previous = Some(at);
                self.candidates.push((at, source));
                if self.candidates.len() - start == MAX_NEW {
                    // No later item from this root could fit the global prefix.
                    return Ok(());
                }
            }
            if last {
                return Ok(());
            }
        }
    }

    fn merge(mut self) -> Vec<DreamSource> {
        self.candidates.sort_by(|(at, a), (bt, b)| {
            (at, &a.root_session_id, a.seq).cmp(&(bt, &b.root_session_id, b.seq))
        });
        let mut bytes = 0;
        let mut batch = Vec::new();
        for (_, source) in self.candidates {
            // The extractor discards oversized messages and advances their
            // cursor. Never truncate a prefix into a valid memory directive.
            if source.text.len() <= MAX_MESSAGE {
                bytes += source.text.len();
            }
            if bytes > MAX_BYTES || batch.len() == MAX_NEW {
                break;
            }
            batch.push(source);
        }
        batch
    }
}

enum Projection {
    Skip,
    Pending,
    Eligible(DreamSource),
}

/// Both scheduler targets use a UUIDv5 input id. Client idempotency keys
/// hashed into the same namespace are indistinguishable in legacy receipts,
/// so they are also excluded. The two no-inputId forms are the actor's
/// initial:<root> key and the older random initial item.
fn interactive(item: &ItemView, root: &str) -> bool {
    let Some(payload) = item.payload.as_object() else {
        return false;
    };
    if !payload
        .keys()
        .all(|k| matches!(k.as_str(), "role" | "text" | "inputId"))
    {
        return false;
    }
    let allowed_uuid = |id: &str| Uuid::parse_str(id).is_ok_and(|id| id.get_version_num() != 5);
    match payload.get("inputId") {
        Some(Value::String(id)) => {
            item.item_id.strip_prefix(USER_ITEM_PREFIX) == Some(id.as_str()) && allowed_uuid(id)
        }
        None => {
            item.item_id
                .strip_prefix(USER_ITEM_PREFIX)
                .and_then(|key| key.strip_prefix("initial:"))
                == Some(root)
                || item.item_id.strip_prefix("itim_").is_some_and(allowed_uuid)
        }
        _ => false,
    }
}

/// The actor appends an item before reserving its turn. Do not advance
/// through that window. A steer can permanently retain an accepted receipt
/// but has no turn of its own, so recognize its canonical fingerprint.
async fn pending_reservation(
    store: &dyn SwarmStore,
    session: &str,
    item: &ItemView,
) -> Result<bool, StoreError> {
    let Some(id) = item.item_id.strip_prefix(USER_ITEM_PREFIX) else {
        return Ok(false);
    };
    let Some(receipt) = store.swarm_get_input(session, id).await? else {
        return Ok(false);
    };
    if receipt.state != InputState::Accepted {
        return Ok(false);
    }
    let steer = InputSubmission {
        input_id: id.to_owned(),
        kind: InputKind::User,
        mode: InputMode::Steer,
        text: item
            .payload
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_owned),
        attachments: Vec::new(),
        plugin_selections: Vec::new(),
        original_draft: None,
    };
    Ok(receipt.fingerprint != steer.fingerprint())
}

async fn project(
    store: &dyn SwarmStore,
    member: &StoreMember,
    row: &SwarmItemRow,
) -> Result<Projection, StoreError> {
    if row.kind != ItemKind::Message || !row.source.is_root() || row.source.task_id.is_some() {
        return Ok(Projection::Skip);
    }
    let item = row.to_view();
    if item.is_recovered_row() || item.message_role() != Some("user") {
        return Ok(Projection::Skip);
    }
    let turn_id = turn_id_for_item(&item.item_id);
    let Some(turn) = store.swarm_get_turn(&row.logical_id, &turn_id).await? else {
        return Ok(
            if pending_reservation(store, &row.logical_id, &item).await? {
                Projection::Pending
            } else {
                Projection::Skip
            },
        );
    };
    if turn.logical_id != row.logical_id || turn.turn_id != turn_id {
        return Err(StoreError::Conflict(
            "dream source turn identity changed".into(),
        ));
    }
    if turn.subagent_id.is_some() {
        return Ok(Projection::Skip);
    }
    if turn.status.is_open() {
        return Ok(Projection::Pending);
    }
    if turn.status != TurnStatus::Completed
        || row.truncated
        || !interactive(&item, &member.root_session_id)
    {
        return Ok(Projection::Skip);
    }
    let Some(text) = row.payload.get("text").and_then(Value::as_str) else {
        return Ok(Projection::Skip);
    };
    Ok(Projection::Eligible(DreamSource {
        session_id: row.logical_id.clone(),
        root_session_id: member.root_session_id.clone(),
        turn_id,
        seq: row.seq,
        text: text.to_owned(),
    }))
}

pub(super) async fn collect(
    store: &dyn SwarmStore,
    memory: &str,
    history: &str,
) -> Result<Vec<DreamSource>, StoreError> {
    let catalog = store.swarm_catalog()?;
    let cursors = cursors(catalog, memory, history).await?;
    let members = catalog.list_members(history, None, MAX_MEMBERS).await?;
    if members.len() > MAX_MEMBERS as usize {
        return Err(limit("dream source history exceeds 32 enrolled sessions"));
    }
    let mut scan = Scan::default();
    let mut seen = BTreeSet::new();
    for member in &members {
        if !seen.insert(&member.root_session_id) {
            return Err(StoreError::Conflict("duplicate dream source root".into()));
        }
        let after = cursors
            .get(&member.root_session_id)
            .copied()
            .unwrap_or_default();
        scan.read(store, member, after).await?;
    }
    // Recheck after the reads. Deleting and recreating a logical session
    // must not lend its new rows the old enrollment or cursor.
    for member in &members {
        let current = store.swarm_get_session(&member.cursor.id).await?;
        if current.is_none_or(|s| s.root_session_id != member.root_session_id) {
            return Err(StoreError::Conflict("dream source root changed".into()));
        }
    }
    Ok(scan.merge())
}
