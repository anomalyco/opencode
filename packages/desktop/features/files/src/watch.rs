//! Asks the server to watch each open file, as Desktop's file model does
//! (`packages/app/src/workspaces/files/model.tsx`, `watch` and `unwatch`): when a file tab opens
//! and each time one shows (the server keeps a watch 24 hours from the latest ask), for every
//! open file tab when the stream connects or comes back (a restarted server forgets its
//! watches), and no more when the last tab holding it closes or its session is dropped. The
//! server then publishes `filesystem.changed` for it. A server keeps at most 256 watches a
//! folder and drops the one that would expire first for a new one: that file hears nothing
//! more until its tab shows again. Errors are ignored, as Desktop's are (an older server has no
//! such route). Live servers only; a path outside the session's folder isn't watched.

use std::collections::BTreeSet;

use opencode_search::query::percent_encode;
use serde_json::json;

use crate::{FilesHost, TreeLoadEvent, TreeRefresh, TreeRefreshEvent};

/// `(folder, path)`: the sessions whose open tabs hold its watch.
pub type Watches = std::collections::HashMap<(String, String), BTreeSet<String>>;

/// `sid`'s tab for `path` opened or showed: (re)arm its watch. False when it can't be asked yet
/// (its session's folder isn't known) or at all (a fixture, a path outside the folder).
pub fn watch(host: &mut dyn FilesHost, sid: &str, path: &str) -> bool {
    let Some(dir) = directory(host, sid, path) else { return false };
    host.files_mut()
        .watches
        .entry((dir.clone(), path.to_owned()))
        .or_default()
        .insert(sid.to_owned());
    send(host, "POST", &dir, path);
    true
}

/// `sid`'s tab for `path` closed: the watch stops once no session's tab holds it.
pub fn unwatch(host: &mut dyn FilesHost, sid: &str, path: &str) {
    let Some(dir) = directory(host, sid, path) else { return };
    let key = (dir.clone(), path.to_owned());
    let empty = {
        let Some(holders) = host.files_mut().watches.get_mut(&key) else { return };
        holders.remove(sid);
        holders.is_empty()
    };
    if empty {
        host.files_mut().watches.remove(&key);
        send(host, "DELETE", &dir, path);
    }
}

/// `sid`'s open files were dropped (its session closed): their watches stop.
pub fn forget_session(host: &mut dyn FilesHost, sid: &str) {
    host.forget_pdf_session(sid);
    {
        let pane = host.files_mut();
        pane.forget_video_auth_session(sid);
        pane.prune_dead_shared_dirs();
    }
    let held: Vec<(String, String)> = host
        .files()
        .watches
        .iter()
        .filter(|(_, sids)| sids.contains(sid))
        .map(|(k, _)| k.clone())
        .collect();
    for (dir, path) in held {
        let key = (dir.clone(), path.clone());
        let empty = host.files_mut().watches.get_mut(&key).is_some_and(|holders| {
            holders.remove(sid);
            holders.is_empty()
        });
        if empty {
            host.files_mut().watches.remove(&key);
            send(host, "DELETE", &dir, &path);
        }
    }
}

/// The stream connected or came back: re-arm open file watches for the active session only (so
/// inactive restored sessions never boot cold server locations at launch or on reconnect; off-
/// screen sessions re-arm their watches in `shown` when revisited), retry/refresh the visible
/// workspace tree immediately, and mark off-screen sessions stale so they refresh when shown.
pub fn connected(host: &mut dyn FilesHost) {
    host.files_mut().watches.clear();
    if let Some(active_sid) = host.active_session_id().map(str::to_owned) {
        for (sid, path) in open_tabs(host) {
            if sid == active_sid {
                watch(host, &sid, &path);
            }
        }
    }
    let primary = host
        .files_tree_shown_session()
        .or_else(|| host.active_session_id().map(str::to_owned));
    let other_sessions: Vec<String> = host
        .files()
        .sessions
        .keys()
        .filter(|sid| primary.as_deref() != Some(sid.as_str()))
        .cloned()
        .collect();
    if let Some(sid) = primary {
        let tracked = host.files().sessions.contains_key(&sid)
            || host.files_tree_shown_session().as_deref() == Some(sid.as_str());
        if tracked {
            crate::ops::refresh_workspace_tree(host, &sid, true);
        }
    }
    if !other_sessions.is_empty() {
        let pane = host.files_mut();
        for sid in other_sessions {
            if let Some(ws) = pane.sessions.get_mut(&sid) {
                if ws.tree_load.is_ready() {
                    ws.tree_refresh.step(TreeRefreshEvent::MarkStale);
                } else {
                    ws.tree_load.step(TreeLoadEvent::ResetFailed);
                }
            }
        }
    }
}

/// Reacts to server stream events that can create, modify, rename, or remove workspace files.
pub fn on_event(host: &mut dyn FilesHost, ty: &str, data: &serde_json::Value, event_sid: &str) {
    if ty == "filesystem.changed" {
        changed(host, data);
        return;
    }
    if !host.is_live() {
        return;
    }
    let mutates = match ty {
        "session.step.ended" | "session.execution.succeeded" | "session.revert.committed" => true,
        "session.tool.success" => tool_may_mutate_files(data),
        _ => false,
    };
    if mutates {
        notify_workspace_tree(host, event_sid, data["eventLocation"]["directory"].as_str());
    }
}

/// Whether a completed `session.tool.success` event may have created, edited, moved, or
/// removed files in the workspace.
fn tool_may_mutate_files(data: &serde_json::Value) -> bool {
    if data["metadata"]["filediff"].is_object() || data["metadata"]["files"].is_array() {
        return true;
    }
    match data["name"].as_str() {
        Some(name) => !matches!(
            name.to_ascii_lowercase().as_str(),
            "read" | "glob" | "grep" | "list" | "ls" | "webfetch" | "websearch" | "todoread" | "skill" | "question"
        ),
        None => false,
    }
}

fn same_directory(a: &str, b: &str) -> bool {
    opencode_kit::path::contains(a, b) && opencode_kit::path::contains(b, a)
}

/// Refreshes (if visible) or marks stale (if hidden) every ready workspace tree matching
/// `event_sid` or `event_dir`.
fn notify_workspace_tree(host: &mut dyn FilesHost, event_sid: &str, event_dir: Option<&str>) {
    let target_dir = event_dir
        .filter(|d| !d.is_empty())
        .or_else(|| {
            (!event_sid.is_empty())
                .then(|| host.session_directory(event_sid))
                .flatten()
                .filter(|d| !d.is_empty())
        })
        .map(str::to_owned);
    let matching: Vec<String> = host
        .files()
        .sessions
        .iter()
        .filter(|(sid, ws)| {
            if !ws.tree_load.is_ready() {
                return false;
            }
            if !event_sid.is_empty() && sid.as_str() == event_sid {
                return true;
            }
            let Some(target) = target_dir.as_deref() else {
                return false;
            };
            host.session_directory(sid)
                .filter(|d| !d.is_empty())
                .is_some_and(|d| same_directory(d, target))
        })
        .map(|(sid, _)| sid.clone())
        .collect();
    if matching.is_empty() {
        return;
    }
    let shown_tree = host.files_tree_shown_session();
    for sid in matching {
        if shown_tree.as_deref() == Some(sid.as_str()) {
            crate::ops::refresh_workspace_tree(host, &sid, false);
        } else if let Some(ws) = host.files_mut().sessions.get_mut(&sid) {
            ws.tree_refresh.step(TreeRefreshEvent::MarkStale);
        }
    }
}

/// `filesystem.changed`: an open file changed on disk (Desktop's `invalidateFromWatcher`,
/// `packages/app/src/workspaces/files/watcher.ts`), read again at once, keeping the view, for
/// each session holding it: in the session on screen whether its tab shows or not, in one off
/// screen when that session shows (`reload`). Matched by its absolute path inside each session's
/// folder, whatever the separators (Desktop compares them as they come, so on Windows a file in
/// a folder never matches). `.git` isn't a file anyone opens. Structural changes (adds, unlinks,
/// renames, or paths not yet in the tree) refresh the workspace tree when shown or mark it stale.
pub fn changed(host: &mut dyn FilesHost, data: &serde_json::Value) {
    let Some(file) = data["file"].as_str() else {
        notify_workspace_tree(host, "", data["eventLocation"]["directory"].as_str());
        return;
    };
    let mut reads = Vec::new();
    let mut refresh_sessions = Vec::new();
    let event = data["event"].as_str().unwrap_or("");
    let files = host.files();
    for (sid, ws) in files.sessions.iter() {
        let Some(path) = host
            .session_directory(sid)
            .and_then(|dir| super::data::relative_path(file, dir))
        else {
            continue;
        };
        if path == ".git" || path.starts_with(".git/") {
            continue;
        }
        if ws.docs.contains_key(&path) || files.reads.running(sid, &path) {
            reads.push((sid.clone(), path.clone()));
        }
        let structural = event != "change"
            || (!ws.known_files.contains(&path) && !ws.known_dirs.contains(&path));
        if structural && ws.tree_load.is_ready() {
            refresh_sessions.push(sid.clone());
        }
    }
    for (sid, path) in reads {
        reload(host, &sid, &path);
    }
    let shown_tree = host.files_tree_shown_session();
    for sid in refresh_sessions {
        if shown_tree.as_deref() == Some(sid.as_str()) {
            crate::ops::refresh_workspace_tree(host, &sid, false);
        } else if let Some(ws) = host.files_mut().sessions.get_mut(&sid) {
            ws.tree_refresh.step(TreeRefreshEvent::MarkStale);
        }
    }
}

/// `sid`'s `path` may have changed: read it again, keeping what shows meanwhile. A video's
/// player opens it again (its file changed under it). A session off screen reads nothing: its
/// file is marked stale and reads when the session shows (`shown`), so an agent rewriting many
/// files costs no reads for files nobody is looking at.
pub fn reload(host: &mut dyn FilesHost, sid: &str, path: &str) {
    let is_shown = host
        .visible_file_tabs()
        .iter()
        .any(|(s, p)| s == sid && p == path)
        || host
            .files()
            .mounted_image_pins
            .iter()
            .any(|(s, p)| s == sid && p == path);
    if !is_shown
        && host
            .files()
            .sessions
            .get(sid)
            .is_some_and(|ws| ws.evicted_docs.contains(path))
        && !host.files().reads.running(sid, path)
    {
        return;
    }
    if !is_shown && crate::image::is_image(path) {
        let pane_ro = host.files();
        if let Some(ws) = pane_ro.sessions.get(sid) {
            // Skip already-evicted hidden rasters unless a reload is already in flight (in which
            // case fall through so `reads` marks `Then::Again` for the newer disk revision).
            if ws.evicted_images.contains_key(path) && !pane_ro.reads.running(sid, path) {
                return;
            }
            if ws.images.contains_key(path) {
                let pane = host.files_mut();
                let evicted = pane
                    .sessions
                    .get_mut(sid)
                    .is_some_and(|ws| ws.evict_image(path));
                if evicted {
                    pane.reads.clear(sid, path);
                    pane.maybe_drop_image_cache();
                    return;
                }
                // Decode previously failed (`has_error()`, e.g. half-written PNG): drop the failed
                // handle and fall through so the repaired file reloads cleanly.
                if let Some(ws) = pane.sessions.get_mut(sid) {
                    ws.remove_image(path);
                }
                pane.maybe_drop_image_cache();
            }
        }
    }
    if host.active_session_id() != Some(sid) {
        host.files_mut().reads.outdate(sid, path);
        return;
    }
    super::trace::changed(sid, path);
    if super::video::is_video(path) {
        let pane = host.files_mut();
        pane.reads.clear(sid, path);
        pane.forget_video_auth(sid, path);
        if let Some(ws) = pane.sessions.get_mut(sid) {
            ws.videos.remove(path);
            ws.docs.remove(path);
        }
        crate::ops::ensure_file_loaded(host, sid, path);
        return;
    }
    crate::ops::read_file(host, sid, path, true);
}

/// Session `sid` came on screen: re-arm any open file watches deferred while it was off screen,
/// read files that changed while it was off silently (the shown tab first), and refresh a stale
/// visible workspace tree.
pub fn shown(host: &mut dyn FilesHost, sid: &str) {
    let need_watch: Vec<String> = host
        .all_open_file_tabs()
        .into_iter()
        .filter(|(s, path)| {
            s == sid
                && directory(host, sid, path).is_some_and(|dir| {
                    !host
                        .files()
                        .watches
                        .get(&(dir, path.clone()))
                        .is_some_and(|holders| holders.contains(sid))
                })
        })
        .map(|(_, path)| path)
        .collect();
    for path in need_watch {
        watch(host, sid, &path);
    }
    if host.files_tree_shown_session().as_deref() == Some(sid)
        && host
            .files()
            .sessions
            .get(sid)
            .is_some_and(|w| w.tree_load.is_ready() && w.tree_refresh == TreeRefresh::Stale)
    {
        crate::ops::refresh_workspace_tree(host, sid, false);
    }
    let mut stale = host.files().reads.stale_in(sid);
    if stale.is_empty() {
        return;
    }
    let first = host.active_file_tab().and_then(|(_, path)| path);
    stale.sort_by_key(|p| Some(p) != first.as_ref());
    for path in stale {
        reload(host, sid, &path);
    }
}

/// The stream came back: a change made while the server was away went unreported, so every
/// open file reads again once, the shown one first (one read at a time per file, as in a burst).
pub fn reread(host: &mut dyn FilesHost) {
    let visible = host.visible_file_tabs();
    for (sid, path) in open_tabs(host) {
        let (has_doc, evicted_vis) = host.files().sessions.get(&sid).map_or((false, false), |w| {
            let has_doc = w.docs.contains_key(&path);
            let evicted_vis = !has_doc
                && w.doc_evicted(&path)
                && visible.iter().any(|(s, p)| s == &sid && p == &path);
            (has_doc, evicted_vis)
        });
        if has_doc {
            reload(host, &sid, &path);
        } else if evicted_vis {
            crate::ops::ensure_file_loaded(host, &sid, &path);
        }
    }
}

/// Every session's open file tabs, the shown one first.
pub fn open_tabs(host: &dyn FilesHost) -> Vec<(String, String)> {
    let shown = host.active_file_tab().and_then(|(sid, path)| Some((sid, path?)));
    let mut tabs: Vec<(String, String)> = shown.iter().cloned().collect();
    for (sid, path) in host.all_open_file_tabs() {
        if shown.as_ref() != Some(&(sid.clone(), path.clone())) {
            tabs.push((sid, path));
        }
    }
    tabs
}

/// The folder `sid`'s file `path` is in, when the server can watch it.
fn directory(host: &dyn FilesHost, sid: &str, path: &str) -> Option<String> {
    if !host.is_live() || path.is_empty() || crate::data::is_outside(path) {
        return None;
    }
    host.session_directory(sid)
        .filter(|d| !d.is_empty())
        .map(str::to_owned)
}

fn send(host: &dyn FilesHost, method: &'static str, directory: &str, path: &str) {
    let Some(server) = host.live_server().cloned() else { return };
    let path = path.to_owned();
    let url = format!("/api/experimental/fs/watch?location%5Bdirectory%5D={}", percent_encode(directory));
    drop(rune::task::spawn("file-watch", move || {
        drop(server.write(method, &url, Some(json!({ "path": path }))));
    }));
}
