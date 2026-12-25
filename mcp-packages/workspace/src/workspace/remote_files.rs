use super::{target, WorkspaceLease};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

fn field<'a>(input: &'a Value, name: &str) -> Result<&'a str> {
    input[name]
        .as_str()
        .with_context(|| format!("missing {name}"))
}

pub(super) async fn directory(
    view: &WorkspaceLease,
    check: String,
    depth: Option<usize>,
    cancel: CancellationToken,
) -> Result<Option<Vec<String>>> {
    let depth = depth.map(|n| format!("-maxdepth {n}")).unwrap_or_default();
    // A recursive Glob skips the same non-source trees as local Glob.
    let find = if depth.is_empty() {
        let exclusions = crate::filesystem::SKIP_DIRS
            .iter()
            .map(|s| format!("-name '{s}'"))
            .collect::<Vec<_>>()
            .join(" -o ");
        format!(r"\( -type d \( {exclusions} \) -prune \) -o -type f -print0")
    } else {
        format!("{depth} -not -type l -print0")
    };
    let script = format!(
        r#"{check}
[[ -d "$p" ]] || exit 45
cd -P -- "$p"
find . -mindepth 1 {find} | base64"#
    );
    let result = target::run(view, script, cancel, 4 * 1024 * 1024).await?;
    if result.exit_code == 45 {
        return Ok(None);
    }
    ensure!(result.exit_code == 0, "failed to list workspace directory");
    let bytes = target::decode(&result.stdout, 3 * 1024 * 1024)?;
    let mut items = Vec::new();
    for path in bytes.split(|b| *b == 0).filter(|item| !item.is_empty()) {
        let name = std::str::from_utf8(path)?;
        ensure!(
            !name.chars().any(char::is_control),
            "cannot render control characters in names"
        );
        items.push(name.trim_start_matches("./").to_owned());
    }
    items.sort();
    Ok(Some(items))
}

pub(super) async fn execute(
    view: &WorkspaceLease,
    name: &str,
    input: &Value,
    cancel: CancellationToken,
) -> Result<String> {
    match name {
        "Read" => {
            let args = crate::filesystem::read::parse_read_request(input)
                .map_err(anyhow::Error::from_boxed)?;
            let bytes = target::read(view, args.file_path, 32 * 1024 * 1024, cancel)
                .await?
                .context("workspace file missing")?;
            crate::filesystem::read::format_text(
                std::str::from_utf8(&bytes)?,
                args.offset,
                args.limit,
            )
            .map_err(anyhow::Error::from_boxed)
        }
        "Glob" | "folder_operations" => list(view, name, input, cancel).await,
        "Grep" => grep(view, input, cancel).await,
        _ => bail!("tool unavailable in remote workspace"),
    }
}

pub(super) async fn mutate(
    view: &WorkspaceLease,
    name: &str,
    input: &Value,
    cancel: CancellationToken,
) -> Result<(String, crate::rewind_snapshot::Snapshot)> {
    let path = field(input, "file_path")?;
    let pre = target::read(view, path, 1024 * 1024, cancel.clone()).await?;
    let current = pre.as_deref().unwrap_or_default();
    let post = if name == "Edit" {
        ensure!(pre.is_some(), "Edit requires an existing file");
        let old = field(input, "old_string")?;
        let new = field(input, "new_string")?;
        ensure!(!old.is_empty(), "old_string must not be empty");
        let text = std::str::from_utf8(current)?;
        let count = text.matches(old).count();
        ensure!(count > 0, "old_string not found");
        ensure!(
            count == 1 || input["replace_all"] == true,
            "ambiguous Edit, use replace_all"
        );
        ensure!(
            new.len().saturating_mul(count) <= 1024 * 1024,
            "Edit too large"
        );
        text.replace(old, new).into_bytes()
    } else {
        let content = field(input, "content")?;
        ensure!(
            !content.trim().is_empty() && content != "__omit__",
            "empty Write or remote draft unsupported"
        );
        if input["append"] == true {
            [current, content.as_bytes()].concat()
        } else {
            content.as_bytes().to_vec()
        }
    };
    ensure!(post.len() <= 1024 * 1024, "remote write limit is 1 MiB");
    ensure!(
        !crate::filesystem::transaction::introduces_projection_sentinel_bytes(current, &post),
        "refusing to write model projection placeholders"
    );
    let absolute = target::absolute_path(view, path)?;
    crate::execution::replace_if_unchanged(view, &absolute, pre.as_deref(), Some(&post), cancel)
        .await?;
    Ok((
        format!("{name} succeeded on {} ({})", path, post.len()),
        crate::rewind_snapshot::Snapshot {
            path: absolute.into(),
            pre,
            post,
        },
    ))
}

async fn list(
    view: &WorkspaceLease,
    name: &str,
    input: &Value,
    cancel: CancellationToken,
) -> Result<String> {
    let (path, operation) = if name == "Glob" {
        (input["path"].as_str().unwrap_or("."), "glob")
    } else {
        (field(input, "folder_path")?, field(input, "operation")?)
    };
    let check = target::checked_path(view, path)?;
    let depth = match operation {
        "list" => Some(1),
        "deep_scan" => Some(input["max_depth"].as_u64().unwrap_or(4).min(64) as usize),
        "glob" => None,
        "create" | "exists" => {
            let cmd = match operation {
                "exists" => {
                    r#"if [[ -d "$p" ]]; then echo Directory; elif [[ -e "$p" ]]; then echo File; else echo Missing; fi"#
                }
                _ if input["recursive"] == false => r#"mkdir -- "$p"; echo Created"#,
                _ => r#"mkdir -p -- "$p"; echo Created"#,
            };
            let mut guard = (operation == "create").then(|| target::ExecutionGuard::new(view));
            let out = target::run(view, format!("{check}\n{cmd}"), cancel, 4096).await?;
            if let Some(g) = guard.as_mut() {
                g.finished();
            }
            ensure!(out.exit_code == 0, "folder operation failed");
            return Ok(String::from_utf8(out.stdout)?);
        }
        _ => bail!("unknown folder operation"),
    };
    let mut names = directory(view, check, depth, cancel)
        .await?
        .context("workspace directory missing")?;
    if operation == "glob" {
        let patterns =
            crate::filesystem::glob_patterns::compile_glob_patterns(field(input, "pattern")?)
                .map_err(anyhow::Error::msg)?;
        names.retain(|p| patterns.iter().any(|pat| pat.matches(p)));
    }
    if names.len() > 500 {
        names.truncate(500);
        names.push("[Results truncated]".into());
    }
    Ok(names.join("\n"))
}

async fn grep(view: &WorkspaceLease, input: &Value, cancel: CancellationToken) -> Result<String> {
    use crate::filesystem::grep_args::OutputMode;
    let request =
        crate::filesystem::grep::parse_grep_request(input).map_err(anyhow::Error::from_boxed)?;
    let args = request.to_parsed_args().map_err(anyhow::Error::msg)?;
    let check = target::checked_path(view, args.path.as_deref().unwrap_or("."))?;
    let mut options = vec![
        "--no-config".to_owned(),
        "--color=never".into(),
        "--with-filename".into(),
    ];
    match args.output_mode {
        OutputMode::FilesOnly => options.push("--files-with-matches".into()),
        OutputMode::FilesWithoutMatch => options.push("--files-without-match".into()),
        OutputMode::CountOnly => options.push("--count".into()),
        OutputMode::Default => {
            if args.line_number {
                options.push("-n".into());
            }
            options.push(format!(
                "-B {} -A {}",
                args.before_context, args.after_context
            ));
        }
    }
    for (enabled, opt) in [
        (args.case_insensitive, "-i"),
        (args.multiline, "-U --multiline-dotall"),
        (args.fixed_strings, "-F"),
        (args.whole_word, "-w"),
        (args.invert_match, "-v"),
    ] {
        if enabled {
            options.push(opt.into());
        }
    }
    for value in &args.glob_filters {
        options.push(format!("--glob={}", target::literal(value)?));
    }
    if let Some(depth) = args.max_depth {
        options.push(format!("--max-depth {depth}"));
    }
    let script = format!(
        "{}\nrg {} -e {} -- \"$p\"",
        check,
        options.join(" "),
        target::literal(&args.pattern)?
    );
    let out = target::run(view, script, cancel, 2 * 1024 * 1024).await?;
    if out.exit_code == 1 {
        return Ok("No matches found".into());
    }
    ensure!(
        out.exit_code == 0,
        "Grep failed, check search options and target rg availability"
    );
    let mut lines = std::str::from_utf8(&out.stdout)?
        .lines()
        .skip(request.offset.unwrap_or(0));
    let limit = if request.head_limit == 0 {
        usize::MAX
    } else {
        request.head_limit
    };
    let mut text = lines.by_ref().take(limit).collect::<Vec<_>>().join("\n");
    if lines.next().is_some() {
        text.push_str("\n[Results truncated]");
    }
    Ok(text)
}
