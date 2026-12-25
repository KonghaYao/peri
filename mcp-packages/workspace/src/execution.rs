//! Explicit refresh of the project-dependent contribution. No ambient cwd or
//! host settings are consulted by a remote execution.
use crate::resources::instructions::{scan_verified, LOCAL_FILE, MAIN_CANDIDATES};
use crate::WorkspaceResourcesInput;
use anyhow::{ensure, Context, Result};
use peri_acp_types::{
    workspace_execution::WorkspaceRuntime, workspace_resources::ProjectInstructionSnapshot,
};
use peri_mcp_common::workspace::{decode, run};
use tokio_util::sync::CancellationToken;

pub async fn local_instructions(
    cwd: &str,
    input: &WorkspaceResourcesInput,
) -> Result<ProjectInstructionSnapshot> {
    let cwd = std::path::PathBuf::from(cwd);
    let input = input.clone();
    tokio::task::spawn_blocking(move || {
        let bundle = scan_verified(
            &cwd,
            &cwd.canonicalize()?,
            &input.budget,
            &input.instruction_excludes,
        )?;
        Ok(ProjectInstructionSnapshot {
            main: bundle.main.map(|d| d.text),
            local: bundle.local.map(|d| d.text),
        })
    })
    .await?
}

pub async fn remote_instructions(view: &WorkspaceRuntime) -> Result<ProjectInstructionSnapshot> {
    remote_instructions_with_policy(view, &WorkspaceResourcesInput::new()).await
}

pub async fn remote_instructions_with_policy(
    view: &WorkspaceRuntime,
    input: &WorkspaceResourcesInput,
) -> Result<ProjectInstructionSnapshot> {
    let budget = &input.budget;
    let limit = budget.max_file_bytes.min(1024 * 1024) as usize;
    let names = MAIN_CANDIDATES
        .iter()
        .copied()
        .filter(|name| {
            let path = format!("{}/{}", view.cwd.trim_end_matches('/'), name);
            !crate::resources::instructions::is_excluded(
                std::path::Path::new(&path),
                &input.instruction_excludes,
            )
        })
        .collect::<Vec<_>>();

    // Base64 keeps newlines, empty documents and framing independent of SSE.
    // A present but unreadable file is an error, never a successful deletion.
    let script = format!(
        r#"doc() {{
    for f in "$@"; do
        if [[ $f == */* ]]; then
            [[ ! -L .claude && ( ! -d .claude || -x .claude ) ]] || exit 72
        fi
        [[ ! -L $f ]] || exit 72
        [[ -e $f ]] || continue
        [[ -f $f && -r $f ]] || exit 73
        printf '%s:' "$f"
        head -c {} < "$f" | base64 | tr -d '\r\n'
        break
    done
    printf '\n'
}}
doc {}
doc {}"#,
        limit + 1,
        names.join(" "),
        LOCAL_FILE,
    );
    let result = run(view, script, CancellationToken::new(), limit * 4 + 512).await?;
    ensure!(
        result.exit_code == 0,
        "workspace instruction read failed ({})",
        result.exit_code
    );
    let mut parts = result.stdout.split(|byte| *byte == b'\n');
    let mut document = || -> Result<(String, Option<String>)> {
        let frame = std::str::from_utf8(
            parts
                .next()
                .context("missing workspace instruction frame")?,
        )?;
        if frame.is_empty() {
            return Ok((String::new(), None));
        }
        let (label, encoded) = frame
            .split_once(':')
            .context("invalid workspace instruction frame")?;
        let text = String::from_utf8(decode(encoded.as_bytes(), limit)?)?;
        Ok((label.to_owned(), (!text.trim().is_empty()).then_some(text)))
    };
    let (selected, main) = document()?;
    let (overlay, local) = document()?;
    ensure!(
        (selected.is_empty() || names.contains(&selected.as_str()))
            && (overlay.is_empty() || overlay == LOCAL_FILE),
        "invalid instruction document name"
    );
    ensure!(
        parts.next() == Some(&[][..]) && parts.next().is_none(),
        "invalid workspace instructions response"
    );
    use crate::resources::instructions::{bound_final_text, IMPORT_DEPTH};
    let main = match main {
        Some(text) if selected == "CLAUDE.md" => {
            let path = peri_mcp_common::workspace::absolute_path(view, &selected)?;
            let mut state = Imports {
                budget,
                seen: std::collections::HashSet::from([path]),
                remaining: budget
                    .max_instruction_total_bytes
                    .saturating_sub(text.len() as u64),
                attempts: 0,
            };
            let text = resolve_imports(view, &text, &view.cwd, IMPORT_DEPTH, &mut state).await?;
            Some(bound_final_text(text, budget))
        }
        other => other.map(|text| bound_final_text(text, budget)),
    };
    Ok(ProjectInstructionSnapshot {
        main,
        local: local.map(|text| bound_final_text(text, budget)),
    })
}

struct Imports<'a> {
    budget: &'a crate::ResourceBudget,
    seen: std::collections::HashSet<String>,
    remaining: u64,
    attempts: usize,
}

/// The target is allowed to resolve imports only beneath the selected cwd.
/// Count failed lookups too, to bound the number of remote executions.
async fn resolve_imports(
    view: &WorkspaceRuntime,
    text: &str,
    base: &str,
    depth: u32,
    state: &mut Imports<'_>,
) -> Result<String> {
    use peri_mcp_common::workspace as target;
    const PREFIX: &str = "<!-- @import ";
    const END: &str = " -->";
    if depth == 0 {
        return Ok(text.to_owned());
    }
    let mut output = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(PREFIX) {
        output.push_str(before);
        let Some((name, next)) = after.split_once(END) else {
            output.push_str(PREFIX);
            output.push_str(after);
            return Ok(output);
        };
        rest = next;
        let raw = name.trim();
        let candidate = if raw.starts_with('/') {
            raw.to_owned()
        } else {
            format!("{}/{raw}", base.trim_end_matches('/'))
        };
        let path = target::absolute_path(view, &candidate)
            .ok()
            .filter(|p| p.starts_with(&format!("{}/", view.cwd.trim_end_matches('/'))));
        if let Some(path) = path.filter(|p| {
            state.remaining > 0
                && state.attempts < state.budget.max_imports
                && !state.seen.contains(p)
        }) {
            state.attempts += 1;
            let limit = state
                .budget
                .max_file_bytes
                .min(state.remaining)
                .min(1024 * 1024) as usize;
            if let Some(bytes) = target::read(view, &path, limit, CancellationToken::new()).await? {
                state.remaining -= bytes.len() as u64;
                let imported = String::from_utf8(bytes)?;
                state.seen.insert(path.clone());
                let (parent, _) = path.rsplit_once('/').context("invalid import path")?;
                output.push_str(
                    &Box::pin(resolve_imports(view, &imported, parent, depth - 1, state)).await?,
                );
                continue;
            }
        }
        output.push_str(PREFIX);
        output.push_str(name);
        output.push_str(END);
    }
    output.push_str(rest);
    Ok(output)
}

/// Cooperating writers lock the parent directory. The comparison and rename
/// share the lock. Rewind uses this same check against its validated image.
pub(crate) async fn replace_if_unchanged(
    view: &peri_acp_types::workspace_execution::WorkspaceLease,
    path: &str,
    pre: Option<&[u8]>,
    post: Option<&[u8]>,
    cancel: CancellationToken,
) -> Result<()> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use peri_mcp_common::workspace as target;
    let verify = if let Some(current) = pre {
        format!(
            r#"[[ -f "$p" && ! -L "$p" ]] || exit 49
printf '%s' '{}' | base64 -d | cmp -s - "$p" || exit 49"#,
            STANDARD.encode(current)
        )
    } else {
        r#"[[ ! -e "$p" && ! -L "$p" ]] || exit 49"#.into()
    };
    let action = if let Some(post) = post {
        let mode = if pre.is_some() {
            r#"chmod --reference="$p" -- "$tmp""#
        } else {
            ""
        };
        format!(
            r#"umask 077
tmp=$(mktemp "$dir/.peri-edit.XXXXXXXX")
trap 'rm -f -- "$tmp"' EXIT
printf '%s' '{}' | base64 -d > "$tmp"
[[ $(wc -c < "$tmp") -eq {} ]]
{verify}
{mode}
mv -fT -- "$tmp" "$p"
trap - EXIT"#,
            STANDARD.encode(post),
            post.len()
        )
    } else {
        ensure!(pre.is_some(), "no prior file to remove");
        format!("{verify}\nrm -- \"$p\"")
    };
    let script = format!(
        r#"{}
dir=$(dirname -- "$p")
exec 9< "$dir"
flock -w 3 -x 9
{action}"#,
        target::checked_path(view, path)?,
    );
    let mut guard = target::ExecutionGuard::new(view);
    let out = target::run(view, script, cancel, 4096).await?;
    guard.finished();
    ensure!(
        out.exit_code != 49,
        "workspace file changed, re-read it before writing"
    );
    ensure!(
        out.exit_code == 0,
        "remote write failed ({}), check permissions and target utilities",
        out.exit_code
    );
    Ok(())
}
