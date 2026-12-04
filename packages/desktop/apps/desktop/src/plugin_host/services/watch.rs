//! The host signals that follow app state rather than an event: `Sessions.Changed`,
//! `Sessions.RoutedChanged`, `Models.Changed`, `Theme.Changed`, `I18n.Changed`,
//! `App.LocaleChanged`, `Server.Connected`, `Servers.Changed`, each store's, contract's and
//! editor's `Changed`, an editor's `FocusChanged`, and `Browser.Changed`. Each poll compares what a signal follows with what it last saw and fires on a
//! change; a plugin that made none of them costs one map lookup.

use std::hash::{Hash, Hasher};

use rune_psychoscript::Data;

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
    rows: Vec<(String, u64)>,
    list_hash: u64,
}

impl CachedSessionSweep {
    pub(crate) fn clear(&mut self) {
        self.inputs = None;
        self.rows.clear();
        self.list_hash = 0;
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
    transcript: Stamp,
}

impl SessionInputs {
    fn read(app: &App) -> Self {
        let slots = &app.kernel.slots;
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
            transcript: Stamp::of(&app.transcripts),
        }
    }
}

/// Fires plugin `i`'s watched signals whose state moved. True when any fired.
pub fn fire_watched(app: &App, i: usize, vm: u64) -> bool {
    #[cfg(feature = "frame-profile")]
    let _profile = crate::tab_profile::scope("plugin_watches");
    let half = app.plugins.list[i].half.clone();
    let names: Vec<String> = half.signals.borrow().keys().filter(|(v, _)| *v == vm).map(|(_, n)| n.clone()).collect();
    if names.is_empty() {
        return false;
    }
    let mut fired = false;
    for name in names {
        if name == "Sessions.Changed" {
            let inputs = SessionInputs::read(app);
            let previous = half.sessions_read.replace(Some(inputs.clone()));
            if previous.as_ref() == Some(&inputs) {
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
            let mut key_buf = String::with_capacity(64);
            let mut compare = |id: &str, v| {
                key_buf.clear();
                key_buf.push_str("Sessions.Changed:");
                key_buf.push_str(id);
                let changed = {
                    let mut seen = half.seen.borrow_mut();
                    match seen.get_mut(&key_buf) {
                        Some(prev) if *prev == v => false,
                        Some(prev) => {
                            *prev = v;
                            true
                        }
                        None => {
                            seen.insert(key_buf.clone(), v);
                            false
                        }
                    }
                };
                if changed {
                    fired |= super::super::fire_named(app, i, &name, session_data(app, id));
                }
            };
            if let Some(ids) = edited {
                for id in ids {
                    if let Some(info) = app.session(id) {
                        compare(id, super::session::session_version_for(app, info, app.subtree_running(id)));
                    }
                }
            } else {
                let fired_ids = with_session_sweep(app, &inputs, |rows| {
                    let mut moved = Vec::new();
                    let mut seen = half.seen.borrow_mut();
                    for (id, v) in rows {
                        key_buf.clear();
                        key_buf.push_str("Sessions.Changed:");
                        key_buf.push_str(id);
                        match seen.get_mut(&key_buf) {
                            Some(prev) if *prev == *v => {}
                            Some(prev) => {
                                *prev = *v;
                                moved.push(id.clone());
                            }
                            None => {
                                seen.insert(key_buf.clone(), *v);
                            }
                        }
                    }
                    moved
                });
                for id in fired_ids {
                    fired |= super::super::fire_named(app, i, &name, session_data(app, &id));
                }
            }
            continue;
        }
        // Each page whose address, title or loading moved, or that closed, by its id.
        if name == "Browser.Changed" {
            let include_find = half.is_builtin("browser");
            let pages = super::super::native::browser::pages(app, include_find);
            let mut seen = half.seen.borrow_mut();
            let gone: Vec<String> = seen.keys().filter_map(|k| k.strip_prefix("Browser.Changed:")).filter(|id| !pages.iter().any(|(p, _)| p == id)).map(str::to_owned).collect();
            let mut moved: Vec<String> = Vec::new();
            for id in gone {
                seen.remove(&format!("Browser.Changed:{id}"));
                moved.push(id);
            }
            for (id, v) in pages {
                if seen.insert(format!("Browser.Changed:{id}"), v) != Some(v) {
                    moved.push(id);
                }
            }
            drop(seen);
            for id in moved {
                fired |= super::super::fire_named(app, i, &name, Data::String(id));
            }
            continue;
        }
        if name == "App.HostWindowClosed" {
            let (seq, counts) = super::app_meta::host_window_closed_since(half.host_window_closed_seq.get());
            half.host_window_closed_seq.set(seq);
            for remaining in counts {
                fired |= super::super::fire_named(app, i, &name, Data::Integer(remaining as i64));
            }
            continue;
        }
        if name == "Workspace.Removed" {
            let (seq, items) = super::app_meta::workspace_removed_since(half.workspace_removed_seq.get());
            half.workspace_removed_seq.set(seq);
            for (server, directory) in items {
                fired |= super::super::fire_named(
                    app,
                    i,
                    &name,
                    map([("server", Data::String(server)), ("directory", Data::String(directory))]),
                );
            }
            continue;
        }
        if name == "Composer.TextChanged" {
            let text = rune::Tracked::untracked(&app.composer).text.as_str();
            let v = hash((text.len(), text));
            let was = half.seen.borrow_mut().insert(name.clone(), v);
            if was.is_some_and(|w| w != v) {
                fired |= super::super::fire_named(app, i, &name, Data::String(text.to_owned()));
            }
            continue;
        }
        if name == "Embeds.Changed" || name == "Windows.Changed" {
            let prefix = if name == "Embeds.Changed" { "Embeds.Changed:" } else { "Windows.Changed:" };
            let items = if name == "Embeds.Changed" {
                super::super::native::embeds::changes(app, &half.id)
            } else {
                super::super::aux_windows::changes(app, &half.id)
            };
            let mut seen = half.seen.borrow_mut();
            let gone: Vec<String> = seen
                .keys()
                .filter_map(|k| k.strip_prefix(prefix))
                .filter(|id| !items.iter().any(|(x, _)| x == id))
                .map(str::to_owned)
                .collect();
            let mut moved: Vec<String> = Vec::new();
            for id in gone {
                seen.remove(&format!("{prefix}{id}"));
                moved.push(id);
            }
            for (id, v) in items {
                if seen.insert(format!("{prefix}{id}"), v) != Some(v) {
                    moved.push(id);
                }
            }
            drop(seen);
            for id in moved {
                fired |= super::super::fire_named(app, i, &name, Data::String(id));
            }
            continue;
        }
        let Some((v, payload)) = observe(app, &half.id, &name) else { continue };
        let was = half.seen.borrow_mut().insert(name.clone(), v);
        if was.is_some_and(|w| w != v) {
            fired |= super::super::fire_named(app, i, &name, payload);
        }
    }
    fired
}

/// What signal `name` of plugin `plugin` follows, as a version, and the payload it fires with.
/// `Sessions.Changed`, which follows each session apart, isn't one.
fn observe(app: &App, plugin: &str, name: &str) -> Option<(u64, Data)> {
    match name {
        // The routed session, and whether its data has loaded: a window routed at launch
        // (a restored tab) knows the id before the session, which `Routed` returns only then.
        "Sessions.RoutedChanged" => {
            let id = app.active_session_id();
            Some((hash((id, id.is_some_and(|id| app.session(id).is_some()))), id.map_or(Data::Nil, |id| session_data(app, id))))
        }
        "Models.Changed" => Some((super::session::models_version(app), Data::Nil)),
        "Composer.PickerChanged" => {
            let kind = app.composer_ext.pickers.open().map(crate::pickers::Kind::key);
            Some((hash(kind), kind.map_or(Data::Nil, |k| Data::String(k.to_owned()))))
        }
        "Composer.TextChanged" => {
            let text = rune::Tracked::untracked(&app.composer).text.as_str();
            Some((hash((text.len(), text)), Data::Nil))
        }
        "Composer.FocusChanged" => {
            let focused = app.has_composer() && !app.settings_open() && rune::Tracked::untracked(&app.composer).focused;
            Some((u64::from(focused), Data::Bool(focused)))
        }
        "Timeline.Changed" => Some((super::timeline::turns_version(app), Data::Nil)),
        "Timeline.ActiveMessageChanged" => {
            let msg = super::timeline::active_message(app);
            Some((hash(&msg), msg.map_or(Data::Nil, Data::String)))
        }
        "Comments.Changed" => {
            let sid = app.active_session_id().unwrap_or_default();
            Some((hash((sid, super::comments::version(app, sid))), Data::Nil))
        }
        "Tabs.Changed" => Some((super::tabs::tabs_version(app), Data::Nil)),
        "Diff.Changed" => {
            let sid = app.active_session_id().unwrap_or_default();
            let v = (
                sid,
                super::super::native::diff::totals_version(app, sid),
                super::super::native::diff::meta_version(app, sid),
                super::super::native::diff::version(app, sid).0,
            );
            Some((hash(v), Data::Nil))
        }
        "Theme.Changed" => {
            let p = crate::palette::pal(app.plugins.dark.get());
            Some((hash((p.theme, p.generation, p.dark)), map([("scheme", Data::String(if p.dark { "dark" } else { "light" }.into()))])))
        }
        "I18n.Changed" | "App.LocaleChanged" => Some((hash(opencode_i18n::locale().id()), Data::String(opencode_i18n::locale().id().to_owned()))),
        "App.ReducedMotionChanged" => {
            let on = *app.appearance_state.reduced_motion;
            Some((u64::from(on), Data::Bool(on)))
        }
        "App.VisibilityChanged" => {
            let visible = super::app_meta::window_visible(app);
            Some((u64::from(visible), Data::Bool(visible)))
        }
        // The event connection of the server the window works against (the routed tab's): it
        // fires as that connection drops or comes back, and with the new one's state as the
        // window moves to another server.
        "Server.Connected" => {
            let connected = app.live() && !crate::reconnect::down(app);
            Some((hash((app.server_key(), connected)), Data::Bool(connected)))
        }
        "Servers.Changed" => Some((super::servers_version(app), Data::Nil)),
        "ctx.FocusChanged" => {
            let focused = !app.plugins.window_blurred.get();
            Some((u64::from(focused), Data::Bool(focused)))
        }
        "Updater.StateChanged" => Some((crate::updater::revision(app), crate::updater::state_data(app))),
        "Browser.AddressSelectionChanged" if plugin == crate::surfaces::browser::PLUGIN => {
            let (start, end, len, composing, focused) = super::super::editors::selection_in(app, plugin, 0);
            Some((
                hash((start, end, len, composing, focused)),
                map([
                    ("start", Data::Number(start as f64)),
                    ("end", Data::Number(end as f64)),
                    ("len", Data::Number(len as f64)),
                    ("composing", Data::Bool(composing)),
                    ("focused", Data::Bool(focused)),
                ]),
            ))
        }
        n => {
            let editor = |suffix: &str| n.strip_prefix("editor.").and_then(|s| s.strip_suffix(suffix)).and_then(|s| s.parse::<usize>().ok());
            if let Some(index) = editor(".FocusChanged") {
                let focused = super::super::editors::focused_in(app, plugin, index);
                Some((hash(focused), Data::Bool(focused)))
            } else if let Some(index) = editor(".Changed") {
                let text = super::super::editors::text_in(app, plugin, index);
                Some((hash(&text), Data::String(text)))
            } else if let Some(store) = n.strip_prefix("Store.").and_then(|s| s.strip_suffix(".Changed")) {
                Some((store_version(plugin, store), Data::Nil))
            } else if let Some(name) = n.strip_prefix("MemoryStore.").and_then(|s| s.strip_suffix(".Changed")) {
                let payload = super::store::memory_value(plugin, name).unwrap_or(Data::Nil);
                Some((super::store::memory_version(plugin, name), Data::List(vec![payload])))
            } else if let Some(id) = n.strip_prefix("Diff.custom.").and_then(|s| s.strip_suffix(".Changed")).and_then(|s| s.parse::<u64>().ok()) {
                Some((super::super::native::custom_diff::version(app, id), Data::Nil))
            } else if let Some(session) = n.strip_prefix("Diff.").and_then(|s| s.strip_suffix(".Changed")) {
                Some((hash(super::super::native::diff::version(app, session)), Data::Nil))
            } else {
                n.strip_prefix("Contracts.").and_then(|s| s.strip_suffix(".Changed")).map(|id| (contract_generation(id), Data::Nil))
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
    if let Some((v, _)) = observe(app, &p.half.id, &changed) {
        seen.insert(changed, v);
    }
    if p.half.is_builtin("browser") && index == 0 {
        if let Some((v, _)) = observe(app, &p.half.id, "Browser.AddressSelectionChanged") {
            seen.insert("Browser.AddressSelectionChanged".into(), v);
        }
    }
}

/// Running sessions and their ancestors (up to 32 levels), precomputed once per bulk
/// `Sessions.Changed` sweep so each catalog session checks a set instead of walking parents.
pub(super) fn running_ancestors(app: &App) -> std::collections::HashSet<&str> {
    let mut out = std::collections::HashSet::new();
    for r in app.running.iter() {
        for cur in std::iter::successors(Some(r.as_str()), |cur| app.session(cur)?.parent.as_deref()).take(32) {
            out.insert(cur);
        }
    }
    out
}

pub(super) fn sessions_dep_hash(app: &App) -> u64 {
    let inputs = SessionInputs::read(app);
    let mut slot = app.plugins.session_sweep.borrow_mut();
    ensure_sweep(&mut slot, app, &inputs).list_hash
}

fn with_session_sweep<R>(app: &App, inputs: &SessionInputs, f: impl FnOnce(&[(String, u64)]) -> R) -> R {
    let mut slot = app.plugins.session_sweep.borrow_mut();
    let sweep = ensure_sweep(&mut slot, app, inputs);
    f(&sweep.rows)
}

fn ensure_sweep<'s, 'a>(
    slot: &'s mut CachedSessionSweep,
    app: &'a App,
    inputs: &SessionInputs,
) -> &'s CachedSessionSweep {
    if slot.inputs.as_ref() == Some(inputs) {
        return slot;
    }
    let running: std::collections::HashSet<&'a str> = running_ancestors(app);
    let proj_by_id: std::collections::HashMap<&'a str, &'a opencode_kit::model::Project> =
        app.projects.iter().map(|p| (p.id.as_str(), p)).collect();
    let mut dir_cache: std::collections::HashMap<(&'a str, &'a str), Option<&'a str>> =
        std::collections::HashMap::new();
    let mut req_flags: std::collections::HashMap<&'a str, (bool, bool)> =
        std::collections::HashMap::new();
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
                   dir_cache: &mut std::collections::HashMap<(&'a str, &'a str), Option<&'a str>>| {
        let id = s.id.as_str();
        let busy = running.contains(id);
        let t = transcripts.get(id);
        let (has_perm, has_form) = req_flags.get(id).copied().unwrap_or((false, false));
        let status = if has_perm {
            "waiting-permission"
        } else if has_form {
            "waiting-question"
        } else if busy {
            "busy"
        } else if super::session::has_assistant_failure(t) || s.outcome.as_deref() == Some("failed") {
            "error"
        } else {
            "idle"
        };
        let proj_id = super::session::resolve_project_id_fast(app, s, &proj_by_id, dir_cache);
        super::session::session_version_with(app, s, t, busy, status, proj_id)
    };
    let mut h = std::hash::DefaultHasher::new();
    if slot.rows.len() == app.sessions.len()
        && slot.rows.iter().zip(app.sessions.iter()).all(|((id, _), s)| id == &s.id)
    {
        for ((_, v), s) in slot.rows.iter_mut().zip(app.sessions.iter()) {
            let next_v = compute(s, &mut dir_cache);
            next_v.hash(&mut h);
            *v = next_v;
        }
    } else {
        slot.rows.clear();
        slot.rows.reserve(app.sessions.len());
        for s in app.sessions.iter() {
            let v = compute(s, &mut dir_cache);
            v.hash(&mut h);
            slot.rows.push((s.id.clone(), v));
        }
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
    if let Some((v, _)) = observe(app, &half.id, name) {
        seen.entry(name.to_owned()).or_insert(v);
    }
}

/// A session as `Data`, the record `Sessions:Get` returns.
pub fn session_data(app: &App, id: &str) -> Data {
    let Some(info) = app.session(id) else { return Data::Nil };
    let busy = app.subtree_running(&info.id);
    let t = rune::Tracked::untracked(&app.transcripts).get(&info.id);
    let status = super::session::session_status_for(app, info, busy, super::session::has_assistant_failure(t));
    map([
        ("id", Data::String(info.id.clone())),
        ("directory", Data::String(info.directory.clone())),
        ("title", Data::String(info.title.clone())),
        ("busy", Data::Bool(busy)),
        ("status", Data::String(status.to_owned())),
        ("version", Data::Integer((session_version(app, id) >> 11) as i64)),
        ("cost", Data::Number(app.session_cost(id))),
    ])
}
