//! A session name is derived only from a delivered user's own text.
use std::collections::BTreeSet;

use peri_acp_types::messages::{ContentBlock, MessageContent};
use peri_model::{ModelMessage, ModelRequest};
use serde::Deserialize;

const INSTRUCTIONS: &str = include_str!("title/prompt.txt");
const MAX_TITLE: usize = 48;
const HALF_INPUT: usize = 512;

fn text_blocks(content: &MessageContent) -> Vec<&str> {
    match content {
        MessageContent::Text(text) => vec![text.as_str()],
        MessageContent::Blocks(items) => items
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
                _ => None,
            })
            .collect(),
        MessageContent::Raw(items) => items
            .iter()
            .filter(|block| matches!(block["type"].as_str(), Some("text" | "input_text")))
            .filter_map(|block| block["text"].as_str())
            .filter(|text| !text.trim().is_empty())
            .collect(),
    }
}

/// A deterministic title from the first user message, used when LLM naming cannot produce one.
///
/// Unlike `seed`, it never rejects greetings, slash commands, or attachment-only input: every
/// delivered root-session message must leave a non-empty title.
pub fn fallback(content: &MessageContent) -> String {
    let raw = text_blocks(content).join(" ");
    let mut normalized = String::new();
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch.is_whitespace() || ch.is_control() {
            pending_space = !normalized.is_empty();
        } else {
            if pending_space {
                normalized.push(' ');
                pending_space = false;
            }
            normalized.push(ch);
        }
    }
    if normalized.is_empty() {
        return "新会话".to_owned();
    }
    if normalized.chars().count() <= MAX_TITLE {
        return normalized;
    }
    let mut truncated: String = normalized.chars().take(MAX_TITLE - 1).collect();
    while truncated.ends_with(char::is_whitespace) {
        truncated.pop();
    }
    truncated.push('…');
    truncated
}

/// Slash commands (including nested names and argument forms) never feed the title prompt.
fn slash_command_only(key: &str) -> bool {
    let Some(rest) = key.strip_prefix('/') else {
        return false;
    };
    let Some(command) = rest.split_whitespace().next() else {
        return false;
    };
    !command.is_empty()
        && command.bytes().all(|b| {
            b.is_ascii_alphabetic() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b':' | b'/')
        })
        && !command.starts_with('/')
        && !command.ends_with('/')
        && !command.contains("//")
}

pub fn seed(content: &MessageContent) -> Option<String> {
    // Keep both ends: an error log or a handoff often precedes the actual request.
    let blocks = text_blocks(content);
    let chars = blocks
        .iter()
        .flat_map(|block| block.chars().chain(std::iter::once('\n')));
    let mut head: String = chars.clone().take(HALF_INPUT * 2 + 1).collect();
    if head.chars().count() > HALF_INPUT * 2 {
        head = head.chars().take(HALF_INPUT).collect();
        let tail: Vec<_> = chars.rev().take(HALF_INPUT).collect();
        head.push_str("\n…\n");
        head.extend(tail.into_iter().rev());
    }
    let text = head.trim();
    let key = text.trim_matches(|c: char| c.is_whitespace() || "。.!！?？".contains(c));
    let command_only = slash_command_only(key);
    if key.is_empty()
        || command_only
        || only_filler_words(key)
        || matches!(
            key.to_ascii_lowercase().as_str(),
            "hi" | "hello"
                | "ok"
                | "okay"
                | "yes"
                | "thanks"
                | "continue"
                | "好"
                | "好的"
                | "你好"
                | "嗯"
                | "谢谢"
                | "继续"
                | "看看这个"
                | "帮我看看这个"
        )
    {
        return None;
    }
    Some(text.to_owned())
}

fn only_filler_words(text: &str) -> bool {
    const FILLER: &[&str] = &[
        "a", "an", "the", "it", "this", "that", "there", "you", "can", "could", "would", "please",
        "again", "another", "take", "look", "at", "start", "with", "review", "previous", "issue",
        "task", "continue", "check", "on", "me", "for", "do", "now",
    ];
    text.is_ascii()
        && text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .all(|word| FILLER.contains(&word.to_ascii_lowercase().as_str()))
}

fn asks_for_plan(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "draft a plan",
        "write a plan",
        "give me a plan",
        "规划",
        "给我方案",
        "给我修复方案",
        "给个方案",
        "写个方案",
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
}

pub fn request(seed: &str) -> ModelRequest {
    let mut instruction = INSTRUCTIONS.trim_end().to_owned();
    if chinese_request(seed) {
        instruction
            .push_str("\nUse Chinese (中文) for the title. Aim for 8–20 Chinese characters.");
    } else if seed.is_ascii()
        && seed.split_whitespace().any(|w| {
            matches!(
                w.to_ascii_lowercase().as_str(),
                "why"
                    | "how"
                    | "the"
                    | "does"
                    | "compare"
                    | "investigate"
                    | "fix"
                    | "design"
                    | "plan"
                    | "add"
            )
        })
    {
        instruction.push_str("\nWrite the title in English. Aim for 3–7 words.");
    } else {
        instruction.push_str("\nWrite the title in the language of the user's request.");
    }
    if asks_for_plan(seed) {
        instruction.push_str("\nThis request asks for a plan. Name the plan and the affected subject. Omit secondary protocol names and thresholds if necessary.");
    }
    let ids = tickets(seed);
    if ids.len() == 1 {
        if let Some(id) = ids.first() {
            instruction.push_str(&format!("\nKeep the ticket reference #{id} verbatim."));
        }
    }
    ModelRequest::new(vec![
        ModelMessage::system_text(instruction),
        ModelMessage::user_text(seed),
    ])
    .with_max_tokens(192)
}

fn han(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{9fff}' | '\u{20000}'..='\u{2ebef}')
}

fn chinese_request(text: &str) -> bool {
    text.chars().any(han)
        && !text
            .chars()
            .any(|c| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{ac00}'..='\u{d7a3}'))
}

fn tickets(text: &str) -> BTreeSet<&str> {
    let mut ids = BTreeSet::new();
    for marker in ["#", "/issues/", "/pull/"] {
        for (start, _) in text.match_indices(marker) {
            let rest = &text[start + marker.len()..];
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            let continues_identifier = rest
                .as_bytes()
                .get(digits)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_');
            if digits > 0 && !continues_identifier {
                ids.insert(&rest[..digits]);
            }
        }
    }
    ids
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    title: Option<String>,
}

fn strip_json_fence(response: &str) -> &str {
    let trimmed = response.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let (info, body) = match rest.split_once('\n') {
            Some((info, body)) => (info.trim(), body),
            None => {
                let split = rest
                    .find(|c: char| c.is_whitespace() || c == '{')
                    .unwrap_or(rest.len());
                (rest[..split].trim(), rest[split..].trim())
            }
        };
        if !info.is_empty() && !info.eq_ignore_ascii_case("json") {
            return trimmed;
        }
        let body = body.trim();
        return match body.rfind("```") {
            Some(index) if body[index + 3..].trim().is_empty() => body[..index].trim_end(),
            _ => body,
        };
    }
    // 单反引号包裹的 JSON（可含首尾空白）；只剥外层这一对，标题内反引号仍由 parse 拒绝。
    if let Some(inner) = trimmed
        .strip_prefix('`')
        .and_then(|rest| rest.strip_suffix('`'))
    {
        if !inner.starts_with('`') && !inner.ends_with('`') {
            return inner.trim();
        }
    }
    trimmed
}

/// A malformed or unsupported name leaves the session eligible for clarification.
pub fn parse(response: &str, seed: &str) -> Option<String> {
    let value: Reply = serde_json::from_str(strip_json_fence(response)).ok()?;
    let raw = value.title?;
    let title = raw.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE ||
        raw.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')) ||
        title.contains(['<', '>', '`', '{', '}']) || title.contains("://") ||
        !title.chars().any(char::is_alphanumeric) {
        return None;
    }
    let key = title.to_lowercase();
    if matches!(
        key.as_str(),
        "查看"
            | "继续"
            | "开始"
            | "检查"
            | "分析"
            | "修复"
            | "优化"
            | "未命名"
            | "新会话"
            | "从哪里开始"
            | "从那里开始"
            | "从这里开始"
            | "review"
            | "investigate"
            | "continue"
            | "untitled"
            | "new session"
    ) || only_filler_words(&key)
        || key.contains("那个东西")
        || key.contains("那件事")
    {
        return None;
    }
    let wanted = tickets(seed);
    let actual = tickets(title);
    if !actual.is_subset(&wanted)
        || (chinese_request(seed) && !title.chars().any(han))
        || (seed.is_ascii() && title.chars().any(han))
    {
        return None;
    }
    let mut name = title.to_owned();
    if asks_for_plan(seed)
        && !["plan", "design", "方案", "规划", "计划", "设计"]
            .iter()
            .any(|w| key.contains(w))
    {
        if chinese_request(seed) {
            name.push_str("方案");
        } else if seed.is_ascii() {
            name = format!("Plan: {title}");
        }
    }
    if wanted.len() == 1 && actual.is_empty() {
        name = format!("#{} {name}", wanted.first()?);
    }
    (name.chars().count() <= MAX_TITLE).then_some(name)
}

#[cfg(test)]
#[path = "title_test.rs"]
mod tests;
