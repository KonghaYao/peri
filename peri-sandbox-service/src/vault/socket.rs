//! Private listener setup and shutdown, independent from the TCP router.

use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::serve::Listener;
use peri_sandbox_protocol::{VAULT_DEFAULT_SOCKET, VAULT_SOCKET_ENV};
use tokio::net::{unix::SocketAddr, UnixListener, UnixStream};
use tokio_util::sync::CancellationToken;

use crate::auth::ExpectedToken;
use crate::config::{is_normalized_absolute, prepare_sandboxes_root};
use crate::lifecycle::launch::SrtRuntime;
use crate::lifecycle::provider::ProviderKind;
use crate::lifecycle::worker::ProcessLauncher;

use super::policy::Deployment;
use super::registry::Journal;
use super::runtime::Runtime;
use super::scope::{effective_uid, Scopes};
use super::{ca::CaRoot, launch::NativeExecutor};
use super::{routes, Error};

const ROOT_ENV: &str = "PERI_SANDBOX_VAULT_ROOT";
const CA_ENV: &str = "PERI_SANDBOX_VAULT_CA_ROOT";

pub struct VaultService {
    listener: SameUser,
    socket: SocketGuard,
    runtime: Arc<Runtime>,
    token: ExpectedToken,
}

impl VaultService {
    pub fn from_env(
        ordinary_root: &Path,
        token: Option<ExpectedToken>,
        idle_ms: u64,
        disabled_srt: bool,
    ) -> Result<Option<Self>, Error> {
        let configured_socket = std::env::var_os(VAULT_SOCKET_ENV);
        let Some(root) = std::env::var_os(ROOT_ENV) else {
            return if configured_socket.is_some() {
                Err(Error::unavailable())
            } else {
                Ok(None)
            };
        };
        if disabled_srt || std::env::var_os("PERI_SANDBOX_NODE_ID").is_some() {
            return Err(Error::new(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "vault_provider_unsupported",
            ));
        }
        let token = token.ok_or_else(Error::unavailable)?;
        let root = prepare_sandboxes_root(Path::new(&root)).map_err(|_| Error::unavailable())?;
        if root.starts_with(ordinary_root) || ordinary_root.starts_with(&root) {
            return Err(Error::unavailable());
        }
        let socket =
            PathBuf::from(configured_socket.unwrap_or_else(|| VAULT_DEFAULT_SOCKET.into()));
        let parent = socket.parent().ok_or_else(Error::unavailable)?;
        if parent.starts_with(ordinary_root) || parent.starts_with(&root) {
            return Err(Error::unavailable());
        }
        let ca_directory = std::env::var_os(CA_ENV)
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(format!("/run/user/{}/peri-vault-ca", effective_uid()))
            });
        let ca = CaRoot::open(ca_directory, &[ordinary_root, &root, parent])?;
        // Bind the private transport before committing new boot metadata.
        let (listener, socket) = SocketGuard::bind(socket)?;
        let journal = Journal::lock(root.clone())?;
        let scopes = Scopes::for_process(&root)?;
        let executable = std::env::current_exe().map_err(|_| Error::unavailable())?;
        let settings = crate::settings::load_from_env()
            .map_err(|_| Error::unavailable())?
            .settings;
        let launcher = ProcessLauncher::new(
            ProviderKind::LinuxProcessGroup,
            Some(SrtRuntime::embedded(executable)),
        )
        .map_err(|_| Error::unavailable())?
        .with_settings(settings);
        let rows = journal.bootstrap(&scopes)?;
        let deployment = Deployment::from_profile(launcher.profile());
        let runtime = Runtime::new(
            journal,
            Arc::new(NativeExecutor {
                scopes,
                launcher,
                ca,
            }),
            deployment,
            rows,
            idle_ms,
        )?;
        Ok(Some(Self {
            listener,
            socket,
            runtime,
            token,
        }))
    }

    pub async fn serve(self, shutdown: CancellationToken) -> Result<(), Error> {
        let Self {
            listener,
            socket,
            runtime,
            token,
        } = self;
        let _socket = socket;
        let sweeper = runtime.clone();
        let stop_sweep = shutdown.clone();
        let sweep = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(3));
            loop {
                tokio::select! {
                    _ = stop_sweep.cancelled() => break,
                    _ = interval.tick() => sweeper.sweep().await,
                }
            }
        });
        let drain = runtime.clone();
        let drain_signal = shutdown.clone();
        let drain = tokio::spawn(async move {
            drain_signal.cancelled().await;
            drain.shutdown().await
        });
        let result = axum::serve(listener, routes::app(runtime, token))
            .with_graceful_shutdown(shutdown.clone().cancelled_owned())
            .await;
        shutdown.cancel();
        let _ = sweep.await;
        drain.await.map_err(|_| Error::unconfirmed())??;
        result.map_err(|_| Error::unavailable())
    }
}

struct SameUser {
    listener: UnixListener,
    uid: u32,
}

impl Listener for SameUser {
    type Io = UnixStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.listener.accept().await {
                Ok((io, address)) if io.peer_cred().is_ok_and(|cred| cred.uid() == self.uid) => {
                    return (io, address)
                }
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

struct SocketGuard {
    socket: PathBuf,
    identity: (u64, u64),
    _lock: File,
}

impl SocketGuard {
    fn bind(socket: PathBuf) -> Result<(SameUser, Self), Error> {
        let usable = || {
            Error::new(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "vault_socket_unavailable",
            )
        };
        let raw = socket.as_os_str().as_encoded_bytes();
        if !socket.to_str().is_some_and(is_normalized_absolute)
            || raw.len() > 100
            || raw.iter().any(|b| *b == 0 || b.is_ascii_whitespace())
        {
            return Err(usable());
        }
        let parent = socket.parent().ok_or_else(usable)?;
        crate::lifecycle::fs_guard::create_private_dir(parent).map_err(|_| usable())?;
        let dir = fs::symlink_metadata(parent).map_err(|_| usable())?;
        let uid = effective_uid();
        if dir.uid() != uid
            || dir.mode() & 0o777 != 0o700
            || fs::canonicalize(parent).ok().as_deref() != Some(parent)
        {
            return Err(usable());
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .mode(0o600)
            .open(parent.join(".peri-vault-listener.lock"))
            .map_err(|_| usable())?;
        let metadata = lock.metadata().map_err(|_| usable())?;
        if !metadata.is_file()
            || metadata.uid() != uid
            || metadata.mode() & 0o777 != 0o600
            || metadata.nlink() != 1
        {
            return Err(usable());
        }
        lock.try_lock().map_err(|_| usable())?;
        match fs::symlink_metadata(&socket) {
            Ok(existing) => {
                if !existing.file_type().is_socket()
                    || existing.uid() != uid
                    || existing.mode() & 0o777 != 0o600
                    || !matches!(std::os::unix::net::UnixStream::connect(&socket), Err(error) if error.kind() == ErrorKind::ConnectionRefused)
                {
                    return Err(usable());
                }
                if fs::symlink_metadata(&socket)
                    .ok()
                    .is_none_or(|current| inode(&current) != inode(&existing))
                {
                    return Err(usable());
                }
                fs::remove_file(&socket).map_err(|_| usable())?;
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(usable()),
        }
        let listener = UnixListener::bind(&socket).map_err(|_| usable())?;
        let inserted = fs::symlink_metadata(&socket).map_err(|_| usable())?;
        let guard = Self {
            socket,
            identity: inode(&inserted),
            _lock: lock,
        };
        fs::set_permissions(&guard.socket, fs::Permissions::from_mode(0o600))
            .map_err(|_| usable())?;
        Ok((SameUser { listener, uid }, guard))
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.socket)
            .ok()
            .is_some_and(|meta| meta.file_type().is_socket() && inode(&meta) == self.identity)
        {
            let _ = fs::remove_file(&self.socket);
        }
    }
}

fn inode(metadata: &fs::Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}
