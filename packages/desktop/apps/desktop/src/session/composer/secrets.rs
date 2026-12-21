//! Per-scope composer secret bar and attached secret chips (`packages/app/src/secrets/composer-secret-state.ts`,
//! `composer/composer.tsx`, `composer/editor/editor.tsx`, `opencode#68325`).

use opencode_i18n::t;
use opencode_kit::model::{AttachedSecret, parse_secret_command_name};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::{WireError, WireKind};
use opencode_ui::secret_bar::{self, BarState, ProjectOption};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Tx, el};
use rustc_hash::FxHashMap;
use session_view::composer::attachments::{remove_button, secret_card};

use crate::palette::Pal;
use crate::{App, Route, Source};

const KEY_PREFIX: &str = "composer-secret";

#[derive(Default)]
struct ScopedEntry {
    draft: Option<BarState>,
    attached: Vec<AttachedSecret>,
}

/// Per-scope composer secret state stored in `App::kernel.slots`, keyed by the app's own
/// `session:`/`draft:`/`dir:` scope keys (trusted internal strings, so `Fx` hashing).
#[derive(Default)]
pub(crate) struct ComposerSecrets {
    entries: FxHashMap<String, ScopedEntry>,
}

pub(crate) static COMPOSER_SECRETS: opencode_kernel::Slot<ComposerSecrets> = opencode_kernel::Slot::new();

impl ComposerSecrets {
    fn draft(&self, scope_key: &str) -> Option<&BarState> {
        self.entries.get(scope_key).and_then(|e| e.draft.as_ref())
    }

    fn draft_mut(&mut self, scope_key: &str) -> Option<&mut BarState> {
        self.entries.get_mut(scope_key).and_then(|e| e.draft.as_mut())
    }

    fn attached(&self, scope_key: &str) -> &[AttachedSecret] {
        self.entries.get(scope_key).map_or(&[], |e| e.attached.as_slice())
    }

    fn set_draft(&mut self, scope_key: String, bar: BarState) {
        let entry = self.entries.entry(scope_key).or_default();
        if let Some(mut old) = entry.draft.replace(bar) {
            old.clear_secret();
        }
    }

    fn prune_empty(&mut self, scope_key: &str) {
        if self.entries.get(scope_key).is_some_and(|e| e.draft.is_none() && e.attached.is_empty()) {
            self.entries.remove(scope_key);
        }
    }

    fn close(&mut self, scope_key: &str) {
        if let Some(entry) = self.entries.get_mut(scope_key)
            && let Some(mut old) = entry.draft.take()
        {
            old.clear_secret();
        }
        self.prune_empty(scope_key);
    }

    fn attach(&mut self, scope_key: String, secret: AttachedSecret) {
        let entry = self.entries.entry(scope_key).or_default();
        entry.attached.retain(|item| item.name != secret.name);
        entry.attached.push(secret);
    }

    fn detach(&mut self, scope_key: &str, name: &str) {
        if let Some(entry) = self.entries.get_mut(scope_key) {
            entry.attached.retain(|item| item.name != name);
        }
        self.prune_empty(scope_key);
    }

    fn clear_attached(&mut self, scope_key: &str) {
        if let Some(entry) = self.entries.get_mut(scope_key) {
            entry.attached.clear();
        }
        self.prune_empty(scope_key);
    }

    fn take_attached(&mut self, scope_key: &str) -> Vec<AttachedSecret> {
        let Some(entry) = self.entries.get_mut(scope_key) else { return Vec::new() };
        let taken = std::mem::take(&mut entry.attached);
        self.prune_empty(scope_key);
        taken
    }

    fn restore(&mut self, scope_key: String, items: Vec<AttachedSecret>) {
        if items.is_empty() {
            return;
        }
        for secret in items {
            self.attach(scope_key.clone(), secret);
        }
    }

    pub(crate) fn has_server(&self, server: &ServerKey) -> bool {
        self.entries.keys().any(|k| scope_matches_server(k, server))
    }

    pub(crate) fn has_pending_save(&self, server: &ServerKey) -> bool {
        self.entries
            .iter()
            .any(|(k, entry)| entry.draft.as_ref().is_some_and(|bar| bar.busy) && scope_matches_server(k, server))
    }

    pub(crate) fn cancel_pending_saves(&mut self, server: &ServerKey) {
        for (k, entry) in &mut self.entries {
            if let Some(bar) = entry.draft.as_mut()
                && bar.busy
                && scope_matches_server(k, server)
            {
                bar.busy = false;
            }
        }
    }

    pub(crate) fn forget_server(&mut self, server: &ServerKey) {
        self.entries.retain(|k, entry| {
            if !scope_matches_server(k, server) {
                return true;
            }
            if let Some(mut bar) = entry.draft.take() {
                bar.clear_secret();
            }
            entry.attached.clear();
            false
        });
        if self.entries.is_empty() || self.entries.capacity() > self.entries.len().saturating_mul(2).max(8) {
            self.entries.shrink_to_fit();
        }
    }
}

fn scope_matches_server(scope_key: &str, server: &ServerKey) -> bool {
    let Some(rest) = scope_key
        .strip_prefix("session:")
        .or_else(|| scope_key.strip_prefix("draft:"))
        .or_else(|| scope_key.strip_prefix("dir:"))
    else {
        return false;
    };
    let Some((raw, _)) = rest.split_once('\0') else { return false };
    raw == server.as_str()
        || (cfg!(target_arch = "wasm32")
            && crate::servers::runtime::same_peer_key(&ServerKey::new(raw), server))
}

/// Drops open secret drafts (clearing their secret values) and attached secret chips for `server`.
pub(crate) fn forget_server(app: &mut App, server: &ServerKey) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    crate::location_missing::split::lazy::cancel_for_server(app, server);
    if app.kernel.slots.try_untracked(&COMPOSER_SECRETS).is_some_and(|s| s.has_server(server)) {
        app.kernel.slots.get_mut(&COMPOSER_SECRETS).forget_server(server);
    }
}

/// Clears interrupted in-flight save flags for `server` while preserving open secret drafts and
/// attached secret chips when `refit` replaces a connection and drops its job queue.
pub(crate) fn cancel_pending_saves(app: &mut App, server: &ServerKey) {
    if app.kernel.slots.try_untracked(&COMPOSER_SECRETS).is_some_and(|s| s.has_pending_save(server)) {
        app.kernel.slots.get_mut(&COMPOSER_SECRETS).cancel_pending_saves(server);
    }
}

pub(crate) fn session_scope_key(server: &ServerKey, session_id: &str) -> String {
    format!("session:{}\0{}", server.as_str(), session_id)
}

/// Scope key isolating composer secrets by server and session, draft tab, or directory.
pub(crate) fn scope_key(s: &App) -> String {
    match &*s.route {
        Route::Session { server, id } => session_scope_key(server, id),
        Route::Draft(id) => {
            let server = s
                .tabs
                .iter()
                .find(|t| t.is_draft() && t.id == *id)
                .map_or_else(|| crate::servers::runtime::active(s), |t| &t.server);
            format!("draft:{}\0{}", server.as_str(), id)
        }
        Route::Home | Route::Automations => {
            let server = crate::servers::runtime::active(s);
            format!("dir:{}\0{}", server.as_str(), s.composer_directory())
        }
    }
}

fn current_project_id(s: &App) -> Option<String> {
    if let Route::Session { id, .. } = &*s.route
        && let Some(info) = s.session(id)
        && !info.project.is_empty()
    {
        return Some(info.project.as_str().to_owned());
    }
    let dir = s.composer_directory();
    if !dir.is_empty()
        && let Some(project) = s.project_at(&dir)
        && !project.id.is_empty()
    {
        return Some(project.id.clone());
    }
    None
}

fn current_projects(s: &App, draft_project_id: Option<&str>) -> Vec<ProjectOption> {
    let pid = draft_project_id
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .or_else(|| current_project_id(s));
    pid.map(|id| vec![ProjectOption { id, label: t!("settings.secrets.scope.currentProject").to_owned() }])
        .unwrap_or_default()
}

#[cold]
#[inline(never)]
fn format_wire_error(err: &WireError) -> String {
    match &err.kind {
        WireKind::Status { message: Some(m), .. } if !m.is_empty() => m.clone(),
        _ => err.to_string(),
    }
}

fn restore_composer_focus(s: &mut App, tx: &mut Tx) {
    if s.has_composer() && crate::auto_focus_composer(tx) {
        s.composer.focused = true;
        tx.focus("prompt", false);
    }
}

/// Opens the inline secret bar in `Add` mode with optional initial name.
pub(crate) fn open_add(s: &mut App, initial_name: &str, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (crate::location_missing::split::eager_module().secrets_open_add)(s, initial_name, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = crate::location_missing::split::ready_module(s) {
        let key = scope_key(s);
        crate::location_missing::split::lazy::cancel_secret(s, &key);
        (m.secrets_open_add)(s, initial_name, tx);
    } else {
        tx.instant();
        let key = scope_key(s);
        crate::location_missing::split::lazy::enqueue_secret_add(s, key, initial_name, tx);
    }
}

pub(crate) fn open_add_ready(s: &mut App, initial_name: &str, tx: &mut Tx) {
    tx.instant();
    let key = scope_key(s);
    let project_id = current_project_id(s);
    let has_project = project_id.is_some();
    let bar = BarState::new_add(initial_name, project_id, has_project);
    let focus_key = bar.initial_focus_key(KEY_PREFIX);
    s.composer.focused = false;
    s.kernel.slots.get_mut(&COMPOSER_SECRETS).set_draft(key, bar);
    tx.focus_when_shown(focus_key, tx.focus_visible());
}

/// Opens the inline secret bar from `/secret <args>`, discarding any trailing tokens after the name.
pub(crate) fn open_from_command(s: &mut App, raw_args: &str, tx: &mut Tx) {
    let name = parse_secret_command_name(raw_args);
    open_add(s, &name, tx);
}

/// Opens the inline secret bar in `Rotate` mode for an attached secret chip.
pub(crate) fn open_rotate(s: &mut App, secret: AttachedSecret, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (crate::location_missing::split::eager_module().secrets_open_rotate)(s, secret, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = crate::location_missing::split::ready_module(s) {
        let key = scope_key(s);
        crate::location_missing::split::lazy::cancel_secret(s, &key);
        (m.secrets_open_rotate)(s, secret, tx);
    } else {
        tx.instant();
        let key = scope_key(s);
        crate::location_missing::split::lazy::enqueue_secret_rotate(s, key, secret, tx);
    }
}

pub(crate) fn open_rotate_ready(s: &mut App, secret: AttachedSecret, tx: &mut Tx) {
    tx.instant();
    let key = scope_key(s);
    let bar = BarState::new_rotate(&secret.name, secret.scope, secret.project_id);
    let focus_key = bar.initial_focus_key(KEY_PREFIX);
    s.composer.focused = false;
    s.kernel.slots.get_mut(&COMPOSER_SECRETS).set_draft(key, bar);
    tx.focus_when_shown(focus_key, tx.focus_visible());
}

/// Fingerprint only the active scope's draft and chip references. An open bar
/// reserves the composer even before typing; never read the secret value.
pub(crate) fn hash_payload(s: &App, h: &mut std::hash::DefaultHasher) -> bool {
    use std::hash::Hash;
    let key = scope_key(s);
    let store = s.kernel.slots.untracked(&COMPOSER_SECRETS);
    let draft = store.draft(&key);
    let chips = store.attached(&key);
    draft.map(|bar| (&bar.name.text, bar.scope.as_str(), &bar.project_id)).hash(h);
    chips.len().hash(h);
    for chip in chips {
        (&chip.name, chip.scope.as_str(), &chip.project_id).hash(h);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let pending = if s.kernel.slots.version(&COMPOSER_SECRETS) == 0 {
        0u8.hash(h);
        false
    } else {
        crate::location_missing::split::lazy::hash_pending_secret(s, &key, h)
    };
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let pending = false;
    draft.is_some() || pending || !chips.is_empty()
}

pub(crate) fn has_open_draft(s: &App) -> bool {
    let key = scope_key(s);
    if s.kernel.slots.get(&COMPOSER_SECRETS).draft(&key).is_some() {
        return true;
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if s.kernel.slots.version(&COMPOSER_SECRETS) != 0 {
        return crate::location_missing::split::lazy::has_pending_secret(s, &key);
    }
    false
}

pub(crate) fn cancel(s: &mut App, tx: &mut Tx) {
    tx.instant();
    let key = scope_key(s);
    s.kernel.slots.get_mut(&COMPOSER_SECRETS).close(&key);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    crate::location_missing::split::lazy::cancel_secret(s, &key);
    restore_composer_focus(s, tx);
}

fn save(s: &mut App, tx: &mut Tx) {
    tx.instant();
    let key = scope_key(s);
    let draft_pid = s
        .kernel
        .slots
        .get(&COMPOSER_SECRETS)
        .draft(&key)
        .and_then(|b| b.project_id.clone());
    let projects = current_projects(s, draft_pid.as_deref());
    let validated = {
        let Some(bar) = s.kernel.slots.get_mut(&COMPOSER_SECRETS).draft_mut(&key) else {
            return;
        };
        if bar.busy {
            return;
        }
        match bar.validate(&projects) {
            Ok(v) => v,
            Err(_) => return,
        }
    };
    if !matches!(*s.source, Source::Live { .. }) {
        if let Some(bar) = s.kernel.slots.get_mut(&COMPOSER_SECRETS).draft_mut(&key) {
            bar.error = Some(t!("rune.composer.needServer.description").to_owned());
        }
        return;
    }
    if !s.can_write() {
        if let Some(bar) = s.kernel.slots.get_mut(&COMPOSER_SECRETS).draft_mut(&key) {
            bar.error = Some(t!("rune.jobs.readOnly").to_owned());
        }
        return;
    }
    if let Some(bar) = s.kernel.slots.get_mut(&COMPOSER_SECRETS).draft_mut(&key) {
        bar.busy = true;
    }
    let scope_for_reply = key.clone();
    let expected_server = crate::servers::runtime::active(s).clone();
    s.job_async(move |srv| async move {
        let result = srv
            .set_secret(&validated.name, &validated.value, validated.scope, validated.project_id.as_deref())
            .await
            .map(|_| ())
            .map_err(|e| format_wire_error(&e));
        let attached = AttachedSecret {
            name: validated.name.clone(),
            scope: validated.scope,
            project_id: validated.project_id,
        };
        let rotate = validated.rotate;
        Box::new(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            match result {
                Ok(()) => {
                    let title = if rotate {
                        t!("settings.secrets.toast.rotated", name = attached.name.as_str())
                    } else {
                        t!("settings.secrets.toast.saved", name = attached.name.as_str())
                    };
                    crate::status_toast::succeed(s, title, "");
                    let store = s.kernel.slots.get_mut(&COMPOSER_SECRETS);
                    store.attach(scope_for_reply.clone(), attached);
                    store.close(&scope_for_reply);
                    if scope_key(s) == scope_for_reply && crate::servers::runtime::same_peer_key(crate::servers::runtime::active(s), &expected_server) {
                        restore_composer_focus(s, tx);
                    }
                }
                Err(msg) => {
                    if let Some(bar) = s.kernel.slots.get_mut(&COMPOSER_SECRETS).draft_mut(&scope_for_reply) {
                        bar.busy = false;
                        bar.error = Some(msg);
                    }
                }
            }
        }) as crate::jobs::Apply
    });
}

/// Captures attached secrets for `key` (`composerSecrets.attached`).
pub(crate) fn capture_for(s: &App, key: &str) -> Vec<AttachedSecret> {
    if !crate::session::meta::flags::env_secrets_for_composer(s) {
        return Vec::new();
    }
    s.kernel.slots.get(&COMPOSER_SECRETS).attached(key).to_vec()
}

/// Captures attached secrets for the active composer scope (`composerSecrets.attached`).
pub(crate) fn capture(s: &App) -> Vec<AttachedSecret> {
    let key = scope_key(s);
    capture_for(s, &key)
}

/// Whether `key` has attached secrets stored, regardless of the feature flag.
pub(crate) fn has_attached_for(s: &App, key: &str) -> bool {
    s.kernel.slots.try_untracked(&COMPOSER_SECRETS).is_some_and(|store| !store.attached(key).is_empty())
}

/// Drains and returns raw attached secrets for `key` regardless of the feature flag.
pub(crate) fn take_attached_for(s: &mut App, key: &str) -> Vec<AttachedSecret> {
    if !has_attached_for(s, key) {
        return Vec::new();
    }
    s.kernel.slots.get_mut(&COMPOSER_SECRETS).take_attached(key)
}

/// Clears attached secrets for `key` after sending.
pub(crate) fn clear_attached_for(s: &mut App, key: &str) {
    if s.kernel.slots.untracked(&COMPOSER_SECRETS).attached(key).is_empty() {
        return;
    }
    s.kernel.slots.get_mut(&COMPOSER_SECRETS).clear_attached(key);
}

/// Clears attached secrets for the active composer scope after sending.
pub(crate) fn clear_attached(s: &mut App) {
    let key = scope_key(s);
    clear_attached_for(s, &key);
}

/// Restores attached secrets into `key` (merging without duplicates).
pub(crate) fn restore_for(s: &mut App, key: String, items: Vec<AttachedSecret>) {
    if items.is_empty() {
        return;
    }
    s.kernel.slots.get_mut(&COMPOSER_SECRETS).restore(key, items);
}

/// Restores attached secrets into the active composer scope (e.g. on failed send).
pub(crate) fn restore(s: &mut App, items: Vec<AttachedSecret>) {
    if items.is_empty() {
        return;
    }
    restore_for(s, scope_key(s), items);
}

fn bar_mut(s: &mut App) -> Option<&mut BarState> {
    let key = scope_key(s);
    s.kernel.slots.get_mut(&COMPOSER_SECRETS).draft_mut(&key)
}

/// Inline secret bar shown above composer attachments while a draft is open.
pub(crate) fn bar_view(s: &App, p: &Pal) -> Option<El> {
    if s.kernel.slots.version(&COMPOSER_SECRETS) == 0 {
        let _sub = s.kernel.slots.get(&COMPOSER_SECRETS);
        return None;
    }
    if !crate::session::meta::flags::env_secrets_for_composer(s) {
        return None;
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (crate::location_missing::split::eager_module().secrets_bar_view)(s, p)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = crate::location_missing::split::lazy::ready_tracked(s) {
            if let Some(view) = (m.secrets_bar_view)(s, p) {
                return Some(view);
            }
            let key = scope_key(s);
            return crate::location_missing::split::lazy::render_secrets_bar(s, p, &key, false);
        }
        let key = scope_key(s);
        let has_draft = s.kernel.slots.get(&COMPOSER_SECRETS).draft(&key).is_some();
        crate::location_missing::split::lazy::render_secrets_bar(s, p, &key, has_draft)
    }
}

pub(crate) fn bar_view_ready(s: &App, p: &Pal) -> Option<El> {
    if !crate::session::meta::flags::env_secrets_for_composer(s) {
        return None;
    }
    let key = scope_key(s);
    let bar = s.kernel.slots.get(&COMPOSER_SECRETS).draft(&key)?;
    let projects = current_projects(s, bar.project_id.as_deref());
    Some(
        el().key("composer-secret-bar")
            .w_full()
            .px(8.0)
            .pt(8.0)
            .child(secret_bar::view::<App>(s, p, KEY_PREFIX, bar, &projects, bar_mut, save, cancel)),
    )
}

/// Attached secret chips shown in the composer's attachment strip (`editor.tsx:957-983`).
pub(crate) fn chips(s: &App, p: &Pal) -> Vec<El> {
    if s.kernel.slots.version(&COMPOSER_SECRETS) == 0 {
        let _sub = s.kernel.slots.get(&COMPOSER_SECRETS);
        return Vec::new();
    }
    if !crate::session::meta::flags::env_secrets_for_composer(s) {
        return Vec::new();
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (crate::location_missing::split::eager_module().secrets_chips)(s, p)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = crate::location_missing::split::lazy::ready_tracked(s) {
            return (m.secrets_chips)(s, p);
        }
        let key = scope_key(s);
        let count = s.kernel.slots.get(&COMPOSER_SECRETS).attached(&key).len();
        if count == 0 {
            return Vec::new();
        }
        crate::location_missing::split::lazy::render_secrets_chips(s, p, count)
    }
}

pub(crate) fn chips_ready(s: &App, p: &Pal) -> Vec<El> {
    if !crate::session::meta::flags::env_secrets_for_composer(s) {
        return Vec::new();
    }
    let key = scope_key(s);
    let list = s.kernel.slots.get(&COMPOSER_SECRETS).attached(&key);
    list.iter()
        .map(|sec| {
            let click_secret = sec.clone();
            let remove_name = sec.name.clone();
            let scope_for_remove = key.clone();
            let card = secret_card(p, &sec.name, sec.scope, true)
                .role("button")
                .label(sec.name.clone())
                .focusable(true)
                .help(t!("ui.secret.card.tooltip"))
                .help_above()
                .on_press(move |s: &mut App, tx: &mut Tx| open_rotate(s, click_secret.clone(), tx));
            let remove = remove_button(p, &sec.name, 160.0, move |s: &mut App| {
                s.kernel.slots.get_mut(&COMPOSER_SECRETS).detach(&scope_for_remove, &remove_name);
            });
            with_prefixed_key("secret-", &sec.name, |k| el().key(k))
                .self_start()
                .radius(6.0)
                .hover_group_focus()
                .child(card)
                .child(remove)
        })
        .collect()
}