//! The viewer only forwards terminal bytes and sizes. It must restore the
//! calling terminal even when replaced by another client or disconnected.

use std::fs::OpenOptions;
use std::io::{self, IsTerminal, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use crossterm::{
    cursor::Show,
    event::{DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableFocusChange},
    execute,
    style::ResetColor,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use nix::libc;
use tokio::io::unix::AsyncFd;
use tokio::io::{AsyncReadExt, AsyncWriteExt, Interest};
use tokio::net::TcpStream;
use tokio::signal::unix::{signal, SignalKind};
use tokio::time::timeout;

use crate::protocol::{Paste, Size, ATTACH, MAX_INPUT};

struct Terminal;

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste,
            DisableFocusChange,
            ResetColor,
            Show,
            LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

fn size() -> io::Result<Size> {
    let (cols, rows) = terminal::size()?;
    Size::new(cols, rows)
}

pub(super) async fn attach(mut stream: TcpStream) -> Result<()> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "expected a terminal"
    );
    let mut resize = signal(SignalKind::window_change())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut hangup = signal(SignalKind::hangup())?;
    // A fresh file description keeps O_NONBLOCK off the parent shell's stdin.
    let tty = AsyncFd::new(
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open("/dev/tty")?,
    )?;
    let initial = size()?;
    stream.write_u8(ATTACH).await?;
    initial.write(&mut stream).await?;
    let response = timeout(Duration::from_secs(5), stream.read_u8())
        .await
        .context("timed out attaching to Peri")??;
    ensure!(response == ATTACH, "invalid peri-daemon reply");

    terminal::enable_raw_mode()?;
    let _guard = Terminal;
    execute!(io::stdout(), EnterAlternateScreen, EnableFocusChange)?;
    let mut screen = [0; 16384];
    let mut input = [0; MAX_INPUT];
    let mut stdout = io::stdout().lock();
    let mut paste = Paste::default();
    loop {
        tokio::select! {
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            _ = hangup.recv() => break,
            _ = resize.recv() => {
                if let Ok(new) = size() {
                    stream.write_u16(0).await?;
                    new.write(&mut stream).await?;
                }
            }
            n = stream.read(&mut screen) => {
                let n = n?;
                if n == 0 { break; }
                stdout.write_all(&screen[..n])?;
                stdout.flush()?;
            }
            n = tty.async_io(Interest::READABLE, |mut file| file.read(&mut input)) => {
                let n = n?;
                if n == 0 { break; }
                let count = paste.before_detach(&input[..n]);
                if count > 0 {
                    stream.write_u16(count as u16).await?;
                    stream.write_all(&input[..count]).await?;
                }
                if count < n { break; }
            }
        }
    }
    Ok(())
}
