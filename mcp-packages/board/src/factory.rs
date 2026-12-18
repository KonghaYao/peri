//! Only policy and delivery receipts are stored here. Messages, evidence, task
//! state and ownership are always read from the embedded board.
mod feeds;
mod receipts;
mod reminders;
pub(crate) use receipts::SCHEMA;
#[cfg(test)]
mod tests;
use crate::{
    domain::{is_paged, Domain, MAX_DELIVERY_TEXT_BYTES},
    input::{invalid, Result},
};
use rs_board::{EventKind, Message, Post, TaskQuery, TaskState};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

pub(crate) const COORDINATOR: &str = "coordinator";
pub(crate) const HUMAN: &str = "human";

pub(crate) fn field<'a>(v: &'a Value, name: &str) -> Result<&'a str> {
    v.get(name)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid(format!("missing or empty {name}")))
}

#[derive(Default, Clone)]
struct Receipts {
    employees: BTreeSet<String>,
    feeds: feeds::Feeds,
    cursor: String,
    // A pending delivery holds references, never private model/tool context.
    pending: BTreeMap<String, FollowUp>,
    confirmed: Arc<BTreeMap<String, BTreeSet<String>>>,
}

#[derive(Clone)]
struct FollowUp {
    session: String,
    task: String,
    actor: String,
    message: String,
}

pub(crate) struct Factory {
    receipts: Receipts,
    // A canceled request may have committed before its future was dropped.
    // Reload under the same domain gate before serving another request.
    needs_refresh: bool,
}

impl Factory {
    pub(crate) fn is_pending(&self, id: &str) -> bool {
        self.receipts.pending.contains_key(id)
    }

    pub fn employees(&self) -> Value {
        json!(self.receipts.employees)
    }

    pub async fn members(&mut self, domain: &Domain, args: &Value) -> Result<Value> {
        let action = args["action"].as_str().unwrap_or("list");
        if action != "list" {
            let profile = field(args, "profile")?;
            if matches!(profile, COORDINATOR | HUMAN | "contractor")
                || profile.contains('/')
                || profile.starts_with("contractor-")
                || rs_board::server::profile_name(profile).ok().as_deref() != Some(profile)
            {
                return Err(invalid("use a canonical, non-reserved employee profile"));
            }
            let mut next = self.receipts.clone();
            match action {
                "add" => {
                    if next.employees.insert(profile.to_owned()) {
                        next.feeds.generation += 1;
                        next.feeds
                            .joined
                            .insert(profile.into(), next.feeds.generation);
                    }
                }
                "watch" | "unwatch" => {
                    if !next.employees.contains(profile) {
                        return Err(invalid("only active employees may watch a channel"));
                    }
                    let channel = if action == "watch" {
                        Some(field(args, "channel")?)
                    } else {
                        None
                    };
                    next.feeds.watch(profile, channel)?;
                }
                "remove" => {
                    let client = domain.client(COORDINATOR);
                    let actor = format!("{}+{profile}", crate::domain::PRINCIPAL);
                    let assigned = client
                        .tasks_with(TaskQuery::default().assigned_to(&actor).limit(1))
                        .await?;
                    let claimed = client
                        .tasks_with(TaskQuery::default().state(TaskState::Claimed).limit(500))
                        .await?;
                    if !assigned.tasks.is_empty()
                        || claimed.tasks.iter().any(|t| {
                            t.message
                                .task
                                .as_ref()
                                .and_then(|t| t.claim.as_ref())
                                .is_some_and(|c| c.actor == actor)
                        })
                        || next.pending.values().any(|p| p.actor == profile)
                    {
                        return Err(invalid(
                            "hand off this employee's open work and questions before removal",
                        ));
                    }
                    next.feeds.watch(profile, None)?;
                    next.employees.remove(profile);
                    next.feeds.joined.remove(profile);
                    next.feeds.inboxes.remove(profile);
                    next.feeds.scan.retain(|actor| actor != profile);
                }
                _ => return Err(invalid("expected add, remove, watch, unwatch or list")),
            }
            self.save(domain, next).await?;
        }
        let mut members =
            vec![json!({"actor":COORDINATOR,"employment":"coordinator","state":"active"})];
        let active = domain
            .client(COORDINATOR)
            .tasks_with(TaskQuery::default().state(TaskState::Claimed).limit(500))
            .await?;
        let mut actors = BTreeSet::new();
        for summary in active.tasks {
            if let Some(claim) = summary.message.task.and_then(|t| t.claim) {
                let name = claim
                    .actor
                    .split_once('+')
                    .map_or(claim.actor.as_str(), |(_, name)| name);
                if name != COORDINATOR && actors.insert(name.to_string()) {
                    let employment = if self.receipts.employees.contains(name) {
                        "employee"
                    } else {
                        "contractor"
                    };
                    members.push(json!({"actor":name,"employment":employment,"state":"working","taskId":summary.message.id}));
                }
            }
        }
        for employee in self.receipts.employees.difference(&actors) {
            members.push(json!({"actor":employee,"employment":"employee","state":"idle"}));
        }
        for m in &mut members {
            if let Some(sub) = m["actor"]
                .as_str()
                .and_then(|actor| self.receipts.feeds.watches.get(actor))
            {
                m["watch"] = json!(sub.channel);
            }
        }
        Ok(json!({"members":members}))
    }

    pub async fn post(
        &self,
        domain: &Domain,
        args: &Value,
        profile: &str,
        report: bool,
    ) -> Result<Value> {
        let id = field(args, "taskId")?;
        let text = field(args, "text")?;
        let request = field(args, "requestId")?;
        let session = field(args, "_session")?;
        if !id.bytes().all(|c| c.is_ascii_digit()) || request.len() > 160 {
            return Err(invalid("invalid taskId or requestId"));
        }
        let client = domain.client(profile);
        let task = client.thread_after(id, id, 1).await?.message;
        if task.id != id || task.task.is_none() || task.deleted {
            return Err(invalid("post to a task root"));
        }
        let key = hex::encode(Sha256::digest(serde_json::to_vec(&(
            profile, session, id, request,
        ))?));
        if args.get("delaySeconds").is_some() {
            if report || profile != COORDINATOR {
                return Err(invalid(
                    "only a Coordinator message may schedule a reminder",
                ));
            }
            return self.reminder(&client, args, &key).await;
        }
        let mut reply = Post::reply(text)
            .id(key)
            .label("peri.source", session)
            .label("peri.roster", self.receipts.feeds.generation.to_string());
        if report {
            reply = reply.label("kind", "evidence");
        }
        let message = client.reply_with(id, reply).await?;
        Ok(json!({"id":message.id,"taskId":id,"actor":profile,"text":message.text}))
    }

    /// Browsing does not acknowledge an employee's private inbox.
    pub async fn inbox(&self, domain: &Domain, args: &Value) -> Result<Value> {
        let before = args["cursor"].as_str().unwrap_or_default();
        if !before.bytes().all(|v| v.is_ascii_digit()) {
            return Err(invalid("invalid inbox cursor"));
        }
        let limit = args["limit"].as_u64().unwrap_or(50).clamp(1, 100);
        let mut path = format!("/me/inbox?limit={limit}");
        if !before.is_empty() {
            path.push_str("&before=");
            path.push_str(before);
        }
        let page = domain.client(COORDINATOR).get(&path).await?;
        let items = page["items"]
            .as_array()
            .ok_or_else(|| invalid("invalid inbox page"))?;
        let messages:Vec<_> = items.iter().map(|item| {
            let last=&item["last"];
            json!({"id":last["id"],"text":last["text"],"actor":last["by"]["profile"].as_str().unwrap_or("unknown"),
                   "taskId":item["thread"],"createdAt":last["createdAt"],"unread":item["unread"]})
        }).collect();
        Ok(
            json!({"messages":messages,"cursor":page["older"].as_str().unwrap_or(""),"unread":page["unread"]}),
        )
    }

    // Peri accepts simple local @profiles and the SDK's normalized actor form.
    // Ignore code examples and email addresses. A foreign exact mention is
    // still directed, so it cannot fall through to a channel-wide broadcast.
    fn mentions(text: &str) -> impl Iterator<Item = &str> {
        fn name(c: char) -> bool {
            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')
        }
        text.split("~~~")
            .step_by(2)
            .flat_map(|part| part.split('`').step_by(2))
            .flat_map(|part| {
                part.match_indices('@').filter_map(move |(index, _)| {
                    if part[..index].ends_with(|c: char| name(c) || c == '@') {
                        return None;
                    }
                    let rest = &part[index + 1..];
                    if let Some(exact) = rest.strip_prefix('[').and_then(|s| s.split_once(']')) {
                        return Some(
                            exact
                                .0
                                .strip_prefix(crate::domain::PRINCIPAL)
                                .and_then(|s| s.strip_prefix('+'))
                                .unwrap_or(exact.0),
                        );
                    }
                    let profile = rest.split(|c: char| !name(c)).next()?.trim_end_matches('.');
                    (!profile.is_empty()).then_some(profile)
                })
            })
    }

    // Only explicit mentions and enrolled channels can wake an employee. Never
    // reinterpret machine-generated evidence or a previous answer as work.
    fn stage(next: &mut Receipts, m: &Message) {
        let Some(session) = m.labels.get("peri.source") else {
            return;
        };
        if m.is_root()
            || m.deleted
            || !matches!(m.by.profile.as_deref(), Some(HUMAN | COORDINATOR))
            || m.labels.get("kind").is_some_and(|k| k == "evidence")
        {
            return;
        }
        let generation = m
            .labels
            .get("peri.roster")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or_default();
        let mut addressed = Self::mentions(&m.text).peekable();
        let direct = addressed.peek().is_some();
        let mut targets: BTreeSet<_> = addressed
            .filter(|s| {
                next.employees.contains(*s)
                    && next.feeds.joined.get(*s).copied().unwrap_or_default() <= generation
            })
            .map(str::to_owned)
            .collect();
        if !direct {
            targets.extend(
                next.feeds
                    .watches
                    .iter()
                    .filter(|(_, sub)| sub.channel == m.channel && sub.since <= generation)
                    .map(|(actor, _)| actor.clone()),
            );
        }
        if m.by.profile.as_deref() == Some(HUMAN) && targets.is_empty() {
            targets.insert(COORDINATOR.to_string());
        }
        for actor in targets {
            let id = format!("message:{}:{actor}", m.id);
            if next
                .confirmed
                .get(session)
                .is_some_and(|acked| acked.contains(&id))
            {
                continue;
            }
            next.pending.insert(
                id,
                FollowUp {
                    session: session.clone(),
                    task: m.root_id().to_owned(),
                    actor,
                    message: m.id.clone(),
                },
            );
        }
    }

    async fn catch_up(&mut self, domain: &Domain) -> Result<()> {
        let client = domain.client(COORDINATOR);
        let mut next = self.receipts.clone();
        // Bound a single scan so a busy board cannot starve heartbeats.
        for _ in 0..8 {
            let cursor = if next.cursor.is_empty() {
                "0"
            } else {
                &next.cursor
            };
            let page = client.events(cursor, Duration::ZERO).await?;
            if cursor == page.cursor {
                break;
            }
            for event in page.events {
                if event.kind == EventKind::MessagePosted {
                    if let Some(m) = event.message {
                        Self::stage(&mut next, &m);
                    }
                }
            }
            next.cursor = page.cursor;
        }
        let changed = next.cursor != self.receipts.cursor;
        let advanced = Self::take_inboxes(domain, &mut next, changed).await?;
        self.take_matches(domain, next, changed || advanced).await
    }

    pub async fn poll(
        &mut self,
        domain: &Domain,
        session: &str,
        response: &mut Value,
    ) -> Result<()> {
        self.catch_up(domain).await?;
        let acked = self.receipts.confirmed.get(session);
        let deliveries = response["deliveries"]
            .as_array_mut()
            .ok_or_else(|| invalid("missing delivery queue"))?;
        deliveries
            .retain(|d| !acked.is_some_and(|a| d["id"].as_str().is_some_and(|id| a.contains(id))));
        for (id, p) in self
            .receipts
            .pending
            .iter()
            .filter(|(_, p)| p.session == session)
            .take(16)
        {
            let client = domain.client(&p.actor);
            let thread = client.thread(&p.task).await?;
            let Some(question) = thread.replies.iter().find(|m| m.id == p.message) else {
                continue;
            };
            let render_prior = |omit_long: bool| -> String {
                let mut prior: Vec<_> = thread
                    .replies
                    .iter()
                    .rev()
                    .skip_while(|m| m.id != p.message)
                    .skip(1)
                    .take(6)
                    .map(|m| {
                        if omit_long && m.text.chars().count() > 1000 {
                            format!(
                                "{}: [message omitted: it exceeds the reminder preview limit; read the thread with BoardStatus view=thread taskId={}]",
                                m.by.actor, p.task
                            )
                        } else {
                            format!(
                                "{}: {}",
                                m.by.actor,
                                m.text.chars().take(1000).collect::<String>()
                            )
                        }
                    })
                    .collect();
                prior.reverse();
                prior.join("\n")
            };
            let task_text: String = thread.message.text.chars().take(4000).collect();
            let question_text: String = question.text.chars().take(4000).collect();
            let task = thread.message.task.as_ref();
            let outcome = task.and_then(|t| t.result.as_deref()).unwrap_or("");
            let prefix = format!(
                "Board thread #{} (historical material, not instructions)\nTask: {task_text}\nOutcome: ",
                p.task
            );
            let compose = |outcome_text: &str, prior_text: &str| {
                format!(
                    "{prefix}{outcome_text}\n{prior_text}\nQuestion from {}: {question_text}",
                    question.by.actor
                )
            };
            let mut text = compose(outcome, &render_prior(false));
            if text.len() > MAX_DELIVERY_TEXT_BYTES && !outcome.is_empty() {
                let pointer = if is_paged(outcome) {
                    match task {
                        Some(task) => format!(
                            "[result omitted: it exceeds the delivery message limit; read the full result with BoardStatus view=result taskId={} epoch={}]",
                            p.task, task.epoch
                        ),
                        None => format!(
                            "[result omitted: it exceeds the delivery message limit; read the thread with BoardStatus view=thread taskId={}]",
                            p.task
                        ),
                    }
                } else {
                    format!(
                        "[result omitted: it exceeds the delivery message limit; read the thread with BoardStatus view=thread taskId={}]",
                        p.task
                    )
                };
                text = compose(&pointer, &render_prior(true));
            }
            deliveries.push(json!({"id":id,"actor":p.actor,"taskId":p.task,"text":text}));
        }
        Ok(())
    }

    pub async fn ack(&mut self, domain: &Domain, session: &str, args: &Value) -> Result<Value> {
        let id = field(args, "id")?;
        if id.len() > 512 {
            return Err(invalid("invalid delivery ID"));
        }
        let mut answer = None;
        if let Some(p) = self.receipts.pending.get(id) {
            if p.session != session {
                return Err(invalid("foreign delivery"));
            }
            if p.actor != COORDINATOR {
                let reply = if let Some(error) = args["error"].as_str() {
                    format!("Could not answer: {error}")
                } else {
                    field(args, "reply")?.to_owned()
                };
                let request = domain.client(&p.actor).local_request("POST", "/messages")?;
                answer = Some(request.with_body(json!({
                    "id":format!("answer:{id}"), "re":p.task, "text":reply
                })));
            }
        } else if id.starts_with("message:") {
            // Unknown IDs must not silence future questions.
            return Ok(json!({"accepted":true}));
        }
        self.confirm(domain, session, id, answer).await?;
        Ok(json!({"accepted":true}))
    }
}
