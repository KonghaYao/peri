//! Spawn the embedded SRT in a kernel-owned scope and hand off a sealed frame.

use std::fs::File;
use std::io::{self, PipeReader, PipeWriter, Write};
use std::os::fd::AsRawFd;
use std::sync::Arc;

use tokio::process::Command;
use zeroize::Zeroizing;

use crate::lifecycle::worker::{LaunchError, ProcessLauncher, Worker, WorkerFuture, WorkerSpec};

use super::ca::CaRoot;
use super::policy::Plan;
use super::scope::Scopes;
use super::Error;

pub(super) trait Executor: Send + Sync {
    fn verify(&self) -> Result<(), Error>;
    fn confirm_all_stopped(&self) -> Result<(), Error>;
    fn confirm_stopped(&self, sandbox_id: &str) -> Result<(), Error>;
    fn start(
        &self,
        spec: WorkerSpec,
        plan: Plan,
        frame: Option<Zeroizing<Vec<u8>>>,
    ) -> WorkerFuture<'_, Result<Arc<dyn Worker>, Error>>;
    fn stop<'a>(
        &'a self,
        sandbox_id: &'a str,
        worker: Option<Arc<dyn Worker>>,
    ) -> WorkerFuture<'a, Result<(), Error>>;
}

pub(super) struct NativeExecutor {
    pub(super) scopes: Scopes,
    pub(super) launcher: ProcessLauncher,
    pub(super) ca: CaRoot,
}

impl Executor for NativeExecutor {
    fn verify(&self) -> Result<(), Error> {
        self.scopes.check()?;
        self.ca.verify()
    }
    fn confirm_all_stopped(&self) -> Result<(), Error> {
        self.scopes.confirm(None)
    }

    fn confirm_stopped(&self, sandbox_id: &str) -> Result<(), Error> {
        self.scopes.confirm(Some(sandbox_id))
    }

    fn start(
        &self,
        spec: WorkerSpec,
        plan: Plan,
        frame: Option<Zeroizing<Vec<u8>>>,
    ) -> WorkerFuture<'_, Result<Arc<dyn Worker>, Error>> {
        Box::pin(async move {
            let id = spec.sandbox_id.clone();
            let scope = self.scopes.create(&id)?;
            let attempt = async {
                let setup = Setup::new(scope.join_file()?, plan, frame, self.ca.per_run()?)?;
                self.launcher
                    .start_with_scope(spec, Some(setup))
                    .await
                    .map(|report| report.worker)
                    .map_err(|_| Error::start_failed())
            }
            .await;
            match attempt {
                Ok(worker) => Ok(worker),
                Err(error) => {
                    self.scopes.stop(Some(&id)).await?;
                    Err(error)
                }
            }
        })
    }

    fn stop<'a>(
        &'a self,
        sandbox_id: &'a str,
        worker: Option<Arc<dyn Worker>>,
    ) -> WorkerFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            if let Some(backend) = worker.as_ref().and_then(|worker| worker.mcp()) {
                backend.shutdown();
            }
            self.scopes.stop(Some(sandbox_id)).await?;
            if let Some(worker) = worker {
                // Reap the SRT parent. The cgroup receipt already proves that
                // independently grouped children and socket bridges are gone.
                let _ = worker.stop().await;
            }
            Ok(())
        })
    }
}

pub(crate) struct Setup {
    join: File,
    plan: Plan,
    pipe: Option<(PipeReader, PipeWriter, Zeroizing<Vec<u8>>)>,
    ca: tempfile::TempDir,
}

impl Setup {
    fn new(
        join: File,
        plan: Plan,
        frame: Option<Zeroizing<Vec<u8>>>,
        ca: tempfile::TempDir,
    ) -> Result<Self, Error> {
        let pipe = match frame {
            Some(frame) => {
                let (read, write) = io::pipe().map_err(|_| Error::unavailable())?;
                if read.as_raw_fd() < 3 {
                    return Err(Error::unavailable());
                }
                Some((read, write, frame))
            }
            None => None,
        };
        Ok(Self {
            join,
            plan,
            pipe,
            ca,
        })
    }

    pub(crate) fn policy_edit(&self) -> impl FnOnce(&mut serde_json::Value) + Send + 'static {
        let fd = self.pipe.as_ref().map(|(reader, _, _)| reader.as_raw_fd());
        let plan = self.plan.clone();
        let ca = self.ca.path().to_owned();
        move |policy| plan.apply(policy, fd, &ca)
    }

    pub(crate) fn prepare_command(&self, command: &mut Command) {
        let join = self.join.as_raw_fd();
        let source = self.pipe.as_ref().map(|(reader, _, _)| reader.as_raw_fd());
        // SAFETY: The parent owns both descriptors until spawn returns. The
        // child uses only async-signal-safe calls, before it can exec or fork.
        unsafe {
            command.pre_exec(move || {
                if libc::write(join, b"0".as_ptr().cast(), 1) != 1 {
                    return Err(io::Error::last_os_error());
                }
                let limits = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                if libc::setrlimit(libc::RLIMIT_CORE, &limits) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if let Some(fd) = source {
                    let flags = libc::fcntl(fd, libc::F_GETFD);
                    if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }

    pub(crate) fn send(self) -> tempfile::TempDir {
        if let Some((read, mut write, frame)) = self.pipe {
            drop(read);
            tokio::task::spawn_blocking(move || {
                // The SRT startup handshake only succeeds after it has read
                // and validated the frame. Closing this writer delivers EOF.
                let _ = write.write_all(&frame);
            });
        }
        self.ca
    }
}

pub(crate) fn wrong_launcher() -> LaunchError {
    LaunchError::start_failed("Vault requires the embedded Linux SRT worker")
}
