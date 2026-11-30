use super::{
    peri_time, shell, Arc, AtomicBool, BaseTool, Duration, Ordering, Path, PathBuf, SystemTime,
    ToolFailure, Value,
};

/// Glob tool — aligned with the TypeScript glob_tool.
#[derive(Debug)]
pub struct GlobFilesTool {
    pub cwd: String,
    confined: bool,
}

impl GlobFilesTool {
    #[must_use]
    pub fn new(cwd: impl Into<String>) -> Self {
        Self::with_policy(cwd, false)
    }

    pub(crate) fn with_policy(cwd: impl Into<String>, confined: bool) -> Self {
        Self {
            cwd: cwd.into(),
            confined,
        }
    }
}

/// Maximum number of files returned; protects the LLM context window from exploding.
pub(super) const MAX_RESULTS: usize = 1_000;

/// Maximum output bytes; beyond this, the full payload is persisted to a temp file and only the first N paths are returned inline with a hint.
pub(super) const MAX_OUTPUT_BYTES: usize = 20_000;

/// When the byte limit is hit, how many paths to keep inline so the LLM can see them directly.
pub(super) const HEAD_RESULTS_ON_BYTES_OVERFLOW: usize = 100;

pub(super) const GLOB_FILES_DESCRIPTION: &str = include_str!("../descriptions/glob.md");

/// 扫描超时：与 Grep 工具对齐，防止大目录树上长时间占用 blocking pool。
pub(super) const SCAN_TIMEOUT: Duration = Duration::from_secs(15);

/// Soft-warn pattern — still executes, but prepends a warning. A hit strongly suggests the caller actually wanted to list a directory.
pub(super) fn soft_warn_pattern(pattern: &str) -> Option<&'static str> {
    match pattern.trim() {
        "*" => Some(
            "Bare `*` matches files at any depth (wildcards cross `/`); use folder_operations or Bash ls to list a directory instead.",
        ),
        "**" | "**/*" => Some(
            "`**/*` recursively expands the entire subtree (including every worktree/plugin copy); prefer folder_operations or a more specific pattern.",
        ),
        _ => None,
    }
}

/// 返回 pattern 中第一个元字符（`* ? [ {`）的字节下标。
///
/// 注意：glob 0.3.3 无反斜杠转义——`\` 是字面字符，`\*` 中 `*` 仍是元字符
/// （`Pattern::escape` 用 `[x]` 包裹而非 `\`）。`{` 在 glob crate 中也没有
/// 交替语义（按字面匹配）；交替由 `glob_patterns.rs` 在编译前展开，这里把 `{`
/// 当元字符仍只会让剪枝更保守（回退全遍历），不影响正确性。若未来升级 glob
/// 版本或改变展开位置，需重审此集合。
pub(super) fn first_meta_index(pattern: &str) -> Option<usize> {
    pattern
        .char_indices()
        .find_map(|(idx, ch)| matches!(ch, '*' | '?' | '[' | '{').then_some(idx))
}

/// Walk 边界规划：在不改变匹配结果的前提下，把遍历限制到模式约束的子树。
pub(super) struct WalkPlan {
    /// 元字符之前的完整字面目录链（如 `src/**/*.rs` → ["src"]）：下钻时只有名字
    /// 匹配的目录会被进入。任何命中路径都必须以这些目录为前缀，剪枝不会漏报。
    pub(super) prefix_dirs: Vec<String>,
    /// 目录下钻的最大深度。仅对无元字符的纯字面 pattern 生效：
    /// `glob::Pattern::matches` 默认 `require_literal_separator = false`，`*`/`?`
    /// 可跨 `/`，含元字符的 pattern 可在任意深度命中，深度剪枝不安全。
    pub(super) max_depth: Option<usize>,
}

pub(super) fn plan_walk(pattern: &str) -> WalkPlan {
    let leading_slash = pattern.starts_with('/');
    let meta_idx = first_meta_index(pattern);

    let prefix_dirs: Vec<String> = if leading_slash {
        // 前导 `/` 的 pattern 匹配绝对路径，相对路径永不命中；保守回退全遍历。
        Vec::new()
    } else {
        let literal = meta_idx.map_or(pattern, |i| &pattern[..i]);
        // 前缀必须是完整目录链（以 '/' 结尾）且不含转义；纯字面 pattern 整串作为前缀候选。
        let usable = !literal.contains('\\') && (meta_idx.is_none() || literal.ends_with('/'));
        if usable {
            let mut segments: Vec<String> = literal
                .split('/')
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if meta_idx.is_none() {
                // 无元字符：最后一段是文件名而非目录。
                segments.pop();
            }
            segments
        } else {
            Vec::new()
        }
    };

    let max_depth = if leading_slash || meta_idx.is_some() {
        None
    } else {
        Some(pattern.matches('/').count())
    };

    WalkPlan {
        prefix_dirs,
        max_depth,
    }
}

/// 前缀目录链安全收窄为 walk root；不可收窄时返回 `None`（回退全遍历）。
///
/// 返回 `(root, consumed)`：`WalkDir` 直接从 `root` 起步，跳过 base 整层列举与
/// stat。任何命中路径必以字面前缀开头，root 收窄不漏报；匹配与显示路径仍相对
/// base（`strip_prefix(base)` 语义不变），收窄只影响遍历范围。`consumed` 只有
/// 两种取值：收窄时恒等于 `prefix_dirs.len()`（消费全部前缀段），回退时恒为 0；
/// 不存在中间状态，filter 索引公式见 `collect_files`。
///
/// 回退条件（任一命中即 `None`，保证与全遍历逐字节一致）：
/// - 前缀为空（`**/*.rs`、`Cargo.toml` 等无静态目录链的 pattern）。
/// - base 名本身是被跳目录：现状 filter 的 depth 0 黑名单检查会拒绝整个扫描，
///   收窄后 depth 0 只查 root 名，不补查会漂移（cwd=node_modules + `src/**/*.rs`
///   从 No files found 变为返回文件）。
/// - 前缀链中段（末段除外）是被跳目录：收窄会让被跳目录的子孙变为可遍历，
///   行为反转（如 `node_modules/pkg/*.rs` 现状返回 No files found）。
///   末段不查：收窄后由 filter 的 depth 0 黑名单检查自动拒绝，行为不变。
/// - 任一段为 `.`/`..`：walk 出的 rel 路径不含这两段，拼接只会改变遍历范围，
///   保守回退。
pub(super) fn narrow_root(base: &Path, plan: &WalkPlan) -> Option<(PathBuf, usize)> {
    let prefix_dirs = &plan.prefix_dirs;
    if prefix_dirs.is_empty() {
        return None;
    }
    if base
        .file_name()
        .is_some_and(|n| super::super::should_skip_dir(&n.to_string_lossy()))
    {
        return None;
    }
    let mut root = base.to_path_buf();
    {
        let indexed_prefix_dirs = prefix_dirs.iter().enumerate();
        for (i, seg) in indexed_prefix_dirs {
            if seg == "." || seg == ".." {
                return None;
            }
            if i + 1 < prefix_dirs.len() && super::super::should_skip_dir(seg) {
                return None;
            }
            root.push(seg);
        }
    }
    Some((root, prefix_dirs.len()))
}

/// confined 模式下校验收窄后的实际遍历根仍在工作区内。
///
/// `narrow_root` 把 pattern 的静态前缀段直接拼到 canonical `base`（搜索根）上，
/// 前缀段可能是指向工作区外的 symlink；`WalkDir` 即使 `follow_links(false)` 也会
/// 跟随**根路径本身**的 symlink，因此收窄后必须重新校验包含性。
///
/// `boundary` 是 canonical **工作区根**而不是搜索根：搜索根可能只是工作区的子目录，
/// 而 symlink 前缀可以解析到工作区内的其它目录（如 `sub/link -> ../real`），以搜索
/// 根为边界会把这种合法收窄误判为越界。
///
/// - 解析到工作区外：返回 `WorkspacePathError::Outside`（与路径解析同一约束文案），
///   不静默返回空结果。
/// - `NotFound`：前缀目录不存在（或规划与遍历之间被删除），回退从 `base` 全量遍历；
///   `walkdir` 不跟随内部 symlink，遍历仍在边界内，结果与旧行为一致。
/// - 其它 canonicalize 错误：无法证明遍历根在边界内，不比越界更宽松，返回
///   `Unresolved`（同属工作区约束错误）。
///
/// 校验通过时保留未 canonicalize 的 `walk_root`：遍历/匹配仍以 symlink 前缀路径
/// 呈现（`link_inside/*.rs` 仍输出 `link_inside/...`），只有包含性判定使用真实路径。
fn confine_walk_root(
    base: &Path,
    walk_root: PathBuf,
    consumed: usize,
    boundary: Option<&Path>,
) -> Result<(PathBuf, usize), super::super::WorkspacePathError> {
    let Some(boundary) = boundary else {
        return Ok((walk_root, consumed));
    };
    match walk_root.canonicalize() {
        Ok(canonical) if canonical.starts_with(boundary) => Ok((walk_root, consumed)),
        Ok(_) => Err(super::super::WorkspacePathError::Outside {
            root: boundary.to_path_buf(),
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok((base.to_path_buf(), 0)),
        Err(source) => Err(super::super::WorkspacePathError::Unresolved {
            root: boundary.to_path_buf(),
            source,
        }),
    }
}

/// 收集匹配文件（同步，在 spawn_blocking 中运行）。
///
/// 返回是否因超过 MAX_RESULTS 提前停止。`cancelled` 置位后最多再处理 256 个条目
/// 即退出——spawn_blocking 无法强制中止，协作停止是超时后的兜底保护。
pub(super) fn collect_files(
    base: &Path,
    walk_root: &Path,
    consumed: usize,
    patterns: &[glob::Pattern],
    plan: &WalkPlan,
    cancelled: &AtomicBool,
    results: &mut Vec<(Option<SystemTime>, String)>,
) -> bool {
    let walker = walkdir::WalkDir::new(walk_root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.file_type().is_dir() {
                let name = e.file_name().to_string_lossy();
                if !super::super::should_skip_dir(&name) {
                    let depth = e.depth();
                    if depth == 0 {
                        // 根目录总是下钻（黑名单已检查，与既有行为一致）
                        true
                    } else if depth <= plan.prefix_dirs.len().saturating_sub(consumed) {
                        // 前缀层：只进入名字匹配的目录。仅回退态（consumed=0）可达——
                        // 收窄态 consumed == len 使 depth <= 0 恒 false（walkdir 目录
                        // 深度 >= 1），直接走下方深度上限分支；索引 `consumed + depth - 1`
                        // 在回退态退化为 `depth - 1`，与收窄前原逻辑一致。
                        name.as_ref() == plan.prefix_dirs[consumed + depth - 1].as_str()
                    } else {
                        // 深度上限（仅纯字面 pattern 生效）；收窄使相对深度减少 consumed 层
                        plan.max_depth
                            .is_none_or(|m| depth <= m.saturating_sub(consumed))
                    }
                } else {
                    false
                }
            } else {
                true
            }
        });

    let mut early_stopped = false;
    for (entries_seen, entry) in walker.enumerate() {
        if entries_seen.is_multiple_of(256) && cancelled.load(Ordering::Relaxed) {
            break;
        }
        match entry {
            Ok(e) => {
                if e.file_type().is_file() {
                    let abs_path = e.path().to_string_lossy().to_string();
                    if let Ok(rel) = e.path().strip_prefix(base) {
                        let rel_str = rel.to_string_lossy().replace('\\', "/");
                        if patterns.iter().any(|pattern| pattern.matches(&rel_str)) {
                            // mtime 在收集时读取一次并缓存，排序阶段不再做任何 syscall。
                            let mtime = e.metadata().ok().and_then(|m| m.modified().ok());
                            results.push((mtime, abs_path));
                            if results.len() > MAX_RESULTS {
                                early_stopped = true;
                                break;
                            }
                        }
                    }
                }
            }
            Err(e) => {
                tracing::debug!(error = %e, "glob walk error (skipped)");
            }
        }
    }
    early_stopped
}

/// 排序 + 组装输出（同步，与 collect_files 一起在 spawn_blocking 中运行）。
///
/// `boundary` 为 confined 模式下的 canonical 工作区根：收窄遍历根后重新校验
/// 包含性，越界时返回工作区约束错误。非 confined 传 `None`，行为与旧实现一致。
pub(super) fn run_glob(
    base: &Path,
    patterns: &[glob::Pattern],
    plan: &WalkPlan,
    cancelled: &AtomicBool,
    boundary: Option<&Path>,
) -> Result<String, super::super::WorkspacePathError> {
    let mut results: Vec<(Option<SystemTime>, String)> = Vec::new();
    // root 收窄：静态字面前缀目录链存在时直接从 base+前缀起步（如 `src/**/*.rs`
    // → root=base/src），跳过 base 整层列举与 stat；不可收窄时退回全遍历。
    let (walk_root, consumed) = match narrow_root(base, plan) {
        Some((walk_root, consumed)) => confine_walk_root(base, walk_root, consumed, boundary)?,
        None => (base.to_path_buf(), 0),
    };
    let early_stopped = collect_files(
        base,
        &walk_root,
        consumed,
        patterns,
        plan,
        cancelled,
        &mut results,
    );

    // 稳定降序：mtime 相同的文件保持遍历顺序（与既有行为一致）。
    // 早停语义：超过 MAX_RESULTS 即停止收集，排序窗口 = 遍历中先收集到的
    // MAX_RESULTS+1 条，而非全树全局最新 N 条——两者一致时无差异（glob.md 已说明）。
    results.sort_by_key(|b| std::cmp::Reverse(b.0));

    if results.is_empty() {
        return Ok("No files found.".to_string());
    }

    Ok(if results.len() > MAX_RESULTS {
        let full = results
            .iter()
            .map(|(_, p)| p.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let truncated = &results[..MAX_RESULTS];
        let persist_hint = shell::persist_truncated_output(&full);
        let count_note = if early_stopped {
            format!(
                "{} files collected; total unknown (collection stopped at the result limit)",
                results.len()
            )
        } else {
            format!("{} files total", results.len())
        };
        format!(
            "{}\n\n[Output truncated: {}, showing first {}]{}",
            truncated
                .iter()
                .map(|(_, p)| p.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            count_note,
            MAX_RESULTS,
            persist_hint
        )
    } else {
        let joined = results
            .iter()
            .map(|(_, p)| p.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        // Byte guard: many short paths can still overflow by total byte size.
        if joined.len() > MAX_OUTPUT_BYTES {
            let persist_hint = shell::persist_truncated_output(&joined);
            let head_count = HEAD_RESULTS_ON_BYTES_OVERFLOW.min(results.len());
            let head = &results[..head_count];
            format!(
                "{}\n\n[Output truncated: {} files total, {} bytes; showing first {} — exceeds {} byte limit]{}",
                head.iter()
                    .map(|(_, p)| p.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                results.len(),
                joined.len(),
                head_count,
                MAX_OUTPUT_BYTES,
                persist_hint
            )
        } else {
            joined
        }
    })
}

#[async_trait::async_trait]
impl BaseTool for GlobFilesTool {
    fn name(&self) -> &str {
        "Glob"
    }

    fn is_direct(&self) -> bool {
        true
    }

    /// 同类工具分组（design v2 §2.5.1）：filesystem 工具统一归组。
    fn namespace(&self) -> Option<&str> {
        Some("filesystem")
    }

    /// 提示词层声明模板（design v2 §2.5.3）：对应 05 段落 "File name search"
    /// 条目语义（选择指引 + 纪律约束），不逐字重复（守护测试断言）。
    /// title 不覆盖——走 `tool_description` 默认推导路径。
    fn prompt_declaration(&self) -> Option<String> {
        Some(
            "Find files by name → `{{name}}` (e.g. `**/*.rs`, `*.config.json`). Use `{{name}}` for name search, not `Bash` with `find`; never `{{name}}(\"*\")`/`{{name}}(\"**/*\")` — that dumps the whole tree — list directories via `folder_operations` or `Bash ls`."
                .to_string(),
        )
    }

    fn description(&self) -> &str {
        GLOB_FILES_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Glob relative to the search root. Includes hidden paths; `*` and `?` match across `/`. Narrow with path or a literal prefix."
                },
                "path": {
                    "type": "string",
                    "description": "Search directory, absolute or relative to cwd; defaults to cwd."
                }
            },
            "required": ["pattern"]
        })
    }

    async fn invoke(
        &self,
        input: Value,
        _ctx: peri_agent::tools::ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let pattern = input["pattern"].as_str().ok_or_else(|| {
            ToolFailure::new(
                "The 'pattern' parameter is required for the Glob tool.",
                "The 'pattern' parameter is required for the Glob tool.",
            )
        })?;

        // Pattern 语法预校验 + 只编译一次：collect_files 复用编译结果，
        // 不再在逐文件热循环里重复 glob::Pattern::new。`{foo,bar}` 交替在这里展开
        // 成多个 pattern（glob crate 本身只按字面匹配 `{`）。
        let compiled = super::super::glob_patterns::compile_glob_patterns(pattern).map_err(|e| {
            ToolFailure::new(
                "Pattern syntax error. Use a valid glob pattern, e.g. *.rs (current dir), **/*.rs (recursive), src/**/*.rs, or {foo,bar}.rs (enumeration); brackets like [abc] must be closed.",
                format!("Error: Pattern syntax error in {pattern:?}: {e}"),
            )
        })?;

        // Pattern soft-warn — record the hint; we still execute so the LLM can see the output size and self-correct.
        let pattern_warn = soft_warn_pattern(pattern);

        let search_root = match input["path"].as_str() {
            Some(path) => super::super::resolve_path_with_policy(&self.cwd, path, self.confined)?,
            None if self.confined => super::super::resolve_path_with_policy(&self.cwd, ".", true)?,
            None => Path::new(&self.cwd).to_path_buf(),
        };

        if !search_root.exists() {
            return Err(ToolFailure::new(
                super::super::path_hints::with_path_hint(
                    "Directory not found. Verify the search path.",
                    &self.cwd,
                    &search_root,
                ),
                format!("Error: Directory not found: {}", search_root.display()),
            )
            .into());
        }

        let plan = plan_walk(pattern);
        let cancelled = Arc::new(AtomicBool::new(false));
        let _cancel_on_drop = super::super::SearchCancellation(Arc::clone(&cancelled));

        // 扫描是同步阻塞链（遍历 + 排序 + 落盘），必须移入 blocking pool，不能占用
        // async runtime worker。超时后置位 cancelled，线程在下一个检查点协作退出
        // （spawn_blocking 无法强制 kill，协作停止是真实保护）。
        // confined 模式的边界是 canonical 工作区根，而不是 `search_root`：`path`
        // 可能把搜索限定在工作区子目录，symlink 前缀仍可合法指向工作区内其它目录。
        // 越界仍必须返回工作区约束错误，而不是静默空结果。
        let boundary = if self.confined {
            Some(super::super::resolve_path_with_policy(
                &self.cwd, ".", true,
            )?)
        } else {
            None
        };
        let scan = tokio::task::spawn_blocking({
            let cancelled = Arc::clone(&cancelled);
            move || {
                run_glob(
                    &search_root,
                    &compiled,
                    &plan,
                    &cancelled,
                    boundary.as_deref(),
                )
            }
        });

        let body = match peri_time::timeout(SCAN_TIMEOUT, scan).await {
            Err(_) => {
                // 注意：超时与协作取消路径无法在确定性测试中覆盖（SCAN_TIMEOUT 为 15s，
                // 测试中不可触发），该路径仅由代码审查保障，未经自动化验证。
                cancelled.store(true, Ordering::Relaxed);
                return Err(ToolFailure::new(
                    "Search timed out. Please use a more specific pattern.",
                    "Error: Search timed out after 15 seconds. Please use a more specific pattern.",
                )
                .into());
            }
            Ok(Err(e)) => return Err(format!("Error: {e}").into()),
            Ok(Ok(Ok(body))) => body,
            Ok(Ok(Err(error))) => return Err(error.into()),
        };

        if let Some(warn) = pattern_warn {
            Ok(format!("Note: {warn}\n\n{body}"))
        } else {
            Ok(body)
        }
    }
}
