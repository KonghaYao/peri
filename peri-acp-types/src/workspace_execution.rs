//! Execution location is orthogonal to durable, locally discovered workspace identity.
use crate::workspace_resources::ProjectInstructionSnapshot;
use anyhow::{bail, ensure, Result};
use async_trait::async_trait;
use futures::{Stream, StreamExt};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{
    ops::Deref,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecutionTarget {
    #[serde(default, rename = "type")]
    pub kind: String,
    pub host: Option<String>,
    #[serde(default)]
    pub root: String,
    #[serde(default = "default_start")]
    pub start_dir: String,
    pub base_url: Option<String>,
    pub protocol: Option<String>,
    pub credential_ref: Option<String>,
}
fn default_start() -> String {
    ".".to_owned()
}

pub struct BashRequest {
    pub script: String,
    pub cwd: Option<String>,
    pub timeout: Option<Duration>,
}

#[derive(Debug)]
pub enum ExecEvent {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    Exit(i32),
}

pub type ExecStream = Pin<Box<dyn Stream<Item = Result<ExecEvent>> + Send>>;

#[async_trait]
pub trait BashTransport: Send + Sync {
    async fn exec(&self, request: BashRequest, cancel: CancellationToken) -> Result<ExecStream>;
}

pub struct PreparedTransport {
    pub transport: Arc<dyn BashTransport>,
    pub root: String,
    pub cwd: String,
    pub identity: String,
}

#[derive(Debug)]
pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: i32,
}

#[derive(Clone, Default)]
pub struct WorkspaceRuntime {
    pub epoch: u64,
    pub target_id: String,
    pub root: String,
    pub cwd: String,
    pub identity: String,
    pub transport: Option<Arc<dyn BashTransport>>,
    pub instructions: Option<Arc<ProjectInstructionSnapshot>>,
    pub runtime_env: Option<crate::frozen::FrozenRuntimeEnv>,
}

impl WorkspaceRuntime {
    pub async fn collect(
        &self,
        request: BashRequest,
        cancel: CancellationToken,
        limit: usize,
    ) -> Result<ExecOutput> {
        let transport = self
            .transport
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no remote transport"))?;
        let mut stream = transport.exec(request, cancel.clone()).await?;
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut exit = None;
        while let Some(event) = stream.next().await {
            ensure!(exit.is_none(), "unexpected frame after command termination");
            let (buf, bytes) = match event? {
                ExecEvent::Stdout(b) => (&mut stdout, b),
                ExecEvent::Stderr(b) => (&mut stderr, b),
                ExecEvent::Exit(code) => {
                    exit = Some(code);
                    continue;
                }
            };
            if bytes.len() > limit {
                cancel.cancel();
                bail!("command output limit exceeded");
            }
            buf.extend(bytes);
            if stdout.len().saturating_add(stderr.len()) > limit {
                cancel.cancel();
                bail!("command output limit exceeded");
            }
        }
        let exit_code =
            exit.ok_or_else(|| anyhow::anyhow!("command ended without an exit status"))?;
        Ok(ExecOutput {
            stdout,
            stderr,
            exit_code,
        })
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceProposal {
    pub request_id: String,
    pub target_id: String,
}

#[derive(Default)]
struct Inner {
    runtime: Arc<RwLock<WorkspaceRuntime>>,
    uncertain: Arc<AtomicBool>,
    blocked: AtomicBool,
    interactive: AtomicBool,
    proposal: Mutex<Option<WorkspaceProposal>>,
    targets: Vec<String>,
}

/// Session-local. There is no global "current host". All readers and the
/// publisher use non-waiting admission, including callers outside prompt dispatch.
#[derive(Clone, Default)]
pub struct WorkspaceSlot(Arc<Inner>);

impl std::fmt::Debug for WorkspaceSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceSlot").finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct WorkspaceLease {
    guard: Arc<OwnedRwLockReadGuard<WorkspaceRuntime>>,
    uncertain: Arc<AtomicBool>,
}
impl Deref for WorkspaceLease {
    type Target = WorkspaceRuntime;
    fn deref(&self) -> &WorkspaceRuntime {
        &self.guard
    }
}
impl WorkspaceLease {
    pub fn mark_uncertain(&self) {
        self.uncertain.store(true, Ordering::Release);
    }
}

impl WorkspaceSlot {
    pub fn new(runtime: WorkspaceRuntime, targets: Vec<String>) -> Self {
        Self(Arc::new(Inner {
            runtime: Arc::new(RwLock::new(runtime)),
            targets,
            ..Default::default()
        }))
    }

    pub fn try_acquire(&self) -> Result<WorkspaceLease> {
        let guard = self
            .0
            .runtime
            .clone()
            .try_read_owned()
            .map_err(|_| anyhow::anyhow!("workspace_switching"))?;
        ensure!(
            !self.0.blocked.load(Ordering::Acquire),
            "workspace_recovery_required"
        );
        Ok(WorkspaceLease {
            guard: Arc::new(guard),
            uncertain: self.0.uncertain.clone(),
        })
    }

    pub fn try_switch(&self, expected: u64) -> Result<OwnedRwLockWriteGuard<WorkspaceRuntime>> {
        let guard = self
            .0
            .runtime
            .clone()
            .try_write_owned()
            .map_err(|_| anyhow::anyhow!("workspace_busy"))?;
        ensure!(
            !self.0.blocked.load(Ordering::Acquire),
            "workspace_recovery_required"
        );
        ensure!(
            !self.0.uncertain.load(Ordering::Acquire),
            "workspace_task_unknown"
        );
        ensure!(guard.epoch == expected, "workspace_stale");
        Ok(guard)
    }

    pub fn set_blocked(&self, value: bool) {
        self.0.blocked.store(value, Ordering::Release);
    }
    pub fn enable_interactive(&self) {
        self.0.interactive.store(true, Ordering::Release);
    }
    pub fn targets(&self) -> &[String] {
        if self.0.interactive.load(Ordering::Acquire) {
            &self.0.targets
        } else {
            &[]
        }
    }
    /// Publish only after the proposing tool exchange has been committed.
    pub fn publish_proposal(&self, proposal: WorkspaceProposal) -> Result<()> {
        let lease = self.try_acquire()?;
        ensure!(
            lease.target_id != proposal.target_id,
            "workspace already active"
        );
        ensure!(
            self.targets().contains(&proposal.target_id),
            "unknown workspace target"
        );
        let mut current = self.0.proposal.lock();
        ensure!(current.is_none(), "workspace proposal already pending");
        *current = Some(proposal);
        Ok(())
    }
    pub fn proposal(&self) -> Option<WorkspaceProposal> {
        self.0.proposal.lock().clone()
    }
    pub fn clear_proposal(&self) {
        self.0.proposal.lock().take();
    }
}

/// Non-secret target receipt. The storage adapter owns the enclosing metadata
/// document; no ACP caller supplies replacement thread metadata or SQL.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionReceipt {
    pub epoch: u64,
    pub target_id: String,
    pub revision: String,
    pub root: String,
    pub cwd: String,
    pub switch_id: uuid::Uuid,
}
impl ExecutionReceipt {
    pub fn read(config: Option<&str>) -> Result<Option<Self>> {
        let Some(raw) = config else { return Ok(None) };
        let doc: serde_json::Value = serde_json::from_str(raw)?;
        doc.get("workspaceExecution")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(Into::into)
    }
}

#[async_trait]
pub trait ExecutionWriter: Send + Sync {
    async fn commit_execution(
        &self,
        id: &crate::thread::ThreadId,
        receipt: &ExecutionReceipt,
        notice: crate::session::MqInput,
    ) -> crate::session_resources::SessionResourceResult<()>;
}

#[cfg(test)]
#[path = "workspace_execution_test.rs"]
mod tests;
