//! 离线维护屏障：不在数据库或副本间传递停止收据。

use crate::domain::{LogicalId, SessionState, SwarmError, TurnStatus};
use crate::store::SwarmStore;
use crate::vaults::session::session_error;

use super::vault_mount::{is_vault_session, stop_unconfirmed, VaultMounts, VaultRuntimeConfig};

#[cfg(unix)]
use std::{
    fs::File,
    path::{Path, PathBuf},
};

/// 持有稳定的私有 socket 目录 inode；维护期间禁止带 Vault 的 Swarm 进程启动。
#[cfg(unix)]
pub struct VaultDrain {
    directory: File,
    socket_path: PathBuf,
}

#[cfg(unix)]
impl VaultDrain {
    pub fn acquire(socket_path: &Path) -> Result<Self, SwarmError> {
        let directory = open_socket_directory(socket_path)?;
        directory.try_lock().map_err(|_| stop_unconfirmed())?;
        verify_vault_directory(socket_path, &directory)?;
        Ok(Self {
            directory,
            socket_path: socket_path.to_owned(),
        })
    }

    /// 只在持有排他屏障期间执行。不会删除 workspace 或变更挂载代。
    pub async fn session(
        &self,
        store: &dyn SwarmStore,
        config: &VaultRuntimeConfig,
        logical_id: &LogicalId,
    ) -> Result<(), SwarmError> {
        verify_vault_directory(&self.socket_path, &self.directory)?;
        let id = logical_id.as_str();
        let row = store
            .swarm_get_session(id)
            .await
            .map_err(|_| stop_unconfirmed())?
            .ok_or_else(|| SwarmError::unknown_agent(id))?;
        if !is_vault_session(&row)
            || matches!(
                row.state,
                SessionState::Stopped | SessionState::VaultCreating
            )
        {
            return Err(stop_unconfirmed());
        }
        let mounts = VaultMounts::new(store, config);
        let vaults = mounts.store()?;
        // 即使维护中断，行也必须保持不可执行；且不能解除迟到提交隔离。
        if !vaults
            .transition_vault_state(&row, &[row.state], SessionState::VaultStopUnconfirmed)
            .await
            .map_err(session_error)?
        {
            return Err(stop_unconfirmed());
        }
        // 对参与同一 inode 屏障的 Swarm writers，进程退出即结束进程内 ACP；
        // 不参与屏障的旧版本必须由维护者先排除。沙箱服务单独确认其所有操作已结束。
        verify_vault_directory(&self.socket_path, &self.directory)?;
        mounts.drain(&row).await?;
        verify_vault_directory(&self.socket_path, &self.directory)?;
        crate::service::settle_orphan_approvals(store, id).await?;
        store.swarm_close_open_turns(id, TurnStatus::Failed, chrono::Utc::now().timestamp(), Some(serde_json::json!({
            "code": "internal_error", "message": "the turn was interrupted before the Vault maintenance drain",
        }))).await.map_err(|_| stop_unconfirmed())?;
        if store
            .swarm_has_open_turn(id)
            .await
            .map_err(|_| stop_unconfirmed())?
        {
            return Err(stop_unconfirmed());
        }
        // 恢复到原 root 的装配入口，而不是把停止收据交给下一实例。
        verify_vault_directory(&self.socket_path, &self.directory)?;
        if !vaults
            .transition_vault_state(
                &row,
                &[SessionState::VaultStopUnconfirmed],
                SessionState::VaultCreating,
            )
            .await
            .map_err(session_error)?
        {
            return Err(stop_unconfirmed());
        }
        Ok(())
    }
}

#[cfg(unix)]
pub(crate) fn acquire_vault_writer(socket_path: &Path) -> Result<File, SwarmError> {
    let dir = open_socket_directory(socket_path)?;
    dir.try_lock_shared().map_err(|_| stop_unconfirmed())?;
    verify_vault_directory(socket_path, &dir)?;
    Ok(dir)
}

#[cfg(unix)]
pub(crate) fn verify_vault_directory(socket_path: &Path, locked: &File) -> Result<(), SwarmError> {
    use std::os::unix::fs::MetadataExt;

    let expected = locked.metadata().map_err(|_| stop_unconfirmed())?;
    let current = open_socket_directory(socket_path)?
        .metadata()
        .map_err(|_| stop_unconfirmed())?;
    if current.dev() != expected.dev() || current.ino() != expected.ino() {
        return Err(stop_unconfirmed());
    }
    Ok(())
}

#[cfg(unix)]
fn open_socket_directory(socket_path: &Path) -> Result<File, SwarmError> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let dir = socket_path
        .parent()
        .filter(|dir| dir.is_absolute())
        .ok_or_else(stop_unconfirmed)?;
    if std::fs::canonicalize(dir).ok().as_deref() != Some(dir) {
        return Err(stop_unconfirmed());
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)
        .map_err(|_| stop_unconfirmed())?;
    let meta = file.metadata().map_err(|_| stop_unconfirmed())?;
    // SAFETY: geteuid 无参数、无副作用。
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o777 != 0o700 {
        return Err(stop_unconfirmed());
    }
    Ok(file)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn maintenance_excludes_all_live_writers_and_new_writers() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.path().canonicalize().unwrap().join("v.sock");
        let a = acquire_vault_writer(&path).unwrap();
        let b = acquire_vault_writer(&path).unwrap();
        assert!(VaultDrain::acquire(&path).is_err());
        drop(a);
        assert!(VaultDrain::acquire(&path).is_err());
        drop(b);
        let maintenance = VaultDrain::acquire(&path).unwrap();
        assert!(acquire_vault_writer(&path).is_err());
        drop(maintenance);
        assert!(acquire_vault_writer(&path).is_ok());
    }

    #[test]
    fn replaced_socket_directory_no_longer_matches_the_locked_inode() {
        use std::fs::{self, Permissions};
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let parent = root.join("private");
        let socket = parent.join("v.sock");
        fs::create_dir(&parent).unwrap();
        fs::set_permissions(&parent, Permissions::from_mode(0o700)).unwrap();
        let writer = acquire_vault_writer(&socket).unwrap();
        fs::rename(&parent, root.join("old")).unwrap();
        fs::create_dir(&parent).unwrap();
        fs::set_permissions(&parent, Permissions::from_mode(0o700)).unwrap();
        assert!(verify_vault_directory(&socket, &writer).is_err());
        assert!(verify_vault_directory(&socket, &acquire_vault_writer(&socket).unwrap()).is_ok());
    }
}
