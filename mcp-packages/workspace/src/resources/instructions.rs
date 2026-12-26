//! 项目指令资源面（`peri-instruction://workspace/{main|local|index}`）。
//!
//! 语义口径（W1 冻结，E14 / §6.1）：
//! - **主文档候选**：`AGENTS.md` → `CLAUDE.md` → `.claude/AGENTS.md`（相对
//!   cwd 的工作区绑定根），取**首个存在**的文件；选中文件为空（trim 空）时
//!   main 视为不存在且**不继续尝试后继候选**（逐字保持 `read_frozen_content`
//!   的既有语义，不借迁移改变优先级）；
//! - **本地叠加**：`CLAUDE.local.md` 独立成资源，不与 main 合并（组合归宿主）；
//! - **`@import` 展开**：仅文件名以 `CLAUDE` 开头的主文档解析（现状同口径）；
//!   深度上限 3、visited 防环、`<!-- @import path -->` 原样语法；
//!   **W1 冻结的授权范围** = 被导入文件的 canonical 路径必须位于 cwd（工作区
//!   根，canonical）子树内——越界（含绝对路径与 `..` 逃逸）保留原始占位符并
//!   记 warn（比现状更严：现状 `Path::join` 会接受绝对路径与任意越界）；
//! - main 读取允许候选文件自身是 symlink（保持存量用法）；import 目标经
//!   canonical 校验，symlink 指向工作区内是允许的；
//! - 预算：单文档超过 `max_file_bytes` 视为不可用（不列、read 按找不到处理）；
//!   import 数量上限 `max_imports`，超限的 import 保留占位符并记 warn。

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use peri_acp_types::workspace_resources;
use peri_acp_types::workspace_resources::InstructionDocument;
use peri_acp_types::workspace_resources::INSTRUCTION_LOCAL_URI;
use peri_acp_types::workspace_resources::INSTRUCTION_MAIN_URI;
use peri_acp_types::workspace_resources::MIME_JSON;
use peri_acp_types::workspace_resources::MIME_MARKDOWN;
use peri_acp_types::workspace_resources::MIME_TEXT;
use serde::Serialize;

use super::{ResourceBudget, ResourceError};

/// 主文档候选（顺序即优先级；prompt 面只选首个存在的文件，不向父目录继承）。
pub(crate) const MAIN_CANDIDATES: [&str; 3] = ["AGENTS.md", "CLAUDE.md", ".claude/AGENTS.md"];
/// 本地叠加文档。
pub(crate) const LOCAL_FILE: &str = "CLAUDE.local.md";
/// `@import` 递归深度上限（与既有 `read_frozen_content` 的 `3` 同值）。
pub(crate) const IMPORT_DEPTH: u32 = 3;

/// 已解析的指令文档。
#[derive(Debug, Clone)]
pub(crate) struct InstructionDoc {
    /// 文档正文（main 为 import 展开后的文本；local/index 为原文）。
    pub text: String,
    /// 正文 digest（读取面复算一致）。
    pub digest: String,
    /// 来源标签（相对 cwd 的路径，如 `CLAUDE.md`；不含绝对路径）。
    pub source_label: String,
}

/// 单条 `@import` 依赖记录。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ImportRecord {
    /// 被导入文件相对 cwd 的路径。
    pub relative: String,
    /// 被导入文件的原始字节 digest。
    pub digest: String,
}

/// `peri-instruction://workspace/index` 的 JSON manifest。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstructionIndex {
    /// 固定 `"workspace"`（authority；不是 cwd 的绝对路径）。
    pub scope: &'static str,
    /// 主文档候选顺序。
    pub candidates: Vec<&'static str>,
    /// 选中主文档的相对名；无主文档时 `None`。
    pub selected: Option<String>,
    /// 主/本地文档的存在性与 digest（index 自身不列入）。
    pub documents: Vec<InstructionIndexDocument>,
    /// 主文档的 import 依赖（深度优先顺序）。
    pub imports: Vec<ImportRecord>,
}

/// index 中的单个文档条目。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstructionIndexDocument {
    pub uri: &'static str,
    pub present: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relative: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

/// 一次扫描的结果（main / local / index）。
pub(crate) struct InstructionBundle {
    pub main: Option<InstructionDoc>,
    pub local: Option<InstructionDoc>,
    pub index: InstructionIndex,
}

/// 扫描工作区指令（`cwd` 为工作区绑定根；每次读取实时扫描，无跨请求缓存）。
///
/// `excludes` = main 候选的排除 glob（宿主设置投影；与候选绝对路径字符串匹配，
/// 命中即跳过该候选——迁移前 `AgentsMdMiddleware::find_file` 的同一口径）。
pub(crate) fn scan(cwd: &Path, budget: &ResourceBudget, excludes: &[String]) -> InstructionBundle {
    let scope_canonical = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    scan_at(
        cwd,
        &scope_canonical,
        budget,
        excludes,
        InstructionReadPolicy::Admission,
    )
    .expect("admission policy diagnoses errors without failing the scan")
}

/// Explicit verification does not treat a failed read as a deleted file.
pub(crate) fn scan_verified(
    cwd: &Path,
    admitted_root: &Path,
    budget: &ResourceBudget,
    excludes: &[String],
) -> Result<InstructionBundle, ResourceError> {
    if !cfg!(unix)
        || !cwd
            .canonicalize()
            .is_ok_and(|current| current == admitted_root)
    {
        return Err(ResourceError::Denied);
    }
    scan_at(
        cwd,
        admitted_root,
        budget,
        excludes,
        InstructionReadPolicy::Verified,
    )
}

fn scan_at(
    cwd: &Path,
    scope_canonical: &Path,
    budget: &ResourceBudget,
    excludes: &[String],
    rules: InstructionReadPolicy,
) -> Result<InstructionBundle, ResourceError> {
    let mut imports = Vec::new();
    let (main, selected) = scan_main(cwd, scope_canonical, budget, &mut imports, excludes, rules)
        .map_err(instruction_resource_error)?;
    let local =
        scan_local(cwd, scope_canonical, budget, rules).map_err(instruction_resource_error)?;
    Ok(build_bundle(main, local, selected, imports))
}

// A pinned remote view never re-scans the host at resources/list or read time.
// Only content digests and relative labels are published, not an invented path.
pub(super) fn from_snapshot(
    view: &workspace_resources::ProjectInstructionSnapshot,
) -> InstructionBundle {
    let doc = |text: &String, label: &str| InstructionDoc {
        digest: workspace_resources::digest_bytes(text.as_bytes()),
        text: text.clone(),
        source_label: label.into(),
    };
    let main = view.main.as_ref().map(|text| doc(text, "main"));
    let local = view.local.as_ref().map(|text| doc(text, LOCAL_FILE));
    build_bundle(main, local, None, vec![])
}

fn build_bundle(
    main: Option<InstructionDoc>,
    local: Option<InstructionDoc>,
    selected: Option<String>,
    imports: Vec<ImportRecord>,
) -> InstructionBundle {
    let index = InstructionIndex {
        scope: "workspace",
        candidates: MAIN_CANDIDATES.to_vec(),
        selected,
        documents: vec![
            InstructionIndexDocument {
                uri: INSTRUCTION_MAIN_URI,
                present: main.is_some(),
                relative: main.as_ref().map(|doc| doc.source_label.clone()),
                digest: main.as_ref().map(|doc| doc.digest.clone()),
            },
            InstructionIndexDocument {
                uri: INSTRUCTION_LOCAL_URI,
                present: local.is_some(),
                relative: local.as_ref().map(|doc| doc.source_label.clone()),
                digest: local.as_ref().map(|doc| doc.digest.clone()),
            },
        ],
        imports,
    };

    InstructionBundle { main, local, index }
}

#[derive(Clone, Copy)]
enum InstructionReadPolicy {
    Admission,
    Verified,
}

impl InstructionReadPolicy {
    fn read(self, root: &Path, file: &Path, max_bytes: u64) -> Result<String, ReadFailure> {
        read_instruction_text(file, max_bytes, self.strict().then_some(root))
    }

    fn strict(self) -> bool {
        matches!(self, Self::Verified)
    }
}

fn instruction_resource_error(failure: ReadFailure) -> ResourceError {
    match failure {
        ReadFailure::Denied => ResourceError::Denied,
        ReadFailure::OverBudget => ResourceError::Budget,
        ReadFailure::ReadError | ReadFailure::NotUtf8 | ReadFailure::NotFound => ResourceError::Io,
    }
}

/// main 候选排除判定（与迁移前宿主 `find_file` 的 glob 口径逐字一致：对候选的
/// 绝对路径字符串应用 `glob::Pattern`；非法 pattern 视为不匹配）。
pub(crate) fn is_excluded(path: &Path, excludes: &[String]) -> bool {
    if excludes.is_empty() {
        return false;
    }
    let path_str = path.to_string_lossy();
    excludes.iter().any(|pattern| {
        glob::Pattern::new(pattern)
            .map(|glob| glob.matches(&path_str))
            .unwrap_or(false)
    })
}

/// `@import` 展开的可变状态：已登记依赖、防环 visited、累计读取预算
/// （根正文 + 整棵展开树共享，M9）。
struct ImportState<'imports> {
    imports: &'imports mut Vec<ImportRecord>,
    visited: HashSet<PathBuf>,
    remaining_bytes: u64,
}

/// 主文档：首个存在的候选 + `@import` 展开。
fn scan_main(
    cwd: &Path,
    scope_canonical: &Path,
    budget: &ResourceBudget,
    imports: &mut Vec<ImportRecord>,
    excludes: &[String],
    rules: InstructionReadPolicy,
) -> Result<(Option<InstructionDoc>, Option<String>), ReadFailure> {
    for relative in MAIN_CANDIDATES {
        let path = cwd.join(relative);
        if is_excluded(&path, excludes) {
            continue;
        }
        match rules.read(scope_canonical, &path, budget.max_file_bytes) {
            Ok(raw) => {
                if raw.trim().is_empty() {
                    // 首个存在但为空：不继续尝试后继候选（现状语义）。
                    return Ok((None, Some(relative.to_string())));
                }
                let mut state = ImportState {
                    imports,
                    visited: HashSet::new(),
                    remaining_bytes: budget
                        .max_instruction_total_bytes
                        .saturating_sub(raw.len() as u64),
                };
                if let Ok(canonical) = path.canonicalize() {
                    state.visited.insert(canonical);
                }
                let text = if is_claude_series(relative) {
                    let base_dir = path.parent().unwrap_or(cwd);
                    resolve_imports(
                        &raw,
                        base_dir,
                        scope_canonical,
                        IMPORT_DEPTH,
                        budget,
                        &mut state,
                        rules,
                    )?
                } else {
                    raw
                };
                let text = bound_final_text(text, budget);
                let digest = workspace_resources::digest_bytes(text.as_bytes());
                return Ok((
                    Some(InstructionDoc {
                        text,
                        digest,
                        source_label: relative.to_string(),
                    }),
                    Some(relative.to_string()),
                ));
            }
            // 正常不存在：试下一个候选（不是错误，不记诊断）。
            Err(ReadFailure::NotFound) => continue,
            Err(failure) => {
                tracing::warn!(
                    candidate = relative,
                    category = failure.category(),
                    "指令候选读取失败（不是「不存在」），main 视为不可用"
                );
                return if rules.strict() {
                    Err(failure)
                } else {
                    Ok((None, None))
                };
            }
        }
    }
    Ok((None, None))
}

/// 本地叠加文档：`CLAUDE.local.md`（空 → 不存在）。
fn scan_local(
    cwd: &Path,
    scope_canonical: &Path,
    budget: &ResourceBudget,
    rules: InstructionReadPolicy,
) -> Result<Option<InstructionDoc>, ReadFailure> {
    let path = cwd.join(LOCAL_FILE);
    let text = match rules.read(scope_canonical, &path, budget.max_file_bytes) {
        Ok(text) => text,
        // 正常不存在：不是错误，不记诊断。
        Err(ReadFailure::NotFound) => return Ok(None),
        Err(failure) => {
            tracing::warn!(
                file = LOCAL_FILE,
                category = failure.category(),
                "本地指令叠加文档读取失败（不是「不存在」），本次不贡献 local 正文"
            );
            return if rules.strict() {
                Err(failure)
            } else {
                Ok(None)
            };
        }
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    let text = bound_final_text(text, budget);
    let digest = workspace_resources::digest_bytes(text.as_bytes());
    Ok(Some(InstructionDoc {
        text,
        digest,
        source_label: LOCAL_FILE.to_string(),
    }))
}

/// 读取失败分类（M9）：**正常不存在不是错误**（不记诊断），其余类别都要能在
/// 诊断里区分——读取/编码失败与超预算是不同的问题，不能混成一个「不可用」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadFailure {
    /// 正常不存在（文件缺失、非普通文件）。
    NotFound,
    /// 元数据 / 读取失败（权限、IO）。
    ReadError,
    /// 内容不是 UTF-8。
    NotUtf8,
    /// 超过读取预算。
    OverBudget,
    Denied,
}

impl ReadFailure {
    pub(crate) fn category(self) -> &'static str {
        match self {
            Self::NotFound => "not-found",
            Self::ReadError => "read-error",
            Self::NotUtf8 => "not-utf8",
            Self::OverBudget => "over-budget",
            Self::Denied => "outside-workspace",
        }
    }
}

#[cfg(test)]
pub(crate) fn read_bounded_text(path: &Path, max_bytes: u64) -> Result<String, ReadFailure> {
    read_instruction_text(path, max_bytes, None)
}

fn classify_read_error(error: &std::io::Error, verify: bool) -> ReadFailure {
    if !verify && error.kind() == std::io::ErrorKind::NotFound {
        ReadFailure::NotFound
    } else {
        ReadFailure::ReadError
    }
}

/// One bounded file reader for admission and live verification. The latter
/// pins the admitted root, checks the actual handle, and never conflates
/// a file that failed validation with a document removed before discovery.
fn read_instruction_text(
    path: &Path,
    max_bytes: u64,
    verify_root: Option<&Path>,
) -> Result<String, ReadFailure> {
    let verified_path = if let Some(root) = verify_root {
        let canonical = match path.canonicalize() {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return match std::fs::symlink_metadata(path) {
                    Err(missing) if missing.kind() == std::io::ErrorKind::NotFound => {
                        Err(ReadFailure::NotFound)
                    }
                    _ => Err(ReadFailure::ReadError),
                };
            }
            Err(_) => return Err(ReadFailure::ReadError),
        };
        if !canonical.starts_with(root) {
            return Err(ReadFailure::Denied);
        }
        Some(canonical)
    } else {
        None
    };
    let verify = verified_path.is_some();
    let candidate = verified_path.as_deref().unwrap_or(path);
    let before = candidate
        .metadata()
        .map_err(|error| classify_read_error(&error, verify))?;
    if !before.is_file() {
        return Err(if verify {
            ReadFailure::ReadError
        } else {
            ReadFailure::NotFound
        });
    }
    if before.len() > max_bytes {
        return Err(ReadFailure::OverBudget);
    }
    let mut handle = if verify {
        open_verified_file(candidate)?
    } else {
        std::fs::File::open(candidate).map_err(|error| classify_read_error(&error, false))?
    };
    let opened = handle.metadata().map_err(|_| ReadFailure::ReadError)?;
    if !opened.is_file() || (verify && !same_file_revision(&before, &opened)) {
        return Err(ReadFailure::ReadError);
    }
    let mut bytes = Vec::new();
    (&mut handle)
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| classify_read_error(&error, verify))?;
    if bytes.len() as u64 > max_bytes {
        return Err(ReadFailure::OverBudget);
    }
    if let Some(expected) = verified_path {
        let latest = path.canonicalize().map_err(|_| ReadFailure::ReadError)?;
        if latest != expected {
            return Err(ReadFailure::Denied);
        }
        let latest_meta = latest.metadata().map_err(|_| ReadFailure::ReadError)?;
        let after_read = handle.metadata().map_err(|_| ReadFailure::ReadError)?;
        if !same_file_revision(&opened, &latest_meta)
            || !same_file_revision(&opened, &after_read)
            || bytes.len() as u64 != opened.len()
        {
            return Err(ReadFailure::ReadError);
        }
    }
    String::from_utf8(bytes).map_err(|_| ReadFailure::NotUtf8)
}

#[cfg(unix)]
fn open_verified_file(path: &Path) -> Result<std::fs::File, ReadFailure> {
    use rustix::fs::{open, openat, Mode, OFlags};
    use std::path::Component;
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let mut entries = path.components().peekable();
    if entries.next() != Some(Component::RootDir) {
        return Err(ReadFailure::Denied);
    }
    let mut directory =
        open("/", flags | OFlags::DIRECTORY, Mode::empty()).map_err(|_| ReadFailure::ReadError)?;
    while let Some(entry) = entries.next() {
        let Component::Normal(entry) = entry else {
            return Err(ReadFailure::Denied);
        };
        if entries.peek().is_none() {
            // A racing path swap cannot turn a checked file into a blocking FIFO
            // or turn an opened directory component into an external symlink.
            return openat(&directory, entry, flags, Mode::empty())
                .map(std::fs::File::from)
                .map_err(|_| ReadFailure::ReadError);
        }
        directory = openat(&directory, entry, flags | OFlags::DIRECTORY, Mode::empty())
            .map_err(|_| ReadFailure::ReadError)?;
    }
    Err(ReadFailure::ReadError)
}

#[cfg(not(unix))]
fn open_verified_file(_path: &Path) -> Result<std::fs::File, ReadFailure> {
    Err(ReadFailure::Denied)
}

fn same_file_revision(opened: &std::fs::Metadata, latest: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.dev() != latest.dev()
            || opened.ino() != latest.ino()
            || opened.ctime() != latest.ctime()
            || opened.ctime_nsec() != latest.ctime_nsec()
        {
            return false;
        }
    }
    opened.len() == latest.len() && opened.modified().ok() == latest.modified().ok()
}

/// 最终文本预算（M9）：超限时保留有界前缀 + 显式截断说明（不先生成巨串再截，
/// 也不无标记裁掉内容）。
pub(crate) fn bound_final_text(text: String, budget: &ResourceBudget) -> String {
    let limit = budget.max_instruction_text_bytes;
    if text.len() <= limit {
        return text;
    }
    let cut = floor_char_boundary(&text, limit);
    tracing::warn!(
        bytes = text.len(),
        limit,
        "指令正文超过最终文本预算：保留有界前缀并附截断说明"
    );
    format!(
        "{}\n\n<!-- instruction text truncated at {limit} bytes ({} bytes total) -->",
        &text[..cut],
        text.len()
    )
}

/// 不大于 `max` 的最大 UTF-8 字符边界（不切断多字节字符）。
fn floor_char_boundary(text: &str, max: usize) -> usize {
    let mut end = max.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn is_claude_series(relative: &str) -> bool {
    Path::new(relative)
        .file_name()
        .map(|name| name.to_string_lossy().starts_with("CLAUDE"))
        .unwrap_or(false)
}

/// 递归解析 `<!-- @import path -->`（深度上限、防环、工作区根子树授权、
/// 累计读取预算）。
fn resolve_imports(
    content: &str,
    base_dir: &Path,
    scope_canonical: &Path,
    depth: u32,
    budget: &ResourceBudget,
    state: &mut ImportState<'_>,
    rules: InstructionReadPolicy,
) -> Result<String, ReadFailure> {
    if depth == 0 {
        return Ok(content.to_string());
    }
    let mut result = String::with_capacity(content.len());
    let mut pos = 0;
    while pos < content.len() {
        let Some(offset) = content[pos..].find("<!-- @import ") else {
            result.push_str(&content[pos..]);
            break;
        };
        let abs_pos = pos + offset;
        result.push_str(&content[pos..abs_pos]);
        let after = &content[abs_pos + 13..]; // 13 = "<!-- @import ".len()
        let Some(end) = after.find(" -->") else {
            result.push_str("<!-- @import ");
            pos = abs_pos + 13;
            continue;
        };
        let placeholder_end = abs_pos + 13 + end + 4; // 4 = " -->".len()
        let import_path = after[..end].trim();
        let resolved = base_dir
            .join(import_path)
            .canonicalize()
            .unwrap_or_else(|_| base_dir.join(import_path));

        // 越界 / 环 / 不存在：保留原始占位符（越界额外记 warn——W1 冻结的授权范围）。
        if !resolved.starts_with(scope_canonical) {
            tracing::warn!(
                import = import_path,
                "指令 @import 目标在工作区根之外，保留原始占位符"
            );
            result.push_str(&content[abs_pos..placeholder_end]);
            pos = placeholder_end;
            continue;
        }
        if state.visited.contains(&resolved) {
            result.push_str(&content[abs_pos..placeholder_end]);
            pos = placeholder_end;
            continue;
        }
        if state.imports.len() >= budget.max_imports {
            tracing::warn!(
                import = import_path,
                "指令 @import 数量超过预算，保留原始占位符"
            );
            result.push_str(&content[abs_pos..placeholder_end]);
            pos = placeholder_end;
            continue;
        }
        if state.remaining_bytes == 0 {
            tracing::warn!(
                import = import_path,
                limit = budget.max_instruction_total_bytes,
                "指令 @import 累计读取预算已用尽，保留原始占位符"
            );
            result.push_str(&content[abs_pos..placeholder_end]);
            pos = placeholder_end;
            continue;
        }
        // 单文件上限与**整棵展开树**的剩余累计预算取小：预算按递归共享，
        // 不先生成巨串再截（M9）。
        let cap = budget.max_file_bytes.min(state.remaining_bytes);
        let imported = match rules.read(scope_canonical, &resolved, cap) {
            Ok(imported) => imported,
            // 正常不存在：保留原始占位符，不记诊断（与 !is_file 同语义）。
            Err(ReadFailure::NotFound) => {
                result.push_str(&content[abs_pos..placeholder_end]);
                pos = placeholder_end;
                continue;
            }
            Err(failure) => {
                if rules.strict() {
                    return Err(failure);
                }
                tracing::warn!(
                    import = import_path,
                    category = failure.category(),
                    "指令 @import 读取失败（不是「不存在」），保留原始占位符"
                );
                result.push_str(&content[abs_pos..placeholder_end]);
                pos = placeholder_end;
                continue;
            }
        };
        state.remaining_bytes = state.remaining_bytes.saturating_sub(imported.len() as u64);

        state.visited.insert(resolved.clone());
        let relative_label = resolved
            .strip_prefix(scope_canonical)
            .ok()
            .map(|relative| relative.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|| import_path.to_string());
        state.imports.push(ImportRecord {
            relative: relative_label,
            digest: workspace_resources::digest_bytes(imported.as_bytes()),
        });

        let import_dir = resolved.parent().unwrap_or(base_dir);
        let resolved_content = resolve_imports(
            &imported,
            import_dir,
            scope_canonical,
            depth - 1,
            budget,
            state,
            rules,
        )?;
        result.push_str(&resolved_content);
        pos = placeholder_end;
    }
    Ok(result)
}

/// 一次读取请求的产物。
#[derive(Debug)]
pub(crate) struct InstructionRead {
    pub mime: &'static str,
    pub text: String,
    pub digest: String,
}

/// Test entrypoint for the baseline read contract.
#[cfg(test)]
pub(crate) fn read(
    cwd: &Path,
    budget: &ResourceBudget,
    document: InstructionDocument,
    excludes: &[String],
) -> Result<InstructionRead, ResourceError> {
    project_document(scan(cwd, budget, excludes), document)
}

/// Both ordinary and verified reads expose the same existing URI projections.
pub(crate) fn project_document(
    bundle: InstructionBundle,
    document: InstructionDocument,
) -> Result<InstructionRead, ResourceError> {
    match document {
        InstructionDocument::Main => {
            let doc = bundle.main.ok_or(ResourceError::NotFound)?;
            Ok(InstructionRead {
                mime: MIME_MARKDOWN,
                text: doc.text,
                digest: doc.digest,
            })
        }
        InstructionDocument::Local => {
            let doc = bundle.local.ok_or(ResourceError::NotFound)?;
            Ok(InstructionRead {
                mime: MIME_TEXT,
                text: doc.text,
                digest: doc.digest,
            })
        }
        InstructionDocument::Index => {
            let text =
                serde_json::to_string_pretty(&bundle.index).map_err(|_| ResourceError::Io)?;
            let digest = workspace_resources::digest_bytes(text.as_bytes());
            Ok(InstructionRead {
                mime: MIME_JSON,
                text,
                digest,
            })
        }
    }
}

#[cfg(test)]
#[path = "instructions_test.rs"]
mod tests;
