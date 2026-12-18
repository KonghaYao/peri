//! Project-local rs-board boundary. Only this module knows claim credentials.
//! The per-project lock covers policy checks, SDK operations and recovery receipts.
mod delegation;
mod journal;
mod leases;
mod plan;
mod query;
mod results;
mod routing;

pub(crate) use journal::save_private;
use journal::{Journal, ProjectFiles};
pub use routing::{actors_conflict, is_read_only_kind};
use rs_board::{Client, LocalBoard, Message, Task, Worker};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc};
use tokio::sync::Mutex;

pub(crate) const PRINCIPAL: &str = "local:user:peri";
const SESSION: &str = "peri.session";
const PLAN: &str = "plan";
const KEY: &str = "peri.key";
const DEFAULT_CHANNEL: &str = "work";

#[derive(Debug, thiserror::Error)]
pub(crate) enum DomainError {
    #[error("{0}")]
    Policy(String),
    #[error("rs-board: {0}")]
    Sdk(#[from] rs_board::Error),
    #[error("board data: {0}")]
    Data(#[from] serde_json::Error),
    #[error("board storage: {0}")]
    Storage(#[from] std::io::Error),
    #[error("board operation: {0}")]
    Join(#[from] tokio::task::JoinError),
}

type Result<T> = std::result::Result<T, DomainError>;

fn invalid(reason: impl Into<String>) -> DomainError {
    DomainError::Policy(reason.into())
}

fn required<'a>(body: &'a Value, key: &str) -> Result<&'a str> {
    body.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid(format!("{key} must be a nonempty string")))
}

fn canonical(profile: &str) -> Result<&str> {
    if rs_board::server::profile_name(profile).map_err(rs_board::Error::from)? != profile {
        return Err(invalid("profile must be canonical lowercase"));
    }
    Ok(profile)
}

fn actor_id(profile: &str) -> Result<String> {
    Ok(format!("{PRINCIPAL}+{}", canonical(profile)?))
}

fn profile_of(actor: &str) -> &str {
    actor.split_once('+').map_or(actor, |(_, profile)| profile)
}

fn key(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    hex::encode(digest.finalize())
}

fn meta(message: &Message) -> Result<&Task> {
    message
        .task
        .as_ref()
        .ok_or_else(|| invalid("expected a task root"))
}

fn label<'a>(message: &'a Message, name: &str) -> &'a str {
    message.labels.get(name).map_or("", String::as_str)
}

pub(crate) struct Domain {
    board: LocalBoard,
    files: Arc<ProjectFiles>,
    gate: Arc<Mutex<Option<Worker>>>,
}

impl Domain {
    pub(crate) async fn open(dir: &Path) -> Result<Self> {
        let files = Arc::new(ProjectFiles::open(dir).await?);
        let board = LocalBoard::open_sqlite(dir)
            .await
            .map_err(rs_board::Error::from)?;
        let gate = Arc::new(Mutex::new(Some(board.start_background())));
        Ok(Self { board, files, gate })
    }

    pub(crate) fn principal(&self) -> Client {
        Client::local_as(self.board.clone(), PRINCIPAL, None)
    }

    pub(crate) fn client(&self, profile: &str) -> Client {
        Client::local_as(self.board.clone(), PRINCIPAL, Some(profile))
    }

    pub(crate) async fn shutdown(&self) -> Result<()> {
        let mut open = self.gate.lock().await;
        if let Some(worker) = open.take() {
            worker.shutdown().await.map_err(rs_board::Error::from)?;
        }
        Ok(())
    }

    pub(crate) async fn call(&self, name: &str, args: &Value, profile: &str) -> Result<Value> {
        let gate = Arc::clone(&self.gate).lock_owned().await;
        if gate.is_none() {
            return Err(invalid("board is closed"));
        }
        let client = self.client(canonical(profile)?);
        let files = Arc::clone(&self.files);
        let name = name.to_owned();
        let args = args.clone();
        // A dropped MCP response must not cancel half a write. Once admitted, the
        // operation owns the guard until its receipt is durable. shutdown drains it.
        tokio::spawn(async move {
            let _gate = gate;
            let mut op = Operation {
                client,
                session: required(&args, "_session")?,
                args: &args,
                journal: files.read().await?,
                files: &files,
            };
            match name.as_str() {
                "BoardPlan" => op.publish().await,
                "BoardStatus" => op.status().await,
                "BoardControl" => op.control().await,
                "BoardPoll" => op.poll().await,
                "BoardClaim" => op.claim().await,
                "BoardRenew" | "BoardRelease" | "BoardResult" => op.update(&name).await,
                _ => Err(invalid("unsupported board operation")),
            }
        })
        .await?
    }
}

struct Operation<'a> {
    client: Client,
    session: &'a str,
    args: &'a Value,
    journal: Journal,
    files: &'a ProjectFiles,
}

impl Operation<'_> {
    fn employees(&self) -> impl Iterator<Item = &str> {
        self.args["_employees"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
    }

    async fn task(&self, id: &str) -> Result<Message> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid("expected a task ID"));
        }
        let root = self.client.thread_after(id, id, 1).await?.message;
        if root.id != id || root.task.is_none() || root.deleted {
            return Err(invalid("expected a current task root"));
        }
        Ok(root)
    }

    async fn owned(&self) -> Result<Message> {
        let root = self.task(required(self.args, "taskId")?).await?;
        if label(&root, SESSION) != self.session {
            return Err(invalid("task is owned by another session"));
        }
        Ok(root)
    }
}

#[cfg(test)]
#[path = "domain_test.rs"]
mod tests;

#[cfg(test)]
#[path = "domain_result_test.rs"]
mod result_tests;
