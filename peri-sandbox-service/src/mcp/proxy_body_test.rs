//! 代理请求体的 413/408 分支：直接覆盖 `read_body`，不经过网络或真实后端。

use std::time::Duration;

use axum::body::{Body, Bytes};
use futures::StreamExt;

use super::{read_body, ProxyError, MAX_REQUEST_BYTES};

#[tokio::test]
async fn a_body_over_eight_mebibytes_is_rejected() {
    let body = Body::from(vec![b'x'; MAX_REQUEST_BYTES + 1]);
    let error = read_body(body).await.unwrap_err();
    assert!(matches!(error, ProxyError::RequestTooLarge));
}

#[tokio::test(start_paused = true)]
async fn a_body_that_never_finishes_times_out() {
    let first = futures::stream::once(async { Ok::<_, std::io::Error>(Bytes::from_static(b"{")) });
    let body = Body::from_stream(first.chain(futures::stream::pending()));
    let reading = tokio::spawn(read_body(body));
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(16)).await;
    let error = reading.await.unwrap().unwrap_err();
    assert!(matches!(error, ProxyError::RequestTimeout));
}
