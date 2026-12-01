//! Read-only Vaults page state.
//!
//! The page reads the public Vault REST projection: a keyset page of vaults and
//! the credentials of one opened vault. There is no create, update, delete,
//! rotation or reveal path, and the gateway never returns secret material, so
//! no field here can hold one.
//!
//! Each of the two views owns a generation. Opening another vault, changing a
//! page or refreshing invalidates it, so a response that belongs to an older
//! view cannot overwrite the current one. Requests never overlap: while one is
//! in flight the next is recorded as `reload_wanted` and starts after the
//! response releases the slot.

use std::time::Instant;

use crate::api::{ApiError, CredentialPage, Vault, VaultCredential, VaultPage};
use crate::ui::text;

use super::types::{ActionId, Effect, Intent, Page, Screen};
use super::App;

/// Rows requested per Vault or credential page.
pub const VAULT_PAGE_SIZE: u32 = 20;

/// Opened Vault detail: the public vault projection plus its credentials.
#[derive(Debug)]
pub struct VaultDetail {
    pub(crate) vault: Vault,
    pub(crate) credentials: Vec<VaultCredential>,
    pub(crate) page: usize,
    pub(crate) cursors: Vec<Option<String>>,
    pub(crate) has_more: bool,
    pub(crate) last_id: Option<String>,
    pub(crate) selected: usize,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
    pub(crate) ever_loaded: bool,
    pub(crate) generation: u64,
    pub(crate) in_flight: bool,
    pub(crate) reload_wanted: bool,
}

impl VaultDetail {
    fn new(vault: Vault) -> Self {
        Self {
            vault,
            credentials: Vec::new(),
            page: 0,
            cursors: vec![None],
            has_more: false,
            last_id: None,
            selected: 0,
            loading: true,
            error: None,
            ever_loaded: false,
            generation: 0,
            in_flight: false,
            reload_wanted: true,
        }
    }

    /// Vault stored in this detail view.
    #[must_use]
    pub fn vault(&self) -> &Vault {
        &self.vault
    }

    /// Credentials on the current page.
    #[must_use]
    pub fn credentials(&self) -> &[VaultCredential] {
        &self.credentials
    }

    /// Credential under the row cursor, when the page has rows.
    #[must_use]
    pub fn selected_credential(&self) -> Option<&VaultCredential> {
        self.credentials.get(self.selected)
    }

    /// Credential page, 0-based.
    #[must_use]
    pub fn page(&self) -> usize {
        self.page
    }

    /// Whether a previous credential page exists.
    #[must_use]
    pub fn has_previous(&self) -> bool {
        self.page > 0
    }

    /// Whether the gateway reported another credential page.
    #[must_use]
    pub fn has_next(&self) -> bool {
        self.has_more && self.last_id.is_some()
    }

    /// Whether the first request for this view has not completed yet.
    #[must_use]
    pub fn loading(&self) -> bool {
        self.loading
    }

    /// Last credential-list failure, already safe to display.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Whether one credential page has loaded.
    #[must_use]
    pub fn ever_loaded(&self) -> bool {
        self.ever_loaded
    }

    fn cursor(&self) -> Option<String> {
        self.cursors.get(self.page).cloned().flatten()
    }
}

/// Vaults page state.
#[derive(Debug)]
pub struct VaultsState {
    pub(crate) vaults: Vec<Vault>,
    pub(crate) page: usize,
    pub(crate) cursors: Vec<Option<String>>,
    pub(crate) has_more: bool,
    pub(crate) last_id: Option<String>,
    pub(crate) selected: usize,
    pub(crate) detail: Option<VaultDetail>,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
    pub(crate) ever_loaded: bool,
    pub(crate) generation: u64,
    pub(crate) in_flight: bool,
    pub(crate) reload_wanted: bool,
}

impl Default for VaultsState {
    fn default() -> Self {
        Self {
            vaults: Vec::new(),
            page: 0,
            cursors: vec![None],
            has_more: false,
            last_id: None,
            selected: 0,
            detail: None,
            loading: true,
            error: None,
            ever_loaded: false,
            generation: 0,
            in_flight: false,
            reload_wanted: false,
        }
    }
}

impl VaultsState {
    /// Empty state for a fresh connection.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Vaults on the current list page.
    #[must_use]
    pub fn vaults(&self) -> &[Vault] {
        &self.vaults
    }

    /// Vault under the row cursor, when the page has rows.
    #[must_use]
    pub fn selected(&self) -> Option<&Vault> {
        self.vaults.get(self.selected)
    }

    /// Vault list page, 0-based.
    #[must_use]
    pub fn page(&self) -> usize {
        self.page
    }

    /// Whether a previous vault page exists.
    #[must_use]
    pub fn has_previous(&self) -> bool {
        self.page > 0
    }

    /// Whether the gateway reported another vault page.
    #[must_use]
    pub fn has_next(&self) -> bool {
        self.has_more && self.last_id.is_some()
    }

    /// Opened vault, if the page is showing one.
    #[must_use]
    pub fn detail(&self) -> Option<&VaultDetail> {
        self.detail.as_ref()
    }

    /// Whether the first list request has not completed yet.
    #[must_use]
    pub fn loading(&self) -> bool {
        self.loading
    }

    /// Last list failure, already safe to display.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Whether one list page has loaded.
    #[must_use]
    pub fn ever_loaded(&self) -> bool {
        self.ever_loaded
    }

    fn cursor(&self) -> Option<String> {
        self.cursors.get(self.page).cloned().flatten()
    }
}

impl App {
    /// Vaults page state.
    #[must_use]
    pub fn vaults(&self) -> &VaultsState {
        &self.vaults
    }

    /// Whether the Vaults page is the active, unobstructed view.
    fn vaults_visible(&self) -> bool {
        self.config.is_some()
            && self.screen == Screen::Main
            && self.page == Page::Vaults
            && self.overlay.is_none()
    }

    /// Issue the due list or credential request.
    pub fn vaults_due(&mut self, _now: Instant) -> Vec<Effect> {
        if !self.vaults_visible() {
            return Vec::new();
        }
        if let Some(detail) = &self.vaults.detail {
            if detail.in_flight {
                return Vec::new();
            }
            if !detail.reload_wanted && (detail.ever_loaded || detail.error.is_some()) {
                return Vec::new();
            }
            return vec![self.request_credentials()];
        }
        if self.vaults.in_flight {
            return Vec::new();
        }
        if !self.vaults.reload_wanted && (self.vaults.ever_loaded || self.vaults.error.is_some()) {
            return Vec::new();
        }
        vec![self.request_vault_list()]
    }

    /// Refetch the visible Vault or credential page (`r` / Refresh).
    pub(super) fn refresh_vaults_now(&mut self) -> Vec<Effect> {
        if !self.vaults_visible() {
            return Vec::new();
        }
        if self.vaults.detail.is_some() {
            let detail = self.vaults.detail.as_mut().expect("checked");
            detail.generation = detail.generation.wrapping_add(1);
            detail.reload_wanted = true;
            detail.loading = true;
            if detail.in_flight {
                return Vec::new();
            }
            return vec![self.request_credentials()];
        }
        self.vaults.generation = self.vaults.generation.wrapping_add(1);
        self.vaults.reload_wanted = true;
        self.vaults.loading = true;
        if self.vaults.in_flight {
            return Vec::new();
        }
        vec![self.request_vault_list()]
    }

    fn request_vault_list(&mut self) -> Effect {
        self.vaults.generation = self.vaults.generation.wrapping_add(1);
        self.vaults.in_flight = true;
        self.vaults.loading = true;
        Effect::ListVaults {
            epoch: self.epoch,
            generation: self.vaults.generation,
            limit: VAULT_PAGE_SIZE,
            after: self.vaults.cursor(),
        }
    }

    fn request_credentials(&mut self) -> Effect {
        let detail = self.vaults.detail.as_mut().expect("detail");
        detail.generation = detail.generation.wrapping_add(1);
        detail.in_flight = true;
        detail.loading = true;
        Effect::ListVaultCredentials {
            epoch: self.epoch,
            generation: detail.generation,
            vault_id: detail.vault.id.clone(),
            limit: VAULT_PAGE_SIZE,
            after: detail.cursor(),
        }
    }

    /// Open one vault's detail view.
    pub(super) fn open_vault(&mut self, vault_id: &str) {
        let Some(index) = self
            .vaults
            .vaults
            .iter()
            .position(|vault| vault.id == vault_id)
        else {
            return;
        };
        self.vaults.selected = index;
        let vault = self.vaults.vaults[index].clone();
        self.vaults.detail = Some(VaultDetail::new(vault));
        self.content_scroll = 0;
        self.content_max = 0;
        self.focus = super::types::Focus::Content;
    }

    /// Leave the detail view without touching the loaded list.
    pub(super) fn close_vault(&mut self) {
        if self.vaults.detail.take().is_some() {
            self.content_scroll = 0;
            self.content_max = 0;
            self.focus = super::types::Focus::Content;
        }
    }

    /// Show the previous vault page.
    pub(super) fn vaults_page_prev(&mut self) {
        if self.vaults.page == 0 {
            return;
        }
        self.vaults.page -= 1;
        self.vaults.generation = self.vaults.generation.wrapping_add(1);
        self.vaults.reload_wanted = true;
        self.vaults.loading = true;
        self.vaults.selected = 0;
    }

    /// Show the next vault page when the gateway reported one.
    pub(super) fn vaults_page_next(&mut self) {
        let Some(last_id) = self.vaults.last_id.clone().filter(|_| self.vaults.has_more) else {
            return;
        };
        self.vaults.page += 1;
        self.vaults.cursors.truncate(self.vaults.page);
        self.vaults.cursors.push(Some(last_id));
        self.vaults.generation = self.vaults.generation.wrapping_add(1);
        self.vaults.reload_wanted = true;
        self.vaults.loading = true;
        self.vaults.selected = 0;
    }

    /// Show the previous credential page.
    pub(super) fn credential_page_prev(&mut self) {
        let Some(detail) = self.vaults.detail.as_mut() else {
            return;
        };
        if detail.page == 0 {
            return;
        }
        detail.page -= 1;
        detail.generation = detail.generation.wrapping_add(1);
        detail.reload_wanted = true;
        detail.loading = true;
        detail.selected = 0;
    }

    /// Show the next credential page when the gateway reported one.
    pub(super) fn credential_page_next(&mut self) {
        let Some(detail) = self.vaults.detail.as_mut() else {
            return;
        };
        let Some(last_id) = detail.last_id.clone().filter(|_| detail.has_more) else {
            return;
        };
        detail.page += 1;
        detail.cursors.truncate(detail.page);
        detail.cursors.push(Some(last_id));
        detail.generation = detail.generation.wrapping_add(1);
        detail.reload_wanted = true;
        detail.loading = true;
        detail.selected = 0;
    }

    /// Move the row cursor inside the active view.
    pub(super) fn move_vault_selection(&mut self, delta: i32) {
        if let Some(detail) = self.vaults.detail.as_mut() {
            detail.selected = step(detail.selected, detail.credentials.len(), delta);
        } else {
            self.vaults.selected = step(self.vaults.selected, self.vaults.vaults.len(), delta);
        }
    }

    /// Dispatch a Vaults intent.
    pub(super) fn apply_vaults_intent(&mut self, intent: Intent) -> Vec<Effect> {
        match intent {
            Intent::RefreshVaults => self.refresh_vaults_now(),
            Intent::OpenVault(vault_id) => {
                self.open_vault(&vault_id);
                Vec::new()
            }
            Intent::CloseVault => {
                self.close_vault();
                Vec::new()
            }
            Intent::VaultsPagePrev => {
                self.vaults_page_prev();
                Vec::new()
            }
            Intent::VaultsPageNext => {
                self.vaults_page_next();
                Vec::new()
            }
            Intent::CredentialPagePrev => {
                self.credential_page_prev();
                Vec::new()
            }
            Intent::CredentialPageNext => {
                self.credential_page_next();
                Vec::new()
            }
            Intent::SelectCredentialRow(credential_id) => {
                if let Some(detail) = self.vaults.detail.as_mut() {
                    if let Some(index) = detail
                        .credentials
                        .iter()
                        .position(|credential| credential.id == credential_id)
                    {
                        detail.selected = index;
                    }
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Apply one Vault-list response.
    pub(super) fn handle_vaults_loaded(
        &mut self,
        epoch: u64,
        generation: u64,
        after: Option<String>,
        result: Result<Box<VaultPage>, ApiError>,
    ) -> Vec<Effect> {
        if epoch != self.epoch {
            return Vec::new();
        }
        if generation != self.vaults.generation || after != self.vaults.cursor() {
            self.vaults.in_flight = false;
            return self.kick_vaults();
        }
        self.vaults.in_flight = false;
        match result {
            Ok(page) => {
                self.vaults.vaults = page.data;
                self.vaults.has_more = page.has_more;
                self.vaults.last_id = page.last_id;
                self.vaults.selected = self.vaults.selected.min(page_size(&self.vaults.vaults));
                self.vaults.loading = false;
                self.vaults.error = None;
                self.vaults.ever_loaded = true;
                self.vaults.reload_wanted = false;
                self.kick_vaults()
            }
            Err(error) => {
                if error.is_unauthorized() {
                    self.apply_unauthorized(&error);
                }
                self.vaults.loading = false;
                self.vaults.error = Some(text::api_error(&error));
                self.vaults.reload_wanted = false;
                Vec::new()
            }
        }
    }

    /// Apply one credential-list response.
    pub(super) fn handle_credentials_loaded(
        &mut self,
        epoch: u64,
        generation: u64,
        vault_id: String,
        after: Option<String>,
        result: Result<Box<CredentialPage>, ApiError>,
    ) -> Vec<Effect> {
        if epoch != self.epoch {
            return Vec::new();
        }
        let mut unauthorized = None;
        let mut loaded = false;
        {
            let Some(detail) = self.vaults.detail.as_mut() else {
                return Vec::new();
            };
            if detail.vault.id != vault_id
                || generation != detail.generation
                || after != detail.cursor()
            {
                detail.in_flight = false;
            } else {
                detail.in_flight = false;
                match result {
                    Ok(page) => {
                        detail.credentials = page.data;
                        detail.has_more = page.has_more;
                        detail.last_id = page.last_id;
                        detail.selected = detail.selected.min(page_size(&detail.credentials));
                        detail.loading = false;
                        detail.error = None;
                        detail.ever_loaded = true;
                        detail.reload_wanted = false;
                        loaded = true;
                    }
                    Err(error) => {
                        detail.loading = false;
                        detail.error = Some(text::api_error(&error));
                        detail.reload_wanted = false;
                        if error.is_unauthorized() {
                            unauthorized = Some(error);
                        }
                    }
                }
            }
        }
        if let Some(error) = unauthorized {
            self.apply_unauthorized(&error);
        }
        if loaded
            || self
                .vaults
                .detail
                .as_ref()
                .is_some_and(|detail| detail.reload_wanted)
        {
            return self.kick_vaults();
        }
        Vec::new()
    }

    /// Start a queued request after a stale response released the slot.
    fn kick_vaults(&mut self) -> Vec<Effect> {
        self.vaults_due(Instant::now())
    }

    /// Drop every loaded Vaults view after a connection change.
    pub(super) fn reset_vaults(&mut self) {
        self.vaults = VaultsState::new();
    }

    /// Dispatch a Vaults action id.
    pub(super) fn vaults_action(&mut self, action: ActionId) -> Vec<Effect> {
        match action {
            ActionId::RefreshVaults => self.refresh_vaults_now(),
            _ => Vec::new(),
        }
    }
}

fn step(current: usize, len: usize, delta: i32) -> usize {
    if len == 0 {
        return 0;
    }
    let last = len - 1;
    if delta.is_negative() {
        current.saturating_sub(delta.unsigned_abs() as usize)
    } else {
        current.saturating_add(delta as usize).min(last)
    }
}

fn page_size<T>(page: &[T]) -> usize {
    page.len().saturating_sub(1)
}

#[cfg(test)]
#[path = "vaults_test.rs"]
mod tests;
