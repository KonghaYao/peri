//! Exactly one model wake owner per local (board directory, session).
//! File contents carry no authority. Never unlink lock files during handoff.
use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};

pub(super) async fn acquire(dir: &Path, session: &str) -> Result<Option<File>, String> {
    let path = dir.join(format!(
        ".peri-wake-{}.lock",
        URL_SAFE_NO_PAD.encode(Sha256::digest(session.as_bytes()))
    ));
    tokio::task::spawn_blocking(move || {
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).write(true).read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        if let Ok(metadata) = path.symlink_metadata() {
            if !metadata.file_type().is_file() {
                return Err("invalid Board wake file".to_owned());
            }
        }
        let file = options
            .open(path)
            .map_err(|e| format!("open Board wake file: {e}"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(format!("lock Board session: {err}")),
        }
    })
    .await
    .map_err(|error| format!("Board wake lock task: {error}"))?
}
