//! The host signals that follow app state rather than an event: `Sessions.Changed`,
//! `Sessions.RoutedChanged`, `Models.Changed`, `Theme.Changed`, `I18n.Changed`,
//! `App.LocaleChanged`, `Server.Connected`, `Servers.Changed`, each store's, contract's and
//! editor's `Changed`, an editor's `FocusChanged`, and `Browser.Changed`. Each poll compares what a signal follows with what it last saw and fires on a
//! change; a plugin that made none of them costs one map lookup.

mod dispatch;

pub use dispatch::{baseline, fire_watched, sync_editor_watches};

use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use rune_psychoscript::Data;
use rustc_hash::{FxHashMap, FxHashSet};

use super::session::Stamp;
use super::store::{contract_generation, store_version};
use super::{map, session_version};
use crate::App;

fn hash(v: impl Hash) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// Cached per-window bulk `Sessions.Changed` / `Dep::Sessions` version sweep.
#[derive(Default)]
pub(crate) struct CachedSessionSweep {
    inputs: Option<SessionInputs>,
    rows: Vec<(Arc<str>, u64)>,
    unique_ids: bool,
    list_hash: u64,
}

impl CachedSessionSweep {
    pub(crate) fn clear(&mut self) {
        self.inputs = None;
        self.rows.clear();
        self.unique_ids = false;
        self.list_hash = 0;
        ROUTED_PAYLOAD_CACHE.with_borrow_mut(|slot| *slot = None);
    }

    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        self.rows.iter().fold(
            self.rows.capacity().saturating_mul(size_of::<(Arc<str>, u64)>()),
            |acc, (id, _)| {
                if !id.is_empty() && seen_bytes.insert(Arc::as_ptr(id).cast::<()>() as usize) {
                    acc.saturating_add(id.len())
                } else {
                    acc
                }
            },
        )
    }
}

/// Inputs of `session_version`. A change outside the transcript can affect several rows
/// (in particular a running child's ancestors or its family's cost). Cell identity matters
/// as well as version: checking out a server swaps its cells into the window.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SessionInputs {
    server: opencode_kit::servers::ServerKey,
    shared: [Stamp; 10],
    sandboxes_ver: u64,
    session_signal: (u64, u64),
    transcript: Stamp,
}

impl SessionInputs {
    fn read(app: &App) -> Self {
        let slots = &app.kernel.slots;
        let transcript = Stamp::of(&app.transcripts);
        let (sessions_id, sessions_ver) = crate::session_viewed::sessions_version_excluding_viewed(app);
        Self {
            // Polling a parked server checks out and restores these cells within one turn.
            server: crate::servers::runtime::active(app).clone(),
            shared: [
                Stamp(sessions_id, sessions_ver),
                Stamp::of(&app.projects),
                Stamp::of(&app.running),
                Stamp::of(&app.inboxes),
                Stamp::of(&app.context_windows),
                Stamp::of(&app.requests),
                Stamp::of(&app.pending),
                Stamp::of(&app.settings),
                Stamp(slots.cell_id(&crate::permission::PERMISSION_SENT), slots.version(&crate::permission::PERMISSION_SENT)),
                Stamp(slots.cell_id(&crate::new_worktree::NEW_WORKTREE), slots.version(&crate::new_worktree::NEW_WORKTREE)),
            ],
            sandboxes_ver: opencode_kit::model::project_sandboxes_version(),
            session_signal: app.transcript_edits.session_signal_version(transcript.0, transcript.1),
            transcript,
        }
    }

    /// Effective equality for `Sessions.Changed` / `Dep::Sessions`: ignores raw `transcript`
    /// version advances while `session_signal` is unchanged (pure intra-step streaming deltas).
    fn same_effective(&self, other: &Self) -> bool {
        self.server == other.server
            && self.shared == other.shared
            && self.sandboxes_ver == other.sandboxes_ver
            && self.session_signal == other.session_signal
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RoutedVersionKey {
    route: Stamp,
    lineage: (u64, u64),
}

struct CachedRoutedPayload {
    route: Stamp,
    inputs: SessionInputs,
    payload: Data,
}

thread_local! {
    /// Per-poll UI-thread memo for `Sessions.RoutedChanged` version across all running VMs.
    static ROUTED_VERSION_CACHE: std::cell::Cell<Option<(RoutedVersionKey, u64)>> =
        const { std::cell::Cell::new(None) };
    /// Per-poll UI-thread memo for `Sessions.RoutedChanged` payload so `session_data(app, id)`
    /// is built once per route change rather than once per subscribed plugin VM.
    static ROUTED_PAYLOAD_CACHE: std::cell::RefCell<Option<CachedRoutedPayload>> =
        const { std::cell::RefCell::new(None) };
}

fn routed_changed_version(app: &App) -> u64 {
    let key = RoutedVersionKey {
        route: Stamp::of(&app.route),
        lineage: crate::session_cost::sessions_lineage_version(app),
    };
    if let Some((prev, ver)) = ROUTED_VERSION_CACHE.get()
        && prev == key
    {
        return ver;
    }
    let id = app.active_session_id();
    let ver = hash((id, id.and_then(|id| app.session(id).map(|s| s.directory.as_str()))));
    ROUTED_VERSION_CACHE.set(Some((key, ver)));
    ver
}

fn routed_changed_payload(app: &App) -> Data {
    let Some(id) = app.active_session_id() else {
        return Data::Nil;
    };
    let route = Stamp::of(&app.route);
    let inputs = SessionInputs::read(app);
    if let Some(hit) = ROUTED_PAYLOAD_CACHE.with_borrow(|slot| {
        slot.as_ref()
            .filter(|c| c.route == route && c.inputs == inputs)
            .map(|c| c.payload.clone())
    }) {
        return hit;
    }
    let payload = session_data(app, id);
    ROUTED_PAYLOAD_CACHE.with_borrow_mut(|slot| {
        *slot = Some(CachedRoutedPayload { route, inputs, payload: payload.clone() });
    });
    payload
}

fn editor_index(name: &str, suffix: &str) -> Option<usize> {
    name.strip_prefix("editor.")
        .and_then(|s| s.strip_suffix(suffix))
        .and_then(|s| s.parse::<usize>().ok())
}

/// Version stamp of what signal `name` of plugin `plugin` follows, without building the payload
/// (so unchanged frames allocate nothing). `Sessions.Changed`, which tracks each session apart,
/// isn't one.
fn observe_version(app: &App, plugin: &str, name: &str) -> Option<u64> {
    match name {
        // The routed session, whether its data has loaded, and its directory (so `session.moved`
        // notifies plugins without subscribing to bulk `Sessions.Changed` sweeps).
        "Sessions.RoutedChanged" => Some(routed_changed_version(app)),
        "Models.Changed" => Some(super::session::models_version(app)),
        "Composer.PickerChanged" => Some(hash(app.composer_ext.pickers.open().map(crate::pickers::Kind::key))),
        "Composer.TextChanged" => {
            let text = rune::Tracked::untracked(&app.composer).text.as_str();
            Some(hash((text.len(), text)))
        }
        "Composer.FocusChanged" => {
            let focused = app.has_composer() && !app.settings_open() && rune::Tracked::untracked(&app.composer).focused;
            Some(u64::from(focused))
        }
        "Timeline.Changed" => Some(super::timeline::turns_version(app)),
        "Timeline.ActiveMessageChanged" => Some(hash(super::timeline::active_message(app))),
        "Comments.Changed" => {
            let sid = app.active_session_id().unwrap_or_default();
            Some(hash((sid, super::comments::version(app, sid))))
        }
        "Tabs.Changed" => Some(super::tabs::tabs_version(app)),
        "Diff.Changed" => {
            let sid = app.active_session_id().unwrap_or_default();
            let v = (
                sid,
                super::super::native::diff::totals_version(app, sid),
                super::super::native::diff::meta_version(app, sid),
                super::super::native::diff::version(app, sid).0,
            );
            Some(hash(v))
        }
        "Theme.Changed" => {
            let p = crate::palette::pal(app.plugins.dark.get());
            Some(hash((p.theme, p.generation, p.dark)))
        }
        "I18n.Changed" | "App.LocaleChanged" => Some(hash(opencode_i18n::locale().id())),
        "App.ReducedMotionChanged" => Some(u64::from(*app.appearance_state.reduced_motion)),
        "App.VisibilityChanged" => Some(u64::from(super::app_meta::window_visible(app))),
        // The event connection of the server the window works against (the routed tab's): it
        // fires as that connection drops or comes back, and with the new one's state as the
        // window moves to another server.
        "Server.Connected" => {
            let connected = app.live() && !crate::reconnect::down(app);
            Some(hash((app.server_key(), connected)))
        }
        "Servers.Changed" => Some(super::servers_version(app)),
        "ctx.FocusChanged" => Some(u64::from(!app.plugins.window_blurred.get())),
        #[cfg(not(target_arch = "wasm32"))]
        "Updater.StateChanged" => Some(crate::updater::revision(app)),
        #[cfg(not(target_arch = "wasm32"))]
        "Browser.AddressSelectionChanged" if plugin == crate::surfaces::browser::PLUGIN => {
            Some(hash(super::super::editors::selection_in(app, plugin, 0)))
        }
        n => {
            if let Some(index) = editor_index(n, ".FocusChanged") {
                Some(hash(super::super::editors::focused_in(app, plugin, index)))
            } else if let Some(index) = editor_index(n, ".Changed") {
                Some(super::super::editors::text_hash_in(app, plugin, index))
            } else if let Some(store) = n.strip_prefix("Store.").and_then(|s| s.strip_suffix(".Changed")) {
                Some(store_version(plugin, store))
            } else if let Some(store) = n.strip_prefix("MemoryStore.").and_then(|s| s.strip_suffix(".Changed")) {
                Some(super::store::memory_version(plugin, store))
            } else if let Some(id) = n.strip_prefix("Diff.custom.").and_then(|s| s.strip_suffix(".Changed")).and_then(|s| s.parse::<u64>().ok()) {
                Some(super::super::native::custom_diff::version(app, id))
            } else if let Some(session) = n.strip_prefix("Diff.").and_then(|s| s.strip_suffix(".Changed")) {
                Some(hash(super::super::native::diff::version(app, session)))
            } else {
                n.strip_prefix("Contracts.").and_then(|s| s.strip_suffix(".Changed")).map(contract_generation)
            }
        }
    }
}

/// Payload fired when [`observe_version`] moved for signal `name` of plugin `plugin`.
fn observe_payload(app: &App, plugin: &str, name: &str) -> Data {
    match name {
        "Sessions.RoutedChanged" => routed_changed_payload(app),
        "Composer.PickerChanged" => app
            .composer_ext
            .pickers
            .open()
            .map(crate::pickers::Kind::key)
            .map_or(Data::Nil, |k| Data::String(k.to_owned())),
        "Composer.TextChanged" => Data::String(rune::Tracked::untracked(&app.composer).text.clone()),
        "Composer.FocusChanged" => Data::Bool(
            app.has_composer() && !app.settings_open() && rune::Tracked::untracked(&app.composer).focused,
        ),
        "Timeline.ActiveMessageChanged" => super::timeline::active_message(app).map_or(Data::Nil, Data::String),
        "Theme.Changed" => {
            let p = crate::palette::pal(app.plugins.dark.get());
            map([("scheme", Data::String(if p.dark { "dark" } else { "light" }.into()))])
        }
        "I18n.Changed" | "App.LocaleChanged" => Data::String(opencode_i18n::locale().id().to_owned()),
        "App.ReducedMotionChanged" => Data::Bool(*app.appearance_state.reduced_motion),
        "App.VisibilityChanged" => Data::Bool(super::app_meta::window_visible(app)),
        "Server.Connected" => Data::Bool(app.live() && !crate::reconnect::down(app)),
        "ctx.FocusChanged" => Data::Bool(!app.plugins.window_blurred.get()),
        #[cfg(not(target_arch = "wasm32"))]
        "Updater.StateChanged" => crate::updater::state_data(app),
        #[cfg(not(target_arch = "wasm32"))]
        "Browser.AddressSelectionChanged" if plugin == crate::surfaces::browser::PLUGIN => {
            let (start, end, len, composing, focused) = super::super::editors::selection_in(app, plugin, 0);
            map([
                ("start", Data::Number(start as f64)),
                ("end", Data::Number(end as f64)),
                ("len", Data::Number(len as f64)),
                ("composing", Data::Bool(composing)),
                ("focused", Data::Bool(focused)),
            ])
        }
        n => {
            if let Some(index) = editor_index(n, ".FocusChanged") {
                Data::Bool(super::super::editors::focused_in(app, plugin, index))
            } else if let Some(index) = editor_index(n, ".Changed") {
                Data::String(super::super::editors::text_in(app, plugin, index))
            } else if let Some(store) = n.strip_prefix("MemoryStore.").and_then(|s| s.strip_suffix(".Changed")) {
                let payload = super::store::memory_value(plugin, store).unwrap_or(Data::Nil);
                Data::List(vec![payload])
            } else {
                Data::Nil
            }
        }
    }
}

/// Running sessions and their ancestors (up to 32 levels), precomputed once per bulk
/// `Sessions.Changed` sweep so each catalog session checks a set instead of walking parents.
pub(super) fn running_ancestors(app: &App) -> FxHashSet<&str> {
    let mut out = FxHashSet::default();
    for r in app.running.iter() {
        for cur in std::iter::successors(Some(r.as_str()), |cur| app.session(cur)?.parent.as_deref()).take(32) {
            out.insert(cur);
        }
    }
    out
}

pub(super) fn sessions_dep_hash(app: &App) -> u64 {
    let inputs = SessionInputs::read(app);
    let mut slot = rune::Tracked::untracked(&app.plugins).session_sweep.borrow_mut();
    ensure_sweep(&mut slot, app, &inputs).list_hash
}

fn with_session_sweep<R>(app: &App, inputs: &SessionInputs, f: impl FnOnce(&[(Arc<str>, u64)]) -> R) -> R {
    let mut slot = rune::Tracked::untracked(&app.plugins).session_sweep.borrow_mut();
    let sweep = ensure_sweep(&mut slot, app, inputs);
    f(&sweep.rows)
}

fn ensure_sweep<'s, 'a>(
    slot: &'s mut CachedSessionSweep,
    app: &'a App,
    inputs: &SessionInputs,
) -> &'s CachedSessionSweep {
    if slot.inputs.as_ref().is_some_and(|p| p.same_effective(inputs)) {
        if let Some(prev) = slot.inputs.as_mut() {
            prev.transcript = inputs.transcript;
        }
        return slot;
    }
    let sessions_untracked = rune::Tracked::untracked(&app.sessions);
    if let Some(prev) = slot.inputs.as_ref()
        && prev.server == inputs.server
        && prev.shared == inputs.shared
        && prev.sandboxes_ver == inputs.sandboxes_ver
        && prev.transcript.0 == inputs.transcript.0
        && slot.unique_ids
        && slot.rows.len() == sessions_untracked.len()
        && let Some(ids) = app.transcript_edits.edited_sessions(inputs.transcript.0, prev.transcript.1, inputs.transcript.1)
    {
        let mut ok = true;
        let mut any_changed = false;
        for id in ids {
            match app.session_index(id) {
                Some(idx) if slot.rows.get(idx).is_some_and(|(rid, _)| &**rid == id) => {
                    let next_v = super::session::session_version_for(app, &sessions_untracked[idx], app.subtree_running(id));
                    if slot.rows[idx].1 != next_v {
                        slot.rows[idx].1 = next_v;
                        any_changed = true;
                    }
                }
                Some(_) => { ok = false; break; }
                None if sessions_untracked.iter().any(|s| s.id == id) => { ok = false; break; }
                None => {}
            }
        }
        if ok {
            if any_changed {
                let mut h = std::hash::DefaultHasher::new();
                for (_, v) in &slot.rows {
                    v.hash(&mut h);
                }
                slot.list_hash = h.finish();
            }
            slot.inputs = Some(inputs.clone());
            return slot;
        }
    }
    let running: FxHashSet<&'a str> = running_ancestors(app);
    let proj_by_id: FxHashMap<&'a str, &'a opencode_kit::model::Project> =
        app.projects.iter().map(|p| (p.id.as_str(), p)).collect();
    let mut dir_cache: FxHashMap<(&'a str, &'a str), Option<&'a str>> = FxHashMap::default();
    let mut req_flags: FxHashMap<&'a str, (bool, bool)> = FxHashMap::default();
    if !app.requests.is_empty() {
        let sent = app.kernel.slots.get(&crate::permission::PERMISSION_SENT);
        for (sid, req_id) in app.requests.iter() {
            let (is_form, required) = match app.pending.iter().find(|p| p.id() == req_id) {
                Some(opencode_kit::model::Pending::Form { .. }) => (true, false),
                Some(opencode_kit::model::Pending::Permission { required, .. }) => (false, *required),
                None => (!req_id.starts_with("per"), false),
            };
            let active_perm = !is_form && !sent.busy(req_id) && (!app.auto_accepts(sid) || required);
            if !is_form && !active_perm {
                continue;
            }
            for anc in app.ancestors(sid) {
                let entry = req_flags.entry(anc).or_insert((false, false));
                if is_form {
                    entry.1 = true;
                } else {
                    entry.0 = true;
                }
            }
        }
    }
    let transcripts = rune::Tracked::untracked(&app.transcripts);
    let compute = |s: &'a opencode_kit::model::SessionInfo,
                   dir_cache: &mut FxHashMap<(&'a str, &'a str), Option<&'a str>>| {
        let id = s.id.as_str();
        let busy = running.contains(id);
        let t = transcripts.get(id);
        let (failed, err_status) = super::session::last_assistant_failure(t);
        let (has_perm, has_form) = req_flags.get(id).copied().unwrap_or((false, false));
        let status = if has_perm {
            "waiting-permission"
        } else if has_form {
            "waiting-question"
        } else if busy {
            "busy"
        } else if failed || s.outcome_str() == Some("failed") {
            "error"
        } else {
            "idle"
        };
        let proj_id = super::session::resolve_project_id_fast(app, s, &proj_by_id, dir_cache);
        super::session::session_version_with(app, s, t, busy, status, err_status, proj_id)
    };
    let mut h = std::hash::DefaultHasher::new();
    if slot.rows.len() == app.sessions.len()
        && slot.rows.iter().zip(app.sessions.iter()).all(|((id, _), s)| &**id == s.id.as_str())
    {
        for ((id, v), s) in slot.rows.iter_mut().zip(app.sessions.iter()) {
            if !Arc::ptr_eq(id, s.id.as_arc()) {
                *id = s.id.clone_arc();
            }
            let next_v = compute(s, &mut dir_cache);
            next_v.hash(&mut h);
            *v = next_v;
        }
    } else {
        slot.rows.clear();
        slot.rows.reserve(app.sessions.len());
        let mut seen_ids = FxHashSet::with_capacity_and_hasher(app.sessions.len(), Default::default());
        let mut unique = true;
        for s in app.sessions.iter() {
            unique &= seen_ids.insert(s.id.as_str());
            let v = compute(s, &mut dir_cache);
            v.hash(&mut h);
            slot.rows.push((s.id.clone_arc(), v));
        }
        slot.unique_ids = unique;
    }
    slot.inputs = Some(inputs.clone());
    slot.list_hash = h.finish();
    slot
}

/// A session as `Data`, the record `Sessions:Get` returns.
pub fn session_data(app: &App, id: &str) -> Data {
    let Some(info) = app.session(id) else { return Data::Nil };
    let busy = app.subtree_running(info.id.as_str());
    let t = rune::Tracked::untracked(&app.transcripts).get(info.id.as_str());
    let status = super::session::session_status_for(app, info, busy, super::session::has_assistant_failure(t));
    map([
        ("id", Data::String(info.id.to_string())),
        ("directory", Data::String(info.directory.clone())),
        ("title", Data::String(info.title.to_string())),
        ("busy", Data::Bool(busy)),
        ("status", Data::String(status.to_owned())),
        ("version", Data::Integer((session_version(app, id) >> 11) as i64)),
        ("cost", Data::Number(app.session_cost(id))),
    ])
}
