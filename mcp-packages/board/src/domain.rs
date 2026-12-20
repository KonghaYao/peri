//! One logical Board per workspace. Credentials and SDK commands share a
//! short, synchronous transaction on the same database connection.
mod commands;
mod delegation;
mod journal;
mod leases;
mod plan;
mod query;
mod results;
mod routing;

use crate::storage::{Owner, PeriSqliteBackend, PeriTx, RENEW_INTERVAL};
use commands::TxClient;
use journal::Journal;
pub(crate) use journal::SCHEMA;
pub(crate) use results::is_paged;
pub use routing::{actors_conflict, is_read_only_kind};
use rs_board::{BoardError, Client, Commands, EmbeddedBoard, Message, Task, Worker};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{cell::RefCell, path::Path, sync::Arc};
use tokio::{
    sync::{oneshot, Mutex},
    task::{spawn_blocking, JoinHandle},
};

pub(crate) const PRINCIPAL: &str = "local:user:peri";
const SESSION: &str = "peri.session";
const PLAN: &str = "plan";
const KEY: &str = "peri.key";
const DEFAULT_CHANNEL: &str = "work";
/// Delivery text stays below the 64 KiB SystemReminder body limit after the
/// agent-side header wraps it. Longer result or reason bodies become a
/// BoardStatus pointer instead of embedding an oversized body.
pub(crate) const MAX_DELIVERY_TEXT_BYTES: usize = 60 * 1024;

#[derive(Debug, thiserror::Error)]
pub(crate) enum DomainError {
    #[error("{0}")]
    Policy(String),
    #[error("rs-board: {0}")]
    Sdk(#[from] rs_board::Error),
    #[error("rs-board: {0}")]
    Board(#[from] BoardError),
    #[error("board database: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("board data: {0}")]
    Data(#[from] serde_json::Error),
    #[error("board storage: {0}")]
    Storage(#[from] std::io::Error),
    #[error("board operation: {0}")]
    Join(#[from] tokio::task::JoinError),
    #[error("board receipts changed concurrently")]
    ReceiptsChanged,
}

pub(crate) type Result<T> = std::result::Result<T, DomainError>;

pub(crate) fn invalid(reason: impl Into<String>) -> DomainError {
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
    board: EmbeddedBoard<PeriSqliteBackend>,
    gate: Arc<Mutex<Option<Background>>>,
}

struct Background {
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<()>>,
}

// A different workspace can temporarily hold SQLite's single writer slot.
// Never replay a host command. Renewal is a fenced, idempotent SQL update.
async fn renew(owner: &Owner) -> Result<()> {
    let mut retries = 3;
    loop {
        let lease = owner.clone();
        let result = spawn_blocking(move || lease.renew()).await?;
        match result {
            Err(DomainError::Database(ref error))
                if retries > 0
                    && matches!(
                        error.sqlite_error_code(),
                        Some(
                            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                        )
                    ) =>
            {
                retries -= 1;
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
            other => return other,
        }
    }
}

// Dropping the last view closes the stop channel even if BoardClose never arrived.
// The worker holds the backend alive until any in-flight operation has drained.
async fn supervise(worker: Worker, owner: Owner, mut stop: oneshot::Receiver<()>) -> Result<()> {
    let result = loop {
        tokio::select! {
            biased;
            _ = &mut stop => break Ok(()),
            _ = tokio::time::sleep(RENEW_INTERVAL) => {
                if let Err(error) = renew(&owner).await {
                    tracing::error!(%error, "Board owner renewal failed, stopping the project worker");
                    break Err(error);
                }
            }
        }
    };
    let stopped = worker.shutdown().await;
    let released = spawn_blocking(move || owner.release()).await?;
    stopped?;
    released?;
    result
}

impl Domain {
    #[cfg(test)]
    pub(crate) async fn open(dir: &Path) -> Result<Self> {
        Self::bind(&dir.join("board.sqlite"), "test").await
    }

    pub(crate) async fn bind(path: &Path, board_id: &str) -> Result<Self> {
        let path = path.to_owned();
        let id = board_id.to_owned();
        let backend = spawn_blocking(move || PeriSqliteBackend::open(&path, &id)).await??;
        let owner = backend.owner();
        let board = EmbeddedBoard::new(backend);
        let worker = board.local().start_background();
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(supervise(worker, owner, stopped));
        let gate = Arc::new(Mutex::new(Some(Background { stop, task })));
        Ok(Self { board, gate })
    }

    pub(crate) fn running(&self) -> bool {
        // A busy gate is an admitted operation or shutdown. Opening another
        // project handle is serialized with shutdown by the project slot.
        self.gate.try_lock().map_or(true, |gate| {
            gate.as_ref().is_some_and(|bg| !bg.task.is_finished())
        })
    }

    pub(crate) fn principal(&self) -> Client {
        Client::local_as(self.board.local(), PRINCIPAL, None)
    }

    pub(crate) fn client(&self, profile: &str) -> Client {
        Client::local_as(self.board.local(), PRINCIPAL, Some(profile))
    }

    pub(crate) async fn shutdown(&self) -> Result<()> {
        let mut open = self.gate.lock().await;
        if let Some(background) = open.take() {
            let _ = background.stop.send(());
            background.task.await??;
        }
        Ok(())
    }

    pub(crate) async fn transact<T: Send + 'static>(
        &self,
        run: impl FnOnce(&mut Commands<'_>, PeriTx<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let gate = Arc::clone(&self.gate).lock_owned().await;
        if gate.as_ref().is_none_or(|bg| bg.task.is_finished()) {
            return Err(invalid("board is closed or its project lease was lost"));
        }
        let board = self.board.clone();
        // Once admitted the transaction owns the gate, including when an MCP
        // response is dropped. Return the original typed error after rollback.
        spawn_blocking(move || {
            let _gate = gate;
            let mut failure = None;
            let outcome = board.transact(|commands, tx| {
                run(commands, tx).map_err(|error| {
                    failure = Some(error);
                    BoardError::new(500, "host_error", "Board transaction aborted")
                })
            });
            outcome.map_err(|error| failure.unwrap_or_else(|| error.into()))
        })
        .await?
    }

    pub(crate) async fn call(&self, name: &str, args: &Value, profile: &str) -> Result<Value> {
        let client = self.client(canonical(profile)?);
        let name = name.to_owned();
        let args = args.clone();
        self.transact(move |commands, host| {
            let commands = RefCell::new(commands);
            let execute =
                |request: &rs_board::core::Request| commands.borrow_mut().execute(request);
            let client = TxClient::new(client, &execute);
            let session = required(&args, "_session")?;
            // Large results can span many pages. Look up only the requested
            // attempt and its plan rather than reading the workspace journal.
            if name == "BoardStatus" && args["view"] == "result" {
                let root = client.owned(session, &args)?;
                return results::page(host, &root, &args);
            }
            let mut op = Operation {
                client,
                session,
                args: &args,
                journal: Journal::load(host)?,
                host,
            };
            let reply = match name.as_str() {
                "BoardPlan" => op.publish(),
                "BoardStatus" => op.status(),
                "BoardControl" => op.control(),
                "BoardPoll" => op.poll(),
                "BoardClaim" => op.claim(),
                "BoardRenew" | "BoardRelease" | "BoardResult" => op.update(&name),
                _ => Err(invalid("unsupported board operation")),
            }?;
            if name != "BoardStatus" {
                op.journal.save(host)?;
            }
            Ok(reply)
        })
        .await
    }
}

struct Operation<'a> {
    client: TxClient<'a>,
    session: &'a str,
    args: &'a Value,
    journal: Journal,
    host: PeriTx<'a>,
}

impl Operation<'_> {
    fn employees(&self) -> impl Iterator<Item = &str> {
        self.args["_employees"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
    }

    fn task(&self, id: &str) -> Result<Message> {
        self.client.task(id)
    }

    fn owned(&self) -> Result<Message> {
        self.client.owned(self.session, self.args)
    }
}

impl TxClient<'_> {
    fn task(&self, id: &str) -> Result<Message> {
        let root = self.thread_after(id, id, 1)?.message;
        if root.id != id || root.task.is_none() || root.deleted {
            return Err(invalid("expected a current task root"));
        }
        Ok(root)
    }

    fn owned(&self, session: &str, args: &Value) -> Result<Message> {
        let root = self.task(required(args, "taskId")?)?;
        if label(&root, SESSION) != session {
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

#[cfg(test)]
mod owner_tests {
    use super::*;
    use rs_board::Backend;
    use std::time::Duration;

    #[tokio::test]
    async fn renewal_retries_a_transient_writer_lock_but_rejects_a_stale_owner() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("board.sqlite");
        let mut backend = PeriSqliteBackend::open(&path, "test").unwrap();
        let owner = backend.owner();
        backend
            .transaction(|_, tx| {
                tx.db.busy_timeout(Duration::ZERO).unwrap();
                Ok(())
            })
            .unwrap();
        let other = rusqlite::Connection::open(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        // First renewal fails immediately. Drop the writer during the backoff.
        assert!(matches!(owner.renew(), Err(DomainError::Database(_))));
        let (result, ()) = tokio::join!(renew(&owner), async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            other.execute_batch("COMMIT").unwrap();
        });
        result.unwrap();
        other
            .execute("UPDATE boards SET generation=generation+1", [])
            .unwrap();
        assert!(matches!(renew(&owner).await, Err(DomainError::Board(_))));
    }
}
