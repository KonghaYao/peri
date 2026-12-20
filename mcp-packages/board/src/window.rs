//! Same-machine window identity, diagnostic slots and session wake ownership.
//!
//! A window slot is display/diagnostic only. Authority for deciding which
//! window wakes an agent for a `(Board, session)` pair is a non-blocking
//! exclusive OS file lock (`<data>/board-wake/<board_id>/<session>.lock`).
//! The kernel releases both slot and wake locks when a process exits or
//! crashes. Lock file metadata is diagnostic and never read as authority.

use crate::input::{prepare_private_dir, prepare_private_dir_sync, BoardInstanceInput, BoardScope};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// Bounded number of diagnostic slots per `(data dir, board_id)` namespace.
pub const MAX_WINDOW_SLOTS: u16 = 64;

/// Runtime identity of one window on one Board. `slot` is diagnostic only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowIdentity {
    pub instance_id: String,
    pub slot: u16,
}

impl WindowIdentity {
    /// Generate a window instance identity (UUIDv7) before slot binding.
    #[must_use]
    pub fn generate() -> Self {
        Self {
            instance_id: Uuid::now_v7().to_string(),
            slot: 0,
        }
    }

    #[must_use]
    pub fn new(instance_id: impl Into<String>, slot: u16) -> Self {
        Self {
            instance_id: instance_id.into(),
            slot,
        }
    }

    #[must_use]
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    #[must_use]
    pub fn slot(&self) -> u16 {
        self.slot
    }
}

impl Default for WindowIdentity {
    fn default() -> Self {
        Self::generate()
    }
}

/// Encode an arbitrary identifier as one safe path component.
///
/// Only ASCII alphanumerics, `-` and `_` stay literal; everything else is
/// percent-encoded. Long values are bounded by a hash suffix so a session id
/// can never escape its directory or exceed a filesystem component limit.
pub(crate) fn safe_component(raw: &str) -> String {
    let mut encoded = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => {
                encoded.push(char::from(*byte));
            }
            other => {
                use std::fmt::Write as _;
                let _ = write!(encoded, "%{other:02X}");
            }
        }
    }
    if encoded.is_empty() {
        encoded.push_str("%00");
    }
    if encoded.len() > 200 {
        let digest = hex::encode(Sha256::digest(raw.as_bytes()));
        encoded.truncate(120);
        encoded.push('-');
        encoded.push_str(&digest);
    }
    encoded
}

struct WindowSlotGuard {
    _file: File,
}

struct SlotBinding {
    identity: WindowIdentity,
    _guard: Option<WindowSlotGuard>,
}

struct WindowInstanceInner {
    instance_id: String,
    slots: Mutex<HashMap<(PathBuf, String), SlotBinding>>,
}

/// Host/window-level holder: one instance id per window, one diagnostic slot
/// lock per bound `(data dir, board_id)`. Clones share the same state.
#[derive(Clone)]
pub struct WindowInstance {
    inner: Arc<WindowInstanceInner>,
}

impl WindowInstance {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(WindowInstanceInner {
                instance_id: Uuid::now_v7().to_string(),
                slots: Mutex::new(HashMap::new()),
            }),
        }
    }

    #[must_use]
    pub fn instance_id(&self) -> &str {
        &self.inner.instance_id
    }

    /// Bind this window to the Board scope of `input`, reusing the cached
    /// slot for the same `(data dir, board_id)`. Slot lock failures degrade
    /// to diagnostic slot `0` with an explicit warning; they never block
    /// session admission because slots carry no authority.
    pub async fn bind(&self, input: &BoardInstanceInput) -> WindowIdentity {
        let scope = match input.scope().await {
            Ok(scope) => scope,
            Err(error) => {
                tracing::warn!(
                    %error,
                    "Board window slot unavailable; using diagnostic slot 0"
                );
                return WindowIdentity::new(self.inner.instance_id.clone(), 0);
            }
        };
        let mut slots = self
            .inner
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (scope.data.clone(), scope.board_id.clone());
        if let Some(binding) = slots.get(&key) {
            return binding.identity.clone();
        }
        let binding = allocate_slot(&scope, &self.inner.instance_id);
        let identity = binding.identity.clone();
        slots.insert(key, binding);
        identity
    }
}

impl Default for WindowInstance {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for WindowInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowInstance")
            .field("instance_id", &self.inner.instance_id)
            .finish_non_exhaustive()
    }
}

fn allocate_slot(scope: &BoardScope, instance_id: &str) -> SlotBinding {
    let degraded = |error: &dyn std::fmt::Display| {
        tracing::warn!(
            %error,
            "Board window slot unavailable; using diagnostic slot 0"
        );
        SlotBinding {
            identity: WindowIdentity::new(instance_id.to_owned(), 0),
            _guard: None,
        }
    };
    let windows_dir = scope.data.join("board-windows");
    let board_dir = windows_dir.join(safe_component(&scope.board_id));
    if let Err(error) =
        prepare_private_dir_sync(&windows_dir).and_then(|()| prepare_private_dir_sync(&board_dir))
    {
        return degraded(&error);
    }
    for slot in 1..=MAX_WINDOW_SLOTS {
        let path = board_dir.join(format!("slot-{slot}.lock"));
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) => return degraded(&error),
        };
        match file.try_lock() {
            Ok(()) => {
                let identity = WindowIdentity::new(instance_id.to_owned(), slot);
                write_lock_metadata(&file, "window-slot", &identity);
                return SlotBinding {
                    identity,
                    _guard: Some(WindowSlotGuard { _file: file }),
                };
            }
            Err(TryLockError::WouldBlock) => continue,
            Err(TryLockError::Error(error)) => return degraded(&error),
        }
    }
    degraded(&"no free Board window slot")
}

fn write_lock_metadata(file: &File, kind: &str, window: &WindowIdentity) {
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let metadata = serde_json::json!({
        "kind": kind,
        "instanceId": window.instance_id,
        "slot": window.slot,
        "pid": std::process::id(),
        "startedAt": started,
    });
    let mut encoded = metadata.to_string();
    encoded.push('\n');
    let result = (|| -> std::io::Result<()> {
        let mut handle = file;
        handle.set_len(0)?;
        handle.seek(SeekFrom::Start(0))?;
        handle.write_all(encoded.as_bytes())?;
        handle.sync_data()
    })();
    if let Err(error) = result {
        tracing::warn!(%error, "Board lock metadata write failed");
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WakeLockError {
    #[error("board scope unavailable: {0}")]
    Scope(String),
    #[error("board wake lock private directory error: {0}")]
    Io(#[from] std::io::Error),
}

/// Prepared per-`(board, session)` wake ownership lock.
pub struct SessionWakeLock {
    path: PathBuf,
}

impl SessionWakeLock {
    /// Prepare lock directories and compute the lock path from the same
    /// canonical Board scope used by the view.
    pub async fn prepare(input: &BoardInstanceInput) -> Result<Self, WakeLockError> {
        let scope = input
            .scope()
            .await
            .map_err(|error| WakeLockError::Scope(error.to_string()))?;
        let wake_root = scope.data.join("board-wake");
        let board_dir = wake_root.join(safe_component(&scope.board_id));
        prepare_private_dir(&wake_root).await.map_err(|error| {
            WakeLockError::Scope(format!("board-wake directory rejected: {error}"))
        })?;
        prepare_private_dir(&board_dir).await.map_err(|error| {
            WakeLockError::Scope(format!("board-wake board directory rejected: {error}"))
        })?;
        let file = format!("{}.lock", safe_component(&scope.session));
        Ok(Self {
            path: board_dir.join(file),
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Non-blocking ownership attempt. I/O or permission failures are explicit
    /// (`LegacyWakeAll`) and never silently reported as owner or observer.
    pub fn try_acquire(&self, window: &WindowIdentity) -> WakeAttempt {
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.path)
        {
            Ok(file) => file,
            Err(error) => {
                tracing::warn!(
                    path = %self.path.display(),
                    %error,
                    "Board wake lock unavailable; falling back to LegacyWakeAll"
                );
                return WakeAttempt::LegacyWakeAll;
            }
        };
        match file.try_lock() {
            Ok(()) => {
                write_lock_metadata(&file, "wake", window);
                WakeAttempt::Owner(WakeOwner {
                    file,
                    path: self.path.clone(),
                })
            }
            Err(TryLockError::WouldBlock) => WakeAttempt::Observer,
            Err(TryLockError::Error(error)) => {
                tracing::warn!(
                    path = %self.path.display(),
                    %error,
                    "Board wake lock acquisition failed; falling back to LegacyWakeAll"
                );
                WakeAttempt::LegacyWakeAll
            }
        }
    }
}

impl std::fmt::Debug for SessionWakeLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionWakeLock")
            .field("path", &self.path)
            .finish()
    }
}

#[derive(Debug)]
pub enum WakeAttempt {
    Owner(WakeOwner),
    Observer,
    LegacyWakeAll,
}

/// Exclusive OS lock guard for one `(board, session)` wake ownership.
pub struct WakeOwner {
    file: File,
    path: PathBuf,
}

impl WakeOwner {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Release the lock immediately (close would release it as well).
    pub fn release(self) {
        drop(self);
    }
}

impl Drop for WakeOwner {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

impl std::fmt::Debug for WakeOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WakeOwner")
            .field("path", &self.path)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeRole {
    Owner,
    Observer,
    /// Lock infrastructure failed; retain the old full-wake behavior explicitly.
    LegacyWakeAll,
}

struct WakeState {
    role: WakeRole,
    owner: Option<WakeOwner>,
}

struct BoardWakeInner {
    lock: Option<SessionWakeLock>,
    window: WindowIdentity,
    state: Mutex<WakeState>,
}

/// Shared wake lease state for one session consumer. `SessionEnvironment`
/// holds one handle; the consumer receives a clone for observer retries.
#[derive(Clone)]
pub struct BoardWake {
    inner: Arc<BoardWakeInner>,
}

impl BoardWake {
    /// Prepare the `(board, session)` wake lock and take an initial ownership
    /// attempt. Lock directory/IO failures log an explicit warning, expose
    /// `WakeRole::LegacyWakeAll`, and never block session admission.
    pub async fn prepare(input: &BoardInstanceInput, window: &WindowIdentity) -> Self {
        match SessionWakeLock::prepare(input).await {
            Ok(lock) => {
                let wake = Self {
                    inner: Arc::new(BoardWakeInner {
                        lock: Some(lock),
                        window: window.clone(),
                        state: Mutex::new(WakeState {
                            role: WakeRole::Observer,
                            owner: None,
                        }),
                    }),
                };
                wake.try_upgrade();
                wake
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    "Board wake lock unavailable; falling back to LegacyWakeAll"
                );
                Self {
                    inner: Arc::new(BoardWakeInner {
                        lock: None,
                        window: window.clone(),
                        state: Mutex::new(WakeState {
                            role: WakeRole::LegacyWakeAll,
                            owner: None,
                        }),
                    }),
                }
            }
        }
    }

    #[must_use]
    pub fn role(&self) -> WakeRole {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .role
    }

    #[must_use]
    pub fn window(&self) -> &WindowIdentity {
        &self.inner.window
    }

    #[must_use]
    pub fn is_degraded(&self) -> bool {
        self.role() == WakeRole::LegacyWakeAll
    }

    /// Retry/upgrade from observer to owner. Owners and degraded legacy
    /// handles keep their state; a lock I/O error degrades to `LegacyWakeAll`.
    pub fn try_upgrade(&self) -> WakeRole {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match state.role {
            WakeRole::Owner => WakeRole::Owner,
            WakeRole::LegacyWakeAll => WakeRole::LegacyWakeAll,
            WakeRole::Observer => {
                let Some(lock) = self.inner.lock.as_ref() else {
                    state.role = WakeRole::LegacyWakeAll;
                    return state.role;
                };
                match lock.try_acquire(&self.inner.window) {
                    WakeAttempt::Owner(owner) => {
                        state.owner = Some(owner);
                        state.role = WakeRole::Owner;
                    }
                    WakeAttempt::Observer => {}
                    WakeAttempt::LegacyWakeAll => state.role = WakeRole::LegacyWakeAll,
                }
                state.role
            }
        }
    }

    /// Drop the exclusive ownership guard. Callers must drain the consumer
    /// before releasing so a successor cannot overlap local work.
    pub fn release(&self) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.owner.take().is_some() && state.role == WakeRole::Owner {
            state.role = WakeRole::Observer;
        }
    }
}

impl std::fmt::Debug for BoardWake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoardWake")
            .field("role", &self.role())
            .field("window", &self.inner.window)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "window_test.rs"]
mod tests;

#[cfg(test)]
#[path = "window_process_test.rs"]
mod process_tests;
