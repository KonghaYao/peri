//! OpenDAL `Fs` 的本地权限和无覆盖发布护栏；正文读写仍由 Operator 完成。

use std::fs::{self, DirBuilder, Metadata, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use uuid::Uuid;

use super::TemplateObjectError as Error;

pub(super) const STAGING_DIRECTORY: &str = ".peri-tmp";

#[derive(Clone)]
pub(super) struct LocalPaths {
    root: PathBuf,
    workspace: (u64, u64),
}

impl LocalPaths {
    pub(super) fn open(root: &Path, workspace: &Path) -> Result<Self, Error> {
        let workspace = fs::metadata(workspace).map_err(io_error)?;
        if !workspace.is_dir() {
            return Err(Error::Permission);
        }
        let paths = Self {
            root: root.to_owned(),
            workspace: (workspace.dev(), workspace.ino()),
        };

        paths.check_ancestors()?;
        let root_meta = paths.directory(root, true)?;
        let staging = paths.directory(&paths.staging(), true)?;
        if staging.dev() != root_meta.dev() {
            return Err(Error::Unavailable);
        }
        for dir in [root.to_owned(), paths.staging()] {
            let probe = dir.join(format!(".probe-{}", Uuid::now_v7()));
            drop(
                OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(&probe)
                    .map_err(io_error)?,
            );
            fs::remove_file(probe).map_err(io_error)?;
        }
        Ok(paths)
    }

    pub(super) fn staging(&self) -> PathBuf {
        self.root.join(STAGING_DIRECTORY)
    }

    fn check_ancestors(&self) -> Result<(), Error> {
        // 自上而下检查，避免经符号链接解析后续分量，并按目录身份识别 APFS 别名。
        let ancestors: Vec<_> = self.root.ancestors().collect();
        for path in ancestors.into_iter().rev() {
            if let Some(meta) = directory(path, false, false)? {
                self.check_workspace(&meta)?;
            }
        }
        Ok(())
    }

    fn check_workspace(&self, meta: &Metadata) -> Result<(), Error> {
        if (meta.dev(), meta.ino()) == self.workspace {
            return Err(Error::Permission);
        }
        Ok(())
    }

    fn directory(&self, path: &Path, create: bool) -> Result<Metadata, Error> {
        let meta = directory(path, create, true)?.ok_or(Error::NotFound)?;
        self.check_workspace(&meta)?;
        Ok(meta)
    }

    /// 只进入私有的本地存储目录；不允许访问 workspace 或跟随符号链接。
    pub(super) async fn check_target(
        &self,
        key: &str,
        create_parents: bool,
    ) -> Result<PathBuf, Error> {
        let paths = self.clone();
        let key = key.to_owned();
        tokio::task::spawn_blocking(move || {
            paths.check_ancestors()?;
            paths.directory(&paths.root, false)?;
            let mut target = paths.root.clone();
            let mut parts = key.split('/').peekable();
            while let Some(part) = parts.next() {
                target.push(part);
                if parts.peek().is_some() {
                    paths.directory(&target, create_parents)?;
                }
            }
            match fs::symlink_metadata(&target) {
                Ok(meta) if meta.file_type().is_symlink() => Err(Error::Permission),
                Ok(meta) if !meta.is_file() => Err(Error::Corrupt),
                Ok(meta) if meta.permissions().mode() & 0o7777 != 0o600 => Err(Error::Permission),
                Ok(_) => Ok(target),
                Err(error) if error.kind() == io::ErrorKind::NotFound && create_parents => {
                    Ok(target)
                }
                Err(error) => Err(io_error(error)),
            }
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }

    pub(super) async fn staging_path(&self, name: &str) -> Result<PathBuf, Error> {
        let paths = self.clone();
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || {
            paths.check_ancestors()?;
            paths.directory(&paths.root, false)?;
            let staging = paths.staging();
            paths.directory(&staging, false)?;
            Ok(staging.join(name))
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }
}

/// 本地发布前在私有 staging 内设置权限。hard link 在同一文件系统内原子创建目标，
/// 与 OpenDAL Fs 的最终 rename 不同，它不会替换已存在的目录项。
pub(super) async fn publish(stage: PathBuf, target: PathBuf) -> Result<(), Error> {
    tokio::task::spawn_blocking(move || {
        let result = (|| {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&stage)
                .map_err(io_error)?;
            if !file.metadata().map_err(io_error)?.is_file() {
                return Err(Error::Corrupt);
            }
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(io_error)?;
            match fs::hard_link(&stage, &target) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
                Err(error) => Err(io_error(error)),
            }
        })();
        let cleanup = fs::remove_file(stage).map_err(io_error);
        result.and(cleanup)
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

fn directory(path: &Path, create: bool, private: bool) -> Result<Option<Metadata>, Error> {
    if create {
        match DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => (),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
            Err(err) => return Err(io_error(err)),
        }
    }
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io_error(err)),
    };
    if !meta.is_dir() || private && meta.permissions().mode() & 0o7777 != 0o700 {
        return Err(Error::Permission);
    }
    Ok(Some(meta))
}

fn io_error(error: io::Error) -> Error {
    match error.kind() {
        io::ErrorKind::NotFound => Error::NotFound,
        io::ErrorKind::PermissionDenied => Error::Permission,
        _ => Error::Unavailable,
    }
}
