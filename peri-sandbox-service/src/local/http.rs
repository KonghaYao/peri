//! A single, loopback-only MCP endpoint. Management stays on the owning
//! process's stdin and never becomes an HTTP capability of a workspace client.

use std::sync::{Arc, Mutex};

use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use serde_json::Value;

use crate::mcp::{backend::SandboxMcp, proxy};
use crate::ExpectedToken;

struct Endpoint {
    host: String,
    token: ExpectedToken,
    backend: Arc<SandboxMcp>,
    remaining: Mutex<u64>,
}

pub(super) fn app(
    host: String,
    token: ExpectedToken,
    backend: Arc<SandboxMcp>,
    calls: u64,
) -> Router {
    Router::new()
        .route("/mcp", post(mcp).get(mcp).delete(mcp))
        .with_state(Arc::new(Endpoint {
            host,
            token,
            backend,
            remaining: Mutex::new(calls),
        }))
}

async fn mcp(
    State(endpoint): State<Arc<Endpoint>>,
    request: Request,
) -> Result<Response, StatusCode> {
    let headers = request.headers();
    if headers.get(header::HOST).and_then(|h| h.to_str().ok()) != Some(endpoint.host.as_str())
        || headers.contains_key(header::ORIGIN)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok());
    if !endpoint.token.matches(auth) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(
        proxy::forward(endpoint.backend.clone(), request, (), |value| {
            charge(&endpoint.remaining, value)
        })
        .await,
    )
}

fn charge(remaining: &Mutex<u64>, value: &Value) -> Result<(), StatusCode> {
    let requests = value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(value));
    let calls = requests
        .iter()
        .filter(|request| {
            request.get("method").and_then(Value::as_str) == Some("tools/call")
                && request.pointer("/params/name").and_then(Value::as_str) == Some("Bash")
        })
        .count() as u64;
    if calls != 0 {
        let mut available = remaining
            .lock()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        *available = available
            .checked_sub(calls)
            .ok_or(StatusCode::TOO_MANY_REQUESTS)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_batch_reserves_its_whole_bash_budget_or_none() {
        let remaining = Mutex::new(1);
        let call = json!({"method":"tools/call","params":{"name":"Bash"}});
        assert_eq!(
            charge(&remaining, &json!([call, call])),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        charge(&remaining, &call).unwrap();
        assert_eq!(
            charge(&remaining, &call),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        charge(&remaining, &json!({"method":"tools/list"})).unwrap();
    }
}
