//! The full UTF-8 result and the bounded Board evidence share one transaction.
use super::{invalid, label, meta, Result, PLAN, SESSION};
use crate::storage::PeriTx;
use rs_board::Message;
use rusqlite::{params, DatabaseName, OptionalExtension};
use serde_json::{json, Value};

const MAX_RESULT_UTF16: usize = 1000;
const PAGE_BYTES: usize = 8192;

fn truncate_utf16(text: &str, max_units: usize) -> &str {
    let mut used = 0;
    for (index, character) in text.char_indices() {
        used += character.len_utf16();
        if used > max_units {
            return &text[..index];
        }
    }
    text
}

/// Preserve the original bytes, including leading and trailing whitespace.
/// A database error aborts the whole settlement.
pub(super) fn record(tx: PeriTx<'_>, task_id: &str, epoch: u64, result: &str) -> Result<String> {
    let units = result.encode_utf16().count();
    if units <= MAX_RESULT_UTF16 {
        return Ok(result.trim().to_owned());
    }
    tx.db.execute(
        "INSERT INTO peri_result (board_id, task_id, epoch, body) VALUES (?1, ?2, ?3, ?4)",
        params![tx.board_id, task_id, epoch, result.as_bytes()],
    )?;
    let marker = format!(
        "[truncated: {units} UTF-16 units; BoardStatus view=result taskId={task_id} epoch={epoch}]"
    );
    let room = MAX_RESULT_UTF16.saturating_sub(marker.encode_utf16().count() + 1);
    let prefix = truncate_utf16(result.trim(), room);
    Ok(format!("{marker}\n{prefix}"))
}

/// A worker can quote Board markup in plain evidence. Neutralize the two
/// message directives without changing the task result, its digest or the BLOB.
/// Full-width punctuation costs exactly one UTF-16 unit like the original.
pub(super) fn evidence(note: &str) -> String {
    let mut text = String::with_capacity(note.len());
    for line in note.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let info = trimmed.trim_start_matches(['`', '~']).trim_start();
        let schema =
            (trimmed.starts_with("```") || trimmed.starts_with("~~~")) && info.starts_with("json#");
        let mut previous = None;
        for (offset, ch) in line.char_indices() {
            let protected = match ch {
                '#' if schema && offset == line.len() - info.len() + 4 => '＃',
                '@' if !previous
                    .is_some_and(|c: char| c.is_ascii_alphanumeric() || "._-".contains(c)) =>
                {
                    '＠'
                }
                _ => ch,
            };
            text.push(protected);
            previous = Some(ch);
        }
    }
    text
}

/// The caller has already verified the owning session on this task. Each page
/// must independently match its plan and an attempt with a durable outcome.
pub(super) fn page(host: PeriTx<'_>, root: &Message, args: &Value) -> Result<Value> {
    let epoch = args["epoch"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid("result requires a positive epoch"))?;
    if epoch > meta(root)?.epoch {
        return Err(invalid("result requires a settled attempt"));
    }

    let cursor = match args.get("cursor") {
        None => "",
        Some(v) => v.as_str().ok_or_else(bad_cursor)?,
    };
    let tag = format!("{}:{epoch}:", root.id);
    let start = if cursor.is_empty() {
        0
    } else {
        let digits = cursor.strip_prefix(&tag).ok_or_else(bad_cursor)?;
        if digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad_cursor());
        }
        digits.parse::<usize>().map_err(|_| bad_cursor())?
    };

    // The row ID stays inside this transaction. Incremental BLOB I/O bounds
    // SQLite's reads as well as the bytes returned to the host.
    let row_id: i64 = host
        .db
        .query_row(
            "SELECT r.rowid FROM peri_result AS r
         JOIN peri_attempt AS a USING(board_id, task_id, epoch)
         JOIN peri_plan AS p ON p.board_id=r.board_id AND p.session_id=?4 AND p.request_id=?5
         WHERE r.board_id=?1 AND r.task_id=?2 AND r.epoch=?3
           AND a.outcome IN ('completed','failed','blocked')",
            params![
                host.board_id,
                root.id,
                epoch,
                label(root, SESSION),
                label(root, PLAN)
            ],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| invalid("no oversized result for this attempt"))?;
    let blob = host
        .db
        .blob_open(DatabaseName::Main, "peri_result", "body", row_id, true)?;
    let len = blob.len();
    if start >= len {
        return Err(bad_cursor());
    }
    let mut bytes = vec![0; PAGE_BYTES.min(len - start)];
    blob.read_at_exact(&mut bytes, start)?;
    // Start the next page at the first byte of a split UTF-8 code point.
    let result = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(e) if e.error_len().is_none() && len - start > bytes.len() => {
            std::str::from_utf8(&bytes[..e.valid_up_to()]).map_err(|_| bad_cursor())?
        }
        Err(_) => return Err(bad_cursor()),
    };
    let next = start + result.len();
    let cursor = if next < len {
        format!("{tag}{next}")
    } else {
        String::new()
    };
    Ok(json!({"taskId":root.id, "epoch":epoch, "result":result, "cursor":cursor}))
}

fn bad_cursor() -> super::DomainError {
    invalid("invalid result cursor")
}
