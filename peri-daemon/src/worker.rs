//! A single owner sequences PTY output, screen snapshots and viewer changes.
//! No transcript, keystroke or model result is persisted by this layer.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use nix::libc;
use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

use crate::endpoint::{self, Key};
use crate::protocol::{Paste, Size, ATTACH, MAX_INPUT, STATUS, STOP};
use crate::pty::Master;
use crate::{Daemon, Status};

pub(super) fn try_owner_lock(endpoint: &Daemon) -> Result<Option<File>> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(endpoint.directory.join("owner.lock"))?;
    match lock.try_lock() {
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        Ok(()) => {}
    }
    Ok(Some(lock))
}

struct Lease<'a> {
    endpoint: &'a Daemon,
    _lock: File,
}

impl<'a> Lease<'a> {
    fn acquire(endpoint: &'a Daemon) -> Result<Option<Self>> {
        let Some(lock) = try_owner_lock(endpoint)? else {
            return Ok(None);
        };
        for file in [endpoint.record(), endpoint.record().with_extension("tmp")] {
            match fs::symlink_metadata(&file) {
                Ok(info) => {
                    ensure!(info.is_file(), "refusing to replace a non-file");
                    fs::remove_file(file)?;
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(Some(Self {
            endpoint,
            _lock: lock,
        }))
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.endpoint.record());
    }
}

enum Request {
    Status,
    Stop,
    Attach(Size),
}

async fn handshake(
    mut stream: TcpStream,
    key: Key,
    ticket: u64,
) -> Result<(u64, Request, TcpStream)> {
    endpoint::authenticate(&mut stream, key, true).await?;
    let request = match stream.read_u8().await? {
        STATUS => Request::Status,
        STOP => Request::Stop,
        ATTACH => Request::Attach(Size::read(&mut stream).await?),
        _ => bail!("invalid command"),
    };
    Ok((ticket, request, stream))
}

enum Input {
    Resize(Size),
    Bytes(Vec<u8>),
}

struct Viewer {
    outgoing: mpsc::Sender<Vec<u8>>,
    incoming: mpsc::Receiver<Input>,
    task: JoinHandle<()>,
    syncing: bool,
}

impl Viewer {
    fn attach(stream: TcpStream, screen: &vt100::Screen) -> Self {
        let (outgoing, mut output) = mpsc::channel::<Vec<u8>>(128);
        let (input, incoming) = mpsc::channel(16);
        let snapshot = screen.state_formatted();
        let task = tokio::spawn(async move {
            let (mut reader, mut writer) = stream.into_split();
            let transmit = async {
                writer.write_all(snapshot.as_bytes()).await?;
                while let Some(bytes) = output.recv().await {
                    writer.write_all(&bytes).await?;
                }
                Ok::<_, io::Error>(())
            };
            let receive = async {
                loop {
                    let len = usize::from(reader.read_u16().await?);
                    let frame = match len {
                        0 => Input::Resize(Size::read(&mut reader).await?),
                        1..=MAX_INPUT => {
                            let mut bytes = vec![0; len];
                            reader.read_exact(&mut bytes).await?;
                            Input::Bytes(bytes)
                        }
                        _ => return Err(io::Error::from(ErrorKind::InvalidData)),
                    };
                    if input.send(frame).await.is_err() {
                        return Ok(());
                    }
                }
            };
            tokio::select! {
                _ = transmit => {}
                _ = receive => {}
            }
        });
        Self {
            outgoing,
            incoming,
            task,
            syncing: true,
        }
    }
}

// A reconnect can land inside a split UTF-8 codepoint or CSI sequence.
// Let the existing parser consume its tail and resume raw forwarding at
// the next escape sequence. Do not replay old terminal input or OSC data.
fn project(
    parser: &mut vt100::Parser,
    syncing: Option<&mut bool>,
    bytes: &[u8],
) -> Option<Vec<u8>> {
    let Some(syncing) = syncing else {
        parser.process(bytes);
        return None;
    };
    let mut output = Vec::new();
    let mut live = bytes;
    if *syncing {
        let boundary = bytes.iter().position(|b| *b == 0x1b).unwrap_or(bytes.len());
        *syncing = boundary == bytes.len();
        if boundary != 0 {
            parser.process(&bytes[..boundary]);
            output = parser.screen().state_formatted().into_bytes();
            live = &bytes[boundary..];
        }
    }
    parser.process(live);
    output.extend_from_slice(live);
    Some(output)
}

impl Drop for Viewer {
    fn drop(&mut self) {
        // Input queues belong to one connection. An old client's trailing
        // keystrokes and EOF can never affect the replacement.
        self.task.abort();
    }
}

async fn next_input(viewer: &mut Option<Viewer>) -> Option<Input> {
    match viewer {
        Some(viewer) => viewer.incoming.recv().await,
        None => std::future::pending().await,
    }
}

async fn finish_paste(master: &Master, paste: &mut Paste) -> Result<()> {
    if let Some(suffix) = paste.finish() {
        timeout(Duration::from_secs(1), master.write_all(suffix)).await??;
    }
    Ok(())
}

fn resize(master: &Master, parser: &mut vt100::Parser, size: Size) -> io::Result<()> {
    master.resize(size)?;
    parser.set_size(size.rows, size.cols);
    Ok(())
}

pub(super) async fn serve(endpoint: &Daemon, binary: &Path) -> Result<()> {
    let Some(lease) = Lease::acquire(endpoint)? else {
        return Ok(());
    };
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let key = uuid::Uuid::new_v4().into_bytes();
    let mut accepted = 0;
    let mut attached = 0;
    let mut ready = false;
    let initial = Size::new(120, 36)?;
    let mut parser = vt100::Parser::new(initial.rows, initial.cols, 0);
    let (master, mut child) = Master::spawn(binary, initial).context("start Peri TUI")?;
    let tui_pid = child.id().context("missing TUI pid")?;
    let mut viewer = None;
    let mut paste = Paste::default();
    let mut requests = JoinSet::new();
    let mut buffer = vec![0; 16384];
    let mut pty_open = true;
    let mut stop = None;
    let cwd = std::env::current_dir()?;
    ensure!(
        cwd.to_str().is_some(),
        "Peri requires a UTF-8 working directory"
    );
    let deadline = tokio::time::sleep(Duration::from_secs(28));
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            _ = &mut deadline, if !ready => bail!("Timed out waiting for the first Peri frame"),
            result = child.wait() => {
                let exit = result?;
                ensure!(exit.success(), "Peri TUI exited with {exit}");
                return Ok(());
            }
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            conn = listener.accept(), if ready && requests.len() < 32 => {
                let (stream, _) = conn?;
                accepted += 1;
                requests.spawn(timeout(Duration::from_secs(2), handshake(stream, key, accepted)));
            }
            result = requests.join_next(), if !requests.is_empty() => {
                let Some(Ok(Ok(Ok((ticket, request, mut stream))))) = result else { continue };
                match request {
                    Request::Status => {
                        let status = Status {
                            pid: std::process::id(), tui_pid,
                            cwd: cwd.clone(), attached: viewer.is_some(),
                        };
                        let data = serde_json::to_vec(&status)?;
                        let _ = timeout(Duration::from_secs(1), stream.write_all(&data)).await;
                    }
                    Request::Stop => {
                        stop = Some(stream);
                        break;
                    }
                    Request::Attach(size) => {
                        if ticket < attached || stream.write_u8(ATTACH).await.is_err() {
                            continue;
                        }
                        attached = ticket;
                        finish_paste(&master, &mut paste).await?;
                        resize(&master, &mut parser, size)?;
                        viewer = Some(Viewer::attach(stream, parser.screen()));
                    }
                }
            }
            input = next_input(&mut viewer) => match input {
                Some(Input::Resize(size)) => resize(&master, &mut parser, size)?,
                Some(Input::Bytes(bytes)) => {
                    if !matches!(timeout(Duration::from_secs(1), master.write_all(&bytes)).await, Ok(Ok(()))) {
                        viewer = None;
                    } else {
                        paste.before_detach(&bytes);
                    }
                }
                None => viewer = None,
            },
            result = master.read(&mut buffer), if pty_open => {
                let n = match result {
                    Ok(n) => n,
                    // Linux reports EIO after the last slave closes.
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => 0,
                    Err(e) => return Err(e.into()),
                };
                if n == 0 {
                    pty_open = false;
                    continue;
                }
                let output = project(&mut parser, viewer.as_mut().map(|v| &mut v.syncing), &buffer[..n]);
                // Advertise only after the real fullscreen TUI has taken over
                // the slave terminal, including the first-run setup wizard.
                if !ready && parser.screen().alternate_screen() {
                    endpoint::publish(&endpoint.record(), listener.local_addr()?.port(), key)?;
                    ready = true;
                }
                // A stalled terminal cannot block background work. The client
                // can request a fresh snapshot after a slow disconnection.
                if viewer.as_ref().zip(output).is_some_and(|(v, bytes)| v.outgoing.try_send(bytes).is_err()) {
                    viewer = None;
                }
            }
        }
        if viewer.is_none() {
            finish_paste(&master, &mut paste).await?;
        }
    }

    drop(viewer);
    drop(listener);
    // Only signal our own unreaped child. The TUI handles SIGTERM through
    // its usual exit path, including ACP shutdown and store draining.
    kill(Pid::from_raw(tui_pid as i32), Signal::SIGTERM)?;
    let clean = timeout(Duration::from_secs(20), async {
        loop {
            tokio::select! {
                exit = child.wait() => return exit.map(|s| s.success()),
                data = master.read(&mut buffer), if pty_open => {
                    pty_open = matches!(data, Ok(1..));
                }
            }
        }
    })
    .await;
    let success = match clean {
        Ok(result) => result?,
        Err(_) => {
            child.kill().await?;
            false
        }
    };
    drop(lease);
    if let Some(mut stream) = stop {
        stream.write_u8(if success { STOP } else { 0 }).await?;
    }
    ensure!(success, "Peri TUI did not exit cleanly");
    Ok(())
}

#[cfg(test)]
#[path = "worker_test.rs"]
mod tests;
