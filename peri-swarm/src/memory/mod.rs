//! Long-term memory has one entry point for both the timer and explicit runs.
//! The host does not inject recalled text into instructions or run the model.
mod dreaming;
mod sources;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::domain::official::unix_now;
use crate::store::{StoreError, SwarmStore};
use crate::ConfigError;

use dreaming::{consolidate, DreamPolicy};
pub(crate) use dreaming::{recall, DreamReport};

pub(crate) const ENV: &str = "PERI_SWARM_DREAMING_BINDINGS";
const PERIOD: Duration = Duration::from_secs(300);
const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PAIRS: usize = 16;

#[derive(Clone, Deserialize, Ord, PartialOrd, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub(crate) memory_store_id: String,
    pub(crate) history_store_id: String,
}

impl Binding {
    pub(crate) fn valid(&self) -> bool {
        let valid = |s: &str, prefix: &str| {
            s.strip_prefix(prefix)
                .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        };
        valid(&self.memory_store_id, "memstore_") && valid(&self.history_store_id, "histstore_")
    }
}

pub(crate) fn bindings(raw: Option<String>, mini: bool) -> Result<Vec<Binding>, ConfigError> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let invalid = || ConfigError::Invalid {
        variable: ENV,
        reason: format!("expected up to {MAX_PAIRS} distinct Mini memory and history store pairs"),
    };
    if !mini || raw.len() > 8192 {
        return Err(invalid());
    }
    let pairs: Vec<Binding> = serde_json::from_str(&raw).map_err(|_| invalid())?;
    if pairs.len() > MAX_PAIRS
        || !pairs.iter().all(Binding::valid)
        || pairs.iter().collect::<BTreeSet<_>>().len() != pairs.len()
    {
        return Err(invalid());
    }
    Ok(pairs)
}

async fn run_once(
    store: &dyn SwarmStore,
    pair: &Binding,
    policy: DreamPolicy,
) -> Result<DreamReport, StoreError> {
    tokio::time::timeout(TIMEOUT, async {
        let memory = &pair.memory_store_id;
        let history = &pair.history_store_id;
        let sources = sources::collect(store, memory, history).await?;
        consolidate(
            store.swarm_catalog()?,
            memory,
            history,
            &sources,
            unix_now(),
            policy,
        )
        .await
    })
    .await
    .map_err(|_| StoreError::Unavailable("dream scan timed out".to_owned()))?
}

pub(crate) async fn manual(
    store: &dyn SwarmStore,
    pair: &Binding,
    preview: bool,
) -> Result<DreamReport, StoreError> {
    run_once(
        store,
        pair,
        if preview {
            DreamPolicy::preview()
        } else {
            DreamPolicy::manual()
        },
    )
    .await
}

/// At most one pass per interval, even if an earlier scan stalls. The timer
/// owns no separate pool and never revives a sleeping session.
pub(crate) async fn run(
    store: Arc<dyn SwarmStore>,
    pairs: Vec<Binding>,
    shutdown: CancellationToken,
) -> Result<(), String> {
    loop {
        for (index, pair) in pairs.iter().enumerate() {
            let result = tokio::select! {
                biased;
                () = shutdown.cancelled() => return Ok(()),
                outcome = run_once(store.as_ref(), pair, DreamPolicy::default()) => outcome,
            };
            match result {
                Ok(report) => tracing::info!(
                    binding = index,
                    status = report.status,
                    processed = report.processed,
                    rejected = report.rejected,
                    revision = report.revision,
                    "dreaming pass finished"
                ),
                Err(error) => {
                    let kind = match error {
                        StoreError::NotFound(_) => "missing",
                        StoreError::Conflict(_) => "conflict",
                        StoreError::Unsupported(_) => "unsupported",
                        StoreError::Unavailable(_) => "unavailable",
                        StoreError::InUse { .. } => "in_use",
                    };
                    tracing::warn!(binding = index, kind, "dreaming pass failed")
                }
            }
        }
        tokio::select! {
            () = shutdown.cancelled() => return Ok(()),
            () = tokio::time::sleep(PERIOD) => {},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemorySwarmStore;
    #[tokio::test]
    async fn bindings_require_explicit_distinct_mini_scopes_and_cancel_promptly() {
        assert!(bindings(None, true).unwrap().is_empty());
        let pair = r#"{"memory_store_id":"memstore_0123456789abcdef0123456789abcdef","history_store_id":"histstore_0123456789abcdef0123456789abcdef"}"#;
        assert!(bindings(Some(format!("[{pair},{pair}]")), true).is_err());
        assert!(bindings(Some(format!("[{pair}]")), false).is_err());
        assert!(bindings(
            Some(format!("[{pair}]").replace("memstore_", "histstore_")),
            true
        )
        .is_err());
        assert!(bindings(Some("secret".into()), true).is_err());
        let valid = bindings(Some(format!("[{pair}]")), true).unwrap();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(run(
            Arc::new(MemorySwarmStore::new()),
            valid,
            shutdown.clone(),
        ));
        tokio::task::yield_now().await;
        shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}
