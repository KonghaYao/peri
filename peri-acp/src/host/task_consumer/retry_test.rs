//! 共享重试原语的次数、退避、取消与终止语义。

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::{bounded, until_cancelled, RetryPolicy};

#[test]
fn retry_policy_linear_scales_and_caps() {
    let policy = RetryPolicy::linear(Duration::from_millis(250), Duration::from_secs(5));
    assert_eq!(policy.backoff(1), Duration::from_millis(250));
    assert_eq!(policy.backoff(2), Duration::from_millis(500));
    assert_eq!(policy.backoff(20), Duration::from_secs(5));
    assert_eq!(policy.backoff(21), Duration::from_secs(5));
    assert_eq!(policy.backoff(u32::MAX), Duration::from_secs(5));
}

#[test]
fn retry_policy_exponential_doubles_and_caps() {
    let policy = RetryPolicy::exponential(Duration::from_millis(200), 2, Duration::from_secs(3));
    assert_eq!(policy.backoff(1), Duration::from_millis(200));
    assert_eq!(policy.backoff(2), Duration::from_millis(400));
    assert_eq!(policy.backoff(3), Duration::from_millis(800));
    assert_eq!(policy.backoff(4), Duration::from_millis(1600));
    assert_eq!(policy.backoff(5), Duration::from_secs(3));
    assert_eq!(policy.backoff(64), Duration::from_secs(3));
}

#[tokio::test]
async fn until_cancelled_retries_until_success() {
    let cancel = CancellationToken::new();
    let attempts = AtomicU32::new(0);
    let attempts_ref = &attempts;
    let result = until_cancelled(
        RetryPolicy::linear(Duration::from_millis(1), Duration::from_millis(1)),
        &cancel,
        move |attempt| {
            let attempts = attempts_ref;
            async move {
                let seen = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                assert_eq!(attempt, seen);
                if attempt < 3 {
                    Err("temporary")
                } else {
                    Ok(attempt)
                }
            }
        },
    )
    .await;
    assert_eq!(result, Some(3));
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

#[tokio::test(start_paused = true)]
async fn until_cancelled_waits_policy_backoff_between_attempts() {
    let cancel = CancellationToken::new();
    let attempts = AtomicU32::new(0);
    let attempts_ref = &attempts;
    let start = tokio::time::Instant::now();
    let result = until_cancelled(
        RetryPolicy::linear(Duration::from_millis(250), Duration::from_secs(5)),
        &cancel,
        move |attempt| {
            let attempts = attempts_ref;
            async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                if attempt < 3 {
                    Err(())
                } else {
                    Ok(attempt)
                }
            }
        },
    )
    .await;
    assert_eq!(result, Some(3));
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert_eq!(start.elapsed(), Duration::from_millis(750));
}

#[tokio::test]
async fn until_cancelled_skips_attempt_when_already_cancelled() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let attempts = AtomicU32::new(0);
    let attempts_ref = &attempts;
    let result = until_cancelled(
        RetryPolicy::linear(Duration::from_millis(1), Duration::from_millis(1)),
        &cancel,
        move |_| {
            let attempts = attempts_ref;
            async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                Ok::<(), ()>(())
            }
        },
    )
    .await;
    assert_eq!(result, None);
    assert_eq!(attempts.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn until_cancelled_stops_when_cancelled_during_backoff() {
    let cancel = CancellationToken::new();
    let cancel_ref = &cancel;
    let attempts = AtomicU32::new(0);
    let attempts_ref = &attempts;
    let start = tokio::time::Instant::now();
    let result = until_cancelled(
        RetryPolicy::linear(Duration::from_secs(1), Duration::from_secs(5)),
        &cancel,
        move |attempt| {
            let cancel = cancel_ref;
            let attempts = attempts_ref;
            async move {
                assert_eq!(attempt, 1);
                attempts.fetch_add(1, Ordering::SeqCst);
                cancel.cancel();
                Err::<(), ()>(())
            }
        },
    )
    .await;
    assert_eq!(result, None);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn bounded_returns_success_without_extra_attempts() {
    let cancel = CancellationToken::new();
    let attempts = AtomicU32::new(0);
    let attempts_ref = &attempts;
    let start = tokio::time::Instant::now();
    let result: Result<u32, String> = bounded(
        6,
        RetryPolicy::exponential(Duration::from_millis(200), 2, Duration::from_secs(3)),
        &cancel,
        |_attempt, _error: &String| true,
        move |attempt| {
            let attempts = attempts_ref;
            async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                if attempt < 2 {
                    Err("temporary".to_owned())
                } else {
                    Ok(attempt)
                }
            }
        },
    )
    .await;
    assert_eq!(result, Ok(2));
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(start.elapsed(), Duration::from_millis(200));
}

#[tokio::test(start_paused = true)]
async fn bounded_stops_at_attempt_limit_with_last_error() {
    let cancel = CancellationToken::new();
    let attempts = AtomicU32::new(0);
    let attempts_ref = &attempts;
    let start = tokio::time::Instant::now();
    let result: Result<(), String> = bounded(
        6,
        RetryPolicy::exponential(Duration::from_millis(200), 2, Duration::from_secs(3)),
        &cancel,
        |_attempt, _error: &String| true,
        move |attempt| {
            let attempts = attempts_ref;
            async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                Err(format!("attempt-{attempt}"))
            }
        },
    )
    .await;
    assert_eq!(result, Err("attempt-6".to_owned()));
    assert_eq!(attempts.load(Ordering::SeqCst), 6);
    assert_eq!(start.elapsed(), Duration::from_millis(6_000));
}

#[tokio::test(start_paused = true)]
async fn bounded_stops_immediately_on_claim_lost() {
    let cancel = CancellationToken::new();
    let attempts = AtomicU32::new(0);
    let attempts_ref = &attempts;
    let start = tokio::time::Instant::now();
    let result: Result<(), String> = bounded(
        6,
        RetryPolicy::exponential(Duration::from_millis(200), 2, Duration::from_secs(3)),
        &cancel,
        |_attempt, error: &String| !error.contains("claim_lost"),
        move |_| {
            let attempts = attempts_ref;
            async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                Err("claim_lost: epoch advanced".to_owned())
            }
        },
    )
    .await;
    assert_eq!(result, Err("claim_lost: epoch advanced".to_owned()));
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn bounded_attempts_once_when_cancelled_then_stops() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let attempts = AtomicU32::new(0);
    let attempts_ref = &attempts;
    let start = tokio::time::Instant::now();
    let result: Result<(), String> = bounded(
        6,
        RetryPolicy::exponential(Duration::from_secs(1), 2, Duration::from_secs(3)),
        &cancel,
        |_attempt, _error: &String| true,
        move |_| {
            let attempts = attempts_ref;
            async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                Err("first failure".to_owned())
            }
        },
    )
    .await;
    assert_eq!(result, Err("first failure".to_owned()));
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn bounded_cancellation_interrupts_backoff() {
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let attempts = AtomicU32::new(0);
    let attempts_ref = &attempts;
    let start = tokio::time::Instant::now();
    let (result, ()): (Result<(), String>, ()) = tokio::join!(
        bounded(
            6,
            RetryPolicy::exponential(Duration::from_secs(1), 2, Duration::from_secs(3)),
            &cancel,
            |_attempt, _error: &String| true,
            move |_| {
                let attempts = attempts_ref;
                async move {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    Err("lost ack".to_owned())
                }
            },
        ),
        async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            trigger.cancel();
        }
    );
    assert_eq!(result, Err("lost ack".to_owned()));
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(start.elapsed(), Duration::from_millis(100));
}
