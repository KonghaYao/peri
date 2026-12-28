use peri_swarm::domain::ErrorCode;
use peri_swarm::service::SessionUpdateCommand;

use super::{
    logical, Event, Fixture, Pause, SessionCommands, SessionState, SwarmStore, VaultBridge,
    VaultIds, UNAVAILABLE,
};

#[tokio::test]
async fn commit_after_second_read_cannot_win_the_replacement_reservation() {
    let fixture = Fixture::new();
    let id = "late-after-reread";
    let command = fixture.command(id, VaultIds::Replace(Vec::new()));
    let checked = fixture.bridge.pause(Pause::ReservationRead);
    let old = fixture.actor.clone();
    let old_command = command.clone();
    let old = tokio::spawn(async move { old.create_session(old_command).await });
    checked.entered().await;

    let closed = fixture.bridge.pause(Pause::Closed);
    let replacement = fixture.next_owner();
    let retry = command.clone();
    let replacement = tokio::spawn(async move { replacement.create_session(retry).await });
    closed.entered().await;
    let replacement_checked = fixture.bridge.pause(Pause::ReservationRead);
    closed.resume();
    // 新 owner 已完成第二次空读，取得新预留但尚未写盘。
    replacement_checked.entered().await;
    assert!(fixture.store.swarm_get_session(id).await.unwrap().is_none());

    checked.resume();
    assert_eq!(
        old.await.unwrap().expect_err("迟到写入不可启动").code(),
        UNAVAILABLE
    );
    let late = fixture.store.swarm_get_session(id).await.unwrap().unwrap();
    assert_eq!(late.state, SessionState::Stopped);
    replacement_checked.resume();
    assert_eq!(
        replacement
            .await
            .unwrap()
            .expect_err("迟到行不可采用")
            .code(),
        UNAVAILABLE
    );
    assert_eq!(
        fixture
            .next_owner()
            .create_session(command)
            .await
            .expect_err("隔离状态不可恢复执行")
            .code(),
        UNAVAILABLE
    );
    assert!(matches!(
        &fixture.bridge.events()[..],
        [Event::Reserved(old), Event::Revoked(a), Event::Closed(b), Event::Reserved(new), Event::Revoked(c), Event::Closed(d)]
            if old == a && old == b && new == c && new == d
                && old.logical_env_id != new.logical_env_id
                && old.root_session_id == new.root_session_id
                && old.root_session_id == late.root_session_id
    ));
}

#[tokio::test]
async fn start_reply_delivered_after_close_is_never_adopted() {
    let fixture = Fixture::new();
    let id = "closed-start-reply";
    let gate = fixture.bridge.pause(Pause::Started);
    let actor = fixture.actor.clone();
    let command = fixture.command(id, VaultIds::Replace(Vec::new()));
    let old = tokio::spawn(async move { actor.create_session(command).await });
    gate.entered().await;
    let (operation, identity) = fixture
        .bridge
        .reservation(id, false)
        .await
        .unwrap()
        .unwrap();
    fixture
        .bridge
        .close_reservation(operation, &identity)
        .await
        .unwrap();
    gate.resume();

    assert_eq!(
        old.await
            .unwrap()
            .expect_err("不可采用关闭前的成功回包")
            .code(),
        UNAVAILABLE
    );
    let row = fixture.store.swarm_get_session(id).await.unwrap().unwrap();
    assert_eq!(row.state, SessionState::Stopped);
    assert_eq!(row.root_session_id, identity.root_session_id);
    assert!(!fixture.actor.is_live(&logical(id)));
    assert!(matches!(
        &fixture.bridge.events()[..],
        [
            Event::Reserved(_),
            Event::Started(1, _),
            Event::Revoked(_),
            Event::Closed(_)
        ]
    ));
}

#[tokio::test]
async fn start_rechecks_persisted_generation_after_prepare() {
    let fixture = Fixture::new();
    let id = "stale-generation";
    let vault = fixture.vault().await;
    let gate = fixture.bridge.pause(Pause::Prepared);
    let actor = fixture.actor.clone();
    let command = fixture.command(id, VaultIds::Replace(Vec::new()));
    let old = tokio::spawn(async move { actor.create_session(command).await });
    gate.entered().await;

    let owner = fixture.next_owner();
    let updated = owner
        .update_session(
            &logical(id),
            SessionUpdateCommand {
                vault_ids: VaultIds::Replace(vec![vault.clone()]),
                ..Default::default()
            },
        )
        .await
        .expect("当前 owner 废止旧代并提交新挂载");
    assert_eq!(fixture.mount_generation(id).await, Some(2));
    gate.resume();
    assert_eq!(
        old.await.unwrap().expect_err("旧代不能获得持久授权").code(),
        ErrorCode::VaultSnapshotUnavailable
    );
    assert!(
        matches!(
            &fixture.bridge.events()[..],
            [Event::Reserved(_), Event::Revoked(_)]
        ),
        "旧代不能调用 start，即使 bridge 也会拒绝"
    );

    let recovered = owner
        .create_session(fixture.command(id, VaultIds::Keep))
        .await
        .expect("使用持久化新代恢复");
    assert_eq!(recovered.session.root_session_id, updated.root_session_id);
    assert_eq!(recovered.session.vault_ids, vec![vault]);
    assert!(matches!(
        fixture.bridge.events().last(),
        Some(Event::Started(2, _))
    ));
    for report in owner.shutdown_all().await {
        assert!(report.complete, "测试宿主未退出");
    }
}

#[tokio::test]
async fn retired_owner_cannot_start_after_prepare_completes() {
    let fixture = Fixture::new();
    let id = "retired-after-prepare";
    let gate = fixture.bridge.pause(Pause::Prepared);
    let actor = fixture.actor.clone();
    let command = fixture.command(id, VaultIds::Replace(Vec::new()));
    let create = tokio::spawn(async move { actor.create_session(command).await });
    gate.entered().await;

    fixture.actor.retire_vault_hosts();
    let shutdown = fixture.actor.shutdown_all();
    tokio::pin!(shutdown);
    // Poll 一次确定退役已置位，关停正在等待在途 create 交回 structure 锁。
    assert!(futures::poll!(&mut shutdown).is_pending());
    gate.resume();
    assert_eq!(
        create
            .await
            .unwrap()
            .expect_err("退役实例不能凭迟到许可启动")
            .code(),
        UNAVAILABLE
    );
    assert!(shutdown.await.is_empty());
    assert_eq!(
        fixture
            .store
            .swarm_get_session(id)
            .await
            .unwrap()
            .unwrap()
            .state,
        SessionState::VaultCreating
    );
    assert!(matches!(&fixture.bridge.events()[..], [Event::Reserved(_)]));
}

#[tokio::test]
async fn retired_owner_does_not_publish_an_acp_host_still_opening() {
    let fixture = Fixture::new();
    let id = "retired-before-publish";
    let gate = fixture.bridge.pause(Pause::HostOpened);
    let actor = fixture.actor.clone();
    let command = fixture.command(id, VaultIds::Replace(Vec::new()));
    let create = tokio::spawn(async move { actor.create_session(command).await });
    gate.entered().await;

    fixture.actor.retire_vault_hosts();
    let shutdown = fixture.actor.shutdown_all();
    tokio::pin!(shutdown);
    assert!(futures::poll!(&mut shutdown).is_pending());
    gate.resume();
    assert_eq!(
        create
            .await
            .unwrap()
            .expect_err("退役实例不能发布已打开的 ACP")
            .code(),
        UNAVAILABLE
    );
    // publish 失败路径在退役 hook 拿到锁前收回已打开的两侧。
    assert!(shutdown.await.is_empty());
    assert!(!fixture.actor.is_live(&logical(id)));
    assert_eq!(
        fixture
            .store
            .swarm_get_session(id)
            .await
            .unwrap()
            .unwrap()
            .state,
        SessionState::VaultStopUnconfirmed
    );
    assert!(matches!(
        &fixture.bridge.events()[..],
        [Event::Reserved(_), Event::Started(1, _), Event::Revoked(_)]
    ));
    assert_eq!(
        fixture
            .next_owner()
            .create_session(fixture.command(id, VaultIds::Keep))
            .await
            .expect_err("后继实例不能采用退役实例的停止结果")
            .code(),
        UNAVAILABLE
    );
}

#[tokio::test]
async fn replacement_cannot_start_or_mutate_while_the_previous_owner_is_opening() {
    let fixture = Fixture::new();
    let id = "previous-vault-opening";
    let logical_id = logical(id);
    let command = fixture.command(id, VaultIds::Replace(Vec::new()));
    let gate = fixture.bridge.pause(Pause::Started);
    let old = fixture.actor.clone();
    let retry = command.clone();
    let opening = tokio::spawn(async move { old.create_session(command).await });
    gate.entered().await;

    let replacement = fixture.next_owner();
    let events = fixture.bridge.events();
    assert_eq!(
        replacement
            .create_session(retry)
            .await
            .expect_err("接手者不能启动")
            .code(),
        UNAVAILABLE
    );
    let patch = SessionUpdateCommand {
        vault_ids: VaultIds::Replace(vec![fixture.vault().await]),
        ..Default::default()
    };
    assert_eq!(
        replacement
            .update_session(&logical_id, patch)
            .await
            .expect_err("接手者不能提交下一代")
            .code(),
        UNAVAILABLE
    );
    assert_eq!(fixture.mount_generation(id).await, Some(1));
    assert_eq!(fixture.bridge.events(), events);

    gate.resume();
    assert_eq!(
        opening
            .await
            .unwrap()
            .expect_err("旧实例不能发布已锁存的 run")
            .code(),
        UNAVAILABLE
    );
    assert!(!fixture.actor.is_live(&logical_id));
    assert!(fixture.actor.shutdown_all().await.is_empty());
    assert_eq!(
        fixture
            .store
            .swarm_get_session(id)
            .await
            .unwrap()
            .unwrap()
            .state,
        SessionState::VaultStopUnconfirmed
    );
    assert!(matches!(
        &fixture.bridge.events()[..],
        [Event::Reserved(_), Event::Started(1, _), Event::Revoked(_)]
    ));
}

#[tokio::test]
async fn retirement_latches_a_previously_fenced_session_without_a_live_host() {
    let fixture = Fixture::new();
    let id = "retired-after-local-fence";
    let logical_id = logical(id);
    fixture
        .actor
        .create_session(fixture.command(id, VaultIds::Replace(Vec::new())))
        .await
        .unwrap();
    let mounted = SessionUpdateCommand {
        vault_ids: VaultIds::Replace(vec![fixture.vault().await]),
        ..Default::default()
    };
    fixture
        .actor
        .update_session(&logical_id, mounted)
        .await
        .unwrap();
    assert!(!fixture.actor.is_live(&logical_id));
    assert_eq!(fixture.mount_generation(id).await, Some(2));

    let events = fixture.bridge.events();
    assert!(fixture.actor.shutdown_all().await.is_empty());
    assert_eq!(
        fixture
            .store
            .swarm_get_session(id)
            .await
            .unwrap()
            .unwrap()
            .state,
        SessionState::VaultStopUnconfirmed
    );
    assert_eq!(
        fixture
            .next_owner()
            .create_session(fixture.command(id, VaultIds::Keep))
            .await
            .expect_err("后继实例不能沿用前一实例对空闲 run 的停止确认")
            .code(),
        UNAVAILABLE
    );
    assert_eq!(fixture.mount_generation(id).await, Some(2));
    assert_eq!(fixture.bridge.events(), events);
}

/// [回归测试] 同进程的不同 service 也不共享 ACP 停止证明。
#[cfg(unix)]
#[tokio::test]
async fn opened_vault_needs_offline_drain_before_another_owner_can_recover() {
    use peri_swarm::actor::vault_drain::VaultDrain;
    use peri_swarm::domain::{InputMode, TurnStatus};
    use peri_swarm::store::SwarmTurnRow;
    use std::fs::{self, File};
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let id = "opened-by-previous-owner";
    let logical_id = logical(id);
    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path().canonicalize().unwrap();
    fs::set_permissions(&dir_path, fs::Permissions::from_mode(0o700)).unwrap();
    let socket = dir_path.join("v.sock");
    // 严格桥不创建 UDS；这里用和生产 writer 一样的目录共享锁表示旧进程。
    let writer = File::open(&dir_path).unwrap();
    writer.lock_shared().unwrap();
    let original = fixture
        .actor
        .create_session(fixture.command(id, VaultIds::Replace(Vec::new())))
        .await
        .unwrap()
        .session;
    assert!(fixture.actor.is_live(&logical_id));
    let before = fixture.store.swarm_get_session(id).await.unwrap().unwrap();
    assert_eq!(before.state, SessionState::Idle);

    // 模拟旧进程遗留的未结 turn，不调用外部模型。
    fixture
        .store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: id.to_owned(),
            turn_id: "lost-turn".to_owned(),
            status: TurnStatus::InProgress,
            created_at: 1,
            started_at: Some(1),
            completed_at: None,
            error: None,
            usage: None,
            subagent_id: None,
        })
        .await
        .unwrap();
    let events = fixture.bridge.events();
    let replacement = fixture.next_owner();
    let Err(error) = replacement
        .accept_input(&logical_id, super::user_input(InputMode::Turn))
        .await
    else {
        panic!("后继不能为新输入打开宿主");
    };
    assert_eq!(error.code(), UNAVAILABLE);
    let patch = SessionUpdateCommand {
        vault_ids: VaultIds::Replace(vec![fixture.vault().await]),
        ..Default::default()
    };
    assert_eq!(
        replacement
            .update_session(&logical_id, patch)
            .await
            .expect_err("后继不能推进挂载代")
            .code(),
        UNAVAILABLE
    );
    assert_eq!(
        replacement
            .delete_session(&logical_id)
            .await
            .expect_err("后继不能关闭并删除原会话")
            .code(),
        UNAVAILABLE
    );
    assert_eq!(
        fixture
            .store
            .swarm_get_session(id)
            .await
            .unwrap()
            .unwrap()
            .state,
        SessionState::VaultStopUnconfirmed
    );
    assert_eq!(fixture.mount_generation(id).await, Some(1));
    assert_eq!(fixture.bridge.events(), events);
    assert!(fixture.store.swarm_has_open_turn(id).await.unwrap());
    assert!(
        VaultDrain::acquire(&socket).is_err(),
        "旧 writer 活着时维护不能获得排他锁"
    );

    let reports = fixture.actor.shutdown_all().await;
    assert_eq!(reports.len(), 1);
    assert!(
        reports[0].complete,
        "原 ACP reader 和 host 未退出: {}",
        reports[0].report
    );
    assert_eq!(reports[0].session_id, original.root_session_id);
    drop(writer);
    assert_eq!(
        replacement
            .create_session(fixture.command(id, VaultIds::Keep))
            .await
            .expect_err("旧 owner 的成功确认也不可继承")
            .code(),
        UNAVAILABLE
    );

    // The writer's shared `flock` is released when its descriptor closes. On
    // macOS a parallel test process can still observe `WouldBlock` for a short
    // window after that close (no lock-holding fd remains in this process), so
    // wait briefly for the barrier instead of asserting it on the first poll.
    let drain = {
        let mut tries = 0u32;
        loop {
            match VaultDrain::acquire(&socket) {
                Ok(drain) => break drain,
                Err(error) => {
                    tries += 1;
                    assert!(
                        tries < 40,
                        "maintenance never acquired the barrier after the writer exited: {error:?}"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        }
    };
    fixture.bridge.refuse_drain(true);
    assert_eq!(
        drain
            .session(fixture.store.as_ref(), &fixture.config.vaults, &logical_id)
            .await
            .expect_err("沙箱服务未确认排空不能解锁")
            .code(),
        UNAVAILABLE
    );
    assert!(fixture.store.swarm_has_open_turn(id).await.unwrap());
    assert_eq!(
        fixture
            .store
            .swarm_get_session(id)
            .await
            .unwrap()
            .unwrap()
            .state,
        SessionState::VaultStopUnconfirmed
    );
    fixture.bridge.refuse_drain(false);
    drain
        .session(fixture.store.as_ref(), &fixture.config.vaults, &logical_id)
        .await
        .unwrap();
    assert!(!fixture.store.swarm_has_open_turn(id).await.unwrap());
    let terminal = fixture
        .store
        .swarm_get_turn(id, "lost-turn")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(terminal.status, TurnStatus::Failed);
    assert!(terminal.completed_at.is_some());
    let drained = fixture.store.swarm_get_session(id).await.unwrap().unwrap();
    assert_eq!(drained.state, SessionState::VaultCreating);
    assert_eq!(drained.root_session_id, before.root_session_id);
    assert_eq!(drained.cwd, before.cwd);
    assert_eq!(drained.environment, before.environment);
    assert_eq!(fixture.mount_generation(id).await, Some(1));
    drop(drain);

    let recovered = replacement
        .create_session(fixture.command(id, VaultIds::Keep))
        .await
        .unwrap();
    assert_eq!(recovered.session.root_session_id, original.root_session_id);
    assert!(matches!(
        fixture.bridge.events().last(),
        Some(Event::Started(1, _))
    ));
    assert_eq!(fixture.mount_generation(id).await, Some(1));
    let reports = replacement.shutdown_all().await;
    assert_eq!(reports.len(), 1);
    assert!(
        reports[0].complete,
        "恢复后的 ACP 宿主未退出: {}",
        reports[0].report
    );
}

#[tokio::test]
async fn waiting_turn_on_dedicated_vault_reattach_is_recovery_blocked_and_fails_once() {
    use peri_swarm::domain::TurnStatus;
    use peri_swarm::store::SwarmTurnRow;

    let fixture = Fixture::new();
    let id = "vault-waiting-recovery";
    let logical_id = logical(id);
    fixture
        .actor
        .create_session(fixture.command(id, VaultIds::Replace(Vec::new())))
        .await
        .expect("create dedicated vault session");
    // The previous run left an in-progress Turn; the new run must settle it
    // as waiting in the store, rehydrate it in memory, and fail it through
    // the dedicated recovery-blocked path.
    fixture
        .store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: id.to_owned(),
            turn_id: "turn_lost".to_owned(),
            status: TurnStatus::InProgress,
            created_at: 10,
            started_at: Some(10),
            completed_at: None,
            error: None,
            usage: Some(serde_json::json!({ "input_tokens": 5, "output_tokens": 2 })),
            subagent_id: None,
        })
        .await
        .expect("persisted open turn");
    let mount = fixture
        .store
        .swarm_vaults()
        .expect("vault store")
        .get_mount(id)
        .await
        .expect("read mount")
        .expect("mounted session");
    let (_, identity) = fixture
        .bridge
        .reservation(id, false)
        .await
        .expect("read reservation")
        .expect("reserved environment");
    fixture
        .bridge
        .fence(&mount, &identity)
        .await
        .expect("fence the lost run");

    // The persisted Turn is rehydrated before the host opens and settled as
    // failed by the recovery classification instead of staying waiting with no
    // in-memory owner (or letting a second open Turn through).
    assert!(fixture
        .actor
        .ensure_live(&logical_id)
        .await
        .expect("the strict test host is not marked dedicated"));
    let failed = fixture
        .store
        .swarm_get_turn(id, "turn_lost")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(failed.status, TurnStatus::Failed);
    assert_eq!(failed.started_at, Some(10));
    assert_eq!(failed.usage.unwrap()["input_tokens"], 5);
    assert!(
        failed.error.unwrap()["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("session recovery failed: ")),
        "recovery reason is classified"
    );
    assert!(!fixture.store.swarm_has_open_turn(id).await.unwrap());
    assert!(fixture.actor.is_live(&logical_id));

    // The settled failure no longer owns the session; a fresh attach works
    // and the failed Turn is never reopened.
    assert!(fixture
        .actor
        .ensure_live(&logical_id)
        .await
        .expect("reattach after failed recovery"));
    assert!(fixture.actor.is_live(&logical_id));
    assert_eq!(
        fixture
            .store
            .swarm_get_turn(id, "turn_lost")
            .await
            .unwrap()
            .unwrap()
            .status,
        TurnStatus::Failed
    );
    let reports = fixture.actor.shutdown_all().await;
    assert!(
        reports.iter().all(|report| report.complete),
        "dedicated host must stop cleanly"
    );
}
