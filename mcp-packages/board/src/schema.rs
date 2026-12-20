use rmcp::model::Tool;
use serde_json::{json, Value};

fn tool(
    name: &'static str,
    instructions: &'static str,
    properties: Value,
    required: &[&str],
) -> Tool {
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": properties,
        "required": required
    });
    Tool::new(
        name,
        instructions,
        schema.as_object().expect("object").clone(),
    )
}

/// Host-only consumer actions are routable but absent from tools/list. The
/// package checks the consumer capability even on calls that skipped discovery.
pub(crate) fn tools() -> Vec<Tool> {
    let id = json!({"type":"string","minLength":1});
    let message = json!({"taskId":id,"requestId":id,"text":id});
    let required = &["taskId", "requestId", "text"];
    vec![
        tool("BoardPlan", "Publish an executable project plan. Reuse requestId only for the exact same request. Give every deliverable an independent kind=review task depending on its implementation. Use {key} for a key in this plan or a string for an existing task ID. 'for' names a registered employee. Unassigned tasks default to single-task contractors. Independent tasks published together run concurrently within capacity limits. A receipt means published, not verified.", json!({
            "channel":{"type":"string","default":"work"},
            "requestId":id,
            "tasks":{"type":"array","minItems":1,"items":{
                "type":"object","additionalProperties":false,"required":["key","text"],
                "properties":{
                    "key":id,"text":{"type":"string","description":"Scope, authorized inputs and writes, required evidence and acceptance criteria."},
                    "for":id,
                    "labels":{"type":"object","additionalProperties":{"type":"string"},
                        "description":"kind (default implementation; investigation, research, review and verification use the read-only tool face), employment (contractor or employee), language, resource (nonempty values serialize tasks sharing that resource). Explicit delegate=research lets a non-review employee request up to four read-only follow-ups for themselves or contractors."},
                    "needs":{"type":"array","maxItems":20,"items":{"oneOf":[id,{"type":"object","properties":{"key":id},"required":["key"],"additionalProperties":false}]}}
                }
            }}
        }), &["requestId","tasks"]),
        tool("BoardStatus","Read the project summary, tasks, thread, members or Coordinator inbox. The summary view returns counts for every state plus up to 6 active exception tasks ordered failed, blocked, then claimed; use tasks for the full list. For tasks, planId selects a plan in this session. Thread requires taskId. Task results and thread evidence are stored at full length without truncation. For a long result, the owning Coordinator can also page through the exact stored bytes with view=result, taskId and epoch. Concatenate the returned result strings, passing the cursor until empty. Result pages have a fixed byte limit for transport and reading.", json!({
            "view":{"enum":["summary","tasks","thread","result","members","inbox"]},
            "taskId":id,"epoch":{"type":"integer","minimum":1},"planId":id,"channel":id,"cursor":{"type":"string"},"sort":{"enum":["id","state"]},
            "state":{"enum":["all","ready","waiting","claimed","blocked","failed","completed","canceled"]},
            "limit":{"type":"integer","minimum":1,"maximum":200}
        }),&[]),
        tool("BoardControl","Manage an owned task. Assign to a registered employee or pass null to return to the pool. needs replaces the complete prerequisite list. Pause, resume and cancelPlan apply to the whole plan. Only failed tasks reopen.",json!({
            "taskId":id,"action":{"enum":["assign","block","unblock","reopen","cancel","needs","pause","resume","cancelPlan"]},
            "reason":id,"for":{"type":["string","null"]},"needs":{"type":"array","items":id,"maxItems":20}
        }), &["taskId","action"]),
        tool("BoardMembers","Manage long-lived employees. Use a lowercase profile, e.g. alice. Watch one exact channel per employee to receive undirected discussions, unwatch to stop. Contractors are scoped to one task.",json!({
            "action":{"enum":["list","add","remove","watch","unwatch"]},"profile":id,"channel":id
        }),&["action"]),
        tool("BoardMessage","Reply to one task. Mention @profile for a registered employee's follow-up, even on a completed task. Reuse requestId on retry. Supply delaySeconds to send the @employee reminder once, up to seven days later.", json!({"taskId":id,"requestId":id,"text":id,"delaySeconds":{"type":"integer","minimum":1,"maximum":604800}}),required),
        tool("BoardReport","Attach evidence to a task. Include input and output revisions, checks and known gaps. A report does not settle the lease.",message,required),
    ]
}
