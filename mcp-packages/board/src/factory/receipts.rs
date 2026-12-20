//! A feed cursor is durable only together with the deliveries it discovered.
//! Confirmations retain the deduplication key, never the question or answer.
use super::{feeds, invalid, Arc, BTreeMap, BTreeSet, Domain, Factory, FollowUp, Receipts, Result};
use crate::domain::DomainError;
use crate::storage::PeriTx;
use rs_board::{Client, Commands};
use rusqlite::{params, OptionalExtension};

type StoredDelivery = (String, Option<String>, Option<String>, Option<String>);

pub(crate) const SCHEMA: &str = "
CREATE TABLE peri_member (
    board_id TEXT NOT NULL REFERENCES boards(board_id) ON DELETE CASCADE,
    actor TEXT NOT NULL,
    joined_generation INTEGER NOT NULL,
    inbox_cursor INTEGER NOT NULL,
    watch_channel TEXT, watch_since INTEGER, scan_seq INTEGER,
    PRIMARY KEY (board_id, actor), UNIQUE (board_id, scan_seq),
    CHECK ((watch_channel IS NULL) = (watch_since IS NULL))
) STRICT;
CREATE TABLE peri_feed (
    board_id TEXT PRIMARY KEY REFERENCES boards(board_id) ON DELETE CASCADE,
    event_cursor TEXT NOT NULL DEFAULT '0',
    generation INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE TABLE peri_delivery (
    board_id TEXT NOT NULL REFERENCES boards(board_id) ON DELETE CASCADE,
    session_id TEXT NOT NULL, delivery_id TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending','acked')),
    actor TEXT, task_id TEXT, message_id TEXT,
    PRIMARY KEY (board_id, session_id, delivery_id),
    CHECK ((state = 'pending' AND actor IS NOT NULL AND task_id IS NOT NULL AND message_id IS NOT NULL)
        OR (state = 'acked' AND actor IS NULL AND task_id IS NULL AND message_id IS NULL))
) STRICT;
";

impl Receipts {
    pub(super) fn load(tx: PeriTx<'_>) -> Result<Self> {
        let mut receipts = Self::default();
        let feeds = &mut receipts.feeds;
        (receipts.cursor, feeds.generation) = tx.db.query_row(
            "SELECT event_cursor,generation FROM peri_feed WHERE board_id=?1",
            [tx.board_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;

        let mut members = tx.db.prepare(
            "SELECT actor,joined_generation,inbox_cursor,watch_channel,watch_since,scan_seq
             FROM peri_member WHERE board_id=?1 ORDER BY scan_seq",
        )?;
        let mut rows = members.query([tx.board_id])?;
        while let Some(row) = rows.next()? {
            let actor: String = row.get(0)?;
            receipts.employees.insert(actor.clone());
            feeds.joined.insert(actor.clone(), row.get(1)?);
            feeds.inboxes.insert(actor.clone(), row.get(2)?);
            if let Some(channel) = row.get(3)? {
                feeds.watches.insert(
                    actor.clone(),
                    feeds::Subscription {
                        channel,
                        since: row.get(4)?,
                    },
                );
            }
            if row.get::<_, Option<usize>>(5)?.is_some() {
                feeds.scan.push_back(actor);
            }
        }

        let mut deliveries = tx.db.prepare(
            "SELECT session_id,delivery_id,state,actor,task_id,message_id
             FROM peri_delivery WHERE board_id=?1",
        )?;
        let mut rows = deliveries.query([tx.board_id])?;
        let confirmed = Arc::make_mut(&mut receipts.confirmed);
        while let Some(row) = rows.next()? {
            let session: String = row.get(0)?;
            let id: String = row.get(1)?;
            match row.get::<_, String>(2)?.as_str() {
                "acked" => {
                    confirmed.entry(session).or_default().insert(id);
                }
                "pending" => {
                    // Message IDs are unique within this board, even across sessions.
                    let pending = FollowUp {
                        session,
                        actor: row.get(3)?,
                        task: row.get(4)?,
                        message: row.get(5)?,
                    };
                    if receipts.pending.insert(id, pending).is_some() {
                        return Err(invalid("duplicate pending message"));
                    }
                }
                _ => return Err(invalid("invalid board delivery state")),
            }
        }
        Ok(receipts)
    }

    fn store_members(&self, tx: PeriTx<'_>, old: &feeds::Feeds) -> Result<()> {
        let feeds = &self.feeds;
        // `scan` is loaded in scan_seq order and every store writes
        // contiguous positions, so a position identifies the old row too.
        let old_positions: BTreeMap<&str, i64> = old
            .scan
            .iter()
            .enumerate()
            .map(|(index, actor)| (actor.as_str(), index as i64))
            .collect();
        let row =
            |actor: &String| -> Result<(u64, u64, Option<&feeds::Subscription>, Option<i64>)> {
                let cursor = *old
                    .inboxes
                    .get(actor)
                    .ok_or_else(|| invalid("missing inbox cursor"))?;
                Ok((
                    old.joined[actor],
                    cursor,
                    old.watches.get(actor),
                    old_positions.get(actor.as_str()).copied(),
                ))
            };
        for actor in old
            .joined
            .keys()
            .filter(|actor| !self.employees.contains(*actor))
        {
            let (joined, cursor, watch, scan) = row(actor)?;
            let count = tx.db.execute(
                "DELETE FROM peri_member WHERE board_id=?1 AND actor=?2
                 AND joined_generation=?3 AND inbox_cursor=?4
                 AND watch_channel IS ?5 AND watch_since IS ?6 AND scan_seq IS ?7",
                params![
                    tx.board_id,
                    actor,
                    joined,
                    cursor,
                    watch.map(|w| w.channel.as_str()),
                    watch.map(|w| w.since),
                    scan
                ],
            )?;
            if count != 1 {
                return Err(DomainError::ReceiptsChanged);
            }
        }
        let reordered = old.scan != feeds.scan;
        let mut cleared: BTreeSet<&str> = BTreeSet::new();
        if reordered {
            for actor in old.scan.iter().filter(|a| self.employees.contains(*a)) {
                let (joined, cursor, watch, scan) = row(actor)?;
                let count = tx.db.execute(
                    "UPDATE peri_member SET scan_seq=NULL
                     WHERE board_id=?1 AND actor=?2
                     AND joined_generation=?3 AND inbox_cursor=?4
                     AND watch_channel IS ?5 AND watch_since IS ?6 AND scan_seq IS ?7",
                    params![
                        tx.board_id,
                        actor,
                        joined,
                        cursor,
                        watch.map(|w| w.channel.as_str()),
                        watch.map(|w| w.since),
                        scan
                    ],
                )?;
                if count != 1 {
                    return Err(DomainError::ReceiptsChanged);
                }
                cleared.insert(actor.as_str());
            }
        }
        let scan: BTreeMap<&str, i64> = feeds
            .scan
            .iter()
            .enumerate()
            .map(|(index, actor)| (actor.as_str(), index as i64))
            .collect();
        let mut insert = tx.db.prepare(
            "INSERT INTO peri_member
             (board_id,actor,joined_generation,inbox_cursor,watch_channel,watch_since,scan_seq)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(board_id,actor) DO NOTHING",
        )?;
        for actor in &self.employees {
            let watch = feeds.watches.get(actor);
            let position = scan.get(actor.as_str()).copied();
            let joined = *feeds
                .joined
                .get(actor)
                .ok_or_else(|| invalid("missing employee generation"))?;
            let cursor = *feeds
                .inboxes
                .get(actor)
                .ok_or_else(|| invalid("missing inbox cursor"))?;
            let Some(old_joined) = old.joined.get(actor) else {
                let count = insert.execute(params![
                    tx.board_id,
                    actor,
                    joined,
                    cursor,
                    watch.map(|w| w.channel.as_str()),
                    watch.map(|w| w.since),
                    position
                ])?;
                if count != 1 {
                    return Err(DomainError::ReceiptsChanged);
                }
                continue;
            };
            let old_cursor = *old
                .inboxes
                .get(actor)
                .ok_or_else(|| invalid("missing inbox cursor"))?;
            let old_watch = old.watches.get(actor);
            let old_scan = old_positions.get(actor.as_str()).copied();
            let unchanged = *old_joined == joined
                && old_cursor == cursor
                && old_watch == watch
                && old_scan == position;
            if cleared.contains(actor.as_str()) {
                if position.is_none()
                    && *old_joined == joined
                    && old_cursor == cursor
                    && old_watch == watch
                {
                    continue;
                }
                let count = tx.db.execute(
                    "UPDATE peri_member SET joined_generation=?2,inbox_cursor=?3,
                     watch_channel=?4,watch_since=?5,scan_seq=?6
                     WHERE board_id=?1 AND actor=?7
                     AND joined_generation=?8 AND inbox_cursor=?9
                     AND watch_channel IS ?10 AND watch_since IS ?11
                     AND scan_seq IS NULL",
                    params![
                        tx.board_id,
                        joined,
                        cursor,
                        watch.map(|w| w.channel.as_str()),
                        watch.map(|w| w.since),
                        position,
                        actor,
                        *old_joined,
                        old_cursor,
                        old_watch.map(|w| w.channel.as_str()),
                        old_watch.map(|w| w.since)
                    ],
                )?;
                if count != 1 {
                    return Err(DomainError::ReceiptsChanged);
                }
            } else if !unchanged {
                let count = tx.db.execute(
                    "UPDATE peri_member SET joined_generation=?2,inbox_cursor=?3,
                     watch_channel=?4,watch_since=?5,scan_seq=?6
                     WHERE board_id=?1 AND actor=?7
                     AND joined_generation=?8 AND inbox_cursor=?9
                     AND watch_channel IS ?10 AND watch_since IS ?11
                     AND scan_seq IS ?12",
                    params![
                        tx.board_id,
                        joined,
                        cursor,
                        watch.map(|w| w.channel.as_str()),
                        watch.map(|w| w.since),
                        position,
                        actor,
                        *old_joined,
                        old_cursor,
                        old_watch.map(|w| w.channel.as_str()),
                        old_watch.map(|w| w.since),
                        old_scan
                    ],
                )?;
                if count != 1 {
                    return Err(DomainError::ReceiptsChanged);
                }
            }
        }
        Ok(())
    }

    fn store_feed(&self, tx: PeriTx<'_>, base: &Receipts) -> Result<()> {
        if self.cursor != base.cursor || self.feeds.generation != base.feeds.generation {
            let count = tx.db.execute(
                "UPDATE peri_feed SET event_cursor=?2,generation=?3
                 WHERE board_id=?1 AND event_cursor=?4 AND generation=?5",
                params![
                    tx.board_id,
                    self.cursor,
                    self.feeds.generation,
                    base.cursor,
                    base.feeds.generation
                ],
            )?;
            if count != 1 {
                return Err(DomainError::ReceiptsChanged);
            }
        }
        let mut insert = tx.db.prepare(
            "INSERT INTO peri_delivery (board_id,session_id,delivery_id,state,actor,task_id,message_id)
             VALUES (?1,?2,?3,'pending',?4,?5,?6)
             ON CONFLICT(board_id,session_id,delivery_id) DO NOTHING",
        )?;
        for (id, p) in &self.pending {
            if base.pending.contains_key(id) {
                continue;
            }
            if base
                .confirmed
                .get(&p.session)
                .is_some_and(|acked| acked.contains(id))
            {
                continue;
            }
            let count = insert.execute(params![
                tx.board_id,
                p.session,
                id,
                p.actor,
                p.task,
                p.message
            ])?;
            if count != 1 {
                let existing: Option<StoredDelivery> = tx
                    .db
                    .query_row(
                        "SELECT state,actor,task_id,message_id FROM peri_delivery
                         WHERE board_id=?1 AND session_id=?2 AND delivery_id=?3",
                        params![tx.board_id, p.session, id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                    )
                    .optional()?;
                let same_pending =
                    existing
                        .as_ref()
                        .is_some_and(|(state, actor, task, message)| {
                            state == "pending"
                                && actor.as_deref() == Some(p.actor.as_str())
                                && task.as_deref() == Some(p.task.as_str())
                                && message.as_deref() == Some(p.message.as_str())
                        });
                let already_acked = existing
                    .as_ref()
                    .is_some_and(|(state, ..)| state == "acked");
                if !same_pending && !already_acked {
                    return Err(DomainError::ReceiptsChanged);
                }
            }
        }
        Ok(())
    }
}

pub(super) fn max_cursor(left: &str, right: &str) -> String {
    match (left.parse::<u64>(), right.parse::<u64>()) {
        (Ok(a), Ok(b)) => {
            if a >= b {
                left.to_owned()
            } else {
                right.to_owned()
            }
        }
        _ => {
            if left >= right {
                left.to_owned()
            } else {
                right.to_owned()
            }
        }
    }
}

#[cfg(test)]
fn merge_scan(
    base: &std::collections::VecDeque<String>,
    proposed: &std::collections::VecDeque<String>,
    fresh: &mut std::collections::VecDeque<String>,
) {
    let base_set: BTreeSet<&String> = base.iter().collect();
    let proposed_set: BTreeSet<&String> = proposed.iter().collect();
    fresh.retain(|actor| !(base_set.contains(actor) && !proposed_set.contains(actor)));
    let present_common: Vec<String> = fresh
        .iter()
        .filter(|actor| base_set.contains(*actor) && proposed_set.contains(*actor))
        .cloned()
        .collect();
    let desired: Vec<String> = proposed
        .iter()
        .filter(|actor| present_common.contains(*actor))
        .cloned()
        .collect();
    if present_common != desired {
        let first = fresh
            .iter()
            .position(|actor| present_common.contains(actor))
            .unwrap_or(fresh.len());
        fresh.retain(|actor| !present_common.contains(actor));
        let at = first.min(fresh.len());
        for (offset, actor) in desired.into_iter().enumerate() {
            fresh.insert(at + offset, actor);
        }
    }
    for actor in proposed {
        if !base_set.contains(actor) && !fresh.contains(actor) {
            fresh.push_back(actor.clone());
        }
    }
}

/// Apply the local delta between `base` and `proposed` onto a freshly loaded
/// receipt snapshot. Concurrent changes in untouched fields survive while
/// counters and cursors only move forward.
#[cfg(test)]
pub(super) fn merge_snapshot(
    fresh: &Receipts,
    base: &Receipts,
    proposed: &Receipts,
    merged: &mut Receipts,
) -> Result<()> {
    if proposed.feeds.generation < base.feeds.generation {
        return Err(invalid("receipt generation moved backwards"));
    }
    for actor in base.employees.difference(&proposed.employees) {
        if fresh.employees.contains(actor)
            && fresh.feeds.joined.get(actor) != base.feeds.joined.get(actor)
        {
            return Err(DomainError::ReceiptsChanged);
        }
        merged.employees.remove(actor);
        merged.feeds.joined.remove(actor);
        merged.feeds.watches.remove(actor);
        merged.feeds.inboxes.remove(actor);
        merged.feeds.scan.retain(|queued| queued != actor);
    }
    let delta_gen = proposed.feeds.generation - base.feeds.generation;
    let proposed_gen = proposed.feeds.generation;
    let new_gen = merged.feeds.generation.saturating_add(delta_gen);
    let map_gen = |value: u64| -> u64 {
        if proposed_gen >= value {
            new_gen.saturating_sub(proposed_gen - value)
        } else {
            value
        }
    };
    for actor in proposed.employees.difference(&base.employees) {
        if merged.employees.contains(actor) {
            continue;
        }
        merged.employees.insert(actor.clone());
        let joined = proposed
            .feeds
            .joined
            .get(actor)
            .copied()
            .ok_or_else(|| invalid("missing employee generation"))?;
        merged.feeds.joined.insert(actor.clone(), map_gen(joined));
    }
    for actor in base.employees.intersection(&proposed.employees) {
        let old = base
            .feeds
            .joined
            .get(actor)
            .ok_or_else(|| invalid("missing employee generation"))?;
        let new = proposed
            .feeds
            .joined
            .get(actor)
            .ok_or_else(|| invalid("missing employee generation"))?;
        if old != new && merged.employees.contains(actor) {
            merged.feeds.joined.insert(actor.clone(), map_gen(*new));
        }
    }
    merged.feeds.generation = new_gen;
    for (actor, old) in &base.feeds.watches {
        match proposed.feeds.watches.get(actor) {
            None => match fresh.feeds.watches.get(actor) {
                None => {}
                Some(current) if current == old => {
                    merged.feeds.watches.remove(actor);
                }
                Some(_) => return Err(DomainError::ReceiptsChanged),
            },
            Some(sub) if sub != old => match fresh.feeds.watches.get(actor) {
                Some(current) if current == old => {
                    if merged.employees.contains(actor) {
                        merged.feeds.watches.insert(
                            actor.clone(),
                            feeds::Subscription {
                                channel: sub.channel.clone(),
                                since: map_gen(sub.since),
                            },
                        );
                    }
                }
                Some(current) if current.channel == sub.channel => {}
                _ => return Err(DomainError::ReceiptsChanged),
            },
            Some(_) => {}
        }
    }
    for (actor, sub) in &proposed.feeds.watches {
        if base.feeds.watches.get(actor) == Some(sub) {
            continue;
        }
        if base.feeds.watches.contains_key(actor) {
            continue;
        }
        if !merged.employees.contains(actor) {
            continue;
        }
        let candidate = feeds::Subscription {
            channel: sub.channel.clone(),
            since: map_gen(sub.since),
        };
        if let Some(existing) = merged.feeds.watches.get(actor) {
            if existing.channel != candidate.channel {
                return Err(DomainError::ReceiptsChanged);
            }
        } else {
            merged.feeds.watches.insert(actor.clone(), candidate);
        }
    }
    for (actor, cursor) in &proposed.feeds.inboxes {
        if base.feeds.inboxes.get(actor) == Some(cursor) {
            continue;
        }
        if !merged.employees.contains(actor) {
            continue;
        }
        if base.feeds.joined.contains_key(actor) || merged.feeds.inboxes.contains_key(actor) {
            let current = merged.feeds.inboxes.get(actor).copied().unwrap_or(0);
            merged
                .feeds
                .inboxes
                .insert(actor.clone(), current.max(*cursor));
        }
    }
    if proposed.feeds.scan != base.feeds.scan {
        if fresh.feeds.scan == base.feeds.scan {
            merged.feeds.scan = proposed.feeds.scan.clone();
        } else {
            merge_scan(
                &base.feeds.scan,
                &proposed.feeds.scan,
                &mut merged.feeds.scan,
            );
        }
    }
    if proposed.cursor != base.cursor {
        merged.cursor = max_cursor(&merged.cursor, &proposed.cursor);
    }
    for (id, follow) in &proposed.pending {
        if base.pending.contains_key(id) || merged.pending.contains_key(id) {
            continue;
        }
        if merged
            .confirmed
            .get(&follow.session)
            .is_some_and(|acked| acked.contains(id))
        {
            continue;
        }
        merged.pending.insert(id.clone(), follow.clone());
    }
    Ok(())
}

fn persist(
    loaded: &Receipts,
    next: &mut Receipts,
    principal: &Client,
    commands: &mut Commands<'_>,
    tx: PeriTx<'_>,
) -> Result<()> {
    next.feeds
        .apply_changes(&loaded.feeds, principal, commands)?;
    next.store_members(tx, &loaded.feeds)?;
    next.store_feed(tx, loaded)?;
    Ok(())
}

impl Factory {
    pub async fn open(domain: &Domain) -> Result<Self> {
        let receipts = domain.transact(|_, tx| Receipts::load(tx)).await?;
        Ok(Self {
            receipts,
            needs_refresh: false,
        })
    }

    pub(crate) async fn refresh_if_needed(&mut self, domain: &Domain) -> Result<()> {
        if self.needs_refresh {
            *self = Self::open(domain).await?;
        }
        Ok(())
    }

    /// Reload the durable receipt snapshot under the same transaction gate so
    /// read-only decisions observe the latest roster and delivery states.
    pub(super) async fn reload(&mut self, domain: &Domain) -> Result<()> {
        self.needs_refresh = true;
        let receipts = domain.transact(|_, tx| Receipts::load(tx)).await?;
        self.receipts = receipts;
        self.needs_refresh = false;
        Ok(())
    }

    /// Load the latest receipts inside a write transaction, let the caller
    /// compute and validate its delta against that baseline, then persist
    /// only the rows that changed. A changed baseline aborts and retries.
    pub(super) async fn mutate<T, F>(&mut self, domain: &Domain, change: F) -> Result<T>
    where
        T: Send + 'static,
        F: for<'a, 'b> FnMut(
                &Client,
                &Receipts,
                &mut Receipts,
                &mut Commands<'a>,
                PeriTx<'b>,
            ) -> Result<T>
            + Send
            + 'static,
    {
        let principal = domain.principal();
        let runner = Arc::new(std::sync::Mutex::new(change));
        for attempt in 0..3 {
            let runner = Arc::clone(&runner);
            let principal = principal.clone();
            self.needs_refresh = true;
            let outcome = domain
                .transact(move |commands, tx| {
                    let loaded = Receipts::load(tx)?;
                    let mut next = loaded.clone();
                    let output = {
                        let mut change = runner
                            .lock()
                            .map_err(|_| invalid("receipt change lock poisoned"))?;
                        change(&principal, &loaded, &mut next, commands, tx)?
                    };
                    persist(&loaded, &mut next, &principal, commands, tx)?;
                    Ok((output, next))
                })
                .await;
            match outcome {
                Ok((output, next)) => {
                    self.receipts = next;
                    self.needs_refresh = false;
                    return Ok(output);
                }
                Err(DomainError::ReceiptsChanged) if attempt < 2 => continue,
                Err(error) => return Err(error),
            }
        }
        Err(DomainError::ReceiptsChanged)
    }

    #[cfg(test)]
    pub(super) async fn save(&mut self, domain: &Domain, proposed: Receipts) -> Result<()> {
        let base = self.receipts.clone();
        self.mutate(domain, move |_principal, loaded, next, _commands, _tx| {
            merge_snapshot(loaded, &base, &proposed, next)
        })
        .await
    }
}
