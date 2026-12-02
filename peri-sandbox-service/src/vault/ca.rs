//! Trust anchor storage for SRT's per-run TLS authority.

use std::fs::File;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::scope::effective_uid;
use super::Error;

const TMPFS_MAGIC: libc::c_long = 0x0102_1994;

pub(super) struct CaRoot {
    path: PathBuf,
    root: File,
}

impl CaRoot {
    pub(super) fn open(path: PathBuf, other_roots: &[&Path]) -> Result<Self, Error> {
        if !path
            .to_str()
            .is_some_and(crate::config::is_normalized_absolute)
            || other_roots
                .iter()
                .any(|root| path.starts_with(root) || root.starts_with(&path))
        {
            return Err(Error::unavailable());
        }
        crate::lifecycle::fs_guard::create_private_dir(&path).map_err(|_| Error::unavailable())?;
        let root = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|_| Error::unavailable())?;
        root.try_lock().map_err(|_| Error::unavailable())?;
        let ca = Self { path, root };
        ca.verify()?;
        Ok(ca)
    }

    pub(super) fn verify(&self) -> Result<(), Error> {
        use std::os::fd::AsRawFd;
        let held = self.root.metadata().map_err(|_| Error::unavailable())?;
        let current = std::fs::symlink_metadata(&self.path).map_err(|_| Error::unavailable())?;
        let mut fs = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: fstatfs receives an open descriptor and a writable struct.
        if unsafe { libc::fstatfs(self.root.as_raw_fd(), fs.as_mut_ptr()) } != 0
            || unsafe { fs.assume_init() }.f_type != TMPFS_MAGIC
            || !current.is_dir()
            || current.uid() != effective_uid()
            || current.mode() & 0o777 != 0o700
            || (current.dev(), current.ino()) != (held.dev(), held.ino())
            || std::fs::canonicalize(&self.path).ok().as_deref() != Some(self.path.as_path())
        {
            return Err(Error::unavailable());
        }
        Ok(())
    }

    pub(super) fn per_run(&self) -> Result<tempfile::TempDir, Error> {
        self.verify()?;
        let directory = tempfile::Builder::new()
            .prefix("peri-vault-ca-")
            .tempdir_in(&self.path)
            .map_err(|_| Error::unavailable())?;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
            .map_err(|_| Error::unavailable())?;
        Ok(directory)
    }
}
