//! Coordinator-only conveniences. The wire protocol and raw receipts stay native.
//! Worker tools never enter this bridge.
use super::McpClientPool;
use peri_acp_types::board::{evidence, CHANNEL};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(in crate::mcp) fn schema(name: &str, schema: &mut Value, description: &mut String) {
    let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    let suffix = match name {
        "tasks" => {
            properties.insert("compact".into(),json!({"type":"boolean","default":true,"description":"Short task rows. Set false for native details."}));
            " Compact by default. Use read for full evidence. Pass cursor as after."
        }
        "read" => " Accepts work task key or task thread UUID as id. For thread history use after=0 then the last reply id. Omit after for latest and full settlement evidence.",
        "task_create" => {
            properties.insert("key".into(),json!({"type":"string","description":"Unique symbolic work task key. Also used as write id unless id is supplied."}));
            properties.insert("resource".into(),json!({"type":"string","description":"Serialize local Peri workers with the same resource in this workspace."}));
            " Publish in dependency order. needs accepts work task keys or numeric ids."
        }
        "task_update" => " needs accepts work task keys or numeric ids.",
        "channels" => " Empty does not mean disabled. The first task creates work.",
        _ => return,
    };
    description.push_str(suffix);
}

fn numeric(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn labels(input: &mut Value) -> Result<(), String> {
    for field in ["key", "resource"] {
        let Some(value) = input.as_object_mut().and_then(|m| m.remove(field)) else {
            continue;
        };
        let s = value
            .as_str()
            .filter(|s| {
                !s.trim().is_empty()
                    && s.trim() == *s
                    && s.len() <= 96
                    && !s.chars().any(char::is_control)
            })
            .ok_or("invalid Board key or resource")?;
        if input["channel"] != CHANNEL || (field == "key" && numeric(s)) {
            return Err("Use a symbolic key and channel work".into());
        }
        if field == "key" && input.get("id").is_none() {
            input["id"] = value.clone();
        }
        if input.get("labels").is_none() {
            input["labels"] = json!({});
        }
        let labels = input["labels"]
            .as_object_mut()
            .ok_or("expected labels object")?;
        if labels.get(field).is_some_and(|old| old != &value) {
            return Err("conflicting Board labels".into());
        }
        labels.insert(field.to_owned(), value);
    }
    Ok(())
}

async fn request(pool: &McpClientPool, name: &str, args: Value) -> Result<Value, String> {
    let raw = pool
        .board_request(name, args)
        .await
        .map_err(|_| "Board lookup failed. Use a numeric id or retry.")?;
    serde_json::from_str(&raw).map_err(|_| "invalid Board page".into())
}

fn collect(page: &Value, keys: &mut HashMap<String, Option<String>>) -> Result<bool, String> {
    let rows = page["tasks"].as_array().ok_or("invalid task list")?;
    for row in rows {
        let m = &row["message"];
        if m["channel"] != CHANNEL || !m["task"].is_object() {
            return Err("unexpected Board task channel".into());
        }
        let id = m["id"]
            .as_str()
            .filter(|s| numeric(s))
            .ok_or("invalid Board task id")?;
        for key in [&m["thread"], &m["labels"]["key"]]
            .into_iter()
            .filter_map(Value::as_str)
        {
            if let Some(slot) = keys.get_mut(key) {
                if slot.as_deref().is_some_and(|v| v != id) {
                    return Err("ambiguous Board key. Use a numeric id".into());
                }
                *slot = Some(id.to_owned());
            }
        }
    }
    Ok(rows.len() < 25)
}

pub(in crate::mcp) async fn prepare(
    pool: &McpClientPool,
    name: &str,
    input: &Value,
) -> Result<Value, String> {
    let mut args = input.clone();
    if name == "tasks" {
        if let Some(mode) = args.as_object_mut().and_then(|m| m.remove("compact")) {
            if !mode.is_boolean() {
                return Err("compact must be boolean".into());
            }
        }
    }
    if name == "task_create" {
        labels(&mut args)?;
    }
    let mut fields = Vec::new();
    if matches!(name, "read" | "task_update") {
        fields.extend(args.get("id"));
    }
    if name == "reply" {
        fields.extend(args.get("re"));
    }
    // Collect names before changing any arguments. Numeric calls do no scans.
    if matches!(name, "task_create" | "task_update") {
        fields.extend(args["needs"].as_array().into_iter().flatten());
    }
    let mut keys = HashMap::new();
    for value in fields {
        if let Some(k) = value.as_str().filter(|s| !numeric(s)) {
            keys.insert(k.to_owned(), None);
        }
    }
    if !keys.is_empty() {
        let mut after = "0".to_string();
        for index in 0..40 {
            let page = request(
                pool,
                "tasks",
                json!({"channel":CHANNEL,"state":"all","limit":25,"after":after}),
            )
            .await?;
            if collect(&page, &mut keys)? {
                break;
            }
            if index == 39 {
                return Err("Board key search exceeded 1000 tasks. Use numeric ids.".into());
            }
            after = page["cursor"]
                .as_str()
                .filter(|c| numeric(c) && *c != after)
                .ok_or("invalid Board cursor")?
                .to_owned();
        }
        let resolve = |v: &mut Value| -> Result<(), String> {
            if let Some(binding) = v.as_str().and_then(|k| keys.get(k)) {
                *v = json!(binding
                    .as_deref()
                    .ok_or("unknown work task key. Publish prerequisites first.")?);
            }
            Ok(())
        };
        if matches!(name, "read" | "task_update") {
            resolve(&mut args["id"])?;
        }
        if name == "reply" {
            resolve(&mut args["re"])?;
        }
        if let Some(needs) = args.get_mut("needs").and_then(Value::as_array_mut) {
            for v in needs {
                resolve(v)?;
            }
        }
    }
    if name == "read" && args["id"].is_string() && args["after"] == "0" {
        args["after"] = args["id"].clone();
    }
    Ok(args)
}

fn project_task(m: &mut Value, compact: bool) {
    if !m["task"].is_object() {
        return;
    }
    let verdict = evidence::verdict(
        m["labels"]["kind"].as_str(),
        m["task"]["state"].as_str().unwrap_or_default(),
        m["task"]["result"].as_str(),
    );
    if let Some(verdict) = verdict {
        m["task"]["verdict"] = json!(verdict);
    }
    if !compact {
        return;
    }
    if let Some(fields) = m.as_object_mut() {
        fields.retain(|k, _| {
            matches!(
                k.as_str(),
                "id" | "thread" | "channel" | "version" | "text" | "labels" | "task"
            )
        });
    }
    if let Some(task) = m["task"].as_object_mut() {
        task.retain(|k, _| {
            matches!(
                k.as_str(),
                "state"
                    | "epoch"
                    | "needs"
                    | "for"
                    | "owner"
                    | "result"
                    | "reason"
                    | "blocked"
                    | "verdict"
                    | "revisionReason"
            )
        });
    }
    for path in [
        "/text",
        "/task/result",
        "/task/reason",
        "/task/blocked/reason",
        "/task/revisionReason",
    ] {
        if let Some(v) = m.pointer_mut(path) {
            if let Some(s) = v.as_str().filter(|s| s.chars().count() > 160) {
                *v = json!(format!("{}…", s.chars().take(160).collect::<String>()));
            }
        }
    }
}

pub(in crate::mcp) async fn project(
    pool: &McpClientPool,
    name: &str,
    input: &Value,
    raw: String,
) -> String {
    if !matches!(name, "read" | "tasks" | "task_update" | "task_create") {
        return raw;
    }
    let Ok(mut page) = serde_json::from_str::<Value>(&raw) else {
        return raw;
    };
    if name == "tasks" {
        let compact = input["compact"] != false;
        for key in ["tasks", "attention"] {
            if let Some(rows) = page.get_mut(key).and_then(Value::as_array_mut) {
                for row in rows {
                    if compact {
                        if let Some(fields) = row.as_object_mut() {
                            fields.retain(|k, _| matches!(k.as_str(), "message" | "replies"));
                        }
                    }
                    project_task(&mut row["message"], compact);
                }
            }
        }
    } else if name == "read" && input.get("id").is_some() {
        let root = &mut page["message"];
        project_task(root, false);
        if input.get("after").is_none() && root["channel"] == CHANNEL {
            for path in ["/task/result", "/task/blocked/reason", "/task/reason"] {
                let Some(text) = root.pointer(path).and_then(Value::as_str) else {
                    continue;
                };
                let resolved =
                    evidence::resolve(root, text, |args| request(pool, "read", args)).await;
                match resolved {
                    Ok(full) if full != text => {
                        root["task"]["fullEvidence"] = json!(full);
                    }
                    Err(reason) => {
                        root["task"]["evidenceError"] = json!(reason);
                    }
                    _ => {}
                }
                break;
            }
        }
    } else if let Some(m) = page.get_mut("task") {
        project_task(m, false);
    }
    page.to_string()
}
