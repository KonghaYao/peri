//! Vault 的 PostgreSQL 端口；公开查询和密文恢复用不同列集。

use std::collections::BTreeMap;

use async_trait::async_trait;
use sqlx::postgres::PgRow;
use sqlx::types::Json;
use sqlx::{Postgres, Row, Transaction};

use super::budget::REQUEST_BUDGET;
use super::schema::LOCK_VAULTS_SHARED_SQL;
use super::vault_mounts;
use super::SwarmStateStore;
use crate::domain::{ItemOrder, SessionState};
use crate::store::vaults::{
    validate_credential, validate_rotation, validate_vault, validate_vault_patch, VaultStore,
};
use crate::store::{InputPut, SwarmBindingRow, SwarmInputRow, SwarmSessionPatch, SwarmSessionRow};
use crate::vaults::crypto::Sealed;
use crate::vaults::limits::{MAX_CREDENTIALS, MAX_CREDENTIALS_PER_VAULT, MAX_VAULTS};
use crate::vaults::model::{
    CredentialAuth, CredentialDescriptor, CredentialObject, Metadata, Mount, MountIdentity,
    Networking, SealedCredential, SealedMount, Vault, VaultCredential, VaultObject, VaultPatch,
    VaultWindow, ENVIRONMENT_VARIABLE,
};
use crate::vaults::snapshot::{MountWrite, RunAdmission};
use crate::vaults::{validation, VaultError};

pub(super) type Tx<'a> = Transaction<'a, Postgres>;

macro_rules! credential_columns {
    () => { "id, vault_id, created_at, updated_at, name, metadata, auth_type, secret_name, networking_type, allowed_hosts" };
}
pub(super) use credential_columns;

const SELECT_VAULT_SQL: &str =
    "SELECT id, created_at, name, metadata FROM swarm_vaults WHERE id = $1";
const SELECT_CREDENTIAL_SQL: &str = concat!(
    "SELECT ",
    credential_columns!(),
    " FROM swarm_vault_credentials WHERE vault_id = $1 AND id = $2",
);
const DESCRIPTOR_SQL: &str = concat!(
    "SELECT ",
    credential_columns!(),
    ", secret_revision FROM swarm_vault_credentials WHERE vault_id = $1 AND id = $2",
);
const LOCK_CREDENTIAL_SQL: &str = concat!(
    "SELECT ",
    credential_columns!(),
    ", secret_revision FROM swarm_vault_credentials WHERE vault_id = $1 AND id = $2 FOR UPDATE",
);
const SEALED_CREDENTIAL_SQL: &str = concat!(
    "SELECT ",
    credential_columns!(),
    ", secret_revision, crypto_version, key_id, nonce, ciphertext
     FROM swarm_vault_credentials WHERE vault_id = $1 AND id = $2",
);

const LIST_VAULTS_SQL: &str = "SELECT id, created_at, name, metadata FROM swarm_vaults
     WHERE $1 AND metadata @> $2 AND ($3 = '' OR CASE WHEN $4 THEN id > $3 ELSE id < $3 END)
     ORDER BY CASE WHEN $4 THEN id END ASC, CASE WHEN NOT $4 THEN id END DESC LIMIT $5";
const LIST_CREDENTIALS_SQL: &str = concat!(
    "SELECT ", credential_columns!(), " FROM swarm_vault_credentials
     WHERE vault_id = $6 AND $1 AND metadata @> $2 AND ($3 = '' OR CASE WHEN $4 THEN id > $3 ELSE id < $3 END)
     ORDER BY CASE WHEN $4 THEN id END ASC, CASE WHEN NOT $4 THEN id END DESC LIMIT $5",
);

const LOCK_QUOTA_SQL: &str = "SELECT pg_catalog.pg_advisory_xact_lock(1346720331,
    pg_catalog.hashtext(pg_catalog.current_schema()))";

impl SwarmStateStore {
    pub(super) async fn begin_vaults(&self, increase_quota: bool) -> Result<Tx<'_>, VaultError> {
        // 写时校验必须在等待配额锁后取得新快照，不继承数据库的默认隔离级别。
        let mut tx = self
            .pool()
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await
            .map_err(db_error)?;
        sqlx::query(LOCK_VAULTS_SHARED_SQL)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        if increase_quota {
            sqlx::query(LOCK_QUOTA_SQL)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
        }
        Ok(tx)
    }
}

pub(super) async fn commit(tx: Tx<'_>) -> Result<(), VaultError> {
    peri_time::timeout(REQUEST_BUDGET, tx.commit())
        .await
        .map_err(|_| VaultError::Unavailable)?
        .map_err(db_error)
}

/// 驱动的异常详情可能带有绑定参数，不能成为 Vault 错误链。
pub(super) fn db_error(error: sqlx::Error) -> VaultError {
    if error
        .as_database_error()
        .is_some_and(|error| error.is_unique_violation())
    {
        VaultError::Conflict
    } else {
        VaultError::Unavailable
    }
}

pub(super) async fn lock_vault(
    tx: &mut Tx<'_>,
    id: &str,
    exclusive: bool,
) -> Result<(), VaultError> {
    let sql = if exclusive {
        "SELECT 1 FROM swarm_vaults WHERE id = $1 FOR UPDATE"
    } else {
        "SELECT 1 FROM swarm_vaults WHERE id = $1 FOR KEY SHARE"
    };
    sqlx::query(sql)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)?
        .ok_or(VaultError::UnknownVault)?;
    Ok(())
}

#[async_trait]
impl VaultStore for SwarmStateStore {
    async fn create_vault(&self, row: Vault) -> Result<Vault, VaultError> {
        validate_vault(&row)?;
        let mut tx = self.begin_vaults(true).await?;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM swarm_vaults")
            .fetch_one(&mut *tx)
            .await
            .map_err(db_error)?;
        if count >= MAX_VAULTS as i64 {
            return Err(VaultError::Quota);
        }
        let row = sqlx::query(
            "INSERT INTO swarm_vaults (id, created_at, name, metadata)
                VALUES ($1, $2, $3, $4) RETURNING id, created_at, name, metadata",
        )
        .bind(&row.id)
        .bind(row.created_at)
        .bind(&row.name)
        .bind(Json(&row.metadata))
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;
        let public = decode_vault(&row)?;
        commit(tx).await?;
        Ok(public)
    }

    async fn get_vault(&self, id: &str) -> Result<Vault, VaultError> {
        let row = sqlx::query(SELECT_VAULT_SQL)
            .bind(id)
            .fetch_optional(self.pool())
            .await
            .map_err(db_error)?
            .ok_or(VaultError::UnknownVault)?;
        decode_vault(&row)
    }

    async fn list_vaults(&self, window: &VaultWindow) -> Result<Vec<Vault>, VaultError> {
        window_query(LIST_VAULTS_SQL, window)
            .fetch_all(self.pool())
            .await
            .map_err(db_error)?
            .iter()
            .map(decode_vault)
            .collect()
    }

    async fn update_vault(&self, id: &str, patch: VaultPatch) -> Result<Vault, VaultError> {
        validate_vault_patch(
            patch.name.as_ref().and_then(Option::as_ref),
            patch.metadata.as_ref(),
        )?;
        if patch.name.is_none() && patch.metadata.is_none() {
            return self.get_vault(id).await;
        }
        let mut tx = self.begin_vaults(false).await?;
        let row = sqlx::query("UPDATE swarm_vaults SET name = CASE WHEN $2 THEN $3 ELSE name END,
                metadata = COALESCE($4, metadata) WHERE id = $1 RETURNING id, created_at, name, metadata")
            .bind(id).bind(patch.name.is_some()).bind(patch.name.flatten()).bind(patch.metadata.map(Json))
            .fetch_optional(&mut *tx).await.map_err(db_error)?.ok_or(VaultError::UnknownVault)?;
        let public = decode_vault(&row)?;
        commit(tx).await?;
        Ok(public)
    }

    async fn delete_vault(&self, id: &str) -> Result<(), VaultError> {
        let mut tx = self.begin_vaults(false).await?;
        let count = sqlx::query("DELETE FROM swarm_vaults WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?
            .rows_affected();
        if count != 1 {
            return Err(VaultError::UnknownVault);
        }
        commit(tx).await
    }

    async fn create_credential(
        &self,
        row: SealedCredential,
    ) -> Result<VaultCredential, VaultError> {
        validate_credential(&row)?;
        let public = &row.descriptor.public;
        let mut tx = self.begin_vaults(true).await?;
        super::vault_rekey::require_write_key(&mut tx, &row.sealed.key_id).await?;
        lock_vault(&mut tx, &public.vault_id, false).await?;
        let (total, per_vault): (i64, i64) = sqlx::query_as(
            "SELECT count(*), count(*) FILTER (WHERE vault_id = $1) FROM swarm_vault_credentials",
        )
        .bind(&public.vault_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;
        if total >= MAX_CREDENTIALS as i64 || per_vault >= MAX_CREDENTIALS_PER_VAULT as i64 {
            return Err(VaultError::Quota);
        }
        let (secret_name, network) = public.auth.environment();
        let (networking_type, allowed_hosts) = network.columns();
        let row = sqlx::query(concat!(
            "INSERT INTO swarm_vault_credentials (id, vault_id, created_at, updated_at, name, metadata,
              auth_type, secret_name, networking_type, allowed_hosts, secret_revision, crypto_version, key_id, nonce, ciphertext)
             VALUES ($1, $2, $3, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
             RETURNING ", credential_columns!(),
        )).bind(&public.id).bind(&public.vault_id).bind(public.created_at).bind(&public.name)
            .bind(Json(&public.metadata)).bind(ENVIRONMENT_VARIABLE).bind(secret_name).bind(networking_type)
            .bind(allowed_hosts).bind(row.descriptor.secret_revision).bind(row.sealed.version)
            .bind(row.sealed.key_id).bind(row.sealed.nonce).bind(row.sealed.ciphertext)
            .fetch_one(&mut *tx).await.map_err(db_error)?;
        let public = decode_credential(&row)?;
        commit(tx).await?;
        Ok(public)
    }

    async fn get_credential(
        &self,
        vault_id: &str,
        id: &str,
    ) -> Result<VaultCredential, VaultError> {
        decode_credential(
            &self
                .credential_row(SELECT_CREDENTIAL_SQL, vault_id, id)
                .await?,
        )
    }

    async fn list_credentials(
        &self,
        vault_id: &str,
        window: &VaultWindow,
    ) -> Result<Vec<VaultCredential>, VaultError> {
        let mut tx = self.begin_vaults(false).await?;
        lock_vault(&mut tx, vault_id, false).await?;
        let rows = window_query(LIST_CREDENTIALS_SQL, window)
            .bind(vault_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(db_error)?;
        let public = rows
            .iter()
            .map(decode_credential)
            .collect::<Result<_, _>>()?;
        commit(tx).await?;
        Ok(public)
    }

    async fn credential_descriptor(
        &self,
        vault_id: &str,
        id: &str,
    ) -> Result<CredentialDescriptor, VaultError> {
        decode_descriptor(&self.credential_row(DESCRIPTOR_SQL, vault_id, id).await?)
    }

    async fn sealed_credential(
        &self,
        vault_id: &str,
        id: &str,
    ) -> Result<SealedCredential, VaultError> {
        decode_sealed_credential(
            &self
                .credential_row(SEALED_CREDENTIAL_SQL, vault_id, id)
                .await?,
        )
    }

    async fn update_credential(
        &self,
        vault_id: &str,
        id: &str,
        metadata: Option<Metadata>,
        rotation: Option<SealedCredential>,
        now: i64,
    ) -> Result<VaultCredential, VaultError> {
        validate_vault_patch(None, metadata.as_ref())?;
        if metadata.is_none() && rotation.is_none() {
            return self.get_credential(vault_id, id).await;
        }
        let mut tx = self.begin_vaults(rotation.is_some()).await?;
        if let Some(next) = &rotation {
            super::vault_rekey::require_write_key(&mut tx, &next.sealed.key_id).await?;
        }
        lock_vault(&mut tx, vault_id, false).await?;
        let row = if let Some(next) = rotation {
            rotate_credential(&mut tx, vault_id, id, metadata, next, now).await?
        } else {
            sqlx::query(concat!(
                "UPDATE swarm_vault_credentials SET metadata = $3, updated_at = GREATEST(updated_at, $4)
                 WHERE vault_id = $1 AND id = $2 RETURNING ", credential_columns!(),
            )).bind(vault_id).bind(id).bind(metadata.map(Json)).bind(now)
                .fetch_optional(&mut *tx).await.map_err(db_error)?.ok_or(VaultError::UnknownCredential)?
        };
        let public = decode_credential(&row)?;
        commit(tx).await?;
        Ok(public)
    }

    async fn delete_credential(&self, vault_id: &str, id: &str) -> Result<(), VaultError> {
        let mut tx = self.begin_vaults(false).await?;
        lock_vault(&mut tx, vault_id, false).await?;
        let count =
            sqlx::query("DELETE FROM swarm_vault_credentials WHERE vault_id = $1 AND id = $2")
                .bind(vault_id)
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?
                .rows_affected();
        if count != 1 {
            return Err(VaultError::UnknownCredential);
        }
        commit(tx).await
    }

    async fn get_mount(&self, logical_id: &str) -> Result<Option<Mount>, VaultError> {
        vault_mounts::get(self, logical_id).await
    }

    async fn get_mounts(
        &self,
        logical_ids: &[&str],
    ) -> Result<BTreeMap<String, Vec<String>>, VaultError> {
        vault_mounts::get_public(self, logical_ids).await
    }

    async fn mount_credentials(
        &self,
        vault_ids: &[String],
    ) -> Result<Vec<CredentialDescriptor>, VaultError> {
        vault_mounts::preflight(self, vault_ids).await
    }

    async fn create_mounted_session(
        &self,
        row: SwarmSessionRow,
        binding: SwarmBindingRow,
        write: MountWrite,
    ) -> Result<(), VaultError> {
        vault_mounts::create_session(self, row, binding, write).await
    }

    async fn reconcile_mount_create(
        &self,
        logical_id: &str,
        closed: Option<&MountIdentity>,
    ) -> Result<Option<(SwarmSessionRow, Option<Mount>)>, VaultError> {
        vault_mounts::reconcile_create(self, logical_id, closed).await
    }

    async fn delete_mounted_session(&self, row: &SwarmSessionRow) -> Result<(), VaultError> {
        self.delete_session(&row.logical_id, Some(row))
            .await
            .map_err(|_| VaultError::Unavailable)
    }

    async fn patch_mounted_session(
        &self,
        patch: SwarmSessionPatch,
        write: MountWrite,
    ) -> Result<(), VaultError> {
        vault_mounts::patch_session(self, patch, write).await
    }

    async fn authorize_run(&self, permit: &RunAdmission) -> Result<(), VaultError> {
        vault_mounts::authorize_run(self, permit).await
    }

    async fn claim_vault_run(
        &self,
        permit: &RunAdmission,
        from: SessionState,
    ) -> Result<(), VaultError> {
        vault_mounts::claim_run(self, permit, from).await
    }

    async fn transition_vault_state(
        &self,
        row: &SwarmSessionRow,
        from: &[SessionState],
        to: SessionState,
    ) -> Result<bool, VaultError> {
        vault_mounts::transition_state(self, row, from, to).await
    }

    async fn admit_mounted_input(
        &self,
        row: SwarmInputRow,
        permit: &RunAdmission,
    ) -> Result<InputPut, VaultError> {
        vault_mounts::admit_input(self, row, permit).await
    }

    async fn sealed_mount(
        &self,
        logical_id: &str,
        identity: &MountIdentity,
    ) -> Result<Option<SealedMount>, VaultError> {
        vault_mounts::sealed(self, logical_id, identity).await
    }

    async fn put_mount(
        &self,
        row: SealedMount,
        identity: &MountIdentity,
        expected_generation: Option<i64>,
    ) -> Result<(), VaultError> {
        vault_mounts::put(self, row, identity, expected_generation).await
    }
}

impl SwarmStateStore {
    async fn credential_row(
        &self,
        sql: &'static str,
        vault_id: &str,
        id: &str,
    ) -> Result<PgRow, VaultError> {
        let mut tx = self.begin_vaults(false).await?;
        lock_vault(&mut tx, vault_id, false).await?;
        let row = sqlx::query(sql)
            .bind(vault_id)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_error)?
            .ok_or(VaultError::UnknownCredential)?;
        commit(tx).await?;
        Ok(row)
    }
}

async fn rotate_credential(
    tx: &mut Tx<'_>,
    vault_id: &str,
    id: &str,
    metadata: Option<Metadata>,
    next: SealedCredential,
    now: i64,
) -> Result<PgRow, VaultError> {
    let row = sqlx::query(LOCK_CREDENTIAL_SQL)
        .bind(vault_id)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)?
        .ok_or(VaultError::UnknownCredential)?;
    validate_rotation(&decode_descriptor(&row)?, &next)?;
    sqlx::query(concat!(
        "UPDATE swarm_vault_credentials SET metadata = COALESCE($3, metadata),
         updated_at = GREATEST(updated_at, $4), secret_revision = $5, crypto_version = $6, key_id = $7,
         nonce = $8, ciphertext = $9 WHERE vault_id = $1 AND id = $2 RETURNING ", credential_columns!(),
    )).bind(vault_id).bind(id).bind(metadata.map(Json)).bind(now).bind(next.descriptor.secret_revision)
        .bind(next.sealed.version).bind(next.sealed.key_id).bind(next.sealed.nonce).bind(next.sealed.ciphertext)
        .fetch_one(&mut **tx).await.map_err(db_error)
}

fn window_query<'a>(
    sql: &'static str,
    window: &'a VaultWindow,
) -> sqlx::query::Query<'a, Postgres, sqlx::postgres::PgArguments> {
    sqlx::query(sql)
        .bind(window.include_active)
        .bind(Json(&window.metadata))
        .bind(window.after.as_deref().unwrap_or_default())
        .bind(matches!(window.order, ItemOrder::Asc))
        .bind(i64::from(window.fetch_limit()))
}

fn decode_vault(row: &PgRow) -> Result<Vault, VaultError> {
    Ok(Vault {
        id: row.try_get("id").map_err(db_error)?,
        object: VaultObject::Vault,
        created_at: row.try_get("created_at").map_err(db_error)?,
        name: row.try_get("name").map_err(db_error)?,
        metadata: row
            .try_get::<Json<Metadata>, _>("metadata")
            .map_err(db_error)?
            .0,
    })
}

fn decode_credential(row: &PgRow) -> Result<VaultCredential, VaultError> {
    let auth_type: &str = row.try_get("auth_type").map_err(db_error)?;
    let allowed_hosts: Vec<String> = row.try_get("allowed_hosts").map_err(db_error)?;
    let networking = match row
        .try_get::<&str, _>("networking_type")
        .map_err(db_error)?
    {
        "limited" => Networking::Limited { allowed_hosts },
        "unrestricted" if allowed_hosts.is_empty() => Networking::Unrestricted,
        _ => return Err(VaultError::CredentialUnavailable),
    };
    let secret_name: String = row.try_get("secret_name").map_err(db_error)?;
    if auth_type != ENVIRONMENT_VARIABLE
        || validation::secret_name(&secret_name).is_err()
        || validation::networking(networking.clone()).as_ref() != Ok(&networking)
    {
        return Err(VaultError::CredentialUnavailable);
    }
    Ok(VaultCredential {
        id: row.try_get("id").map_err(db_error)?,
        object: CredentialObject::Credential,
        vault_id: row.try_get("vault_id").map_err(db_error)?,
        created_at: row.try_get("created_at").map_err(db_error)?,
        updated_at: row.try_get("updated_at").map_err(db_error)?,
        name: row.try_get("name").map_err(db_error)?,
        metadata: row
            .try_get::<Json<Metadata>, _>("metadata")
            .map_err(db_error)?
            .0,
        auth: CredentialAuth::EnvironmentVariable {
            secret_name,
            networking,
        },
    })
}

pub(super) fn decode_descriptor(row: &PgRow) -> Result<CredentialDescriptor, VaultError> {
    Ok(CredentialDescriptor {
        public: decode_credential(row)?,
        secret_revision: row.try_get("secret_revision").map_err(db_error)?,
    })
}

pub(super) fn decode_sealed_credential(row: &PgRow) -> Result<SealedCredential, VaultError> {
    Ok(SealedCredential {
        descriptor: decode_descriptor(row)?,
        sealed: Sealed {
            version: row.try_get("crypto_version").map_err(db_error)?,
            key_id: row.try_get("key_id").map_err(db_error)?,
            nonce: row.try_get("nonce").map_err(db_error)?,
            ciphertext: row.try_get("ciphertext").map_err(db_error)?,
        },
    })
}
