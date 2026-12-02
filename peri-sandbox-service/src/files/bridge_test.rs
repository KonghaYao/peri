//! 全局准入（64 请求 / 64 MiB 声明字节）与每目标 FIFO 队列（最多 8 个写）。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::errors::ErrorCode;

use super::{
    FileBridge, MAX_PENDING_WRITES_PER_TARGET, MAX_PENDING_WRITE_BYTES, MAX_PENDING_WRITE_REQUESTS,
};

fn bridge() -> Arc<FileBridge> {
    Arc::new(FileBridge::default())
}

async fn wait_until(mut predicate: impl FnMut() -> bool) {
    for _ in 0..500 {
        if predicate() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition was not reached");
}

#[test]
fn undeclared_bodies_are_billed_at_the_full_request_ceiling() {
    let bridge = bridge();
    let mut leases = Vec::new();
    for _ in 0..5 {
        leases.push(bridge.admit(None).unwrap());
    }
    assert_eq!(bridge.pending_requests(), 5);

    // 5 × 12 MiB = 60 MiB；第 6 个未声明请求按 12 MiB 计费会超过 64 MiB。
    let error = bridge.admit(None).err().unwrap();
    assert_eq!(error.code(), ErrorCode::WriteQueueFull);
    assert_eq!(
        error.message(),
        "too many workspace writes are pending; retry later."
    );

    for lease in leases {
        lease.release();
        lease.release();
    }
    assert_eq!(bridge.pending_requests(), 0);

    // 恰好 64 MiB 允许；再加 1 字节即满。
    let exact = bridge.admit(Some(MAX_PENDING_WRITE_BYTES)).unwrap();
    assert_eq!(
        bridge.admit(Some(1)).err().unwrap().code(),
        ErrorCode::WriteQueueFull
    );
    drop(exact);
    assert!(bridge.admit(Some(0)).is_ok());
}

#[test]
fn sixty_four_pending_requests_fill_the_admission() {
    let bridge = bridge();
    let mut leases = Vec::new();
    for _ in 0..MAX_PENDING_WRITE_REQUESTS {
        leases.push(bridge.admit(Some(0)).unwrap());
    }
    let error = bridge.admit(Some(0)).err().unwrap();
    assert_eq!(error.code(), ErrorCode::WriteQueueFull);
    assert_eq!(bridge.pending_requests(), MAX_PENDING_WRITE_REQUESTS);

    drop(leases);
    assert_eq!(bridge.pending_requests(), 0);
    assert!(bridge.admit(Some(0)).is_ok());
}

#[tokio::test]
async fn one_target_holds_at_most_eight_writers_and_releases_its_slot() {
    let bridge = bridge();
    let key = "sbx_00000000000000000000000000000000\u{0}/workspace/hot.txt";
    let held = bridge.lock_target(key).await.unwrap();

    let mut waiting = Vec::new();
    for _ in 0..(MAX_PENDING_WRITES_PER_TARGET - 1) {
        let bridge = Arc::clone(&bridge);
        waiting.push(tokio::spawn(async move {
            let _guard = bridge.lock_target(key).await.unwrap();
        }));
    }
    wait_until(|| bridge.target_pending(key) == MAX_PENDING_WRITES_PER_TARGET).await;

    let error = bridge.lock_target(key).await.err().unwrap();
    assert_eq!(error.code(), ErrorCode::WriteQueueFull);
    assert_eq!(
        error.message(),
        "too many writes are pending for this path; retry later."
    );

    drop(held);
    for task in waiting {
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("waiting writers resume in FIFO order")
            .unwrap();
    }
    assert_eq!(bridge.target_pending(key), 0);
}

#[tokio::test]
async fn distinct_targets_do_not_wait_for_each_other() {
    let bridge = bridge();
    let held = bridge.lock_target("target-a").await.unwrap();
    let counter = Arc::new(AtomicUsize::new(0));
    let task = {
        let bridge = Arc::clone(&bridge);
        let counter = Arc::clone(&counter);
        tokio::spawn(async move {
            let _guard = bridge.lock_target("target-b").await.unwrap();
            counter.fetch_add(1, Ordering::SeqCst);
        })
    };
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("a different target never waits")
        .unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    drop(held);
}
