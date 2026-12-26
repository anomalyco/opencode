//! Asks the server to watch each open file, as Desktop's file model does
//! (`packages/app/src/workspaces/files/model.tsx`, `watch` and `unwatch`): when a file tab opens
//! and each time one shows (the server keeps a watch 24 hours from the latest ask), for every
//! open file tab when the stream connects or comes back (a restarted server forgets its
//! watches), and no more when the last tab holding it closes or its session is dropped. The
//! server then publishes `filesystem.changed` for it. A server keeps at most 256 watches a
//! folder and drops the one that would expire first for a new one: that file hears nothing
//! more until its tab shows again. Errors are ignored, as Desktop's are (an older server has no
//! such route). Live servers only. Outside-of-workspace absolute files watch via their own
//! `(parent_dir, basename)` (`packages/server/src/handlers/fs.ts:68-108`), unlike official's
//! `model.tsx:436-447` which skips `path.absolute`; virtual (`skill://`) and machine paths are not
//! watched.

use std::collections::{BTreeSet, HashMap};

use opencode_kit::async_task::spawn_async;
use opencode_kit::client::Server;
use opencode_search::query::percent_encode;
use serde_json::json;

use crate::{FilesHost, TreeLoadEvent, TreeRefresh, TreeRefreshEvent, shrink_if_empty};

/// Canonical per-server `(server_base, folder, path)` lookup key for [`Watches`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WatchKey {
    server: String,
    dir: String,
    rel: String,
}

impl WatchKey {
    fn new(server_base: &str, dir: &str, rel: &str) -> Self {
        let win = opencode_kit::path::windows(dir);
        Self {
            server: normalize_server_base(server_base).to_owned(),
            dir: canonical_watch_part(dir, win),
            rel: canonical_watch_part(rel, win),
        }
    }
}

/// One active server file watch: its owning [`Server`], original HTTP request paths, and holder
/// strip roots (`FilesHost::panel_root`).
pub struct WatchEntry {
    server: Server,
    dir: String,
    rel: String,
    holders: BTreeSet<String>,
}

/// Active server file watches keyed by canonical `(server_base, folder, path)`.
pub type Watches = HashMap<WatchKey, WatchEntry>;

pub(crate) fn normalize_server_base(base: &str) -> &str {
    base.trim_end_matches('/')
}

pub(crate) fn matches_live_server(host: &dyn FilesHost, server_base: &str) -> bool {
    host.live_server()
        .is_some_and(|srv| normalize_server_base(&srv.base) == normalize_server_base(server_base))
}

fn canonical_watch_part(part: &str, windows: bool) -> String {
    let mut out = opencode_kit::path::trim(part).replace('\\', "/");
    if windows {
        out.make_ascii_lowercase();
    }
    out
}

/// Iterates every holder session ID currently recorded across [`Watches`].
pub fn holder_sessions(watches: &Watches) -> impl Iterator<Item = &str> {
    watches.values().flat_map(|entry| entry.holders.iter().map(String::as_str))
}

/// True when `sid`'s panel root already holds an active watch on the current server for `path`.
pub(crate) fn is_held(host: &dyn FilesHost, sid: &str, path: &str) -> bool {
    let Some((server, dir, rel)) = target(host, sid, path) else { return false };
    let key = WatchKey::new(&server.base, &dir, &rel);
    let root = host.panel_root(sid);
    host.files()
        .watches
        .get(&key)
        .is_some_and(|entry| entry.holders.contains(root))
}

/// Ensures active tab `(sid, path)` is watched when `shown_watched` transitions: skips a redundant
/// `POST` when only navigating within the same `panel_root` strip for an already-held file, while
/// re-arming whenever the tab, strip, folder, or server changes.
pub(crate) fn watch_shown(
    host: &mut dyn FilesHost,
    prev: Option<&(String, String)>,
    sid: &str,
    path: &str,
) -> bool {
    if !host.is_live() || !watchable_path(path) {
        return true;
    }
    let same_strip_tab = prev.is_some_and(|(prev_sid, prev_path)| {
        prev_path == path && host.panel_root(prev_sid) == host.panel_root(sid)
    });
    (same_strip_tab && is_held(host, sid, path)) || watch(host, sid, path)
}

/// `sid`'s tab for `path` opened or showed: (re)arm its watch. False when it can't be asked yet
/// (its session isn't on the active server or its folder isn't known for a relative path) or at
/// all (a fixture or virtual path).
pub fn watch(host: &mut dyn FilesHost, sid: &str, path: &str) -> bool {
    let Some((server, dir, rel)) = target(host, sid, path) else { return false };
    let key = WatchKey::new(&server.base, &dir, &rel);
    let holder = host.panel_root(sid).to_owned();
    match host.files_mut().watches.entry(key) {
        std::collections::hash_map::Entry::Occupied(mut occ) => {
            let entry = occ.get_mut();
            entry.server = server.clone();
            entry.dir.clone_from(&dir);
            entry.rel.clone_from(&rel);
            entry.holders.insert(holder);
        }
        std::collections::hash_map::Entry::Vacant(vac) => {
            vac.insert(WatchEntry {
                server: server.clone(),
                dir: dir.clone(),
                rel: rel.clone(),
                holders: BTreeSet::from([holder]),
            });
        }
    }
    send(&server, "POST", &dir, &rel);
    true
}

/// `sid`'s tab for `path` closed: the watch stops once no session's tab holds it.
pub fn unwatch(host: &mut dyn FilesHost, sid: &str, path: &str) {
    let key = if let Some((server, dir, rel)) = target(host, sid, path) {
        WatchKey::new(&server.base, &dir, &rel)
    } else if host.is_live()
        && let Some(server) = host.live_server()
        && let Some(WatchPath::Outside { dir, name }) = parse_watch_path(path)
    {
        WatchKey::new(&server.base, &dir, &name)
    } else {
        return;
    };
    let root = host.panel_root(sid).to_owned();
    let removed = {
        let watches = &mut host.files_mut().watches;
        let empty = watches.get_mut(&key).is_some_and(|entry| {
            entry.holders.remove(root.as_str());
            entry.holders.remove(sid);
            entry.holders.is_empty()
        });
        if empty {
            let entry = watches.remove(&key);
            shrink_if_empty(watches);
            entry
        } else {
            None
        }
    };
    if let Some(entry) = removed {
        send(&entry.server, "DELETE", &entry.dir, &entry.rel);
    }
}

/// Drops every watch holder rejected by `keep`, sending `DELETE` to each emptied entry's owning
/// [`Server`].
pub fn prune(host: &mut dyn FilesHost, mut keep: impl FnMut(&str) -> bool) {
    let mut expired = Vec::new();
    {
        let watches = &mut host.files_mut().watches;
        watches.retain(|_, entry| {
            entry.holders.retain(|sid| keep(sid));
            if entry.holders.is_empty() {
                expired.push((entry.server.clone(), entry.dir.clone(), entry.rel.clone()));
                false
            } else {
                true
            }
        });
        shrink_if_empty(watches);
    }
    for (server, dir, rel) in expired {
        send(&server, "DELETE", &dir, &rel);
    }
}

/// `sid`'s open files were dropped (its session closed): its own watches stop, while a shared
/// panel's still-open tab (`panel_root` of a child session) keeps its watches.
pub fn forget_session(host: &mut dyn FilesHost, sid: &str) {
    host.forget_pdf_session(sid);
    {
        let pane = host.files_mut();
        pane.forget_video_auth_session(sid);
        pane.clear_deferred_search(sid);
        if let Some(prev) = pane.find_fetches.remove(sid) {
            prev.cancel();
            shrink_if_empty(&mut pane.find_fetches);
        }
        pane.prune_dead_shared_dirs();
        if pane.shown_watched.as_ref().is_some_and(|(shown, _)| shown == sid) {
            pane.shown_watched = None;
        }
    }
    prune(host, |holder| holder != sid);
}

/// The stream connected or came back: clear and re-arm watches on the reconnecting server only
/// (preserving other servers' watches, and re-arming only the active strip so off-screen sessions
/// never boot cold server locations until revisited in `shown`), retry/refresh the visible
/// workspace tree immediately, and mark off-screen sessions on this server stale.
pub fn connected(host: &mut dyn FilesHost) {
    if let Some(base) = host.live_server().map(|s| normalize_server_base(&s.base).to_owned()) {
        opencode_kit::servers::fs::invalidate_server(&base);
        let shown = host.active_session_id().map(str::to_owned);
        let shown_changed = {
            let pane = host.files_mut();
            pane.watches.retain(|k, _| k.server != base);
            shrink_if_empty(&mut pane.watches);
            pane.replies.clear_negative(Some(&base), None, shown.as_deref())
                | pane.media.clear_negative(Some(&base), None, shown.as_deref())
        };
        notify_reply_links_cleared(host, shown_changed);
    }
    let active_sid = host.checked_out_active_session_id().map(str::to_owned);
    if let Some(active_sid) = active_sid.as_deref() {
        let active_root = host.panel_root(active_sid).to_owned();
        let mut seen = BTreeSet::new();
        for (sid, path) in open_tabs(host) {
            if host.panel_root(&sid) == active_root && seen.insert(path.clone()) {
                watch(host, active_sid, &path);
            }
        }
    }
    if host.files().shown_watched.as_ref().is_some_and(|(sid, path)| {
        active_sid.as_deref() == Some(sid.as_str()) && watchable_path(path) && !is_held(host, sid, path)
    }) {
        host.files_mut().shown_watched = None;
    }
    let is_live = host.is_live();
    let (mut refresh, mut other_sessions) = (Vec::new(), Vec::new());
    for sid in host.files().sessions.keys() {
        if is_live && host.session_directory(sid).is_none() { continue; }
        if active_sid.as_deref() == Some(sid.as_str()) || host.files_tree_shown_for(sid) {
            refresh.push(sid.clone());
        } else {
            other_sessions.push(sid.clone());
        }
    }
    let mut shown = Vec::new();
    host.files_tree_shown_sessions(&mut shown);
    for sid in shown {
        if (!is_live || host.session_directory(&sid).is_some()) && !refresh.contains(&sid) { refresh.push(sid); }
    }
    for sid in refresh { crate::ops::refresh_workspace_tree(host, &sid, true); }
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
    let ev_dir = data["eventLocation"]["directory"].as_str();
    if matches!(ty, "location.shutdown" | "session.moved") {
        crate::path_index::on_location_event(host, ty, data, event_sid, ev_dir);
        return;
    }
    let tool_mutates = ty == "session.tool.success" && tool_may_mutate_files(data);
    if matches!(ty, "session.revert.committed" | "vcs.branch.updated")
        && let Some(dir) = event_directory(host, event_sid, ev_dir)
    {
        let live_base = host.live_server().map(|s| normalize_server_base(&s.base).to_owned());
        clear_negative_dir(host, live_base.as_deref(), &dir);
    } else if tool_mutates && let Some(dir) = event_directory(host, event_sid, ev_dir) {
        let live_base = host.live_server().map(|s| normalize_server_base(&s.base).to_owned());
        let paths = collect_mutated_paths(data);
        if paths.is_empty() {
            clear_negative_dir(host, live_base.as_deref(), &dir);
        } else {
            let shown = host.active_session_id().map(str::to_owned);
            let mut shown_changed = false;
            let abs_dir = opencode_kit::path::is_absolute(&dir);
            {
                let pane = host.files_untracked();
                for path in paths {
                    let target = if abs_dir && !opencode_kit::path::is_absolute(path) {
                        std::borrow::Cow::Owned(opencode_kit::path::absolute(&dir, path))
                    } else {
                        std::borrow::Cow::Borrowed(path)
                    };
                    if let Some(base) = live_base.as_deref() {
                        opencode_kit::servers::fs::invalidate_file(base, &dir, target.as_ref());
                    }
                    shown_changed |= pane.replies.clear_negative_for_file(live_base.as_deref(), target.as_ref(), shown.as_deref())
                        | pane.media.clear_negative_for_file(live_base.as_deref(), target.as_ref(), shown.as_deref());
                }
            }
            notify_reply_links_cleared(host, shown_changed);
        }
    }
    let mutates = match ty {
        "session.step.ended" | "session.execution.succeeded" | "session.revert.committed" => true,
        "session.tool.success" => tool_mutates,
        _ => false,
    };
    if mutates {
        notify_workspace_tree(host, event_sid, ev_dir);
    }
}

fn clear_negative_dir(host: &mut dyn FilesHost, base: Option<&str>, dir: &str) {
    if let Some(base) = base {
        opencode_kit::servers::fs::invalidate_dir(base, dir, "");
    }
    let shown = host.active_session_id().map(str::to_owned);
    let shown_changed = {
        let pane = host.files_untracked();
        pane.replies.clear_negative(base, Some(dir), shown.as_deref())
            | pane.media.clear_negative(base, Some(dir), shown.as_deref())
    };
    notify_reply_links_cleared(host, shown_changed);
}

fn collect_mutated_paths(data: &serde_json::Value) -> Vec<&str> {
    fn push<'a>(out: &mut Vec<&'a str>, v: &'a serde_json::Value) {
        if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) && !out.contains(&s) {
            out.push(s);
        }
    }
    let mut out = Vec::new();
    for v in [&data["metadata"]["filediff"]["file"], &data["input"]["filePath"], &data["input"]["path"]] {
        push(&mut out, v);
    }
    if let Some(files) = data["metadata"]["files"].as_array() {
        for item in files {
            push(&mut out, item);
            for k in ["file", "filePath", "movePath", "path"] {
                push(&mut out, &item[k]);
            }
        }
    }
    out
}

/// Whether a completed `session.tool.success` event may have created, edited, moved, or
/// removed files in the workspace.
fn tool_may_mutate_files(data: &serde_json::Value) -> bool {
    if data["metadata"]["filediff"].is_object() || data["metadata"]["files"].is_array() {
        return true;
    }
    match data["name"].as_str() {
        Some(name) => !READ_ONLY_TOOLS.iter().any(|tool| name.eq_ignore_ascii_case(tool)),
        None => false,
    }
}

/// Tools that never touch the workspace's files, matched ignoring ASCII case without copying the
/// event's tool name.
const READ_ONLY_TOOLS: [&str; 10] = ["read", "glob", "grep", "list", "ls", "webfetch", "websearch", "todoread", "skill", "question"];

fn shown_checked_out_tree(host: &dyn FilesHost, sid: &str) -> bool {
    let Some(srv) = host.live_server().filter(|s| !s.base.trim_end_matches('/').is_empty()) else { return false };
    let Some(dir) = host.session_directory(sid).filter(|d| !d.is_empty()) else { return false };
    host.files().sessions.get(sid).is_some_and(|ws| ws.matches_live_dir(&srv.base, dir))
        && host.files_tree_shown_for(sid)
}

fn refresh_or_mark_stale(host: &mut dyn FilesHost, sessions: Vec<String>) {
    for sid in sessions {
        if shown_checked_out_tree(host, &sid) {
            crate::ops::refresh_workspace_tree(host, &sid, false);
        } else if let Some(ws) = host.files_mut().sessions.get_mut(&sid) {
            ws.tree_refresh.step(TreeRefreshEvent::MarkStale);
        }
    }
}

fn same_directory(a: &str, b: &str) -> bool {
    opencode_kit::path::contains(a, b) && opencode_kit::path::contains(b, a)
}

fn event_directory(host: &dyn FilesHost, event_sid: &str, event_dir: Option<&str>) -> Option<String> {
    event_dir
        .filter(|d| !d.is_empty())
        .or_else(|| {
            (!event_sid.is_empty())
                .then(|| host.session_directory(event_sid))
                .flatten()
                .filter(|d| !d.is_empty())
        })
        .map(str::to_owned)
}

/// Refreshes (if visible) or marks stale (if hidden) every ready workspace tree matching
/// `event_sid` or `event_dir`.
fn notify_workspace_tree(host: &mut dyn FilesHost, event_sid: &str, event_dir: Option<&str>) {
    let target_dir = event_directory(host, event_sid, event_dir);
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
    refresh_or_mark_stale(host, matching);
}

fn push_read(reads: &mut Vec<(String, String)>, sid: &str, path: &str) {
    if !reads.iter().any(|(s, p)| s == sid && p == path) {
        reads.push((sid.to_owned(), path.to_owned()));
    }
}

fn session_tracks_file(
    files: &crate::FilesPane,
    sid: &str,
    ws: &crate::SessionFiles,
    path: &str,
) -> bool {
    ws.docs.contains_key(path)
        || ws.images.contains_key(path)
        || ws.evicted_images.contains_key(path)
        || ws.videos.contains_key(path)
        || ws.pdfs.contains_key(path)
        || files.reads.running(sid, path)
}

fn same_outside_path(event_doc: &str, tab_path: &str) -> bool {
    if crate::data::is_virtual(tab_path) || !opencode_kit::path::is_absolute(tab_path) {
        return false;
    }
    if tab_path == event_doc {
        return true;
    }
    let norm = crate::data::document_path(tab_path);
    opencode_kit::path::same(event_doc, &norm)
}

fn notify_reply_links_cleared(host: &dyn FilesHost, shown_changed: bool) {
    if !shown_changed {
        return;
    }
    host.touch_files();
    if let Some(wake) = host.waker() {
        wake();
    }
}

/// `filesystem.changed`: an open file changed on disk (Desktop's `invalidateFromWatcher`,
/// `packages/app/src/workspaces/files/watcher.ts`), read again at once, keeping the view, for
/// each session on the active server holding it: in the session on screen whether its tab shows
/// or not, in one off screen when that session shows (`reload`). Matched both inside each
/// session's folder (ignoring workspace `.git` churn) and against open outside absolute tabs,
/// whatever the separators (Desktop compares them as they come, so on Windows a file in a folder
/// never matches). Structural workspace changes refresh the workspace tree or mark it stale.
pub fn changed(host: &mut dyn FilesHost, data: &serde_json::Value) {
    let event = data["event"].as_str().unwrap_or("");
    // `file-watch.ts` emits `"change"` whenever a watched file exists, including after it is
    // recreated; only pure removal events cannot create a missing path.
    let may_add = !matches!(event, "remove" | "delete" | "unlink");
    let live_base = host.live_server().map(|s| normalize_server_base(&s.base).to_owned());
    let Some(file) = data["file"].as_str() else {
        let ev_dir = data["eventLocation"]["directory"].as_str();
        if let Some(dir) = ev_dir.filter(|d| !d.is_empty()) {
            if may_add { clear_negative_dir(host, live_base.as_deref(), dir); }
            else if let Some(base) = live_base.as_deref() { opencode_kit::servers::fs::invalidate_find_dir(base, dir); }
        }
        notify_workspace_tree(host, "", ev_dir);
        return;
    };
    if !file.is_empty() {
        if let Some(base) = live_base.as_deref() {
            let ev_dir = data["eventLocation"]["directory"].as_str().unwrap_or("");
            let is_git = !ev_dir.is_empty() && super::data::relative_path(file, ev_dir).is_some_and(|r| r == ".git" || r.starts_with(".git/"));
            if !is_git { if may_add { opencode_kit::servers::fs::invalidate_file(base, ev_dir, file); } else { opencode_kit::servers::fs::invalidate_find_file(base, ev_dir, file); } }
        }
        if may_add {
            let shown = host.active_session_id().map(str::to_owned);
            let pane = host.files_untracked();
            let shown_changed = pane.replies.clear_negative_for_file(live_base.as_deref(), file, shown.as_deref())
                | pane.media.clear_negative_for_file(live_base.as_deref(), file, shown.as_deref());
            notify_reply_links_cleared(host, shown_changed);
        }
    }
    let mut reads = Vec::new();
    let mut refresh_sessions = Vec::new();
    let file_drive = file.as_bytes().get(1) == Some(&b':');
    let file_doc = if browser_policy::is_unc_or_device_path_for(file, file_drive)
        || super::data::is_virtual(file)
    {
        String::new()
    } else {
        super::data::document_path(file)
    };
    let match_outside = opencode_kit::path::is_absolute(&file_doc)
        && (file_doc.starts_with('/') || file_doc.as_bytes().get(2) == Some(&b'/'));
    let files = host.files();
    for (sid, ws) in files.sessions.iter() {
        let Some(session_dir) = host.session_directory(sid) else {
            continue;
        };
        if !session_dir.is_empty()
            && let Some(path) = super::data::relative_path(file, session_dir)
            && path != ".git"
            && !path.starts_with(".git/")
        {
            if session_tracks_file(files, sid, ws, &path) {
                push_read(&mut reads, sid, &path);
            }
            let structural = event != "change"
                || (!ws.known_files.contains(&path) && !ws.known_dirs.contains(&path));
            if structural && ws.tree_load.is_ready() {
                refresh_sessions.push(sid.clone());
            }
        }
        if match_outside {
            let candidates = ws
                .docs
                .keys()
                .chain(ws.images.keys())
                .chain(ws.evicted_images.keys())
                .chain(ws.videos.keys())
                .chain(ws.pdfs.keys())
                .map(String::as_str)
                .chain(files.reads.running_in(sid));
            for key in candidates {
                if same_outside_path(&file_doc, key) {
                    push_read(&mut reads, sid, key);
                }
            }
        }
    }
    for (sid, path) in reads {
        reload(host, &sid, &path);
    }
    refresh_or_mark_stale(host, refresh_sessions);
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
    if host.checked_out_active_session_id() != Some(sid) {
        host.files_mut().reads.outdate(sid, path);
        return;
    }
    super::trace::changed(sid, path);
    if super::video::is_video(path) || super::video::is_audio(path) {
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

/// Session `sid` came on screen: re-arm any open file watches deferred while its strip was off
/// screen, read files that changed while it was off silently (the shown tab first), and refresh a
/// stale visible workspace tree.
pub fn shown(host: &mut dyn FilesHost, sid: &str) {
    if host.checked_out_active_session_id() != Some(sid) {
        return;
    }
    let root = host.panel_root(sid).to_owned();
    let mut seen = BTreeSet::new();
    let need_watch: Vec<String> = host
        .all_open_file_tabs()
        .into_iter()
        .filter(|(s, path)| {
            host.panel_root(s) == root
                && seen.insert(path.clone())
                && target(host, sid, path).is_some()
                && !is_held(host, sid, path)
        })
        .map(|(_, path)| path)
        .collect();
    for path in need_watch {
        watch(host, sid, &path);
    }
    if host.files_tree_shown_for(sid)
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

/// The stream came back: a change made while the server was away went unreported, so every open
/// file on the reconnecting server reads again once, the shown one first (one read at a time per
/// file, as in a burst).
pub fn reread(host: &mut dyn FilesHost) {
    let visible = host.visible_file_tabs();
    for (sid, path) in open_tabs(host) {
        if host.session_directory(&sid).is_none() {
            continue;
        }
        let (has_doc, evicted_vis) = {
            let files = host.files();
            files.sessions.get(&sid).map_or((false, false), |w| {
                let has_doc = session_tracks_file(files, &sid, w, &path);
                let evicted_vis = !has_doc
                    && w.doc_evicted(&path)
                    && visible.iter().any(|(s, p)| s == &sid && p == &path);
                (has_doc, evicted_vis)
            })
        };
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

enum WatchPath {
    Workspace(String),
    Outside { dir: String, name: String },
}

fn parse_watch_path(path: &str) -> Option<WatchPath> {
    let drive = path.as_bytes().get(1) == Some(&b':');
    if path.is_empty()
        || crate::data::is_virtual(path)
        || browser_policy::is_unc_or_device_path_for(path, drive)
    {
        return None;
    }
    let norm = crate::data::document_path(path);
    if norm.is_empty() {
        return None;
    }
    if opencode_kit::path::is_absolute(&norm) {
        let rooted = norm.starts_with('/') || norm.as_bytes().get(2) == Some(&b'/');
        if !rooted {
            return None;
        }
        let folder = opencode_kit::path::parent(&norm);
        let name = opencode_kit::path::basename(&norm);
        if folder.is_empty() || name.is_empty() || name == folder {
            return None;
        }
        return Some(WatchPath::Outside {
            dir: folder.to_owned(),
            name: name.to_owned(),
        });
    }
    Some(WatchPath::Workspace(norm))
}

/// Whether `path` names a file that a live server can watch once the session's folder (if needed)
/// is known: workspace-relative and rooted outside paths are watchable; virtual (`skill://`,
/// `/builtin/`), paired-machine, UNC/device, and root-only paths are not.
pub fn watchable_path(path: &str) -> bool {
    parse_watch_path(path).is_some()
}

/// The `(server, folder, relative_path)` watched for `sid`'s file `path`, when watchable now.
fn target(host: &dyn FilesHost, sid: &str, path: &str) -> Option<(Server, String, String)> {
    if !host.is_live() {
        return None;
    }
    let server = host.live_server()?.clone();
    let session_dir = host.session_directory(sid)?;
    match parse_watch_path(path)? {
        WatchPath::Outside { dir, name } => Some((server, dir, name)),
        WatchPath::Workspace(rel) => {
            (!session_dir.is_empty()).then(|| (server, session_dir.to_owned(), rel))
        }
    }
}

fn send(server: &Server, method: &'static str, directory: &str, path: &str) {
    let server = server.clone();
    let path = path.to_owned();
    let url = format!(
        "/api/experimental/fs/watch?location%5Bdirectory%5D={}",
        percent_encode(directory)
    );
    drop(spawn_async("file-watch", async move {
        drop(server.write(method, &url, Some(json!({ "path": path }))).await);
    }));
}
