//! A read-only, deployment-scoped gate for Cluster admission.
//!
//! RivetKit starts the engine from its registry future in development. A TCP
//! preflight before that future runs cannot prove the namespace or credentials
//! are usable. A non-creating actor lookup checks that control-plane path. It
//! neither starts a session nor establishes which runner will execute a turn.

use std::time::Duration;

use rivetkit::client::{Client, GetOptions};
use tokio::time::{sleep, timeout_at, Instant};

use super::{BootstrapError, RivetEngineSpawn, RIVET_PREFLIGHT_TIMEOUT};
use crate::dispatch::cluster::{actor::ACTOR_NAME, actor_key};
use crate::domain::LogicalId;

/// Self-starting engines can still be starting their local services. Bound
/// the whole retry loop, including an HTTP response which never finishes.
const LOCAL_DIRECTORY_BUDGET: Duration = Duration::from_secs(30);

pub(super) async fn confirm_directory(
    client: Client,
    spawn: RivetEngineSpawn,
) -> Result<(), BootstrapError> {
    let budget = if spawn.is_local() {
        LOCAL_DIRECTORY_BUDGET
    } else {
        RIVET_PREFLIGHT_TIMEOUT
    };
    let handle = client
        .get(
            ACTOR_NAME,
            actor_key(&LogicalId::generate()),
            GetOptions::default(),
        )
        .map_err(|error| BootstrapError::Registry(error.to_string()))?;
    let deadline = Instant::now() + budget;
    let mut delay = Duration::from_millis(100);
    let mut last_error = None;
    while Instant::now() < deadline {
        match timeout_at(deadline, handle.resolve_optional()).await {
            Ok(Ok(_)) => return Ok(()),
            Ok(Err(error)) => last_error = Some(error.to_string()),
            Err(_) => break,
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        sleep(delay.min(remaining)).await;
        delay = (delay * 2).min(Duration::from_secs(1));
    }
    let reason = last_error.unwrap_or_else(|| "response timed out".to_owned());
    Err(BootstrapError::Registry(format!(
        "engine directory was not ready within {budget:?}: {reason}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::Method, routing::get, Json, Router};
    use rivetkit::client::ClientConfig;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    #[tokio::test]
    async fn check_uses_a_non_creating_lookup_and_waits_for_a_readable_directory() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let router = Router::new()
            .route("/metadata", get(|| async { Json(serde_json::json!({})) }))
            .route(
                "/actors",
                get(move |method: Method| async move {
                    assert_eq!(method, Method::GET);
                    let n = counter.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        return Err(axum::http::StatusCode::SERVICE_UNAVAILABLE);
                    }
                    Ok(Json(serde_json::json!({"actors": []})))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = Client::new(
            ClientConfig::new(endpoint)
                .namespace("default".to_owned())
                .token("default".to_owned()),
        );
        tokio::time::timeout(
            Duration::from_secs(3),
            confirm_directory(client, RivetEngineSpawn::Never),
        )
        .await
        .expect("lookup completed")
        .expect("directory reachable");
        server.abort();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
