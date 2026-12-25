//! One immutable, preflighted execution endpoint per workspace version.
//! The local backend stays in the existing native MCP handlers.
use std::{sync::Arc, time::Duration};

use anyhow::{bail, ensure, Context, Result};
use async_trait::async_trait;
use futures::{stream, StreamExt};
use peri_acp_types::workspace_execution::{
    BashRequest, BashTransport, ExecEvent, ExecStream, ExecutionTarget, PreparedTransport,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

mod http;
mod location;
mod ssh;

const START_TIMEOUT: Duration = Duration::from_secs(15);
type Sender = mpsc::Sender<Result<ExecEvent>>;

fn identity(prefix: &str, digest: &[u8]) -> String {
    use std::fmt::Write;
    let mut value = format!("{prefix}:");
    for byte in digest {
        write!(value, "{byte:02x}").expect("writing to a String cannot fail");
    }
    value
}

enum Endpoint {
    Ssh(ssh::Ssh),
    Http(http::Execd),
}

struct Remote {
    endpoint: Arc<Endpoint>,
    location: location::Location,
    root: String,
    cwd: String,
}

/// Resolve the trusted host configuration once. Only the read-only Bash probe
/// runs here. No session, listener or persistent remote worker is created.
pub async fn prepare(
    target: &ExecutionTarget,
    cancel: CancellationToken,
) -> Result<PreparedTransport> {
    let location = location::Location::new(&target.root, &target.start_dir)?;
    let candidate = async {
        let endpoint = match target.kind.as_str() {
            "ssh" => Endpoint::Ssh(ssh::Ssh::resolve(target).await?),
            "http" => Endpoint::Http(http::Execd::new(target)?),
            _ => bail!("expected an ssh or http workspace endpoint"),
        };
        probe(endpoint, location, cancel.clone()).await
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => bail!("workspace preflight cancelled"),
        result = peri_time::timeout(START_TIMEOUT, candidate) => {
            result.context("workspace preflight timed out")?
        }
    }
}

async fn probe(
    endpoint: Endpoint,
    location: location::Location,
    cancel: CancellationToken,
) -> Result<PreparedTransport> {
    let identity = match &endpoint {
        Endpoint::Ssh(ssh) => ssh.identity.clone(),
        Endpoint::Http(http) => http.identity.clone(),
    };
    let endpoint = Arc::new(endpoint);
    let mut events = run(
        endpoint.clone(),
        location.probe(),
        Some(START_TIMEOUT),
        cancel,
    );
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    loop {
        let event = events
            .next()
            .await
            .context("preflight stream ended without status")?
            .with_context(|| {
                format!(
                    "workspace preflight failed: {}",
                    String::from_utf8_lossy(&stderr)
                )
            })?;
        let (buf, bytes) = match event {
            ExecEvent::Stdout(bytes) => (&mut stdout, bytes),
            ExecEvent::Stderr(bytes) => (&mut stderr, bytes),
            ExecEvent::Exit(0) => break,
            ExecEvent::Exit(code) => bail!(
                "workspace preflight failed (exit {code}): {}",
                String::from_utf8_lossy(&stderr)
            ),
        };
        ensure!(
            buf.len() + bytes.len() <= 64 * 1024,
            "oversized workspace preflight output"
        );
        buf.extend_from_slice(&bytes);
    }
    let (root, cwd) = location::parse_probe(&stdout)?;
    Ok(PreparedTransport {
        transport: Arc::new(Remote {
            endpoint,
            location,
            root: root.clone(),
            cwd: cwd.clone(),
        }),
        root,
        cwd,
        identity,
    })
}

#[async_trait]
impl BashTransport for Remote {
    async fn exec(&self, request: BashRequest, cancel: CancellationToken) -> Result<ExecStream> {
        ensure!(
            !cancel.is_cancelled(),
            "workspace command cancelled before dispatch"
        );
        ensure!(
            !request.timeout.is_some_and(|t| t.is_zero()),
            "workspace deadline already expired"
        );
        let script = self.location.script(&self.root, &self.cwd, &request)?;
        Ok(run(self.endpoint.clone(), script, request.timeout, cancel))
    }
}

fn run(
    endpoint: Arc<Endpoint>,
    script: String,
    timeout: Option<Duration>,
    cancel: CancellationToken,
) -> ExecStream {
    // Bounded output and a single owner. Promoting a foreground command to a
    // background task moves this receiver without replaying the request.
    let (tx, rx) = mpsc::channel(8);
    tokio::spawn(async move {
        let result = match endpoint.as_ref() {
            Endpoint::Ssh(ssh) => ssh.execute(script, &tx, timeout, cancel).await,
            Endpoint::Http(http) => {
                guarded(http.execute(&script, &tx, timeout), &tx, timeout, cancel).await
            }
        };
        let _ = tx.send(result.map(ExecEvent::Exit)).await;
    });
    Box::pin(stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|event| (event, rx))
    }))
}

async fn guarded(
    operation: impl std::future::Future<Output = Result<i32>>,
    tx: &Sender,
    timeout: Option<Duration>,
    cancel: CancellationToken,
) -> Result<i32> {
    let deadline = async {
        match timeout {
            Some(limit) => peri_time::sleep(limit).await,
            None => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => bail!("workspace command cancelled; remote termination unconfirmed"),
        _ = tx.closed() => bail!("workspace output consumer detached; remote termination unconfirmed"),
        _ = deadline => bail!("workspace command timed out; remote termination unconfirmed"),
        result = operation => result,
    }
}

#[cfg(test)]
#[path = "workspace_transport/transport_test.rs"]
mod tests;
