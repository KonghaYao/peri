//! Operations compiled on the host for a pinned execution target.
//! Paths are POSIX strings, including when the Peri host runs on Windows.
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use peri_acp_types::workspace_execution::{
    BashRequest, ExecOutput, WorkspaceLease, WorkspaceRuntime, WorkspaceSlot,
};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub fn acquire(slot: Option<&WorkspaceSlot>) -> Result<Option<WorkspaceLease>> {
    slot.map(WorkspaceSlot::try_acquire).transpose()
}

/// Intended for execution requests, not a UI indication of which slot is active.
pub fn remote(lease: &Option<WorkspaceLease>) -> Option<&WorkspaceLease> {
    lease.as_ref().filter(|view| view.transport.is_some())
}

pub fn literal(s: &str) -> Result<String> {
    ensure!(!s.contains('\0'), "NUL is not a shell argument");
    Ok(format!("'{}'", s.replace('\'', "'\\''")))
}

/// Refuse traversal and symlink components even on an upload or an @mention.
/// A workspace root is a location, not an OS sandbox against hostile writers.
pub fn absolute_path(view: &WorkspaceRuntime, path: &str) -> Result<String> {
    ensure!(
        !path.is_empty() && path.len() <= 4096 && !path.chars().any(char::is_control),
        "invalid workspace path"
    );
    let abs = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("{}/{}", view.cwd.trim_end_matches('/'), path)
    };
    let root = view.root.trim_end_matches('/');
    let suffix = abs.strip_prefix(root).context("path outside workspace")?;
    ensure!(
        suffix.is_empty() || suffix.starts_with('/'),
        "path outside workspace"
    );
    let mut path = root.to_owned();
    for part in suffix.split('/').filter(|s| !s.is_empty() && *s != ".") {
        ensure!(part != "..", "parent traversal refused");
        path.push('/');
        path.push_str(part);
    }
    Ok(if path.is_empty() { "/".into() } else { path })
}

pub fn checked_path(view: &WorkspaceRuntime, path: &str) -> Result<String> {
    let abs = absolute_path(view, path)?;
    let root = view.root.trim_end_matches('/');
    let mut check = format!("p={}\n", literal(root)?);
    for part in abs[root.len()..].split('/').filter(|s| !s.is_empty()) {
        check.push_str(&format!(
            "p=\"$p\"/{}\n[[ ! -L \"$p\" ]] || exit 72\n",
            literal(part)?
        ));
    }
    check.push_str("if [[ -z $p ]]; then p=/; fi\n");
    Ok(check)
}

pub async fn run(
    view: &WorkspaceRuntime,
    script: String,
    cancel: CancellationToken,
    limit: usize,
) -> Result<ExecOutput> {
    let token = cancel.child_token();
    let _on_drop = token.clone().drop_guard();
    view.collect(
        BashRequest {
            script: format!("set -eo pipefail\n{script}"),
            cwd: None,
            timeout: Some(Duration::from_secs(30)),
        },
        token,
        limit,
    )
    .await
}

pub fn decode(bytes: &[u8], limit: usize) -> Result<Vec<u8>> {
    let encoded: Vec<_> = bytes
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    let data = STANDARD.decode(encoded)?;
    ensure!(data.len() <= limit, "workspace file exceeds size limit");
    Ok(data)
}

pub async fn read(
    view: &WorkspaceRuntime,
    path: &str,
    max: usize,
    cancel: CancellationToken,
) -> Result<Option<Vec<u8>>> {
    let script = format!(
        "{}\nif [[ ! -e \"$p\" ]]; then exit 44; fi\n\
         [[ -f \"$p\" ]] || exit 45\nhead -c {} < \"$p\" | base64",
        checked_path(view, path)?,
        max + 1
    );
    let out = run(view, script, cancel, max * 2 + 1024).await?;
    match out.exit_code {
        44 => Ok(None),
        0 => Ok(Some(decode(&out.stdout, max)?)),
        status => {
            bail!("workspace read failed ({status}). Check file, permissions, head and base64")
        }
    }
}

/// A dropped future cannot prove termination of a write or a command.
pub struct ExecutionGuard(Option<WorkspaceLease>);
impl ExecutionGuard {
    pub fn new(lease: &WorkspaceLease) -> Self {
        Self(Some(lease.clone()))
    }
    pub fn finished(&mut self) {
        self.0.take();
    }
}
impl Drop for ExecutionGuard {
    fn drop(&mut self) {
        if let Some(lease) = &self.0 {
            lease.mark_uncertain();
        }
    }
}

pub async fn read_text(view: &WorkspaceRuntime, path: &str, limit: usize) -> Result<String> {
    let bytes = read(view, path, limit, CancellationToken::new())
        .await?
        .context("workspace file missing")?;
    Ok(String::from_utf8(bytes)?)
}

/// Use a private file in the selected cwd. Do not leak host temp paths in a
/// target that cannot resolve them. The payload is data, never shell source.
pub async fn persist(view: &WorkspaceLease, content: &str) -> Result<String> {
    ensure!(
        content.len() <= 4 * 1024 * 1024,
        "workspace output exceeds 4 MiB"
    );
    let script = format!(
        r#"umask 077
tmp=$(mktemp .peri-output.XXXXXXXX)
trap 'rm -f -- "$tmp"' EXIT
printf '%s' '{}' | base64 -d > "$tmp"
[[ $(wc -c < "$tmp") -eq {} ]]
trap - EXIT
printf '%s' "$tmp""#,
        STANDARD.encode(content),
        content.len()
    );
    let mut guard = ExecutionGuard::new(view);
    let out = run(view, script, CancellationToken::new(), 4096).await?;
    guard.finished();
    ensure!(out.exit_code == 0, "workspace output persistence failed");
    let file = String::from_utf8(out.stdout)?;
    ensure!(
        file.starts_with(".peri-output.") && !file.contains('/'),
        "invalid output name"
    );
    Ok(format!("{}/{}", view.cwd.trim_end_matches('/'), file))
}
