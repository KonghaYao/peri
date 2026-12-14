use std::time::Duration;

use sqlx::{Postgres, Row, Transaction};

use super::budget::REQUEST_BUDGET;
use super::schema::{require_current_schema, LOCK_SCHEMA_SQL};
use super::vault_mounts::decode_sealed;
use super::vaults::{credential_columns, db_error, decode_sealed_credential, Tx};
use super::{SwarmStateStore, SwarmStateStoreConfig};
use crate::vaults::crypto::VaultKey;
use crate::vaults::model::MountIdentity;
use crate::vaults::VaultError;

const BATCH: i64 = 32;
const REKEY_BUDGET: Duration = Duration::from_secs(300);

/// 离线换钥已确认的状态，不携带标识或密钥。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaultRekeyOutcome {
    Applied,
    NoCiphertext,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum VaultRekeyError {
    #[error(
        "vault rekey requires an accessible Swarm state schema v{}",
        super::schema::SWARM_STATE_SCHEMA_VERSION
    )]
    SchemaUnavailable,
    #[error("vault rekey requires a different next key")]
    SameKey,
    #[error("vault rekey refused because the configured current key does not match the store")]
    KeyMismatch,
    #[error("vault rekey was not applied")]
    Unapplied,
    #[error("vault rekey COMMIT outcome could not be confirmed; do not replay or switch keys")]
    CommitUnknown,
}

impl SwarmStateStore {
    /// 读两个表的 key ID 集合，不读取密文、nonce 或任何明文。
    pub async fn verify_vault_key(&self, key: &VaultKey) -> Result<(), VaultError> {
        let mut tx = self
            .begin_vaults(false)
            .await
            .map_err(|_| VaultError::KeyUnavailable)?;
        let ids = key_ids(&mut tx)
            .await
            .map_err(|_| VaultError::KeyUnavailable)?;
        if !all_match(&ids, key) {
            return Err(VaultError::KeyUnavailable);
        }
        // 只读事务，释放维护共享锁。
        tx.rollback().await.map_err(|_| VaultError::KeyUnavailable)
    }

    /// 离线入口：调用前应停止 writers 和专用 runs。只连接状态库，绝不初始化或迁移。
    pub async fn rekey_vaults(
        config: &SwarmStateStoreConfig,
        old: &VaultKey,
        next: &VaultKey,
    ) -> Result<VaultRekeyOutcome, VaultRekeyError> {
        if old.id() == next.id() {
            return Err(VaultRekeyError::SameKey);
        }
        let store = Self::connect(config)
            .await
            .map_err(|_| VaultRekeyError::SchemaUnavailable)?;
        let result = store.rekey(old, next).await;
        // 不能把已确认的 COMMIT 改报为未应用。外层进程不会复用该连接池。
        let _ = store.close().await;
        result
    }

    async fn rekey(
        &self,
        old: &VaultKey,
        next: &VaultKey,
    ) -> Result<VaultRekeyOutcome, VaultRekeyError> {
        let transaction = peri_time::timeout(REKEY_BUDGET, async {
            let mut tx = begin_exclusive(self)
                .await
                .map_err(|_| VaultRekeyError::SchemaUnavailable)?;
            require_current_schema(&mut tx)
                .await
                .map_err(|_| VaultRekeyError::SchemaUnavailable)?;
            let ids = key_ids(&mut tx)
                .await
                .map_err(|_| VaultRekeyError::Unapplied)?;
            if !all_match(&ids, old) {
                return Err(VaultRekeyError::KeyMismatch);
            }
            if ids.is_empty() {
                tx.rollback()
                    .await
                    .map_err(|_| VaultRekeyError::Unapplied)?;
                return Ok(None);
            }
            rekey_credentials(&mut tx, old, next)
                .await
                .map_err(|_| VaultRekeyError::Unapplied)?;
            rekey_mounts(&mut tx, old, next)
                .await
                .map_err(|_| VaultRekeyError::Unapplied)?;
            let ids = key_ids(&mut tx)
                .await
                .map_err(|_| VaultRekeyError::Unapplied)?;
            if ids.is_empty() || !all_match(&ids, next) {
                return Err(VaultRekeyError::Unapplied);
            }
            Ok(Some(tx))
        })
        .await
        .map_err(|_| VaultRekeyError::Unapplied)??;

        let Some(tx) = transaction else {
            return Ok(VaultRekeyOutcome::NoCiphertext);
        };
        match peri_time::timeout(REQUEST_BUDGET, tx.commit()).await {
            Ok(Ok(())) => Ok(VaultRekeyOutcome::Applied),
            // 包括连接丢失：只取新事务在同一把锁下对账，不重封或重放 COMMIT。
            _ => self
                .reconcile_vault_rekey(old, next)
                .await
                .map(|()| VaultRekeyOutcome::Applied),
        }
    }

    async fn reconcile_vault_rekey(
        &self,
        old: &VaultKey,
        next: &VaultKey,
    ) -> Result<(), VaultRekeyError> {
        let ids = peri_time::timeout(REQUEST_BUDGET, async {
            let mut tx = begin_exclusive(self).await?;
            let ids = key_ids(&mut tx).await?;
            tx.rollback().await.map_err(db_error)?;
            Ok::<_, VaultError>(ids)
        })
        .await
        .map_err(|_| VaultRekeyError::CommitUnknown)?
        .map_err(|_| VaultRekeyError::CommitUnknown)?;
        resolved_rekey(&ids, old, next)
    }
}

fn resolved_rekey(
    ids: &[Option<String>],
    old: &VaultKey,
    next: &VaultKey,
) -> Result<(), VaultRekeyError> {
    if !ids.is_empty() && all_match(ids, next) {
        Ok(())
    } else if !ids.is_empty() && all_match(ids, old) {
        Err(VaultRekeyError::Unapplied)
    } else {
        Err(VaultRekeyError::CommitUnknown)
    }
}

async fn begin_exclusive(store: &SwarmStateStore) -> Result<Transaction<'_, Postgres>, VaultError> {
    let mut tx = store
        .pool()
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
        .await
        .map_err(db_error)?;
    sqlx::query(LOCK_SCHEMA_SQL)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
    Ok(tx)
}

async fn key_ids(tx: &mut Tx<'_>) -> Result<Vec<Option<String>>, VaultError> {
    sqlx::query_scalar(
        "SELECT key_id FROM swarm_vault_credentials WHERE ciphertext IS NOT NULL
         UNION SELECT key_id FROM swarm_session_vault_mounts WHERE ciphertext IS NOT NULL",
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(db_error)
}

fn all_match(ids: &[Option<String>], key: &VaultKey) -> bool {
    ids_match(ids, key.id())
}

fn ids_match(ids: &[Option<String>], key_id: &str) -> bool {
    ids.iter().all(|id| id.as_deref() == Some(key_id))
}

/// 在获得共享维护锁与写配额锁之后单独发查询，看到前一个 seal 写入的提交。
pub(super) async fn require_write_key(tx: &mut Tx<'_>, key_id: &str) -> Result<(), VaultError> {
    let ids = key_ids(tx).await.map_err(|_| VaultError::KeyUnavailable)?;
    if !ids_match(&ids, key_id) {
        return Err(VaultError::KeyUnavailable);
    }
    Ok(())
}

async fn rekey_credentials(
    tx: &mut Tx<'_>,
    old: &VaultKey,
    next: &VaultKey,
) -> Result<(), VaultError> {
    let mut cursor: Option<String> = None;
    loop {
        let rows = sqlx::query(concat!(
            "SELECT ",
            credential_columns!(),
            ", secret_revision, crypto_version, key_id, nonce, ciphertext
             FROM swarm_vault_credentials
             WHERE ($1::text IS NULL OR id > $1) AND ciphertext IS NOT NULL
             ORDER BY id LIMIT $2 FOR UPDATE",
        ))
        .bind(cursor.as_deref())
        .bind(BATCH)
        .fetch_all(&mut **tx)
        .await
        .map_err(db_error)?;
        if rows.is_empty() {
            return Ok(());
        }
        for row in rows {
            let row = decode_sealed_credential(&row)?;
            let secret = old.open_credential(&row)?;
            let rotated = next.seal_credential(row.descriptor, &secret)?;
            let id = rotated.descriptor.public.id;
            let updated = sqlx::query(
                "UPDATE swarm_vault_credentials SET key_id = $2, nonce = $3,
                    ciphertext = $4 WHERE id = $1",
            )
            .bind(&id)
            .bind(rotated.sealed.key_id)
            .bind(rotated.sealed.nonce)
            .bind(rotated.sealed.ciphertext)
            .execute(&mut **tx)
            .await
            .map_err(db_error)?
            .rows_affected();
            if updated != 1 {
                return Err(VaultError::CredentialUnavailable);
            }
            cursor = Some(id);
        }
    }
}

async fn rekey_mounts(tx: &mut Tx<'_>, old: &VaultKey, next: &VaultKey) -> Result<(), VaultError> {
    let mut cursor: Option<String> = None;
    loop {
        let rows = sqlx::query(
            "SELECT m.logical_id, m.generation, m.vault_ids, m.allowed_domains,
                    m.crypto_version, m.key_id, m.nonce, m.ciphertext, s.root_session_id,
                    s.environment_json::jsonb ->> 'id' AS environment_id,
                    s.environment_json::jsonb ->> 'type' AS environment_kind,
                    b.logical_id AS binding_owner, b.sandbox_id, b.workspace_path
             FROM swarm_session_vault_mounts m
             LEFT JOIN swarm_sessions s ON s.logical_id = m.logical_id
             LEFT JOIN swarm_bindings b ON b.logical_env_id = (s.environment_json::jsonb ->> 'id')
             WHERE ($1::text IS NULL OR m.logical_id COLLATE \"C\" > $1) AND m.ciphertext IS NOT NULL
             ORDER BY m.logical_id COLLATE \"C\" LIMIT $2 FOR UPDATE OF m",
        ).bind(cursor.as_deref()).bind(BATCH).fetch_all(&mut **tx).await.map_err(db_error)?;
        if rows.is_empty() {
            return Ok(());
        }
        for row in rows {
            let mount = decode_sealed(&row)?;
            let root: Option<String> = row.try_get("root_session_id").map_err(db_error)?;
            let env: Option<String> = row.try_get("environment_id").map_err(db_error)?;
            let kind: Option<&str> = row.try_get("environment_kind").map_err(db_error)?;
            let owner: Option<&str> = row.try_get("binding_owner").map_err(db_error)?;
            let sandbox: Option<String> = row.try_get("sandbox_id").map_err(db_error)?;
            let workspace: Option<String> = row.try_get("workspace_path").map_err(db_error)?;
            let (
                Some(root_session_id),
                Some(logical_env_id),
                Some(sandbox_id),
                Some(workspace_path),
            ) = (root, env, sandbox, workspace)
            else {
                return Err(VaultError::SnapshotUnavailable);
            };
            let identity = MountIdentity {
                root_session_id,
                logical_env_id,
                sandbox_id,
                workspace_path,
            };
            if kind != Some("openai_hosted")
                || owner != Some(mount.mount.logical_id.as_str())
                || !identity.logical_env_id.starts_with("env_vlt_")
            {
                return Err(VaultError::SnapshotUnavailable);
            }
            let manifest = old.open_mount(&mount, &identity)?;
            let rotated = next.seal_mount(mount.mount, &identity, manifest)?;
            let sealed = rotated.sealed.ok_or(VaultError::SnapshotUnavailable)?;
            let updated = sqlx::query(
                "UPDATE swarm_session_vault_mounts SET key_id = $2, nonce = $3,
                    ciphertext = $4 WHERE logical_id = $1",
            )
            .bind(&rotated.mount.logical_id)
            .bind(sealed.key_id)
            .bind(sealed.nonce)
            .bind(sealed.ciphertext)
            .execute(&mut **tx)
            .await
            .map_err(db_error)?
            .rows_affected();
            if updated != 1 {
                return Err(VaultError::SnapshotUnavailable);
            }
            cursor = Some(rotated.mount.logical_id);
        }
    }
}

#[cfg(test)]
#[path = "vault_rekey_test.rs"]
mod tests;
