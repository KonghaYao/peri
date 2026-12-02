//! Strict cron + IANA timezone semantics of an automation schedule.
//!
//! The dialect is exactly five fields. Before croner sees the expression, this
//! module rejects the Quartz spellings this contract does not accept (`@`
//! nicknames, `?`, `#`, and the `L`/`W` modifiers) so a schedule cannot mean
//! something different from what the official five-field form says. Month and
//! weekday English names stay accepted.
//!
//! DST follows `croner 4.0.1` and is written into the contract: a fixed-time
//! occurrence inside a spring-forward gap runs at the first valid instant after
//! the gap (02:30 becomes 03:00 local), and a fixed time inside a repeated fall
//! hour runs once. The occurrence identity is the resolved Unix second, so
//! `(automation_id, scheduled_at)` deduplicates exactly identical instants.

use std::str::FromStr;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use croner::parser::{CronParser, Seconds, Year};
use croner::Cron;

use crate::domain::{AutomationSchedule, SwarmError};

/// Upper bound of the stored `timezone` string (`plan §5.1`).
pub const MAX_TIMEZONE_BYTES: usize = 64;

/// Parse the strict five-field expression.
///
/// `Seconds::Disallowed` and `Year::Disallowed` pin the token count; the
/// nickname/modifier gate runs first so croner never expands a spelling this
/// contract does not expose.
pub(crate) fn parse_cron(expression: &str) -> Result<Cron, SwarmError> {
    let trimmed = expression.trim();
    if trimmed.is_empty() {
        return Err(SwarmError::invalid_cron_expression("must not be empty"));
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() != 5 {
        return Err(SwarmError::invalid_cron_expression(
            "expected exactly five fields",
        ));
    }
    for token in &tokens {
        if let Some(reason) = unsupported_token(token) {
            return Err(SwarmError::invalid_cron_expression(reason));
        }
    }
    CronParser::builder()
        .seconds(Seconds::Disallowed)
        .year(Year::Disallowed)
        .sloppy_ranges(false)
        .build()
        .parse(trimmed)
        .map_err(|_| SwarmError::invalid_cron_expression("not a valid cron expression"))
}

/// Whether one token uses a spelling outside the five-field dialect.
///
/// `L`/`W` are only modifiers when they appear next to a number (`5L`, `15W`,
/// `LW`); a plain English name such as `JUL` or `WED`, including inside a list,
/// carries no digit and stays accepted.
fn unsupported_token(token: &str) -> Option<&'static str> {
    let upper = token.to_ascii_uppercase();
    if upper.contains('@') {
        return Some("nicknames such as @daily are not accepted");
    }
    if upper.contains('?') {
        return Some("'?' is not accepted; use '*'");
    }
    if upper.contains('#') {
        return Some("'#' is not accepted");
    }
    let has_digit = upper.chars().any(|character| character.is_ascii_digit());
    if upper.contains('L') && (has_digit || upper == "L" || upper.contains("LW")) {
        return Some("'L' is not accepted");
    }
    if upper.contains('W') && (has_digit || upper == "W") {
        return Some("'W' is not accepted");
    }
    None
}

/// Resolve an IANA zone. The input string is what gets stored and echoed.
pub(crate) fn parse_timezone(timezone: &str) -> Result<Tz, SwarmError> {
    if timezone.is_empty() || timezone.len() > MAX_TIMEZONE_BYTES {
        return Err(SwarmError::invalid_timezone(timezone));
    }
    Tz::from_str(timezone).map_err(|_| SwarmError::invalid_timezone(timezone))
}

/// First occurrence strictly after `after` (Unix seconds), in `timezone`.
pub(crate) fn next_occurrence(
    expression: &str,
    timezone: &str,
    after: i64,
) -> Result<i64, SwarmError> {
    let cron = parse_cron(expression)?;
    let zone = parse_timezone(timezone)?;
    let after = DateTime::<Utc>::from_timestamp(after, 0)
        .ok_or_else(|| SwarmError::invalid_cron_expression("timestamp is out of range"))?;
    cron.find_next_occurrence(&after.with_timezone(&zone), false)
        .map(|occurrence| occurrence.timestamp())
        .map_err(|_| SwarmError::invalid_cron_expression("no occurrence can be computed"))
}

/// Validate a schedule and return its first `next_run_at`.
///
/// A periodic schedule is resolved once here, so an expression that parses but
/// can never match (for example February 30) is a `400` at create time instead
/// of a row that silently never fires. A one-time schedule is due at `run_at`;
/// the request layer has already checked it is not in the past.
pub(crate) fn initial_next_run_at(
    schedule: &AutomationSchedule,
    now: i64,
) -> Result<i64, SwarmError> {
    match schedule {
        AutomationSchedule::Periodic {
            expression,
            timezone,
        } => next_occurrence(expression, timezone, now),
        AutomationSchedule::Once { run_at } => Ok(*run_at),
    }
}

/// Next occurrence stored when a one-time schedule is resumed.
///
/// A `run_at` still ahead is preserved. An expired one re-runs immediately,
/// but the resumed occurrence must be a different Unix second than `run_at`:
/// the original occurrence already owns its `(automation_id, scheduled_at)`
/// row, and that uniqueness is what prevents duplicate delivery (`plan §5.1`).
/// The equality case therefore moves one second forward instead of reusing a
/// possibly already-delivered occurrence.
pub(crate) fn resumed_next_run_at(run_at: i64, now: i64) -> i64 {
    match run_at.cmp(&now) {
        std::cmp::Ordering::Greater => run_at,
        std::cmp::Ordering::Equal => run_at.saturating_add(1),
        std::cmp::Ordering::Less => now,
    }
}

#[cfg(test)]
#[path = "cron_test.rs"]
mod tests;
