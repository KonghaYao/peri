//! Local view preferences only. No prompts, replies or changes to the thread.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mark {
    pub(crate) starred: bool,
    pub(crate) archived: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Field {
    Star,
    Archive,
}

pub(crate) type Marks = HashMap<String, Mark>;
const MAX_BYTES: usize = 4 * 1024 * 1024;

pub(crate) fn load(session: &str) -> Result<Marks, String> {
    if session.is_empty() {
        return Ok(Marks::new());
    }
    path(session)
        .and_then(|path| read(&path))
        .map_err(|error| format!("{error:#}"))
}

pub(crate) fn save(session: &str, id: &str, field: Field, value: bool) -> Result<Mark, String> {
    path(session)
        .and_then(|path| update(&path, id, field, value))
        .map_err(|error| format!("{error:#}"))
}

fn path(session: &str) -> Result<PathBuf> {
    ensure!(!session.is_empty(), "missing Quest session ID");
    let home = dirs::home_dir()
        .filter(|dir| dir.is_absolute())
        .context("cannot locate user home for Quest marks")?;
    // Remote session IDs can contain path separators and platform-reserved names.
    let key: String = Sha256::digest(session.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(home
        .join(".peri")
        .join("quest-marks")
        .join(format!("{key}.json")))
}

fn read(path: &Path) -> Result<Marks> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Marks::new()),
        Err(error) => return Err(error).context("open Quest marks"),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .context("read Quest marks")?;
    ensure!(bytes.len() <= MAX_BYTES, "Quest marks file too large");
    let marks: Marks = serde_json::from_slice(&bytes).context("invalid Quest marks file")?;
    ensure!(
        marks.keys().all(|id| super::valid_id(id)),
        "invalid stored Quest ID"
    );
    Ok(marks)
}

fn update(path: &Path, id: &str, field: Field, value: bool) -> Result<Mark> {
    ensure!(super::valid_id(id), "invalid Quest ID");
    let dir = path.parent().context("missing Quest marks directory")?;
    fs::create_dir_all(dir).context("create Quest marks directory")?;
    // The JSON inode changes on publish. Lock a stable sibling instead, and
    // merge with the latest file so a stale view cannot erase other Quests.
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .context("open Quest marks lock")?;
    lock.try_lock().context("lock Quest marks for update")?;
    let mut marks = read(path)?;
    // Another window may have changed the other flag since the last render.
    let mut mark = marks.get(id).copied().unwrap_or_default();
    match field {
        Field::Star => mark.starred = value,
        Field::Archive => mark.archived = value,
    }
    if mark == Mark::default() {
        marks.remove(id);
    } else {
        marks.insert(id.to_owned(), mark);
    }
    let bytes = serde_json::to_vec(&marks).context("encode Quest marks")?;
    ensure!(bytes.len() <= MAX_BYTES, "Quest marks file too large");
    let mut tmp = NamedTempFile::new_in(dir).context("create temporary Quest marks")?;
    tmp.write_all(&bytes).context("write Quest marks")?;
    tmp.as_file().sync_all().context("sync Quest marks")?;
    tmp.persist(path).context("publish Quest marks")?;
    // A parallel fork may transiently inherit this file description. Release
    // our lock at publication, without waiting for every duplicate to close.
    lock.unlock().context("release Quest marks lock")?;
    Ok(mark)
}

#[cfg(test)]
#[path = "marks_test.rs"]
mod tests;
