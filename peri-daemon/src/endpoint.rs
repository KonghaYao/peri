//! Only the owner publishes its ephemeral loopback address. Authenticate
//! both peers before exchanging terminal data, even after port reuse.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::Ipv4Addr;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use hmac::{Hmac, KeyInit, Mac};
use nix::libc;
use nix::unistd::geteuid;
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use uuid::Uuid;

use crate::Daemon;

pub(super) type Key = [u8; 16];

fn tag(key: Key, role: &[u8], client: &[u8], server: &[u8]) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).expect("HMAC accepts 16-byte keys");
    mac.update(role);
    mac.update(client);
    mac.update(server);
    mac
}

pub(super) async fn authenticate(stream: &mut TcpStream, key: Key, server: bool) -> Result<()> {
    stream.set_nodelay(true)?;
    let nonce = Uuid::new_v4().into_bytes();
    let mut other = [0; 16];
    stream.write_all(&nonce).await?;
    stream.read_exact(&mut other).await?;
    let (a, b) = if server {
        (other, nonce)
    } else {
        (nonce, other)
    };
    let client_tag = tag(key, b"client", &a, &b);
    let server_tag = tag(key, b"worker", &a, &b);
    let (send, check) = if server {
        (server_tag, client_tag)
    } else {
        (client_tag, server_tag)
    };
    stream.write_all(&send.finalize().into_bytes()).await?;
    let mut proof = [0; 32];
    stream.read_exact(&mut proof).await?;
    ensure!(
        check.verify_slice(&proof).is_ok(),
        "peri-daemon identity mismatch"
    );
    Ok(())
}

pub(super) fn publish(path: &Path, port: u16, key: Key) -> Result<()> {
    let staging = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&staging)?;
    file.write_all(&port.to_be_bytes())?;
    file.write_all(&key)?;
    fs::rename(staging, path)?;
    Ok(())
}

impl Daemon {
    pub(super) fn record(&self) -> std::path::PathBuf {
        self.directory.join("endpoint.v1")
    }

    pub(super) async fn connect(&self) -> Result<TcpStream> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.record())?;
        let info = file.metadata()?;
        ensure!(
            info.is_file() && info.uid() == geteuid().as_raw() && info.mode() & 0o077 == 0,
            "unsafe peri-daemon endpoint file"
        );
        let mut bytes = [0; 18];
        std::io::Read::read_exact(&mut &file, &mut bytes)?;
        let port = u16::from_be_bytes([bytes[0], bytes[1]]);
        let key = bytes[2..].try_into().expect("fixed-size key");
        timeout(Duration::from_secs(2), async {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
            authenticate(&mut stream, key, false).await?;
            Ok(stream)
        })
        .await
        .context("peri-daemon handshake timed out")?
    }
}
