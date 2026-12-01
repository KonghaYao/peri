//! Vaults page state tests: requests, generations, paging and read-only views.

use std::time::Instant;

use crate::api::{
    ApiError, CredentialAuth, CredentialPage, Networking, Vault, VaultCredential, VaultPage,
};
use crate::app::{App, Effect, Intent, Page};
use crate::test_support::connected_app;
use crate::worker::WorkerEvent;

fn vault(id: &str, name: Option<&str>) -> Vault {
    Vault {
        id: id.to_owned(),
        object: "vault".to_owned(),
        created_at: 1_700_000_000,
        name: name.map(str::to_owned),
        metadata: [("team".to_owned(), "platform".to_owned())]
            .into_iter()
            .collect(),
    }
}

fn credential(id: &str, vault_id: &str) -> VaultCredential {
    VaultCredential {
        id: id.to_owned(),
        object: "vault.credential".to_owned(),
        vault_id: vault_id.to_owned(),
        created_at: 1_700_000_100,
        updated_at: 1_700_000_200,
        name: "search".to_owned(),
        metadata: Default::default(),
        auth: CredentialAuth::EnvironmentVariable {
            secret_name: "SEARCH_TOKEN".to_owned(),
            networking: Networking::Limited {
                allowed_hosts: vec!["api.example.invalid".to_owned()],
            },
        },
    }
}

fn vault_page(data: Vec<Vault>, has_more: bool, last_id: Option<&str>) -> VaultPage {
    VaultPage {
        object: Some("list".to_owned()),
        data,
        first_id: None,
        last_id: last_id.map(str::to_owned),
        has_more,
    }
}

fn credential_page(
    data: Vec<VaultCredential>,
    has_more: bool,
    last_id: Option<&str>,
) -> CredentialPage {
    CredentialPage {
        object: Some("list".to_owned()),
        data,
        first_id: None,
        last_id: last_id.map(str::to_owned),
        has_more,
    }
}

fn open_page(app: &mut App) {
    app.apply(Intent::SelectPage(Page::Vaults));
}

fn list_request(effects: &[Effect]) -> (u64, u32, Option<String>) {
    if let [Effect::ListVaults {
        generation,
        limit,
        after,
        ..
    }] = effects
    {
        (*generation, *limit, after.clone())
    } else {
        panic!(
            "expected one ListVaults effect, got {} effects",
            effects.len()
        )
    }
}

fn credential_request(effects: &[Effect]) -> (u64, String, u32, Option<String>) {
    if let [Effect::ListVaultCredentials {
        generation,
        vault_id,
        limit,
        after,
        ..
    }] = effects
    {
        (*generation, vault_id.clone(), *limit, after.clone())
    } else {
        panic!(
            "expected one ListVaultCredentials effect, got {} effects",
            effects.len()
        )
    }
}

#[test]
fn selecting_the_page_requests_one_read_only_list() {
    let (mut app, _dir) = connected_app();
    open_page(&mut app);
    let effects = app.vaults_due(Instant::now());
    let (_, limit, after) = list_request(&effects);
    assert_eq!(limit, crate::app::VAULT_PAGE_SIZE);
    assert_eq!(after, None);

    app.handle_worker(WorkerEvent::VaultsLoaded {
        epoch: app.epoch(),
        generation: list_request(&effects).0,
        after: None,
        result: Ok(Box::new(vault_page(
            vec![vault("vault_a", Some("Team A")), vault("vault_b", None)],
            true,
            Some("vault_b"),
        ))),
    });
    assert_eq!(app.vaults().vaults().len(), 2);
    assert_eq!(
        app.vaults().selected().map(|vault| vault.id.as_str()),
        Some("vault_a")
    );
    assert!(
        app.vaults_due(Instant::now()).is_empty(),
        "a settled page does not poll"
    );
}

#[test]
fn next_page_uses_the_last_id_and_previous_restores_the_history() {
    let (mut app, _dir) = connected_app();
    open_page(&mut app);
    let effects = app.vaults_due(Instant::now());
    let (generation, _, _) = list_request(&effects);
    app.handle_worker(WorkerEvent::VaultsLoaded {
        epoch: app.epoch(),
        generation,
        after: None,
        result: Ok(Box::new(vault_page(
            vec![vault("vault_a", None)],
            true,
            Some("vault_a"),
        ))),
    });

    app.apply(Intent::VaultsPageNext);
    let effects = app.vaults_due(Instant::now());
    let (_, _, after) = list_request(&effects);
    assert_eq!(after.as_deref(), Some("vault_a"));
    assert_eq!(app.vaults().page(), 1);

    let generation = list_request(&effects).0;
    app.handle_worker(WorkerEvent::VaultsLoaded {
        epoch: app.epoch(),
        generation,
        after: Some("vault_a".to_owned()),
        result: Ok(Box::new(vault_page(
            vec![vault("vault_c", None)],
            false,
            Some("vault_c"),
        ))),
    });
    assert!(!app.vaults().has_next(), "the final page reports no next");

    app.apply(Intent::VaultsPagePrev);
    let effects = app.vaults_due(Instant::now());
    let (_, _, after) = list_request(&effects);
    assert_eq!(after, None);
    assert_eq!(app.vaults().page(), 0);
}

#[test]
fn a_stale_list_response_never_overwrites_the_current_page() {
    let (mut app, _dir) = connected_app();
    open_page(&mut app);
    let effects = app.vaults_due(Instant::now());
    let (generation, _, _) = list_request(&effects);

    // Refresh invalidates the in-flight generation before its response lands.
    assert!(
        app.apply(Intent::RefreshVaults).is_empty(),
        "one request at a time"
    );

    let effects = app.handle_worker(WorkerEvent::VaultsLoaded {
        epoch: app.epoch(),
        generation,
        after: None,
        result: Ok(Box::new(vault_page(
            vec![vault("vault_stale", None)],
            false,
            None,
        ))),
    });
    assert!(app.vaults().vaults().is_empty(), "stale rows are discarded");

    assert!(
        !effects.is_empty(),
        "the queued refresh starts after the stale response"
    );
    app.handle_worker(WorkerEvent::VaultsLoaded {
        epoch: app.epoch(),
        generation: list_request(&effects).0,
        after: None,
        result: Ok(Box::new(vault_page(
            vec![vault("vault_fresh", None)],
            false,
            None,
        ))),
    });
    assert_eq!(app.vaults().vaults()[0].id, "vault_fresh");
}

#[test]
fn opening_a_vault_loads_credentials_and_keyboard_selection_moves() {
    let (mut app, _dir) = connected_app();
    open_page(&mut app);
    let effects = app.vaults_due(Instant::now());
    app.handle_worker(WorkerEvent::VaultsLoaded {
        epoch: app.epoch(),
        generation: list_request(&effects).0,
        after: None,
        result: Ok(Box::new(vault_page(
            vec![vault("vault_a", Some("Team A"))],
            false,
            Some("vault_a"),
        ))),
    });

    app.apply(Intent::OpenVault("vault_a".to_owned()));
    assert_eq!(
        app.vaults()
            .detail()
            .map(|detail| detail.vault().id.as_str()),
        Some("vault_a")
    );
    let effects = app.vaults_due(Instant::now());
    let (generation, vault_id, limit, after) = credential_request(&effects);
    assert_eq!(
        (vault_id.as_str(), limit),
        ("vault_a", crate::app::VAULT_PAGE_SIZE)
    );
    assert_eq!(after, None);

    app.handle_worker(WorkerEvent::VaultCredentialsLoaded {
        epoch: app.epoch(),
        generation,
        vault_id: "vault_a".to_owned(),
        after: None,
        result: Ok(Box::new(credential_page(
            vec![
                credential("cred_a", "vault_a"),
                credential("cred_b", "vault_a"),
            ],
            false,
            Some("cred_b"),
        ))),
    });
    let detail = app.vaults().detail().expect("detail");
    assert_eq!(detail.credentials().len(), 2);
    assert_eq!(
        detail
            .selected_credential()
            .map(|credential| credential.id.as_str()),
        Some("cred_a")
    );

    app.move_vault_selection(1);
    assert_eq!(
        app.vaults()
            .detail()
            .expect("detail")
            .selected_credential()
            .map(|credential| credential.id.as_str()),
        Some("cred_b")
    );

    app.apply(Intent::SelectCredentialRow("cred_a".to_owned()));
    assert_eq!(
        app.vaults()
            .detail()
            .expect("detail")
            .selected_credential()
            .map(|credential| credential.id.as_str()),
        Some("cred_a")
    );

    app.apply(Intent::CloseVault);
    assert!(app.vaults().detail().is_none());
}

#[test]
fn credential_pages_use_their_own_cursor_and_invalidate_the_previous_generation() {
    let (mut app, _dir) = connected_app();
    open_page(&mut app);
    let effects = app.vaults_due(Instant::now());
    app.handle_worker(WorkerEvent::VaultsLoaded {
        epoch: app.epoch(),
        generation: list_request(&effects).0,
        after: None,
        result: Ok(Box::new(vault_page(
            vec![vault("vault_a", None)],
            false,
            None,
        ))),
    });
    app.apply(Intent::OpenVault("vault_a".to_owned()));
    let effects = app.vaults_due(Instant::now());
    let (generation, vault_id, _, _) = credential_request(&effects);
    app.handle_worker(WorkerEvent::VaultCredentialsLoaded {
        epoch: app.epoch(),
        generation,
        vault_id,
        after: None,
        result: Ok(Box::new(credential_page(
            vec![credential("cred_a", "vault_a")],
            true,
            Some("cred_a"),
        ))),
    });

    app.apply(Intent::CredentialPageNext);
    let effects = app.vaults_due(Instant::now());
    let (generation, vault_id, _, after) = credential_request(&effects);
    assert_eq!(after.as_deref(), Some("cred_a"));
    assert_eq!(app.vaults().detail().expect("detail").page(), 1);
    app.handle_worker(WorkerEvent::VaultCredentialsLoaded {
        epoch: app.epoch(),
        generation,
        vault_id,
        after: Some("cred_a".to_owned()),
        result: Ok(Box::new(credential_page(Vec::new(), false, None))),
    });

    app.apply(Intent::CredentialPagePrev);
    let effects = app.vaults_due(Instant::now());
    let (_, _, _, after) = credential_request(&effects);
    assert_eq!(after, None);
}

#[test]
fn a_failed_list_reports_the_error_and_does_not_retry_on_every_tick() {
    let (mut app, _dir) = connected_app();
    open_page(&mut app);
    let effects = app.vaults_due(Instant::now());
    app.handle_worker(WorkerEvent::VaultsLoaded {
        epoch: app.epoch(),
        generation: list_request(&effects).0,
        after: None,
        result: Err(ApiError::local("vaults are disabled")),
    });
    assert!(app.vaults().error().is_some());
    assert!(!app.vaults().ever_loaded());
    assert!(
        app.vaults_due(Instant::now()).is_empty(),
        "a failure waits for an explicit refresh"
    );

    let effects = app.apply(Intent::RefreshVaults);
    assert_eq!(effects.len(), 1, "an explicit refresh starts immediately");
}

#[test]
fn responses_from_another_epoch_are_ignored() {
    let (mut app, _dir) = connected_app();
    open_page(&mut app);
    let effects = app.vaults_due(Instant::now());
    app.handle_worker(WorkerEvent::VaultsLoaded {
        epoch: app.epoch().wrapping_add(1),
        generation: list_request(&effects).0,
        after: None,
        result: Ok(Box::new(vault_page(
            vec![vault("vault_a", None)],
            false,
            None,
        ))),
    });
    assert!(app.vaults().vaults().is_empty());
}
