//! Session, listing and delete halves of [`SwarmStore`].
//!
//! Delete is one transaction (`design §4.4`): items, inputs, turns, the binding
//! hand-over, the remaining binding and the session row either all change or
//! none does. A partial delete reported as success would strand another
//! session's binding.

use super::budget::{classify, unexpected_row_count, unexplained, within_batch, within_budget};
use super::codec::{
    bind_binding, bind_session, bind_session_update, decode_session, patch_session_params,
};
use super::sql::{
    session_list_sql, ATTACH_BINDING_SQL, DELETE_BINDINGS_SQL, DELETE_DANGLING_BINDING_SQL,
    DELETE_INPUTS_SQL, DELETE_ITEMS_SQL, DELETE_SESSION_SQL, DELETE_TURNS_SQL, INSERT_SESSION_SQL,
    LOCK_BINDING_SQL, PATCH_SESSION_SQL, REASSIGN_BINDINGS_SQL, SELECT_SESSION_ENV_ID_SQL,
    SELECT_SESSION_SQL, UNSETTLED_SESSIONS_SQL, UPDATE_SESSION_SQL, UPSERT_BINDING_SQL,
    UPSERT_SESSION_SQL,
};
use super::{commit, rollback, SwarmStateStore};
use crate::domain::SessionsWindow;
use crate::store::{
    StoreError, SwarmBindingRow, SwarmSessionPatch, SwarmSessionRow, SwarmSessionUpdate,
};

impl SwarmStateStore {
    pub(super) async fn upsert_session(&self, row: SwarmSessionRow) -> Result<(), StoreError> {
        let affected = within_budget(
            "upsert_session",
            bind_session(sqlx::query(UPSERT_SESSION_SQL), &row)?.execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(()),
            0 => Err(StoreError::Conflict(
                "swarm session identity conflict: cwd, rootSessionId or frozen agent snapshot \
                 differs"
                    .to_owned(),
            )),
            other => Err(unexplained("upsert_session", other)),
        }
    }

    pub(super) async fn create_hosted_session(
        &self,
        row: SwarmSessionRow,
        binding: SwarmBindingRow,
        require_existing: bool,
    ) -> Result<(), StoreError> {
        let logical_env_id = binding.logical_env_id.clone();
        // The binding update and the session insert form one write transaction:
        // an identity conflict rolls back the binding, and a missing or replaced
        // shared environment leaves both statements without effect.
        let transaction = within_batch("create_hosted_session", 2, async {
            let mut transaction = self.begin("create_hosted_session").await?;
            if require_existing {
                let attached = sqlx::query(ATTACH_BINDING_SQL)
                    .bind(binding.logical_env_id.clone())
                    .bind(binding.logical_id.clone())
                    .bind(binding.sandbox_id.clone())
                    .bind(binding.workspace_path.clone())
                    .bind(binding.last_run_id.clone())
                    .bind(binding.last_used_at.clone())
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| classify("create_hosted_session", error))?
                    .rows_affected();
                if attached != 1 {
                    rollback("create_hosted_session", transaction).await;
                    return Err(StoreError::NotFound(logical_env_id));
                }
            } else {
                let affected = bind_binding(sqlx::query(UPSERT_BINDING_SQL), &binding)
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| classify("create_hosted_session", error))?
                    .rows_affected();
                if affected != 1 {
                    rollback("create_hosted_session", transaction).await;
                    return Err(unexplained("create_hosted_session", affected));
                }
            }
            let inserted = bind_session(sqlx::query(INSERT_SESSION_SQL), &row)?
                .execute(&mut *transaction)
                .await
                .map_err(|error| classify("create_hosted_session", error))?
                .rows_affected();
            if inserted != 1 {
                rollback("create_hosted_session", transaction).await;
                return Err(StoreError::NotFound(logical_env_id));
            }
            Ok(transaction)
        })
        .await?;
        commit("create_hosted_session", transaction).await
    }

    pub(super) async fn get_session(
        &self,
        logical_id: &str,
    ) -> Result<Option<SwarmSessionRow>, StoreError> {
        let rows = within_budget(
            "get_session",
            sqlx::query(SELECT_SESSION_SQL)
                .bind(logical_id.to_owned())
                .fetch_all(self.pool()),
        )
        .await?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => decode_session(row).map(Some),
            rows => Err(unexpected_row_count("get_session", rows.len())),
        }
    }

    pub(super) async fn update_session(
        &self,
        update: SwarmSessionUpdate,
    ) -> Result<(), StoreError> {
        let affected = within_budget(
            "update_session",
            bind_session_update(sqlx::query(UPDATE_SESSION_SQL), &update)?.execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(()),
            0 => Err(StoreError::NotFound(format!(
                "swarm session {} does not exist",
                update.logical_id
            ))),
            other => Err(unexplained("update_session", other)),
        }
    }

    pub(super) async fn patch_session(&self, patch: SwarmSessionPatch) -> Result<(), StoreError> {
        let logical_id = patch.logical_id.clone();
        let query = patch_session_params(&patch)?.bind(sqlx::query(PATCH_SESSION_SQL));
        let affected = within_budget("patch_session", query.execute(self.pool()))
            .await?
            .rows_affected();
        match affected {
            1 => Ok(()),
            0 => Err(StoreError::NotFound(format!(
                "swarm session {logical_id} does not exist"
            ))),
            other => Err(unexplained("patch_session", other)),
        }
    }

    pub(super) async fn list_sessions(
        &self,
        window: &SessionsWindow,
    ) -> Result<Vec<SwarmSessionRow>, StoreError> {
        // Only static fragments and numeric placeholders are concatenated; every
        // caller value travels as a bound parameter, so the assembled text is
        // safe to hand to SQLx verbatim. The identity filter is part of the same
        // statement as the keyset/metadata/limit clauses.
        let has_agent = window.agent_id.is_some();
        let sql = session_list_sql(window.order, has_agent, window.metadata.len());
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(window.after.clone().unwrap_or_default())
            .bind(i64::from(window.limit.saturating_add(1)));
        if let Some(agent_id) = &window.agent_id {
            query = query.bind(agent_id.clone());
        }
        for (key, value) in &window.metadata {
            query = query.bind(key.clone()).bind(value.clone());
        }
        let rows = within_budget("list_sessions", query.fetch_all(self.pool())).await?;
        rows.iter().map(decode_session).collect()
    }

    pub(super) async fn unsettled_sessions(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SwarmSessionRow>, StoreError> {
        let rows = within_budget(
            "unsettled_sessions",
            sqlx::query(UNSETTLED_SESSIONS_SQL)
                .bind(after.unwrap_or_default().to_owned())
                .bind(i64::from(limit.clamp(1, 500)))
                .fetch_all(self.pool()),
        )
        .await?;
        rows.iter().map(decode_session).collect()
    }

    pub(super) async fn delete_session(
        &self,
        logical_id: &str,
        vault: Option<&SwarmSessionRow>,
    ) -> Result<(), StoreError> {
        // One transaction: a partial delete can never be reported as success.
        // Statements are ordered child-first for readability; the transaction is
        // what makes the set atomic.
        let transaction = within_batch("delete_session", 10, async {
            let mut transaction = self.begin("delete_session").await?;
            // session 的 FK 级联删除 Vault 快照，须先和离线换钥互斥。
            sqlx::query(super::schema::LOCK_VAULTS_SHARED_SQL)
                .execute(&mut *transaction)
                .await
                .map_err(|error| classify("lock_mount_maintenance", error))?;
            // Serialize binding hand-over per hosted environment: without this
            // lock two concurrent deletes of one environment can hand the binding
            // to a session the other transaction is about to delete.
            //
            // `environment_json::jsonb ->> 'id'` is a **row with a SQL NULL** for
            // `{"type":"none"}` and a row with the id for `openai_hosted`; only a
            // missing session yields no row. Decode both levels explicitly, or a
            // plain `Option<String>` would try to read the NULL as a non-null
            // `String` and fail before any row is deleted.
            let environment_id: Option<String> =
                sqlx::query_scalar::<_, Option<String>>(SELECT_SESSION_ENV_ID_SQL)
                    .bind(logical_id.to_owned())
                    .fetch_optional(&mut *transaction)
                    .await
                    .map_err(|error| classify("lock_binding", error))?
                    .flatten();
            if let Some(environment_id) = &environment_id {
                sqlx::query(LOCK_BINDING_SQL)
                    .bind(environment_id.clone())
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| classify("lock_binding", error))?;
            }
            if let Some(vault) = vault {
                let current = sqlx::query_scalar::<_, String>(
                    "SELECT state FROM swarm_sessions WHERE logical_id = $1 AND root_session_id = $2
                     AND environment_json::jsonb ->> 'id' = $3 FOR UPDATE",
                ).bind(logical_id).bind(&vault.root_session_id).bind(vault.environment.id.as_deref())
                    .fetch_optional(&mut *transaction).await.map_err(|error| classify("lock_vault_session", error))?;
                if current.as_deref() != Some(crate::domain::SessionState::VaultMutating.as_str()) {
                    return Err(StoreError::Conflict("dedicated session changed before delete".into()));
                }
            }
            for (operation, sql) in [
                ("delete_items", DELETE_ITEMS_SQL),
                ("delete_inputs", DELETE_INPUTS_SQL),
                ("delete_turns", DELETE_TURNS_SQL),
                ("reassign_bindings", REASSIGN_BINDINGS_SQL),
                ("delete_bindings", DELETE_BINDINGS_SQL),
                ("delete_session", DELETE_SESSION_SQL),
            ] {
                sqlx::query(sql)
                    .bind(logical_id.to_owned())
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| classify(operation, error))?;
            }
            // The hand-over above keeps the binding on a live session; this also
            // clears a binding that already pointed at a missing one.
            if let Some(environment_id) = environment_id {
                sqlx::query(DELETE_DANGLING_BINDING_SQL)
                    .bind(environment_id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| classify("delete_dangling_binding", error))?;
            }
            Ok(transaction)
        })
        .await?;
        commit("delete_session", transaction).await
    }
}
