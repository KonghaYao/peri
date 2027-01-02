//! The PTY is private to the worker. No real terminal descriptor, socket
//! or master handle may leak into the ACP host or its tools.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::Stdio;

use nix::fcntl::{fcntl, FcntlArg, FdFlag, OFlag};
use nix::libc;
use nix::pty::{openpty, Winsize};
use nix::unistd::setsid;
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;
use tokio::process::{Child, Command};

use crate::protocol::Size;

pub struct Master(AsyncFd<File>);

fn winsize(size: Size) -> Winsize {
    Winsize {
        ws_row: size.rows.get(),
        ws_col: size.cols.get(),
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

impl Master {
    pub fn spawn(binary: &Path, size: Size) -> io::Result<(Self, Child)> {
        let pair = openpty(Some(&winsize(size)), None)?;
        for fd in [&pair.master, &pair.slave] {
            fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
        }
        fcntl(&pair.master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        let master = AsyncFd::new(File::from(pair.master))?;
        let mut command = Command::new(binary);
        command
            .arg("tui")
            // Status belongs to the outer terminal, which can leave at any time.
            .env("PERI_PROGRAM_STATUS", "off")
            .stdin(Stdio::from(pair.slave.try_clone()?))
            .stdout(Stdio::from(pair.slave.try_clone()?))
            .stderr(Stdio::from(pair.slave))
            .kill_on_drop(true);
        // SAFETY: after stdio remapping fd 0 is the PTY slave. Only the
        // session and controlling terminal are changed between fork and exec.
        unsafe {
            command.pre_exec(|| {
                setsid()?;
                if libc::ioctl(0, libc::TIOCSCTTY, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok((Self(master), command.spawn()?))
    }

    pub fn resize(&self, size: Size) -> io::Result<()> {
        // SAFETY: ioctl reads the initialized winsize for this call only.
        if unsafe { libc::ioctl(self.0.as_raw_fd(), libc::TIOCSWINSZ, &winsize(size)) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub async fn read(&self, data: &mut [u8]) -> io::Result<usize> {
        self.0
            .async_io(Interest::READABLE, |mut file| file.read(data))
            .await
    }

    pub async fn write_all(&self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let n = self
                .0
                .async_io(Interest::WRITABLE, |mut file| file.write(data))
                .await?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            data = &data[n..];
        }
        Ok(())
    }
}
