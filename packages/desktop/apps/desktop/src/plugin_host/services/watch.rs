//! The host signals that follow app state rather than an event: `Sessions.Changed`,
//! `Sessions.RoutedChanged`, `Models.Changed`, `Theme.Changed`, `I18n.Changed`,
//! `App.LocaleChanged`, `Server.Connected`, `Servers.Changed`, each store's, contract's and
//! editor's `Changed`, an editor's `FocusChanged`, and `Browser.Changed`. Each poll compares what a signal follows with what it last saw and fires on a
//! change; a plugin that made none of them costs one map lookup.

use std::collections::{HashMap, HashSet};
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
#[derive(Clone)]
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
        Self {
            // Polling a parked server checks out and restores these cells within one turn.
            server: crate::servers::runtime::active(app).clone(),
            shared: [
                Stamp::of(&app.sessions),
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

/// Updates `seen[name]` in place without cloning `name` when already present.
/// Returns `true` only when `name` was already recorded with a different value.
fn update_seen(seen: &mut HashMap<String, u64>, name: &str, v: u64) -> bool {
    match seen.get_mut(name) {
        Some(prev) if *prev == v => false,
        Some(prev) => {
            *prev = v;
            true
        }
        None => {
            seen.insert(name.to_owned(), v);
            false
        }
    }
}

/// Reconciles `prefix + id` keys in `seen` against live `items`, pushing `(signal, id)` into
/// `to_fire` (closed entries first, then new or changed entries) while reusing `key_buf`.
fn diff_prefixed(
    seen: &mut HashMap<String, u64>,
    signal: &str,
    prefix: &str,
    items: Vec<(String, u64)>,
    key_buf: &mut String,
    to_fire: &mut Vec<(String, Data)>,
) {
    let mut gone: Vec<String> = Vec::new();
    for k in seen.keys() {
        if let Some(id) = k.strip_prefix(prefix)
            && !items.iter().any(|(x, _)| x == id)
        {
            gone.push(id.to_owned());
        }
    }
    for id in gone {
        key_buf.clear();
        key_buf.push_str(prefix);
        key_buf.push_str(&id);
        seen.remove(key_buf.as_str());
        to_fire.push((signal.to_owned(), Data::String(id)));
    }
    for (id, v) in items {
        key_buf.clear();
        key_buf.push_str(prefix);
        key_buf.push_str(&id);
        let changed = match seen.get_mut(key_buf.as_str()) {
            Some(prev) if *prev == v => false,
            Some(prev) => {
                *prev = v;
                true
            }
            None => {
                seen.insert(key_buf.clone(), v);
                true
            }
        };
        if changed {
            to_fire.push((signal.to_owned(), Data::String(id)));
        }
    }
}

/// Fires plugin `i`'s watched signals whose state moved. True when any fired.
pub fn fire_watched(app: &App, i: usize, vm: u64) -> bool {
    #[cfg(feature = "frame-profile")]
    let _profile = crate::tab_profile::scope("plugin_watches");
    let half = app.plugins.list[i].half.clone();
    let mut to_fire: Vec<(String, Data)> = Vec::new();
    {
        let signals = half.signals.borrow();
        let mut seen = half.seen.borrow_mut();
        let mut key_buf = String::new();
        for (v, name) in signals.keys() {
            if *v != vm {
                continue;
            }
            if name == "Sessions.Changed" {
                let inputs = SessionInputs::read(app);
                let previous = half.sessions_read.replace(Some(inputs.clone()));
                if previous.as_ref().is_some_and(|p| p.same_effective(&inputs)) {
                    continue;
                }
                let edited = previous
                    .filter(|p| {
                        p.server == inputs.server
                            && p.shared == inputs.shared
                            && p.sandboxes_ver == inputs.sandboxes_ver
                            && p.transcript.0 == inputs.transcript.0
                    })
                    .and_then(|p| app.transcript_edits.edited_sessions(inputs.transcript.0, p.transcript.1, inputs.transcript.1));
                if let Some(ids) = edited {
                    for id in ids {
                        if let Some(info) = app.session(id) {
                            let ver = super::session::session_version_for(app, info, app.subtree_running(id));
                            key_buf.clear();
                            key_buf.push_str("Sessions.Changed:");
                            key_buf.push_str(id);
                            if update_seen(&mut seen, key_buf.as_str(), ver) {
                                to_fire.push((name.clone(), session_data(app, id)));
                            }
                        }
                    }
                } else {
                    let fired_ids = with_session_sweep(app, &inputs, |rows| {
                        let mut moved = Vec::new();
                        for (id, ver) in rows {
                            key_buf.clear();
                            key_buf.push_str("Sessions.Changed:");
                            key_buf.push_str(id);
                            if update_seen(&mut seen, key_buf.as_str(), *ver) {
                                moved.push(id.clone());
                            }
                        }
                        moved
                    });
                    for id in fired_ids {
                        to_fire.push((name.clone(), session_data(app, &id)));
                    }
                }
                continue;
            }
            // Each page whose address, title or loading moved, or that closed, by its id.
            if name == "Browser.Changed" {
                const PREFIX: &str = "Browser.Changed:";
                let include_find = half.is_builtin("browser");
                if !super::super::native::browser::has_pages(app, include_find) {
                    let engine_hash = include_find
                        .then(|| super::super::native::browser::engine_state_hash(app))
                        .flatten();
                    let has_stale = seen.keys().any(|k| {
                        k.strip_prefix(PREFIX).is_some_and(|id| engine_hash.is_none() || !id.is_empty())
                    });
                    if !has_stale {
                        if let Some(eh) = engine_hash {
                            let changed = match seen.get_mut(PREFIX) {
                                Some(prev) if *prev == eh => false,
                                Some(prev) => {
                                    *prev = eh;
                                    true
                                }
                                None => {
                                    seen.insert(PREFIX.to_owned(), eh);
                                    true
                                }
                            };
                            if changed {
                                to_fire.push((name.clone(), Data::String(String::new())));
                            }
                        }
                        continue;
                    }
                }
                let pages = super::super::native::browser::pages(app, include_find);
                diff_prefixed(&mut seen, name, PREFIX, pages, &mut key_buf, &mut to_fire);
                continue;
            }
            if name == "App.HostWindowClosed" {
                let (seq, counts) = super::app_meta::host_window_closed_since(half.host_window_closed_seq.get());
                half.host_window_closed_seq.set(seq);
                for remaining in counts {
                    to_fire.push((name.clone(), Data::Integer(remaining as i64)));
                }
                continue;
            }
            if name == "Workspace.Removed" {
                let (seq, items) = super::app_meta::workspace_removed_since(half.workspace_removed_seq.get());
                half.workspace_removed_seq.set(seq);
                for (server, directory) in items {
                    to_fire.push((
                        name.clone(),
                        map([("server", Data::String(server)), ("directory", Data::String(directory))]),
                    ));
                }
                continue;
            }
            if name == "Embeds.Changed" || name == "Windows.Changed" {
                let is_embeds = name == "Embeds.Changed";
                let prefix = if is_embeds { "Embeds.Changed:" } else { "Windows.Changed:" };
                let has_live = if is_embeds {
                    super::super::native::embeds::has_any(app, &half.id)
                } else {
                    !half.contribs.borrow().windows.is_empty()
                };
                if !has_live && !seen.keys().any(|k| k.starts_with(prefix)) {
                    continue;
                }
                let items = if is_embeds {
                    super::super::native::embeds::changes(app, &half.id)
                } else {
                    super::super::aux_windows::changes(app, &half.id)
                };
                diff_prefixed(&mut seen, name, prefix, items, &mut key_buf, &mut to_fire);
                continue;
            }
            let Some(ver) = observe_version(app, &half.id, name) else { continue };
            if update_seen(&mut seen, name, ver) {
                to_fire.push((name.clone(), observe_payload(app, &half.id, name)));
            }
        }
    }
    if to_fire.is_empty() {
        return false;
    }
    let mut fired = false;
    for (idx, (name, mut payload)) in to_fire.into_iter().enumerate() {
        // Re-observe plain signals after an earlier synchronous handler ran in the same pass,
        // so a mutation such as `a.Changed` calling `b.Set(2)` delivers the fresh value once.
        if idx > 0
            && let Some(ver) = observe_version(app, &half.id, &name)
        {
            let stale = update_seen(&mut half.seen.borrow_mut(), &name, ver);
            if stale {
                payload = observe_payload(app, &half.id, &name);
            }
        }
        fired |= super::super::fire_named(app, i, &name, payload);
    }
    fired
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
        "Sessions.RoutedChanged" => {
            let id = app.active_session_id();
            Some(hash((id, id.and_then(|id| app.session(id).map(|s| s.directory.as_str())))))
        }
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
        "Updater.StateChanged" => Some(crate::updater::revision(app)),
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
        "Sessions.RoutedChanged" => app.active_session_id().map_or(Data::Nil, |id| session_data(app, id)),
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
        "Updater.StateChanged" => crate::updater::state_data(app),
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

/// Records post-handler stamps for a plugin editor's `Changed` (and the browser's
/// `AddressSelectionChanged`) after synchronous `input_changed` dispatch so the next poll does not
/// fire a duplicate change or a spurious caret-moved event after `SetAddressSelection`.
pub fn sync_editor_watches(app: &App, p: &crate::plugin_host::Plugin, index: usize) {
    let changed = format!("editor.{index}.Changed");
    let mut seen = p.half.seen.borrow_mut();
    if let Some(v) = observe_version(app, &p.half.id, &changed) {
        update_seen(&mut seen, &changed, v);
    }
    if p.half.is_builtin("browser")
        && index == 0
        && let Some(v) = observe_version(app, &p.half.id, "Browser.AddressSelectionChanged")
    {
        update_seen(&mut seen, "Browser.AddressSelectionChanged", v);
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

/// Takes what signal `name` of plugin half `half` follows as it is when the plugin connects to
/// it, so a change between its setup and the next poll (a launch's routed session loading)
/// fires it rather than becoming its first value.
pub fn baseline(app: &App, half: &crate::plugin_host::Half, name: &str) {
    if name == "Sessions.Changed" {
        let inputs = SessionInputs::read(app);
        with_session_sweep(app, &inputs, |rows| {
            let mut seen = half.seen.borrow_mut();
            for (id, v) in rows {
                seen.entry(format!("Sessions.Changed:{id}")).or_insert(*v);
            }
        });
        half.sessions_read.set(Some(inputs));
        return;
    }
    let mut seen = half.seen.borrow_mut();
    if name == "Embeds.Changed" {
        for (id, v) in super::super::native::embeds::changes(app, &half.id) {
            seen.entry(format!("Embeds.Changed:{id}")).or_insert(v);
        }
        return;
    }
    if name == "Windows.Changed" {
        for (id, v) in super::super::aux_windows::changes(app, &half.id) {
            seen.entry(format!("Windows.Changed:{id}")).or_insert(v);
        }
        return;
    }
    if name == "App.HostWindowClosed" {
        half.host_window_closed_seq.set(super::app_meta::host_window_closed_seq());
        return;
    }
    if name == "Workspace.Removed" {
        half.workspace_removed_seq.set(super::app_meta::workspace_removed_seq());
        return;
    }
    if let Some(v) = observe_version(app, &half.id, name) {
        seen.entry(name.to_owned()).or_insert(v);
    }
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
