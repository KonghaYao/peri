use std::sync::Arc;

use super::*;
use crate::bootstrap::{vaults::open_with_vault_key, BootstrapError};
use crate::config::VaultConfig;
use crate::domain::{EnvironmentKind, EnvironmentRef};
use crate::store::postgres::test_fixture::{binding, session, TestSchema};
use crate::store::{SwarmStore, VaultStore, SWARM_STATE_SCHEMA_VERSION};
use crate::vaults::model::{CredentialPatch, Metadata, Mount, SealedMount, VaultWindow};
use crate::vaults::test_support::{
    environment_auth, fresh_key, fresh_key_env, manifest, secret_value, secrets_match,
};
use crate::vaults::VaultService;

fn config_with_key() -> VaultConfig {
    let encoded = fresh_key_env();
    VaultConfig::from_env_map(&|name| match name {
        "PERI_SWARM_VAULTS_ENABLED" => Some("true".into()),
        "PERI_SWARM_VAULT_KEY" => Some((*encoded).clone()),
        _ => None,
    })
    .expect("启用 Vaults")
}

async fn append_mount(
    store: &SwarmStateStore,
    id: &str,
    vault_id: &str,
    key: &VaultKey,
) -> MountIdentity {
    let identity = seed_session(store, id).await;
    let mount = Mount {
        logical_id: id.into(),
        generation: 1,
        vault_ids: vec![vault_id.into()],
        allowed_domains: Some(vec!["service.example.test".into()]),
    };
    let row = key
        .seal_mount(mount, &identity, manifest())
        .expect("密封快照");
    store
        .put_mount(row, &identity, None)
        .await
        .expect("保存快照");
    identity
}

async fn seed_session(store: &SwarmStateStore, id: &str) -> MountIdentity {
    let env_id = format!("env_vlt_{id}");
    let mut session = session(id, "/workspace/cwd");
    session.environment = EnvironmentRef {
        kind: EnvironmentKind::OpenAiHosted,
        id: Some(env_id.clone()),
    };
    let binding = binding(&env_id, id);
    let identity = MountIdentity {
        root_session_id: session.root_session_id.clone(),
        logical_env_id: env_id,
        sandbox_id: binding.sandbox_id.clone(),
        workspace_path: binding.workspace_path.clone(),
    };
    store
        .swarm_create_hosted_session(session, binding, false)
        .await
        .expect("预置会话与绑定，不启动运行");
    identity
}

struct SeededRows {
    store: Arc<SwarmStateStore>,
    vault_id: String,
    credential_id: String,
    identity: MountIdentity,
}

const SESSION: &str = "vault-session";

async fn seed(fixture: &TestSchema, key: Arc<VaultKey>) -> SeededRows {
    let store = Arc::new(fixture.store().await);
    let service = VaultService::new(store.clone(), Some(key.clone()));
    let vault = service
        .create_vault(None, Metadata::new())
        .await
        .expect("创建 Vault");
    let cred = service
        .create_credential(
            &vault.id,
            "example".into(),
            Metadata::new(),
            environment_auth(),
        )
        .await
        .expect("创建凭据");
    let identity = append_mount(&store, SESSION, &vault.id, &key).await;
    SeededRows {
        store,
        vault_id: vault.id,
        credential_id: cred.id,
        identity,
    }
}

#[tokio::test]
async fn vaults_startup_gate_checks_each_table_and_disabled_still_opens_current() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let old = config_with_key();
    let other = config_with_key();
    let key = old.key().expect("已装载");
    let other_key = other.key().expect("已装载");
    let seeded = seed(&fixture, key.clone()).await;
    let config = fixture.config();
    open_with_vault_key(&config, &old)
        .await
        .expect("两个表均匹配")
        .close()
        .await
        .expect("关闭匹配连接");
    assert_bootstrap_mismatch(&config, &other).await;

    // 各造一个混合集合，两个用例分别让凭据或挂载表单独报告不匹配。
    let pool = fixture.pool().await;
    for sql in [
        "UPDATE swarm_vault_credentials SET key_id = $1 WHERE ciphertext IS NOT NULL",
        "UPDATE swarm_session_vault_mounts SET key_id = $1 WHERE ciphertext IS NOT NULL",
    ] {
        sqlx::query(sql)
            .bind(other_key.id())
            .execute(&pool)
            .await
            .expect("设置组间不匹配");
        assert_bootstrap_mismatch(&config, &old).await;
        assert_bootstrap_mismatch(&config, &other).await;
        sqlx::query(sql)
            .bind(key.id())
            .execute(&pool)
            .await
            .expect("还原本地夹具");
    }
    seeded
        .store
        .delete_vault(&seeded.vault_id)
        .await
        .expect("删除 live Vault 并级联凭据");
    assert_eq!(fixture.count("swarm_vault_credentials").await, 0);
    assert_eq!(fixture.count("swarm_session_vault_mounts").await, 1);
    assert_bootstrap_mismatch(&config, &other).await;
    open_with_vault_key(&config, &VaultConfig::default())
        .await
        .expect("禁用不需要 key")
        .close()
        .await
        .expect("关闭禁用连接");
    assert_eq!(fixture.meta().await[0].0, SWARM_STATE_SCHEMA_VERSION);
    seeded
        .store
        .swarm_delete_session(SESSION)
        .await
        .expect("删除会话");
    assert_eq!(fixture.count("swarm_session_vault_mounts").await, 0);
    pool.close().await;
    seeded.store.close().await.expect("关闭状态库");
    fixture.close().await;
}

async fn assert_bootstrap_mismatch(config: &SwarmStateStoreConfig, key: &VaultConfig) {
    let failure = open_with_vault_key(config, key)
        .await
        .expect_err("启动必须拒绝不匹配集合");
    assert!(
        matches!(failure, BootstrapError::StateStoreOpen(detail) if detail == VaultError::KeyUnavailable.to_string())
    );
}

#[tokio::test]
async fn first_seal_writes_serialize_across_independent_pools_and_both_tables() {
    let Some(fixture) =
        TestSchema::create_with_options(Some("-c default_transaction_isolation=repeatable\\ read"))
            .await
    else {
        return;
    };
    let a = Arc::new(fixture.store().await);
    let b = Arc::new(fixture.store().await);
    let key_a = Arc::new(fresh_key());
    let key_b = Arc::new(fresh_key());
    a.verify_vault_key(&key_a).await.expect("空库允许启动 A");
    b.verify_vault_key(&key_b).await.expect("空库允许启动 B");
    let service_a = VaultService::new(a.clone(), Some(key_a.clone()));
    let service_b = VaultService::new(b.clone(), Some(key_b.clone()));
    let vault = service_a
        .create_vault(None, Metadata::new())
        .await
        .expect("创建 Vault");
    let identity = seed_session(&b, SESSION).await;
    let mount = Mount {
        logical_id: SESSION.into(),
        generation: 1,
        vault_ids: vec![vault.id.clone()],
        allowed_domains: None,
    };
    let row = key_b
        .seal_mount(mount, &identity, manifest())
        .expect("B 密封挂载");
    let barrier = tokio::sync::Barrier::new(2);
    let (credential, mount) = tokio::join!(
        async {
            barrier.wait().await;
            service_a
                .create_credential(
                    &vault.id,
                    "example".into(),
                    Metadata::new(),
                    environment_auth(),
                )
                .await
        },
        async {
            barrier.wait().await;
            b.put_mount(row, &identity, None).await
        }
    );
    match (credential, mount) {
        (Ok(credential), Err(VaultError::KeyUnavailable)) => {
            a.verify_vault_key(&key_a).await.expect("仅 A 的 key 可用");
            assert_eq!(
                b.verify_vault_key(&key_b).await,
                Err(VaultError::KeyUnavailable)
            );
            let result = service_b
                .update_credential(
                    &vault.id,
                    &credential.id,
                    CredentialPatch {
                        secret_value: Some(secret_value()),
                        ..CredentialPatch::default()
                    },
                )
                .await;
            assert_eq!(
                result,
                Err(VaultError::KeyUnavailable),
                "异 key 不能轮换现有密文"
            );
        }
        (Err(VaultError::KeyUnavailable), Ok(())) => {
            b.verify_vault_key(&key_b).await.expect("仅 B 的 key 可用");
            assert_eq!(
                a.verify_vault_key(&key_a).await,
                Err(VaultError::KeyUnavailable)
            );
        }
        _ => panic!("必须恰有一个首写成功，另一个报 KeyUnavailable"),
    }
    assert_eq!(
        fixture.count("swarm_vault_credentials").await
            + fixture.count("swarm_session_vault_mounts").await,
        1
    );
    a.close().await.expect("关闭连接 A");
    b.close().await.expect("关闭连接 B");
    fixture.close().await;
}

#[tokio::test]
async fn rekey_reseals_both_tables_and_can_be_reversed_without_changing_data_or_versions() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let old = Arc::new(fresh_key());
    let next = fresh_key();
    let seeded = seed(&fixture, old.clone()).await;
    let old_cred = seeded
        .store
        .sealed_credential(&seeded.vault_id, &seeded.credential_id)
        .await
        .expect("读取原封套");
    let old_mount = seeded
        .store
        .sealed_mount(SESSION, &seeded.identity)
        .await
        .expect("读取挂载")
        .expect("存在挂载");
    let empty_id = "empty-mount";
    let empty_identity = seed_session(&seeded.store, empty_id).await;
    let empty = Mount {
        logical_id: empty_id.into(),
        generation: 1,
        vault_ids: vec![],
        allowed_domains: None,
    };
    seeded
        .store
        .put_mount(
            SealedMount::empty(empty.clone()).expect("空挂载"),
            &empty_identity,
            None,
        )
        .await
        .expect("保存无密文挂载");
    assert_eq!(
        SwarmStateStore::rekey_vaults(&fixture.config(), &old, &next).await,
        Ok(VaultRekeyOutcome::Applied)
    );
    assert_eq!(
        seeded.store.verify_vault_key(&old).await,
        Err(VaultError::KeyUnavailable)
    );
    seeded
        .store
        .verify_vault_key(&next)
        .await
        .expect("两表均由新 key 覆盖");

    let new_cred = seeded
        .store
        .sealed_credential(&seeded.vault_id, &seeded.credential_id)
        .await
        .expect("新凭据封套");
    let new_mount = seeded
        .store
        .sealed_mount(SESSION, &seeded.identity)
        .await
        .expect("新挂载封套")
        .expect("存在挂载");
    assert_eq!(old_cred.descriptor.public, new_cred.descriptor.public);
    assert_eq!(
        old_cred.descriptor.secret_revision,
        new_cred.descriptor.secret_revision
    );
    assert_eq!(old_mount.mount(), new_mount.mount());
    assert!(old_cred.sealed.nonce != new_cred.sealed.nonce);
    assert!(old_mount
        .sealed
        .as_ref()
        .zip(new_mount.sealed.as_ref())
        .is_some_and(|(a, b)| a.nonce != b.nonce));
    let old_value = old.open_credential(&old_cred).expect("原凭据值");
    let new_value = next.open_credential(&new_cred).expect("重封后的凭据值");
    assert!(secrets_match(&old_value, &new_value));
    assert!(
        *old.open_mount(&old_mount, &seeded.identity)
            .expect("原快照")
            == *next
                .open_mount(&new_mount, &seeded.identity)
                .expect("重封后的快照")
    );
    assert!(old.open_credential(&new_cred).is_err());
    assert!(old.open_mount(&new_mount, &seeded.identity).is_err());
    let empty_row = seeded
        .store
        .sealed_mount(empty_id, &empty_identity)
        .await
        .expect("读取空挂载")
        .expect("存在空挂载");
    assert_eq!(empty_row.mount(), &empty);
    assert!(empty_row.sealed.is_none());
    // 模拟成功 COMMIT 的响应丢失：在已提交状态运行真实对账路径。
    assert_eq!(
        seeded.store.reconcile_vault_rekey(&old, &next).await,
        Ok(())
    );

    // 使用新 key 反向换钥，恢复两表由旧 key 打开，不恢复旧 nonce。
    assert_eq!(
        SwarmStateStore::rekey_vaults(&fixture.config(), &next, &old).await,
        Ok(VaultRekeyOutcome::Applied)
    );
    assert_eq!(
        seeded.store.verify_vault_key(&next).await,
        Err(VaultError::KeyUnavailable)
    );
    let restored_cred = seeded
        .store
        .sealed_credential(&seeded.vault_id, &seeded.credential_id)
        .await
        .expect("反向换钥后的凭据封套");
    let restored_mount = seeded
        .store
        .sealed_mount(SESSION, &seeded.identity)
        .await
        .expect("读取反向换钥后的挂载")
        .expect("存在挂载");
    assert_eq!(
        restored_cred.descriptor.secret_revision,
        old_cred.descriptor.secret_revision
    );
    assert_eq!(restored_mount.mount(), old_mount.mount());
    assert!(restored_cred.sealed.nonce != old_cred.sealed.nonce);
    assert!(restored_mount
        .sealed
        .as_ref()
        .zip(old_mount.sealed.as_ref())
        .is_some_and(|(restored, original)| restored.nonce != original.nonce));
    let restored_value = old.open_credential(&restored_cred).expect("恢复原凭据值");
    assert!(secrets_match(&old_value, &restored_value));
    assert!(
        *old.open_mount(&restored_mount, &seeded.identity)
            .expect("恢复原快照")
            == *old
                .open_mount(&old_mount, &seeded.identity)
                .expect("原快照")
    );
    seeded.store.close().await.expect("关闭状态库");
    fixture.close().await;
}

#[tokio::test]
async fn bad_mount_tag_rolls_back_credential_changes_and_public_queries_do_not_open_ciphertext() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let old = Arc::new(fresh_key());
    let next = fresh_key();
    let seeded = seed(&fixture, old.clone()).await;
    let before = seeded
        .store
        .sealed_credential(&seeded.vault_id, &seeded.credential_id)
        .await
        .expect("原凭据密文");
    fixture
        .execute(
            "UPDATE swarm_session_vault_mounts SET ciphertext = set_byte(ciphertext,
            octet_length(ciphertext) - 1, get_byte(ciphertext, octet_length(ciphertext) - 1) # 1)",
        )
        .await;
    assert_eq!(
        SwarmStateStore::rekey_vaults(&fixture.config(), &old, &next).await,
        Err(VaultRekeyError::Unapplied)
    );
    let after = seeded
        .store
        .sealed_credential(&seeded.vault_id, &seeded.credential_id)
        .await
        .expect("检查回滚");
    assert!(
        before.sealed.key_id == after.sealed.key_id
            && before.sealed.nonce == after.sealed.nonce
            && before.sealed.ciphertext == after.sealed.ciphertext
    );
    assert_eq!(
        seeded.store.reconcile_vault_rekey(&old, &next).await,
        Err(VaultRekeyError::Unapplied)
    );

    let pool = fixture.pool().await;
    // 损坏 live 密文。GET/LIST 及 metadata-only 写仍只读公开列。
    fixture.execute("UPDATE swarm_vault_credentials SET ciphertext = set_byte(ciphertext, 0, get_byte(ciphertext, 0) # 1)").await;
    let service = VaultService::new(seeded.store.clone(), Some(old.clone()));
    let public = service
        .get_credential(&seeded.vault_id, &seeded.credential_id)
        .await
        .expect("GET 公共投影");
    assert_eq!(public, before.descriptor.public);
    assert_eq!(
        service
            .list_credentials(&seeded.vault_id, &VaultWindow::default())
            .await
            .expect("LIST 公共投影"),
        [public]
    );
    let metadata = Metadata::from([("test".into(), "metadata-only".into())]);
    assert_eq!(
        service
            .update_credential(
                &seeded.vault_id,
                &seeded.credential_id,
                CredentialPatch {
                    metadata: Some(metadata.clone()),
                    secret_value: None
                }
            )
            .await
            .expect("写响应投影")
            .metadata,
        metadata
    );
    let mut tx = pool.begin().await.expect("测试事务");
    sqlx::query("UPDATE swarm_session_vault_mounts SET key_id = $1 WHERE ciphertext IS NOT NULL")
        .bind(next.id())
        .execute(&mut *tx)
        .await
        .expect("造混合集合");
    tx.commit().await.expect("提交本地异常状态");
    assert_eq!(
        seeded.store.reconcile_vault_rekey(&old, &next).await,
        Err(VaultRekeyError::CommitUnknown)
    );
    pool.close().await;
    seeded.store.close().await.expect("关闭状态库");
    fixture.close().await;
}

#[test]
fn rekey_diagnostic_reports_the_required_schema_version() {
    assert_eq!(
        VaultRekeyError::SchemaUnavailable.to_string(),
        format!(
            "vault rekey requires an accessible Swarm state schema v{SWARM_STATE_SCHEMA_VERSION}"
        )
    );
}

#[tokio::test]
async fn rekey_does_not_initialize_a_schema_and_an_empty_current_schema_has_no_new_key_pin() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let config = fixture.config();
    let old = fresh_key();
    let next = fresh_key();
    assert_eq!(
        SwarmStateStore::rekey_vaults(&config, &old, &next).await,
        Err(VaultRekeyError::SchemaUnavailable)
    );
    assert!(fixture.relations().await.is_empty());
    let store = fixture.store().await;
    assert_eq!(
        SwarmStateStore::rekey_vaults(&config, &old, &next).await,
        Ok(VaultRekeyOutcome::NoCiphertext)
    );
    assert_eq!(
        store.reconcile_vault_rekey(&old, &next).await,
        Err(VaultRekeyError::CommitUnknown)
    );
    store
        .verify_vault_key(&old)
        .await
        .expect("空 schema 没有固定旧 key");
    store
        .verify_vault_key(&next)
        .await
        .expect("空 schema 没有固定新 key");
    store.close().await.expect("关闭状态库");
    fixture.close().await;
}
