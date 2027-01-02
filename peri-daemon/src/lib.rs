//! Per-user client for the long-lived Peri terminal. The view and its ACP
//! host belong to the worker's PTY. A viewer never owns session teardown.
#![cfg(unix)]

mod client;
mod endpoint;
mod protocol;
mod pty;
mod worker;

use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use nix::unistd::{geteuid, setsid};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

use protocol::{STATUS, STOP};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Status {
    pub pid: u32,
    pub tui_pid: u32,
    pub cwd: PathBuf,
    pub attached: bool,
}

/// A control endpoint scoped to the login's home, never to a checkout.
#[derive(Clone, Debug)]
pub struct Daemon {
    directory: PathBuf,
}

impl Daemon {
    pub fn current_user() -> Result<Self> {
        let home = dirs::home_dir()
            .filter(|path| path.is_absolute())
            .context("peri-daemon requires an absolute home directory")?;
        Self::at(home.join(".peri/daemon"))
    }

    fn at(directory: PathBuf) -> Result<Self> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)?;
        let info = fs::symlink_metadata(&directory)?;
        ensure!(
            info.is_dir() && info.uid() == geteuid().as_raw() && info.mode() & 0o077 == 0,
            "{} must be a private directory owned by the current user (0700)",
            directory.display()
        );
        Ok(Self { directory })
    }

    /// Return None only if there is no listener. A failed exchange must not
    /// lead to a replacement process.
    pub async fn status(&self) -> Result<Option<Status>> {
        timeout(Duration::from_secs(3), async {
            let mut stream = match self.connect().await {
                Ok(stream) => stream,
                Err(error)
                    if error.downcast_ref::<io::Error>().is_some_and(|e| {
                        matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                        )
                    }) =>
                {
                    return Ok(None)
                }
                Err(error) => return Err(error),
            };
            stream.write_u8(STATUS).await?;
            let mut data = Vec::new();
            stream.take(65536).read_to_end(&mut data).await?;
            Ok(Some(serde_json::from_slice(&data)?))
        })
        .await
        .context("peri-daemon status timed out")?
    }

    /// Start the supplied peri-daemon executable in the caller's current
    /// directory. Concurrent starters race for one worker lock.
    pub async fn start(&self, binary: &Path) -> Result<Status> {
        let mut child: Option<Child> = None;
        let result = timeout(Duration::from_secs(30), async {
            loop {
                if let Some(status) = self.status().await? {
                    return Ok(status);
                }
                if let Some(active) = child.as_mut() {
                    if let Some(exit) = active.try_wait()? {
                        if !exit.success() {
                            bail!("peri-daemon startup failed ({exit}). Run 'peri-daemon serve' for diagnostics");
                        }
                        child = None;
                    }
                }
                // A shutting-down owner has already closed its listener but
                // still holds the lock until ACP cleanup is complete.
                if child.is_none() && worker::try_owner_lock(self)?.is_some() {
                    let mut command = Command::new(binary);
                    command.arg("serve")
                        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
                    // SAFETY: setsid is async-signal-safe and runs before exec.
                    unsafe { command.pre_exec(|| setsid().map(|_| ()).map_err(Into::into)) };
                    child = Some(command.spawn().context("start peri-daemon")?);
                }
                sleep(Duration::from_millis(35)).await;
            }
        }).await.context("timed out waiting for the Peri terminal")?;
        // A library client may stay alive for the entire worker lifetime.
        if let Some(mut child) = child {
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
        }
        result
    }

    /// Reconnect stdin and stdout. Ctrl+] returns without closing the host.
    pub async fn attach(&self) -> Result<()> {
        let stream = self
            .connect()
            .await
            .context("cannot resume Peri. Run 'peri-daemon' to start")?;
        client::attach(stream).await
    }

    /// Ask the owner to stop its own child and confirm termination.
    pub async fn stop(&self) -> Result<()> {
        let mut stream = self.connect().await.context("cannot stop peri-daemon")?;
        stream.write_u8(STOP).await?;
        let reply = timeout(Duration::from_secs(30), stream.read_u8())
            .await
            .context("Peri shutdown is still pending")??;
        ensure!(reply == STOP, "Peri did not shut down cleanly");
        Ok(())
    }

    /// Run the worker in the foreground, using the peri-daemon binary for
    /// the TUI process. Normally invoked by [Self::start].
    pub async fn serve(&self, binary: &Path) -> Result<()> {
        worker::serve(self, binary).await
    }
}

#[cfg(test)]
#[path = "lib_test.rs"]
mod tests;
