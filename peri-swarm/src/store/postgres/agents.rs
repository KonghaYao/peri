//! PostgreSQL half of [`AgentStore`].
//!
//! The definition lives in typed columns (JSONB for nested configuration, TEXT
//! for `model`/`service_tier`), so the DDL checks can reject a malformed row even
//! when a direct SQL client writes it. Updates are read-modify-write inside one
//! transaction: [`AgentPatch`] is applied by the domain so both stores share the
//! official `null`/merge semantics.

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::types::Json;
use sqlx::Row;

use super::budget::{unexplained, unreadable, within_batch, within_budget};
use super::{commit, SwarmStateStore};
use crate::domain::{
    AgentDefinition, AgentPatch, AgentReasoning, AgentRow, AgentText, Compaction, Experimental,
    MultiAgent, PersistedAgentTool, ResourceWindow, ServiceTier,
};
use crate::store::{AgentStore, StoreError};

const INSERT_AGENT_SQL: &str = "INSERT INTO swarm_agents (id, created_at, updated_at, name, model,
        instructions, metadata, multi_agent, reasoning, service_tier, text, tools, compaction,
        experimental)
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)";
const SELECT_AGENT_SQL: &str = "SELECT id, created_at, updated_at, name, model, instructions,
        metadata, multi_agent, reasoning, service_tier, text, tools, compaction, experimental
     FROM swarm_agents WHERE id = $1";
const LOCK_AGENT_SQL: &str = "SELECT id, created_at, updated_at, name, model, instructions,
        metadata, multi_agent, reasoning, service_tier, text, tools, compaction, experimental
     FROM swarm_agents WHERE id = $1 FOR UPDATE";
const UPDATE_AGENT_SQL: &str = "UPDATE swarm_agents SET updated_at = $2, name = $3, model = $4,
        instructions = $5, metadata = $6, multi_agent = $7, reasoning = $8, service_tier = $9,
        text = $10, tools = $11, compaction = $12, experimental = $13
     WHERE id = $1";
const DELETE_AGENT_SQL: &str = "DELETE FROM swarm_agents WHERE id = $1";
const LOCK_AGENT_ROW_SQL: &str = "SELECT id FROM swarm_agents WHERE id = $1 FOR UPDATE";
// `FOR UPDATE` above takes a row lock that a concurrent referencing insert's
// `KEY SHARE` check cannot pass, so this read is the authoritative reference
// set and the delete below cannot lose to a racing automation.
const AGENT_REFERENCES_SQL: &str = "SELECT
        (SELECT id FROM swarm_automations WHERE target_agent_id = $1 ORDER BY id LIMIT 1)
            AS first_id,
        (SELECT COUNT(*) FROM swarm_automations WHERE target_agent_id = $1)
            AS reference_count";
const LIST_AGENTS_SQL: &str = "SELECT id, created_at, updated_at, name, model, instructions,
        metadata, multi_agent, reasoning, service_tier, text, tools, compaction, experimental
     FROM swarm_agents
     WHERE ($1 = '' OR CASE WHEN $2 THEN id > $1 ELSE id < $1 END)
     ORDER BY CASE WHEN $2 THEN id END ASC, CASE WHEN NOT $2 THEN id END DESC LIMIT $3";

fn json_value<T: Serialize>(value: &T, field: &'static str) -> Result<Value, StoreError> {
    serde_json::to_value(value)
        .map_err(|error| StoreError::Unavailable(format!("cannot encode agent {field}: {error}")))
}

fn decode_json<T: DeserializeOwned>(row: &PgRow, field: &'static str) -> Result<T, StoreError> {
    row.try_get::<Json<T>, _>(field)
        .map(|Json(value)| value)
        .map_err(|error| unreadable(format!("agent {field}: {error}")))
}

fn decode_agent(row: &PgRow) -> Result<AgentRow, StoreError> {
    let service_tier: String = row
        .try_get("service_tier")
        .map_err(|error| unreadable(format!("agent service_tier: {error}")))?;
    let service_tier = serde_json::from_value::<ServiceTier>(Value::String(service_tier))
        .map_err(|error| unreadable(format!("agent service_tier: {error}")))?;
    Ok(AgentRow {
        id: row
            .try_get("id")
            .map_err(|error| unreadable(format!("agent id: {error}")))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| unreadable(format!("agent created_at: {error}")))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|error| unreadable(format!("agent updated_at: {error}")))?,
        definition: AgentDefinition {
            model: row
                .try_get("model")
                .map_err(|error| unreadable(format!("agent model: {error}")))?,
            instructions: row
                .try_get("instructions")
                .map_err(|error| unreadable(format!("agent instructions: {error}")))?,
            name: row
                .try_get("name")
                .map_err(|error| unreadable(format!("agent name: {error}")))?,
            metadata: decode_json(row, "metadata")?,
            tools: decode_json::<Vec<PersistedAgentTool>>(row, "tools")?,
            multi_agent: decode_json::<MultiAgent>(row, "multi_agent")?,
            reasoning: decode_json::<AgentReasoning>(row, "reasoning")?,
            service_tier,
            text: decode_json::<AgentText>(row, "text")?,
            compaction: decode_json::<Compaction>(row, "compaction")?,
            experimental: decode_json::<Experimental>(row, "experimental")?,
        },
    })
}

#[async_trait::async_trait]
impl AgentStore for SwarmStateStore {
    async fn create_agent(&self, row: AgentRow) -> Result<(), StoreError> {
        let definition = &row.definition;
        let affected = within_budget(
            "create_agent",
            sqlx::query(INSERT_AGENT_SQL)
                .bind(&row.id)
                .bind(row.created_at)
                .bind(row.updated_at)
                .bind(definition.name.as_deref())
                .bind(&definition.model)
                .bind(definition.instructions.as_deref())
                .bind(Json(json_value(&definition.metadata, "metadata")?))
                .bind(Json(json_value(&definition.multi_agent, "multi_agent")?))
                .bind(Json(json_value(&definition.reasoning, "reasoning")?))
                .bind(definition.service_tier.as_str())
                .bind(Json(json_value(&definition.text, "text")?))
                .bind(Json(json_value(&definition.tools, "tools")?))
                .bind(Json(json_value(&definition.compaction, "compaction")?))
                .bind(Json(json_value(&definition.experimental, "experimental")?))
                .execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(()),
            other => Err(unexplained("create_agent", other)),
        }
    }

    async fn get_agent(&self, id: &str) -> Result<Option<AgentRow>, StoreError> {
        let rows = within_budget(
            "get_agent",
            sqlx::query(SELECT_AGENT_SQL)
                .bind(id.to_owned())
                .fetch_all(self.pool()),
        )
        .await?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => decode_agent(row).map(Some),
            rows => Err(StoreError::Unavailable(format!(
                "get_agent: swarm state store returned {} rows where at most one was required",
                rows.len()
            ))),
        }
    }

    async fn list_agents(&self, window: &ResourceWindow) -> Result<Vec<AgentRow>, StoreError> {
        let rows = within_budget(
            "list_agents",
            sqlx::query(LIST_AGENTS_SQL)
                .bind(window.after.clone().unwrap_or_default())
                .bind(window.order == crate::domain::ItemOrder::Asc)
                .bind(i64::from(window.fetch_limit()))
                .fetch_all(self.pool()),
        )
        .await?;
        rows.iter().map(decode_agent).collect()
    }

    async fn update_agent(&self, id: &str, patch: AgentPatch) -> Result<AgentRow, StoreError> {
        within_batch("update_agent", 3, async {
            let mut transaction = self.begin("update_agent").await?;
            let current = sqlx::query(LOCK_AGENT_SQL)
                .bind(id.to_owned())
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("update_agent", error))?;
            let mut row = current
                .as_ref()
                .map(decode_agent)
                .transpose()?
                .ok_or_else(|| StoreError::NotFound(format!("agent {id}")))?;
            patch.apply_to(&mut row.definition);
            row.updated_at = patch.updated_at;
            let definition = &row.definition;
            let updated = sqlx::query(UPDATE_AGENT_SQL)
                .bind(id.to_owned())
                .bind(row.updated_at)
                .bind(definition.name.as_deref())
                .bind(&definition.model)
                .bind(definition.instructions.as_deref())
                .bind(Json(json_value(&definition.metadata, "metadata")?))
                .bind(Json(json_value(&definition.multi_agent, "multi_agent")?))
                .bind(Json(json_value(&definition.reasoning, "reasoning")?))
                .bind(definition.service_tier.as_str())
                .bind(Json(json_value(&definition.text, "text")?))
                .bind(Json(json_value(&definition.tools, "tools")?))
                .bind(Json(json_value(&definition.compaction, "compaction")?))
                .bind(Json(json_value(&definition.experimental, "experimental")?))
                .execute(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("update_agent", error))?
                .rows_affected();
            if updated != 1 {
                return Err(unexplained("update_agent", updated));
            }
            commit("update_agent", transaction).await?;
            Ok(row)
        })
        .await
    }

    async fn delete_agent(&self, id: &str) -> Result<(), StoreError> {
        let owned = id.to_owned();
        within_batch("delete_agent", 4, async {
            let mut transaction = self.begin("delete_agent").await?;
            let locked = sqlx::query_scalar::<_, String>(LOCK_AGENT_ROW_SQL)
                .bind(owned.clone())
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("delete_agent", error))?;
            if locked.is_none() {
                return Err(StoreError::NotFound(format!("agent {id}")));
            }
            let references = sqlx::query(AGENT_REFERENCES_SQL)
                .bind(owned.clone())
                .fetch_one(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("delete_agent", error))?;
            let first_id: Option<String> = references
                .try_get("first_id")
                .map_err(|error| unreadable(format!("agent reference: {error}")))?;
            let count: i64 = references
                .try_get("reference_count")
                .map_err(|error| unreadable(format!("agent reference count: {error}")))?;
            if count > 0 {
                return Err(StoreError::InUse {
                    resource: "automation",
                    first_id,
                    count: u64::try_from(count).unwrap_or(u64::MAX),
                });
            }
            let deleted = sqlx::query(DELETE_AGENT_SQL)
                .bind(owned)
                .execute(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("delete_agent", error))?
                .rows_affected();
            match deleted {
                1 => {}
                other => return Err(unexplained("delete_agent", other)),
            }
            commit("delete_agent", transaction).await?;
            Ok(())
        })
        .await
    }
}
