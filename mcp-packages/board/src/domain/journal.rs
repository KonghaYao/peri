//! A workspace's private policy and claim receipts. The SDK owns the task
//! graph. Only committed plans and attempts are visible after reopening.
use super::{invalid, key, label, Result, PLAN, SESSION};
use crate::storage::PeriTx;
use rs_board::{ClaimProof, Message, TaskState};
use rusqlite::params;
use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const SCHEMA: &str = "
CREATE TABLE peri_plan (
    board_id TEXT NOT NULL REFERENCES boards(board_id) ON DELETE CASCADE,
    session_id TEXT NOT NULL, request_id TEXT NOT NULL,
    digest TEXT NOT NULL, channel TEXT NOT NULL,
    phase TEXT NOT NULL CHECK (phase IN ('open','paused','canceled')),
    PRIMARY KEY (board_id, session_id, request_id)
) STRICT;
CREATE TABLE peri_attempt (
    board_id TEXT NOT NULL REFERENCES boards(board_id) ON DELETE CASCADE,
    task_id TEXT NOT NULL, epoch INTEGER NOT NULL CHECK (epoch > 0),
    claim_key TEXT NOT NULL, actor TEXT NOT NULL, revision INTEGER NOT NULL,
    started_ms INTEGER NOT NULL, ended_ms INTEGER,
    proof BLOB, settlement_digest TEXT,
    outcome TEXT CHECK (outcome IN ('completed','failed','blocked','ready','canceled')),
    PRIMARY KEY (board_id, task_id, epoch), UNIQUE (board_id, claim_key),
    CHECK ((outcome IS NULL) = (ended_ms IS NULL)),
    CHECK ((outcome IS NULL) = (proof IS NOT NULL)),
    CHECK ((outcome IS NOT NULL AND outcome != 'canceled') = (settlement_digest IS NOT NULL))
) STRICT;
CREATE UNIQUE INDEX peri_live_attempt ON peri_attempt(board_id, task_id) WHERE ended_ms IS NULL;
CREATE TABLE peri_result (
    board_id TEXT NOT NULL, task_id TEXT NOT NULL, epoch INTEGER NOT NULL,
    body BLOB NOT NULL CHECK (length(body) > 0),
    PRIMARY KEY (board_id, task_id, epoch),
    FOREIGN KEY (board_id, task_id, epoch)
        REFERENCES peri_attempt(board_id, task_id, epoch) ON DELETE CASCADE
        DEFERRABLE INITIALLY DEFERRED
) STRICT;
";

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Dispatch {
    Open,
    Paused,
    Canceled,
}

impl Dispatch {
    fn phase(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Paused => "paused",
            Self::Canceled => "canceled",
        }
    }
}

pub(super) struct Plan {
    pub session: String,
    pub request: String,
    pub channel: String,
    pub digest: String,
    pub dispatch: Dispatch,
}

#[derive(Clone)]
pub(super) struct Receipt {
    pub task_id: String,
    pub actor: String,
    pub epoch: u64,
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
    pub revision: u64,
    pub proof: Option<ClaimProof>,
    pub settlement: Option<String>,
    pub committed: bool,
    pub outcome: Option<TaskState>,
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl Receipt {
    pub fn retire(&mut self, state: TaskState) {
        self.committed = true;
        self.proof = None;
        self.ended_ms = Some(now_ms());
        self.outcome = Some(state);
        if state == TaskState::Canceled {
            self.settlement = None;
        }
    }
}

#[derive(Default)]
pub(super) struct Journal {
    pub plans: BTreeMap<String, Plan>,
    pub claims: BTreeMap<String, Receipt>,
    // A plan may only change phase. Once a claim is settled it is immutable.
    // Keep the old mutable values so polling writes only actual changes.
    phases: BTreeMap<String, Dispatch>,
    proofs: BTreeMap<String, Option<Vec<u8>>>,
}

impl Journal {
    pub fn load(tx: PeriTx<'_>) -> Result<Self> {
        let mut journal = Self::default();
        let mut plans = tx.db.prepare_cached(
            "SELECT session_id, request_id, channel, digest, phase FROM peri_plan WHERE board_id=?1"
        )?;
        let mut rows = plans.query([tx.board_id])?;
        while let Some(row) = rows.next()? {
            let dispatch = match row.get::<_, String>(4)?.as_str() {
                "open" => Dispatch::Open,
                "paused" => Dispatch::Paused,
                "canceled" => Dispatch::Canceled,
                _ => return Err(invalid("unknown plan phase")),
            };
            let plan = Plan {
                session: row.get(0)?,
                request: row.get(1)?,
                channel: row.get(2)?,
                digest: row.get(3)?,
                dispatch,
            };
            let id = key(&[&plan.session, &plan.request]);
            journal.phases.insert(id.clone(), dispatch);
            journal.plans.insert(id, plan);
        }

        let mut attempts = tx.db.prepare_cached(
            "SELECT claim_key, task_id, epoch, actor, revision, started_ms, ended_ms, proof,
                    settlement_digest, outcome FROM peri_attempt WHERE board_id=?1",
        )?;
        let mut rows = attempts.query([tx.board_id])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let bytes: Option<Vec<u8>> = row.get(7)?;
            let proof = bytes.as_deref().map(serde_json::from_slice).transpose()?;
            let outcome = row
                .get::<_, Option<String>>(9)?
                .map(|s| s.parse().map_err(invalid))
                .transpose()?;
            journal.proofs.insert(id.clone(), bytes);
            journal.claims.insert(
                id,
                Receipt {
                    task_id: row.get(1)?,
                    epoch: row.get(2)?,
                    actor: row.get(3)?,
                    revision: row.get(4)?,
                    started_ms: row.get(5)?,
                    ended_ms: row.get(6)?,
                    proof,
                    settlement: row.get(8)?,
                    committed: outcome.is_some(),
                    outcome,
                },
            );
        }
        Ok(journal)
    }

    pub fn save(&self, tx: PeriTx<'_>) -> Result<()> {
        for (id, plan) in &self.plans {
            if self.phases.get(id) == Some(&plan.dispatch) {
                continue;
            }
            tx.db.execute(
                "INSERT INTO peri_plan(board_id, session_id, request_id, digest, channel, phase)
                 VALUES (?1,?2,?3,?4,?5,?6)
                 ON CONFLICT(board_id,session_id,request_id) DO UPDATE SET phase=excluded.phase",
                params![
                    tx.board_id,
                    plan.session,
                    plan.request,
                    plan.digest,
                    plan.channel,
                    plan.dispatch.phase()
                ],
            )?;
        }
        for (id, receipt) in &self.claims {
            let proof = receipt.proof.as_ref().map(serde_json::to_vec).transpose()?;
            if self.proofs.get(id) == Some(&proof) {
                continue;
            }
            let changed = tx.db.execute(
                "INSERT INTO peri_attempt(board_id,task_id,epoch,claim_key,actor,revision,
                         started_ms,ended_ms,proof,settlement_digest,outcome)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
                 ON CONFLICT(board_id,task_id,epoch) DO UPDATE SET ended_ms=excluded.ended_ms,
                    proof=excluded.proof, settlement_digest=excluded.settlement_digest, outcome=excluded.outcome
                 WHERE peri_attempt.claim_key=excluded.claim_key AND peri_attempt.ended_ms IS NULL",
                params![tx.board_id, receipt.task_id, receipt.epoch, id, receipt.actor,
                        receipt.revision, receipt.started_ms, receipt.ended_ms, proof,
                        receipt.settlement, receipt.outcome.map(TaskState::as_str)],
            )?;
            if changed != 1 {
                return Err(invalid("conflicting or already settled claim"));
            }
        }
        Ok(())
    }

    pub fn plan_id(root: &Message) -> String {
        key(&[label(root, SESSION), label(root, PLAN)])
    }

    pub fn plan(&self, root: &Message) -> Option<&Plan> {
        self.plans.get(&Self::plan_id(root))
    }

    pub fn canceled(&self, root: &Message) -> bool {
        self.plan(root)
            .is_some_and(|plan| plan.dispatch == Dispatch::Canceled)
    }

    pub fn revoke(&mut self, id: &str) -> bool {
        let mut changed = false;
        for attempt in self.claims.values_mut() {
            if !attempt.committed && attempt.task_id == id {
                attempt.retire(TaskState::Canceled);
                changed = true;
            }
        }
        changed
    }

    pub fn published(&self, root: &Message) -> bool {
        self.plan(root).is_some()
    }

    pub fn active(&self, root: &Message) -> bool {
        self.plan(root)
            .is_some_and(|plan| plan.dispatch == Dispatch::Open)
    }

    pub fn notifiable(&self, root: &Message) -> bool {
        self.plan(root)
            .is_some_and(|plan| matches!(plan.dispatch, Dispatch::Open | Dispatch::Paused))
    }
}
