//! Private write-ahead receipts. Task state, edges, and execution evidence
//! always live in rs-board. Never expose journal contents through MCP.
use super::{invalid, key, label, Result, PLAN, SESSION};
use rs_board::Message;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;
use tokio::task::spawn_blocking;

#[derive(Serialize, Deserialize, Default)]
pub(super) enum Dispatch {
    #[default]
    Open,
    Paused,
    Canceling(String),
    Canceled,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Plan {
    pub digest: String,
    pub pending: Option<Pending>,
    pub dispatch: Dispatch,
}

/// Kept only while the logical plan spans uncommitted SDK batches.
#[derive(Serialize, Deserialize)]
pub(super) struct Pending {
    pub channel: String,
    pub session: String,
    pub request: String,
    pub rows: Vec<serde_json::Value>,
}

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Receipt {
    pub task_id: String,
    pub actor: String,
    pub epoch: u64,
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
    pub revision: u64,
    pub token: String,
    pub proof: Option<rs_board::ClaimProof>,
    pub settlement: Option<String>,
    pub committed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub follow_ups: Vec<super::delegation::FollowUp>,
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl Receipt {
    pub fn retire(&mut self) {
        self.committed = true;
        self.proof = None;
        self.token.clear();
        self.ended_ms = Some(now_ms());
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Journal {
    pub plans: BTreeMap<String, Plan>,
    pub claims: BTreeMap<String, Receipt>,
}

impl Journal {
    pub fn plan_id(root: &Message) -> String {
        key(&[label(root, SESSION), label(root, PLAN)])
    }

    pub fn plan(&self, root: &Message) -> Option<&Plan> {
        self.plans.get(&Self::plan_id(root))
    }

    pub fn canceled(&self, root: &Message) -> bool {
        self.plan(root).is_some_and(|plan| {
            matches!(plan.dispatch, Dispatch::Canceling(_) | Dispatch::Canceled)
        })
    }

    pub fn revoke(&mut self, id: &str) -> bool {
        let mut changed = false;
        for attempt in self.claims.values_mut() {
            if !attempt.committed && attempt.task_id == id {
                attempt.settlement = Some("revoked".into());
                attempt.retire();
                changed = true;
            }
        }
        changed
    }

    pub fn published(&self, root: &Message) -> bool {
        self.plan(root).is_some_and(|plan| plan.pending.is_none())
    }

    pub fn active(&self, root: &Message) -> bool {
        self.plan(root)
            .is_some_and(|plan| plan.pending.is_none() && matches!(plan.dispatch, Dispatch::Open))
    }

    pub fn notifiable(&self, root: &Message) -> bool {
        self.plan(root).is_some_and(|plan| {
            plan.pending.is_none() && matches!(plan.dispatch, Dispatch::Open | Dispatch::Paused)
        })
    }
}

pub(super) struct ProjectFiles {
    dir: PathBuf,
    path: PathBuf,
    _lock: File,
}

impl ProjectFiles {
    pub async fn open(dir: &Path) -> Result<Self> {
        let dir = dir.to_owned();
        spawn_blocking(move || {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.recursive(true).create(&dir)?;
            if !dir.symlink_metadata()?.file_type().is_dir() {
                return Err(invalid("board directory must not be a symlink"));
            }
            let lock = File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(dir.join("board.lock"))?;
            lock.try_lock()
                .map_err(|err| invalid(format!("cannot acquire project board lock: {err}")))?;
            let path = dir.join("receipts.json");
            Ok(Self {
                dir,
                path,
                _lock: lock,
            })
        })
        .await?
    }

    pub(super) fn dir(&self) -> &Path {
        &self.dir
    }

    pub async fn read(&self) -> Result<Journal> {
        match tokio::fs::read(&self.path).await {
            Ok(data) => Ok(serde_json::from_slice(&data)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Journal::default()),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn write(&self, journal: &Journal) -> Result<()> {
        save_private(&self.path, serde_json::to_vec(journal)?).await?;
        Ok(())
    }
}

pub(crate) async fn save_private(path: &Path, data: Vec<u8>) -> io::Result<()> {
    let path = path.to_owned();
    spawn_blocking(move || {
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("missing board directory"))?;
        let mut temp = NamedTempFile::new_in(dir)?;
        temp.write_all(&data)?;
        temp.as_file().sync_all()?;
        temp.persist(&path).map_err(|e| e.error)?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        Ok(())
    })
    .await?
}
