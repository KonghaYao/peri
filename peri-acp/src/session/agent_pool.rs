//! Session-scoped agent component pool for reusing heavy objects across prompts.
//!
//! The biggest allocation win: `reqwest::Client` inside each LLM instance
//! is ~1-2 MB (connection pool + TLS session cache). Caching these across
//! prompts eliminates ~2-4 MB of transient allocation per turn.
//!
//! ### Cached entries
//! | Cache | Key | Entry | Lifetime |
//! |-------|-----|-------|----------|
//! | `cached_llm` | provider configuration fingerprint | `auxiliary_model` + `auto_classifier_model` | Validated per-prompt via `has_valid_cache()` |
//! | `subagent_llm_cache` | provider configuration fingerprint | `Arc<dyn Model>` (shared `reqwest::Client`) | Held until `invalidate()` or session close |

use std::collections::HashMap;
use std::sync::Arc;

use crate::provider::LlmProvider;
use crate::session::retry_events::RetryEventForwarder;

/// Session-scoped cached LLM instances.
///
/// Contains `reqwest::Client` with connection pool + TLS session cache.
/// Reusing across prompts eliminates transient per-turn allocations.
///
/// L5：类型契约化迁入 peri-agent（stage 装配消费），本处 re-export 保兼容。
pub use peri_agent::session::exec::stage_builder::CachedLlmInstances;

/// Session-scoped agent component pool.
///
/// Populated on first prompt, reused on subsequent prompts.
/// Invalidated when provider changes (model switch via `session/set_config_option`).
#[derive(Default)]
pub struct AgentPool {
    /// Cached LLM instances (biggest allocation win).
    cached_llm: Option<CachedLlmInstances>,
    /// Provider fingerprint for invalidation detection.
    fingerprint: String,
    /// SubAgent LLM cache: keyed by the full provider configuration fingerprint.
    /// Each entry holds an `Arc<dyn Model>` with a shared `reqwest::Client`.
    /// Avoids creating a new HTTP client per SubAgent invocation.
    pub(crate) subagent_llm_cache: HashMap<String, Arc<dyn peri_model::Model>>,
    /// Session 级 retry 事件转发器（值字段，非 Arc）。
    ///
    /// 池化模型（subagent_llm_cache / cached_llm）跨 turn 存活时烘焙本转发器
    /// 的 observer；每 turn `build_agent` 覆盖式 `set` 当前 handler。
    /// `invalidate()` 不重置——转发器与 provider 缓存无关，跨 turn 观测状态应保留。
    pub(crate) retry_events: RetryEventForwarder,
}

impl AgentPool {
    /// Starts an empty pool; cached clients remain scoped to this session.
    #[must_use]
    pub fn new() -> Self {
        Self {
            cached_llm: None,
            fingerprint: String::new(),
            subagent_llm_cache: HashMap::new(),
            retry_events: RetryEventForwarder::new(),
        }
    }

    /// Whether the cached LLM instances are valid for this provider.
    pub fn has_valid_cache(&self, provider: &LlmProvider) -> bool {
        let fp = fingerprint(provider);
        self.cached_llm.is_some() && self.fingerprint == fp
    }

    /// Store LLM instances after building.
    pub fn store_llm(&mut self, instances: CachedLlmInstances) {
        self.fingerprint = instances.fingerprint.clone();
        self.cached_llm = Some(instances);
    }

    /// Get cached LLM instances (returns `None` if cache empty or invalid).
    pub fn cached_llm(&self) -> Option<&CachedLlmInstances> {
        self.cached_llm.as_ref()
    }

    /// Invalidate cache (on model change, session clear, etc.).
    pub fn invalidate(&mut self) {
        self.cached_llm = None;
        self.fingerprint.clear();
        self.subagent_llm_cache.clear();
    }

    /// Current fingerprint (empty if no cache).
    #[must_use]
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Get or create a SubAgent LLM instance (double-checked locking).
    ///
    /// Fast path (cache hit): holds lock ~1μs to query HashMap.
    /// Slow path (cache miss): creates `reqwest::Client` outside lock (~10-100ms),
    /// then writes to cache inside lock, avoiding blocking other SubAgents' fast paths.
    pub(crate) fn get_or_create_subagent_llm(
        pool: &Arc<parking_lot::Mutex<AgentPool>>,
        fingerprint: &str,
        create: impl FnOnce() -> Box<dyn peri_model::Model>,
    ) -> Arc<dyn peri_model::Model> {
        // Fast path: query cache under lock
        {
            let guard = pool.lock();
            if let Some(cached) = guard.subagent_llm_cache.get(fingerprint) {
                return cached.clone();
            }
        }
        // Slow path: create outside lock
        let new_model: Arc<dyn peri_model::Model> = Arc::from(create());
        // Write back under lock (or_insert handles concurrent insert race)
        pool.lock()
            .subagent_llm_cache
            .entry(fingerprint.to_string())
            .or_insert(new_model)
            .clone()
    }
}

pub(crate) fn fingerprint(provider: &LlmProvider) -> String {
    use sha2::{Digest, Sha256};
    // Do not put credentials or endpoints in the cache key. A process-local salt
    // also prevents these internal identities from becoming stable credential hashes.
    static SALT: std::sync::OnceLock<uuid::Uuid> = std::sync::OnceLock::new();
    let mut digest = Sha256::new();
    digest.update(SALT.get_or_init(uuid::Uuid::new_v4).as_bytes());
    let (api_key, base_url, max_tokens) = match provider {
        LlmProvider::Responses {
            auth,
            endpoint,
            max_tokens,
            ..
        } => {
            match auth {
                peri_config::provider::ResponsesAuthentication::ApiKey { api_key } => {
                    digest.update(api_key)
                }
                peri_config::provider::ResponsesAuthentication::ChatGptPlan {
                    store,
                    account,
                    subject,
                    client_id,
                } => {
                    digest.update(
                        serde_json::to_vec(&(store, account, subject, client_id))
                            .expect("credential reference is serializable"),
                    );
                }
            }
            ("", Some(endpoint.as_str()), max_tokens)
        }
        LlmProvider::OpenAi {
            api_key,
            base_url,
            max_tokens,
            ..
        } => (api_key.as_str(), Some(base_url.as_str()), max_tokens),
        LlmProvider::Anthropic {
            api_key,
            base_url,
            max_tokens,
            ..
        } => (api_key.as_str(), base_url.as_deref(), max_tokens),
    };
    // JSON tuple framing keeps arbitrary credential/URL strings unambiguous.
    digest.update(
        serde_json::to_vec(&(
            provider.display_name(),
            provider.model_name(),
            provider.effort_key(),
            api_key,
            base_url,
            max_tokens,
            provider.context_1m(),
            provider.effective_context_window(),
        ))
        .expect("provider cache identity contains only serializable primitives"),
    );
    let digest = digest.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

#[cfg(test)]
#[path = "agent_pool_test.rs"]
mod tests;
