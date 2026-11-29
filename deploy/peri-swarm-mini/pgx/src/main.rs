//! Minimal embedded PostgreSQL runner for `peri-swarm-mini`.
//!
//! Upstream `pgx` (0.3.0) also installs the `pg_search` extension on every
//! start. Its release has no Linux/arm64 build, so the single-binary CLI is
//! unusable on Apple Silicon containers. This runner keeps the same shape —
//! one binary with the PostgreSQL installation archive embedded at build
//! time — and only provides what the mini deployment needs: start the
//! server, create the two databases, and shut it down on SIGTERM.
//!
//! The server listens on loopback only. Credentials are read from (or
//! generated into) a `0600` password file that lives next to the data
//! directory, and are never written to the log.

use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use postgresql_embedded::{PostgreSQL, Settings};

#[derive(Debug, Parser)]
#[command(name = "pgx", version, about, disable_help_subcommand = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Start an embedded PostgreSQL server and keep it in the foreground.
    Start(StartArgs),
}

/// Start an embedded PostgreSQL server and keep it in the foreground.
///
/// The binary embeds a PostgreSQL 17 installation archive. The first start
/// extracts it into `--installation-dir`; later starts reuse the extracted
/// tree and the existing data directory.
#[derive(Debug, Args)]
struct StartArgs {
    /// Directory that stores the PostgreSQL cluster.
    #[arg(long)]
    data_dir: PathBuf,

    /// Directory that stores the extracted PostgreSQL installation.
    #[arg(long)]
    installation_dir: PathBuf,

    /// File that stores the superuser password (created when missing).
    #[arg(long)]
    password_file: PathBuf,

    /// TCP port for the server.
    #[arg(long, default_value_t = 5432)]
    port: u16,

    /// TCP host used in connection URLs.
    #[arg(long, default_value = "127.0.0.1")]
    host: String,

    /// Database to create when missing; repeat for multiple databases.
    #[arg(long = "database", value_name = "NAME")]
    databases: Vec<String>,

    /// File to create after the server and databases are ready.
    #[arg(long)]
    ready_file: Option<PathBuf>,

    /// Seconds to wait for individual PostgreSQL commands.
    #[arg(long, default_value_t = 120)]
    timeout_seconds: u64,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let Cli {
        command: Command::Start(args),
    } = Cli::parse();

    let settings = build_settings(&args)?;
    let password_file = settings.password_file.clone();
    let data_dir = settings.data_dir.clone();

    let mut postgres = PostgreSQL::new(settings);

    eprintln!("pgx: installing/extracting PostgreSQL");
    postgres
        .setup()
        .await
        .context("setup embedded PostgreSQL")?;

    eprintln!("pgx: starting PostgreSQL on {}:{}", args.host, args.port);
    postgres
        .start()
        .await
        .context("start embedded PostgreSQL")?;

    for database in &args.databases {
        let exists = postgres
            .database_exists(database)
            .await
            .with_context(|| format!("check database {database}"))?;
        if !exists {
            postgres
                .create_database(database)
                .await
                .with_context(|| format!("create database {database}"))?;
        }
    }

    if let Some(ready_file) = &args.ready_file {
        write_atomic(ready_file, b"ready\n")?;
    }

    // Only the host/port are logged; the password stays in the 0600 file.
    println!(
        "pgx: PostgreSQL ready on postgresql://postgres@{}:{}/postgres",
        args.host, args.port
    );
    println!("pgx: password file {}.", password_file.display());
    println!("pgx: data directory {}.", data_dir.display());
    let _ = std::io::stdout().flush();

    // `PostgreSQL::status()` only checks that postmaster.pid exists, and a
    // crashed server can leave a stale pid file behind. Track the pid itself so
    // the entrypoint notices an unexpected exit and stops the stack.
    let mut monitor = tokio::time::interval(Duration::from_secs(2));
    // Poll one shutdown future for the whole loop. Recreating it after a
    // monitor tick would rebuild the signal receivers and could drop a
    // signal that arrived in the same poll.
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            _ = monitor.tick() => {
                if !postgres_running(&data_dir) {
                    // The server is already gone. `PostgreSQL`'s drop would
                    // run `pg_ctl stop --wait`, which waits forever for a dead
                    // postmaster that only we could reap. Drop the stale pid
                    // file so it sees a stopped server and the error returns.
                    let _ = fs::remove_file(data_dir.join("postmaster.pid"));
                    bail!("PostgreSQL stopped unexpectedly");
                }
            }
        }
    }
    eprintln!("pgx: stopping PostgreSQL");
    postgres.stop().await.context("stop embedded PostgreSQL")?;
    Ok(())
}

fn build_settings(args: &StartArgs) -> Result<Settings> {
    let password = load_or_create_password(&args.password_file, &args.data_dir)?;
    let mut settings = Settings::new();
    let default_data_dir = settings.data_dir.clone();
    let default_password_file = settings.password_file.clone();
    settings.data_dir = args.data_dir.clone();
    settings.installation_dir = args.installation_dir.clone();
    settings.password_file = args.password_file.clone();
    settings.password = password;
    settings.host = args.host.clone();
    settings.port = args.port;
    settings.temporary = false;
    settings.timeout = Some(Duration::from_secs(args.timeout_seconds));
    // postgresql_embedded starts the server with `-F` (fsync off). The mini
    // deployment keeps its cluster on a persistent volume, so restore the
    // durable default; the later `-c` option wins over `-F`.
    settings
        .configuration
        .insert("fsync".to_string(), "on".to_string());

    // Settings::new() allocates a throwaway temp data dir and password file.
    // They are never used after the overrides above; do not leak them.
    let _ = fs::remove_dir_all(&default_data_dir);
    let _ = fs::remove_file(&default_password_file);
    Ok(settings)
}

fn load_or_create_password(password_file: &Path, data_dir: &Path) -> Result<String> {
    if let Ok(raw) = fs::read_to_string(password_file) {
        let password = raw.trim_end_matches(['\r', '\n']).to_string();
        if password.is_empty() {
            bail!("password file {} is empty", password_file.display());
        }
        return Ok(password);
    }

    if data_dir.join("PG_VERSION").exists() {
        bail!(
            "{} is an initialized PostgreSQL cluster but {} is missing; \
             restore the password file instead of generating a new one",
            data_dir.display(),
            password_file.display()
        );
    }

    if let Some(parent) = password_file.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let password = random_hex(32)?;
    // Publish a complete file under a private temporary name. A failed or
    // interrupted write must not leave an empty password file behind: the next
    // start would reject it even though no cluster was initialized.
    let tmp = password_file.with_extension(format!("tmp.{}", std::process::id()));
    let write = (|| -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("create password file {}", tmp.display()))?;
        file.write_all(password.as_bytes())
            .with_context(|| format!("write password file {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("sync password file {}", tmp.display()))?;
        Ok(())
    })();
    if let Err(error) = write {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    if let Err(error) = fs::rename(&tmp, password_file) {
        let _ = fs::remove_file(&tmp);
        return Err(error)
            .with_context(|| format!("publish password file {}", password_file.display()));
    }
    // The rename itself is only durable once the directory entry is flushed.
    // Directory fsync is not supported on every filesystem, so a failure here
    // is reported but must not keep an otherwise ready server from starting.
    let parent = password_file
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if let Err(error) = fs::File::open(parent).and_then(|dir| dir.sync_all()) {
        eprintln!(
            "pgx: warning: cannot sync password directory {}: {error}",
            parent.display()
        );
    }
    Ok(password)
}

fn random_hex(bytes: usize) -> Result<String> {
    let mut raw = vec![0u8; bytes];
    use std::io::Read;
    fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut raw))
        .context("read /dev/urandom")?;
    let mut out = String::with_capacity(bytes * 2);
    for byte in raw {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    Ok(out)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, bytes).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("rename {} to {}", tmp.display(), path.display()))?;
    Ok(())
}

/// Check the pid from `postmaster.pid` against `/proc`; a stale pid file left
/// by a crashed server must not look like a live server. A killed postgres can
/// linger as a zombie until it is reaped, so a zombie state counts as stopped.
fn postgres_running(data_dir: &Path) -> bool {
    let Ok(contents) = fs::read_to_string(data_dir.join("postmaster.pid")) else {
        return false;
    };
    let Some(pid) = contents
        .lines()
        .next()
        .and_then(|line| line.trim().parse::<u32>().ok())
    else {
        return false;
    };
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    stat.rsplit_once(") ")
        .and_then(|(_, rest)| rest.chars().next())
        .is_some_and(|state| state != 'Z')
}

#[cfg(unix)]
async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let mut terminate = signal(SignalKind::terminate()).expect("install SIGTERM handler");
    let mut interrupt = signal(SignalKind::interrupt()).expect("install SIGINT handler");
    tokio::select! {
        _ = terminate.recv() => {},
        _ = interrupt.recv() => {},
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
