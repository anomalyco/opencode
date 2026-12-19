//! Settings > Secrets (`packages/app/src/settings/secrets/secrets.tsx`, `opencode#68325`):
//! lists write-only environment secret metadata grouped into Global and Project sections,
//! supports adding, rotating, and deleting secrets via `/api/experimental/secret`, and hides
//! itself whenever the server's `env_secrets` flag is off.

use opencode_i18n::t;
use opencode_kit::model::{EnvSecretScope, EnvSecretSummary};
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::PopupHost;
use opencode_ui::secret_bar::{self, BarState, ProjectOption, ValidatedSecret};
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets;
use rune::{El, TextStyle, Tx, col, icon, row, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use super::{Page, ghost_button, header_with, page_with, projects};
use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};

const KEY_PREFIX: &str = "settings-secret";
const SECRET_NAME: TextStyle = TextStyle::new(13.0, 530.0).mono().lh(18.0);
const SECRET_MASK: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(16.0).tracking(1.2);
const SECRET_META: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const SECTION_HEAD: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const EMPTY_TEXT: TextStyle = TextStyle::new(13.0, 440.0).lh(18.0);

/// Page state held under `pages::State::secrets` while Settings is open.
pub struct State {
    pub server: ServerKey,
    pub items: Vec<EnvSecretSummary>,
    pub loading: bool,
    pub removing: Option<String>,
    pub editor: Option<BarState>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            server: ServerKey::sidecar(),
            items: Vec::new(),
            loading: false,
            removing: None,
            editor: None,
        }
    }
}

impl State {
    pub fn close_editor(&mut self) {
        if let Some(mut ed) = self.editor.take() {
            ed.clear_secret();
        }
    }

    pub fn blur(&mut self) {
        if let Some(ed) = &mut self.editor {
            ed.blur();
        }
    }
}

fn row_key(item: &EnvSecretSummary) -> String {
    format!("{}:{}:{}", item.scope.as_str(), item.project_id.as_deref().unwrap_or(""), item.name)
}

fn project_options(s: &dyn SettingsHost) -> Vec<ProjectOption> {
    let mut out = Vec::new();
    for p in s.projects() {
        if !out.iter().any(|existing: &ProjectOption| existing.id == p.id) {
            out.push(ProjectOption { id: p.id.clone(), label: projects::name(p) });
        }
    }
    out
}

fn project_label(options: &[ProjectOption], project_id: Option<&str>) -> String {
    let Some(pid) = project_id.filter(|s| !s.is_empty()) else {
        return t!("settings.secrets.scope.project").to_owned();
    };
    options
        .iter()
        .find(|item| item.id == pid)
        .map(|item| item.label.clone())
        .unwrap_or_else(|| pid.to_owned())
}

/// Converts a Unix timestamp in milliseconds to `YYYY-MM-DD` (UTC civil date).
fn format_date(ms: u64) -> String {
    if ms == 0 {
        return "—".to_owned();
    }
    let days = (ms / 86_400_000) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

/// Runs `request` against Settings' selected server.
fn spawn(host: &mut dyn SettingsHost, request: impl FnOnce(ServerKey) -> SettingsRequest) {
    let server = host.settings_pages().server.key.clone();
    host.spawn_job(SettingsJob::ForServer { server: server.clone(), request: request(server) });
}

/// Repaints at once, and tells whether a reply for `server` came after the page moved on.
fn stale(host: &dyn SettingsHost, server: &ServerKey, tx: &mut Tx) -> bool {
    tx.instant();
    host.settings_pages().secrets.server != *server
}

/// Fetches the selected server's secret metadata list (`GET /api/experimental/secret`).
pub fn load(host: &mut dyn SettingsHost) {
    let server = host.settings_pages().server.key.clone();
    let st = &mut host.settings_pages_mut().secrets;
    if st.server != server {
        st.server = server;
        st.items.clear();
        st.removing = None;
        st.close_editor();
        st.loading = true;
    } else if st.items.is_empty() {
        st.loading = true;
    }
    spawn(host, |server| SettingsRequest::LoadSecrets { server });
}

/// Refreshes the list when the server emits `env_secret.updated` while Secrets is open.
pub fn on_updated(host: &mut dyn SettingsHost) {
    if host.settings_open() && host.settings_pages().page == Page::Secrets {
        load(host);
    }
}

/// Redirects away from `Page::Secrets` once the server's flags load with `env_secrets == false`
/// (`settings/shell.tsx:211-213`).
pub fn poll(host: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    if !host.settings_open() || host.settings_pages().page != Page::Secrets {
        return false;
    }
    let key = host.settings_pages().server.key.clone();
    if host.env_secrets_flag(&key) == Some(false) {
        super::open_page(host, Page::General, tx);
        return true;
    }
    false
}

pub(crate) fn apply_loaded(
    host: &mut dyn SettingsHost,
    server: ServerKey,
    result: Result<Vec<EnvSecretSummary>, String>,
    tx: &mut Tx,
) {
    if stale(host, &server, tx) {
        return;
    }
    let st = &mut host.settings_pages_mut().secrets;
    st.loading = false;
    match result {
        Ok(items) => st.items = items,
        Err(msg) => host.toast_fail(t!("common.requestFailed").into(), msg),
    }
}

pub(crate) fn apply_saved(
    host: &mut dyn SettingsHost,
    server: ServerKey,
    rotate: bool,
    name: String,
    result: Result<(), String>,
    tx: &mut Tx,
) {
    if stale(host, &server, tx) {
        return;
    }
    match result {
        Ok(()) => {
            host.settings_pages_mut().secrets.close_editor();
            let title = if rotate {
                t!("settings.secrets.toast.rotated", name = name)
            } else {
                t!("settings.secrets.toast.saved", name = name)
            };
            host.toast_succeed(title, String::new());
            load(host);
        }
        Err(msg) => {
            if let Some(ed) = &mut host.settings_pages_mut().secrets.editor {
                ed.busy = false;
                ed.error = Some(msg);
            }
        }
    }
}

pub(crate) fn apply_removed(
    host: &mut dyn SettingsHost,
    server: ServerKey,
    key: String,
    name: String,
    result: Result<(), String>,
    tx: &mut Tx,
) {
    if stale(host, &server, tx) {
        return;
    }
    let st = &mut host.settings_pages_mut().secrets;
    if st.removing.as_deref() == Some(key.as_str()) {
        st.removing = None;
    }
    match result {
        Ok(()) => {
            host.toast_succeed(t!("settings.secrets.toast.deleted", name = name), String::new());
            load(host);
        }
        Err(msg) => host.toast_fail(t!("common.requestFailed").into(), msg),
    }
}

fn open_editor(host: &mut dyn SettingsHost, bar: BarState, tx: &mut Tx) {
    tx.instant();
    let focus_key = bar.initial_focus_key(KEY_PREFIX);
    host.settings_pages_mut().secrets.editor = Some(bar);
    tx.focus_when_shown(focus_key, tx.focus_visible());
}

fn open_add(host: &mut dyn SettingsHost, tx: &mut Tx) {
    let options = project_options(host);
    let default_project = options.first().map(|p| p.id.clone());
    open_editor(host, BarState::new_add("", default_project, !options.is_empty()), tx);
}

fn open_rotate(host: &mut dyn SettingsHost, item: EnvSecretSummary, tx: &mut Tx) {
    open_editor(host, BarState::new_rotate(&item.name, item.scope, item.project_id), tx);
}

fn submit_editor(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    let options = project_options(host);
    let Some(ed) = host.settings_pages_mut().secrets.editor.as_mut().filter(|ed| !ed.busy) else { return };
    let Ok(ValidatedSecret { name, value, scope, project_id, rotate }) = ed.validate(&options) else { return };
    ed.busy = true;
    spawn(host, |server| SettingsRequest::SaveSecret { server, rotate, name, value, scope, project_id });
}

fn cancel_editor(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    host.settings_pages_mut().secrets.close_editor();
}

fn remove_secret(host: &mut dyn SettingsHost, item: EnvSecretSummary, tx: &mut Tx) {
    tx.instant();
    let key = row_key(&item);
    host.settings_pages_mut().secrets.removing = Some(key.clone());
    let EnvSecretSummary { name, scope, project_id, .. } = item;
    spawn(host, |server| SettingsRequest::RemoveSecret { server, key, name, scope, project_id });
}

#[inline(never)]
fn secret_action_keys(rk: &str) -> (String, String) {
    (format!("secret-rotate-{rk}"), format!("secret-delete-{rk}"))
}

#[inline(never)]
fn secret_row_frame(p: &Pal, rk: &str, item: &EnvSecretSummary, options: &[ProjectOption], rotate: El, delete: El) -> El {
    let badge_label = match item.scope {
        EnvSecretScope::Global => t!("settings.secrets.scope.global").to_owned(),
        EnvSecretScope::Project => project_label(options, item.project_id.as_deref()),
    };
    let title = row().w_full().center_y().gap(8.0).child(text(item.name.clone()).font(SECRET_NAME).color(p.text).truncate()).child(widgets::badge(p, badge_label));
    let desc = row()
        .center_y()
        .gap(6.0)
        .child(text("••••••••").font(SECRET_MASK).color(p.muted))
        .child(text("·").font(SECRET_META).color(p.muted))
        .child(text(t!("settings.secrets.updatedAt", date = format_date(item.time_updated))).font(SECRET_META).color(p.muted));
    let copy = col().grow(1.0).shrink().min_w(0.0).gap(4.0).child(title).child(desc);
    let controls = row().center_y().gap(6.0).child(rotate).child(delete);
    with_prefixed_key("setting-secret-", rk, |k| row().key(k)).w_full().py(16.0).gap(16.0).center_y().justify_between().child(copy).child(controls)
}

#[inline(never)]
fn render_rows<H: SettingsHost + 'static>(s: &H, p: &Pal, key: &str, items: &[&EnvSecretSummary], options: &[ProjectOption]) -> El {
    let removing = s.settings_pages().secrets.removing.as_deref();
    let rows: Vec<El> = items
        .iter()
        .map(|item| {
            let rk = row_key(item);
            let (rotate_key, delete_key) = secret_action_keys(&rk);
            let (item_rotate, item_delete) = ((*item).clone(), (*item).clone());
            let deleting = removing == Some(rk.as_str());
            let rotate = ghost_button::<H>(p, &rotate_key, t!("settings.secrets.action.rotate"), None, true, true, move |host, tx| {
                open_rotate(host, item_rotate.clone(), tx)
            });
            let delete = ghost_button::<H>(p, &delete_key, t!("common.delete"), None, true, !deleting, move |host, tx| {
                remove_secret(host, item_delete.clone(), tx)
            });
            secret_row_frame(p, &rk, item, options, rotate, delete)
        })
        .collect();
    crate::list(p, key, rows)
}

#[inline(never)]
fn add_secret_button<H: SettingsHost + 'static>(p: &Pal, key: &'static str) -> El {
    widgets::button(t!("settings.secrets.action.add"), ButtonVariant::Neutral)
        .icon(&ic::PLUS)
        .on_press(|s: &mut H, tx: &mut Tx| open_add(s, tx))
        .build(&kit(p))
        .key(key)
}

#[inline(never)]
fn partition_secrets(items: &[EnvSecretSummary]) -> (Vec<&EnvSecretSummary>, Vec<&EnvSecretSummary>) {
    let global = items.iter().filter(|i| i.scope == EnvSecretScope::Global).collect();
    let project = items.iter().filter(|i| i.scope == EnvSecretScope::Project).collect();
    (global, project)
}

#[inline(never)]
fn secrets_header(p: &Pal, switcher: Option<El>, add: El) -> El {
    let actions = row().center_y().gap(8.0).children(switcher.map(|sw| sw.mr(0.0))).child(add);
    header_with(p, t!("settings.secrets.title"), t!("settings.secrets.description"), Some(actions))
}

#[inline(never)]
fn secrets_empty_card(p: &Pal, add: El) -> El {
    row()
        .key("settings-secrets-empty")
        .w_full()
        .px(16.0)
        .py(14.0)
        .gap(16.0)
        .center_y()
        .justify_between()
        .radius(8.0)
        .box_shadow(Pal::ring_in(p.border_muted))
        .child(row().grow(1.0).shrink().min_w(0.0).center_y().gap(10.0).child(icon(&ic::LOCK, 14.0).color(p.icon_muted)).child(
            text(t!("settings.secrets.empty.description")).font(EMPTY_TEXT).color(p.muted).wrap(),
        ))
        .child(add)
}

#[inline(never)]
fn secrets_section(p: &Pal, key: &'static str, title: &'static str, list: El) -> El {
    col().key(key).w_full().gap(8.0).child(text(title).font(SECTION_HEAD).color(p.muted)).child(list)
}

#[inline(never)]
fn secrets_page_frame(p: &Pal, header: El, editor: Option<El>, sections: Vec<El>) -> El {
    let body = col().key("settings-secrets").w_full().gap(24.0).children(editor).children(sections);
    page_with(p, "settings-secrets-page", header, body, true)
}

/// Settings > Secrets (`SettingsSecrets`, `settings/secrets/secrets.tsx`).
#[inline(never)]
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let st = &s.settings_pages().secrets;
    let options = project_options(s);
    let header = secrets_header(p, super::servers::switcher(s, p), add_secret_button::<H>(p, "settings-secrets-add"));
    let editor = st.editor.as_ref().map(|editor| {
        secret_bar::view::<H>(
            s,
            p,
            KEY_PREFIX,
            editor,
            &options,
            |s: &mut H| s.settings_pages_mut().secrets.editor.as_mut(),
            |s: &mut H, tx: &mut Tx| submit_editor(s, tx),
            |s: &mut H, tx: &mut Tx| cancel_editor(s, tx),
        )
    });

    let mut sections = Vec::new();
    if !st.loading && st.items.is_empty() && st.editor.is_none() {
        sections.push(secrets_empty_card(p, add_secret_button::<H>(p, "settings-secrets-empty-add")));
    } else if !st.loading && !st.items.is_empty() {
        let (global, project) = partition_secrets(&st.items);
        for (key, list_key, title, items) in [
            ("settings-secrets-global", "settings-secrets-global-list", t!("settings.secrets.section.global"), &global),
            ("settings-secrets-project", "settings-secrets-project-list", t!("settings.secrets.section.project"), &project),
        ] {
            if !items.is_empty() {
                sections.push(secrets_section(p, key, title, render_rows(s, p, list_key, items, &options)));
            }
        }
    }

    secrets_page_frame(p, header, editor, sections)
}