//! Scheduler policy on top of rs-board snapshots. Poll only suggests candidates;
//! claiming recomputes all restrictions under the same project gate.
use super::{invalid, key, label, meta, profile_of, Operation, Result, PLAN, SESSION};
use rs_board::{Message, TaskQuery, TaskState, TaskSummary};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

const MAX_CONTRACTORS: usize = 16;

pub(super) fn review(kind: &str) -> bool {
    matches!(kind, "review" | "verification")
}

/// Board kinds that read the workspace without writing it. Unknown kinds are
/// treated as writers so a new label never silently becomes parallel.
pub fn is_read_only_kind(kind: &str) -> bool {
    matches!(
        kind,
        "investigation" | "research" | "review" | "verification"
    )
}

fn readonly(root: &Message) -> bool {
    is_read_only_kind(label(root, "kind"))
}

pub(super) fn employment(root: &Message) -> &'static str {
    if root.task.as_ref().is_some_and(|t| t.assignee.is_some())
        || label(root, "employment") == "employee"
    {
        "employee"
    } else {
        "contractor"
    }
}

#[derive(Default)]
pub(super) struct Capacity<'a> {
    employees: HashSet<&'a str>,
    contractors: usize,
    writers: usize,
    readers: usize,
    resources: HashSet<&'a str>,
    completed_by: HashMap<&'a str, &'a str>,
    uncertain: HashSet<&'a str>,
    canceled: HashSet<&'a str>,
}

impl<'a> Capacity<'a> {
    pub(super) fn snapshot(op: &'a Operation<'_>, rows: &'a [TaskSummary]) -> Result<Self> {
        let mut slots = Self::default();
        let attempts: HashMap<_, _> = op
            .journal
            .claims
            .values()
            .map(|entry| ((entry.task_id.as_str(), entry.epoch), entry))
            .collect();
        for row in rows {
            let root = &row.message;
            let task = meta(root)?;
            let latest = attempts.get(&(root.id.as_str(), task.epoch));
            match task.state {
                TaskState::Completed => {
                    if let Some(receipt) = latest {
                        slots.completed_by.insert(&root.id, &receipt.actor);
                    }
                }
                TaskState::Claimed => {
                    if let Some(claim) = &task.claim {
                        if employment(root) == "employee" {
                            slots.employees.insert(profile_of(&claim.actor));
                        } else {
                            slots.contractors += 1;
                        }
                        slots.resources.insert(label(root, "resource"));
                        if readonly(root) {
                            slots.readers += 1;
                        } else {
                            slots.writers += 1;
                        }
                    }
                }
                TaskState::Canceled => {
                    slots.canceled.insert(&root.id);
                }
                TaskState::Ready if latest.is_some_and(|r| !r.committed) => {
                    slots.uncertain.insert(&root.id);
                }
                _ => {}
            }
        }
        Ok(slots)
    }

    pub(super) fn recent(&self, profile: &str, rows: &'a [TaskSummary]) -> Vec<&'a Message> {
        let mut history: Vec<_> = rows
            .iter()
            .map(|r| &r.message)
            .filter(|m| self.completed_by.get(m.id.as_str()) == Some(&profile))
            .collect();
        history.sort_unstable_by_key(|m| std::cmp::Reverse(m.version));
        history.truncate(3);
        history
    }

    pub(super) fn actor(&self, op: &Operation<'_>, root: &Message) -> Result<Option<String>> {
        let task = meta(root)?;
        if label(root, SESSION) != op.session
            || task.state != TaskState::Ready
            || !op.journal.active(root)
        {
            return Err(invalid("task is not ready for this plan"));
        }
        if self.uncertain.contains(root.id.as_str()) {
            return Err(invalid("expired attempt needs side-effect reconciliation; block then explicitly unblock to retry"));
        }
        let answering = op.args["_answering"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if !readonly(root) && !answering.is_empty() {
            return Ok(None);
        }
        let candidate = if employment(root) == "employee" {
            let requested = task.assignee.as_deref().map(profile_of);
            let mut eligible = op
                .employees()
                .filter(|profile| {
                    requested.is_none_or(|p| p == *profile)
                        && (!review(label(root, "kind"))
                            || !task.needs.iter().any(|dep| {
                                self.completed_by
                                    .get(dep.as_str())
                                    .is_some_and(|other| other == profile)
                            }))
                })
                .peekable();
            if eligible.peek().is_none() {
                return Err(invalid(
                    "no eligible independent employee; reassign or add a member",
                ));
            }
            let Some(actor) =
                eligible.find(|p| !self.employees.contains(p) && !answering.iter().any(|v| v == p))
            else {
                return Ok(None);
            };
            actor.to_owned()
        } else {
            if self.contractors >= MAX_CONTRACTORS {
                return Ok(None);
            }
            format!("contractor/{}/{}", root.id, task.epoch + 1)
        };
        if self.writers > 0 || (self.readers > 0 && !readonly(root)) {
            return Ok(None);
        }
        let resource = label(root, "resource");
        if !resource.is_empty() && self.resources.contains(resource) {
            return Ok(None);
        }
        Ok(Some(candidate))
    }
}

impl Operation<'_> {
    pub(super) async fn poll(&mut self) -> Result<Value> {
        self.resume_batches().await?;
        self.finish_delegations().await?;
        let mut rows = self.list(TaskQuery::default()).await?;
        self.finish_cancellations(&mut rows).await?;
        self.reconcile_expired(&mut rows).await?;
        let capacity = Capacity::snapshot(self, &rows)?;
        let mut plans: BTreeMap<&str, Vec<&Message>> = BTreeMap::new();
        let mut tasks = Vec::new();
        let mut leases = Vec::new();
        let mut deliveries = Vec::new();
        let mut ready = false;
        for row in &rows {
            let root = &row.message;
            if label(root, SESSION) != self.session || !self.journal.published(root) {
                continue;
            }
            let task = meta(root)?;
            let plan = label(root, PLAN);
            if task.state == TaskState::Claimed {
                leases.push(json!({"taskId":root.id,"epoch":task.epoch}));
            }
            if !self.journal.notifiable(root) {
                continue;
            }
            let active = self.journal.active(root);
            plans.entry(plan).or_default().push(root);
            let issue = match task.state {
                TaskState::Ready if active => match capacity.actor(self, root) {
                    Ok(actor) => {
                        ready = true;
                        if let Some(actor) = actor {
                            tasks.push((
                                task.assignee.is_none(),
                                json!({
                                    "id":root.id,"kind":label(root,"kind"),"actor":actor,
                                    "employment":employment(root)
                                }),
                            ));
                        }
                        None
                    }
                    Err(reason) => Some(reason.to_string()),
                },
                TaskState::Waiting => task
                    .needs
                    .iter()
                    .find(|id| capacity.canceled.contains(id.as_str()))
                    .map(|id| {
                        format!(
                            "prerequisite #{id} canceled; update dependencies or cancel this task"
                        )
                    }),
                TaskState::Failed => task.reason.clone(),
                TaskState::Blocked => task.blocked.as_ref().map(|h| h.reason.clone()),
                TaskState::Canceled => {
                    Some(task.reason.clone().unwrap_or_else(|| "canceled".into()))
                }
                _ => None,
            };
            if let Some(reason) = issue {
                let id = key(&[
                    self.session,
                    &root.id,
                    &task.epoch.to_string(),
                    &root.version.to_string(),
                    task.state.as_str(),
                    &reason,
                ]);
                let text = format!(
                    "Board {plan} #{} {} · {}. Inspect the thread and resolve before continuing.",
                    root.id, task.state, reason
                );
                deliveries.push(json!({"id":id,"taskId":root.id,"text":text}));
            }
        }
        for (plan, roots) in plans {
            if roots.iter().all(|root| {
                root.task
                    .as_ref()
                    .is_some_and(|task| task.state == TaskState::Completed)
            }) {
                let mut covered = HashSet::new();
                let mut checks = 0;
                for root in &roots {
                    if review(label(root, "kind")) {
                        checks += 1;
                        covered.extend(meta(root)?.needs.iter().map(String::as_str));
                    }
                }
                let outstanding = roots
                    .iter()
                    .filter(|m| !readonly(m) && !covered.contains(m.id.as_str()))
                    .count();
                let id = key(&[self.session, plan, "finished"]);
                let text = format!("Board {plan} · {} tasks completed, {checks} independent checks, {outstanding} deliverables without a direct review. Inspect evidence and request missing checks before delivery.",roots.len());
                deliveries.push(json!({"id":id,"text":text}));
            }
        }
        tasks.sort_by_key(|(unassigned, _)| *unassigned);
        let tasks = tasks.into_iter().map(|(_, t)| t).collect::<Vec<_>>();
        Ok(
            json!({"tasks":tasks,"leases":leases,"active":ready||!leases.is_empty(),"deliveries":deliveries, "_writer":capacity.writers > 0,"_busy":capacity.employees}),
        )
    }
}
