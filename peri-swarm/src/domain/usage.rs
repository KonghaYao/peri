//! Token accounting: one turn's persisted usage and aggregates over turns.
//!
//! The gateway is the only writer of `swarm_turns.usage_json`, so this module
//! owns its wire shape (stable, `snake_case`):
//!
//! ```json
//! {
//!   "input_tokens": 0, "output_tokens": 0,
//!   "cache_read_tokens": 0, "cache_creation_tokens": 0,
//!   "total_tokens": 0, "context_used": 0, "context_size": 0,
//!   "model": "…", "request_id": "…", "request_ids": ["…"], "calls": 0,
//!   "model_calls": 0, "request_ids_omitted": 0, "coverage": "partial"
//! }
//! ```
//!
//! The counters use the TUI's accounting rule (`peri-tui/src/cli_print.rs`):
//! `input_tokens` excludes both cache buckets because the provider's
//! `inputTokens` already contains them, and `total_tokens` is the sum of the
//! four counters.
//!
//! Two call counters coexist and must not be conflated:
//!
//! - `calls` keeps its historical meaning: observations that carried a token
//!   count.
//! - `model_calls` counts every observed model call — token samples, provider
//!   “no usage” receipts (`tokensReported=false`) and failed calls alike, and
//!   includes sub-agent calls forwarded into this turn.
//!
//! `coverage` is derived from the pair (`complete` / `partial` / `none`) and is
//! injected at serialization time, never persisted as a field. A turn with
//! calls but no reported token is therefore *unknown*, not free: it still has a
//! `usage` object with `model_calls >= 1` and `coverage = "none"`. Auxiliary
//! model calls (title generation, prediction, compaction) are out of scope for
//! `turn.usage` — that is a stated contract, not “unknown == free”.
//!
//! A host that never negotiated `token_stats` only sends context occupancy
//! (`used`/`size`). Such a turn persists `context_used`/`context_size` and no
//! call count: writing `0` would claim “no calls were made”, which the gateway
//! cannot know.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Upper bound of request ids kept per turn. Older ids are dropped from the
/// front and counted in `request_ids_omitted`; one turn rarely exceeds this.
pub const MAX_TURN_REQUEST_IDS: usize = 32;

/// One normalized `usage_update` observation from the host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsageSample {
    /// Standard `usage_update.used` (context occupancy of the latest prompt).
    pub context_used: Option<u64>,
    /// Standard `usage_update.size` (context window).
    pub context_size: Option<u64>,
    /// Token breakdown from the update `_meta`. `None` = this observation
    /// reported no token count (a call receipt or a context-only update).
    pub tokens: Option<TokenSample>,
    /// `true` = the host proved this update belongs to one LLM call, either by
    /// carrying a token sample or by an explicit `tokensReported=false`
    /// receipt. A legacy context-only update is `false` (not attributable).
    pub call_observed: bool,
    /// Provider model of this observation (kept even when no token was
    /// reported, so a receipt still names the model).
    pub model: Option<String>,
    /// Provider request id; independent from the token sample.
    pub request_id: Option<String>,
    /// Host `stopReason` from the update `_meta`. Parsed for the projection
    /// contract but not persisted: the turn terminal already carries it.
    pub stop_reason: Option<String>,
}

/// One call's token counters, already normalized to the gateway's unit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TokenSample {
    /// Prompt tokens excluding both cache buckets (saturating subtraction).
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// `None` = provider did not report this bucket; `Some(0)` = explicit zero
    /// hit. The two must stay distinguishable.
    pub cache_read_tokens: Option<u64>,
    pub cache_creation_tokens: Option<u64>,
}

impl TokenSample {
    /// The one-total rule shared with the persisted `total_tokens`; a missing
    /// cache bucket contributes zero to the sum but stays absent as a key.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_tokens.unwrap_or(0))
            .saturating_add(self.cache_creation_tokens.unwrap_or(0))
    }
}

/// How much of a turn's model calls carried a provider token count.
///
/// Wire values are `snake_case`; the “calls happened but none reported tokens”
/// case is spelled `none` (an explicit fact, not a missing value).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum UsageCoverage {
    /// Every observed model call reported token counts.
    Complete,
    /// Some calls reported token counts, some did not.
    Partial,
    /// Calls happened, but no call reported token counts.
    #[serde(rename = "none")]
    NoReported,
    /// The aggregate contains turns without a call count (legacy rows); the
    /// totals are a lower bound.
    Unknown,
}

/// The persisted `Turn.usage` object (cumulative for one turn).
///
/// Token counters stay `None` until a `_meta` observation arrives. `context_*`
/// and `model` hold the latest observation; `calls` counts token observations
/// while `model_calls` counts every observed call (see the module docs).
/// `coverage` is derived and injected by [`TurnUsage::to_json`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[derive(utoipa::ToSchema)]
pub struct TurnUsage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_used: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Latest provider request id (the historical field; clients may keep
    /// reading it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Calls that reported a token count (historical semantics).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calls: Option<u64>,
    /// All observed model calls: token samples, no-usage receipts and failed
    /// calls, including sub-agent calls forwarded into this turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_calls: Option<u64>,
    /// Recent provider request ids in observation order (may repeat: providers
    /// may reuse ids). Root and child-agent ids are mixed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_ids: Option<Vec<String>>,
    /// How many older ids were dropped from the front of `request_ids` once it
    /// reached [`MAX_TURN_REQUEST_IDS`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_ids_omitted: Option<u64>,
}

impl TurnUsage {
    /// Fold one observation into the cumulative turn usage.
    ///
    /// Context occupancy, model and request id keep the latest value; call
    /// counters and token counters add up. A receipt (no token sample) still
    /// increments `model_calls` and records its request id.
    pub fn observe(&mut self, sample: &UsageSample) {
        if let Some(used) = sample.context_used {
            self.context_used = Some(used);
        }
        if let Some(size) = sample.context_size {
            self.context_size = Some(size);
        }
        if let Some(model) = &sample.model {
            self.model = Some(model.clone());
        }
        if let Some(request_id) = &sample.request_id {
            self.record_request_id(request_id.clone());
        }
        if sample.call_observed {
            add(&mut self.model_calls, 1);
        }
        let Some(tokens) = &sample.tokens else {
            return;
        };
        add(&mut self.input_tokens, tokens.input_tokens);
        add(&mut self.output_tokens, tokens.output_tokens);
        if let Some(value) = tokens.cache_read_tokens {
            add(&mut self.cache_read_tokens, value);
        }
        if let Some(value) = tokens.cache_creation_tokens {
            add(&mut self.cache_creation_tokens, value);
        }
        self.total_tokens = Some(
            self.input_tokens
                .unwrap_or(0)
                .saturating_add(self.output_tokens.unwrap_or(0))
                .saturating_add(self.cache_read_tokens.unwrap_or(0))
                .saturating_add(self.cache_creation_tokens.unwrap_or(0)),
        );
        add(&mut self.calls, 1);
        debug_assert!(
            self.calls.unwrap_or(0) <= self.model_calls.unwrap_or(0),
            "reported calls cannot exceed observed model calls"
        );
    }

    /// Keep the latest id and append it to the bounded history.
    fn record_request_id(&mut self, request_id: String) {
        self.request_id = Some(request_id.clone());
        let ids = self.request_ids.get_or_insert_with(Vec::new);
        ids.push(request_id);
        while ids.len() > MAX_TURN_REQUEST_IDS {
            ids.remove(0);
            add(&mut self.request_ids_omitted, 1);
        }
    }

    /// Coverage derived from `calls` / `model_calls`; `None` when the turn has
    /// no observed call at all (legacy or context-only rows).
    #[must_use]
    pub fn coverage(&self) -> Option<UsageCoverage> {
        let model_calls = self.model_calls?;
        let calls = self.calls.unwrap_or(0);
        Some(if calls == 0 {
            UsageCoverage::NoReported
        } else if calls >= model_calls {
            UsageCoverage::Complete
        } else {
            UsageCoverage::Partial
        })
    }

    /// Whether no observation produced any fact (nothing to persist).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.input_tokens.is_none()
            && self.output_tokens.is_none()
            && self.cache_read_tokens.is_none()
            && self.cache_creation_tokens.is_none()
            && self.total_tokens.is_none()
            && self.context_used.is_none()
            && self.context_size.is_none()
            && self.model.is_none()
            && self.request_id.is_none()
            && self.calls.is_none()
            && self.model_calls.is_none()
            && self.request_ids.as_ref().is_none_or(Vec::is_empty)
            && self.request_ids_omitted.is_none()
    }

    /// The persisted JSON, or `None` when the turn has no usage fact yet.
    ///
    /// `coverage` is injected here (it is derived, not a stored field), so
    /// persisted rows cannot drift from the counters they summarize.
    #[must_use]
    pub fn to_json(&self) -> Option<Value> {
        if self.is_empty() {
            return None;
        }
        // Plain scalars only: serialization cannot fail.
        let mut value = serde_json::to_value(self).ok()?;
        if let (Value::Object(map), Some(coverage)) = (&mut value, self.coverage()) {
            map.insert("coverage".to_owned(), serde_json::to_value(coverage).ok()?);
        }
        Some(value)
    }

    /// Decode a persisted `usage_json` value. A shape this build wrote always
    /// parses; a corrupt value yields `None` instead of failing a read. An
    /// externally supplied `coverage` key is ignored (it is recomputed).
    #[must_use]
    pub fn from_json(value: &Value) -> Option<Self> {
        serde_json::from_value(value.clone()).ok()
    }
}

fn add(target: &mut Option<u64>, value: u64) {
    *target = Some(target.unwrap_or(0).saturating_add(value));
}

/// Cumulative usage over many turns (`sessions.retrieve`, Agent metrics).
///
/// Token counters are omitted when no contributing turn carried a token
/// observation, so a context-only aggregate never reads as "zero tokens".
/// `model_calls` is a lower bound whenever `turns_without_model_calls > 0`
/// (legacy rows carry no call count); `coverage = "unknown"` marks that case.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[derive(utoipa::ToSchema)]
pub struct UsageTotals {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    /// Turns that contributed at least one usage fact.
    #[schema(required = true)]
    pub turns: u64,
    /// Calls that reported tokens (sum of the turns' `calls`). Stays a required
    /// `u64`; `0` reads as "no reported call", contextualized by `coverage`.
    #[schema(required = true)]
    pub calls: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_used: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Sum of the turns' `model_calls`; a lower bound when
    /// `turns_without_model_calls > 0`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_calls: Option<u64>,
    /// Derived coverage over the contributing turns.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage: Option<UsageCoverage>,
    /// Contributing turns without a `model_calls` fact (legacy/context-only).
    /// When non-zero, `coverage = "unknown"` and `model_calls` is a lower bound.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub turns_without_model_calls: u64,
}

impl UsageTotals {
    /// Fold one turn's usage in chronological order: context/model keep the
    /// latest value, counters add up.
    pub fn absorb(&mut self, usage: &TurnUsage) {
        if usage.is_empty() {
            return;
        }
        self.turns = self.turns.saturating_add(1);
        self.calls = self.calls.saturating_add(usage.calls.unwrap_or(0));
        match usage.model_calls {
            Some(model_calls) => merge(&mut self.model_calls, Some(model_calls)),
            None => {
                self.turns_without_model_calls = self.turns_without_model_calls.saturating_add(1);
            }
        }
        merge(&mut self.input_tokens, usage.input_tokens);
        merge(&mut self.output_tokens, usage.output_tokens);
        merge(&mut self.cache_read_tokens, usage.cache_read_tokens);
        merge(&mut self.cache_creation_tokens, usage.cache_creation_tokens);
        merge(&mut self.total_tokens, usage.total_tokens);
        if usage.context_used.is_some() {
            self.context_used = usage.context_used;
        }
        if usage.context_size.is_some() {
            self.context_size = usage.context_size;
        }
        if usage.model.is_some() {
            self.model = usage.model.clone();
        }
        self.coverage = self.derive_coverage();
    }

    /// Add another aggregate's counters. `context_*`/`model` are deliberately
    /// not merged: "latest context" has no meaning across sessions.
    pub fn merge_counters(&mut self, other: &Self) {
        self.turns = self.turns.saturating_add(other.turns);
        self.calls = self.calls.saturating_add(other.calls);
        merge(&mut self.model_calls, other.model_calls);
        self.turns_without_model_calls = self
            .turns_without_model_calls
            .saturating_add(other.turns_without_model_calls);
        merge(&mut self.input_tokens, other.input_tokens);
        merge(&mut self.output_tokens, other.output_tokens);
        merge(&mut self.cache_read_tokens, other.cache_read_tokens);
        merge(&mut self.cache_creation_tokens, other.cache_creation_tokens);
        merge(&mut self.total_tokens, other.total_tokens);
        self.coverage = self.derive_coverage();
    }

    /// Coverage over the contributing turns, mirroring [`TurnUsage::coverage`].
    fn derive_coverage(&self) -> Option<UsageCoverage> {
        if self.turns == 0 {
            return None;
        }
        Some(if self.turns_without_model_calls > 0 {
            UsageCoverage::Unknown
        } else if self.calls == 0 {
            UsageCoverage::NoReported
        } else if self.calls >= self.model_calls.unwrap_or(0) {
            UsageCoverage::Complete
        } else {
            UsageCoverage::Partial
        })
    }

    /// Whether no turn contributed any fact.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.turns == 0
    }
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn merge(target: &mut Option<u64>, value: Option<u64>) {
    if let Some(value) = value {
        *target = Some(target.unwrap_or(0).saturating_add(value));
    }
}

/// One bounded Agent-metrics query (`GET /v1/agents/metrics`).
///
/// `start_time`/`end_time` are Unix **microseconds**; the store keeps turn
/// times in Unix seconds, so [`Self::second_bounds`] widens both ends to whole
/// seconds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MetricsWindow {
    pub start_time: i64,
    pub end_time: i64,
    /// Maximum sessions returned; totals stay over the whole window.
    pub limit: u32,
}

impl MetricsWindow {
    pub const DEFAULT_WINDOW_US: i64 = 24 * 60 * 60 * 1_000_000;
    pub const MAX_WINDOW_US: i64 = 31 * 24 * 60 * 60 * 1_000_000;
    pub const DEFAULT_LIMIT: u32 = 50;
    pub const MAX_LIMIT: u32 = 500;

    /// Second-granularity bounds for the store: inclusive `start`, inclusive
    /// `end`; fractional ends widen to the whole second.
    #[must_use]
    pub fn second_bounds(&self) -> (i64, i64) {
        (
            self.start_time.div_euclid(1_000_000),
            self.end_time.div_euclid(1_000_000),
        )
    }
}

/// Per-session token totals for the Agent metrics endpoint.
///
/// Only sessions with at least one turn that carried a usage fact appear: a
/// session whose turns predate usage recording has nothing to report and is
/// not shown as `0`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[derive(utoipa::ToSchema)]
pub struct AgentMetricsSession {
    #[schema(required = true)]
    pub session_id: String,
    #[schema(required = true)]
    pub agent_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[schema(required = true)]
    pub turns: u64,
    /// Calls that reported tokens; `0` is meaningful only with `coverage`.
    #[schema(required = true)]
    pub calls: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_calls: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage: Option<UsageCoverage>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub turns_without_model_calls: u64,
    /// The session row's `last_activity_at` (RFC3339).
    #[schema(required = true)]
    pub last_active_at: String,
}

/// `GET /v1/agents/metrics` response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AgentMetrics {
    pub start_time: i64,
    pub end_time: i64,
    /// Newest-first by total tokens, then last activity.
    pub sessions: Vec<AgentMetricsSession>,
    pub totals: UsageTotals,
    /// The window held more turn rows than one scan reads; totals cover the
    /// newest rows only.
    pub truncated: bool,
}

/// Build the response's `sessions[]` entry from one aggregate.
#[must_use]
pub fn metrics_session(
    session_id: &str,
    usage: &UsageTotals,
    session_model: Option<String>,
    last_active_at: &str,
) -> AgentMetricsSession {
    AgentMetricsSession {
        session_id: session_id.to_owned(),
        agent_id: "root".to_owned(),
        model: usage.model.clone().or(session_model),
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_creation_tokens: usage.cache_creation_tokens,
        total_tokens: usage.total_tokens,
        turns: usage.turns,
        calls: usage.calls,
        model_calls: usage.model_calls,
        coverage: usage.coverage,
        turns_without_model_calls: usage.turns_without_model_calls,
        last_active_at: last_active_at.to_owned(),
    }
}

/// Rendered `session.usage`: the aggregate as a JSON object (stable key order
/// is not promised; consumers read by name).
#[must_use]
pub fn totals_json(totals: &UsageTotals, truncated: bool) -> Value {
    let mut value = match serde_json::to_value(totals) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    };
    if truncated {
        value.insert("truncated".to_owned(), Value::Bool(true));
    }
    Value::Object(value)
}

#[cfg(test)]
#[path = "usage_test.rs"]
mod tests;
