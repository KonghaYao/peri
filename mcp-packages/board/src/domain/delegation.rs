//! Employees can attach bounded, read-only research to their own plan.
//! A follow-up cannot extend its mandate, fork again, or count as a review.
//! Create the authorized batch after settling its parent in the same transaction.
use super::{
    actor_id, invalid,
    journal::Receipt,
    label,
    routing::{employment, review},
    Result, KEY, PLAN, SESSION,
};
use rs_board::{Message, TaskState};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FollowUp {
    target: Target,
    text: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Target {
    #[serde(rename = "self")]
    Employee,
    Contractor,
}

pub(super) fn authorized(root: &Message) -> bool {
    label(root, "delegate") == "research"
        && employment(root) == "employee"
        && !review(label(root, "kind"))
}

pub(super) fn parse(root: &Message, state: TaskState, value: &Value) -> Result<Vec<FollowUp>> {
    if value.is_null() {
        return Ok(vec![]);
    }
    let rows: Vec<FollowUp> = serde_json::from_value(value.clone())?;
    if !rows.is_empty() && (!authorized(root) || state != TaskState::Completed || rows.len() > 4) {
        return Err(invalid(
            "follow-ups require an authorized employee completion",
        ));
    }
    if rows
        .iter()
        .any(|r| r.text.trim().is_empty() || r.text.contains('\0') || r.text.chars().count() > 500)
    {
        return Err(invalid("invalid follow-up text"));
    }
    Ok(rows)
}

pub(super) fn payload(
    parent: &Message,
    grant: &Receipt,
    claim_key: &str,
    follow_ups: &[FollowUp],
) -> Result<Value> {
    let mut rows = Vec::new();
    for (i, follow) in follow_ups.iter().enumerate() {
        let name = format!("peri-child-{}-{}-{i}", parent.id, grant.epoch);
        let employee = matches!(follow.target, Target::Employee);
        let mut row = json!({
            "key":name, "text":follow.text, "needs":[parent.id],
            "labels":{
                (KEY):name, (SESSION):label(parent,SESSION), (PLAN):label(parent,PLAN),
                "kind":"research", "employment":if employee {"employee"} else {"contractor"}
            }
        });
        if employee {
            row["for"] = json!(actor_id(&grant.actor)?);
        }
        rows.push(row);
    }
    Ok(json!({"channel":parent.channel,"id":format!("follow-{claim_key}"),"tasks":rows}))
}
