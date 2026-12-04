//! One caller-owned local sandbox. Reuse the native worker, isolation policy,
//! process-tree shutdown and MCP transport without a hosted registry or daemon.

mod http;
mod options;
mod storage;

use std::ffi::OsString;
use std::fs;
use std::future::Future;
use std::io::Write;
use std::net::Ipv4Addr;
use std::time::Duration;

use serde_json::json;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use self::options::{defaults, Options};
use self::storage::{write_new, Lease};
use crate::doctor::{provider_check, EnvironmentProbe};
use crate::lifecycle::launch::service_runtime;
use crate::lifecycle::provider::{select_provider, selection_from_env};
use crate::lifecycle::worker::{LaunchError, ProcessLauncher, WorkerSpec};
use crate::settings::Settings;
use crate::{ErrorCode, ExpectedToken, SwarmError};

type Result<T> = std::result::Result<T, SwarmError>;

fn invalid(message: impl Into<String>) -> SwarmError {
    SwarmError::new(ErrorCode::InvalidOptions, message)
}

fn conflict(message: impl Into<String>) -> SwarmError {
    SwarmError::new(ErrorCode::Conflict, message)
}

fn io(error: std::io::Error) -> SwarmError {
    SwarmError::new(ErrorCode::StartFailed, error.to_string())
}

fn launch_error(error: LaunchError) -> SwarmError {
    SwarmError::new(error.code().as_error_code(), error.message())
}

fn print_line(line: &str) -> Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .map_err(io)
}

/// Dispatch local commands. The binary supplies the same shutdown signals as
/// the hosted server. Only the ready record is ever written to stdout on run.
pub async fn execute(
    command: &str,
    args: impl IntoIterator<Item = OsString>,
    signal: impl Future<Output = ()>,
) -> Result<()> {
    let mut options = Options::parse(args)?;
    if command == "init" {
        let (path, _) = options.settings_path()?;
        let parent = path
            .parent()
            .ok_or_else(|| invalid("missing settings parent"))?;
        let root = options.root(Some(&parent.join("sandboxes")))?;
        options.finish()?;
        if path.try_exists().map_err(io)? {
            return Err(conflict("settings already exist"));
        }
        crate::config::prepare_sandboxes_root(parent)?;
        let root = crate::config::prepare_sandboxes_root(&root)?;
        let value = defaults(root)?;
        write_new(&path, &format!("{value:#}\n"))?;
        return print_line(&path.display().to_string());
    }
    let mut settings = options.settings()?;
    if command == "delete" {
        let id = options.id(false)?;
        options.finish()?;
        return storage::delete(&settings.sandboxes_root, &id);
    }
    let selection = if options.take("--disabled-srt").is_some() {
        "direct".to_owned()
    } else {
        let name = selection_from_env();
        if name.trim() == "direct" {
            return Err(invalid("direct requires explicit --disabled-srt"));
        }
        name
    };
    let provider = select_provider(std::env::consts::OS, &selection);
    let check = provider_check(&provider, &EnvironmentProbe::system());
    let provider = provider?;
    if command == "doctor" {
        options.take("--local");
        options.finish()?;
        crate::config::inspect_sandboxes_root(&settings.sandboxes_root)?;
        print_line(
            &json!({
                "supported": check.ok,
                "provider": provider.as_str(),
                "providerWarning": provider.resource_quota_warning(),
                "sandboxesRoot": settings.sandboxes_root,
                "error": check.error,
            })
            .to_string(),
        )?;
    }
    if let Some(error) = check.error {
        return Err(SwarmError::new(ErrorCode::UnsupportedEnvironment, error));
    }
    if command == "doctor" {
        return Ok(());
    }
    if command != "run" {
        return Err(invalid("unknown local command"));
    }
    options.profile(&mut settings)?;
    let executable = std::env::current_exe().map_err(io)?;
    let runtime = service_runtime(provider, None, &executable)?;
    let launcher = ProcessLauncher::new(provider, runtime).map_err(launch_error)?;
    run(options, settings, launcher, signal).await
}

async fn shutdown(stdio: bool, signal: impl Future<Output = ()>) {
    if !stdio {
        return signal.await;
    }
    // A blocking Tokio stdin read would keep the runtime alive on SIGTERM.
    // This thread is process-scoped and never owns a worker or lease.
    let (send, eof) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        let _ = send.send(());
    });
    tokio::select! {
        _ = signal => {}
        _ = eof => {}
    }
}

async fn run(
    mut options: Options,
    settings: Settings,
    launcher: ProcessLauncher,
    signal: impl Future<Output = ()>,
) -> Result<()> {
    let id = options.id(true)?;
    let stdio = options.take("--stdio").is_some();
    let port: u16 = options.number("--port")?.unwrap_or(0);
    let calls = options.positive("--bash-calls")?.unwrap_or(10_000);
    let minimum = options.number("--min-free-bytes")?.unwrap_or(1 << 30);
    let external = options.take("--workspace");
    options.finish()?;

    let lease = Lease::acquire(&settings.sandboxes_root, &id)?;
    let workspace = lease.workspace(external.as_deref())?;
    let spec = WorkerSpec {
        sandbox_id: id.clone(),
        run_id: crate::lifecycle::new_run_id(),
        workspace_path: lease.dir.join("workspace"),
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(io)?;
    let host = listener.local_addr().map_err(io)?.to_string();
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let auth = ExpectedToken::new(&token)?;
    let url = format!("http://{host}/mcp");
    // Older interactive runs could leave a persistent `token` file. Never
    // consume or overwrite it. Return the current run's file in the descriptor.
    let token_path = lease.dir.join(format!("{}.token", spec.run_id));
    let ready = if stdio {
        json!({"sandboxId":id, "workspacePath":workspace, "mcpUrl":url, "token":token})
    } else {
        json!({"id":id, "workspacePath":workspace, "mcpUrl":url, "tokenFile":token_path})
    };

    let unit_prefix = settings.unit_prefix.clone();
    let launcher = launcher.with_settings(Some(settings));
    lease.begin(minimum)?;
    let mut stop = std::pin::pin!(shutdown(stdio, signal));
    let cancel = CancellationToken::new();
    let mut starting = std::pin::pin!(launcher.start_local(
        spec,
        workspace,
        unit_prefix.as_deref(),
        cancel.clone()
    ));
    // Never drop a launch future after it has spawned a process. Cancellation
    // interrupts either handshake and asks the launcher to confirm shutdown.
    let (cancelled, started) = tokio::select! {
        biased;
        _ = &mut stop => { cancel.cancel(); (true, starting.await) },
        result = &mut starting => (false, result),
    };
    let launched = match started {
        Ok(launched) => launched,
        Err(error) => {
            let error = launch_error(error);
            if error.code() != ErrorCode::StopIncomplete {
                lease.finish()?;
                if cancelled {
                    return Ok(());
                }
            }
            return Err(error);
        }
    };

    let mut wrote_token = false;
    let outcome = async {
        if cancelled {
            return Ok(());
        }
        let backend = launched
            .worker
            .mcp()
            .ok_or_else(|| invalid("worker did not expose MCP"))?;
        let app = http::app(host, auth, backend.clone(), calls);
        if !stdio {
            write_new(&token_path, &token)?;
            wrote_token = true;
        }
        print_line(&ready.to_string())?;
        tokio::select! {
            _ = &mut stop => Ok(()),
            result = axum::serve(listener, app) => result.map_err(io),
            _ = async {
                while backend.is_available() {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            } => Err(SwarmError::new(ErrorCode::BackendExited, "workspace worker exited")),
        }
    }
    .await;
    let stopped = launched.worker.stop().await;
    let removed = if wrote_token {
        fs::remove_file(token_path)
    } else {
        Ok(())
    };
    stopped.map_err(|error| SwarmError::new(ErrorCode::StopIncomplete, error.message()))?;
    removed.map_err(io)?;
    lease.finish()?;
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn init_keeps_its_default_root_beside_the_settings_file() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("private");
        let path = parent.join("settings.json");
        execute(
            "init",
            [OsString::from("--settings"), path.clone().into_os_string()],
            std::future::pending(),
        )
        .await
        .unwrap();
        let settings = crate::settings::load(&path, true)
            .unwrap()
            .settings
            .unwrap();
        assert_eq!(
            settings.sandboxes_root,
            parent.join("sandboxes").canonicalize().unwrap()
        );
    }
}
