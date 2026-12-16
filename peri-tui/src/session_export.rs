//! Single-file export for the session CLI.
//! The storage worker cannot publish a file. Only the caller that witnessed a
//! successful snapshot read and a complete stream can reach persist_noclobber.
mod jsonl;

use anyhow::{Context, Result};
use peri_acp_types::session_resources::SessionResources;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::Duration;
use tempfile::NamedTempFile;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, thiserror::Error)]
#[error("session export cancelled")]
pub struct ExportCancelled;

const ACTIVE: u8 = 0;
const CANCELLED: u8 = 1;
const PUBLISHING: u8 = 2;

#[derive(Default)]
pub struct ExportProgress {
    state: AtomicU8,
    stop: CancellationToken,
    threads: AtomicU64,
    messages: AtomicU64,
    bytes: AtomicU64,
}

impl ExportProgress {
    pub fn cancel(&self) {
        if self
            .state
            .compare_exchange(ACTIVE, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.stop.cancel();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.state.load(Ordering::Acquire) == CANCELLED
    }

    fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            return Err(ExportCancelled.into());
        }
        Ok(())
    }

    pub fn threads(&self) -> u64 {
        self.threads.load(Ordering::Relaxed)
    }
    pub fn messages(&self) -> u64 {
        self.messages.load(Ordering::Relaxed)
    }
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
}

#[derive(Debug)]
pub struct ExportReport {
    pub path: PathBuf,
    pub threads: u64,
    pub messages: u64,
    pub bytes: u64,
    pub elapsed: Duration,
}

fn prepare(root: &str, output: Option<PathBuf>) -> Result<(PathBuf, NamedTempFile)> {
    let path = match output {
        Some(path) => std::path::absolute(path)?,
        None => {
            let dir = dirs::home_dir()
                .context("cannot find home directory")?
                .join(".peri/exports");
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.recursive(true).create(&dir)?;
            let now = peri_time::now_utc_rfc3339().replace(':', "-");
            dir.join(format!("{root}-{now}.jsonl"))
        }
    };
    let parent = path.parent().context("output must name a file")?;
    match path.symlink_metadata() {
        Ok(_) => anyhow::bail!("output already exists: {}", path.display()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err).with_context(|| format!("cannot inspect {}", path.display())),
    }
    // NamedTempFile is owner-only on Unix and persist_noclobber handles races
    // (including a dangling symlink) without replacing another user's output.
    let temp = tempfile::Builder::new()
        .prefix(".peri-export-")
        .tempfile_in(parent)
        .with_context(|| format!("cannot create export in {}", parent.display()))?;
    Ok((path, temp))
}

struct Output {
    file: NamedTempFile,
    progress: Arc<ExportProgress>,
}

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let size = self.file.write(bytes)?;
        self.progress
            .bytes
            .fetch_add(size as u64, Ordering::Relaxed);
        Ok(size)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

fn publish(file: NamedTempFile, path: &Path, progress: &ExportProgress) -> Result<()> {
    progress.check()?;
    file.as_file().sync_all()?;
    // Linearize a last-moment cancel against the irreversible publication.
    progress
        .state
        .compare_exchange(ACTIVE, PUBLISHING, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|_| ExportCancelled)?;
    file.persist_noclobber(path)
        .map_err(|error| error.error)
        .with_context(|| format!("cannot publish {}", path.display()))?;
    Ok(())
}

/// Write a private JSONL file from one committed snapshot. Pass fresh progress per export.
pub async fn export_session(
    sessions: Arc<dyn SessionResources>,
    root: String,
    output: Option<PathBuf>,
    include_inherited: bool,
    progress: Arc<ExportProgress>,
) -> Result<ExportReport> {
    uuid::Uuid::parse_str(&root).context("invalid session ID")?;
    let start = peri_time::monotonic_now();
    progress.check()?;
    let name = root.clone();
    let (path, file) = tokio::task::spawn_blocking(move || prepare(&name, output)).await??;
    progress.check()?;
    const QUEUE: usize = 16;
    let (tx, mut rx) = mpsc::channel(QUEUE);
    let writer_progress = progress.clone();
    let selected = root.clone();
    let writer = tokio::task::spawn_blocking(move || -> Result<_> {
        let output = Output {
            file,
            progress: writer_progress.clone(),
        };
        let buf = BufWriter::with_capacity(256 * 1024, output);
        let mut stream =
            jsonl::Encoder::new(buf, selected, include_inherited, writer_progress.clone())?;
        // Amortize blocking runtime entry across short, closely spaced messages.
        // recv_many returns as soon as any event is available.
        let mut batch = Vec::with_capacity(QUEUE);
        while rx.blocking_recv_many(&mut batch, QUEUE) != 0 {
            for event in batch.drain(..) {
                writer_progress.check()?;
                stream.event(event)?;
            }
        }
        Ok(stream)
    });
    let producer = async {
        sessions
            .export_session(&root, include_inherited, tx)
            .await?;
        Ok::<_, anyhow::Error>(())
    };
    // Stop a stalled reader even if it holds a snapshot while the filesystem is stuck.
    // A progressing export has no total duration limit.
    let stalled = async {
        let mut last = (progress.bytes(), progress.messages(), progress.threads());
        loop {
            peri_time::sleep(Duration::from_secs(120)).await;
            let now = (progress.bytes(), progress.messages(), progress.threads());
            if now == last {
                break;
            }
            last = now;
        }
    };
    let read = tokio::select! {
        biased;
        _ = progress.stop.cancelled() => Err(ExportCancelled.into()),
        result = producer => result,
        _ = stalled => Err(anyhow::anyhow!("session export made no progress for 120s")),
    };
    // A local write error closes the channel. Preserve that error over the
    // producer's secondary "receiver closed" diagnostic.
    let stream = writer.await.context("session export writer stopped")??;
    read?;
    let target = path.clone();
    let finish = progress.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let mut buf = stream.finish()?;
        buf.flush()?;
        let output = buf.into_inner().map_err(|err| err.into_error())?;
        publish(output.file, &target, &finish)
    })
    .await??;
    Ok(ExportReport {
        path,
        threads: progress.threads(),
        messages: progress.messages(),
        bytes: progress.bytes(),
        elapsed: peri_time::elapsed_since(start),
    })
}

#[cfg(test)]
#[path = "session_export_test.rs"]
mod tests;
