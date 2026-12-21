//! Durable pointer to one hidden Peri child. Board alone owns attempts and
//! leases. A file lock also fences cleanup from an expired local attempt.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use peri_acp_types::workflow::BoardWorker;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{ownership, protocol::Assignment};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Binding {
    pub task_id: String,
    pub created_at: String,
    pub parent_id: String,
    pub thread_id: String,
    pub epoch: u64,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub initialized: bool,
}

fn valid(id: &str) -> bool {
    (1..=16).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

fn path(dir: &Path, id: &str) -> PathBuf {
    dir.join("workers").join(format!("{id}.json"))
}

fn read(dir: &Path, id: &str) -> Result<Option<Binding>, String> {
    if !valid(id) {
        return Err("invalid Board task id".into());
    }
    let file = path(dir, id);
    match file.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.is_file() && m.len() <= 4096 => {}
        _ => return Err("invalid Board worker binding file".into()),
    }
    let bytes = fs::read(file).map_err(|_| "cannot read Board worker binding")?;
    let b: Binding = serde_json::from_slice(&bytes).map_err(|_| "corrupt Board worker binding")?;
    if b.task_id != id || Uuid::parse_str(&b.thread_id).is_err() || b.parent_id.is_empty() {
        return Err("invalid Board worker identity".into());
    }
    Ok(Some(b))
}

pub(super) fn lookup(dir: &Path, task_id: &str) -> Option<Binding> {
    if !dir.join("workers").symlink_metadata().ok()?.is_dir() {
        return None;
    }
    read(dir, task_id).ok().flatten()
}

fn save(dir: &Path, b: &Binding) -> Result<(), String> {
    let dest = path(dir, &b.task_id);
    let tmp = dest.with_extension(format!("{}.tmp", Uuid::new_v4()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let persist = || -> io::Result<()> {
        let mut file = opts.open(&tmp)?;
        serde_json::to_writer(&mut file, b)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &dest)?;
        #[cfg(unix)]
        File::open(dir.join("workers"))?.sync_all()?;
        Ok(())
    };
    persist().map_err(|e| {
        let _ = fs::remove_file(tmp);
        format!("cannot persist Board worker binding: {}", e.kind())
    })
}

struct Attempt {
    dir: PathBuf,
    record: Mutex<Binding>,
    _owner: File,
}

impl Attempt {
    fn initialized(&self, parent: &str) -> Result<(), String> {
        let mut b = self.record.lock();
        if parent.is_empty() || (b.initialized && b.parent_id != parent) {
            return Err("Board worker parent mismatch".into());
        }
        if !b.initialized {
            b.parent_id = parent.to_owned();
            b.initialized = true;
            save(&self.dir, &b)?;
        }
        Ok(())
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        let b = self.record.get_mut();
        b.finished_at = Some(peri_time::now_utc_rfc3339());
        if let Err(error) = save(&self.dir, b) {
            tracing::warn!(%error,"Board timing unavailable");
        }
    }
}

pub(super) async fn prepare(
    dir: &Path,
    parent: &str,
    held: &Assignment,
    progress: Arc<dyn Fn(&str) + Send + Sync>,
) -> Result<BoardWorker, String> {
    let workers = dir.join("workers");
    if !valid(&held.id) || parent.is_empty() {
        return Err("invalid Board worker key".into());
    }
    if tokio::fs::create_dir(&workers)
        .await
        .is_err_and(|e| e.kind() != io::ErrorKind::AlreadyExists)
    {
        return Err("cannot create Board worker directory".into());
    }
    if !tokio::fs::symlink_metadata(&workers)
        .await
        .is_ok_and(|m| m.is_dir())
    {
        return Err("invalid Board worker directory".into());
    }
    let owner = ownership::acquire(&workers, &held.id)
        .await?
        .ok_or("the previous Board worker is still draining")?;
    let dir = dir.to_owned();
    let task_id = held.id.clone();
    let created_at = held.created_at.clone();
    let epoch = held.epoch;
    let parent_id = parent.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut b = match read(&dir, &task_id)? {
            Some(record) => {
                if record.created_at != created_at || record.epoch >= epoch {
                    return Err("Board task origin or epoch mismatch".into());
                }
                record
            }
            None => Binding {
                task_id: task_id.clone(),
                created_at,
                parent_id,
                thread_id: Uuid::now_v7().to_string(),
                epoch,
                started_at: String::new(),
                finished_at: None,
                initialized: false,
            },
        };
        b.epoch = epoch;
        b.started_at = peri_time::now_utc_rfc3339();
        b.finished_at = None;
        save(&dir, &b)?;
        let thread_id = b.thread_id.clone();
        let resume = b.initialized;
        let original_parent_id = b.parent_id.clone();
        let guard = Arc::new(Attempt {
            dir,
            record: Mutex::new(b),
            _owner: owner,
        });
        Ok(BoardWorker {
            original_parent_id,
            task_id,
            thread_id,
            resume,
            progress,
            guard: guard.clone(),
            on_created: Arc::new(move |parent| guard.initialized(parent)),
        })
    })
    .await
    .map_err(|_| "Board binding operation interrupted".to_string())?
}
