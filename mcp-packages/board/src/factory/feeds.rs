//! Registration belongs to the project principal. Every employee follows the
//! same channel with their own inbox. Receipt IDs span all three event feeds.
use super::*;

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Feeds {
    pub(super) generation: u64,
    pub(super) joined: BTreeMap<String, u64>,
    pub(super) watches: BTreeMap<String, Subscription>,
    pub(super) inboxes: BTreeMap<String, u64>,
    pub(super) scan: std::collections::VecDeque<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Subscription {
    pub(super) channel: String,
    pub(super) since: u64,
}

impl Feeds {
    pub(super) fn watch(&mut self, actor: &str, channel: Option<&str>) -> Result<()> {
        let previous = self.watches.get(actor).map(|w| w.channel.as_str());
        if previous == channel {
            return Ok(());
        }
        if let Some(channel) = channel {
            // A watcher tail is an expression. Never interpolate flags, globs
            // or quoted user input into one.
            let valid = channel.len() <= 512
                && channel.split('/').all(|part| {
                    part.starts_with(|c: char| c.is_ascii_alphanumeric())
                        && part.bytes().all(|b| {
                            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_')
                        })
                });
            if !valid || actor.len() > 32 || (previous.is_none() && self.watches.len() >= 64) {
                return Err(invalid("watch requires a simple channel, a profile of up to 32 characters and a free watcher slot"));
            }
            self.generation += 1;
            self.watches.insert(
                actor.into(),
                Subscription {
                    channel: channel.into(),
                    since: self.generation,
                },
            );
        } else {
            self.watches.remove(actor);
        }
        Ok(())
    }

    /// Establish each new employee's inbox baseline, the principal's watchers
    /// and the employee's follows in the same transaction as the roster.
    pub(super) fn apply_changes(
        &mut self,
        old: &Self,
        principal: &rs_board::Client,
        commands: &mut rs_board::Commands<'_>,
    ) -> Result<()> {
        for actor in self.joined.keys().filter(|a| !old.joined.contains_key(*a)) {
            let request = principal
                .as_profile(actor)
                .local_request("GET", "/me/inbox?unread=1&limit=1")?;
            let tail = commands.execute(&request)?;
            let cursor = field(&tail, "cursor")?
                .parse()
                .map_err(|_| invalid("invalid inbox tail"))?;
            self.inboxes.insert(actor.clone(), cursor);
        }
        if self.watches == old.watches {
            return Ok(());
        }
        let mut watch = json!({});
        for (actor, sub) in &self.watches {
            watch[actor] = json!({"tail":format!("{} --label peri.source",sub.channel)});
        }
        let register = principal
            .local_request("POST", "/watchers")?
            .with_body(json!({"watch":watch}));
        commands.execute(&register)?;
        for (before, after, path) in [
            (&old.watches, &self.watches, "/me/inbox/unfollow"),
            (&self.watches, &old.watches, "/me/inbox/follow"),
        ] {
            for (actor, sub) in before {
                if after.get(actor) != Some(sub) {
                    let request = principal
                        .as_profile(actor)
                        .local_request("POST", path)?
                        .with_body(json!({"channel":sub.channel}));
                    commands.execute(&request)?;
                }
            }
        }
        Ok(())
    }
}

impl Factory {
    fn local_read(
        client: &rs_board::Client,
        method: &str,
        path: &str,
        query: Value,
        commands: &mut rs_board::Commands<'_>,
    ) -> Result<Value> {
        let mut request = client.local_request(method, path)?;
        request.query = query;
        Ok(commands.execute(&request)?)
    }

    /// Read the project event log through the transaction-local command
    /// executor and stage discovered mentions on the fresh receipt baseline.
    pub(super) fn stage_events(
        principal: &rs_board::Client,
        next: &mut Receipts,
        commands: &mut rs_board::Commands<'_>,
    ) -> Result<()> {
        // Bound a single scan so a busy board cannot starve heartbeats.
        let mut cursor = if next.cursor.is_empty() {
            "0".to_owned()
        } else {
            next.cursor.clone()
        };
        let mut messages = Vec::new();
        let events = principal.as_profile(COORDINATOR);
        for _ in 0..8 {
            let page = Self::local_read(
                &events,
                "GET",
                "/events",
                json!({"after": cursor, "wait": "0"}),
                commands,
            )?;
            let page: rs_board::EventPage = serde_json::from_value(page)?;
            if cursor == page.cursor {
                break;
            }
            for event in page.events {
                if event.kind == EventKind::MessagePosted {
                    if let Some(message) = event.message {
                        messages.push(message);
                    }
                }
            }
            cursor = page.cursor;
        }
        for message in &messages {
            Self::stage(next, message);
        }
        next.cursor = receipts::max_cursor(&next.cursor, &cursor);
        Ok(())
    }

    /// Drain at most one bounded batch from the durable round-robin queue,
    /// reading each employee's private inbox inside the same transaction.
    pub(super) fn stage_inboxes(
        principal: &rs_board::Client,
        next: &mut Receipts,
        commands: &mut rs_board::Commands<'_>,
        changed: bool,
    ) -> Result<bool> {
        if changed {
            let waiting: BTreeSet<_> = next.feeds.scan.iter().cloned().collect();
            next.feeds
                .scan
                .extend(next.employees.difference(&waiting).cloned());
        }
        let batch: Vec<_> = next
            .feeds
            .scan
            .drain(..next.feeds.scan.len().min(8))
            .collect();
        for actor in &batch {
            let after = next.feeds.inboxes.get(actor).copied().unwrap_or(0);
            let page = Self::local_read(
                &principal.as_profile(actor),
                "GET",
                "/me/inbox/events",
                json!({"after": after.to_string(), "wait": "0"}),
                commands,
            )?;
            let cursor = field(&page, "cursor")?
                .parse::<u64>()
                .map_err(|_| invalid("invalid employee inbox cursor"))?;
            for event in page["events"]
                .as_array()
                .ok_or_else(|| invalid("invalid employee inbox page"))?
            {
                if event["type"] == "inbox.item" && event["change"] == "arrived" {
                    let last = &event["item"]["last"];
                    if last.is_object() {
                        Self::stage(next, &serde_json::from_value(last.clone())?);
                    }
                }
            }
            // Even an empty visible page may have advanced its private cursor.
            let cursor = after.max(cursor);
            next.feeds.inboxes.insert(actor.clone(), cursor);
            if cursor != after {
                next.feeds.scan.push_back(actor.clone());
            }
        }
        Ok(!batch.is_empty())
    }

    /// Pull native watcher matches into the fresh receipts and return the
    /// leases to acknowledge only after the transaction commits.
    pub(super) fn stage_matches(
        principal: &rs_board::Client,
        next: &mut Receipts,
        commands: &mut rs_board::Commands<'_>,
    ) -> Result<Vec<(String, Value)>> {
        if next.feeds.watches.is_empty() {
            return Ok(Vec::new());
        }
        let mut page = Self::local_read(
            principal,
            "GET",
            "/watchers/matches",
            json!({"limit": "16", "wait": "0"}),
            commands,
        )?;
        let matches = page["matches"]
            .as_array_mut()
            .map(std::mem::take)
            .ok_or_else(|| invalid("invalid watcher page"))?;
        let mut leases = Vec::with_capacity(matches.len());
        for item in &matches {
            let actor = field(item, "watcher")?;
            if next.feeds.watches.contains_key(actor) && item["event"]["type"] == "message.posted" {
                let message: Message = serde_json::from_value(item["event"]["message"].clone())?;
                Self::stage(next, &message);
            }
            leases.push((field(item, "id")?.to_owned(), item["lease"].clone()));
        }
        Ok(leases)
    }

    pub(super) async fn acknowledge_matches(
        domain: &Domain,
        leases: Vec<(String, Value)>,
    ) -> Result<()> {
        let hub = domain.principal();
        // The lease stays local. Losing this ACK redelivers the same message
        // ID, which is deduplicated against pending and settled deliveries.
        for (id, lease) in leases {
            if let Err(error) = hub
                .send(
                    &format!("/watchers/matches/{id}/ack"),
                    json!({"lease": lease}),
                )
                .await
            {
                if !matches!(error.code(), Some("no_match" | "stale_lease")) {
                    return Err(error.into());
                }
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) async fn take_inboxes(&mut self, domain: &Domain, changed: bool) -> Result<bool> {
        self.mutate(domain, move |principal, _loaded, next, commands, _tx| {
            Self::stage_inboxes(principal, next, commands, changed)
        })
        .await
    }

    #[cfg(test)]
    pub(super) async fn take_matches(&mut self, domain: &Domain) -> Result<()> {
        let leases = self
            .mutate(domain, |principal, _loaded, next, commands, _tx| {
                Self::stage_matches(principal, next, commands)
            })
            .await?;
        Self::acknowledge_matches(domain, leases).await
    }
}
