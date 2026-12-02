//! Secret-free reservation journal and exclusive ownership of the Vault root.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::scope::{effective_uid, Scopes};
use super::Error;

const JOURNAL: &str = "vault-reservations.json";
const SCOPE: &str = "vault-scope";
const CLEAN: &str = "vault-clean-shutdown";
const MAX_JOURNAL: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReservationState {
    Live,
    Closing,
    Closed,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Record {
    pub(super) logical_env_id: String,
    pub(super) operation_id: Uuid,
    pub(super) session_id: String,
    pub(super) root_id: String,
    pub(super) generation: i64,
    pub(super) reservation_state: ReservationState,
}

impl Record {
    fn valid(&self) -> bool {
        env_id(&self.logical_env_id)
            && !self.operation_id.is_nil()
            && session_id(&self.session_id)
            && Uuid::parse_str(&self.root_id).is_ok_and(|uuid| !uuid.is_nil())
            && self.generation > 0
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u8,
    reservations: Vec<Record>,
}

pub(super) struct Journal {
    pub(super) root: PathBuf,
    directory: File,
}

impl Journal {
    pub(super) fn lock(root: PathBuf) -> Result<Self, Error> {
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&root)
            .map_err(|_| Error::unconfirmed())?;
        let stat = directory.metadata().map_err(|_| Error::unconfirmed())?;
        if stat.uid() != effective_uid() || stat.mode() & 0o777 != 0o700 {
            return Err(Error::unconfirmed());
        }
        directory.try_lock().map_err(|_| Error::unconfirmed())?;
        Ok(Self { root, directory })
    }

    pub(super) fn bootstrap(&self, scopes: &Scopes) -> Result<Vec<Record>, Error> {
        let marker = read(&self.root.join(SCOPE), 512)?;
        let records = read(&self.root.join(JOURNAL), MAX_JOURNAL)?;
        let identity = scopes.identity();
        let clean = read(&self.root.join(CLEAN), 512)?;
        match (marker, records) {
            (None, None) if clean.is_none() && !self.root.join("vault-kernel-boot").exists() => {
                scopes.new_root()?;
                self.replace(SCOPE, identity.as_bytes())?;
                self.save(std::iter::empty())?;
                Ok(Vec::new())
            }
            (Some(marker), Some(bytes))
                if marker == identity.as_bytes()
                    || (scopes.owns_marker(&marker)
                        && clean.as_deref() == Some(marker.as_slice())) =>
            {
                scopes.confirm(None)?;
                let rows = self.restore(&bytes)?;
                // Consume the previous shutdown proof before admitting launch.
                if clean.is_some() {
                    fs::remove_file(self.root.join(CLEAN)).map_err(|_| Error::unconfirmed())?;
                    self.directory
                        .sync_all()
                        .map_err(|_| Error::unconfirmed())?;
                }
                if marker != identity.as_bytes() {
                    self.replace(SCOPE, identity.as_bytes())?;
                }
                Ok(rows)
            }
            _ => Err(Error::unconfirmed()),
        }
    }

    pub(super) fn shutdown_proof(&self) -> Result<(), Error> {
        if let Some(marker) = read(&self.root.join(SCOPE), 512)? {
            self.replace(CLEAN, &marker)?;
        }
        Ok(())
    }

    fn restore(&self, bytes: &[u8]) -> Result<Vec<Record>, Error> {
        let stored: Stored = serde_json::from_slice(bytes).map_err(|_| Error::unconfirmed())?;
        if stored.version != 1 {
            return Err(Error::unconfirmed());
        }
        let mut envs = BTreeSet::new();
        let mut ops = BTreeSet::new();
        let mut sessions = BTreeSet::new();
        for row in &stored.reservations {
            if !row.valid()
                || !envs.insert(&row.logical_env_id)
                || !ops.insert(row.operation_id)
                || (row.reservation_state != ReservationState::Closed
                    && !sessions.insert(&row.session_id))
            {
                return Err(Error::unconfirmed());
            }
        }
        Ok(stored.reservations)
    }

    pub(super) fn save<'a>(&self, records: impl Iterator<Item = &'a Record>) -> Result<(), Error> {
        let records: Vec<_> = records.collect();
        let data = serde_json::to_vec(&serde_json::json!({"version":1,"reservations":records}))
            .map_err(|_| Error::unavailable())?;
        if data.len() > MAX_JOURNAL {
            return Err(Error::registry_full());
        }
        self.replace(JOURNAL, &data)
    }

    fn replace(&self, name: &str, bytes: &[u8]) -> Result<(), Error> {
        let result = (|| -> std::io::Result<()> {
            let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
            file.write_all(bytes)?;
            file.as_file().sync_all()?;
            file.persist(self.root.join(name))?;
            self.directory.sync_all()
        })();
        result.map_err(|_| Error::unconfirmed())
    }
}

fn read(path: &Path, max: usize) -> Result<Option<Vec<u8>>, Error> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Error::unconfirmed()),
    };
    let metadata = file.metadata().map_err(|_| Error::unconfirmed())?;
    if !metadata.is_file()
        || metadata.uid() != effective_uid()
        || metadata.mode() & 0o777 != 0o600
        || metadata.len() > max as u64
        || metadata.nlink() != 1
    {
        return Err(Error::unconfirmed());
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::unconfirmed())?;
    if bytes.len() > max {
        return Err(Error::unconfirmed());
    }
    Ok(Some(bytes))
}

pub(super) fn env_id(value: &str) -> bool {
    value.strip_prefix("env_vlt_").is_some_and(|suffix| {
        !suffix.is_empty()
            && suffix.len() <= 120
            && suffix.as_bytes()[0].is_ascii_alphanumeric()
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    })
}

pub(super) fn session_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
}
