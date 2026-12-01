//! Vaults rendering tests: the page shows the public projection only.

use std::collections::BTreeMap;
use std::time::Instant;

use ratatui::backend::TestBackend;
use ratatui::Terminal;

use super::*;
use crate::api::{CredentialPage, VaultPage};
use crate::app::{ActionId, Effect, Intent, Page};
use crate::test_support::connected_app;
use crate::ui::hit::HitMap;
use crate::ui::text;
use crate::worker::WorkerEvent;

fn vault(id: &str, name: Option<&str>) -> Vault {
    Vault {
        id: id.to_owned(),
        object: "vault".to_owned(),
        created_at: 1_767_225_600,
        name: name.map(str::to_owned),
        metadata: [("team".to_owned(), "platform".to_owned())]
            .into_iter()
            .collect::<BTreeMap<_, _>>(),
    }
}

fn credential(id: &str, name: &str, allowed_hosts: Option<Vec<&str>>) -> VaultCredential {
    let networking = match allowed_hosts {
        Some(hosts) => Networking::Limited {
            allowed_hosts: hosts.into_iter().map(str::to_owned).collect(),
        },
        None => Networking::Unrestricted,
    };
    VaultCredential {
        id: id.to_owned(),
        object: "vault.credential".to_owned(),
        vault_id: "vault_a".to_owned(),
        created_at: 1_767_225_700,
        updated_at: 1_767_225_800,
        name: name.to_owned(),
        metadata: BTreeMap::new(),
        auth: CredentialAuth::EnvironmentVariable {
            secret_name: "SEARCH_TOKEN".to_owned(),
            networking,
        },
    }
}

fn draw(app: &mut App, width: u16, height: u16) -> (Terminal<TestBackend>, HitMap) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    let mut hits = HitMap::default();
    terminal
        .draw(|frame| hits = crate::ui::render(frame, app))
        .expect("draw");
    (terminal, hits)
}

fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}

fn click(hits: &HitMap, intent: Intent) -> Intent {
    let rect = hits.region_rect(intent).expect("hit region");
    hits.click(false, rect.x, rect.y).expect("resolved click")
}

fn list_generation(app: &mut App) -> u64 {
    match app.vaults_due(Instant::now()).as_slice() {
        [Effect::ListVaults { generation, .. }] => *generation,
        other => panic!(
            "expected one vault list request, got {} effects",
            other.len()
        ),
    }
}

fn load_vaults(app: &mut App, vaults: Vec<Vault>, has_more: bool, last_id: Option<&str>) {
    app.apply(Intent::SelectPage(Page::Vaults));
    let generation = list_generation(app);
    app.handle_worker(WorkerEvent::VaultsLoaded {
        epoch: app.epoch(),
        generation,
        after: None,
        result: Ok(Box::new(VaultPage {
            object: Some("list".to_owned()),
            data: vaults,
            first_id: None,
            last_id: last_id.map(str::to_owned),
            has_more,
        })),
    });
}

fn load_credentials(app: &mut App, vault_id: &str, credentials: Vec<VaultCredential>) {
    app.apply(Intent::OpenVault(vault_id.to_owned()));
    let generation = match app.vaults_due(Instant::now()).as_slice() {
        [Effect::ListVaultCredentials { generation, .. }] => *generation,
        other => panic!(
            "expected one credential list request, got {} effects",
            other.len()
        ),
    };
    app.handle_worker(WorkerEvent::VaultCredentialsLoaded {
        epoch: app.epoch(),
        generation,
        vault_id: vault_id.to_owned(),
        after: None,
        result: Ok(Box::new(CredentialPage {
            object: Some("list".to_owned()),
            data: credentials,
            first_id: None,
            last_id: None,
            has_more: false,
        })),
    });
}

/// Vaults must never draw a write affordance, so the only clickable actions
/// are the shell's own entries and the refresh/back buttons.
fn assert_no_write_actions(hits: &HitMap) {
    for region in hits.regions() {
        if let Intent::Activate(action) = region.intent {
            assert!(
                matches!(
                    action,
                    ActionId::RefreshVaults
                        | ActionId::Back
                        | ActionId::ShowGettingStarted
                        | ActionId::SignOut
                ),
                "unexpected action on the read-only Vaults page: {action:?}"
            );
        }
    }
}

#[test]
fn the_list_renders_public_columns_and_registers_row_clicks() {
    let (mut app, _dir) = connected_app();
    load_vaults(
        &mut app,
        vec![vault("vault_a", Some("Team A")), vault("vault_b", None)],
        false,
        Some("vault_b"),
    );

    // Wide enough for the footer hint and the full scope note.
    let (terminal, hits) = draw(&mut app, 200, 40);
    let text = buffer_text(&terminal);
    for expected in [
        text::VAULTS_TITLE,
        text::VAULTS_READ_ONLY,
        text::VAULT_COL_ID,
        text::VAULT_COL_CREATED,
        "Team A",
        "vault_a",
        "(unnamed)",
        "vault_b",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in the frame");
    }
    assert!(
        text.contains(&text::vaults_scope(0, 2)),
        "the footer reports the loaded page"
    );
    assert_no_write_actions(&hits);
    assert!(hits
        .region_rect(Intent::Activate(ActionId::RefreshVaults))
        .is_some());

    assert_eq!(
        click(&hits, Intent::OpenVault("vault_a".to_owned())),
        Intent::OpenVault("vault_a".to_owned())
    );
}

#[test]
fn clicking_a_vault_row_opens_the_read_only_detail() {
    let (mut app, _dir) = connected_app();
    load_vaults(
        &mut app,
        vec![vault("vault_a", Some("Team A"))],
        false,
        Some("vault_a"),
    );

    let (_terminal, hits) = draw(&mut app, 120, 40);
    let no_vault = Intent::OpenVault("vault_missing".to_owned());
    assert!(
        hits.region_rect(no_vault).is_none(),
        "only rendered rows are clickable"
    );

    app.apply(click(&hits, Intent::OpenVault("vault_a".to_owned())));
    let (terminal, hits) = draw(&mut app, 120, 40);
    let text = buffer_text(&terminal);
    assert!(text.contains(text::DETAIL_VAULT_ID));
    assert!(text.contains(text::DETAIL_CREDENTIALS));
    assert!(
        text.contains("vault_a"),
        "the opened vault keeps its public id visible"
    );
    assert_no_write_actions(&hits);

    app.apply(click(&hits, Intent::Activate(ActionId::Back)));
    assert!(app.vaults().detail().is_none(), "Back returns to the list");
}

#[test]
fn the_detail_renders_public_credential_facts_only() {
    let (mut app, _dir) = connected_app();
    load_vaults(
        &mut app,
        vec![vault("vault_a", Some("Team A"))],
        false,
        Some("vault_a"),
    );
    load_credentials(
        &mut app,
        "vault_a",
        vec![
            credential("cred_a", "search", Some(vec!["api.example.invalid"])),
            credential("cred_b", "audit", None),
        ],
    );

    let (terminal, hits) = draw(&mut app, 120, 40);
    let text = buffer_text(&terminal);
    for expected in [
        text::DETAIL_AUTH_TYPE,
        "environment_variable",
        text::DETAIL_SECRET_NAME,
        "SEARCH_TOKEN",
        text::DETAIL_ALLOWED_HOSTS,
        "api.example.invalid",
        text::DETAIL_NETWORKING,
        "unrestricted",
        "cred_a",
        "search",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in the frame");
    }
    assert!(
        !text.contains("secret_value") && !text.contains("SUPER_SECRET_MATERIAL"),
        "no secret material can reach the frame"
    );
    assert_no_write_actions(&hits);

    assert_eq!(
        click(&hits, Intent::SelectCredentialRow("cred_b".to_owned())),
        Intent::SelectCredentialRow("cred_b".to_owned())
    );
}

#[test]
fn the_empty_list_explains_that_this_client_never_writes() {
    let (mut app, _dir) = connected_app();
    load_vaults(&mut app, Vec::new(), false, None);

    let (terminal, _hits) = draw(&mut app, 120, 40);
    let text = buffer_text(&terminal);
    assert!(text.contains(text::EMPTY_VAULTS));
    assert!(text.contains(text::EMPTY_VAULTS_HINT));
    assert!(text.contains(text::VAULTS_READ_ONLY));
}
