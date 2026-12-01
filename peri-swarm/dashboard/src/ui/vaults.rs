//! Vaults page: read-only list, vault detail and public credential fields.
//!
//! Every row is backed by the gateway's public projection. The renderer never
//! draws a secret field because the projection has none; it also offers no
//! create, update, rotate, delete or reveal affordance.

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::text::Span;

use crate::api::{CredentialAuth, Networking, Vault, VaultCredential};
use crate::app::{ActionId, App, Focus, Intent};
use crate::ui::hit::{HitMap, Layer};
use crate::ui::text;
use crate::ui::widgets::{self, Rows};

/// Render the Vaults body.
pub fn render(buf: &mut Buffer, rows: &mut Rows, app: &App, hits: &mut HitMap) -> Option<Position> {
    let state = app.vaults();
    let title_row = rows.line();
    if !title_row.is_empty() {
        buf.set_string(
            title_row.x,
            title_row.y,
            text::VAULTS_TITLE,
            widgets::title_style(),
        );
        let label = text::VAULTS_READ_ONLY;
        let width = u16::try_from(Span::raw(label).width()).unwrap_or(u16::MAX);
        // Right-align the banner, but never start inside the short title.
        let title_end = title_row.x.saturating_add(
            u16::try_from(Span::raw(text::VAULTS_TITLE).width()).unwrap_or(u16::MAX),
        );
        let x = title_row
            .right()
            .saturating_sub(width)
            .max(title_end.saturating_add(2));
        if x > title_row.x {
            let available = title_row.right().saturating_sub(x);
            buf.set_string(
                x,
                title_row.y,
                widgets::fit(label, available),
                widgets::dim_style(),
            );
        }
    }
    rows.skip(1);

    render_toolbar(buf, rows, app, hits);

    if let Some(detail) = state.detail() {
        render_detail(buf, rows, app, detail, hits);
        return None;
    }
    render_list(buf, rows, app, hits)
}

fn render_toolbar(buf: &mut Buffer, rows: &mut Rows, app: &App, hits: &mut HitMap) {
    let row = rows.line();
    let mut x = row.x;
    let detail_open = app.vaults().detail().is_some();
    for action in [ActionId::RefreshVaults, ActionId::Back] {
        if action == ActionId::Back && !detail_open {
            continue;
        }
        let label = text::action_label(action);
        let rect = widgets::button_rect(row, x, label, button_tone(action));
        if rect.width == 0 {
            break;
        }
        widgets::render_button(
            buf,
            rect,
            label,
            app.focus() == Focus::Action(action),
            button_tone(action),
        );
        hits.region(Layer::Base, rect, Intent::Activate(action));
        x = rect.right().saturating_add(2);
    }
}

fn button_tone(action: ActionId) -> peri_tui_components::button::ButtonTone {
    use peri_tui_components::button::ButtonTone;
    match action {
        ActionId::RefreshVaults => ButtonTone::Primary,
        _ => ButtonTone::Secondary,
    }
}

fn render_list(
    buf: &mut Buffer,
    rows: &mut Rows,
    app: &App,
    hits: &mut HitMap,
) -> Option<Position> {
    let state = app.vaults();
    if let Some(error) = state.error() {
        render_wrapped(buf, rows, error, widgets::error_style());
    }
    if !state.ever_loaded() {
        if state.loading() {
            widgets::render_loading(
                buf,
                rows.line(),
                app.spinner_frame(),
                text::LOADING_VAULTS,
                widgets::dim_style(),
            );
        } else if state.error().is_none() {
            render_empty(buf, rows, text::EMPTY_VAULTS, text::EMPTY_VAULTS_HINT);
        }
        return None;
    }
    if state.vaults().is_empty() {
        render_empty(buf, rows, text::EMPTY_VAULTS, text::EMPTY_VAULTS_HINT);
    } else {
        render_vault_table(buf, rows, app, hits);
    }
    rows.skip(1);
    render_pager(
        buf,
        rows,
        hits,
        Pager {
            page: state.page(),
            has_previous: state.has_previous(),
            has_next: state.has_next(),
            previous: Intent::VaultsPagePrev,
            next: Intent::VaultsPageNext,
        },
    );
    None
}

fn render_detail(
    buf: &mut Buffer,
    rows: &mut Rows,
    app: &App,
    detail: &crate::app::VaultDetail,
    hits: &mut HitMap,
) -> Option<Position> {
    let now = unix_now();
    let vault = detail.vault();
    render_vault_facts(buf, rows, vault, now);
    rows.skip(1);
    widgets::render_body(
        buf,
        rows.line(),
        text::DETAIL_CREDENTIALS,
        widgets::section_style(),
    );

    if let Some(error) = detail.error() {
        render_wrapped(buf, rows, error, widgets::error_style());
    }
    if !detail.ever_loaded() {
        if detail.loading() {
            widgets::render_loading(
                buf,
                rows.line(),
                app.spinner_frame(),
                text::LOADING_CREDENTIALS,
                widgets::dim_style(),
            );
        } else if detail.error().is_none() {
            render_empty(
                buf,
                rows,
                text::EMPTY_CREDENTIALS,
                text::EMPTY_CREDENTIALS_HINT,
            );
        }
        return None;
    }
    if detail.credentials().is_empty() {
        render_empty(
            buf,
            rows,
            text::EMPTY_CREDENTIALS,
            text::EMPTY_CREDENTIALS_HINT,
        );
    } else {
        render_credential_table(buf, rows, detail, hits);
        if let Some(credential) = detail.selected_credential() {
            rows.skip(1);
            render_credential_facts(buf, rows, credential, now);
        }
    }
    rows.skip(1);
    render_pager(
        buf,
        rows,
        hits,
        Pager {
            page: detail.page(),
            has_previous: detail.has_previous(),
            has_next: detail.has_next(),
            previous: Intent::CredentialPagePrev,
            next: Intent::CredentialPageNext,
        },
    );
    None
}

fn render_vault_facts(buf: &mut Buffer, rows: &mut Rows, vault: &Vault, now: i64) {
    render_fact(buf, rows, text::DETAIL_VAULT, &text::vault_name(vault));
    render_fact(buf, rows, text::DETAIL_VAULT_ID, &vault.id);
    render_fact(
        buf,
        rows,
        text::DETAIL_CREATED,
        &text::created_label(vault.created_at, now),
    );
    render_fact(
        buf,
        rows,
        text::DETAIL_METADATA,
        &text::metadata_label(&vault.metadata),
    );
}

fn render_credential_facts(
    buf: &mut Buffer,
    rows: &mut Rows,
    credential: &VaultCredential,
    now: i64,
) {
    render_fact(buf, rows, text::DETAIL_CREDENTIAL, &credential.name);
    render_fact(buf, rows, text::DETAIL_CREDENTIAL_ID, &credential.id);
    render_fact(
        buf,
        rows,
        text::DETAIL_AUTH_TYPE,
        text::auth_type(&credential.auth),
    );
    render_fact(
        buf,
        rows,
        text::DETAIL_SECRET_NAME,
        text::credential_secret_name(credential),
    );
    let networking = match &credential.auth {
        CredentialAuth::EnvironmentVariable { networking, .. } => networking,
    };
    render_fact(
        buf,
        rows,
        text::DETAIL_NETWORKING,
        &text::networking_label(networking),
    );
    if let Networking::Limited { allowed_hosts } = networking {
        let hosts = allowed_hosts.join(", ");
        render_fact(buf, rows, text::DETAIL_ALLOWED_HOSTS, &hosts);
    }
    render_fact(
        buf,
        rows,
        text::DETAIL_CREATED,
        &text::created_label(credential.created_at, now),
    );
    render_fact(
        buf,
        rows,
        text::DETAIL_UPDATED,
        &text::created_label(credential.updated_at, now),
    );
    render_fact(
        buf,
        rows,
        text::DETAIL_METADATA,
        &text::metadata_label(&credential.metadata),
    );
}

fn render_fact(buf: &mut Buffer, rows: &mut Rows, label: &str, value: &str) {
    let row = rows.line();
    if row.is_empty() {
        return;
    }
    let label_width = widgets::LABEL_WIDTH.min(row.width);
    buf.set_string(
        row.x,
        row.y,
        widgets::fit(label, label_width),
        widgets::muted_style(),
    );
    let value_area = Rect::new(
        row.x.saturating_add(label_width),
        row.y,
        row.width.saturating_sub(label_width),
        1,
    );
    if !value_area.is_empty() {
        buf.set_string(
            value_area.x,
            value_area.y,
            widgets::fit(value, value_area.width),
            widgets::title_style(),
        );
    }
}

fn render_vault_table(buf: &mut Buffer, rows: &mut Rows, app: &App, hits: &mut HitMap) {
    let now = unix_now();
    let width = rows.width();
    let wide = width >= 70;
    let id_width = if wide { 38.min(width / 3) } else { 0 };
    let created_width = 12;
    let name_width = width
        .saturating_sub(id_width)
        .saturating_sub(created_width)
        .saturating_sub(if wide { 2 } else { 1 });

    let header = rows.line();
    if header.is_empty() {
        return;
    }
    let mut x = header.x;
    for (label, cell_width) in [
        (text::VAULT_COL_NAME, name_width),
        (text::VAULT_COL_ID, id_width),
        (text::VAULT_COL_CREATED, created_width),
    ] {
        if cell_width == 0 {
            continue;
        }
        let cell = Rect::new(x, header.y, cell_width, 1);
        buf.set_string(
            cell.x,
            cell.y,
            widgets::fit(label, cell.width),
            widgets::section_style(),
        );
        x = cell.right().saturating_add(1);
    }

    let state = app.vaults();
    for (index, vault) in state.vaults().iter().enumerate() {
        let area = rows.line();
        if area.is_empty() {
            break;
        }
        let style = if index == state.selected {
            widgets::selected_style()
        } else {
            widgets::muted_style()
        };
        let mut x = area.x;
        for (value, cell_width) in [
            (text::vault_name(vault), name_width),
            (vault.id.clone(), id_width),
            (text::created_label(vault.created_at, now), created_width),
        ] {
            if cell_width == 0 {
                continue;
            }
            let cell = Rect::new(x, area.y, cell_width, 1);
            buf.set_string(cell.x, cell.y, widgets::fit(&value, cell.width), style);
            x = cell.right().saturating_add(1);
        }
        hits.region(Layer::Base, area, Intent::OpenVault(vault.id.clone()));
    }
}

fn render_credential_table(
    buf: &mut Buffer,
    rows: &mut Rows,
    detail: &crate::app::VaultDetail,
    hits: &mut HitMap,
) {
    let now = unix_now();
    let width = rows.width();
    let wide = width >= 78;
    let secret_width = 18.min(width / 4);
    let networking_width = if wide { 24.min(width / 3) } else { 0 };
    let updated_width = 10;
    let name_width = width
        .saturating_sub(secret_width)
        .saturating_sub(networking_width)
        .saturating_sub(updated_width)
        .saturating_sub(3);

    let header = rows.line();
    if header.is_empty() {
        return;
    }
    let mut x = header.x;
    for (label, cell_width) in [
        (text::CREDENTIAL_COL_NAME, name_width),
        (text::CREDENTIAL_COL_SECRET, secret_width),
        (text::CREDENTIAL_COL_NETWORKING, networking_width),
        (text::CREDENTIAL_COL_UPDATED, updated_width),
    ] {
        if cell_width == 0 {
            continue;
        }
        let cell = Rect::new(x, header.y, cell_width, 1);
        buf.set_string(
            cell.x,
            cell.y,
            widgets::fit(label, cell.width),
            widgets::section_style(),
        );
        x = cell.right().saturating_add(1);
    }

    for (index, credential) in detail.credentials().iter().enumerate() {
        let area = rows.line();
        if area.is_empty() {
            break;
        }
        let style = if index == detail.selected {
            widgets::selected_style()
        } else {
            widgets::muted_style()
        };
        let mut x = area.x;
        for (value, cell_width) in [
            (credential.name.clone(), name_width),
            (
                text::credential_secret_name(credential).to_owned(),
                secret_width,
            ),
            (text::credential_networking(credential), networking_width),
            (text::credential_updated(credential, now), updated_width),
        ] {
            if cell_width == 0 {
                continue;
            }
            let cell = Rect::new(x, area.y, cell_width, 1);
            buf.set_string(cell.x, cell.y, widgets::fit(&value, cell.width), style);
            x = cell.right().saturating_add(1);
        }
        hits.region(
            Layer::Base,
            area,
            Intent::SelectCredentialRow(credential.id.clone()),
        );
    }
}

/// Pager geometry and targets shared by the list and detail views.
struct Pager {
    page: usize,
    has_previous: bool,
    has_next: bool,
    previous: Intent,
    next: Intent,
}

fn render_pager(buf: &mut Buffer, rows: &mut Rows, hits: &mut HitMap, pager: Pager) {
    let row = rows.line();
    if row.is_empty() {
        return;
    }
    let mut x = row.x;
    for (label, enabled, intent) in [
        (text::PAGE_PREV, pager.has_previous, pager.previous),
        (text::PAGE_NEXT, pager.has_next, pager.next),
    ] {
        if label == text::PAGE_NEXT {
            let indicator = text::request_page_indicator(pager.page);
            let width = u16::try_from(Span::raw(indicator.as_str()).width()).unwrap_or(u16::MAX);
            let available = row.right().saturating_sub(x);
            if available > 0 {
                buf.set_string(
                    x,
                    row.y,
                    widgets::fit(&indicator, available.min(width)),
                    widgets::muted_style(),
                );
                x = x.saturating_add(width).saturating_add(2);
            }
        }
        let rect = widgets::button_rect(
            row,
            x,
            label,
            peri_tui_components::button::ButtonTone::Secondary,
        );
        if rect.width == 0 {
            break;
        }
        widgets::render_button_state(
            buf,
            rect,
            label,
            if enabled {
                peri_tui_components::button::ButtonState::Normal
            } else {
                peri_tui_components::button::ButtonState::Disabled
            },
            peri_tui_components::button::ButtonTone::Secondary,
        );
        if enabled {
            hits.region(Layer::Base, rect, intent);
        }
        x = rect.right().saturating_add(2);
    }
}

fn render_empty(buf: &mut Buffer, rows: &mut Rows, title: &str, hint: &str) {
    render_wrapped(buf, rows, title, widgets::title_style());
    render_wrapped(buf, rows, hint, widgets::muted_style());
}

fn render_wrapped(buf: &mut Buffer, rows: &mut Rows, body: &str, style: ratatui::style::Style) {
    let height = widgets::wrapped_height(body, rows.width());
    widgets::render_body(buf, rows.take(height), body, style);
}

fn unix_now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[cfg(test)]
#[path = "vaults_test.rs"]
mod tests;
