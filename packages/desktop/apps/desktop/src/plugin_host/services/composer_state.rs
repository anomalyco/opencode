//! Kernel-registered state for plugin composer ghost text (explicit state machine per plugin,
//! sanitized single-line, cleared on edit, submit, route switch, and plugin reload) and plugin
//! composer attachments (strictly plugin-owned, unified with `features/annotations`).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_kernel::Slot;
use opencode_kit::model::{CommentOrigin, FileComment, NoteComment, PromptComment};
use opencode_plugin_spec as spec;
use rune::Tx;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{App, Route};

const MAX_GHOST_CHARS: usize = 200;

pub use opencode_plugin_spec::{
    ComposerAttachmentPatch, ComposerFileAttachmentSpec, ComposerNoteAttachmentSpec,
};

/// Monotonic id generator for plugin-created composer attachments.
static NEXT_ATTACHMENT_ID: AtomicU64 = AtomicU64::new(1);

fn sanitize_ghost_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.is_ascii() {
        let slice = &trimmed[..trimmed.len().min(MAX_GHOST_CHARS)];
        if !slice.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\t')) {
            return slice.to_owned();
        }
        let mut out = String::with_capacity(slice.len());
        for b in slice.bytes() {
            out.push(if matches!(b, b'\r' | b'\n' | b'\t') { ' ' } else { b as char });
        }
        return out;
    }
    let mut out = String::with_capacity(trimmed.len().min(MAX_GHOST_CHARS * 4));
    for ch in trimmed.chars().take(MAX_GHOST_CHARS) {
        out.push(if matches!(ch, '\r' | '\n' | '\t') { ' ' } else { ch });
    }
    out
}

pub fn current_route_key(app: &App) -> String {
    match &*app.route {
        Route::Session { server, id } => format!("session:{}\0{id}", server.as_str()),
        Route::Draft(id) => {
            let srv = app.tabs.iter().find(|t| t.is_draft() && t.id == *id).map_or_else(|| crate::servers::runtime::active(app), |t| &t.server);
            format!("draft:{}\0{id}", srv.as_str())
        }
        _ => String::new(),
    }
}

pub(crate) fn route_key_matches(app: &App, key: &str) -> bool {
    let matches_pair = |prefix: &str, expected_id: &str, target: &opencode_kit::servers::ServerKey| {
        key.strip_prefix(prefix).and_then(|r| r.split_once('\0')).is_some_and(|(srv, id)| {
            id == expected_id && (srv == target.as_str() || (cfg!(target_arch = "wasm32") && crate::servers::runtime::same_peer_key(&opencode_kit::servers::ServerKey::new(srv), target)))
        })
    };
    match &*app.route {
        Route::Session { server, id } => matches_pair("session:", id.as_str(), server),
        Route::Draft(id) => {
            let srv = app.tabs.iter().find(|t| t.is_draft() && t.id == *id).map_or_else(|| crate::servers::runtime::active(app), |t| &t.server);
            matches_pair("draft:", id.as_str(), srv)
        }
        _ => key.is_empty(),
    }
}

/// Explicit state machine for one plugin's composer ghost text entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum GhostPhase {
    #[default]
    Empty,
    Active {
        vm: u64,
        text: String,
        kind: spec::GhostTextKind,
        seq: u64,
    },
}

pub enum GhostEvent {
    Set {
        plugin: String,
        vm: u64,
        text: String,
        kind: spec::GhostTextKind,
        route_key: String,
    },
    Clear {
        plugin: String,
    },
    ClearAll,
    RouteChanged(String),
    ReapPlugin {
        plugin: String,
        keep_vm: Option<u64>,
    },
}

#[derive(Default)]
pub struct GhostTextStore {
    seq: u64,
    version: u64,
    route_key: String,
    entries: BTreeMap<String, GhostPhase>,
    has_text_observer: Cell<bool>,
}

impl GhostTextStore {
    /// Steps the ghost-text store; returns `true` when visible ghost text changed.
    pub fn step(&mut self, event: GhostEvent) -> bool {
        let before = self.active().map(|(t, k)| (t.to_owned(), k));
        match event {
            GhostEvent::Set { plugin, vm, text, kind, route_key } => {
                let sanitized = sanitize_ghost_text(&text);
                if sanitized.is_empty() {
                    self.entries.remove(&plugin);
                } else {
                    if self.route_key != route_key {
                        self.entries.clear();
                        self.route_key = route_key;
                    }
                    self.seq = self.seq.wrapping_add(1);
                    self.entries.insert(plugin, GhostPhase::Active { vm, text: sanitized, kind, seq: self.seq });
                }
            }
            GhostEvent::Clear { plugin } => {
                self.entries.remove(&plugin);
            }
            GhostEvent::ClearAll => {
                self.entries.clear();
            }
            GhostEvent::RouteChanged(route_key) => {
                if self.route_key != route_key {
                    self.route_key = route_key;
                    self.entries.clear();
                }
            }
            GhostEvent::ReapPlugin { plugin, keep_vm } => {
                let drop_it = matches!(
                    self.entries.get(&plugin),
                    Some(GhostPhase::Active { vm, .. }) if Some(*vm) != keep_vm
                );
                if drop_it {
                    self.entries.remove(&plugin);
                }
            }
        }
        let changed = match (before.as_ref(), self.active()) {
            (Some((bt, bk)), Some((at, ak))) => bt.as_str() != at || *bk != ak,
            (None, None) => false,
            _ => true,
        };
        if changed {
            self.version = self.version.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Most recently set active ghost text `(text, kind)`, if any.
    pub fn active(&self) -> Option<(&str, &'static str)> {
        self.entries
            .values()
            .filter_map(|p| match p {
                GhostPhase::Active { text, kind, seq, .. } => Some((*seq, text.as_str(), kind.as_str())),
                GhostPhase::Empty => None,
            })
            .max_by_key(|(seq, _, _)| *seq)
            .map(|(_, text, kind)| (text, kind))
    }

    pub fn version(&self) -> u64 {
        self.version
    }
}

/// Kernel-registered slot storing per-plugin inline composer ghost text.
pub(crate) static COMPOSER_GHOST: Slot<GhostTextStore> = Slot::new();

/// Clears all plugin ghost text when the user edits or submits composer text.
pub fn on_composer_edit(app: &mut App) {
    if app.kernel.slots.untracked(&COMPOSER_GHOST).active().is_some() {
        app.kernel.slots.get_mut(&COMPOSER_GHOST).step(GhostEvent::ClearAll);
    }
}

/// Clears ghost text if the active session/draft route changed since it was set.
pub fn poll_route(app: &mut App) -> bool {
    let store = app.kernel.slots.untracked(&COMPOSER_GHOST);
    if store.active().is_none() {
        return false;
    }
    if !route_key_matches(app, &store.route_key) {
        let route = current_route_key(app);
        return app.kernel.slots.get_mut(&COMPOSER_GHOST).step(GhostEvent::RouteChanged(route));
    }
    false
}

/// Reaps a plugin's ghost text and cached panel query deps on stop or hot reload, then
/// refreshes the precomputed composer-text observer flag.
pub fn reap_plugin(app: &mut App, plugin: &str, keep_vm: Option<u64>) {
    if app.kernel.slots.untracked(&COMPOSER_GHOST).entries.contains_key(plugin) {
        app.kernel.slots.get_mut(&COMPOSER_GHOST).step(GhostEvent::ReapPlugin {
            plugin: plugin.to_owned(),
            keep_vm,
        });
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    plugins.panel_answers.borrow_mut().retain(|k, _| k.plugin() != plugin);
    plugins.panel_listed.borrow_mut().retain(|k, _| k.plugin() != plugin);
    refresh_composer_text_observers(app);
}

/// Active ghost text for `ComposerHost::composer_ghost_text`.
pub fn active_ghost_text(app: &App) -> Option<(&str, &str)> {
    let store = app.kernel.slots.get(&COMPOSER_GHOST);
    if !route_key_matches(app, &store.route_key) {
        return None;
    }
    store.active()
}

/// Version stamp for `composer_dock` memoization.
pub fn ghost_version(app: &App) -> u64 {
    app.kernel.slots.untracked(&COMPOSER_GHOST).version()
}

/// Whether any live, running plugin observes `Composer.TextChanged` or `Dep::ComposerText`.
/// Strictly O(1) and untracked: reads a precomputed flag maintained eagerly by
/// [`refresh_composer_text_observers`] (zero loops or fallback scans on the keystroke path).
#[inline]
pub(crate) fn has_composer_text_observers(app: &App) -> bool {
    app.kernel.slots.try_untracked(&COMPOSER_GHOST).is_some_and(|s| s.has_text_observer.get())
}

/// Whether the active draft has in-flight file reads, remote uploads, or draft-blob hydration
/// (matching `App::submit` in `session/inbox/send.rs`, scoped to the active server and draft).
pub(crate) fn has_pending_attachments(app: &App) -> bool {
    let active_draft = match &*app.route {
        Route::Session { id, .. } | Route::Draft(id) => Some(id.as_str()),
        Route::Home | Route::Automations => None,
    };
    let active_server = crate::servers::runtime::active(app);
    app.composer_ext
        .attach
        .has_pending_reads_for(active_server, active_draft)
        || app
            .composer_ext
            .attach
            .has_pending_uploads_for(active_server, active_draft)
        || active_draft.is_some_and(|key| {
            app.kernel
                .slots
                .untracked(&crate::restore::RESTORE)
                .has_pending_draft_blobs(key)
        })
}

/// Eagerly recomputes `has_text_observer` after plugin lifecycle, signal registration, or
/// surface/panel/titlebar/pill dependency-cache updates. Requires owning plugins to be currently
/// running with a matching adopted VM so stale cache entries cannot leave the flag stuck `true`.
pub(crate) fn refresh_composer_text_observers(app: &App) {
    let Some(slot) = app.kernel.slots.try_untracked(&COMPOSER_GHOST) else { return };
    slot.has_text_observer.set(compute_composer_text_observers(rune::Tracked::untracked(&app.plugins).as_ref()));
}

fn compute_composer_text_observers(plugins: &crate::plugin_host::PluginHost) -> bool {
    use crate::plugin_host::cx::Dep;
    use crate::plugin_host::plugin::Half;
    if plugins.list.is_empty() {
        return false;
    }
    let is_live = |p: &crate::plugin_host::Plugin| {
        p.half.adopted_vm.get().is_some() && p.adopted_script().is_some()
    };
    let live_plugin = |id: &str| {
        plugins.running().any(|(_, p)| is_live(p) && p.half.id.as_ref() == id)
    };
    plugins.running().any(|(_, p)| {
        is_live(p)
            && ((p.half.signal_mask.get() & Half::SIG_COMPOSER_TEXT) != 0
                || p.half.reads.borrow().values().any(|d| d.contains(&Dep::ComposerText)))
    }) || plugins.panel_answers.borrow().iter().any(|(k, (_, _, d))| {
        d.contains(&Dep::ComposerText) && live_plugin(k.plugin())
    }) || plugins.panel_listed.borrow().iter().any(|(k, l)| {
        l.reads.contains(&Dep::ComposerText) && live_plugin(k.plugin())
    }) || plugins.pill_answers.borrow().iter().any(|((k, _), e)| {
        e.deps.contains(&Dep::ComposerText)
            && e.vm.is_some()
            && plugins.running().any(|(_, p)| {
                is_live(p)
                    && p.half.adopted_vm.get() == e.vm
                    && p.half.contribs.borrow().composer_pills.iter().any(|cp| cp.key == *k)
            })
    }) || plugins.titlebar_answers.borrow().iter().any(|(k, e)| {
        e.deps.contains(&Dep::ComposerText)
            && e.vm.is_some()
            && plugins.running().any(|(_, p)| {
                is_live(p)
                    && p.half.adopted_vm.get() == e.vm
                    && p.half.contribs.borrow().titlebar_items.iter().any(|ti| ti.key == *k)
            })
    }) || plugins.command_answers.borrow().iter().any(|(k, a)| {
        a.reads().contains(&Dep::ComposerText)
            && a.vm().is_some()
            && k.strip_prefix("command:")
                .and_then(|r| r.rsplit_once(':'))
                .is_some_and(|(cmd_key, _)| {
                    plugins.running().any(|(_, p)| {
                        is_live(p)
                            && p.half.adopted_vm.get() == a.vm()
                            && p.half.contribs.borrow().commands.iter().any(|c| c.key == cmd_key)
                    })
                })
    })
}

/// Maps plugin attachment string ids to `(owner_plugin, Pending.key)` and tracks same-turn
/// queued attach/detach requests so chained plugin calls return accurate booleans while enforcing
/// strict plugin ownership isolation.
#[derive(Default)]
pub struct ComposerAttachmentStore {
    pub id_to_entry: FxHashMap<String, (String, u64)>,
    pub in_flight_added: RefCell<FxHashMap<String, String>>,
    pub in_flight_removed: RefCell<FxHashSet<(String, String)>>,
}

/// Kernel-registered slot tracking plugin composer attachment ids.
pub(crate) static COMPOSER_ATTACHMENTS: Slot<ComposerAttachmentStore> = Slot::new();

pub fn next_attachment_id() -> String {
    let n = NEXT_ATTACHMENT_ID.fetch_add(1, Ordering::Relaxed);
    format!("att-{n}")
}

/// True when attachment `id` exists in the composer, is owned by `plugin`, and has not been detached.
pub fn attachment_exists(app: &App, plugin: &str, id: &str) -> bool {
    let store = app.kernel.slots.untracked(&COMPOSER_ATTACHMENTS);
    let removed = store.in_flight_removed.borrow();
    if !removed.is_empty() && removed.iter().any(|(p, i)| p == plugin && i == id) {
        return false;
    }
    drop(removed);
    if store.in_flight_added.borrow().get(id).is_some_and(|owner| owner == plugin) {
        return true;
    }
    find_owned_quote_key(app, plugin, id).is_some()
}

pub fn note_in_flight_add(app: &App, plugin: &str, id: &str) {
    let store = app.kernel.slots.untracked(&COMPOSER_ATTACHMENTS);
    let mut removed = store.in_flight_removed.borrow_mut();
    if !removed.is_empty() {
        removed.retain(|(p, i)| p != plugin || i != id);
    }
    drop(removed);
    store.in_flight_added.borrow_mut().insert(id.to_owned(), plugin.to_owned());
}

pub fn note_in_flight_remove(app: &App, plugin: &str, id: &str) {
    let store = app.kernel.slots.untracked(&COMPOSER_ATTACHMENTS);
    let mut added = store.in_flight_added.borrow_mut();
    if added.get(id).is_some_and(|o| o == plugin) {
        added.remove(id);
    }
    drop(added);
    store.in_flight_removed.borrow_mut().insert((plugin.to_owned(), id.to_owned()));
}

pub fn clear_in_flight(app: &App) {
    let store = app.kernel.slots.untracked(&COMPOSER_ATTACHMENTS);
    store.in_flight_added.borrow_mut().clear();
    store.in_flight_removed.borrow_mut().clear();
}

fn find_owned_quote_key(app: &App, plugin: &str, id: &str) -> Option<u64> {
    let quotes = app.kernel.slots.get(&crate::quote::QUOTE);
    let (owner, key) = app.kernel.slots.untracked(&COMPOSER_ATTACHMENTS).id_to_entry.get(id)?;
    (owner == plugin && quotes.items.iter().any(|q| q.key == *key)).then_some(*key)
}

pub fn apply_attach_file(app: &mut App, plugin: &str, id: String, spec: ComposerFileAttachmentSpec, tx: &mut Tx) {
    app.kernel.slots.untracked(&COMPOSER_ATTACHMENTS).in_flight_added.borrow_mut().remove(&id);
    if !app.has_composer() || app.settings_open() || spec.path.trim().is_empty() {
        return;
    }
    let clamp = |v: i64| v.clamp(1, i64::from(u32::MAX)) as u32;
    let lines = match (spec.start_line, spec.stop_line) {
        (Some(a), Some(b)) if a >= 1 && b >= 1 => {
            let (a, b) = (clamp(a), clamp(b));
            Some((a.min(b), a.max(b)))
        }
        (Some(a), None) if a >= 1 => {
            let a = clamp(a);
            Some((a, a))
        }
        (None, Some(b)) if b >= 1 => {
            let b = clamp(b);
            Some((b, b))
        }
        _ => None,
    };
    let origin = match spec.origin.as_deref() {
        Some("review") => Some(CommentOrigin::Review),
        Some("file") => Some(CommentOrigin::File),
        _ => Some(CommentOrigin::File),
    };
    tx.instant();
    let key = app.kernel.slots.get_mut(&crate::quote::QUOTE).push(FileComment {
        path: spec.path,
        lines,
        side: None,
        end_side: None,
        comment: spec.comment.unwrap_or_default(),
        preview: spec.preview,
        origin,
        id: None,
    });
    if !app.kernel.slots.untracked(&COMPOSER_ATTACHMENTS).id_to_entry.is_empty() {
        let live_keys: FxHashSet<u64> =
            app.kernel.slots.get(&crate::quote::QUOTE).items.iter().map(|q| q.key).collect();
        app.kernel.slots.get_mut(&COMPOSER_ATTACHMENTS).id_to_entry.retain(|_, (_, k)| live_keys.contains(k));
    }
    app.kernel.slots.get_mut(&COMPOSER_ATTACHMENTS).id_to_entry.insert(id, (plugin.to_owned(), key));
}

pub fn apply_attach_note(app: &mut App, plugin: &str, id: String, spec: ComposerNoteAttachmentSpec, tx: &mut Tx) {
    app.kernel.slots.untracked(&COMPOSER_ATTACHMENTS).in_flight_added.borrow_mut().remove(&id);
    if !app.has_composer() || app.settings_open() || spec.text.trim().is_empty() {
        return;
    }
    let origin = spec.origin.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| plugin.to_owned());
    let title = spec.title.filter(|s| !s.trim().is_empty());
    let label = title.clone().unwrap_or_else(|| origin.clone());
    let subject = title
        .clone()
        .or_else(|| spec.href.as_deref().filter(|h| !h.trim().is_empty()).map(str::to_owned))
        .unwrap_or_else(|| origin.clone());
    tx.instant();
    let key = app.kernel.slots.get_mut(&crate::quote::QUOTE).push(NoteComment {
        origin,
        label,
        title,
        subtitle: None,
        icon: None,
        subject,
        comment: spec.text,
        href: spec.href,
        live_subject: None,
        live_href: None,
    });
    if !app.kernel.slots.untracked(&COMPOSER_ATTACHMENTS).id_to_entry.is_empty() {
        let live_keys: FxHashSet<u64> =
            app.kernel.slots.get(&crate::quote::QUOTE).items.iter().map(|q| q.key).collect();
        app.kernel.slots.get_mut(&COMPOSER_ATTACHMENTS).id_to_entry.retain(|_, (_, k)| live_keys.contains(k));
    }
    app.kernel.slots.get_mut(&COMPOSER_ATTACHMENTS).id_to_entry.insert(id, (plugin.to_owned(), key));
}

fn active_comment_session(app: &App) -> Option<(opencode_kit::servers::ServerKey, String)> {
    let Route::Session { server, id } = &*app.route else {
        return None;
    };
    crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(app))
        .then(|| (server.clone(), id.clone()))
}

pub fn apply_update_attachment(app: &mut App, plugin: &str, id: String, patch: ComposerAttachmentPatch, tx: &mut Tx) {
    if !app.has_composer() || app.settings_open() {
        return;
    }
    if patch.comment.as_deref().is_some_and(|c| c.trim().is_empty()) {
        return;
    }
    let Some(key) = find_owned_quote_key(app, plugin, &id) else {
        return;
    };
    let mut linked_lc_id = None;
    let mut new_comment = None;
    {
        let quotes = app.kernel.slots.get_mut(&crate::quote::QUOTE);
        if let Some(item) = quotes.items.iter_mut().find(|q| q.key == key) {
            tx.instant();
            match &mut item.comment {
                PromptComment::File(f) => {
                    if let Some(c) = patch.comment {
                        f.comment.clone_from(&c);
                        linked_lc_id = f.id.clone();
                        new_comment = Some(c);
                    }
                    if let Some(p) = patch.preview {
                        f.preview = Some(p);
                    }
                }
                PromptComment::Note(n) => {
                    if let Some(c) = patch.comment {
                        n.comment = c;
                    }
                    if let Some(p) = patch.preview {
                        n.subtitle = Some(p);
                    }
                }
                PromptComment::Quote(q) => {
                    if let Some(c) = patch.comment {
                        q.comment = Some(c);
                    }
                }
            }
        }
    }
    if let (Some(lc_id), Some(comment), Some((server, sid))) = (linked_lc_id, new_comment, active_comment_session(app)) {
        crate::line_comments::update_comment_by_id(app, &server, &sid, &lc_id, comment);
    }
}

pub fn apply_detach_attachment(app: &mut App, plugin: &str, id: String, tx: &mut Tx) {
    {
        let mut removed = app
            .kernel
            .slots
            .untracked(&COMPOSER_ATTACHMENTS)
            .in_flight_removed
            .borrow_mut();
        if !removed.is_empty() {
            removed.retain(|(p, i)| p != plugin || i != id.as_str());
        }
    }
    if !app.has_composer() || app.settings_open() {
        return;
    }
    let Some(key) = find_owned_quote_key(app, plugin, &id) else {
        return;
    };
    tx.instant();
    let linked_lc_id = app
        .kernel
        .slots
        .get(&crate::quote::QUOTE)
        .items
        .iter()
        .find(|q| q.key == key)
        .and_then(|q| q.comment.file())
        .and_then(|f| f.id.clone());
    if let (Some(lc_id), Some((server, sid))) = (linked_lc_id, active_comment_session(app)) {
        crate::line_comments::remove_line_comment(app, &server, &sid, &lc_id);
    }
    app.kernel.slots.get_mut(&crate::quote::QUOTE).remove(key);
    app.kernel
        .slots
        .get_mut(&COMPOSER_ATTACHMENTS)
        .id_to_entry
        .retain(|k, (_, v)| k != &id && *v != key);
}

pub fn apply_send_attachment(app: &mut App, plugin: &str, id: String, tx: &mut Tx) {
    {
        let mut removed = app
            .kernel
            .slots
            .untracked(&COMPOSER_ATTACHMENTS)
            .in_flight_removed
            .borrow_mut();
        if !removed.is_empty() {
            removed.retain(|(p, i)| p != plugin || i != id.as_str());
        }
    }
    if !app.has_composer() || app.settings_open() || !crate::quote::QuoteHost::can_send_comment(app) {
        return;
    }
    let Some(key) = find_owned_quote_key(app, plugin, &id) else {
        return;
    };
    let linked_lc_id = app
        .kernel
        .slots
        .get(&crate::quote::QUOTE)
        .items
        .iter()
        .find(|q| q.key == key)
        .and_then(|q| q.comment.file())
        .and_then(|f| f.id.clone());
    let comment_target = active_comment_session(app);
    tx.instant();
    if app.send_comment(key, false, None, tx).is_some() {
        if let (Some(lc_id), Some((server, sid))) = (linked_lc_id, comment_target) {
            crate::line_comments::remove_line_comment(app, &server, &sid, &lc_id);
        }
        app.kernel.slots.get_mut(&crate::quote::QUOTE).remove(key);
        app.kernel
            .slots
            .get_mut(&COMPOSER_ATTACHMENTS)
            .id_to_entry
            .retain(|k, (_, v)| k != &id && *v != key);
    }
}
