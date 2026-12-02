//! 一页列表：扫描 → 排序 → keyset 游标 → 切片 → 下一页游标。
//!
//! 排序键是逻辑路径的**组件序列**，逐组件按 JS 字符串比较（UTF-16 code unit）。
//! 不能用 Rust `str` 的字节序：UTF-8 字节序会把补充平面字符排到所有 BMP 字符之后，
//! 而 JS 里它们的首单元是 `D800-DBFF`，落在 `E000-FFFF` 之前。
//!
//! 扫描在 `spawn_blocking` 里跑（`openat` 链与 `readdir` 是阻塞系统调用），
//! HTTP runtime 不被单个大目录拖住。

use std::cmp::Ordering;
use std::path::Path;

use serde::Serialize;

use crate::errors::{ErrorCode, SwarmError};

use super::cursor::{encode_cursor, Cursor, FileOrder};
use super::path::{self, logical_path};
use super::walk::{self, ScannedEntry};
use super::{MAX_LIST_ENTRIES, MAX_LIST_LIMIT};

/// 列表请求的已校验参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListOptions {
    /// 逻辑过滤目录（缺省 `/workspace`）。
    pub(crate) dir: String,
    /// 排序方向。
    pub(crate) order: FileOrder,
    /// 1..=100。
    pub(crate) limit: usize,
    /// 上一页的排他位置。
    pub(crate) after: Option<Cursor>,
}

/// 一个文件条目；JSON 字段名与 Bun 一致（`path`、`sizeBytes`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileEntry {
    pub(crate) path: String,
    pub(crate) size_bytes: u64,
}

/// 一页列表；`hasMore`/`next` 恒在。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FilePage {
    pub(crate) data: Vec<FileEntry>,
    pub(crate) has_more: bool,
    pub(crate) next: Option<String>,
}

impl FilePage {
    pub(crate) fn empty() -> Self {
        Self {
            data: Vec::new(),
            has_more: false,
            next: None,
        }
    }
}

fn invalid_limit() -> SwarmError {
    SwarmError::new(
        ErrorCode::InvalidRequest,
        format!("limit must be an integer between 1 and {MAX_LIST_LIMIT}."),
    )
}

/// 生产路径：固定 5 万条扫描预算。
///
/// `root` 是 manager 的沙箱根目录；布局固定为 `<root>/<sandboxId>/workspace`，
/// 与 `bindings.workspacePath` 无关（调用方已校验两者一致）。
pub(crate) async fn list_workspace_files(
    root: &Path,
    sandbox_id: &str,
    options: ListOptions,
) -> Result<FilePage, SwarmError> {
    list_with_budget(root, sandbox_id, options, MAX_LIST_ENTRIES).await
}

/// 带预算的列表入口；测试用小预算覆盖边界，生产只用 5 万。
pub(crate) async fn list_with_budget(
    root: &Path,
    sandbox_id: &str,
    options: ListOptions,
    budget: usize,
) -> Result<FilePage, SwarmError> {
    if options.limit == 0 || options.limit > MAX_LIST_LIMIT {
        return Err(invalid_limit());
    }
    let filter = path::validate_workspace_path(&options.dir, true)?;

    let root = root.to_path_buf();
    let sandbox_id = sandbox_id.to_owned();
    let outcome = tokio::task::spawn_blocking(move || {
        walk::scan_workspace(&root, &sandbox_id, &filter, budget)
    })
    .await
    .map_err(|_| {
        SwarmError::new(
            ErrorCode::InternalError,
            "the workspace scan task did not finish.",
        )
    })??;
    let Some(outcome) = outcome else {
        return Ok(FilePage::empty());
    };
    page_from_entries(outcome.entries, &options)
}

/// 排序、应用排他游标并切片。
fn page_from_entries(
    mut entries: Vec<ScannedEntry>,
    options: &ListOptions,
) -> Result<FilePage, SwarmError> {
    entries.sort_by(|left, right| compare_segments(&left.segments, &right.segments));
    if options.order == FileOrder::Desc {
        entries.reverse();
    }
    let after = options
        .after
        .as_ref()
        .map(|cursor| path::validate_listing_key(&cursor.path))
        .transpose()?;
    let window: Vec<ScannedEntry> = match &after {
        None => entries,
        Some(after) => entries
            .into_iter()
            .filter(|entry| {
                let ordering = compare_segments(&entry.segments, after);
                match options.order {
                    FileOrder::Asc => ordering.is_gt(),
                    FileOrder::Desc => ordering.is_lt(),
                }
            })
            .collect(),
    };
    let has_more = window.len() > options.limit;
    let page: Vec<ScannedEntry> = window.into_iter().take(options.limit).collect();
    let next = if has_more {
        page.last()
            .map(|entry| encode_cursor(options.order, &logical_path(&entry.segments)))
    } else {
        None
    };
    Ok(FilePage {
        data: page
            .into_iter()
            .map(|entry| FileEntry {
                path: logical_path(&entry.segments),
                size_bytes: entry.size_bytes,
            })
            .collect(),
        has_more,
        next,
    })
}

/// 组件序列比较：逐组件用 UTF-16 code unit 序，短前缀更小。
pub(crate) fn compare_segments(left: &[String], right: &[String]) -> Ordering {
    for (left, right) in left.iter().zip(right) {
        let ordering = left.encode_utf16().cmp(right.encode_utf16());
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    left.len().cmp(&right.len())
}

#[cfg(all(test, unix))]
#[path = "list_test.rs"]
mod tests;
