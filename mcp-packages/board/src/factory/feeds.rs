//! Registration belongs to the project principal. Every employee follows the
//! same channel with their own inbox. Receipt IDs span all three event feeds.
use super::*;

#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct Feeds {
    pub(super) generation: u64,
    pub(super) joined: BTreeMap<String, u64>,
    pub(super) watches: BTreeMap<String, Subscription>,
    pub(super) inboxes: BTreeMap<String, u64>,
    // Journal one registration change before touching either native registry.
    pending: Option<Change>,
    pub(super) scan: std::collections::VecDeque<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Change {
    actor: String,
    previous: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Subscription {
    pub(super) channel: String,
    pub(super) since: u64,
}

impl Feeds {
    pub(super) fn watch(&mut self, actor: &str, channel: Option<&str>) -> Result<()> {
        let previous = self.watches.get(actor).map(|w| w.channel.clone());
        if previous.as_deref() == channel {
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
        self.pending = Some(Change {
            actor: actor.into(),
            previous,
        });
        Ok(())
    }
}

impl Factory {
    /// Retrying the registered channel, follow and unfollow is idempotent even
    /// if a crash interrupted the previous change before its receipt was saved.
    pub(super) async fn sync_feeds(&mut self, domain: &Domain) -> Result<()> {
        let feeds = &self.receipts.feeds;
        let Some(change) = &feeds.pending else {
            return Ok(());
        };
        let mut watch = json!({});
        for (actor, sub) in &feeds.watches {
            watch[actor] = json!({"tail":format!("{} --label peri.source",sub.channel)});
        }
        domain
            .principal()
            .send("/watchers", json!({"watch":watch}))
            .await?;
        let client = domain.client(&change.actor);
        if let Some(channel) = &change.previous {
            client
                .send("/me/inbox/unfollow", json!({"channel":channel}))
                .await?;
        }
        if let Some(sub) = feeds.watches.get(&change.actor) {
            client
                .send("/me/inbox/follow", json!({"channel":sub.channel}))
                .await?;
        }
        let mut next = self.receipts.clone();
        next.feeds.pending = None;
        self.save(next).await
    }

    pub(super) async fn start_inbox(domain: &Domain, actor: &str) -> Result<u64> {
        let client = domain.client(actor);
        // A new membership never revives items from an earlier membership.
        // Snapshot and tail come from the same atomic inbox read.
        let tail = client.get("/me/inbox?unread=1&limit=1").await?;
        field(&tail, "cursor")?
            .parse()
            .map_err(|_| invalid("invalid inbox tail"))
    }

    pub(super) async fn take_inboxes(
        domain: &Domain,
        next: &mut Receipts,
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
            let page = domain
                .client(actor)
                .get(&format!("/me/inbox/events?after={after}&wait=0"))
                .await?;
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
            next.feeds.inboxes.insert(actor.clone(), cursor);
            if cursor != after {
                next.feeds.scan.push_back(actor.clone());
            }
        }
        Ok(!batch.is_empty())
    }

    pub(super) async fn take_matches(
        &mut self,
        domain: &Domain,
        mut next: Receipts,
        dirty: bool,
    ) -> Result<()> {
        let hub = domain.principal();
        let matches = if next.feeds.watches.is_empty() {
            Vec::new()
        } else {
            let mut page = hub.get("/watchers/matches?limit=16&wait=0").await?;
            page["matches"]
                .as_array_mut()
                .map(std::mem::take)
                .ok_or_else(|| invalid("invalid watcher page"))?
        };
        for item in &matches {
            let actor = field(item, "watcher")?;
            if next.feeds.watches.contains_key(actor) && item["event"]["type"] == "message.posted" {
                let m: Message = serde_json::from_value(item["event"]["message"].clone())?;
                Self::stage(&mut next, &m);
            }
        }
        if dirty || !matches.is_empty() {
            self.save(next).await?;
        }
        // The lease stays local. Losing this ACK redelivers the same message
        // ID, which is deduplicated against pending and settled deliveries.
        for item in matches {
            let id = field(&item, "id")?;
            if let Err(error) = hub
                .send(
                    &format!("/watchers/matches/{id}/ack"),
                    json!({"lease":item["lease"]}),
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
}
