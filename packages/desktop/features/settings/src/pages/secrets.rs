//! Settings > Secrets (`packages/app/src/settings/secrets/secrets.tsx`, `opencode#68325`):
//! lists write-only environment secret metadata grouped into Global and Project sections,
//! supports adding, rotating, and deleting secrets via `/api/experimental/secret`, and hides
//! itself whenever the server's `env_secrets` flag is off.

use opencode_i18n::t;
use opencode_kit::model::{EnvSecretScope, EnvSecretSummary};
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::PopupHost;
use opencode_ui::secret_bar::{self, BarState, ProjectOption};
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

/// Fetches the selected server's secret metadata list (`GET /api/experimental/secret`).
pub fn load(host: &mut dyn SettingsHost) {
    let server = host.settings_pages().server.key.clone();
    let st = &mut host.settings_pages_mut().secrets;
    if st.server != server {
        st.server = server.clone();
        st.items.clear();
        st.removing = None;
        st.close_editor();
        st.loading = true;
    } else if st.items.is_empty() {
        st.loading = true;
    }
    host.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::LoadSecrets { server },
    });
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
    tx.instant();
    if host.settings_pages().secrets.server != server {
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
    tx.instant();
    if host.settings_pages().secrets.server != server {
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
    tx.instant();
    if host.settings_pages().secrets.server != server {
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

fn open_add(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    let options = project_options(host);
    let default_project = options.first().map(|p| p.id.clone());
    let bar = BarState::new_add("", default_project, !options.is_empty());
    let focus_key = bar.initial_focus_key(KEY_PREFIX);
    host.settings_pages_mut().secrets.editor = Some(bar);
    tx.focus_when_shown(focus_key, tx.focus_visible());
}

fn open_rotate(host: &mut dyn SettingsHost, item: EnvSecretSummary, tx: &mut Tx) {
    tx.instant();
    let bar = BarState::new_rotate(&item.name, item.scope, item.project_id);
    let focus_key = bar.initial_focus_key(KEY_PREFIX);
    host.settings_pages_mut().secrets.editor = Some(bar);
    tx.focus_when_shown(focus_key, tx.focus_visible());
}

fn submit_editor(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    let options = project_options(host);
    let validated = {
        let Some(ed) = &mut host.settings_pages_mut().secrets.editor else { return };
        if ed.busy {
            return;
        }
        match ed.validate(&options) {
            Ok(v) => {
                ed.busy = true;
                v
            }
            Err(_) => return,
        }
    };
    let server = host.settings_pages().server.key.clone();
    host.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::SaveSecret {
            server,
            rotate: validated.rotate,
            name: validated.name,
            value: validated.value,
            scope: validated.scope,
            project_id: validated.project_id,
        },
    });
}

fn cancel_editor(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    host.settings_pages_mut().secrets.close_editor();
}

fn remove_secret(host: &mut dyn SettingsHost, item: EnvSecretSummary, tx: &mut Tx) {
    tx.instant();
    let key = row_key(&item);
    let server = host.settings_pages().server.key.clone();
    host.settings_pages_mut().secrets.removing = Some(key.clone());
    host.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::RemoveSecret {
            server,
            key,
            name: item.name,
            scope: item.scope,
            project_id: item.project_id,
        },
    });
}

fn editor_mut<H: SettingsHost + 'static>(s: &mut H) -> Option<&mut BarState> {
    s.settings_pages_mut().secrets.editor.as_mut()
}

fn submit_bar<H: SettingsHost + 'static>(s: &mut H, tx: &mut Tx) {
    submit_editor(s, tx);
}

fn cancel_bar<H: SettingsHost + 'static>(s: &mut H, tx: &mut Tx) {
    cancel_editor(s, tx);
}

fn render_rows<H: SettingsHost + 'static>(
    s: &H,
    p: &Pal,
    key: &str,
    items: &[&EnvSecretSummary],
    options: &[ProjectOption],
) -> El {
    let removing = s.settings_pages().secrets.removing.as_deref();
    let rows: Vec<El> = items
        .iter()
        .map(|item| {
            let rk = row_key(item);
            let badge_label = match item.scope {
                EnvSecretScope::Global => t!("settings.secrets.scope.global").to_owned(),
                EnvSecretScope::Project => project_label(options, item.project_id.as_deref()),
            };
            let title = row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(text(item.name.clone()).font(SECRET_NAME).color(p.text).truncate())
                .child(widgets::badge(p, badge_label));
            let desc = row()
                .center_y()
                .gap(6.0)
                .child(text("••••••••").font(SECRET_MASK).color(p.muted))
                .child(text("·").font(SECRET_META).color(p.muted))
                .child(
                    text(t!("settings.secrets.updatedAt", date = format_date(item.time_updated)))
                        .font(SECRET_META)
                        .color(p.muted),
                );
            let copy = col().grow(1.0).shrink().min_w(0.0).gap(4.0).child(title).child(desc);
            let item_rotate = (*item).clone();
            let item_delete = (*item).clone();
            let deleting = removing == Some(rk.as_str());
            let controls = row()
                .center_y()
                .gap(6.0)
                .child(ghost_button::<H>(
                    p,
                    &format!("secret-rotate-{rk}"),
                    t!("settings.secrets.action.rotate"),
                    None,
                    true,
                    true,
                    move |host, tx| open_rotate(host, item_rotate.clone(), tx),
                ))
                .child(ghost_button::<H>(
                    p,
                    &format!("secret-delete-{rk}"),
                    t!("common.delete"),
                    None,
                    true,
                    !deleting,
                    move |host, tx| remove_secret(host, item_delete.clone(), tx),
                ));
            row()
                .key(format!("setting-secret-{rk}"))
                .w_full()
                .py(16.0)
                .gap(16.0)
                .center_y()
                .justify_between()
                .child(copy)
                .child(controls)
        })
        .collect();
    crate::list(p, key, rows)
}

/// Settings > Secrets (`SettingsSecrets`, `settings/secrets/secrets.tsx`).
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let st = &s.settings_pages().secrets;
    let options = project_options(s);
    let add_btn = |key: &'static str| {
        widgets::button(t!("settings.secrets.action.add"), ButtonVariant::Neutral)
            .icon(&ic::PLUS)
            .on_press(|s: &mut H, tx: &mut Tx| open_add(s, tx))
            .build(&kit(p))
            .key(key)
    };
    let actions = row()
        .center_y()
        .gap(8.0)
        .children(super::servers::switcher(s, p))
        .child(add_btn("settings-secrets-add"));
    let header = header_with(
        p,
        t!("settings.secrets.title"),
        t!("settings.secrets.description"),
        Some(actions),
    );

    let mut body = col().key("settings-secrets").w_full().gap(24.0);
    if let Some(editor) = &st.editor {
        body = body.child(secret_bar::view::<H>(
            s,
            p,
            KEY_PREFIX,
            editor,
            &options,
            editor_mut::<H>,
            submit_bar::<H>,
            cancel_bar::<H>,
        ));
    }

    let global: Vec<&EnvSecretSummary> = st.items.iter().filter(|i| i.scope == EnvSecretScope::Global).collect();
    let project: Vec<&EnvSecretSummary> = st.items.iter().filter(|i| i.scope == EnvSecretScope::Project).collect();

    if !st.loading && st.items.is_empty() && st.editor.is_none() {
        let empty = row()
            .key("settings-secrets-empty")
            .w_full()
            .px(16.0)
            .py(14.0)
            .gap(16.0)
            .center_y()
            .justify_between()
            .radius(8.0)
            .box_shadow(Pal::ring_in(p.border_muted))
            .child(
                row()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .center_y()
                    .gap(10.0)
                    .child(icon(&ic::LOCK, 14.0).color(p.icon_muted))
                    .child(text(t!("settings.secrets.empty.description")).font(EMPTY_TEXT).color(p.muted).wrap()),
            )
            .child(add_btn("settings-secrets-empty-add"));
        body = body.child(empty);
    } else if !st.loading && !st.items.is_empty() {
        if !global.is_empty() {
            body = body.child(
                col()
                    .key("settings-secrets-global")
                    .w_full()
                    .gap(8.0)
                    .child(text(t!("settings.secrets.section.global")).font(SECTION_HEAD).color(p.muted))
                    .child(render_rows(s, p, "settings-secrets-global-list", &global, &options)),
            );
        }
        if !project.is_empty() {
            body = body.child(
                col()
                    .key("settings-secrets-project")
                    .w_full()
                    .gap(8.0)
                    .child(text(t!("settings.secrets.section.project")).font(SECTION_HEAD).color(p.muted))
                    .child(render_rows(s, p, "settings-secrets-project-list", &project, &options)),
            );
        }
    }

    page_with(p, "settings-secrets-page", header, body, true)
}