//! Compile the whole graph before publishing its first batch. The publication
//! receipt is the dispatch barrier, including for direct ID claims.
use super::{
    actor_id, invalid,
    journal::{Dispatch, Pending, Plan},
    key, label, meta,
    query::project,
    required, Journal, Operation, Result, DEFAULT_CHANNEL, KEY, PLAN, SESSION,
};
use rs_board::{Message, TaskQuery, TaskState, TaskSummary};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

const BATCH: usize = 100;
const MAX_NEEDS: usize = 20;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    key: String,
    text: String,
    #[serde(rename = "for")]
    owner: Option<String>,
    #[serde(default)]
    needs: Vec<Value>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

fn check_label(name: &str, value: &str) -> Result<()> {
    if name.len() > 64
        || !name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
        || matches!(name, "prototype" | "constructor" | PLAN)
        || name.starts_with("board.")
        || name.starts_with("peri.")
        || value.encode_utf16().count() > 256
        || value.chars().any(char::is_control)
    {
        return Err(invalid(format!("invalid or reserved label {name}")));
    }
    Ok(())
}

impl Operation<'_> {
    fn target(&self, profile: &str) -> Result<String> {
        if !self.employees().any(|p| p == profile) {
            return Err(invalid(format!("employee {profile} is not active")));
        }
        actor_id(profile)
    }

    async fn validate_dependency(&self, id: &str) -> Result<()> {
        let root = self.task(id).await?;
        if !self.journal.published(&root) || meta(&root)?.state == TaskState::Canceled {
            return Err(invalid("dependency is canceled or unpublished"));
        }
        Ok(())
    }

    async fn compile(&self, request: &str, mut tasks: Vec<Row>) -> Result<Vec<Value>> {
        if tasks.is_empty() {
            return Err(invalid("tasks must not be empty"));
        }
        for row in &mut tasks {
            if row.text.trim().is_empty()
                || row.text.contains('\0')
                || row.text.encode_utf16().count() > 10000
                || row.key.trim().is_empty()
                || row.key.starts_with("peri-child-")
                || row.key.encode_utf16().count() > 64
                || row.key.chars().any(char::is_control)
            {
                return Err(invalid("invalid task key or text"));
            }
            if row.needs.len() > MAX_NEEDS {
                return Err(invalid("a task can depend on at most 20 tasks"));
            }
            for need in &row.needs {
                if let Some(id) = need.as_str() {
                    self.validate_dependency(id).await?;
                } else if !need
                    .as_object()
                    .is_some_and(|v| v.len() == 1 && v.get("key").is_some_and(Value::is_string))
                {
                    return Err(invalid("needs references must be an ID or {key}"));
                }
            }
            for (name, value) in &row.labels {
                check_label(name, value)?;
            }
            let default = if row.owner.is_some() {
                "employee"
            } else {
                "contractor"
            };
            let employment = row
                .labels
                .entry("employment".into())
                .or_insert_with(|| default.into());
            if !matches!(employment.as_str(), "contractor" | "employee") {
                return Err(invalid("employment must be employee or contractor"));
            }
            if let Some(profile) = &row.owner {
                if employment != "employee" {
                    return Err(invalid("for requires employment=employee"));
                }
                row.owner = Some(self.target(profile)?);
            }
            row.labels
                .entry("kind".into())
                .or_insert_with(|| "implementation".into());
            if row.labels["kind"].trim().is_empty() {
                return Err(invalid("kind must not be blank"));
            }
            if let Some(delegate) = row.labels.get("delegate") {
                if delegate != "research"
                    || row.labels["employment"] != "employee"
                    || super::routing::review(&row.labels["kind"])
                {
                    return Err(invalid("delegate=research requires a non-review employee"));
                }
            }
            row.labels.insert(SESSION.into(), self.session.into());
            row.labels.insert(PLAN.into(), request.into());
            row.labels.insert(KEY.into(), row.key.clone());
        }
        let mut rows = tasks
            .into_iter()
            .map(serde_json::to_value)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let plan = rs_board::core::batch::plan(&rows).map_err(invalid)?;
        Ok(plan.order.iter().map(|index| rows[*index].take()).collect())
    }

    pub(super) async fn publish(&mut self) -> Result<Value> {
        let request = required(self.args, "requestId")?;
        if request.encode_utf16().count() > 128 || request.chars().any(char::is_control) {
            return Err(invalid("invalid requestId"));
        }
        let channel = self.args["channel"].as_str().unwrap_or(DEFAULT_CHANNEL);
        let tasks: Vec<Row> = serde_json::from_value(self.args["tasks"].clone())?;
        let names = tasks.iter().map(|r| r.key.clone()).collect::<Vec<_>>();
        let digest = key(&[channel, &serde_json::to_string(&tasks)?]);
        let plan_key = key(&[self.session, request]);
        if let Some(plan) = self.journal.plans.get(&plan_key) {
            if plan.digest != digest {
                return Err(invalid("requestId already refers to a different plan"));
            }
            if plan.pending.is_none() {
                return self.receipt(channel, request, &names).await;
            }
        }
        if !self.journal.plans.contains_key(&plan_key) {
            if channel.len() > 2048
                || !channel.split('/').all(|part| {
                    part.as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphanumeric)
                        && part.bytes().all(|c| {
                            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_')
                        })
                })
            {
                return Err(invalid("invalid channel path"));
            }
            let rows = self.compile(request, tasks).await?;
            self.journal.plans.insert(
                plan_key.clone(),
                Plan {
                    digest,
                    dispatch: Dispatch::Open,
                    pending: Some(Pending {
                        session: self.session.to_owned(),
                        channel: channel.to_owned(),
                        request: request.to_owned(),
                        rows,
                    }),
                },
            );
            self.files.write(&self.journal).await?;
        }
        let result = self.finish_batches(&plan_key).await?;
        reply(request, &names, result)
    }

    pub(super) async fn resume_batches(&mut self) -> Result<()> {
        let plans = self
            .journal
            .plans
            .iter()
            .filter(|(_, plan)| {
                plan.pending
                    .as_ref()
                    .is_some_and(|p| p.session == self.session)
            })
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in plans {
            self.finish_batches(&id).await?;
        }
        Ok(())
    }

    async fn finish_batches(&mut self, plan_key: &str) -> Result<HashMap<String, Value>> {
        let plan = self
            .journal
            .plans
            .get_mut(plan_key)
            .ok_or_else(|| invalid("missing plan"))?;
        let pending = plan
            .pending
            .as_ref()
            .ok_or_else(|| invalid("missing plan intent"))?;
        let Pending {
            rows,
            channel,
            request,
            ..
        } = pending;
        let mut ids = HashMap::new();
        let mut result = HashMap::new();
        for (index, chunk) in rows.chunks(BATCH).enumerate() {
            let mut batch = chunk.to_vec();
            for row in &mut batch {
                for dep in row["needs"].as_array_mut().into_iter().flatten() {
                    if let Some(id) = dep["key"].as_str().and_then(|k| ids.get(k)) {
                        *dep = Value::String(String::clone(id));
                    }
                }
            }
            // Same key + same normalized rows retrieves rs-board's durable receipt.
            let batch_id = format!("peri-{plan_key}-{index}");
            let payload = json!({"channel":channel,"id":batch_id,"tasks":batch});
            let mut ack = self.client.send("/tasks/batch", payload).await?;
            let roots: Vec<Message> = serde_json::from_value(ack["tasks"].take())?;
            if roots.len() != chunk.len() {
                return Err(invalid("incomplete batch receipt"));
            }
            for (row, root) in chunk.iter().zip(roots) {
                let name = label(&root, KEY);
                if row["key"] != name
                    || label(&root, SESSION) != self.session
                    || label(&root, PLAN) != request
                {
                    return Err(invalid("batch receipt does not match plan"));
                }
                ids.insert(name.to_owned(), root.id.clone());
                result.insert(name.to_owned(), project(&root, 0)?);
            }
        }
        plan.pending = None;
        self.files.write(&self.journal).await?;
        Ok(result)
    }

    async fn receipt(&self, channel: &str, request: &str, names: &[String]) -> Result<Value> {
        let mut result = HashMap::new();
        for row in self.list(rs_board::TaskQuery::new(channel)).await? {
            let root = &row.message;
            if label(root, SESSION) == self.session && label(root, PLAN) == request {
                result.insert(label(root, KEY).to_owned(), project(root, row.replies)?);
            }
        }
        reply(request, names, result)
    }

    // The plan-level stop is durable before the first SDK cancellation.
    // Finish interrupted cancellations on the owner's first poll after restart.
    pub(super) async fn finish_cancellations(&mut self, rows: &mut [TaskSummary]) -> Result<()> {
        if !self
            .journal
            .plans
            .values()
            .any(|plan| matches!(plan.dispatch, Dispatch::Canceling(_)))
        {
            return Ok(());
        }
        let mut stopped = std::collections::HashSet::new();
        for row in rows {
            let root = &row.message;
            if label(root, SESSION) != self.session {
                continue;
            }
            let key = Journal::plan_id(root);
            let Some(Plan {
                dispatch: Dispatch::Canceling(reason),
                ..
            }) = self.journal.plans.get(&key)
            else {
                continue;
            };
            stopped.insert(key);
            let task = meta(root)?;
            if task.state != TaskState::Completed {
                let id = root.id.clone();
                if task.state != TaskState::Canceled {
                    row.message = self.client.cancel_task(&id, reason).await?;
                }
                self.journal.revoke(&id);
            }
        }
        if !stopped.is_empty() {
            for key in stopped {
                if let Some(plan) = self.journal.plans.get_mut(&key) {
                    plan.dispatch = Dispatch::Canceled;
                }
            }
            self.files.write(&self.journal).await?;
        }
        Ok(())
    }

    async fn cancel_plan(&mut self, root: &Message) -> Result<Value> {
        let reason = required(self.args, "reason")?;
        if reason.contains('\0') || reason.encode_utf16().count() > 1000 {
            return Err(invalid("invalid cancellation reason"));
        }
        let key = Journal::plan_id(root);
        let plan = self
            .journal
            .plans
            .get_mut(&key)
            .ok_or_else(|| invalid("missing plan"))?;
        if matches!(plan.dispatch, Dispatch::Open | Dispatch::Paused) {
            plan.dispatch = Dispatch::Canceling(reason.to_owned());
            self.files.write(&self.journal).await?;
        }
        let mut rows = self.list(TaskQuery::default()).await?;
        self.finish_cancellations(&mut rows).await?;
        let mut canceled = 0;
        let mut completed = 0;
        for row in rows {
            if Journal::plan_id(&row.message) == key {
                match meta(&row.message)?.state {
                    TaskState::Completed => completed += 1,
                    TaskState::Canceled => canceled += 1,
                    _ => return Err(invalid("cancellation incomplete")),
                }
            }
        }
        Ok(json!({"planId":label(root, PLAN), "canceled":canceled, "completed":completed}))
    }

    pub(super) async fn control(&mut self) -> Result<Value> {
        let root = self.owned().await?;
        let id = &root.id;
        if !self.journal.published(&root) {
            return Err(invalid("plan has not finished publishing"));
        }
        let action = required(self.args, "action")?;
        if action == "cancelPlan" {
            return self.cancel_plan(&root).await;
        }
        if self.journal.canceled(&root) {
            return Err(invalid("plan was canceled"));
        }
        let updated = match action {
            "assign" => {
                if meta(&root)?.state == TaskState::Claimed {
                    return Err(invalid("release the current lease before reassigning"));
                }
                let target = match self.args.get("for") {
                    Some(Value::Null) => None,
                    Some(Value::String(p)) => Some(self.target(p)?),
                    _ => return Err(invalid("assign requires a profile or null for pool")),
                };
                self.client.assign_task(id, target.as_deref()).await?
            }
            "block" => {
                self.client
                    .block_task(id, required(self.args, "reason")?)
                    .await?
            }
            "unblock" if meta(&root)?.state == TaskState::Blocked => {
                self.client.unblock_task(id).await?
            }
            "unblock" => return Err(invalid("only a blocked task can be unblocked")),
            "reopen" if meta(&root)?.state == TaskState::Failed => {
                self.client.reopen_task(id).await?
            }
            "reopen" => return Err(invalid("only a failed task can be reopened")),
            "cancel" => {
                self.client
                    .cancel_task(id, required(self.args, "reason")?)
                    .await?
            }
            "needs" => {
                let needs: Vec<String> = serde_json::from_value(self.args["needs"].clone())?;
                if needs.len() > MAX_NEEDS {
                    return Err(invalid("too many dependencies"));
                }
                for id in &needs {
                    self.validate_dependency(id).await?;
                }
                let refs = needs.iter().map(String::as_str).collect::<Vec<_>>();
                self.client.set_task_needs(id, &refs).await?
            }
            "pause" | "resume" => {
                let plan = self
                    .journal
                    .plans
                    .get_mut(&Journal::plan_id(&root))
                    .ok_or_else(|| invalid("plan is missing"))?;
                plan.dispatch = if action == "pause" {
                    Dispatch::Paused
                } else {
                    Dispatch::Open
                };
                self.files.write(&self.journal).await?;
                return Ok(
                    json!({"taskId":id, "planId":label(&root,PLAN),"paused":action=="pause"}),
                );
            }
            _ => return Err(invalid("unsupported BoardControl action")),
        };
        if matches!(action, "block" | "unblock" | "cancel") && self.journal.revoke(id) {
            self.files.write(&self.journal).await?;
        }
        self.project_status(&updated, 0)
    }
}

fn reply(request: &str, names: &[String], mut by_key: HashMap<String, Value>) -> Result<Value> {
    let tasks = names
        .iter()
        .map(|name| {
            by_key
                .remove(name)
                .ok_or_else(|| invalid("missing published task"))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"requestId":request,"tasks":tasks}))
}
