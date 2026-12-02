use std::path::Path;

use super::*;
use crate::errors::ErrorCode;

fn binding(root: &Path, sandbox_id: &str) -> Binding {
    Binding {
        sandbox_id: sandbox_id.to_owned(),
        workspace_path: workspace_path(root, sandbox_id).unwrap(),
        last_run_id: None,
        last_used_at: "2026-12-02T00:00:00.000Z".to_owned(),
    }
}

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[test]
fn sandbox_id_matches_js_derivation() {
    // 与 `sha256("peri-sandbox-session:" + id)[0..32]` 的取值逐字节对照。
    assert_eq!(
        derive_sandbox_id("env-a"),
        "sbx_98ee61ee1f5ab036cbad06a6d94928f1"
    );
    assert_eq!(
        derive_sandbox_id("env-b"),
        "sbx_ac4fa884e0ceae696a3736940f39f6c3"
    );
    assert_eq!(
        derive_sandbox_id("logical-1"),
        "sbx_d6f326654312c396fdfef4d589d4b51b"
    );
    assert!(is_sandbox_id(&derive_sandbox_id("env-a")));
    assert!(!is_sandbox_id("sbx_98EE61EE1F5AB036CBAD06A6D94928F1"));
    assert!(!is_sandbox_id("sbx_98ee61ee"));
    assert!(!is_sandbox_id("98ee61ee1f5ab036cbad06a6d94928f1"));
}

#[cfg(unix)]
#[test]
fn workspace_path_is_under_the_root() {
    let root = Path::new("/srv/sandboxes");
    assert_eq!(
        workspace_path(root, "sbx_98ee61ee1f5ab036cbad06a6d94928f1").unwrap(),
        "/srv/sandboxes/sbx_98ee61ee1f5ab036cbad06a6d94928f1/workspace"
    );
}

#[tokio::test]
async fn missing_bindings_file_is_empty() {
    let directory = tempfile::tempdir().unwrap();
    let store = BindingsStore::load(directory.path()).unwrap();
    assert_eq!(store.path(), directory.path().join(BINDINGS_FILE));
    assert!(store.get("env-a").await.is_none());
}

#[tokio::test]
async fn record_writes_private_camel_case_file() {
    let directory = tempfile::tempdir().unwrap();
    let store = BindingsStore::load(directory.path()).unwrap();
    let sandbox_id = derive_sandbox_id("env-a");
    store
        .record("env-a", binding(directory.path(), &sandbox_id))
        .await
        .unwrap();

    let text = std::fs::read_to_string(store.path()).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["version"], 1);
    assert_eq!(parsed["bindings"]["env-a"]["sandboxId"], sandbox_id);
    assert_eq!(
        parsed["bindings"]["env-a"]["workspacePath"],
        workspace_path(directory.path(), &sandbox_id).unwrap()
    );
    assert!(parsed["bindings"]["env-a"]["lastRunId"].is_null());
    assert_eq!(
        parsed["bindings"]["env-a"]["lastUsedAt"],
        "2026-12-02T00:00:00.000Z"
    );
    // 显式 null 与固定键序（serde 按字段声明序输出）。
    #[cfg(unix)]
    {
        let expected = format!(
            "{{\n  \"version\": 1,\n  \"bindings\": {{\n    \"env-a\": {{\n      \"sandboxId\": \"{sandbox_id}\",\n      \"workspacePath\": \"{}\",\n      \"lastRunId\": null,\n      \"lastUsedAt\": \"2026-12-02T00:00:00.000Z\"\n    }}\n  }}\n}}\n",
            workspace_path(directory.path(), &sandbox_id).unwrap()
        );
        assert_eq!(text, expected);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(store.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    // 重新加载读到同一绑定。
    let reloaded = BindingsStore::load(directory.path()).unwrap();
    assert_eq!(
        reloaded.get("env-a").await,
        Some(binding(directory.path(), &sandbox_id))
    );
}

#[tokio::test]
async fn record_replaces_atomically_without_leaving_temp_files() {
    let directory = tempfile::tempdir().unwrap();
    let store = BindingsStore::load(directory.path()).unwrap();
    let sandbox_id = derive_sandbox_id("env-a");
    store
        .record("env-a", binding(directory.path(), &sandbox_id))
        .await
        .unwrap();
    let mut stopped = binding(directory.path(), &sandbox_id);
    stopped.last_run_id = Some("run-1".to_owned());
    store.record("env-a", stopped.clone()).await.unwrap();

    assert_eq!(store.get("env-a").await, Some(stopped));
    let names: Vec<String> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec![BINDINGS_FILE.to_owned()]);
}

/// 写盘失败时内存映射必须保持调用前状态：成功返回以持久写入为前提。
#[tokio::test]
async fn failed_flush_keeps_the_previous_memory_table() {
    let directory = tempfile::tempdir().unwrap();
    let store = BindingsStore::load(directory.path()).unwrap();
    let sandbox_a = derive_sandbox_id("env-a");
    store
        .record("env-a", binding(directory.path(), &sandbox_a))
        .await
        .unwrap();

    // 让原子替换失败：先删文件，再用同名目录占住 bindings.json。
    let path = store.path().to_path_buf();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();

    let sandbox_b = derive_sandbox_id("env-b");
    let error = store
        .record("env-b", binding(directory.path(), &sandbox_b))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::BindingsInvalid);
    assert!(
        store.get("env-b").await.is_none(),
        "a failed record must not leak into memory"
    );
    assert!(
        store.get("env-a").await.is_some(),
        "a failed record must keep the previous entries"
    );

    let error = store.forget("env-a").await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::BindingsInvalid);
    assert!(
        store.get("env-a").await.is_some(),
        "a failed forget must keep the entry"
    );

    // 恢复后重试成功：盘上是旧表加新条目，内存也一并提交。
    std::fs::remove_dir(&path).unwrap();
    store
        .record("env-b", binding(directory.path(), &sandbox_b))
        .await
        .unwrap();
    let reloaded = BindingsStore::load(directory.path()).unwrap();
    assert!(reloaded.get("env-a").await.is_some());
    assert_eq!(
        reloaded.get("env-b").await,
        Some(binding(directory.path(), &sandbox_b))
    );
}

/// `deleteData` 成功返回后磁盘不得再留有该绑定：即使内存表没有这个键，也必须
/// 按候选表重写文件，而不是当成 no-op。
#[tokio::test]
async fn forget_clears_a_binding_that_only_exists_on_disk() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let sandbox_id = derive_sandbox_id("env-a");
    // 内存表来自「文件还不存在」的时刻，随后磁盘上出现了绑定。
    let store = BindingsStore::load(root).unwrap();
    let text = serde_json::json!({
        "version": 1,
        "bindings": {
            "env-a": {
                "sandboxId": &sandbox_id,
                "workspacePath": workspace_path(root, &sandbox_id).unwrap(),
                "lastRunId": null,
                "lastUsedAt": "2026-12-02T00:00:00.000Z",
            }
        }
    })
    .to_string();
    write(&root.join(BINDINGS_FILE), &text);
    let disk = BindingsStore::load(root).unwrap();
    assert!(disk.get("env-a").await.is_some());

    store.forget("env-a").await.unwrap();

    let reloaded = BindingsStore::load(root).unwrap();
    assert!(
        reloaded.get("env-a").await.is_none(),
        "a successful deleteData must leave no binding on disk"
    );
}

#[test]
fn invalid_json_is_bindings_invalid() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(BINDINGS_FILE);
    write(&path, "{not json");
    let error = BindingsStore::load(directory.path()).unwrap_err();
    assert_eq!(error.code(), ErrorCode::BindingsInvalid);
    assert!(error.message().contains("not valid JSON"));
}

#[test]
fn strict_schema_rejections() {
    let cases = [
        r#"{"version":2,"bindings":{}}"#,
        r#"{"version":1,"bindings":{},"extra":true}"#,
        r#"{"version":1,"bindings":{"env-a":{"sandboxId":"sbx_98ee61ee1f5ab036cbad06a6d94928f1","workspacePath":"/srv/w","lastUsedAt":"2026-12-02T00:00:00.000Z"}}}"#,
        r#"{"version":1,"bindings":{"env-a":{"sandboxId":"sbx_98EE61EE1F5AB036CBAD06A6D94928F1","workspacePath":"/srv/w","lastRunId":null,"lastUsedAt":"2026-12-02T00:00:00.000Z"}}}"#,
        r#"{"version":1,"bindings":{"env-a":{"sandboxId":"sbx_98ee61ee1f5ab036cbad06a6d94928f1","workspacePath":"srv/w","lastRunId":null,"lastUsedAt":"2026-12-02T00:00:00.000Z"}}}"#,
        r#"{"version":1,"bindings":{"env-a":{"sandboxId":"sbx_98ee61ee1f5ab036cbad06a6d94928f1","workspacePath":"/srv/w","lastRunId":"","lastUsedAt":"2026-12-02T00:00:00.000Z"}}}"#,
        r#"{"version":1,"bindings":{"env-a":{"sandboxId":"sbx_98ee61ee1f5ab036cbad06a6d94928f1","workspacePath":"/srv/w","lastRunId":null,"lastUsedAt":"yesterday"}}}"#,
    ];
    for (index, text) in cases.iter().enumerate() {
        let directory = tempfile::tempdir().unwrap();
        write(&directory.path().join(BINDINGS_FILE), text);
        let error = BindingsStore::load(directory.path()).unwrap_err();
        assert_eq!(error.code(), ErrorCode::BindingsInvalid, "case {index}");
        assert!(
            error
                .message()
                .contains("does not match the expected schema"),
            "case {index}: {}",
            error.message()
        );
    }
}

#[tokio::test]
async fn stopped_binding_round_trips() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(BINDINGS_FILE);
    let sandbox_id = derive_sandbox_id("env-a");
    let document = serde_json::json!({
        "version": 1,
        "bindings": {
            "env-a": {
                "sandboxId": sandbox_id,
                "workspacePath": workspace_path(directory.path(), &sandbox_id).unwrap(),
                "lastRunId": "run-7",
                "lastUsedAt": "2026-11-01T01:02:03.456Z",
            }
        }
    });
    write(&path, &document.to_string());
    let store = BindingsStore::load(directory.path()).unwrap();
    let loaded = store.get("env-a").await.unwrap();
    assert_eq!(loaded.sandbox_id, sandbox_id);
    assert_eq!(loaded.last_run_id.as_deref(), Some("run-7"));
    assert_eq!(loaded.last_used_at, "2026-11-01T01:02:03.456Z");
}

#[cfg(unix)]
#[test]
fn symlink_bindings_file_is_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("elsewhere.json");
    write(&target, r#"{"version":1,"bindings":{}}"#);
    let link = directory.path().join(BINDINGS_FILE);
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let error = BindingsStore::load(directory.path()).unwrap_err();
    assert_eq!(error.code(), ErrorCode::BindingsInvalid);
    assert!(error.message().contains("regular file"));
}

#[cfg(unix)]
#[test]
fn group_readable_bindings_file_is_rejected() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(BINDINGS_FILE);
    std::fs::write(&path, r#"{"version":1,"bindings":{}}"#).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    let error = BindingsStore::load(directory.path()).unwrap_err();
    assert_eq!(error.code(), ErrorCode::BindingsInsecure);
    assert!(error.message().contains("0600"));
}
