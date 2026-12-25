//! OpenSSH transport. An alias resolves to data, never to a command line.
//! Production does not evaluate Match exec, ProxyCommand or RemoteCommand.
use super::{guarded, ExecEvent, ExecutionTarget, Sender};
use anyhow::{bail, ensure, Context, Result};
use peri_process::ProcessTree;
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tempfile::TempPath;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};
use tokio_util::sync::CancellationToken;

const OPTIONS: &[&str] = &[
    "BatchMode=yes",
    "PreferredAuthentications=publickey",
    "PasswordAuthentication=no",
    "KbdInteractiveAuthentication=no",
    "PubkeyAuthentication=yes",
    "StrictHostKeyChecking=yes",
    "UpdateHostKeys=no",
    "GlobalKnownHostsFile=none",
    "ClearAllForwardings=yes",
    "ForwardAgent=no",
    "ForwardX11=no",
    "PermitLocalCommand=no",
    "ControlMaster=no",
    "ControlPath=none",
    "ConnectionAttempts=1",
    "ConnectTimeout=8",
];

#[derive(Default)]
struct Profile {
    hostname: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    identity_file: Option<String>,
    known_hosts: Option<String>,
    identities_only: bool,
}

pub(super) struct Ssh {
    pub(super) identity: String,
    destination: String,
    port: u16,
    key: Option<PathBuf>,
    identities_only: bool,
    // Immutable trust material. A later edit of known_hosts must not silently
    // authorize a new host for an already-confirmed runtime.
    known: TempPath,
    #[cfg(test)]
    pub(super) test_wire: Option<String>,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

fn valid_host(host: &str) -> bool {
    valid_name(host) || host.parse::<std::net::Ipv6Addr>().is_ok()
}

fn one_arg(value: &str) -> Result<&str> {
    let value = if let Some(q) = value.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        q
    } else {
        ensure!(
            !value.chars().any(char::is_whitespace),
            "multi-value SSH option not supported"
        );
        value
    };
    ensure!(
        !value.is_empty()
            && !value.contains(['"', '%', '$'])
            && !value.chars().any(char::is_control),
        "unsupported SSH configuration expansion"
    );
    Ok(value)
}

impl Profile {
    // Accept direct Host stanzas (including the ones emitted by herdr-compose).
    // Reject ambiguous routing, even in a probe: ssh -G on arbitrary config can
    // execute a local command while merely resolving Match expressions.
    fn parse(config: &str, alias: &str) -> Result<Self> {
        let mut profile = Self::default();
        let mut selected = true;
        for raw in config.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (name, rest) = line
                .split_once([' ', '\t', '='])
                .context("invalid SSH configuration line")?;
            let key = name.to_ascii_lowercase();
            let value = rest.trim_start().trim_start_matches('=').trim_start();
            match key.as_str() {
                "host" => {
                    selected = false;
                    for pattern in value.split_whitespace().take_while(|s| !s.starts_with('#')) {
                        ensure!(
                            pattern == "*" || valid_host(pattern),
                            "workspace SSH needs simple Host names"
                        );
                        selected |= pattern == "*" || pattern.eq_ignore_ascii_case(alias);
                    }
                }
                "match" => bail!("workspace SSH does not accept Match blocks"),
                _ if !selected => {}
                "include"
                | "proxyjump"
                | "proxycommand"
                | "remotecommand"
                | "localcommand"
                | "hostkeyalias"
                | "canonicalizehostname"
                | "knownhostscommand"
                | "certificatefile"
                | "identityagent" => {
                    bail!("unsupported workspace SSH option: {key}");
                }
                "hostname" if profile.hostname.is_none() => {
                    profile.hostname = Some(one_arg(value)?.into())
                }
                "user" if profile.user.is_none() => profile.user = Some(one_arg(value)?.into()),
                "port" if profile.port.is_none() => {
                    let port = one_arg(value)?.parse::<u16>().context("invalid SSH port")?;
                    ensure!(port != 0, "invalid SSH port");
                    profile.port = Some(port);
                }
                "identityfile" => {
                    ensure!(
                        profile.identity_file.is_none(),
                        "multiple SSH identity files not supported"
                    );
                    profile.identity_file = Some(one_arg(value)?.into());
                }
                "userknownhostsfile" if profile.known_hosts.is_none() => {
                    profile.known_hosts = Some(one_arg(value)?.into())
                }
                "identitiesonly" => {
                    profile.identities_only |= one_arg(value)?.eq_ignore_ascii_case("yes")
                }
                // Ignore unrelated settings. The child uses -F none and an
                // explicit allowlist, so ignored values cannot reach OpenSSH.
                _ => {}
            }
        }
        Ok(profile)
    }
}

fn resolve_file(home: &Path, name: &str) -> Result<PathBuf> {
    let path = match name.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(name),
    };
    ensure!(
        path.is_absolute(),
        "SSH file path must be absolute or start with ~/"
    );
    Ok(path)
}

fn read_file(path: &Path) -> Result<Vec<u8>> {
    let meta = std::fs::metadata(path)?;
    ensure!(
        meta.is_file() && meta.len() <= 8 * 1024 * 1024,
        "unexpected SSH file type or size"
    );
    Ok(std::fs::read(path)?)
}

impl Ssh {
    pub(super) async fn resolve(target: &ExecutionTarget) -> Result<Self> {
        let host = target.host.clone().context("SSH target requires host")?;
        let home = dirs::home_dir().context("cannot resolve user SSH directory")?;
        Self::resolve_in(host, home).await
    }

    pub(super) async fn resolve_in(host: String, home: PathBuf) -> Result<Self> {
        let (user, alias) = match host.split_once('@') {
            Some((user, alias)) => (Some(user.to_owned()), alias),
            None => (None, host.as_str()),
        };
        ensure!(valid_host(alias), "invalid SSH host or alias");
        let config_path = home.join(".ssh/config");
        let alias = alias.to_owned();
        let profile = tokio::task::spawn_blocking(move || {
            let bytes = match read_file(&config_path) {
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
                {
                    Vec::new()
                }
                result => result.context("read SSH profile")?,
            };
            Profile::parse(std::str::from_utf8(&bytes)?, &alias).map(|profile| (profile, alias))
        })
        .await??;
        let (profile, alias) = profile;
        let hostname = profile.hostname.unwrap_or(alias);
        ensure!(valid_host(&hostname), "invalid SSH HostName");
        let user = match user.or(profile.user) {
            Some(user) => user,
            None => {
                let mut cmd = Command::new("ssh");
                cmd.args(["-G", "-F", "none", "--", &hostname])
                    .stdin(Stdio::null());
                let output = peri_process::run_output(cmd)
                    .await
                    .context("resolve default SSH user")?;
                ensure!(
                    output.status.success(),
                    "failed to resolve default SSH user"
                );
                std::str::from_utf8(&output.stdout)?
                    .lines()
                    .find_map(|s| s.strip_prefix("user "))
                    .context("missing SSH user")?
                    .into()
            }
        };
        ensure!(valid_name(&user), "invalid SSH user");
        let destination = format!("{user}@{hostname}");
        let port = profile.port.unwrap_or(22);
        let key = profile
            .identity_file
            .map(|f| resolve_file(&home, &f))
            .transpose()?;
        let trust = resolve_file(
            &home,
            profile
                .known_hosts
                .as_deref()
                .unwrap_or("~/.ssh/known_hosts"),
        )?;
        let (known, trust_hash) = tokio::task::spawn_blocking(move || -> Result<_> {
            let bytes =
                read_file(&trust).context("read SSH known_hosts; register this machine first")?;
            ensure!(!bytes.is_empty(), "empty SSH known_hosts");
            let mut copy = tempfile::NamedTempFile::new()?;
            copy.write_all(&bytes)?;
            Ok((copy.into_temp_path(), Sha256::digest(&bytes)))
        })
        .await??;
        let mut hash = Sha256::new();
        hash.update(format!(
            "ssh-v1\0{destination}\0{port}\0{key:?}\0{}\0",
            profile.identities_only
        ));
        hash.update(trust_hash);
        Ok(Self {
            identity: super::identity("ssh", &hash.finalize()),
            destination,
            port,
            key,
            known,
            identities_only: profile.identities_only,
            #[cfg(test)]
            test_wire: None,
        })
    }

    fn command(&self) -> Result<Command> {
        let mut command = Command::new("ssh");
        command
            .env("SSH_ASKPASS_REQUIRE", "never")
            .env("LC_ALL", "C")
            .args(["-F", "none", "-T", "-p"])
            .arg(self.port.to_string());
        for option in OPTIONS {
            command.args(["-o", option]);
        }
        let known = self.known.to_str().context("non-UTF-8 SSH trust path")?;
        ensure!(
            !known.contains(['"', '%', '$', '\r', '\n']),
            "unsupported SSH trust path"
        );
        command
            .arg("-o")
            .arg(format!("UserKnownHostsFile=\"{known}\""));
        if let Some(key) = &self.key {
            command.arg("-i").arg(key);
        }
        if self.identities_only {
            command.args(["-o", "IdentitiesOnly=yes"]);
        }
        #[cfg(test)]
        if let Some(wire) = &self.test_wire {
            command.args(["-o", "IdentityAgent=none", "-o", wire]);
        }
        command
            .args(["--", &self.destination, "bash --noprofile --norc -p -s"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Ok(command)
    }

    pub(super) async fn execute(
        &self,
        script: String,
        tx: &Sender,
        timeout: Option<Duration>,
        cancel: CancellationToken,
    ) -> Result<i32> {
        ensure!(
            !cancel.is_cancelled() && !tx.is_closed(),
            "SSH command cancelled before launch"
        );
        let mut command = self.command()?;
        let mut tree = ProcessTree::try_new()?;
        tree.prepare(&mut command);
        let mut child = command.spawn().context("launch OpenSSH")?;
        if let Err(e) = tree.attach(&child) {
            tree.terminate();
            let _ = child.kill().await;
            return Err(e.into());
        }
        let exchange = async {
            let mut stdin = child.stdin.take().context("missing SSH stdin")?;
            let stdout = child.stdout.take().context("missing SSH stdout")?;
            let stderr = child.stderr.take().context("missing SSH stderr")?;
            let write = async move {
                stdin.write_all(script.as_bytes()).await?;
                stdin.shutdown().await
            };
            let ((), (), (), status) = tokio::try_join!(
                write,
                drain(stdout, tx, ExecEvent::Stdout),
                drain(stderr, tx, ExecEvent::Stderr),
                child.wait()
            )
            .context("SSH exchange interrupted; remote exit unknown")?;
            let code = status
                .code()
                .context("SSH interrupted; remote exit unknown")?;
            ensure!(
                code != 255,
                "SSH connection or execution failed (255); remote exit unknown"
            );
            Ok(code)
        };
        let result = guarded(exchange, tx, timeout, cancel).await;
        // This is the local ssh client's process tree only. Termination here
        // cannot establish that a disconnected remote command was stopped.
        tree.terminate();
        let cleanup = async {
            child.wait().await?;
            tree.wait_for_exit().await;
            Ok::<_, std::io::Error>(())
        };
        peri_time::timeout(Duration::from_secs(3), cleanup)
            .await
            .context("SSH client cleanup unconfirmed")??;
        result
    }
}

async fn drain(
    mut pipe: impl AsyncRead + Unpin,
    tx: &Sender,
    event: fn(Vec<u8>) -> ExecEvent,
) -> std::io::Result<()> {
    let mut buffer = vec![0; 16 * 1024];
    loop {
        let n = pipe.read(&mut buffer).await?;
        if n == 0 {
            return Ok(());
        }
        tx.send(Ok(event(buffer[..n].to_vec())))
            .await
            .map_err(|_| std::io::ErrorKind::BrokenPipe)?;
    }
}
