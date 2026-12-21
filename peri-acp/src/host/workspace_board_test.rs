//! 每个待测请求只允许一次 Board consumer 启动。并发请求和派生任务仍走原路径。

use std::cell::Cell;
use std::future::Future;

type Startup = Result<(), &'static str>;

tokio::task_local! {
    static STARTUP: Cell<Option<Startup>>;
}

pub(crate) async fn with_board_startup<F: Future>(outcome: Startup, request: F) -> F::Output {
    STARTUP
        .scope(Cell::new(Some(outcome)), async {
            let result = request.await;
            assert!(
                STARTUP.with(Cell::take).is_none(),
                "request never reached Board consumer startup"
            );
            result
        })
        .await
}

pub(crate) fn active() -> bool {
    STARTUP.try_with(|_| ()).is_ok()
}

pub(super) fn take_outcome() -> Option<Startup> {
    STARTUP
        .try_with(|slot| slot.take().expect("duplicate Board consumer startup"))
        .ok()
}

#[tokio::test]
async fn concurrent_requests_cannot_consume_each_others_outcomes() {
    let barrier = tokio::sync::Barrier::new(3);
    let request = || async {
        barrier.wait().await;
        assert!(active());
        assert!(!tokio::spawn(async { active() }).await.unwrap());
        take_outcome()
    };
    let (failed, started, ordinary) = tokio::join!(
        with_board_startup(Err("injected"), request()),
        with_board_startup(Ok(()), request()),
        async {
            barrier.wait().await;
            assert!(!active());
            take_outcome()
        }
    );
    assert_eq!(failed, Some(Err("injected")));
    assert_eq!(started, Some(Ok(())));
    assert_eq!(ordinary, None);
    assert!(!active());
}

#[tokio::test]
#[should_panic(expected = "request never reached Board consumer startup")]
async fn skipped_startup_cannot_pass_as_injected_failure() {
    with_board_startup(Err("injected"), async {}).await;
}

#[tokio::test]
#[should_panic(expected = "duplicate Board consumer startup")]
async fn repeated_startup_cannot_fall_through_to_success() {
    with_board_startup(Ok(()), async {
        assert_eq!(take_outcome(), Some(Ok(())));
        let _ = take_outcome();
    })
    .await;
}

#[tokio::test]
async fn cancelling_a_pending_request_drops_its_outcome() {
    tokio::select! {
        biased;
        () = with_board_startup(Err("cancelled"), async {
            assert!(active());
            std::future::pending::<()>().await;
        }) => unreachable!(),
        () = std::future::ready(()) => {}
    }
    assert!(!active());
    assert_eq!(take_outcome(), None);
}
