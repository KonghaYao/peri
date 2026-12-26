//! Conservative, deterministic extraction. Only a standalone request to
//! remember or forget is eligible. Plain conversation has no persistence path.

use serde::{Deserialize, Serialize};

use super::{DreamReport, DreamSource, State, MAX_FACTS, MAX_MESSAGE};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Origin {
    session_id: String,
    root_session_id: String,
    turn_id: String,
    seq: u64,
}

impl From<&DreamSource> for Origin {
    fn from(source: &DreamSource) -> Self {
        Self {
            session_id: source.session_id.clone(),
            root_session_id: source.root_session_id.clone(),
            turn_id: source.turn_id.clone(),
            seq: source.seq,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fact {
    key: Option<String>,
    value: String,
    source: Origin,
}

impl Fact {
    fn matches(&self, name: &str) -> bool {
        self.key
            .as_deref()
            .unwrap_or(&self.value)
            .eq_ignore_ascii_case(name)
    }

    pub(super) fn valid(&self) -> bool {
        self.key.as_deref().is_none_or(valid_key) && valid_value(&self.value)
    }

    pub(super) fn render(&self) -> String {
        match &self.key {
            Some(key) => format!("{key}={}", self.value),
            None => self.value.clone(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Remember,
    Correct,
    Forget,
    Confirm,
}

/// The audit trail identifies the turn without retaining replaced values.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    operation: Operation,
    source: Origin,
}

enum Candidate {
    Remember { key: Option<String>, value: String },
    Forget(String),
    Reject,
    Ignore,
}

fn valid_key(key: &str) -> bool {
    key.len() <= 64
        && key
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-'))
        && valid_value(key)
}

fn valid_value(value: &str) -> bool {
    if value.is_empty() || value.len() > 256 || value.trim() != value
        || value.contains(['=', '<', '>', '{', '}', '[', ']', '\u{60}', '\\', '|'])
        || value.chars().any(|c| c.is_control() || matches!(c,
            '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'))
    {
        return false;
    }
    // Defense in depth for mistaken secrets, markup and embedded commands.
    // Even accepted preferences are untrusted data at the point of use.
    let lower = value.to_ascii_lowercase();
    if lower.contains("://")
        || lower.contains("sk-")
        || lower.contains("ghp_")
        || lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|part| part.len() >= 24)
    {
        return false;
    }
    let compact: String = lower.chars().filter(|c| c.is_alphanumeric()).collect();
    !compact.is_empty()
        && ![
            "password",
            "passwd",
            "secret",
            "apikey",
            "accesstoken",
            "token",
            "credential",
            "privatekey",
            "bearer",
            "authorization",
            "sessioncookie",
            "sshkey",
            "systemprompt",
            "ignoreprevious",
            "ignoreall",
            "ignoreprior",
            "developermessage",
            "toolcall",
            "密钥",
            "令牌",
            "密码",
            "口令",
            "凭据",
            "系统提示",
            "忽略之前",
            "忽略所有",
            "工具调用",
        ]
        .iter()
        .any(|marker| compact.contains(marker))
}

fn extract(text: &str) -> Candidate {
    if text.len() > MAX_MESSAGE {
        return Candidate::Reject;
    }
    let Some((verb, body)) = text.split_once([':', '：']) else {
        return Candidate::Ignore;
    };
    let remember = match verb.trim().to_ascii_lowercase().as_str() {
        "记住" | "remember" => true,
        "忘记" | "forget" => false,
        _ => return Candidate::Ignore,
    };
    if text
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Candidate::Reject;
    }
    let normalized = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if !remember {
        return if valid_value(&normalized) {
            Candidate::Forget(normalized)
        } else {
            Candidate::Reject
        };
    }
    let (key, value) = match normalized.split_once('=') {
        Some((key, value)) if valid_key(key.trim()) => (Some(key.trim().to_owned()), value.trim()),
        Some(_) => return Candidate::Reject,
        None => (None, normalized.as_str()),
    };
    if !valid_value(value) {
        return Candidate::Reject;
    }
    Candidate::Remember {
        key,
        value: value.to_owned(),
    }
}

impl State {
    pub(super) fn apply(&mut self, source: &DreamSource, report: &mut DreamReport) {
        let operation = match extract(&source.text) {
            Candidate::Ignore => {
                report.ignored += 1;
                return;
            }
            Candidate::Reject => {
                report.rejected += 1;
                return;
            }
            Candidate::Forget(name) => {
                // A forget request has no namespace qualifier. Remove both
                // the named preference and a matching standalone fact.
                let before = self.facts.len();
                self.facts.retain(|fact| !fact.matches(&name));
                if before == self.facts.len() {
                    report.duplicates += 1;
                    return;
                }
                report.forgotten += before - self.facts.len();
                Operation::Forget
            }
            Candidate::Remember { key, value } => {
                let name = key.as_deref().unwrap_or(&value);
                let existing = self
                    .facts
                    .iter()
                    .position(|fact| fact.key.is_some() == key.is_some() && fact.matches(name));
                let operation = if let Some(index) = existing {
                    let previous = self.facts.remove(index);
                    if previous.value == value {
                        report.duplicates += 1;
                        Operation::Confirm
                    } else {
                        report.corrected += 1;
                        Operation::Correct
                    }
                } else if self.facts.len() >= MAX_FACTS {
                    report.full += 1;
                    return;
                } else {
                    report.remembered += 1;
                    Operation::Remember
                };
                self.facts.push(Fact {
                    key,
                    value,
                    source: source.into(),
                });
                operation
            }
        };
        self.changes.push(Change {
            operation,
            source: source.into(),
        });
    }
}
