//! A session gets a view. The project owns a database scope and background worker.
use crate::domain::{Domain, DomainError};
use crate::factory::Factory;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Weak,
    },
};
use tokio::sync::{watch, Mutex};
use uuid::Uuid;

pub(crate) type Result<T> = std::result::Result<T, DomainError>;
pub(crate) fn invalid(reason: impl Into<String>) -> DomainError {
    DomainError::Policy(reason.into())
}

#[derive(Clone)]
pub struct BoardInstanceInput(pub(crate) Arc<Binding>);

pub(crate) struct Binding {
    root: PathBuf,
    storage: Option<PathBuf>,
    pub session: String,
    token: String,
    closed: AtomicBool,
    view: Mutex<Option<Arc<Project>>>,
}

impl Binding {
    pub(crate) fn ensure_open(&self) -> Result<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(invalid("board view is closed"));
        }
        Ok(())
    }
}

pub(crate) struct Project {
    slot: Arc<ProjectSlot>,
    pub domain: Domain,
    pub updates: watch::Sender<u64>,
    pub state: Mutex<State>,
}

/// Single computation point for the Board's canonical workspace root, private
/// data directory and stable board id. Project opening and window/wake lock
/// paths must both derive from this value.
pub(crate) struct BoardScope {
    pub(crate) data: PathBuf,
    pub(crate) board_id: String,
    pub(crate) session: String,
}

pub(crate) struct State {
    pub factory: Factory,
    // Historical questions have no task lease. Keep them in the same
    // employee budget as normal assignments without serializing by task kind.
    answers: HashMap<String, (String, Weak<Binding>)>,
}

impl State {
    pub fn answering(&mut self) -> Vec<String> {
        // A canceled MCP response can leave an in-memory reservation after a
        // durable answer. Reconcile it with the refreshed delivery queue.
        self.answers
            .retain(|_, (id, view)| view.strong_count() > 0 && self.factory.is_pending(id));
        self.answers.keys().cloned().collect()
    }

    pub fn reserve_answer(&mut self, actor: &str, id: &str, view: &Arc<Binding>) -> bool {
        let seat = self
            .answers
            .entry(actor.to_owned())
            .or_insert_with(|| (id.to_owned(), Arc::downgrade(view)));
        seat.0 == id && seat.1.ptr_eq(&Arc::downgrade(view))
    }

    pub fn release_answer(&mut self, view: &Arc<Binding>, id: Option<&str>) {
        self.answers.retain(|_, (message, owner)| {
            !owner.ptr_eq(&Arc::downgrade(view)) || id.is_some_and(|v| message != v)
        });
    }
}

impl Project {
    async fn open(slot: Arc<ProjectSlot>, path: &Path, board_id: &str) -> Result<Arc<Self>> {
        let domain = Domain::bind(path, board_id).await?;
        let factory = Factory::open(&domain).await?;
        let updates = domain.updates();
        Ok(Arc::new(Project {
            slot,
            domain,
            updates,
            state: Mutex::new(State {
                factory,
                answers: HashMap::new(),
            }),
        }))
    }
}

type ProjectSlot = Mutex<Weak<Project>>;
type Projects = HashMap<(PathBuf, String), Weak<ProjectSlot>>;
static PROJECTS: LazyLock<Mutex<Projects>> = LazyLock::new(Mutex::default);

impl fmt::Debug for BoardInstanceInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoardInstanceInput")
            .field("session", &self.0.session)
            .finish_non_exhaustive()
    }
}

impl BoardInstanceInput {
    /// Only the host chooses the workspace and the consumer identity.
    #[must_use]
    pub fn new(root: PathBuf, session_id: String) -> Self {
        Self::with_storage(root, session_id, dirs::home_dir().map(|p| p.join(".peri")))
    }

    /// Host/test entry point with an explicit private Board data directory.
    /// Production hosts use [`Self::new`]; tests isolate storage under a temp dir.
    #[must_use]
    pub fn with_storage(root: PathBuf, session: String, storage: Option<PathBuf>) -> Self {
        Self(Arc::new(Binding {
            root,
            storage,
            session,
            token: Uuid::new_v4().to_string(),
            closed: AtomicBool::new(false),
            view: Mutex::default(),
        }))
    }

    #[must_use]
    pub fn consumer_token(&self) -> String {
        self.0.token.clone()
    }

    pub(crate) async fn scope(&self) -> Result<BoardScope> {
        let data = self
            .0
            .storage
            .as_ref()
            .ok_or_else(|| invalid("board requires a private data directory"))?;
        if self.0.session.trim().is_empty() || !self.0.root.is_absolute() {
            return Err(invalid(
                "board requires a local workspace and a bound session",
            ));
        }
        let root = tokio::fs::canonicalize(&self.0.root).await?;
        if !tokio::fs::metadata(&root).await?.is_dir() {
            return Err(invalid("board workspace must be a directory"));
        }
        // Workers may inspect the whole project, including hidden files. Never
        // allow a project view to include the private store or its receipts.
        prepare_private_dir(data).await?;
        let data = tokio::fs::canonicalize(data).await?;
        if data.starts_with(&root) {
            return Err(invalid(
                "choose a workspace separate from the private Board directory",
            ));
        }
        let digest = Sha256::digest(root.as_os_str().as_encoded_bytes());
        Ok(BoardScope {
            data,
            board_id: hex::encode(digest),
            session: self.0.session.clone(),
        })
    }

    pub(crate) async fn project(&self) -> Result<Arc<Project>> {
        let mut view = self.0.view.lock().await;
        self.0.ensure_open()?;
        if let Some(project) = view.as_ref() {
            return Ok(project.clone());
        }
        let scope = self.scope().await?;
        let key = (scope.data.join("board.sqlite"), scope.board_id);
        // Keep SQLite waits and worker shutdown outside the global map lock.
        let slot = {
            let mut projects = PROJECTS.lock().await;
            projects.retain(|_, weak| weak.strong_count() > 0);
            let entry = projects.entry(key.clone()).or_default();
            entry.upgrade().unwrap_or_else(|| {
                let slot = Arc::new(ProjectSlot::default());
                *entry = Arc::downgrade(&slot);
                slot
            })
        };
        let mut current = slot.lock().await;
        let project = match current.upgrade() {
            Some(project) if project.domain.running() => project,
            _ => {
                let project = Project::open(slot.clone(), &key.0, &key.1).await?;
                *current = Arc::downgrade(&project);
                project
            }
        };
        *view = Some(project.clone());
        Ok(project)
    }

    pub(crate) async fn close(&self) -> Result<()> {
        // Losing the response must not strand a session or employee reservation.
        let input = self.clone();
        tokio::spawn(async move { input.close_view().await }).await?
    }

    async fn close_view(&self) -> Result<()> {
        let mut view = self.0.view.lock().await;
        self.0.closed.store(true, Ordering::Release);
        if let Some(project) = view.take() {
            let mut state = project.state.lock().await;
            state.release_answer(&self.0, None);
            drop(state);
            let mut current = project.slot.lock().await;
            if Arc::strong_count(&project) == 1 {
                if current.ptr_eq(&Arc::downgrade(&project)) {
                    *current = Weak::new();
                }
                project.domain.shutdown().await?;
            }
        }
        Ok(())
    }
}

pub(crate) async fn prepare_private_dir(dir: &Path) -> Result<()> {
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(dir).await?;
    if tokio::fs::symlink_metadata(dir).await?.is_symlink() {
        return Err(invalid("board data directory must not be a symbolic link"));
    }
    Ok(())
}

/// Synchronous twin used by non-blocking window lock allocation.
pub(crate) fn prepare_private_dir_sync(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    if std::fs::symlink_metadata(dir)?.is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "board data directory must not be a symbolic link",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "input_test.rs"]
mod tests;
