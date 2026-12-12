//! Process-level HTTP drain. One adapter covers TLS and clear text, regardless
//! of where the session runs. Axum graceful shutdown stops accepting sockets,
//! but an SSE response otherwise keeps its connection and session lease alive.

use std::time::Duration;

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header::CONTENT_TYPE, HeaderValue},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    Router,
};
use futures::StreamExt;
use tokio_util::sync::CancellationToken;

use crate::domain::{ErrorCode, ErrorKind, SwarmError};
use crate::http::{CONTRACT_HEADER, CONTRACT_VERSION};

/// Let ordinary handlers publish receipts before the task drain deadline.
/// An accepted turn and its side effects remain owned by the executor.
const RESPONSE_GRACE: Duration = Duration::from_secs(2);

pub(super) fn with_drain(router: Router, shutdown: CancellationToken) -> Router {
    router.layer(middleware::from_fn_with_state(shutdown, serve))
}

async fn serve(
    State(shutdown): State<CancellationToken>,
    request: Request,
    next: Next,
) -> Response {
    if shutdown.is_cancelled() {
        return unavailable("gateway is draining and cannot accept new requests");
    }
    let mut response = std::pin::pin!(next.run(request));
    let response = tokio::select! {
        response = &mut response => response,
        () = shutdown.cancelled() => {
            match tokio::time::timeout(RESPONSE_GRACE, response).await {
                Ok(response) => response,
                Err(_) => {
                    tracing::warn!("request exceeded the gateway shutdown grace");
                    return unavailable("gateway stopped waiting for the request; its outcome is unknown");
                }
            }
        }
    };

    let streaming = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"));
    if !streaming {
        return response;
    }

    // End at the transport boundary. Never invent an item id, a terminal
    // event, or a range for a downstream reader whose cursor we do not own.
    response.map(|body| {
        Body::from_stream(
            body.into_data_stream()
                .take_until(shutdown.cancelled_owned()),
        )
    })
}

fn unavailable(reason: &'static str) -> Response {
    let mut response = SwarmError::new(
        ErrorKind::Unavailable,
        ErrorCode::UpstreamUnavailable,
        reason,
    )
    .with_details(serde_json::json!({"operation":"gateway_shutdown"}))
    .into_response();
    response
        .headers_mut()
        .insert(CONTRACT_HEADER, HeaderValue::from_static(CONTRACT_VERSION));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{to_bytes, Bytes},
        http::StatusCode,
        routing::get,
    };
    use std::convert::Infallible;
    use tower::ServiceExt;

    #[tokio::test]
    async fn shutdown_closes_the_open_stream_and_rejects_late_requests() {
        let shutdown = CancellationToken::new();
        let router = with_drain(
            Router::new().route(
                "/",
                get(|| async {
                    let initial = futures::stream::iter([Ok::<_, Infallible>(Bytes::from_static(
                        b"data: first\n\n",
                    ))]);
                    (
                        [(CONTENT_TYPE, "text/event-stream; charset=utf-8")],
                        Body::from_stream(initial.chain(futures::stream::pending())),
                    )
                }),
            ),
            shutdown.clone(),
        );
        let response = router
            .clone()
            .oneshot(Request::new(Body::empty()))
            .await
            .unwrap();
        let mut stream = response.into_body().into_data_stream();
        assert_eq!(stream.next().await.unwrap().unwrap(), "data: first\n\n");
        shutdown.cancel();
        assert!(
            tokio::time::timeout(Duration::from_millis(500), stream.next())
                .await
                .unwrap()
                .is_none()
        );
        let rejected = router.oneshot(Request::new(Body::empty())).await.unwrap();
        assert_eq!(rejected.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(rejected.headers()[CONTRACT_HEADER], CONTRACT_VERSION);
    }

    #[tokio::test(start_paused = true)]
    async fn an_inflight_receipt_can_complete_before_the_deadline() {
        let shutdown = CancellationToken::new();
        let signal = shutdown.clone();
        let router = with_drain(
            Router::new().route(
                "/",
                get(move || async move {
                    signal.cancel();
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    "receipt"
                }),
            ),
            shutdown,
        );
        let response = router.oneshot(Request::new(Body::empty())).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(to_bytes(response.into_body(), 20).await.unwrap(), "receipt");
    }

    #[tokio::test(start_paused = true)]
    async fn hanging_handler_reports_unknown_outcome_during_shutdown() {
        let shutdown = CancellationToken::new();
        let signal = shutdown.clone();
        let router = with_drain(
            Router::new().route(
                "/",
                get(move || async move {
                    signal.cancel();
                    std::future::pending::<String>().await
                }),
            ),
            shutdown,
        );
        let response = router.oneshot(Request::new(Body::empty())).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = to_bytes(response.into_body(), 2048).await.unwrap();
        assert!(std::str::from_utf8(&body)
            .unwrap()
            .contains("outcome is unknown"));
    }
}
