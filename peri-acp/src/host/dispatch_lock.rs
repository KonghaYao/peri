//! 本机 ACP 的准备或执行临界区。锁文件不保存状态，释放时不删除，否则已打开
//! 旧文件的等待者与新到达的宿主可能分别锁住两个不同的 inode。

use std::fmt::Write as _;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use peri_acp_types::session_resources::SessionResources;
use peri_acp_types::thread::ThreadId;
use sha2::{Digest, Sha256};

/// 仅在本机可写库上持有文件句柄。其他部署由原有调度器协调。
#[must_use]
pub(super) struct Guard(Option<File>);

impl Guard {
    pub(super) fn is_local(&self) -> bool {
        self.0.is_some()
    }
}

/// 只尝试一次。仅锁竞争返回 `Ok(None)`，不能把 I/O 失败当作无人执行。
pub(super) async fn acquire(
    resources: &dyn SessionResources,
    thread: &ThreadId,
) -> Result<Option<Guard>, String> {
    let Some(database) = resources.local_dispatch_namespace() else {
        return Ok(Some(Guard(None)));
    };
    let path = lock_path(database, thread)?;
    tokio::task::spawn_blocking(move || try_acquire(&path))
        .await
        .map_err(|error| format!("session dispatch lock task: {error}"))?
}

fn lock_path(database: &Path, thread: &str) -> Result<PathBuf, String> {
    let name = database
        .file_name()
        .ok_or_else(|| "invalid session dispatch namespace".to_owned())?;
    // 所在目录已由规范化库路径隔离，同目录按库名区分。文件名不含 NUL，
    // 可与任意 thread 字节无歧义地分隔。只把固定长度的小写摘要放入路径。
    let mut digest = Sha256::new();
    #[cfg(windows)]
    {
        // Windows 默认忽略大小写。保留非 Unicode 文件名中的孤立代理项。
        use std::os::windows::ffi::OsStrExt;
        for unit in char::decode_utf16(name.encode_wide()) {
            match unit {
                Ok(ch) => {
                    for upper in ch.to_uppercase() {
                        digest.update((upper as u32).to_be_bytes());
                    }
                }
                Err(error) => digest.update(u32::from(error.unpaired_surrogate()).to_be_bytes()),
            }
        }
    }
    #[cfg(not(windows))]
    digest.update(name.as_encoded_bytes());
    digest.update([0; 4]);
    digest.update(thread.as_bytes());
    let mut key = String::from(".peri-dispatch-");
    for byte in digest.finalize() {
        let _ = write!(key, "{byte:02x}");
    }
    key.push_str(".lock");
    Ok(database.with_file_name(key))
}

fn try_acquire(path: &Path) -> Result<Option<Guard>, String> {
    match path.symlink_metadata() {
        Ok(meta) if !meta.is_file() => return Err("invalid session dispatch lock file".to_owned()),
        Err(error) if error.kind() != ErrorKind::NotFound => {
            return Err(format!("inspect session dispatch lock: {error}"));
        }
        _ => {}
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(path)
        .map_err(|error| format!("open session dispatch lock: {error}"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Guard(Some(file)))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(format!("lock session dispatch: {error}")),
    }
}

#[cfg(test)]
#[path = "dispatch_lock_test.rs"]
mod tests;
