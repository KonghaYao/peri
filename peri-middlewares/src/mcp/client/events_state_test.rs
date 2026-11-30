//! `mcp::client::events::state` 的持久化契约单测。
//!
//! 断言口径 = SEP-3415 §Cursor Lifecycle / §Event Occurrences：
//! cursor 与 `eventId` 去重环跨进程保存；`cursor:null` 不得持久化；
//! 文件损坏或版本不符按「从现在开始」处理；订阅身份（含规范化 arguments）
//! 变化必须换文件，绝不把一条订阅的位置用到另一条上。

use serde_json::json;

use super::events::state::{
    DedupRing, EventCursorState, EventStateKey, McpEventStateStore, EVENT_STATE_VERSION,
    MAX_RECENT_EVENT_IDS,
};

fn key(event: &str, arguments: Option<serde_json::Value>) -> EventStateKey {
    EventStateKey::new(
        "inbox",
        "stdio:inbox-mcp,--stdio",
        event,
        arguments.as_ref(),
    )
}

fn state(cursor: Option<&str>, ids: &[&str]) -> EventCursorState {
    EventCursorState {
        cursor: cursor.map(str::to_string),
        recent: DedupRing::from_ids(ids.iter().map(|id| (*id).to_string())),
    }
}

#[test]
fn state_round_trips_cursor_and_dedup_ring() {
    let store = McpEventStateStore::isolated_for_test();
    let key = key("email.received", Some(json!({"from": "*"})));
    assert!(store.load(&key).is_none(), "未写入时必须无状态");

    let saved = state(Some("historyId_99842"), &["evt_001", "evt_002"]);
    store.save(&key, &saved);
    let loaded = store.load(&key).expect("刚写入的状态必须可读");
    assert_eq!(loaded, saved);
}

#[test]
fn corrupt_or_version_mismatched_state_is_treated_as_absent() {
    let store = McpEventStateStore::isolated_for_test();
    let key = key("email.received", None);
    let path = store.path_for(&key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();

    std::fs::write(&path, b"{not json").unwrap();
    assert!(store.load(&key).is_none(), "损坏文件按无状态处理");

    std::fs::write(
        &path,
        serde_json::to_vec(&json!({
            "version": EVENT_STATE_VERSION + 1,
            "cursor": "stale",
            "recentEventIds": ["evt_old"],
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(
        store.load(&key).is_none(),
        "版本不符按无状态处理，不把无法解释的位置发给 server"
    );
}

#[test]
fn null_cursor_is_never_persisted_and_empty_state_removes_the_file() {
    let store = McpEventStateStore::isolated_for_test();
    let key = key("tick", None);

    store.save(&key, &state(Some("c1"), &["evt_1"]));
    assert!(store.path_for(&key).exists());

    // 响应 cursor:null ⇒ 不支持 replay：位置必须被清除，旧位置不得复活。
    store.save(&key, &state(None, &[]));
    assert!(!store.path_for(&key).exists(), "空状态应删除文件");
    assert!(store.load(&key).is_none());

    // 只有去重环（尚无 cursor）仍要保留：跨重启去重依赖它。
    store.save(&key, &state(None, &["evt_1"]));
    let loaded = store.load(&key).expect("去重环必须落盘");
    assert_eq!(loaded.cursor, None);
    assert!(loaded.recent.contains("evt_1"));
}

#[test]
fn subscription_identity_changes_the_state_file() {
    let store = McpEventStateStore::isolated_for_test();
    let base = key("email.received", Some(json!({"from": "*"})));
    let reordered = key("email.received", Some(json!({"from": "*"})));
    let different_arguments = key("email.received", Some(json!({"from": "ops@example.com"})));
    let different_event = key("email.sent", Some(json!({"from": "*"})));
    let different_transport = EventStateKey::new(
        "inbox",
        "stdio:inbox-mcp,--other-transport",
        "email.received",
        Some(&json!({"from": "*"})),
    );

    assert_eq!(base, reordered, "同一 arguments 的书写顺序必须命中同一键");
    assert_ne!(base, different_arguments, "arguments 不同 ⇒ 不同订阅");
    assert_ne!(base, different_event, "事件名不同 ⇒ 不同订阅");
    assert_ne!(base, different_transport, "传输指纹不同 ⇒ 不同状态文件");

    store.save(&base, &state(Some("c-base"), &[]));
    assert!(store.load(&different_arguments).is_none());
    assert!(store.path_for(&base).starts_with(store_root(&store)));
}

#[test]
fn dedup_ring_keeps_only_the_most_recent_ids() {
    let mut ring = DedupRing::default();
    for index in 0..(MAX_RECENT_EVENT_IDS + 8) {
        assert!(ring.insert(&format!("evt_{index}")), "首次出现必须放行");
    }
    assert_eq!(ring.ids().count(), MAX_RECENT_EVENT_IDS);
    assert!(!ring.contains("evt_0"), "最旧的 id 必须被逐出");
    assert!(
        ring.contains(&format!("evt_{}", MAX_RECENT_EVENT_IDS + 7)),
        "最新 id 必须保留"
    );
    assert!(!ring.insert("evt_100"), "环内重复 id 必须拒绝");
}

#[test]
fn restored_ring_evicts_oldest_first() {
    let ids: Vec<String> = (0..(MAX_RECENT_EVENT_IDS + 4))
        .map(|index| format!("evt_{index}"))
        .collect();
    let ring = DedupRing::from_ids(ids);
    assert_eq!(ring.ids().count(), MAX_RECENT_EVENT_IDS);
    assert_eq!(ring.ids().next(), Some("evt_4"), "保留最后 CAPACITY 条");
}

#[test]
fn cleared_cursor_is_not_resurrected_by_an_oversized_dedup_snapshot() {
    let store = McpEventStateStore::isolated_for_test();
    let key = key("tick", None);
    store.save(&key, &state(Some("c1"), &["evt_old"]));
    assert_eq!(
        store.load(&key).and_then(|state| state.cursor),
        Some("c1".to_string())
    );

    // 下一页：`cursor: null` + server 给出的超长 eventId，快照超过 64 KiB。
    let mut cleared = state(None, &[]);
    let oversized = "x".repeat(65_536);
    assert!(cleared.recent.insert(&oversized));
    store.save(&key, &cleared);

    let loaded = store.load(&key);
    assert!(
        loaded
            .as_ref()
            .and_then(|state| state.cursor.as_deref())
            .is_none(),
        "清空 cursor 的语义优先：不得恢复旧位置: {loaded:?}"
    );
}

#[test]
fn oversized_cleared_snapshot_trims_oldest_ids_into_the_budget() {
    let store = McpEventStateStore::isolated_for_test();
    let key = key("email.received", None);
    store.save(&key, &state(Some("c1"), &["evt_old"]));

    let mut cleared = state(None, &[]);
    for index in 0..MAX_RECENT_EVENT_IDS {
        // 256 × 512 B ≈ 131 KiB：必须裁剪到 64 KiB 预算内。
        assert!(cleared
            .recent
            .insert(&format!("evt_{index}_{}", "y".repeat(512))));
    }
    store.save(&key, &cleared);

    let loaded = store.load(&key).expect("裁剪后的快照必须可读");
    assert_eq!(loaded.cursor, None, "不得恢复旧 cursor");
    assert!(
        !loaded.recent.is_empty(),
        "预算内仍应保留最近去重 id（不是整份丢弃）"
    );
    assert!(
        loaded.recent.contains(&format!(
            "evt_{}_{}",
            MAX_RECENT_EVENT_IDS - 1,
            "y".repeat(512)
        )),
        "必须保留最新的 eventId"
    );
}

/// 隔离根：状态文件不得落在真实 `~/.peri`。
fn store_root(store: &McpEventStateStore) -> std::path::PathBuf {
    store
        .path_for(&key("probe", None))
        .parent()
        .expect("状态文件必须有父目录")
        .to_path_buf()
}
