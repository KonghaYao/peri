use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqliteSynchronous};
use sqlx::{Row, SqlitePool};

use super::Problem;
use crate::bindings::{workspace_path, Binding, BindingsStore};
use crate::lifecycle::fs_guard::prepare_workspace;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS sandboxes (
    id TEXT PRIMARY KEY, workspace TEXT UNIQUE, profile TEXT NOT NULL, source TEXT,
    mode TEXT NOT NULL, phase TEXT NOT NULL, identity TEXT, runtime_owned INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX IF NOT EXISTS sandbox_directory_identity
    ON sandboxes(identity) WHERE identity IS NOT NULL;
CREATE TABLE IF NOT EXISTS sandbox_bindings (
    id TEXT PRIMARY KEY REFERENCES sandboxes(id), payload TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS node_identity (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1), name TEXT NOT NULL, instance TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS node_commands (
    id TEXT PRIMARY KEY, sequence INTEGER NOT NULL, kind TEXT NOT NULL,
    status INTEGER, body BLOB, content_type TEXT
);";

pub(super) struct Registry {
    pub(super) database: SqlitePool,
    pub(super) root: PathBuf,
    pub(super) mode: &'static str,
    _owner: File,
}

pub(super) struct Registration {
    pub(super) profile: String,
    pub(super) source: Option<String>,
    pub(super) phase: String,
    mode: String,
    identity: Option<String>,
}

impl Registry {
    pub(super) async fn open(root: PathBuf, disabled_srt: bool) -> Result<Self, Problem> {
        let owner = File::open(&root).map_err(Problem::internal)?;
        owner.try_lock().map_err(Problem::internal)?;
        let database = SqlitePool::connect_with(
            SqliteConnectOptions::new()
                .filename(root.join("sandbox.sqlite"))
                .create_if_missing(true)
                .foreign_keys(true)
                .journal_mode(SqliteJournalMode::Wal)
                .synchronous(SqliteSynchronous::Full),
        )
        .await
        .map_err(Problem::internal)?;
        sqlx::raw_sql(SCHEMA)
            .execute(&database)
            .await
            .map_err(Problem::internal)?;
        Ok(Self {
            root,
            database,
            mode: if disabled_srt { "direct" } else { "srt" },
            _owner: owner,
        })
    }

    pub(super) async fn bindings(&self) -> Result<Arc<BindingsStore>, Problem> {
        BindingsStore::from_sqlite(self.root.join("sandbox.sqlite"), self.database.clone())
            .await
            .map(Arc::new)
            .map_err(Problem::from)
    }

    pub(super) async fn node_identity(
        &self,
        name: String,
    ) -> Result<super::cluster::NodeIdentity, Problem> {
        sqlx::query("INSERT INTO node_identity VALUES (1, ?, ?) ON CONFLICT DO NOTHING")
            .bind(&name)
            .bind(uuid::Uuid::new_v4().to_string())
            .execute(&self.database)
            .await
            .map_err(Problem::internal)?;
        let (assigned, instance): (String, String) =
            sqlx::query_as("SELECT name, instance FROM node_identity WHERE singleton = 1")
                .fetch_one(&self.database)
                .await
                .map_err(Problem::internal)?;
        if name != assigned {
            return Err(Problem::binding(
                "executor state belongs to a different node",
            ));
        }
        Ok(super::cluster::NodeIdentity {
            name,
            instance,
            mode: self.mode.to_owned(),
        })
    }

    pub(super) async fn get(&self, id: &str) -> Result<Option<Registration>, Problem> {
        let row = sqlx::query(
            "SELECT profile, source, phase, mode, identity FROM sandboxes WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.database)
        .await
        .map_err(Problem::internal)?;
        Ok(row.map(|row| Registration {
            profile: row.get("profile"),
            source: row.get("source"),
            phase: row.get("phase"),
            mode: row.get("mode"),
            identity: row.get("identity"),
        }))
    }

    pub(super) async fn create(
        &self,
        id: &str,
        profile: &str,
        source: Option<&str>,
        bindings: &BindingsStore,
    ) -> Result<bool, Problem> {
        let existing = self.get(id).await?;
        let created = existing.is_none();
        if let Some(row) = existing {
            self.check_mode(&row)?;
            if row.profile != profile {
                return Err(Problem::conflict(
                    "sandbox-spec-conflict",
                    "sandbox profile is fixed",
                ));
            }
            if row.phase == "active" {
                self.check_workspace(id, &row).await?;
                return Ok(false);
            }
            if row.phase != "creating" {
                return Err(Problem::busy());
            }
        }
        let sandbox_root = self.root.join(id);
        let path = workspace_path(&self.root, id)?;
        if created {
            match tokio::fs::symlink_metadata(&sandbox_root).await {
                Ok(_) => {
                    return Err(Problem::binding(
                        "existing directory must be imported offline",
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(Problem::internal(error)),
            }
            sqlx::query(
                "INSERT INTO sandboxes (id, workspace, profile, source, mode, phase)
                         VALUES (?, ?, ?, ?, ?, 'creating')",
            )
            .bind(id)
            .bind(&path)
            .bind(profile)
            .bind(source)
            .bind(self.mode)
            .execute(&self.database)
            .await
            .map_err(Problem::internal)?;
        }
        let root = self.root.clone();
        let workspace = PathBuf::from(&path);
        let identity = tokio::task::spawn_blocking(move || {
            prepare_workspace(&root, &sandbox_root, &workspace)?;
            dir_identity(&workspace).map_err(|error| Problem::binding(error.to_string()))
        })
        .await
        .map_err(Problem::internal)??;
        bindings
            .record(
                id,
                Binding {
                    sandbox_id: id.to_owned(),
                    workspace_path: path,
                    last_run_id: None,
                    last_used_at: chrono::Utc::now().to_rfc3339(),
                },
            )
            .await?;
        sqlx::query("UPDATE sandboxes SET phase = 'active', identity = ? WHERE id = ?")
            .bind(identity)
            .bind(id)
            .execute(&self.database)
            .await
            .map_err(binding_write_error)?;
        Ok(true)
    }

    pub(super) fn check_mode(&self, row: &Registration) -> Result<(), Problem> {
        if row.phase == "retired" {
            return Err(Problem::retired());
        }
        if row.mode != self.mode {
            return Err(Problem::binding("sandbox execution mode has changed"));
        }
        Ok(())
    }

    pub(super) async fn check_workspace(
        &self,
        id: &str,
        record: &Registration,
    ) -> Result<(), Problem> {
        self.check_mode(record)?;
        let parent = self.root.join(id);
        let path = parent.join("workspace");
        let expected = record.identity.clone();
        tokio::task::spawn_blocking(move || {
            let current =
                dir_identity(&path).map_err(|error| Problem::binding(error.to_string()))?;
            if dir_identity(&parent).is_err() || expected.as_ref() != Some(&current) {
                return Err(Problem::binding("managed workspace identity has changed"));
            }
            Ok(())
        })
        .await
        .map_err(Problem::internal)?
    }

    pub(super) async fn deleting(&self, id: &str) -> Result<(), Problem> {
        sqlx::query("UPDATE sandboxes SET phase = 'deleting' WHERE id = ?")
            .bind(id)
            .execute(&self.database)
            .await
            .map_err(Problem::internal)?;
        Ok(())
    }

    pub(super) async fn retire(&self, id: &str) -> Result<(), Problem> {
        sqlx::query("UPDATE sandboxes SET phase = 'retired', workspace = NULL, identity = NULL WHERE id = ?")
            .bind(id).execute(&self.database).await.map_err(Problem::internal)?;
        Ok(())
    }

    pub(super) async fn import(&self) -> Result<usize, Problem> {
        let legacy = self.root.join(crate::bindings::BINDINGS_FILE);
        let root = self.root.clone();
        let rows = tokio::task::spawn_blocking(move || {
            let legacy = crate::bindings::load_bindings(&legacy)?;
            let mut rows = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for (environment, mut binding) in legacy {
                if crate::admin::is_vault_logical_env_id(&environment) {
                    continue;
                }
                if !seen.insert(binding.sandbox_id.clone()) {
                    return Err(Problem::binding("duplicate sandbox ID in legacy file"));
                }
                let expected = workspace_path(&root, &binding.sandbox_id)?;
                let workspace = Path::new(&expected);
                if !crate::paths::same_resolved_path(Path::new(&binding.workspace_path), workspace)
                {
                    return Err(Problem::binding(format!(
                        "legacy workspace does not match {}",
                        binding.sandbox_id
                    )));
                }
                let sandbox = root.join(&binding.sandbox_id);
                if binding.last_run_id.is_some() && !workspace.is_dir() {
                    return Err(Problem::binding(format!(
                        "previously started workspace is missing: {}",
                        binding.sandbox_id
                    )));
                }
                prepare_workspace(&root, &sandbox, workspace)?;
                let identity = dir_identity(workspace).map_err(Problem::internal)?;
                binding.workspace_path = expected;
                rows.push((binding, identity));
            }
            Ok::<_, Problem>(rows)
        })
        .await
        .map_err(Problem::internal)??;
        let mut added = 0;
        let mut tx = self.database.begin().await.map_err(Problem::internal)?;
        for (binding, identity) in rows {
            let previous: Option<(Option<String>, String, String)> =
                sqlx::query_as("SELECT identity, mode, phase FROM sandboxes WHERE id = ?")
                    .bind(&binding.sandbox_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(Problem::internal)?;
            if let Some((old, mode, phase)) = previous {
                if old.as_deref() != Some(&identity) || mode != self.mode || phase != "active" {
                    return Err(Problem::binding(format!(
                        "conflicting import for {}",
                        binding.sandbox_id
                    )));
                }
                continue;
            }
            sqlx::query(
                "INSERT INTO sandboxes(id,workspace,profile,mode,phase,identity)
                         VALUES (?,?,'default',?,'active',?)",
            )
            .bind(&binding.sandbox_id)
            .bind(&binding.workspace_path)
            .bind(self.mode)
            .bind(identity)
            .execute(&mut *tx)
            .await
            .map_err(binding_write_error)?;
            let payload = serde_json::to_string(&binding).map_err(Problem::internal)?;
            sqlx::query("INSERT INTO sandbox_bindings(id,payload) VALUES (?,?)")
                .bind(&binding.sandbox_id)
                .bind(payload)
                .execute(&mut *tx)
                .await
                .map_err(Problem::internal)?;
            added += 1;
        }
        tx.commit().await.map_err(Problem::internal)?;
        Ok(added)
    }
}

fn binding_write_error(error: sqlx::Error) -> Problem {
    if error
        .as_database_error()
        .is_some_and(|db| db.is_unique_violation())
    {
        Problem::binding("workspace is already registered to another sandbox")
    } else {
        Problem::internal(error)
    }
}

#[cfg(unix)]
fn dir_identity(path: &Path) -> std::io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Err(std::io::Error::other("managed path is not a directory"));
    }
    Ok(format!("{}:{}", meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn dir_identity(_: &Path) -> std::io::Result<String> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "sandbox requires Unix",
    ))
}
