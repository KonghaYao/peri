//! The registry lock separates local from hosted use. The per-ID lock lives
//! outside removable data, so another deleter can never acquire a new inode
//! while deletion is still in progress. A crash or unconfirmed stop leaves
//! the in-directory marker in place until the owner reconciles it.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::{conflict, invalid, io, Result};
use crate::config::{inspect_sandboxes_root, is_normalized_absolute, prepare_sandboxes_root};
use crate::lifecycle::fs_guard::{check_directory, create_private_dir};

pub(super) fn write_new(path: &Path, content: &str) -> Result<()> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                conflict(format!("already exists: {}", path.display()))
            } else {
                io(error)
            }
        })?;
    if let Err(error) = file.write_all(content.as_bytes()) {
        let _ = fs::remove_file(path);
        return Err(io(error));
    }
    Ok(())
}

fn lock_file(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(io)
}

pub(super) fn delete(root: &Path, id: &str) -> Result<()> {
    // A missing root or ID is already deleted. If another operation has taken
    // its lock but has yet to create the directory, still honour that lock.
    if !root.join(id).try_exists().map_err(io)?
        && !root
            .join(".local-locks")
            .join(id)
            .try_exists()
            .map_err(io)?
    {
        return Ok(());
    }
    Lease::acquire(root, id)?.delete()
}

pub(super) struct Lease {
    _registry: File,
    _owner: File,
    pub dir: PathBuf,
}

impl Lease {
    pub fn acquire(root: &Path, id: &str) -> Result<Self> {
        let root = prepare_sandboxes_root(root)?;
        let registry = lock_file(&root.join("sandbox.lock"))?;
        registry
            .try_lock_shared()
            .map_err(|_| conflict("sandbox root is in use by a service"))?;
        for name in ["sandbox.sqlite", "controller.sqlite", "bindings.json"] {
            if root.join(name).try_exists().map_err(io)? {
                return Err(conflict(
                    "choose a local root separate from the hosted service",
                ));
            }
        }
        let locks = root.join(".local-locks");
        create_private_dir(&locks)?;
        let owner = lock_file(&locks.join(id))?;
        owner
            .try_lock()
            .map_err(|_| conflict("local sandbox is busy"))?;
        let dir = root.join(id);
        check_directory(&dir, &root)?;
        inspect_sandboxes_root(&dir)?;
        if dir.join(".lock").symlink_metadata().is_ok() {
            return Err(conflict(
                "sandbox has an unresolved .lock; confirm all previous workers stopped before recovery",
            ));
        }
        Ok(Self {
            _registry: registry,
            _owner: owner,
            dir,
        })
    }

    pub fn workspace(&self, external: Option<&str>) -> Result<PathBuf> {
        let Some(path) = external else {
            return Ok(self.dir.join("workspace"));
        };
        if !is_normalized_absolute(path) || !inspect_sandboxes_root(Path::new(path))?.exists {
            return Err(invalid(
                "--workspace requires an existing private absolute directory",
            ));
        }
        let workspace = Path::new(path).canonicalize().map_err(io)?;
        let root = self.dir.parent().expect("managed sandbox has a root");
        if workspace.starts_with(root) || root.starts_with(&workspace) {
            return Err(invalid("workspace must not overlap managed state"));
        }
        Ok(workspace)
    }

    pub fn begin(&self, minimum: u64) -> Result<()> {
        create_private_dir(&self.dir)?;
        if minimum > 0 {
            let path = CString::new(self.dir.as_os_str().as_bytes())
                .map_err(|_| invalid("invalid sandbox path"))?;
            let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
            // SAFETY: path is NUL terminated and statvfs initializes info on success.
            let info = unsafe {
                if libc::statvfs(path.as_ptr(), info.as_mut_ptr()) != 0 {
                    return Err(io(std::io::Error::last_os_error()));
                }
                info.assume_init()
            };
            if u128::from(info.f_bavail) * u128::from(info.f_frsize) < u128::from(minimum) {
                return Err(invalid("insufficient free space under sandbox root"));
            }
        }
        write_new(
            &self.dir.join(".lock"),
            &format!(r#"{{"ownerPid":{}}}"#, std::process::id()),
        )
    }

    pub fn finish(&self) -> Result<()> {
        fs::remove_file(self.dir.join(".lock")).map_err(io)
    }

    pub fn delete(self) -> Result<()> {
        match fs::remove_dir_all(&self.dir) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(io(error)),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "sbx_11111111111111111111111111111111";
    const B: &str = "sbx_22222222222222222222222222222222";

    #[test]
    fn concurrent_ids_share_the_root_but_a_crash_marker_blocks_reuse() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("instances");
        let first = Lease::acquire(&root, A).unwrap();
        first.begin(0).unwrap();
        assert!(Lease::acquire(&root, A).is_err());
        Lease::acquire(&root, B).unwrap().delete().unwrap();
        drop(first);
        assert!(Lease::acquire(&root, A).is_err());
        assert!(root.join(A).join(".lock").exists());
    }

    #[test]
    fn free_space_failure_does_not_leave_an_active_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let lease = Lease::acquire(&tmp.path().join("instances"), A).unwrap();
        assert!(lease.begin(u64::MAX).is_err());
        assert!(!lease.dir.join(".lock").exists());
        lease.delete().unwrap();
    }

    #[test]
    fn deleting_a_missing_id_does_not_claim_a_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("unused");
        delete(&root, A).unwrap();
        assert!(!root.exists());
        create_private_dir(&root).unwrap();
        delete(&root, A).unwrap();
        assert!(fs::read_dir(root).unwrap().next().is_none());
    }

    #[test]
    fn local_commands_refuse_a_hosted_registry() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("instances");
        create_private_dir(&root).unwrap();
        fs::write(root.join("sandbox.sqlite"), b"").unwrap();
        assert!(Lease::acquire(&root, A).is_err());
    }
}
