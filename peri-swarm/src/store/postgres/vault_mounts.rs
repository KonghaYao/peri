use std::collections::BTreeMap;

use sqlx::postgres::PgRow;
use sqlx::Row;

use super::budget::REQUEST_BUDGET;
use super::codec::{
    bind_binding, bind_input, bind_session, decode_input, decode_session, patch_session_params,
};
use super::sql::{
    INSERT_BINDING_SQL, INSERT_INPUT_SQL, INSERT_SESSION_SQL, PATCH_SESSION_SQL, SELECT_INPUT_SQL,
    SELECT_SESSION_SQL,
};
use super::vaults::{
    commit, credential_columns, db_error, decode_descriptor, decode_sealed_credential, lock_vault,
    Tx,
};
use super::SwarmStateStore;
use crate::domain::SessionState;
use crate::store::vaults::{mount_identity_matches, validate_mount_write, validate_mounted_create};
use crate::store::{InputPut, SwarmBindingRow, SwarmInputRow, SwarmSessionPatch, SwarmSessionRow};
use crate::vaults::crypto::Sealed;
use crate::vaults::limits::MAX_NONEMPTY_MOUNTS;
use crate::vaults::model::{CredentialDescriptor, Mount, MountIdentity, SealedMount};
use crate::vaults::snapshot::{MountWrite, RunAdmission};
use crate::vaults::{validation, VaultError};

const MOUNT_SQL: &str = "SELECT logical_id, generation, vault_ids, allowed_domains
    FROM swarm_session_vault_mounts WHERE logical_id = $1";
const LOCK_MOUNT_SQL: &str = "SELECT logical_id, generation, vault_ids, allowed_domains
    FROM swarm_session_vault_mounts WHERE logical_id = $1 FOR UPDATE";
const SEALED_MOUNT_SQL: &str = "SELECT logical_id, generation, vault_ids, allowed_domains,
    crypto_version, key_id, nonce, ciphertext FROM swarm_session_vault_mounts WHERE logical_id = $1";

pub(super) async fn get(store: &SwarmStateStore, id: &str) -> Result<Option<Mount>, VaultError> {
    sqlx::query(MOUNT_SQL)
        .bind(id)
        .fetch_optional(store.pool())
        .await
        .map_err(db_error)?
        .as_ref()
        .map(decode)
        .transpose()
}

pub(super) async fn get_public(
    store: &SwarmStateStore,
    ids: &[&str],
) -> Result<BTreeMap<String, Vec<String>>, VaultError> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows: Vec<(String, Vec<String>)> = peri_time::timeout(
        REQUEST_BUDGET,
        sqlx::query_as("SELECT logical_id, vault_ids FROM swarm_session_vault_mounts WHERE logical_id = ANY($1)")
            .bind(ids)
            .fetch_all(store.pool()),
    ).await.map_err(|_| VaultError::Unavailable)?.map_err(db_error)?;
    // An invalid mount must not block non-secret history or expose a bad ID.
    Ok(rows
        .into_iter()
        .filter_map(|(id, vaults)| {
            validation::mount_vault_ids(vaults)
                .ok()
                .map(|vaults| (id, vaults))
        })
        .collect())
}

pub(super) async fn preflight(
    store: &SwarmStateStore,
    ids: &[String],
) -> Result<Vec<CredentialDescriptor>, VaultError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut tx = store.begin_vaults(false).await?;
    for id in ids {
        lock_vault(&mut tx, id, false).await?;
    }
    let rows = sqlx::query(concat!(
        "SELECT ",
        credential_columns!(),
        ", secret_revision FROM swarm_vault_credentials
         WHERE vault_id = ANY($1) ORDER BY vault_id, id",
    ))
    .bind(ids)
    .fetch_all(&mut *tx)
    .await
    .map_err(db_error)?;
    rows.iter().map(decode_descriptor).collect()
}

pub(super) async fn sealed(
    store: &SwarmStateStore,
    id: &str,
    identity: &MountIdentity,
) -> Result<Option<SealedMount>, VaultError> {
    let mut tx = store.begin_vaults(false).await?;
    let found = sqlx::query(MOUNT_SQL)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?;
    if found.is_none() {
        return Ok(None);
    }
    lock_identity(&mut tx, id, identity).await?;
    let row = sqlx::query(SEALED_MOUNT_SQL)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?
        .as_ref()
        .map(decode_sealed)
        .transpose()?;
    commit(tx).await?;
    Ok(row)
}

pub(super) async fn create_session(
    store: &SwarmStateStore,
    session: SwarmSessionRow,
    binding: SwarmBindingRow,
    candidate: MountWrite,
) -> Result<(), VaultError> {
    validate_mounted_create(&session, &binding, &candidate)?;
    // 即使是空挂载也经过此锁；对账必须等同一锁释放后再取新快照。
    let tx = peri_time::timeout(REQUEST_BUDGET, async {
        let mut tx = store.begin_vaults(true).await?;
        let row = seal_candidate(&mut tx, candidate, None).await?;
        bind_binding(sqlx::query(INSERT_BINDING_SQL), &binding)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        bind_session(sqlx::query(INSERT_SESSION_SQL), &session)
            .map_err(|_| VaultError::Unavailable)?
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        write(&mut tx, row, None).await?;
        Ok(tx)
    })
    .await
    .map_err(|_| VaultError::Unavailable)??;
    commit_mount(tx).await
}

pub(super) async fn reconcile_create(
    store: &SwarmStateStore,
    id: &str,
    closed: Option<&MountIdentity>,
) -> Result<Option<(SwarmSessionRow, Option<Mount>)>, VaultError> {
    let (tx, row) = peri_time::timeout(REQUEST_BUDGET, async {
        let mut tx = store.begin_vaults(true).await?;
        if let Some(closed) = closed {
            sqlx::query(
                "UPDATE swarm_sessions SET state = 'stopped' WHERE logical_id = $1
                 AND root_session_id = $2 AND environment_json::jsonb ->> 'type' = 'openai_hosted'
                 AND environment_json::jsonb ->> 'id' = $3",
            )
            .bind(id)
            .bind(&closed.root_session_id)
            .bind(&closed.logical_env_id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        }
        // 会话、绑定和挂载同事务插入；即使其余记录不完整，也不得当作没有会话。
        let row = sqlx::query(SELECT_SESSION_SQL)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_error)?;
        let Some(row) = row
            .as_ref()
            .map(decode_session)
            .transpose()
            .map_err(|_| VaultError::Unavailable)?
        else {
            return Ok((tx, None));
        };
        let mount = sqlx::query(MOUNT_SQL)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_error)?;
        let mount = mount.as_ref().map(decode).transpose()?;
        Ok((tx, Some((row, mount))))
    })
    .await
    .map_err(|_| VaultError::Unavailable)??;
    commit(tx).await?;
    Ok(row)
}

pub(super) async fn patch_session(
    store: &SwarmStateStore,
    patch: SwarmSessionPatch,
    candidate: MountWrite,
) -> Result<(), VaultError> {
    if patch.logical_id != candidate.mount.logical_id
        || patch
            .mcp_tools
            .as_ref()
            .is_some_and(|tools| !tools.is_empty())
    {
        return Err(VaultError::SnapshotUnavailable);
    }
    let tx = peri_time::timeout(REQUEST_BUDGET, async {
        let mut tx = store
            .begin_vaults(!candidate.mount.vault_ids.is_empty())
            .await?;
        if lock_identity(&mut tx, &patch.logical_id, &candidate.identity).await?
            != SessionState::VaultMutating
        {
            return Err(VaultError::SnapshotUnavailable);
        }
        let current = lock_mount(&mut tx, &patch.logical_id).await?;
        let expected = candidate.expected_generation;
        let row = seal_candidate(&mut tx, candidate, Some(&current)).await?;
        let query = patch_session_params(&patch)
            .map_err(|_| VaultError::Unavailable)?
            .bind(sqlx::query(PATCH_SESSION_SQL));
        if query
            .execute(&mut *tx)
            .await
            .map_err(db_error)?
            .rows_affected()
            != 1
        {
            return Err(VaultError::UnknownSession);
        }
        write(&mut tx, row, expected).await?;
        Ok(tx)
    })
    .await
    .map_err(|_| VaultError::Unavailable)??;
    commit_mount(tx).await
}

async fn commit_mount(tx: Tx<'_>) -> Result<(), VaultError> {
    match peri_time::timeout(REQUEST_BUDGET, tx.commit()).await {
        Ok(Ok(())) => Ok(()),
        _ => Err(VaultError::CommitUnknown),
    }
}

async fn seal_candidate(
    tx: &mut Tx<'_>,
    candidate: MountWrite,
    current: Option<&Mount>,
) -> Result<SealedMount, VaultError> {
    candidate.validate(current)?;
    if !candidate.mount.vault_ids.is_empty() {
        super::vault_rekey::require_write_key(tx, candidate.key_id()?).await?;
        if current.is_none_or(|mount| mount.vault_ids.is_empty()) {
            check_quota(tx).await?;
        }
    }
    for id in &candidate.mount.vault_ids {
        lock_vault(tx, id, false).await?;
    }
    lock_pinned(tx, &candidate.mount, &candidate.retained_ids).await?;
    // 加密写都持有配额锁，新增与轮换不会越过这一快照。锁住实际行阻止 DELETE。
    let rows = sqlx::query(concat!(
        "SELECT ",
        credential_columns!(),
        ", secret_revision, crypto_version, key_id, nonce, ciphertext
         FROM swarm_vault_credentials WHERE vault_id = ANY($1) ORDER BY vault_id, id FOR SHARE",
    ))
    .bind(&candidate.added_vaults)
    .fetch_all(&mut **tx)
    .await
    .map_err(db_error)?;
    let rows = rows
        .iter()
        .map(decode_sealed_credential)
        .collect::<Result<_, _>>()?;
    candidate.seal(rows)
}

pub(super) async fn authorize_run(
    store: &SwarmStateStore,
    permit: &RunAdmission,
) -> Result<(), VaultError> {
    let tx = peri_time::timeout(REQUEST_BUDGET, async {
        let mut tx = store.begin_vaults(false).await?;
        lock_admission(&mut tx, permit).await?;
        Ok(tx)
    })
    .await
    .map_err(|_| VaultError::Unavailable)??;
    commit(tx).await
}

pub(super) async fn claim_run(
    store: &SwarmStateStore,
    permit: &RunAdmission,
    from: SessionState,
) -> Result<(), VaultError> {
    let tx = peri_time::timeout(REQUEST_BUDGET, async {
        let mut tx = store.begin_vaults(false).await?;
        lock_admission(&mut tx, permit).await?;
        let changed = sqlx::query(
            "UPDATE swarm_sessions SET state = $2 WHERE logical_id = $1 AND state = $3",
        )
        .bind(&permit.mount.logical_id)
        .bind(SessionState::VaultOpening.as_str())
        .bind(from.as_str())
        .execute(&mut *tx)
        .await
        .map_err(db_error)?
        .rows_affected();
        if changed != 1 {
            return Err(VaultError::SnapshotUnavailable);
        }
        Ok(tx)
    })
    .await
    .map_err(|_| VaultError::Unavailable)??;
    commit(tx).await
}

pub(super) async fn transition_state(
    store: &SwarmStateStore,
    row: &SwarmSessionRow,
    from: &[SessionState],
    to: SessionState,
) -> Result<bool, VaultError> {
    // A non-key UPDATE alone is compatible with workspace readers' KEY SHARE.
    // Take the conflicting lock before entering VaultMutating, while a busy
    // session can still retry without stopping the host or latching a fence.
    let states: Vec<_> = from.iter().map(|state| state.as_str()).collect();
    let changed = peri_time::timeout(
        REQUEST_BUDGET,
        sqlx::query(
            "UPDATE swarm_sessions SET state = $4 WHERE logical_id = $1 AND root_session_id = $2
         AND environment_json::jsonb ->> 'type' = 'openai_hosted'
         AND environment_json::jsonb ->> 'id' = $3 AND state = ANY($5)
         AND ($4 <> 'vault_mutating' OR EXISTS (
             SELECT 1 FROM swarm_sessions WHERE logical_id = $1 AND root_session_id = $2
             FOR UPDATE NOWAIT
         ))",
        )
        .bind(&row.logical_id)
        .bind(&row.root_session_id)
        .bind(row.environment.id.as_deref())
        .bind(to.as_str())
        .bind(states)
        .execute(store.pool()),
    )
    .await
    .map_err(|_| VaultError::Unavailable)?
    .map_err(|error| {
        // NOWAIT distinguishes transient lock contention from stale identity.
        if to == SessionState::VaultMutating
            && error
                .as_database_error()
                .and_then(|err| err.code())
                .as_deref()
                == Some("55P03")
        {
            VaultError::Conflict
        } else {
            db_error(error)
        }
    })?
    .rows_affected();
    Ok(changed == 1)
}

pub(super) async fn admit_input(
    store: &SwarmStateStore,
    row: SwarmInputRow,
    permit: &RunAdmission,
) -> Result<InputPut, VaultError> {
    if row.logical_id != permit.mount.logical_id {
        return Err(VaultError::SnapshotUnavailable);
    }
    let (tx, result) = peri_time::timeout(REQUEST_BUDGET, async {
        let mut tx = store.begin_vaults(false).await?;
        if let Some(existing) = read_input(&mut tx, &row).await? {
            return Ok((tx, InputPut::Existing(existing)));
        }
        let state = lock_identity(&mut tx, &row.logical_id, &permit.identity).await?;
        // 如果并发受理刚刚提交，优先返回收据，不把删除误报成受理失败。
        if let Some(existing) = read_input(&mut tx, &row).await? {
            return Ok((tx, InputPut::Existing(existing)));
        }
        if state.blocks_vault_input() {
            return Err(VaultError::SnapshotUnavailable);
        }
        lock_live_mount(&mut tx, permit).await?;
        let affected = bind_input(sqlx::query(INSERT_INPUT_SQL), &row)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?
            .rows_affected();
        let result = match affected {
            1 => InputPut::Inserted,
            0 => InputPut::Existing(
                read_input(&mut tx, &row)
                    .await?
                    .ok_or(VaultError::Unavailable)?,
            ),
            _ => return Err(VaultError::Unavailable),
        };
        Ok((tx, result))
    })
    .await
    .map_err(|_| VaultError::Unavailable)??;
    commit(tx).await?;
    Ok(result)
}

async fn read_input(
    tx: &mut Tx<'_>,
    row: &SwarmInputRow,
) -> Result<Option<SwarmInputRow>, VaultError> {
    let existing = sqlx::query(SELECT_INPUT_SQL)
        .bind(&row.logical_id)
        .bind(&row.input_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)?;
    existing
        .as_ref()
        .map(decode_input)
        .transpose()
        .map_err(|_| VaultError::Unavailable)
}

async fn lock_mount(tx: &mut Tx<'_>, id: &str) -> Result<Mount, VaultError> {
    let row = sqlx::query(LOCK_MOUNT_SQL)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)?
        .ok_or(VaultError::SnapshotUnavailable)?;
    decode(&row)
}

async fn lock_admission(tx: &mut Tx<'_>, permit: &RunAdmission) -> Result<(), VaultError> {
    let state = lock_identity(tx, &permit.mount.logical_id, &permit.identity).await?;
    if state.blocks_vault_admission() {
        return Err(VaultError::SnapshotUnavailable);
    }
    lock_live_mount(tx, permit).await
}

async fn lock_live_mount(tx: &mut Tx<'_>, permit: &RunAdmission) -> Result<(), VaultError> {
    if lock_mount(tx, &permit.mount.logical_id).await? != permit.mount {
        return Err(VaultError::SnapshotUnavailable);
    }
    for id in &permit.mount.vault_ids {
        lock_vault(tx, id, false)
            .await
            .map_err(|error| match error {
                VaultError::UnknownVault => VaultError::SnapshotUnavailable,
                other => other,
            })?;
    }
    lock_pinned(tx, &permit.mount, &permit.pinned).await
}

async fn lock_pinned(
    tx: &mut Tx<'_>,
    mount: &Mount,
    pinned: &[(String, String)],
) -> Result<(), VaultError> {
    if pinned.is_empty() {
        return Ok(());
    }
    if pinned
        .iter()
        .any(|(vault, _)| mount.vault_ids.binary_search(vault).is_err())
    {
        return Err(VaultError::SnapshotUnavailable);
    }
    let (vaults, ids): (Vec<_>, Vec<_>) = pinned
        .iter()
        .map(|(vault, id)| (vault.as_str(), id.as_str()))
        .unzip();
    let found: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.vault_id, c.id FROM swarm_vault_credentials c
         JOIN UNNEST($1::text[], $2::text[]) AS p(vault_id, id) ON c.vault_id = p.vault_id AND c.id = p.id
         ORDER BY c.vault_id, c.id FOR KEY SHARE OF c",
    ).bind(&vaults).bind(&ids).fetch_all(&mut **tx).await.map_err(db_error)?;
    if found != pinned {
        return Err(VaultError::SnapshotUnavailable);
    }
    Ok(())
}

async fn check_quota(tx: &mut Tx<'_>) -> Result<(), VaultError> {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM swarm_session_vault_mounts WHERE cardinality(vault_ids) > 0",
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(db_error)?;
    if count >= MAX_NONEMPTY_MOUNTS as i64 {
        return Err(VaultError::Quota);
    }
    Ok(())
}

pub(super) async fn put(
    store: &SwarmStateStore,
    row: SealedMount,
    identity: &MountIdentity,
    expected_generation: Option<i64>,
) -> Result<(), VaultError> {
    let nonempty = !row.mount.vault_ids.is_empty();
    let mut tx = store.begin_vaults(nonempty).await?;
    if let Some(envelope) = &row.sealed {
        super::vault_rekey::require_write_key(&mut tx, &envelope.key_id).await?;
    }
    lock_identity(&mut tx, &row.mount.logical_id, identity).await?;
    let current = sqlx::query(LOCK_MOUNT_SQL)
        .bind(&row.mount.logical_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?
        .as_ref()
        .map(decode)
        .transpose()?;
    validate_mount_write(&row, current.as_ref(), expected_generation)?;
    if nonempty {
        if current.is_none_or(|value| value.vault_ids.is_empty()) {
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM swarm_session_vault_mounts WHERE cardinality(vault_ids) > 0",
            )
            .fetch_one(&mut *tx)
            .await
            .map_err(db_error)?;
            if count >= MAX_NONEMPTY_MOUNTS as i64 {
                return Err(VaultError::Quota);
            }
        }
        // 按规范 ID 顺序锁定 live 父资源。挂载行无 live 资源外键，保留删除后的快照。
        for vault_id in &row.mount.vault_ids {
            lock_vault(&mut tx, vault_id, false).await?;
        }
    }
    write(&mut tx, row, expected_generation).await?;
    commit(tx).await
}

async fn write(tx: &mut Tx<'_>, row: SealedMount, expected: Option<i64>) -> Result<(), VaultError> {
    let envelope = row.sealed.as_ref();
    let affected = sqlx::query(
        "INSERT INTO swarm_session_vault_mounts
            (logical_id, generation, vault_ids, allowed_domains, crypto_version, key_id, nonce, ciphertext)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT (logical_id) DO UPDATE SET generation = excluded.generation,
            vault_ids = excluded.vault_ids, crypto_version = excluded.crypto_version,
            key_id = excluded.key_id, nonce = excluded.nonce, ciphertext = excluded.ciphertext
         WHERE swarm_session_vault_mounts.generation = $9",
    ).bind(&row.mount.logical_id).bind(row.mount.generation).bind(&row.mount.vault_ids)
        .bind(row.mount.allowed_domains.as_deref()).bind(envelope.map(|sealed| sealed.version))
        .bind(envelope.map(|sealed| sealed.key_id.as_str())).bind(envelope.map(|sealed| sealed.nonce.as_slice()))
        .bind(envelope.map(|sealed| sealed.ciphertext.as_slice())).bind(expected)
        .execute(&mut **tx).await.map_err(db_error)?.rows_affected();
    if affected != 1 {
        return Err(VaultError::Conflict);
    }
    Ok(())
}

async fn lock_identity(
    tx: &mut Tx<'_>,
    logical_id: &str,
    identity: &MountIdentity,
) -> Result<SessionState, VaultError> {
    let binding: Option<(String, String, String)> = sqlx::query_as(
        "SELECT logical_id, sandbox_id, workspace_path FROM swarm_bindings WHERE logical_env_id = $1 FOR UPDATE",
    )
    .bind(&identity.logical_env_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db_error)?;
    let (root, state, kind, env): (String, String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT root_session_id, state, environment_json::jsonb ->> 'type', environment_json::jsonb ->> 'id'
         FROM swarm_sessions WHERE logical_id = $1 FOR UPDATE",
    ).bind(logical_id).fetch_optional(&mut **tx).await.map_err(db_error)?.ok_or(VaultError::UnknownSession)?;
    if matches!(state.as_str(), "stopped" | "vault_stop_unconfirmed")
        || kind.as_deref() != Some("openai_hosted")
        || !binding.is_some_and(|(owner, sandbox, workspace)| {
            mount_identity_matches(
                identity,
                &root,
                env.as_deref(),
                &owner,
                &sandbox,
                &workspace,
                logical_id,
            )
        })
    {
        return Err(VaultError::SnapshotUnavailable);
    }
    super::codec::parse_session_state(&state).map_err(|_| VaultError::SnapshotUnavailable)
}

fn decode(row: &PgRow) -> Result<Mount, VaultError> {
    let mount = Mount {
        logical_id: row.try_get("logical_id").map_err(db_error)?,
        generation: row.try_get("generation").map_err(db_error)?,
        vault_ids: row.try_get("vault_ids").map_err(db_error)?,
        allowed_domains: row.try_get("allowed_domains").map_err(db_error)?,
    };
    validation::mount(&mount).map_err(|_| VaultError::SnapshotUnavailable)?;
    Ok(mount)
}

pub(super) fn decode_sealed(row: &PgRow) -> Result<SealedMount, VaultError> {
    let mount = decode(row)?;
    let version = row.try_get("crypto_version").map_err(db_error)?;
    let key_id = row.try_get("key_id").map_err(db_error)?;
    let nonce = row.try_get("nonce").map_err(db_error)?;
    let ciphertext = row.try_get("ciphertext").map_err(db_error)?;
    let sealed = match (version, key_id, nonce, ciphertext) {
        (None, None, None, None) if mount.vault_ids.is_empty() => None,
        (Some(version), Some(key_id), Some(nonce), Some(ciphertext))
            if !mount.vault_ids.is_empty() =>
        {
            Some(Sealed {
                version,
                key_id,
                nonce,
                ciphertext,
            })
        }
        _ => return Err(VaultError::SnapshotUnavailable),
    };
    Ok(SealedMount { mount, sealed })
}
