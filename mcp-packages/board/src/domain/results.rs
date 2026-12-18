//! Oversized worker results are persisted before the Board record is shortened.
//! The stored note and thread evidence stay within `MAX_RESULT_UTF16` UTF-16
//! units and point at the complete UTF-8 file whenever persistence succeeds.
use super::journal::ProjectFiles;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use tokio::task::spawn_blocking;

pub(super) const MAX_RESULT_UTF16: usize = 1000;
/// Keep the marker plus path readable before spending the remaining budget on
/// the prefix summary. Longer absolute paths fall back to a board-relative path.
pub(super) const MAX_PATH_UTF16: usize = 400;
const FAILURE_REASON_UTF16: usize = 240;

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn truncate_utf16(text: &str, max_units: usize) -> &str {
    let mut used = 0;
    for (index, character) in text.char_indices() {
        let next = used + character.len_utf16();
        if next > max_units {
            return &text[..index];
        }
        used = next;
    }
    text
}

pub(super) fn display_path(path: &Path, board_dir: &Path, max_path_utf16: usize) -> String {
    let absolute = path.to_string_lossy().into_owned();
    if utf16_len(&absolute) <= max_path_utf16 {
        return absolute;
    }
    path.strip_prefix(board_dir)
        .ok()
        .map(|rest| rest.to_string_lossy().into_owned())
        .filter(|rest| !rest.is_empty())
        .unwrap_or_else(|| {
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        })
}

fn assemble(marker: String, content: &str) -> String {
    let marker_units = utf16_len(&marker);
    if marker_units >= MAX_RESULT_UTF16 {
        return truncate_utf16(&marker, MAX_RESULT_UTF16).to_owned();
    }
    let budget = MAX_RESULT_UTF16 - marker_units - 1;
    let prefix = truncate_utf16(content, budget);
    if prefix.is_empty() {
        marker
    } else {
        format!("{marker}\n{prefix}")
    }
}

fn failure_record(units: usize, error: &io::Error, content: &str) -> String {
    let reason: String = error
        .to_string()
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let reason = truncate_utf16(reason.trim(), FAILURE_REASON_UTF16);
    assemble(
        format!("[truncated: {units} UTF-16 units; full result persistence failed: {reason}]"),
        content,
    )
}

fn result_paths(
    board_dir: &Path,
    task_id: &str,
    claim_key: &str,
    epoch: u64,
) -> (PathBuf, PathBuf) {
    let dir = board_dir.join("results");
    let path = dir.join(format!("task-{task_id}-epoch-{epoch}-{claim_key}.txt"));
    (dir, path)
}

async fn write_result(dir: PathBuf, path: PathBuf, content: String) -> io::Result<PathBuf> {
    spawn_blocking(move || {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(&dir)?;
        // symlink_metadata does not follow links, so a planted results link is
        // rejected instead of redirecting private task results elsewhere.
        if !fs::symlink_metadata(&dir)?.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "board results path must be a directory",
            ));
        }
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_file() => {
                if fs::read(&path)? == content.as_bytes() {
                    return Ok(path);
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut temp = NamedTempFile::new_in(&dir)?;
        temp.write_all(content.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist(&path).map_err(|error| error.error)?;
        #[cfg(unix)]
        fs::File::open(&dir)?.sync_all()?;
        Ok(path)
    })
    .await
    .map_err(|error| io::Error::other(format!("result write task failed: {error}")))?
}

/// Return the bounded record stored as the task result and thread evidence.
/// Results at or below the UTF-16 limit keep their trimmed text unchanged and
/// never touch disk; larger results are written verbatim as UTF-8 first.
pub(super) async fn record(
    files: &ProjectFiles,
    task_id: &str,
    claim_key: &str,
    epoch: u64,
    result: &str,
) -> String {
    record_with_path_limit(files, task_id, claim_key, epoch, result, MAX_PATH_UTF16).await
}

/// `max_path_utf16` is injectable so tests can exercise path fallback without
/// creating an OS-length directory that Windows SQLite cannot open.
pub(super) async fn record_with_path_limit(
    files: &ProjectFiles,
    task_id: &str,
    claim_key: &str,
    epoch: u64,
    result: &str,
    max_path_utf16: usize,
) -> String {
    let content = result.trim();
    if content.is_empty() {
        return String::new();
    }
    let units = utf16_len(content);
    if units <= MAX_RESULT_UTF16 {
        return content.to_owned();
    }
    let board_dir = files.dir();
    let (dir, path) = result_paths(board_dir, task_id, claim_key, epoch);
    let location = display_path(&path, board_dir, max_path_utf16);
    match write_result(dir, path, result.to_owned()).await {
        Ok(_) => assemble(
            format!("[truncated: {units} UTF-16 units; full result saved to {location}]"),
            content,
        ),
        Err(error) => failure_record(units, &error, content),
    }
}
