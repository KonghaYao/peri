use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::domain::{EnvironmentRef, SessionState};
use crate::store::{SwarmBindingRow, SwarmSessionRow, SwarmStore};
use crate::vaults::model::{CredentialPatch, VaultObject};
use crate::vaults::test_support::{environment_auth, fresh_key, manifest, secret_value};
use crate::vaults::{validation, VaultService};

#[tokio::test]
async fn public_projection_has_only_documented_fields_and_metadata_can_clear() {
    let memory = Arc::new(MemorySwarmStore::new());
    let key = Arc::new(fresh_key());
    let service = VaultService::new(memory.clone(), Some(key));
    let vault = service
        .create_vault(None, Metadata::new())
        .await
        .expect("创建 Vault");
    assert_eq!(
        serde_json::to_value(&vault).expect("Vault 投影"),
        json!({
            "object":"vault", "id":vault.id, "created_at":vault.created_at, "name":null, "metadata":{}
        })
    );
    let credential = service
        .create_credential(
            &vault.id,
            "  provider ".into(),
            Metadata::from([("team".into(), "example".into())]),
            environment_auth(),
        )
        .await
        .expect("创建凭据");
    let projected = json!({
        "object":"vault.credential", "id":credential.id, "vault_id":vault.id,
        "created_at":credential.created_at, "updated_at":credential.updated_at,
        "name":"provider", "metadata":{"team":"example"},
        "auth":{"type":"environment_variable", "secret_name":"APP_CREDENTIAL",
            "networking":{"type":"limited", "allowed_hosts":["service.example.test"]}}
    });
    assert_eq!(
        serde_json::to_value(&credential).expect("写投影"),
        projected
    );
    let read = service
        .get_credential(&vault.id, &credential.id)
        .await
        .expect("读凭据");
    assert_eq!(serde_json::to_value(&read).expect("读投影"), projected);
    let other = service
        .create_vault(None, Metadata::new())
        .await
        .expect("另一 Vault");
    assert_eq!(
        service.get_credential(&other.id, &credential.id).await,
        Err(VaultError::UnknownCredential)
    );

    let unchanged = service
        .update_credential(&vault.id, &credential.id, CredentialPatch::default())
        .await
        .expect("空更新");
    assert_eq!(unchanged, credential);
    let updated = service
        .update_credential(
            &vault.id,
            &credential.id,
            CredentialPatch {
                metadata: Some(Metadata::new()),
                secret_value: None,
            },
        )
        .await
        .expect("清除 metadata");
    assert!(updated.metadata.is_empty());
    let row = memory
        .credential_descriptor(&vault.id, &credential.id)
        .await
        .expect("凭据版本");
    assert_eq!(row.secret_revision, 1);
}

#[tokio::test]
async fn vault_window_is_exclusive_with_deleted_cursor_and_limit_plus_one() {
    let store = Arc::new(MemorySwarmStore::new());
    let service = VaultService::new(store, Some(Arc::new(fresh_key())));
    let selected = Metadata::from([("team".into(), "a".into())]);
    let mut ids = Vec::new();
    for _ in 0..4 {
        ids.push(
            service
                .create_vault(None, selected.clone())
                .await
                .expect("创建分页记录")
                .id,
        );
    }
    service
        .create_vault(None, Metadata::new())
        .await
        .expect("创建不匹配记录");
    ids.sort();
    let mut window = VaultWindow {
        order: ItemOrder::Asc,
        limit: 2,
        metadata: selected,
        ..VaultWindow::default()
    };
    assert_eq!(
        page_ids(&service, &window).await,
        [ids[0].clone(), ids[1].clone(), ids[2].clone()]
    );
    service.delete_vault(&ids[1]).await.expect("删除游标");
    window.after = Some(ids[1].clone());
    assert_eq!(
        page_ids(&service, &window).await,
        [ids[2].clone(), ids[3].clone()]
    );
    window.after = None;
    window.order = ItemOrder::Desc;
    assert_eq!(
        page_ids(&service, &window).await,
        [ids[3].clone(), ids[2].clone(), ids[0].clone()]
    );
    window.include_active = false;
    assert!(page_ids(&service, &window).await.is_empty());
    window.limit = 101;
    assert_eq!(
        service.list_vaults(&window).await,
        Err(VaultError::Invalid("limit"))
    );
}

async fn page_ids(service: &VaultService, window: &VaultWindow) -> Vec<String> {
    service
        .list_vaults(window)
        .await
        .expect("读取列表")
        .into_iter()
        .map(|row| row.id)
        .collect()
}

#[tokio::test]
async fn disabled_service_and_vault_quota_do_not_create_extra_rows() {
    let store = Arc::new(MemorySwarmStore::new());
    let disabled = VaultService::new(store.clone(), None);
    assert_eq!(
        disabled.create_vault(None, Metadata::new()).await,
        Err(VaultError::Disabled)
    );
    assert_eq!(VaultError::Disabled.status_code(), 503);
    assert!(store
        .list_vaults(&VaultWindow::default())
        .await
        .expect("读取状态")
        .is_empty());
    for _ in 0..MAX_VAULTS {
        store
            .create_vault(Vault {
                id: validation::issue_id("vault_"),
                object: VaultObject::Vault,
                created_at: 0,
                name: None,
                metadata: Metadata::new(),
            })
            .await
            .expect("配额内创建");
    }
    let service = VaultService::new(store, Some(Arc::new(fresh_key())));
    assert_eq!(
        service.create_vault(None, Metadata::new()).await,
        Err(VaultError::Quota)
    );
}

#[tokio::test]
async fn rotation_requires_next_revision_and_the_same_store_key() {
    let store = Arc::new(MemorySwarmStore::new());
    let key = Arc::new(fresh_key());
    let service = VaultService::new(store.clone(), Some(key.clone()));
    let vault = service
        .create_vault(None, Metadata::new())
        .await
        .expect("创建 Vault");
    let cred = service
        .create_credential(
            &vault.id,
            "provider".into(),
            Metadata::new(),
            environment_auth(),
        )
        .await
        .expect("创建凭据");
    let old = store
        .sealed_credential(&vault.id, &cred.id)
        .await
        .expect("读取密文");
    let mut next = old.descriptor.clone();
    next.secret_revision += 1;
    let sealed = key
        .seal_credential(next.clone(), &secret_value())
        .expect("密封轮换值");
    let wrong = fresh_key()
        .seal_credential(next, &secret_value())
        .expect("另一把 key");
    assert_eq!(
        store
            .update_credential(&vault.id, &cred.id, None, Some(wrong), 0)
            .await,
        Err(VaultError::KeyUnavailable)
    );
    let updated = store
        .update_credential(&vault.id, &cred.id, None, Some(sealed.clone()), 0)
        .await
        .expect("轮换");
    assert_eq!(updated.updated_at, cred.updated_at);
    assert_eq!(
        store
            .update_credential(&vault.id, &cred.id, None, Some(sealed), 0)
            .await,
        Err(VaultError::Conflict)
    );
    let current = store
        .sealed_credential(&vault.id, &cred.id)
        .await
        .expect("当前密文");
    assert_eq!(current.descriptor.secret_revision, 2);
    assert!(current.sealed.nonce != old.sealed.nonce);
}

#[tokio::test]
async fn live_vault_delete_preserves_snapshot_and_session_delete_drops_it() {
    let store = Arc::new(MemorySwarmStore::new());
    let key = Arc::new(fresh_key());
    let service = VaultService::new(store.clone(), Some(key.clone()));
    let vault = service
        .create_vault(None, Metadata::new())
        .await
        .expect("创建 Vault");
    service
        .create_credential(
            &vault.id,
            "provider".into(),
            Metadata::new(),
            environment_auth(),
        )
        .await
        .expect("创建凭据");
    let identity = MountIdentity {
        root_session_id: "root".into(),
        logical_env_id: "env_vlt_example".into(),
        sandbox_id: "sandbox".into(),
        workspace_path: "/workspace".into(),
    };
    let id = "logical";
    seed_session(&store, id, &identity).await;
    let mount = Mount {
        logical_id: id.into(),
        generation: 1,
        vault_ids: vec![vault.id.clone()],
        allowed_domains: None,
    };
    let snapshot = key
        .seal_mount(mount.clone(), &identity, manifest())
        .expect("密封挂载");
    store
        .put_mount(snapshot.clone(), &identity, None)
        .await
        .expect("持久化挂载");
    assert_eq!(
        store.put_mount(snapshot, &identity, None).await,
        Err(VaultError::Conflict)
    );
    let wrong = MountIdentity {
        sandbox_id: "other".into(),
        ..identity.clone()
    };
    assert!(matches!(
        store.sealed_mount(id, &wrong).await,
        Err(VaultError::SnapshotUnavailable)
    ));
    service
        .delete_vault(&vault.id)
        .await
        .expect("删除 live Vault");
    assert!(store.lock().vaults.credentials.is_empty());
    assert_eq!(store.get_mount(id).await.expect("挂载投影"), Some(mount));
    let old = store
        .sealed_mount(id, &identity)
        .await
        .expect("挂载密文")
        .expect("已保存挂载");
    assert!(key.open_mount(&old, &identity).is_ok());
    store.swarm_delete_session(id).await.expect("删除会话");
    assert_eq!(store.get_mount(id).await.expect("挂载投影"), None);
}

async fn seed_session(store: &MemorySwarmStore, id: &str, identity: &MountIdentity) {
    let now = peri_time::now_utc_rfc3339();
    store
        .swarm_create_hosted_session(
            SwarmSessionRow {
                logical_id: id.into(),
                root_session_id: identity.root_session_id.clone(),
                actor_key: "actor".into(),
                cwd: "/workspace".into(),
                state: SessionState::Idle,
                model: None,
                instructions: None,
                mcp_tools: vec![],
                agent_id: "root".to_owned(),
                agent: crate::domain::SessionAgentAttributes::default(),
                environment: EnvironmentRef {
                    kind: EnvironmentKind::OpenAiHosted,
                    id: Some(identity.logical_env_id.clone()),
                },
                metadata: Default::default(),
                prompt_cache_options: None,
                created_at: now.clone(),
                last_activity_at: now.clone(),
                last_item_seq: 0,
            },
            SwarmBindingRow {
                logical_env_id: identity.logical_env_id.clone(),
                logical_id: id.into(),
                sandbox_id: identity.sandbox_id.clone(),
                workspace_path: "/workspace".into(),
                sandbox_root: "/workspace".into(),
                settings_profile: None,
                token_file: None,
                last_run_id: None,
                last_used_at: now,
            },
            false,
        )
        .await
        .expect("预置会话/绑定，不启动运行");
}
