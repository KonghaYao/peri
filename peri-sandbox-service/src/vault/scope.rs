//! The cgroup v2 subtree is the authority for Vault process ownership.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::bindings::is_sandbox_id;

use super::Error;

const CGROUPFS_MAGIC: libc::c_long = 0x6367_7270;
const CGROUP_MOUNT: &str = "/sys/fs/cgroup";
const SCOPE_PREFIX: &str = "peri-vault-";

pub(super) struct Scopes {
    parent: PathBuf,
    parent_inode: (u64, u64),
    root: PathBuf,
    root_inode: (u64, u64),
    kernel_boot: Uuid,
    prefix: String,
}

pub(super) struct Scope {
    path: PathBuf,
}

impl Scopes {
    pub(super) fn for_process(root: &Path) -> Result<Self, Error> {
        let uid = effective_uid();
        if uid == 0 {
            return Err(Error::unconfirmed());
        }
        let membership =
            fs::read_to_string("/proc/self/cgroup").map_err(|_| Error::unconfirmed())?;
        let relative = membership
            .lines()
            .find_map(|line| line.strip_prefix("0::/"))
            .filter(|value| !value.split('/').any(|part| matches!(part, "." | "..")))
            .ok_or_else(Error::unconfirmed)?;
        let parent = Path::new(CGROUP_MOUNT).join(relative);
        let root_inode = dir_inode(root, uid, 0o077)?;
        let parent_inode = dir_inode(&parent, uid, 0o022)?;
        let kernel_boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .ok()
            .and_then(|value| Uuid::parse_str(value.trim()).ok())
            .ok_or_else(Error::unconfirmed)?;
        let pid = std::process::id().to_string();
        if !fs::read_to_string(parent.join("cgroup.procs"))
            .map_err(|_| Error::unconfirmed())?
            .lines()
            .any(|value| value == pid)
        {
            return Err(Error::unconfirmed());
        }
        writable(&parent.join("cgroup.procs"))?;
        let digest = Sha256::digest(format!("{}:{}", root_inode.0, root_inode.1));
        let tag: String = digest[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let scopes = Self {
            parent,
            parent_inode,
            root: root.to_owned(),
            root_inode,
            kernel_boot,
            prefix: format!("{SCOPE_PREFIX}{tag}-"),
        };
        scopes.check()?;
        let probe = scopes.create("sbx_00000000000000000000000000000000")?;
        let result = probe
            .join_file()
            .and_then(|_| writable(&probe.path.join("cgroup.kill")).map(drop));
        probe.remove_empty()?;
        result?;
        Ok(scopes)
    }

    pub(super) fn identity(&self) -> String {
        format!(
            "cgroup2:{}:{}:{}:{}\n",
            self.kernel_boot, self.parent_inode.0, self.parent_inode.1, self.prefix
        )
    }

    pub(super) fn owns_marker(&self, marker: &[u8]) -> bool {
        std::str::from_utf8(marker).is_ok_and(|marker| {
            marker.starts_with("cgroup2:")
                && marker.trim_end().ends_with(&format!(":{}", self.prefix))
        })
    }

    pub(super) fn check(&self) -> Result<(), Error> {
        let uid = effective_uid();
        if dir_inode(&self.root, uid, 0o077)? != self.root_inode
            || dir_inode(&self.parent, uid, 0o022)? != self.parent_inode
        {
            return Err(Error::unconfirmed());
        }
        let path = std::ffi::CString::new(self.parent.as_os_str().as_encoded_bytes())
            .map_err(|_| Error::unconfirmed())?;
        let mut stats = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: statfs receives a valid NUL-terminated path and writable result slot.
        if unsafe { libc::statfs(path.as_ptr(), stats.as_mut_ptr()) } != 0
            || unsafe { stats.assume_init() }.f_type != CGROUPFS_MAGIC
        {
            return Err(Error::unconfirmed());
        }
        Ok(())
    }

    pub(super) fn new_root(&self) -> Result<(), Error> {
        self.check()?;
        for entry in fs::read_dir(&self.parent).map_err(|_| Error::unconfirmed())? {
            let entry = entry.map_err(|_| Error::unconfirmed())?;
            if entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(SCOPE_PREFIX.as_bytes())
            {
                return Err(Error::unconfirmed());
            }
        }
        Ok(())
    }

    pub(super) fn create(&self, sandbox: &str) -> Result<Scope, Error> {
        self.check()?;
        if !is_sandbox_id(sandbox) {
            return Err(Error::invalid());
        }
        let path = self.parent.join(format!(
            "{}{sandbox}-{}",
            self.prefix,
            Uuid::new_v4().simple()
        ));
        fs::create_dir(&path).map_err(|_| Error::unconfirmed())?;
        Ok(Scope { path })
    }

    fn matching(&self, sandbox: Option<&str>) -> Result<Vec<Scope>, Error> {
        self.check()?;
        let mut scopes = Vec::new();
        for entry in fs::read_dir(&self.parent).map_err(|_| Error::unconfirmed())? {
            let entry = entry.map_err(|_| Error::unconfirmed())?;
            let name = entry.file_name();
            let Some(suffix) = name
                .to_str()
                .and_then(|name| name.strip_prefix(&self.prefix))
            else {
                continue;
            };
            let (id, nonce) = suffix.split_once('-').ok_or_else(Error::unconfirmed)?;
            if !is_sandbox_id(id)
                || nonce.len() != 32
                || Uuid::parse_str(nonce).is_err()
                || !entry
                    .file_type()
                    .map_err(|_| Error::unconfirmed())?
                    .is_dir()
            {
                return Err(Error::unconfirmed());
            }
            if sandbox.is_none_or(|sandbox| id == sandbox) {
                scopes.push(Scope { path: entry.path() });
            }
        }
        Ok(scopes)
    }

    pub(super) fn confirm(&self, sandbox: Option<&str>) -> Result<(), Error> {
        for scope in self.matching(sandbox)? {
            scope.remove_empty()?;
        }
        Ok(())
    }

    pub(super) async fn stop(&self, sandbox: Option<&str>) -> Result<(), Error> {
        for scope in self.matching(sandbox)? {
            if scope.remove_empty().is_ok() {
                continue;
            }
            writable(&scope.path.join("cgroup.kill"))?
                .write_all(b"1")
                .map_err(|_| Error::unconfirmed())?;
            tokio::time::timeout(Duration::from_secs(12), async {
                loop {
                    self.check()?;
                    if scope.remove_empty().is_ok() {
                        return Ok(());
                    }
                    tokio::time::sleep(Duration::from_millis(40)).await;
                }
            })
            .await
            .map_err(|_| Error::unconfirmed())??;
        }
        self.confirm(sandbox)
    }
}

impl Scope {
    pub(super) fn join_file(&self) -> Result<File, Error> {
        writable(&self.path.join("cgroup.procs"))
    }

    fn remove_empty(&self) -> Result<(), Error> {
        let events = match fs::read_to_string(self.path.join("cgroup.events")) {
            Ok(events) => events,
            Err(error) if error.kind() == ErrorKind::NotFound && !self.path.exists() => {
                return Ok(())
            }
            Err(_) => return Err(Error::unconfirmed()),
        };
        if events.lines().any(|line| line == "populated 0") {
            // The kernel serializes rmdir with a late attach.
            match fs::remove_dir(&self.path) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
                Err(_) => {}
            }
        }
        Err(Error::unconfirmed())
    }
}

pub(super) fn effective_uid() -> u32 {
    // SAFETY: geteuid has no arguments or side effects.
    unsafe { libc::geteuid() }
}

fn dir_inode(path: &Path, uid: u32, forbidden_mode: u32) -> Result<(u64, u64), Error> {
    let file = fs::symlink_metadata(path).map_err(|_| Error::unconfirmed())?;
    if !file.is_dir()
        || file.uid() != uid
        || file.mode() & forbidden_mode != 0
        || fs::canonicalize(path).ok().as_deref() != Some(path)
    {
        return Err(Error::unconfirmed());
    }
    Ok((file.dev(), file.ino()))
}

fn writable(path: &Path) -> Result<File, Error> {
    OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| Error::unconfirmed())
}
