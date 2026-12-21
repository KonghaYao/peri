//! Public, attempt-scoped Board evidence. The native settlement field has
//! a hard 1,000 UTF-16 unit limit. Preserve the verdict at the beginning
//! and bind the full reply sequence to that settlement at the end.
use crate::workspace_resources::digest_bytes;
use serde_json::{json, Value};
use std::future::Future;

const PREFIX: &str = "Full evidence in ";
const SEPARATOR: &str = " thread replies for attempt ";
const MAX_PARTS: usize = 64;
const MAX_PAGES: usize = 32;

pub fn verdict(kind: Option<&str>, state: &str, result: Option<&str>) -> Option<&'static str> {
    if !matches!(kind, Some("review" | "verification")) {
        return None;
    }
    match state {
        "completed"
            if result?
                .trim_start()
                .strip_prefix("PASS ")
                .is_some_and(|s| !s.trim().is_empty()) =>
        {
            Some("pass")
        }
        "blocked" | "failed" => Some("fail"),
        _ => None,
    }
}

pub fn summary(
    text: &str,
    epoch: u64,
    parts: usize,
    rejected: bool,
    after: Option<&str>,
) -> String {
    let digest = digest_bytes(text.as_bytes());
    let anchor = after.map(|id| format!("\nafter:{id}")).unwrap_or_default();
    let tail = format!("…\n{PREFIX}{parts}{SEPARATOR}{epoch}.{anchor}\n{digest}");
    let text = text.trim_start();
    let mut preview = if rejected && !text.starts_with("FAIL ") {
        String::from("FAIL ")
    } else {
        String::new()
    };
    let mut units = tail.encode_utf16().count() + preview.len();
    for ch in text.chars() {
        units += ch.len_utf16();
        if units > 1000 {
            break;
        }
        preview.push(ch);
    }
    preview + &tail
}

#[derive(Debug)]
struct Manifest {
    parts: usize,
    digest: Option<String>,
    after: Option<String>,
}

impl Manifest {
    fn parse(text: &str, epoch: u64) -> Result<Option<Self>, &'static str> {
        let (pointer, digest) = if let Some((preview, hash)) = text.rsplit_once("\nsha256:") {
            let Some((_, pointer)) = preview.rsplit_once("…\nFull evidence in ") else {
                return Ok(None);
            };
            (pointer, Some(format!("sha256:{hash}")))
        } else if let Some(pointer) = text.strip_prefix(PREFIX).filter(|s| s.contains(SEPARATOR)) {
            (pointer, None)
        } else {
            return Ok(None);
        };
        let (pointer, after) = match pointer.split_once("\nafter:") {
            Some((pointer, id))
                if digest.is_some()
                    && !id.is_empty()
                    && id.len() <= 16
                    && id.bytes().all(|c| c.is_ascii_digit()) =>
            {
                (pointer, Some(id.to_owned()))
            }
            Some(_) => return Err("invalid evidence anchor"),
            None => (pointer, None),
        };
        let (n, attempt) = pointer
            .split_once(SEPARATOR)
            .ok_or("invalid evidence reference")?;
        let parts = n.parse().map_err(|_| "invalid evidence count")?;
        if attempt != format!("{epoch}.") || !(1..=MAX_PARTS).contains(&parts) {
            return Err("wrong attempt or evidence too large");
        }
        Ok(Some(Self {
            parts,
            digest,
            after,
        }))
    }
}

/// Read only public replies in this root and epoch. Never concatenate
/// partial, edited, ambiguous or out-of-order evidence as a complete result.
/// Older Board settlements predate the digest and remain readable.
pub async fn resolve<F, Fut>(root: &Value, text: &str, mut read: F) -> Result<String, &'static str>
where
    F: FnMut(Value) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
{
    let task = &root["task"];
    let epoch = task["epoch"].as_u64().ok_or("missing epoch")?;
    let Some(manifest) = Manifest::parse(text, epoch)? else {
        return Ok(text.to_owned());
    };
    let id = root["id"].as_str().ok_or("missing task id")?;
    let mut after = manifest.after.unwrap_or_else(|| id.to_owned());
    let mut result = String::new();
    let mut next = 1;
    let prefix = format!("Attempt {epoch} · part ");
    for _ in 0..MAX_PAGES {
        let page = read(json!({"id":id,"after":after,"limit":8}))
            .await
            .map_err(|_| "evidence unavailable")?;
        let m = &page["message"];
        if m["id"] != id
            || m["channel"] != root["channel"]
            || m["createdAt"] != root["createdAt"]
            || m["task"]["epoch"] != epoch
            || m["task"]["state"] != task["state"]
        {
            return Err("task changed during evidence read");
        }
        let replies = page["replies"].as_array().ok_or("invalid thread")?;
        if replies.is_empty() {
            break;
        }
        for r in replies {
            let cursor = r["id"].as_str().ok_or("invalid reply id")?;
            if r["re"] != id || r["channel"] != root["channel"] || cursor == after {
                return Err("wrong thread or stale cursor");
            }
            after = cursor.to_owned();
            let Some(part) = r["text"].as_str().and_then(|s| s.strip_prefix(&prefix)) else {
                continue;
            };
            let Some((number, chunk)) = part.split_once('\n') else {
                continue;
            };
            if number != next.to_string() || r["deleted"] == true || !r["editedAt"].is_null() {
                return Err("missing or modified evidence");
            }
            result.push_str(chunk);
            if next == manifest.parts {
                if let Some(hash) = &manifest.digest {
                    if &digest_bytes(result.as_bytes()) != hash {
                        return Err("evidence digest mismatch");
                    }
                }
                return Ok(result);
            }
            next += 1;
        }
    }
    Err("incomplete evidence")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn board_evidence_is_bound_to_epoch_order_and_digest() {
        let text = format!("PASS {}", "📝".repeat(928));
        let pointer = summary(&text, 2, 2, false, Some("450"));
        assert!(pointer.encode_utf16().count() <= 1000);
        assert_eq!(
            verdict(Some("review"), "completed", Some(&pointer)),
            Some("pass")
        );
        assert_eq!(
            verdict(Some("review"), "blocked", Some(&pointer)),
            Some("fail")
        );
        assert_eq!(verdict(Some("review"), "completed", Some("PASS ")), None);
        let root = json!({"id":"4","channel":"work","task":{"state":"completed","epoch":2}});
        for corrupt in [false, true] {
            let result = resolve(&root, &pointer, |args| {
                let first = args["after"] == "450";
                let piece = if first { "PASS " } else if corrupt { "edited" } else { &text[5..] };
                let reply = json!({"message":root,"replies":[{"id":if first{"451"}else{"452"},"re":"4","channel":"work",
                    "text":format!("Attempt 2 · part {}\n{piece}",if first{1}else{2})}]});
                std::future::ready(Ok(reply))
            }).await;
            if corrupt {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap(), text);
            }
        }
        assert!(Manifest::parse(&pointer, 1).is_err());
        assert!(summary(&text, 2, 2, true, None).starts_with("FAIL "));
    }
}
