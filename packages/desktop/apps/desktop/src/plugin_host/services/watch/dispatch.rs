use std::collections::HashMap;

use rune_psychoscript::Data;

use super::index::is_subtree_running;
use super::{
    SessionInputs, observe_payload, observe_version, session_data, session_data_for, with_key_buf,
    with_session_sweep,
};
use crate::App;
use crate::plugin_host::fire_named;
use crate::plugin_host::services::{self, app_meta, map, session};
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::{aux_windows, native};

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
#[cfg(not(target_arch = "wasm32"))]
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

fn is_server_scoped_signal(name: &str) -> bool {
    matches!(
        name,
        "Sessions.RoutedChanged"
            | "Models.Changed"
            | "Composer.PickerChanged"
            | "Composer.TextChanged"
            | "Composer.FocusChanged"
            | "Timeline.Changed"
            | "Timeline.ActiveMessageChanged"
            | "Comments.Changed"
            | "Diff.Changed"
            | "App.RouteChanged"
            | "Server.Connected"
    ) || (name.starts_with("Diff.") && name.ends_with(".Changed") && !name.starts_with("Diff.custom."))
}

/// Fires plugin `i`'s watched signals whose state moved. True when any fired.
pub fn fire_watched(app: &App, i: usize, vm: u64) -> bool {
    #[cfg(feature = "frame-profile")]
    let _profile = crate::tab_profile::scope("plugin_watches");
    let half = app.plugins.list[i].half.clone();
    let mut to_fire: Vec<(String, Data)> = Vec::new();
    {
        let signals = half.signals.borrow();
        let Some(vm_signals) = signals.get(&vm) else {
            return false;
        };
        if vm_signals.is_empty() {
            return false;
        }
        let mut seen = half.seen.borrow_mut();
        let same_server = services::origin_matches_app(half.server.as_deref(), app);
        let mut session_inputs = None;
        let mut store_sessions_read = false;
        with_key_buf(|key_buf| {
            for name in vm_signals.keys() {
                if name == "Sessions.Changed" {
                    if !same_server {
                        continue;
                    }
                    let inputs = session_inputs.get_or_insert_with(|| SessionInputs::read(app));
                    let previous = half.sessions_read.take();
                    if previous.as_ref().is_some_and(|p| p.same_effective(inputs)) {
                        store_sessions_read = true;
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
                        let cache_running = ids.len() > 1;
                        let mut running = None;
                        for id in ids {
                            if let Some(info) = app.session(id) {
                                let busy = is_subtree_running(app, id, &mut running, cache_running);
                                let ver = session::session_version_for(app, info, busy);
                                key_buf.clear();
                                key_buf.push_str("Sessions.Changed:");
                                key_buf.push_str(id);
                                if update_seen(&mut seen, key_buf.as_str(), ver) {
                                    to_fire.push((name.clone(), session_data_for(app, info, busy, ver)));
                                }
                            }
                        }
                    } else {
                        let fired_ids = with_session_sweep(app, inputs, |rows| {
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
                    store_sessions_read = true;
                    continue;
                }
                // Each page whose address, title or loading moved, or that closed, by its id.
                #[cfg(not(target_arch = "wasm32"))]
                if name == "Browser.Changed" {
                    const PREFIX: &str = "Browser.Changed:";
                    let include_find = half.is_builtin("browser");
                    if !native::browser::has_pages(app, include_find) {
                        let engine_hash = include_find
                            .then(|| native::browser::engine_state_hash(app))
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
                    let pages = native::browser::pages(app, include_find);
                    diff_prefixed(&mut seen, name, PREFIX, pages, key_buf, &mut to_fire);
                    continue;
                }
                if name == "App.HostWindowClosed" {
                    let (seq, counts) = app_meta::host_window_closed_since(half.host_window_closed_seq.get());
                    half.host_window_closed_seq.set(seq);
                    for remaining in counts {
                        to_fire.push((name.clone(), Data::Integer(remaining as i64)));
                    }
                    continue;
                }
                if name == "Workspace.Removed" {
                    let (seq, items) = app_meta::workspace_removed_since(half.workspace_removed_seq.get());
                    half.workspace_removed_seq.set(seq);
                    let origin = half.server.as_deref();
                    for (server, directory) in items.into_iter().filter(|(s, _)| services::origin_allows_server(origin, s)) {
                        to_fire.push((
                            name.clone(),
                            map([("server", Data::String(server)), ("directory", Data::String(directory))]),
                        ));
                    }
                    continue;
                }
                #[cfg(not(target_arch = "wasm32"))]
                if name == "Embeds.Changed" || name == "Windows.Changed" {
                    let is_embeds = name == "Embeds.Changed";
                    let prefix = if is_embeds { "Embeds.Changed:" } else { "Windows.Changed:" };
                    let has_live = if is_embeds {
                        native::embeds::has_any(app, &half.id)
                    } else {
                        !half.contribs.borrow().windows.is_empty()
                    };
                    if !has_live && !seen.keys().any(|k| k.starts_with(prefix)) {
                        continue;
                    }
                    let items = if is_embeds {
                        native::embeds::changes(app, &half.id)
                    } else {
                        aux_windows::changes(app, &half.id)
                    };
                    diff_prefixed(&mut seen, name, prefix, items, key_buf, &mut to_fire);
                    continue;
                }
                if !same_server && is_server_scoped_signal(name) {
                    continue;
                }
                let Some(ver) = observe_version(app, &half.id, name) else { continue };
                // Hold a focused plugin editor's blur while a drawn Rune field menu owns focus so
                // picking Copy/Cut/Paste/Select All does not unmount the field first.
                if ver == 0
                    && seen.get(name.as_str()).copied() == Some(1)
                    && super::editor_index(name, ".FocusChanged").is_some()
                    && crate::popup::field_menu_open(app)
                {
                    continue;
                }
                if update_seen(&mut seen, name, ver) {
                    to_fire.push((name.clone(), observe_payload(app, &half, vm, name, &mut session_inputs)));
                }
            }
        });
        if store_sessions_read {
            half.sessions_read.set(session_inputs);
        }
    }
    if to_fire.is_empty() {
        return false;
    }
    if to_fire.len() > 1 {
        to_fire.sort_by(|a, b| a.0.cmp(&b.0));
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
                payload = observe_payload(app, &half, vm, &name, &mut None);
            }
        }
        fired |= fire_named(app, i, &name, payload);
    }
    fired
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
    #[cfg(not(target_arch = "wasm32"))]
    if p.half.is_builtin("browser")
        && index == 0
        && let Some(v) = observe_version(app, &p.half.id, "Browser.AddressSelectionChanged")
    {
        update_seen(&mut seen, "Browser.AddressSelectionChanged", v);
    }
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
    #[cfg(not(target_arch = "wasm32"))]
    if name == "Embeds.Changed" {
        for (id, v) in native::embeds::changes(app, &half.id) {
            seen.entry(format!("Embeds.Changed:{id}")).or_insert(v);
        }
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if name == "Windows.Changed" {
        for (id, v) in aux_windows::changes(app, &half.id) {
            seen.entry(format!("Windows.Changed:{id}")).or_insert(v);
        }
        return;
    }
    if name == "App.HostWindowClosed" {
        half.host_window_closed_seq.set(app_meta::host_window_closed_seq());
        return;
    }
    if name == "Workspace.Removed" {
        half.workspace_removed_seq.set(app_meta::workspace_removed_seq());
        return;
    }
    if let Some(v) = observe_version(app, &half.id, name) {
        seen.entry(name.to_owned()).or_insert(v);
    }
}
