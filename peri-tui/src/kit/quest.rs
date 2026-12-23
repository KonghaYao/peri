//! Quest is an opt-in projection of the existing thread. These envelopes are
//! the only wire convention. No secondary transcript or execution queue.
use crate::i18n::{tr, tr_args};
use crate::kit::atoms;
use ratatui_kit::prelude::Atom;
use std::borrow::Cow;

pub(crate) mod composer;
pub(crate) mod marks;
pub(crate) mod session;
pub(crate) use composer::{
    DRAFTS, REPLY, REPLY_SENT, ReplyTarget, bind_new_quest, cancel_reply, is_pending_new,
    observe_quest, reply_sent, reply_switching, reset, select_reply,
};
pub(crate) use session::{
    QuestRequestMode, begin_history_load, complete_history_load, complete_history_load_generation,
    install_session_boundary, mark_history_partial, mark_history_timeout, marker_for_boundary,
    note_live_submission, record_request_mode, session_active, sync_session_mode,
};

/// Quest beta 键（`BETA_FLAGS` 登记；未配置或显式 false 时关闭）。
pub const QUEST_MODE_BETA: &str = peri_config::betas::QUEST_MODE;

/// 读取本地 beta 配置；未配置默认关闭，只有显式 `true` 才开启 Quest。
#[must_use]
pub fn quest_mode_beta_enabled(config: &crate::config::PeriConfig) -> bool {
    config.config.betas.get(QUEST_MODE_BETA).unwrap_or(false)
}

/// 从合并快照的 beta 投影读取同一语义：只有显式 `true` 才开启。
#[must_use]
pub fn quest_mode_beta_enabled_from_flags(flags: &peri_config::betas::BetaFlags) -> bool {
    flags
        .value(QUEST_MODE_BETA)
        .is_some_and(|value| value.enabled)
}

/// 启动读取：优先配置快照的 beta 投影，无快照时回退配置的有效 betas；缺省 false。
#[must_use]
pub fn quest_mode_beta_at_startup(
    snapshot: Option<&crate::config::ConfigurationSnapshot>,
    config: &crate::config::PeriConfig,
) -> bool {
    snapshot
        .map(|snapshot| quest_mode_beta_enabled_from_flags(snapshot.flags()))
        .unwrap_or_else(|| quest_mode_beta_enabled(config))
}

/// 启动时把 beta 配置写入运行开关（只写一次；无热重载）。
pub fn apply_quest_mode_beta(enabled: bool) {
    atoms::QUEST_MODE.set(enabled);
}

pub(crate) fn enabled() -> bool {
    atoms::QUEST_MODE.get()
}

// Use the random suffix. A window of recent history cannot supply a safe
// monotonic counter, particularly after re-opening a thread or a rewind.
pub(crate) fn new_prompt(text: &str) -> String {
    let id = uuid::Uuid::now_v7().simple().to_string();
    format!("[Q{}] {text}", &id[16..])
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix('Q').is_some_and(|suffix| {
        (1..=32).contains(&suffix.len()) && suffix.bytes().all(|c| c.is_ascii_alphanumeric())
    })
}

// Read only the beginning of each logical bubble, even for large streaming
// messages. A partial prefix never produces a visible row.
fn header<'a>(text: &'a str, prefix: &str) -> Option<(&'a str, &'a str)> {
    let rest = text.strip_prefix(prefix)?;
    let n = rest.as_bytes().iter().take(34).position(|c| *c == b']')?;
    let id = &rest[..n];
    valid_id(id).then(|| (id, &rest[n + 1..]))
}

fn parse_agent(text: &str) -> Option<(&str, &str)> {
    let (id, body) = header(text, "[replay:")?;
    let body = body.strip_prefix(' ').unwrap_or(body);
    (!body.trim().is_empty()).then_some((id, body))
}

// A steer can arrive at a tool boundary. Several labelled replies may
// then share one assistant bubble. Only the Quest projection splits them.
pub(crate) fn replies(mut text: &str, live: bool) -> impl Iterator<Item = (&str, &str)> {
    std::iter::from_fn(move || {
        loop {
            let (id, body) = parse_agent(text)?;
            let Some(index) = next_reply(body, live) else {
                text = "";
                return Some((id, body));
            };
            text = &body[index..];
            let answer = body[..index].trim_end_matches(['\r', '\n']);
            if !answer.trim().is_empty() {
                return Some((id, answer));
            }
        }
    })
}

fn next_reply(body: &str, live: bool) -> Option<usize> {
    use pulldown_cmark_012::{Event, Parser, Tag};

    // Parse each reply's Markdown after stripping its own marker. A fence
    // can open on that very line. Ordinary single replies need no parser.
    let mut code = None;
    for (newline, _) in body.match_indices("\n[") {
        let index = newline + 1;
        let tail = &body[index..];
        let partial = (live && "[replay:Q".starts_with(tail))
            || tail.strip_prefix("[replay:").is_some_and(valid_id);
        if !partial && header(tail, "[replay:").is_none() {
            continue;
        }
        if !body[..index].contains(['`', '~']) {
            return Some(index);
        }
        let ranges = code.get_or_insert_with(|| {
            Parser::new(body)
                .into_offset_iter()
                .filter_map(|(event, range)| {
                    matches!(event, Event::Start(Tag::CodeBlock(_))).then_some(range)
                })
                .peekable()
        });
        while ranges.next_if(|range| range.end <= index).is_some() {}
        if !ranges.peek().is_some_and(|range| range.contains(&index)) {
            return Some(index);
        }
    }
    None
}

pub(crate) fn parse_user(text: &str) -> Option<(&str, &str)> {
    let (id, tail) = header(text, "[")?;
    if let Some(body) = tail.strip_prefix(' ') {
        return Some((id, body));
    }
    let (_, body) = quoted(tail)?;
    Some((id, body))
}

pub(crate) fn user_text(text: &str, attachments: usize) -> Cow<'_, str> {
    if attachments == 0 {
        // Text-only history can lose the attachments of an image-only prompt.
        if text.trim().is_empty() {
            return Cow::Owned(tr("quest-no-text"));
        }
        return Cow::Borrowed(text);
    }
    Cow::Owned(tr_args(
        "app-submit-attachments",
        &[
            ("input".into(), text.into()),
            ("count".into(), (attachments as u64).into()),
        ],
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Quote {
    pub(crate) id: String,
    pub(crate) original: String,
    pub(crate) answer: Option<String>,
}

fn excerpt(text: &str, limit: usize) -> String {
    let mut chars = text.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut out: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

impl Quote {
    pub(crate) fn new(id: &str, original: &str, latest_answer: Option<&str>) -> Self {
        Self {
            id: id.to_string(),
            original: excerpt(original, 200),
            answer: latest_answer.map(|s| excerpt(s, 480)),
        }
    }

    // A newline directly after ']' distinguishes our own quoted envelope
    // from user-authored Markdown quotes inside a normal prompt.
    pub(crate) fn wire(&self, draft: &str) -> String {
        let mut text = format!("[{}]\n> Quest: {}", self.id, self.original);
        if let Some(answer) = &self.answer {
            text.push_str("\n> Peri: ");
            text.push_str(answer);
        }
        format!("{text}\n\n{draft}")
    }
}

type Reference<'a> = (&'a str, Option<&'a str>);
fn quoted(tail: &str) -> Option<(Reference<'_>, &str)> {
    let (quote, body) = tail.strip_prefix("\n> Quest: ")?.split_once("\n\n")?;
    let fields = quote
        .split_once("\n> Peri: ")
        .map_or((quote, None), |(p, a)| (p, Some(a)));
    Some((fields, body))
}

pub(crate) static NEW_PROMPT: Atom<u64> = Atom::new(|| 0);
pub(crate) fn show_new_prompt() {
    NEW_PROMPT.set(NEW_PROMPT.get().wrapping_add(1));
}

pub(crate) fn referenced_original(text: &str) -> Option<&str> {
    let (_, tail) = header(text, "[")?;
    let ((original, _), _) = quoted(tail)?;
    Some(original)
}

pub(crate) fn is_reply(wire: &str) -> bool {
    referenced_original(wire).is_some()
}

pub(crate) fn reply_quote(wire: &str) -> Option<Quote> {
    let (id, tail) = header(wire, "[")?;
    let ((original, answer), _) = quoted(tail)?;
    Some(Quote {
        id: id.to_owned(),
        original: original.to_owned(),
        answer: answer.map(str::to_owned),
    })
}

pub(crate) fn notify(key: &str, reason: &str) {
    atoms::NOTIFICATION.set(Some(atoms::Notification {
        message: format!("{} {reason}", crate::i18n::tr(key)),
        until: peri_time::monotonic_now() + std::time::Duration::from_secs(6),
    }));
}

#[cfg(test)]
#[path = "quest_test.rs"]
mod tests;
