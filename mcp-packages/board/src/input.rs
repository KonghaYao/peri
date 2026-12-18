//! A session gets a view. The project owns the store, lock and deadline worker.
use crate::domain::{Domain, DomainError};
use crate::factory::Factory;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Weak},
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
    view: Mutex<View>,
}

#[derive(Default)]
struct View {
    closed: bool,
    project: Option<Arc<Project>>,
}

pub(crate) struct Project {
    pub domain: Domain,
    pub updates: watch::Sender<u64>,
    pub state: Mutex<State>,
}

pub(crate) struct State {
    pub factory: Factory,
    // Multiple ACP sessions share one project. Exclusive ownership is keyed by
    // session so reconnecting one plan cannot steal another plan's executor.
    owners: HashMap<String, Weak<Binding>>,
    // Historical questions have no task lease. Keep them in the same
    // employee budget as normal assignments without serializing by task kind.
    answers: HashMap<String, (String, Weak<Binding>)>,
}

impl State {
    pub fn answering(&mut self) -> Vec<String> {
        self.answers.retain(|_, (_, view)| view.strong_count() > 0);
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

    pub fn owns(&self, binding: &Arc<Binding>) -> bool {
        self.owners
            .get(&binding.session)
            .and_then(Weak::upgrade)
            .is_some_and(|owner| Arc::ptr_eq(&owner, binding))
    }

    // Before baseline and while disconnected, permit renewal/settlement but
    // never let an obsolete connection act after a replacement took ownership.
    pub fn check_generation(&self, binding: &Arc<Binding>) -> Result<()> {
        if self
            .owners
            .get(&binding.session)
            .and_then(Weak::upgrade)
            .is_some_and(|owner| !Arc::ptr_eq(&owner, binding))
        {
            return Err(invalid("board consumer generation conflict"));
        }
        Ok(())
    }

    pub fn ready(&mut self, binding: &Arc<Binding>, ready: bool) -> Result<()> {
        self.owners.retain(|_, owner| owner.strong_count() != 0);
        self.check_generation(binding)?;
        let key = &binding.session;
        if ready {
            self.owners.insert(key.clone(), Arc::downgrade(binding));
        } else {
            self.owners.remove(key);
        }
        Ok(())
    }
}

type Projects = HashMap<PathBuf, Weak<Project>>;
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
        Self::with_storage(
            root,
            session_id,
            dirs::home_dir().map(|p| p.join(".peri").join("boards")),
        )
    }

    pub(crate) fn with_storage(root: PathBuf, session: String, storage: Option<PathBuf>) -> Self {
        Self(Arc::new(Binding {
            root,
            storage,
            session,
            token: Uuid::new_v4().to_string(),
            view: Mutex::default(),
        }))
    }

    #[must_use]
    pub fn consumer_token(&self) -> String {
        self.0.token.clone()
    }

    pub(crate) async fn project(&self) -> Result<Arc<Project>> {
        let mut view = self.0.view.lock().await;
        if view.closed {
            return Err(invalid("board view is closed"));
        }
        if let Some(project) = &view.project {
            return Ok(project.clone());
        }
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
        if data.starts_with(&root) || root.starts_with(&data) {
            return Err(invalid(
                "choose a workspace separate from the private Board directory",
            ));
        }
        let digest = Sha256::digest(root.as_os_str().as_encoded_bytes());
        let dir = data.join(hex::encode(digest));
        let mut projects = PROJECTS.lock().await;
        projects.retain(|_, weak| weak.strong_count() > 0);
        let project = match projects.get(&dir).and_then(Weak::upgrade) {
            Some(project) => project,
            None => {
                let domain = Domain::open(&dir).await?;
                let factory = Factory::open(&dir).await?;
                let project = Arc::new(Project {
                    domain,
                    updates: watch::channel(0).0,
                    state: Mutex::new(State {
                        factory,
                        owners: HashMap::new(),
                        answers: HashMap::new(),
                    }),
                });
                projects.insert(dir, Arc::downgrade(&project));
                project
            }
        };
        view.project = Some(project.clone());
        Ok(project)
    }

    pub(crate) async fn close(&self) -> Result<()> {
        let mut view = self.0.view.lock().await;
        view.closed = true;
        if let Some(project) = view.project.take() {
            let mut state = project.state.lock().await;
            state.release_answer(&self.0, None);
            if state.owns(&self.0) {
                state.ready(&self.0, false)?;
            }
            drop(state);
            let mut projects = PROJECTS.lock().await;
            if Arc::strong_count(&project) == 1 {
                projects.retain(|_, p| !p.ptr_eq(&Arc::downgrade(&project)));
                project.domain.shutdown().await?;
            }
        }
        Ok(())
    }
}

async fn prepare_private_dir(dir: &Path) -> Result<()> {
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
