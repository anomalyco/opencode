//! Session ownership and retention of plugin cache entries.

use super::PluginHostFeature;
use crate::App;
use crate::plugin_host::runtime::engine;

fn strip_contrib_id<'a, 'b>(rest: &'a str, ids: impl Iterator<Item = &'b str>) -> Option<&'a str> {
    let mut best: Option<&'a str> = None;
    for id in ids {
        if let Some(after) = rest.strip_prefix(id).and_then(|r| r.strip_prefix(':'))
            && best.is_none_or(|b| after.len() < b.len())
        {
            best = Some(after);
        }
    }
    best
}

/// Extracts the non-empty owning session ID from a session-scoped plugin surface key, matching
/// the longest registered contribution ID so `:` inside a `spec.id` or trailing instance/path
/// (such as Windows drive letters) never mis-parses the session segment. Returns `None` for
/// global surfaces, empty session IDs, or unrecognized keys so callers keep/hash them conservatively.
pub(crate) fn surface_key_session<'a>(
    key: &'a str,
    contribs: &crate::plugin_host::plugin::Contribs,
) -> Option<&'a str> {
    let after = if let Some(rest) = key.strip_prefix("panel:").or_else(|| key.strip_prefix("label:")) {
        strip_contrib_id(rest, contribs.panels.iter().map(|p| p.spec.id.as_str()))?
    } else if let Some(rest) = key.strip_prefix("file:") {
        strip_contrib_id(rest, contribs.file_viewers.iter().map(|f| f.spec.id.as_str()))?
    } else if let Some(rest) = key.strip_prefix("code:") {
        strip_contrib_id(rest, contribs.code_blocks.iter().map(|c| c.spec.id.as_str()))?
    } else if let Some(rest) = key.strip_prefix("slot:") {
        let (slot_name, tail) = rest.split_once(':')?;
        if !slot_name.starts_with("session.") {
            return None;
        }
        let after = strip_contrib_id(
            tail,
            contribs
                .slots
                .iter()
                .filter(|s| s.spec.at.as_str() == slot_name)
                .map(|s| s.spec.id.as_str()),
        )?;
        let sid = match slot_name {
            "session.header" | "session.location.menu" => after,
            "session.panel.end"
            | "session.panel.new"
            | "session.panel.new.list"
            | "session.message.footer"
            | "session.message.menu" => after.split(':').next()?,
            _ => return None,
        };
        return (!sid.is_empty()).then_some(sid);
    } else {
        return None;
    };
    let sid = after.split(':').next()?;
    (!sid.is_empty()).then_some(sid)
}

/// Maximum memoized `panels::answer` entries retained after session and live-plugin pruning.
const MAX_PANEL_ANSWERS: usize = 512;
/// Maximum memoized `cx::answer` command flag entries retained after live-command pruning.
const MAX_COMMAND_ANSWERS: usize = 512;
/// Maximum cached panel drag-size surface entries retained after session pruning.
const MAX_PANEL_DRAG_SIZES: usize = 256;

fn resource_key_session(key: &str) -> Option<&str> {
    let path = key.split_once('\n').map_or(key, |(_, p)| p);
    let sid = path.strip_prefix("/api/session/").and_then(|r| r.split(['/', '?']).next())?;
    (!sid.is_empty() && !matches!(sid, "active" | "status")).then_some(sid)
}

fn keep_panel_answer(key: &crate::plugin_host::panels::AnswerKey, plugins: &[crate::plugin_host::Plugin], keep: &dyn Fn(&str) -> bool) -> bool {
    plugins.iter().any(|p| {
        p.adopted_script().is_some()
            && key.plugin() == &*p.half.id
            && crate::plugin_host::panels::answer_key_session(key.key()).is_none_or(keep)
    })
}

fn drag_key_session<'a>(key: &'a str, plugins: &[crate::plugin_host::Plugin]) -> Option<&'a str> {
    plugins.iter().find_map(|p| {
        let contribs = p.half.contribs.borrow();
        surface_key_session(key, &contribs)
    })
}

impl PluginHostFeature {
    /// Inserts every distinct session ID referenced by plugin caches into `out` so quiet 30 s
    /// sweeps evaluate liveness strictly against cached entries rather than cloning every subagent
    /// row across all servers.
    pub(crate) fn collect_cache_session_ids(s: &App, out: &mut std::collections::HashSet<String>) {
        crate::plugin_host::services::timeline::collect_cache_session_ids(s, out);
        let mut insert = |id: &str| {
            if !id.is_empty() && !out.contains(id) {
                out.insert(id.to_owned());
            }
        };
        let plugins = rune::Tracked::untracked(&s.plugins);
        for id in plugins.last_usage.borrow().keys() {
            insert(id);
        }
        for key in plugins.panel_listed.borrow().keys() {
            insert(key.session());
        }
        for key in plugins.panel_answers.borrow().keys() {
            if let Some(sid) = crate::plugin_host::panels::answer_key_session(key.key()) {
                insert(sid);
            }
        }
        for ((_, sid), _) in plugins.pill_answers.borrow().iter() {
            insert(sid);
        }
        for key in plugins.panel_drag_sizes.borrow().keys() {
            for p in &plugins.list {
                let contribs = p.half.contribs.borrow();
                if let Some(sid) = surface_key_session(key, &contribs) {
                    insert(sid);
                    break;
                }
            }
        }
        for p in &plugins.list {
            for key in p.half.resources.borrow().keys() {
                if let Some(sid) = resource_key_session(key) {
                    insert(sid);
                }
            }
            let contribs = p.half.contribs.borrow();
            for key in p.half.reads.borrow().keys() {
                if let Some(sid) = surface_key_session(key, &contribs) {
                    insert(sid);
                }
            }
            for key in p.half.failed.borrow().iter() {
                if let Some(sid) = surface_key_session(key, &contribs) {
                    insert(sid);
                }
            }
            for key in p.half.empty.borrow().iter() {
                if let Some(sid) = surface_key_session(key, &contribs) {
                    insert(sid);
                }
            }
        }
    }

    /// Lightweight, non-STW plugin cache pruning shared by the 30-second active sweep
    /// (`full_rest == false`) and full idle rest (`full_rest == true`). Only `full_rest` trims
    /// source-keyed plugin images or wipes `> 256` `slot:session.message.footer:` surface entries;
    /// full all-VM JS GC, VM dormancy, and `session_sweep` clearing remain in `plugin_host.rest`
    /// (active sweeps stagger shrinking GC and step dirty VMs via `Self::step_active_gc`). Returns `true` when any
    /// memo, resource, or surface entry was evicted.
    pub(crate) fn prune_caches(s: &mut App, keep: &dyn Fn(&str) -> bool, full_rest: bool) -> bool {
        let mode = if full_rest { CachePruneMode::FullRest } else { CachePruneMode::Active };
        Self::prune_caches_with_mode(s, keep, mode)
    }

    /// Quiet 5-minute maintenance prune: runs active session retention and also drops
    /// `slot:session.message.menu:` entries from `reads` when more than 256 menu entries exist and
    /// no popup/context menu is open. Preserves `failed` (suppresses failing renderers until reload,
    /// `surfaces.rs:33-36`) and `empty` (avoids bumping `half.epoch` and invalidating visible footer
    /// memos); keeps `slot:session.message.footer:` `> 256` wipe and unpinned `images.rest()`
    /// strictly on `full_rest` (pinned image trimming runs in [`Self::trim_images_maintenance`]).
    pub(crate) fn prune_caches_maintenance(s: &mut App, keep: &dyn Fn(&str) -> bool) -> bool {
        Self::prune_caches_with_mode(s, keep, CachePruneMode::QuietMaintenance)
    }

    fn prune_caches_with_mode(s: &mut App, keep: &dyn Fn(&str) -> bool, mode: CachePruneMode) -> bool {
        let popup_open = s.popup.is_open();
        if !popup_open {
            crate::popup::context::clear_message_menu_snapshot(s);
        }
        let full_rest = mode == CachePruneMode::FullRest;
        let prune_menu_reads = mode == CachePruneMode::QuietMaintenance && !popup_open;
        if full_rest {
            #[cfg(target_arch = "wasm32")]
            {
                let hidden = s
                    .kernel
                    .slots
                    .try_untracked(&crate::plugin_host::services::app_meta::WINDOW_VISIBILITY)
                    .is_some_and(|v| !v.is_visible());
                if hidden {
                    rune::Tracked::untracked(&s.plugins).shared.images.borrow_mut().rest();
                } else {
                    let _ = Self::trim_source_images_active(s);
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            rune::Tracked::untracked(&s.plugins).shared.images.borrow_mut().rest();
        }
        let plugins = rune::Tracked::untracked(&s.plugins);
        let clear_code_node =
            full_rest && !s.any_other_live_window() && rune::Tracked::untracked(&s.tabs).is_empty();
        let mut pruned = engine::ready(s).is_some_and(|eng| (eng.trim_code_node_cache)(clear_code_node));
        pruned |= crate::plugin_host::services::timeline::prune_turns_cache(s, keep, full_rest);
        let mut observers_changed = false;
        {
            let mut last_usage = plugins.last_usage.borrow_mut();
            let before = last_usage.len();
            last_usage.retain(|id, _| keep(id));
            pruned |= last_usage.len() != before;
            shrink_map_slack(&mut last_usage);
        }
        {
            let mut panel_listed = plugins.panel_listed.borrow_mut();
            let before = panel_listed.len();
            panel_listed.retain(|key, _| key.session().is_empty() || keep(key.session()));
            if panel_listed.len() != before { pruned = true; observers_changed = true; }
            shrink_map_slack(&mut panel_listed);
        }
        {
            let mut panel_answers = plugins.panel_answers.borrow_mut();
            let before = panel_answers.len();
            if before > 0 {
                panel_answers.retain(|key, _| keep_panel_answer(key, &plugins.list, keep));
                if panel_answers.len() > MAX_PANEL_ANSWERS {
                    panel_answers.clear();
                }
                if panel_answers.len() != before { pruned = true; observers_changed = true; }
            }
            shrink_map_slack(&mut panel_answers);
        }
        {
            let mut pill_answers = plugins.pill_answers.borrow_mut();
            let before = pill_answers.len();
            pill_answers.retain(|((_, sid), _)| sid.is_empty() || keep(sid));
            if pill_answers.len() != before {
                pruned = true;
                observers_changed = true;
                crate::plugin_host::services::timeline::invalidate_reader_cache();
            }
            shrink_vec_slack(&mut pill_answers);
        }
        {
            let mut command_answers = plugins.command_answers.borrow_mut();
            let before = command_answers.len();
            if before > 0 {
                let mut live_cmds = rustc_hash::FxHashSet::default();
                for p in &plugins.list {
                    if p.adopted_script().is_some() {
                        for c in &p.half.contribs.borrow().commands {
                            live_cmds.insert(c.key);
                        }
                    }
                }
                command_answers.retain(|key, _| match key.strip_prefix("command:").and_then(|r| r.rsplit_once(':')) {
                    Some((cmd_key, _)) => live_cmds.contains(cmd_key),
                    None => true,
                });
                if command_answers.len() > MAX_COMMAND_ANSWERS {
                    command_answers.clear();
                }
                if command_answers.len() != before { pruned = true; observers_changed = true; }
            }
            shrink_map_slack(&mut command_answers);
        }
        {
            let active_sid = match rune::Tracked::untracked(&s.route) {
                crate::Route::Session { id, .. } => Some(id.as_str()),
                _ => None,
            };
            let mut drag_sizes = plugins.panel_drag_sizes.borrow_mut();
            let before = drag_sizes.len();
            if before > 0 {
                drag_sizes.retain(|key, _| drag_key_session(key, &plugins.list).is_none_or(keep));
                if drag_sizes.len() > MAX_PANEL_DRAG_SIZES {
                    // Evict only unrecognized/non-session keys first, preserving every live kept session.
                    drag_sizes.retain(|key, _| drag_key_session(key, &plugins.list).is_some());
                }
                if drag_sizes.len() > MAX_PANEL_DRAG_SIZES {
                    // If still over cap, retain active-route entries and trim non-active overflow.
                    let mut excess = drag_sizes.len() - MAX_PANEL_DRAG_SIZES;
                    drag_sizes.retain(|key, _| {
                        if excess == 0 || drag_key_session(key, &plugins.list) == active_sid {
                            true
                        } else {
                            excess -= 1;
                            false
                        }
                    });
                }
                pruned |= drag_sizes.len() != before;
            }
            shrink_map_slack(&mut drag_sizes);
        }
        let prune_seen = mode != CachePruneMode::Active;
        let live_sessions: rustc_hash::FxHashSet<String> = if prune_seen
            && plugins.list.iter().any(|p| p.half.seen.borrow().keys().any(|k| k.starts_with("Sessions.Changed:")))
        {
            let mut live: rustc_hash::FxHashSet<String> = rune::Tracked::untracked(&s.sessions)
                .iter()
                .map(|info| info.id.to_string())
                .collect();
            s.checkout.for_each_parked(|link, _, _, _| {
                let _ = link.with_home_data(|_, parked_sessions, _, _, _| {
                    for info in parked_sessions {
                        live.insert(info.id.to_string());
                    }
                });
            });
            live
        } else {
            rustc_hash::FxHashSet::default()
        };
        for p in plugins.list.iter() {
            let mut resources = p.half.resources.borrow_mut();
            let res_before = resources.len();
            resources.retain(|key, _| resource_key_session(key).is_none_or(keep));
            pruned |= resources.len() != res_before;
            shrink_map_slack(&mut resources);
            drop(resources);
            let contribs = p.half.contribs.borrow();
            let keep_surface = |key: &str| surface_key_session(key, &contribs).is_none_or(keep);
            let mut reads = p.half.reads.borrow_mut();
            let reads_before = reads.len();
            reads.retain(|key, _| keep_surface(key));
            if full_rest && reads.len() > 256 {
                reads.retain(|key, _| !key.starts_with("slot:session.message."));
            } else if prune_menu_reads
                && reads.len() > 256
                && reads.keys().filter(|k| k.starts_with("slot:session.message.menu:")).count() > 256
            {
                reads.retain(|key, _| !key.starts_with("slot:session.message.menu:"));
            }
            if reads.len() != reads_before {
                pruned = true;
                observers_changed = true;
                crate::plugin_host::services::timeline::invalidate_reader_cache();
            }
            shrink_map_slack(&mut reads);
            drop(reads);
            let mut failed = p.half.failed.borrow_mut();
            let failed_before = failed.len();
            failed.retain(|key| keep_surface(key));
            if full_rest && failed.len() > 256 {
                failed.retain(|key| !key.starts_with("slot:session.message."));
            }
            pruned |= failed.len() != failed_before;
            shrink_set_slack(&mut failed);
            drop(failed);
            let mut empty = p.half.empty.borrow_mut();
            let before = empty.len();
            empty.retain(|key| keep_surface(key));
            if full_rest && empty.len() > 256 {
                empty.retain(|key| !key.starts_with("slot:session.message."));
            }
            if empty.len() != before {
                pruned = true;
                p.half.epoch.set(p.half.epoch.get().wrapping_add(1));
            }
            shrink_set_slack(&mut empty);
            drop(empty);
            if prune_seen {
                let mut seen = p.half.seen.borrow_mut();
                let seen_before = seen.len();
                seen.retain(|key, _| match key.strip_prefix("Sessions.Changed:") {
                    Some(sid) => keep(sid) || live_sessions.contains(sid),
                    None => true,
                });
                pruned |= seen.len() != seen_before;
                shrink_map_slack(&mut seen);
            }
        }
        if observers_changed {
            crate::plugin_host::services::composer_state::refresh_composer_text_observers(s);
        }
        pruned
    }
}

fn shrink_map_slack<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher>(
    map: &mut std::collections::HashMap<K, V, S>,
) {
    if map.is_empty() {
        if map.capacity() > 0 {
            map.shrink_to_fit();
        }
    } else if map.capacity() > map.len().saturating_mul(2).max(16) {
        map.shrink_to(map.len().max(16));
    }
}

fn shrink_set_slack<T: Eq + std::hash::Hash, S: std::hash::BuildHasher>(
    set: &mut std::collections::HashSet<T, S>,
) {
    if set.is_empty() {
        if set.capacity() > 0 {
            set.shrink_to_fit();
        }
    } else if set.capacity() > set.len().saturating_mul(2).max(16) {
        set.shrink_to(set.len().max(16));
    }
}

fn shrink_vec_slack<T>(vec: &mut Vec<T>) {
    if vec.is_empty() {
        if vec.capacity() > 0 {
            vec.shrink_to_fit();
        }
    } else if vec.capacity() > vec.len().saturating_mul(2).max(16) {
        vec.shrink_to(vec.len().max(16));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CachePruneMode {
    Active,
    QuietMaintenance,
    FullRest,
}
