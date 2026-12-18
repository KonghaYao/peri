//! A feed cursor is durable only together with the deliveries it discovered.
//! Confirmations retain the deduplication key, never the question or answer.
use super::{feeds, invalid, Arc, BTreeMap, Domain, Factory, FollowUp, Receipts, Result};
use crate::storage::PeriTx;
use rs_board::core::Request;
use rusqlite::params;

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
    fn load(tx: PeriTx<'_>) -> Result<Self> {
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
        for actor in old.joined.keys().filter(|a| !self.employees.contains(*a)) {
            tx.db.execute(
                "DELETE FROM peri_member WHERE board_id=?1 AND actor=?2",
                params![tx.board_id, actor],
            )?;
        }
        let reordered = old.scan != feeds.scan;
        if reordered {
            // Clear the affected positions first so swapping two slots never
            // transiently violates UNIQUE(board_id, scan_seq).
            tx.db.execute(
                "UPDATE peri_member SET scan_seq=NULL WHERE board_id=?1 AND scan_seq IS NOT NULL",
                [tx.board_id],
            )?;
        }
        let scan: BTreeMap<_, _> = feeds.scan.iter().enumerate().map(|(i, a)| (a, i)).collect();
        let mut upsert = tx.db.prepare(
            "INSERT INTO peri_member
             (board_id,actor,joined_generation,inbox_cursor,watch_channel,watch_since,scan_seq)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(board_id,actor) DO UPDATE SET
             joined_generation=excluded.joined_generation,inbox_cursor=excluded.inbox_cursor,
             watch_channel=excluded.watch_channel,watch_since=excluded.watch_since,
             scan_seq=excluded.scan_seq",
        )?;
        for actor in &self.employees {
            let watch = feeds.watches.get(actor);
            let position = scan.get(actor);
            let joined = feeds
                .joined
                .get(actor)
                .ok_or_else(|| invalid("missing employee generation"))?;
            let cursor = feeds
                .inboxes
                .get(actor)
                .ok_or_else(|| invalid("missing inbox cursor"))?;
            if (!reordered || position.is_none())
                && old.joined.get(actor) == Some(joined)
                && old.inboxes.get(actor) == Some(cursor)
                && old.watches.get(actor) == watch
            {
                continue;
            }
            upsert.execute(params![
                tx.board_id,
                actor,
                joined,
                cursor,
                watch.map(|w| &w.channel),
                watch.map(|w| w.since),
                position
            ])?;
        }
        Ok(())
    }

    fn store_feed(&self, tx: PeriTx<'_>, new_ids: &[String]) -> Result<()> {
        let count = tx.db.execute(
            "UPDATE peri_feed SET event_cursor=?2,generation=?3 WHERE board_id=?1",
            params![tx.board_id, self.cursor, self.feeds.generation],
        )?;
        if count != 1 {
            return Err(invalid("missing board feed"));
        }
        let mut insert = tx.db.prepare(
            "INSERT INTO peri_delivery (board_id,session_id,delivery_id,state,actor,task_id,message_id)
             VALUES (?1,?2,?3,'pending',?4,?5,?6)",
        )?;
        for id in new_ids {
            let p = &self.pending[id];
            insert.execute(params![
                tx.board_id,
                p.session,
                id,
                p.actor,
                p.task,
                p.message
            ])?;
        }
        Ok(())
    }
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

    pub(super) async fn save(&mut self, domain: &Domain, mut next: Receipts) -> Result<()> {
        let principal = domain.principal();
        let old = self.receipts.feeds.clone();
        let new_ids: Vec<_> = next
            .pending
            .keys()
            .filter(|id| !self.receipts.pending.contains_key(*id))
            .cloned()
            .collect();
        self.needs_refresh = true;
        self.receipts = domain
            .transact(move |commands, tx| {
                next.feeds.apply_changes(&old, &principal, commands)?;
                next.store_members(tx, &old)?;
                next.store_feed(tx, &new_ids)?;
                Ok(next)
            })
            .await?;
        self.needs_refresh = false;
        Ok(())
    }

    pub(super) async fn confirm(
        &mut self,
        domain: &Domain,
        session: &str,
        id: &str,
        reply: Option<Request>,
    ) -> Result<()> {
        let session = session.to_owned();
        let id = id.to_owned();
        let pending = self.receipts.pending.contains_key(&id);
        self.needs_refresh = true;
        let (session, id) = domain
            .transact(move |commands, tx| {
                if let Some(req) = reply {
                    commands.execute(&req)?;
                }
                let keys = params![tx.board_id, session, id];
                if pending {
                    let count = tx.db.execute(
                        "UPDATE peri_delivery
                         SET state='acked',actor=NULL,task_id=NULL,message_id=NULL
                         WHERE board_id=?1 AND session_id=?2
                         AND delivery_id=?3 AND state='pending'",
                        keys,
                    )?;
                    if count != 1 {
                        return Err(invalid("stale board delivery"));
                    }
                } else {
                    // Task notifications are computed when polling. Only their
                    // explicit acknowledgement needs a durable row.
                    tx.db.execute(
                        "INSERT INTO peri_delivery (board_id,session_id,delivery_id,state)
                         VALUES (?1,?2,?3,'acked')
                         ON CONFLICT(board_id,session_id,delivery_id) DO NOTHING",
                        keys,
                    )?;
                }
                Ok((session, id))
            })
            .await?;
        self.receipts.pending.remove(&id);
        Arc::make_mut(&mut self.receipts.confirmed)
            .entry(session)
            .or_default()
            .insert(id);
        self.needs_refresh = false;
        Ok(())
    }
}
