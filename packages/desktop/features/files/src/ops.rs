//! Non-generic workspace file operations over `&dyn FilesHost` / `&mut dyn FilesHost`:
//! directory listing, file loading, opening files in tabs, sidebar filtering, search, and job execution.

use opencode_code_view::prepared::Prior;
use opencode_kit::{async_task::spawn_async, client::Server, servers::fs};
use rune::Tx;
use rune::time::Instant;

use crate::data::{FsFetch, fetch_live_dir_status, file_tab_key, load_fixture_workspace};
use crate::{
    DirBatch, FilesHost, FilesJob, FilesReply, TreeLoadEvent, TreeRefreshEffect,
    TreeRefreshEvent, code_paths, delimited, html, narrow, path_index, video, watch,
};

/// Executes a [`FilesJob`] off the UI thread against the live [`Server`].
pub async fn execute_job(server: &Server, job: FilesJob) -> FilesReply {
    match job {
        FilesJob::CheckCodePath { session_id, server_base, doc_path, code, directory, target } => {
            let exists = code_paths::execute_check_code_path(server, &directory, &target).await;
            FilesReply::CodePathChecked { session_id, server_base, directory, doc_path, code, exists }
        }
        FilesJob::ResolveCodeLink { session_id, server_base, directory, home, path, code, lines, origin } => {
            let target = code_paths::execute_resolve_code_link(server, &directory, &home, &path).await;
            FilesReply::CodeLinkResolved { session_id, server_base, directory, code, lines, origin, target }
        }
    }
}

/// Applies a completed [`FilesReply`] back onto `host` on the UI thread.
pub fn apply_reply(host: &mut dyn FilesHost, reply: FilesReply, tx: &mut Tx) {
    match reply {
        FilesReply::CodePathChecked { session_id, server_base, directory, doc_path, code, exists } => {
            code_paths::apply_code_path_checked(host, &session_id, &server_base, &directory, &doc_path, code, exists, tx);
        }
        FilesReply::CodeLinkResolved { session_id, server_base, directory, code, lines, origin, target } => {
            code_paths::apply_code_link_resolved(host, &session_id, &server_base, &directory, &code, lines, origin, target, tx);
        }
    }
}

/// Delivers the completed (or failed fallback) [`DirBatch`] on drop so a spawn error or worker
/// unwind never leaves `TreeLoad::Loading` or `TreeRefresh::Running` wedged.
struct DirBatchGuard {
    sender: std::sync::mpsc::Sender<DirBatch>,
    waker: Option<rune::Waker>,
    pending: Option<DirBatch>,
}

impl Drop for DirBatchGuard {
    fn drop(&mut self) {
        if let Some(batch) = self.pending.take()
            && self.sender.send(batch).is_ok()
            && let Some(w) = self.waker.take()
        {
            w();
        }
    }
}

/// Spawns one background task that lists `dirs` in `directory` and delivers a [`DirBatch`].
pub(crate) fn spawn_dir_batch(
    host: &dyn FilesHost,
    server: Server,
    session_id: String,
    directory: String,
    dirs: Vec<String>,
    is_refresh: bool,
    generation: u64,
) {
    let dir_key = Some(path_index::DirKey::live(&server.base, &directory));
    let files = host.files();
    let (sender, waker) = (files.dir_results.0.clone(), files.waker.clone());
    files.pending_dir_batches.set(files.pending_dir_batches.get().saturating_add(1));
    let fallback = dirs.iter().map(|rel| (rel.clone(), None)).collect();
    let pending = Some(DirBatch { session_id, dir_key, generation, is_refresh, missing_location: false, results: fallback });
    let mut guard = DirBatchGuard { sender, waker, pending };
    drop(spawn_async("file-dir-list", async move {
        let mut missing = false;
        if let Some(batch) = guard.pending.as_mut() {
            for (rel, slot) in &mut batch.results {
                match fetch_live_dir_status(&server, &directory, rel).await {
                    FsFetch::Ok(entries) => *slot = Some(entries),
                    FsFetch::MissingLocation => { missing = true; break; }
                    FsFetch::MissingPath | FsFetch::Failed => {}
                }
            }
            batch.missing_location = missing;
        }
        drop(guard);
    }));
}

pub(crate) fn live_dir(host: &dyn FilesHost, sid: &str) -> Option<String> {
    host.session_directory(sid).filter(|d| !d.is_empty()).map(str::to_owned)
}

pub(crate) fn live_server_and_dir(host: &dyn FilesHost, sid: &str) -> Option<(Server, String)> {
    Some((host.live_server()?.clone(), live_dir(host, sid)?))
}

fn bind_live_session_dir(host: &mut dyn FilesHost, sid: &str, server_base: &str, directory: &str) -> bool {
    if server_base.trim_end_matches('/').is_empty() { return false; }
    let key = path_index::DirKey::live(server_base, directory);
    let (bound, had_pdfs) = host.files_untracked().sessions.get(sid).map_or((false, false), |w| {
        (matches!(&w.dir_binding, path_index::DirBinding::Shared(d) if d.borrow().key == key), !w.pdfs.is_empty())
    });
    if !bound {
        let _ = host.files_mut().bind_session_dir(sid, key);
        if had_pdfs && host.files_untracked().sessions.get(sid).is_none_or(|w| w.pdfs.is_empty()) {
            host.forget_pdf_session(sid);
        }
    }
    true
}

fn clear_stale_live_binding(host: &mut dyn FilesHost, sid: &str) {
    let stale = host.live_server().is_some_and(|srv| {
        let dir = live_dir(host, sid);
        host.files_untracked().sessions.get(sid).is_some_and(|w| match dir.as_deref() {
            Some(d) => matches!(w.dir_binding, path_index::DirBinding::Shared(_)) && !w.matches_live_dir(&srv.base, d),
            None => w.bound_to_other_server(&srv.base),
        })
    });
    if stale && host.files_mut().clear_session_binding(sid, true) { host.forget_pdf_session(sid); }
}

/// Whether `ws` matches the active `(server_base, directory)` for cached script-fallback reads.
pub fn script_binding_matches(ws: &crate::SessionFiles, server_base: Option<&str>, directory: Option<&str>) -> bool {
    match server_base {
        Some(base) => !base.trim_end_matches('/').is_empty()
            && directory.is_some_and(|dir| matches!(&ws.dir_binding, path_index::DirBinding::Shared(d) if d.borrow().key.matches_live(base, dir))),
        None => !matches!(&ws.dir_binding, path_index::DirBinding::Shared(d) if d.borrow().key != path_index::DirKey::fixture(directory.unwrap_or(""))),
    }
}

pub(crate) fn spawn_root_load(
    host: &mut dyn FilesHost,
    srv: Server,
    sid: &str,
    directory: String,
    event: TreeLoadEvent,
) -> bool {
    if matches!(event, TreeLoadEvent::RetryNow) { fs::invalidate_dir(&srv.base, &directory, ""); }
    let had_pdfs = host.files_untracked().sessions.get(sid).is_some_and(|w| !w.pdfs.is_empty());
    let batch_gen = path_index::prepare_root_load(host.files_mut(), sid, &srv.base, &directory, event);
    if had_pdfs && host.files_untracked().sessions.get(sid).is_none_or(|w| w.pdfs.is_empty()) {
        host.forget_pdf_session(sid);
    }
    let Some(batch_gen) = batch_gen else { return false };
    spawn_dir_batch(host, srv, sid.to_owned(), directory, vec![String::new()], false, batch_gen);
    true
}

pub(crate) fn step_and_spawn_refresh(
    host: &mut dyn FilesHost,
    srv: Server,
    sid: &str,
    directory: String,
    event: TreeRefreshEvent,
) {
    let (dirs, batch_gen) = {
        let Some(ws) = host.files_mut().sessions.get_mut(sid) else { return };
        if ws.tree_refresh.step(event) != TreeRefreshEffect::Run { return; }
        ws.tree_refresh_gen = ws.tree_refresh_gen.wrapping_add(1).max(1);
        let mut dirs = Vec::with_capacity(1 + ws.expanded_dirs.len());
        dirs.push(String::new());
        dirs.extend(ws.expanded_dirs.iter().cloned());
        (dirs, ws.tree_refresh_gen)
    };
    spawn_dir_batch(host, srv, sid.to_owned(), directory, dirs, true, batch_gen);
}

fn is_doc_loaded(doc: &opencode_code_view::CodeDocState) -> bool {
    !matches!(doc.content(), opencode_code_view::Content::Loading | opencode_code_view::Content::Failed { .. })
}

fn insert_derived_previews(ws: &mut crate::SessionFiles, path: &str, text: &str) {
    if let Some(table) = delimited::Table::parse(path, text) {
        ws.tables.insert(path.to_owned(), table.into());
    }
    if let Some(page) = html::Page::parse(path, text) {
        ws.html.insert(path.to_owned(), page);
    }
}

impl crate::FilesPane {
    pub(crate) fn ensure_placeholder_doc(&mut self, sid: &str, path: &str) {
        let wrap = self.wrap;
        self.sessions.entry(sid.to_owned()).or_default().docs.entry(path.to_owned()).or_insert_with(|| wrap.doc(path, ""));
    }

    pub(crate) fn clear_read_and_set_doc(
        &mut self,
        sid: &str,
        path: &str,
        init: impl FnOnce(&mut opencode_code_view::CodeDocState),
        after: impl FnOnce(&mut crate::SessionFiles, Option<rune::Waker>),
    ) {
        self.reads.clear(sid, path);
        let (wrap, waker) = (self.wrap, self.waker.clone());
        let mut doc = wrap.doc(path, "");
        init(&mut doc);
        let ws = self.sessions.entry(sid.to_owned()).or_default();
        ws.docs.insert(path.to_owned(), doc);
        ws.docs_rev = ws.docs_rev.wrapping_add(1);
        after(ws, waker);
    }
}

pub fn ensure_workspace_files(host: &mut dyn FilesHost, session_id: &str) {
    let Some(srv) = host.live_server().cloned() else {
        if host.files().sessions.get(session_id).is_some_and(|w| w.tree_load.is_ready()) { return; }
        // Only populate from fixture when a real fixture/demo workspace is configured;
        // if the live server simply has not connected yet, remain Idle so we fetch once live.
        let Some(fixture) = host.fixture_root().filter(|v| !v.is_null()) else { return };
        let (files, contents) = load_fixture_workspace(fixture);
        let fixture_dir = host.session_directory(session_id).unwrap_or("").to_owned();
        let pane = host.files_mut();
        let wrap = pane.wrap;
        pane.bind_session_dir(session_id, crate::path_index::DirKey::fixture(&fixture_dir));
        pane.replace_known_files(session_id, files);
        let ws = pane.sessions.entry(session_id.to_owned()).or_default();
        ws.expanded_dirs.insert("src".into());
        ws.expanded_dirs.insert("src/net".into());
        let mut loaded_any = false;
        for (path, text) in contents {
            if let std::collections::hash_map::Entry::Vacant(v) = ws.docs.entry(path) {
                let path = v.key();
                if let Some(table) = delimited::Table::parse(path, &text) {
                    ws.tables.insert(path.to_owned(), table.into());
                }
                html::cache_or_defer_preview(&mut ws.html, &mut ws.evicted_previews, path, &text);
                let doc = wrap.doc(path, &text);
                v.insert(doc);
                loaded_any = true;
            }
        }
        if loaded_any {
            ws.docs_rev = ws.docs_rev.wrapping_add(1);
        }
        ws.tree_load.step(TreeLoadEvent::Loaded);
        ws.rebuild_tree();
        return;
    };
    // A session restored before the server has listed it has no folder yet: an empty
    // one would list the server's own working folder. It's asked again as it shows.
    let Some(directory) = live_dir(host, session_id) else { return };
    let now = Instant::now();
    if host.files().sessions.get(session_id).is_some_and(|w| {
        w.matches_live_dir(&srv.base, &directory) && (w.tree_load.is_ready() || !w.tree_load.can_request_live(now))
    }) {
        return;
    }
    spawn_root_load(host, srv, session_id, directory, TreeLoadEvent::RequestLive(now));
}

/// Immediately retries a root directory listing if it is `Idle`, waiting on retry backoff,
/// `Failed`, or bound to an obsolete `(server, directory)` (e.g. sidecar port move or `/cd`).
pub fn retry_workspace_files(host: &mut dyn FilesHost, session_id: &str) {
    let Some(srv) = host.live_server().cloned() else {
        ensure_workspace_files(host, session_id);
        return;
    };
    let Some(directory) = live_dir(host, session_id) else { return };
    spawn_root_load(host, srv, session_id, directory, TreeLoadEvent::RetryNow);
}

/// Refreshes the workspace root and all currently expanded folders for `session_id` (throttled
/// unless `force` is true), preserving expanded folders and tree selection.
pub fn refresh_workspace_tree(host: &mut dyn FilesHost, session_id: &str, force: bool) {
    let Some((srv, directory)) = live_server_and_dir(host, session_id) else { return };
    let ready = host.files().sessions.get(session_id)
        .is_some_and(|w| w.tree_load.is_ready() && w.matches_live_dir(&srv.base, &directory));
    if !ready {
        if force { retry_workspace_files(host, session_id); } else { ensure_workspace_files(host, session_id); }
        return;
    }
    if force { fs::invalidate_dir(&srv.base, &directory, ""); }
    let now = Instant::now();
    let event = if force { TreeRefreshEvent::Force(now) } else { TreeRefreshEvent::Request(now) };
    step_and_spawn_refresh(host, srv, session_id, directory, event);
}

/// Called when the Files tree becomes visible for `session_id`: retries an unloaded/failed root
/// immediately, or triggers a throttled refresh of root + expanded folders when already ready.
pub fn on_tree_shown(host: &mut dyn FilesHost, session_id: &str) {
    let live = host.live_server().zip(host.session_directory(session_id).filter(|d| !d.is_empty()));
    let ready = host.files().sessions.get(session_id)
        .is_some_and(|w| w.tree_load.is_ready() && live.is_none_or(|(s, d)| w.matches_live_dir(&s.base, d)));
    if ready { refresh_workspace_tree(host, session_id, false); } else { retry_workspace_files(host, session_id); }
}

pub fn toggle_workspace_dir(host: &mut dyn FilesHost, dir_path: &str) {
    if let Some(sid) = host.active_session_id().map(str::to_owned) { toggle_workspace_dir_in(host, &sid, dir_path); }
}

pub fn toggle_workspace_dir_in(host: &mut dyn FilesHost, sid: &str, dir_path: &str) {
    let is_live = host.is_live();
    let need_fetch = {
        let ws = host.files_mut().sessions.entry(sid.to_owned()).or_default();
        let added = !ws.expanded_dirs.remove(dir_path);
        if added { ws.expanded_dirs.insert(dir_path.to_owned()); }
        // `known_files`/`known_dirs` (and `build_workspace_tree` placeholders) are unchanged here.
        if ws.tree_load.is_ready() { ws.set_dir_expanded(dir_path, added); } else { ws.rebuild_tree(); }
        added && is_live && !ws.listed_dirs.contains(dir_path)
    };
    if need_fetch && let Some((srv, directory)) = live_server_and_dir(host, sid) {
        spawn_dir_batch(host, srv, sid.to_owned(), directory, vec![dir_path.to_owned()], false, 0);
    }
}

pub fn ensure_file_loaded(host: &mut dyn FilesHost, session_id: &str, path: &str) {
    ensure_workspace_files(host, session_id);
    clear_stale_live_binding(host, session_id);
    let already = host.files().sessions.get(session_id).is_some_and(|w| {
        script_binding_matches(w, host.live_server().map(|s| s.base.as_str()), host.session_directory(session_id))
            && w.docs.get(path).is_some_and(is_doc_loaded)
    }) && !host.files().reads.stale(session_id, path);
    if already { return; }
    let Some(server) = host.live_server().cloned() else {
        let Some(fixture) = host.fixture_root().filter(|v| !v.is_null()) else { return };
        let (_, contents) = load_fixture_workspace(fixture);
        let close_pdf = {
            let pane = host.files_mut();
            let wrap = pane.wrap;
            // A file outside the folder, and a skill's virtual file, is no row of the tree.
            if !crate::data::is_outside(path) {
                pane.insert_known_file(session_id, path.to_owned());
            }
            let ws = pane.sessions.entry(session_id.to_owned()).or_default();
            let mut doc = wrap.doc(path, "");
            let close_pdf = ws.invalidate_document(path);
            if let Some(txt) = contents.get(path) {
                doc.set_text(txt);
                insert_derived_previews(ws, path, txt);
            } else {
                doc.set_missing();
            }
            ws.docs.insert(path.to_owned(), doc);
            ws.docs_rev = ws.docs_rev.wrapping_add(1);
            ws.rebuild_tree();
            close_pdf
        };
        if close_pdf { host.close_pdf_preview(session_id, path); }
        return;
    };

    // No folder yet (a session restored before the server listed it): a relative file shows
    // loading and reads once the folder is known (`OpenDocument` asks again).
    if server.base.trim_end_matches('/').is_empty() { return; }
    let Some(directory) = crate::data::read_directory(host, session_id, path) else {
        host.files_mut().ensure_placeholder_doc(session_id, path);
        return;
    };
    bind_live_session_dir(host, session_id, &server.base, &directory);

    // A video or audio file streams into its player where it lies: nothing is read first. One
    // that can't play is read as any other file, and shows as the binary file it is. When a stale
    // reload arrives (e.g. a file changed while its session was off-screen), discard any prior
    // failed player or auth failure so a repaired/completed clip retries cleanly.
    let audio = video::is_audio(path);
    if video::is_video(path) || audio {
        let ticket_expired = host.files().sessions.get(session_id)
            .and_then(|w| w.videos.get(path))
            .is_some_and(video::FileVideo::ticket_expired);
        if host.files().reads.stale(session_id, path) || ticket_expired {
            let pane = host.files_mut();
            pane.forget_video_auth(session_id, path);
            if let Some(ws) = pane.sessions.get_mut(session_id) { ws.videos.remove(path); }
        }
        let failed = host.files().sessions.get(session_id)
            .and_then(|w| w.videos.get(path))
            .is_some_and(video::FileVideo::failed)
            || host.files().video_auth_failed(session_id, path);
        if !failed {
            // `session_physical_directory` resolves aliased workspaces via `pinned_local_root`, which
            // enforces the browser HTML preview scope (`is_safe_workspace_root`, official
            // `packages/gui-plugins/src/browser/disk/preview-scope.ts`) and returns `None` for broad
            // physical folders such as `$HOME` or `$HOME/Downloads`. Official streams videos in any
            // workspace directory (`packages/app/src/workspaces/files/model.tsx`), so fall back to
            // `directory` (matching `boot.rs`'s markdown image fetch); `video::source` still enforces
            // strict `browser_policy::verify_within_root` (`O_NOFOLLOW`/non-reparse, local fixed
            // drive) for relative paths and verifies absolute files directly. Symlink/junction,
            // UNC/autofs and missing paths remain rejected.
            let video_dir = if server.is_local() {
                host.session_physical_directory(session_id).unwrap_or_else(|| directory.clone())
            } else {
                directory.clone()
            };
            if let Some(source) = video::source(Some(&server), &video_dir, path) {
                host.files_mut().clear_read_and_set_doc(session_id, path, |d| d.set_binary(0), |ws, waker| {
                    ws.videos.insert(path.to_owned(), video::FileVideo::new(&source, audio, waker));
                });
                return;
            }
            // On a native local server, `source() == None` means confinement refused a symlink/junction
            // or missing file: never fall back to `/api/fs/read/...`. Remove any stale player and
            // insert a terminal Missing doc so OpenDocument stops re-requesting on every render.
            // On wasm32, `video::source` returns `None` for any authenticated server (local or remote),
            // which intentionally falls through to `read_file` below.
            #[cfg(not(target_arch = "wasm32"))]
            if server.is_local() && !crate::data::is_machine_file(path) {
                host.files_mut().clear_read_and_set_doc(session_id, path, |d| d.set_missing(), |ws, _| {
                    ws.videos.remove(path);
                });
                return;
            }
            // Password-protected remote server: never put `auth_token` in a URL; download via
            // `Authorization` header off the UI thread on native (on wasm32 fall through to `read_file`).
            #[cfg(not(target_arch = "wasm32"))]
            if server.has_auth() {
                let pane = host.files_mut();
                pane.reads.clear(session_id, path);
                let waker = pane.waker.clone();
                if pane.auth_videos.start(&server, &video_dir, session_id, path, waker) {
                    pane.ensure_placeholder_doc(session_id, path);
                    return;
                }
            }
        }
    }

    // A stale file keeps its text while it reads again; a failed one shows loading.
    {
        let pane = host.files_mut();
        let wrap = pane.wrap;
        let ws = pane.sessions.entry(session_id.to_owned()).or_default();
        ws.evicted_docs.remove(path);
        match ws.docs.get_mut(path) {
            Some(doc) if is_doc_loaded(doc) => {}
            Some(doc) => *doc = wrap.doc(path, ""),
            None => {
                ws.docs.insert(path.to_owned(), wrap.doc(path, ""));
            }
        }
    }
    read_file(host, session_id, path, false);
}

/// Reads `path` for an expanded patchless script file row and records it in `script_loaded`
/// only when no document already exists in `ws.docs` (never adopting plugin-owned
/// `Workspace.OpenDocument` handles or viewer tabs) so budgets and sweeps can evict it once
/// unpinned.
pub fn read_script_file(host: &mut dyn FilesHost, sid: &str, path: &str, force: bool) {
    let Some(base) = host.live_server().map(|s| s.base.clone()) else { return };
    let Some(directory) = crate::data::read_directory(host, sid, path) else { return };
    if !bind_live_session_dir(host, sid, &base, &directory) { return; }
    {
        let pane = host.files_mut();
        let ws = pane.sessions.entry(sid.to_owned()).or_default();
        if !ws.docs.contains_key(path)
            && !ws.tab_opened.contains(path)
            && !ws.evicted_docs.contains(path)
        {
            ws.script_loaded.insert(path.to_owned());
        }
        pane.pin_script_doc(sid, path);
    }
    read_file(host, sid, path, force);
}

/// Reads `path` for `sid` unless a read runs already (`content`); `force` reads even when it
/// has loaded (it changed on disk, or while the server was away). Live servers only.
pub fn read_file(host: &mut dyn FilesHost, sid: &str, path: &str, force: bool) {
    let Some(base) = host.live_server().map(|s| s.base.clone()) else { return };
    let Some(directory) = crate::data::read_directory(host, sid, path) else { return };
    if !bind_live_session_dir(host, sid, &base, &directory) { return; }
    #[cfg(target_arch = "wasm32")]
    if force && host.files().sessions.get(sid).is_none_or(|w| !w.is_forced_source(path)) { html::retry_if_failed(path); }
    let loaded = host.files().sessions.get(sid).and_then(|w| w.docs.get(path)).is_some_and(is_doc_loaded);
    if let Some(attempt) = host.files_mut().reads.ask(sid, path, force, loaded) {
        start_read(host, sid, path, attempt);
    }
}

pub fn start_read(host: &mut dyn FilesHost, sid: &str, path: &str, attempt: u64) {
    let Some(server) = host.live_server().cloned() else { return };
    let Some(directory) = crate::data::read_directory(host, sid, path) else {
        let pane = host.files_mut();
        pane.reads.abandon(sid, path);
        let ws = pane.sessions.entry(sid.to_owned()).or_default();
        ws.docs_rev = ws.docs_rev.wrapping_add(1);
        return;
    };
    let (find, prior, need_image_cache) = {
        let ws = host.files().sessions.get(sid);
        let doc = ws.and_then(|w| w.docs.get(path));
        let find = doc.and_then(|d| d.find_query());
        let mut prior = doc.map_or_else(|| Prior::initial(path), |d| d.prior());
        if let Some(&(start, end)) = ws.and_then(|w| w.pending_jump.get(path)) {
            let lo = start.saturating_sub(opencode_code_view::CHUNK_LINES / 2).max(1);
            let hi = end.max(start).saturating_add(opencode_code_view::CHUNK_LINES);
            prior.mounted = (lo, hi);
        }
        let forced_source = ws.is_some_and(|w| w.is_forced_source(path));
        let need_cache = crate::image::is_image(path) || (crate::image::is_svg(path) && !forced_source);
        (find, prior, need_cache)
    };
    let Some(local_pdf) = crate::pdf::prepare_pdf_read(host, &server, sid, &directory, path) else { return };
    let pane = host.files_mut();
    let ws = pane.sessions.entry(sid.to_owned()).or_default();
    ws.docs_rev = ws.docs_rev.wrapping_add(1);
    let image_cache = need_image_cache.then(|| pane.image_cache());
    pane.reads
        .start(&server, &directory, sid, path, attempt, find, prior, image_cache, local_pdf);
    if pane.reads.running(sid, path) {
        pane.read_servers.insert(attempt, server.base);
    }
}

/// Opens workspace-relative `path` (local or remote) as an isolated `oc-preview://` tab.
/// Only an explicit action (the viewer's Open in browser button/menu or a browser tool) should
/// call this; opening a file from the tree, launcher, switcher, or a document link previews local
/// HTML inline in the Files viewer instead of replacing the panel with the browser pane.
pub fn open_html_in_browser(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) {
    host.open_workspace_preview(sid, path, tx);
}

/// Where a file was opened from, which decides whether the tree beside it stays shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenOrigin {
    /// The Files sidebar or Open file launcher: its tree, or what its filter finds.
    Sidebar,
    /// Directly from the session timeline: a reply link, inline code path, or tool row.
    Timeline,
    /// Anywhere else: quick open, a link inside an open file, another panel, or `Workspace.OpenFile`.
    #[default]
    Elsewhere,
}

/// Opens `path` picked in the Files sidebar (its tree or its filter's results).
pub fn open_workspace_file_or_page(host: &mut dyn FilesHost, path: &str, preview: bool, tx: &mut Tx) {
    if let Some(sid) = host.active_session_id().map(str::to_owned) { open_workspace_file_or_page_in(host, &sid, path, preview, tx); }
}

/// Opens `path` picked in `sid`'s workspace tree inline in the Files viewer.
pub fn open_workspace_file_or_page_in(host: &mut dyn FilesHost, sid: &str, path: &str, preview: bool, tx: &mut Tx) {
    open_workspace_file_from(host, sid, path, preview, None, true, OpenOrigin::Sidebar, tx);
}

pub fn open_workspace_file(host: &mut dyn FilesHost, path: &str, preview: bool, line: Option<u32>, tx: &mut Tx) {
    open_workspace_file_at(host, path, preview, line.map(|n| (n, n)), tx);
}

/// Opens `path` with lines `start..=end` selected and scrolled into view.
pub fn open_workspace_file_at(host: &mut dyn FilesHost, path: &str, preview: bool, lines: Option<(u32, u32)>, tx: &mut Tx) {
    let Some(sid) = host.active_session_id().map(str::to_owned) else { return };
    open_workspace_file_for_session(host, &sid, path, preview, lines, true, tx);
}

pub fn open_workspace_file_for_session(
    host: &mut dyn FilesHost, sid: &str, path: &str, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool, tx: &mut Tx,
) {
    open_workspace_file_from(host, sid, path, preview, lines, steal_focus, OpenOrigin::Elsewhere, tx);
}

#[allow(clippy::too_many_arguments)]
pub fn open_workspace_file_from(
    host: &mut dyn FilesHost, sid: &str, path: &str, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool, origin: OpenOrigin, tx: &mut Tx,
) {
    // Local HTML opens the Files viewer's inert inline preview, not a browser pane tab. The
    // viewer keeps an explicit Open in browser action for a live page.
    open_workspace_file_in_viewer(host, sid, path, preview, lines, steal_focus, false, origin, tx);
}

/// Opens `path` directly in the Files viewer (preserving Markdown/image/SVG/HTML/video/CSV/Office
/// previews, without bouncing to an isolated browser `oc-preview://` tab).
pub fn open_workspace_file_viewer(
    host: &mut dyn FilesHost, sid: &str, path: &str, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool, tx: &mut Tx,
) {
    open_workspace_file_in_viewer(host, sid, path, preview, lines, steal_focus, false, OpenOrigin::Elsewhere, tx);
}

/// Prepares `path` in `sid` for a fresh agent preview open, mirroring `watch::reload` for videos
/// and `file/renderer.tsx:666` (`files.sync(..., { force: true })`) for other files.
/// Returns `true` when the caller should follow up with `read_file(host, sid, path, true)`
/// after opening the tab (never `true` for videos or placeholder `Loading` docs with no read
/// running yet).
pub fn prepare_preview_reload(host: &mut dyn FilesHost, sid: &str, path: &str) -> bool {
    if video::is_video(path) || video::is_audio(path) {
        let pane = host.files_mut();
        pane.reads.clear(sid, path);
        pane.forget_video_auth(sid, path);
        if let Some(ws) = pane.sessions.get_mut(sid) {
            ws.videos.remove(path);
            ws.docs.remove(path);
        }
        return false;
    }
    let (result, close_pdf) = {
        let pane = host.files_mut();
        let running = pane.reads.running(sid, path);
        let Some(ws) = pane.sessions.get_mut(sid) else { return running };
        // Do not include `evicted_docs`: `ensure_file_loaded` already kicks off read attempt #1
        // when `ws.docs` lacks `path`, so returning `true` here would force a duplicate download.
        let has_content = ws.docs.get(path).is_some_and(|d| d.content().has_content())
            || ws.evicted_images.contains_key(path);
        let close_pdf = ws.docs.get(path)
            .is_some_and(|d| d.content().is_missing() || d.content().is_failed())
            && ws.invalidate_document(path);
        (has_content || running, close_pdf)
    };
    if close_pdf { host.close_pdf_preview(sid, path); }
    result
}

/// Opens `path` directly in the Files code viewer in forced source mode (never bouncing back to
/// the browser preview pane). Used by the browser preview menu's `"Show the file's code"` action.
pub fn open_workspace_file_source(
    host: &mut dyn FilesHost, sid: &str, path: &str, preview: bool, lines: Option<(u32, u32)>, steal_focus: bool, tx: &mut Tx,
) {
    open_workspace_file_in_viewer(host, sid, path, preview, lines, steal_focus, true, OpenOrigin::Elsewhere, tx);
}

#[allow(clippy::too_many_arguments)]
fn open_workspace_file_in_viewer(
    host: &mut dyn FilesHost,
    sid: &str,
    path: &str,
    preview: bool,
    lines: Option<(u32, u32)>,
    steal_focus: bool,
    force_source: bool,
    origin: OpenOrigin,
    tx: &mut Tx,
) {
    // Snapshot existing concrete `file:` tabs (including restored-on-launch preview tabs) before
    // `open_side_tab` can overwrite the preview slot, so `prune_closed_tabs` only reclaims files
    // opened as `file:` tabs and never evicts third-party `Workspace.OpenDocument` handles.
    clear_stale_live_binding(host, sid);
    if let Some(base) = host.live_server().map(|s| s.base.clone()) && let Some(dir) = crate::data::read_directory(host, sid, path) {
        bind_live_session_dir(host, sid, &base, &dir);
    }
    let prior_tabs = open_file_tab_paths(host, sid);
    {
        let ws = host.files_mut().sessions.entry(sid.to_owned()).or_default();
        ws.tab_opened.extend(prior_tabs);
        ws.tab_opened.insert(path.to_owned());
        ws.script_loaded.remove(path);
        // Apply forced source mode *before* `ensure_file_loaded` so `start_read` sees
        // `is_forced_source()` and skips eager 2x SVG rasterization.
        if force_source {
            ws.close_preview(path);
            ws.md.entry(path.to_owned()).or_default().mode.step(crate::markdown::PreviewModeEvent::ShowSource);
        }
        // Record `pending_jump` *before* `ensure_file_loaded` so `start_read` seeds
        // `Prior::mounted` around the jump target and prewarms its highlight chunks on Frame 1.
        if let Some((start, end)) = lines
            && ws.docs.get(path).is_none_or(|d| d.content().is_loading())
        {
            ws.pending_jump.insert(path.to_owned(), (start, end));
        }
    }
    if host.files().sessions.get(sid).is_some_and(|w| w.tree_load.is_failed()) {
        retry_workspace_files(host, sid);
    }
    ensure_file_loaded(host, sid, path);
    watch::watch(host, sid, path);
    // Absolute paths and virtual files have no row in the session's tree.
    let outside = crate::data::is_outside(path);
    let ws = host.files_mut().sessions.entry(sid.to_owned()).or_default();
    #[cfg(target_arch = "wasm32")]
    if !force_source { html::on_open_preview(ws, path); }
    ws.narrow = ws.narrow.step(narrow::NarrowFilesEvent::Opened);
    ws.push_recent(path);
    // Ensure parent folders in the tree are expanded so the active file highlights in context.
    let parts: Vec<&str> = if outside { Vec::new() } else { path.split('/').collect() };
    for i in 0..parts.len().saturating_sub(1) {
        ws.expanded_dirs.insert(parts[..=i].join("/"));
    }
    ws.rebuild_tree();
    ws.tree.select(path);
    if !outside {
        crate::view::sync_tree_reveal("files-tree", sid, path, origin != OpenOrigin::Sidebar, ws.tree.contains(path), tx);
    }

    if let Some((start, end)) = lines {
        if let Some(doc) = ws.docs.get_mut(path)
            && !doc.content().is_loading()
        {
            ws.pending_jump.remove(path);
            let scroll_key = format!("file-code-{sid}-{path}-scroll");
            doc.scroll_to_lines(&scroll_key, start, end, tx);
        } else {
            ws.pending_jump.insert(path.to_owned(), (start, end));
        }
    }
    // Last, after `scroll_to_lines`'s `tx.instant()`: a side region this opens flies on
    // `SIDE_SPRING` (`show_pane_tab`). Removes the transient `file:open` tab once a concrete
    // file is picked (`file/renderer.tsx:128`).
    host.file_tab_opening(sid, origin);
    host.open_side_tab(sid, &file_tab_key(path), preview, steal_focus, true, tx);
    // Preview-tab replacement in `features/panels` overwrites the slot without firing
    // `on_side_tab_closing`, so drop displaced file buffers and server watches immediately.
    prune_closed_tabs(host, sid, Some(path));
}

/// Drops cached documents, decoded images, videos, derived HTML/table projections, and server
/// watches for `tab_opened` files in `sid` that are no longer present in its open side-panel strip
/// (for example when single-clicking through files replaces the transient preview tab). Never
/// removes documents opened solely by plugins via `Workspace.OpenDocument`, and skips fixture mode
/// and parked-server sessions.
fn open_file_tab_paths(host: &dyn FilesHost, sid: &str) -> Vec<String> {
    host.session_open_file_tabs(sid).0.iter().filter_map(|id| crate::data::file_tab_path(id)).collect()
}

pub(crate) fn prune_closed_tabs(host: &mut dyn FilesHost, sid: &str, keep_path: Option<&str>) {
    if !host.is_live() || host.session_directory(sid).is_none()
        || host.files().sessions.get(sid).is_none_or(|ws| ws.tab_opened.is_empty())
    {
        return;
    }
    let open_paths: rustc_hash::FxHashSet<String> = open_file_tab_paths(host, sid).into_iter().collect();
    let stale: Vec<String> = {
        let Some(ws) = host.files().sessions.get(sid) else { return };
        ws.tab_opened
            .iter()
            .filter(|p| {
                keep_path != Some(p.as_str())
                    && !open_paths.contains(p.as_str())
                    && !ws.link_opens.contains_key(p.as_str())
            })
            .cloned()
            .collect()
    };
    if stale.is_empty() {
        return;
    }
    {
        let pane = host.files_mut();
        for path in &stale {
            pane.reads.clear(sid, path);
            pane.forget_video_auth(sid, path);
            pane.mounted_image_pins.retain(|(s, p)| !(s == sid && p == path));
            pane.mounted_script_pins.borrow_mut().retain(|(s, p)| !(s == sid && p == path));
        }
        if let Some(ws) = pane.sessions.get_mut(sid) {
            for path in &stale {
                ws.close_file(path);
            }
        }
        pane.maybe_drop_image_cache();
    }
    for path in &stale {
        host.close_pdf_preview(sid, path);
        watch::unwatch(host, sid, path);
    }
}

pub(crate) fn filtered_sidebar_files_cached(host: &dyn FilesHost, session_id: &str) -> Option<std::rc::Rc<[String]>> {
    let files = host.files();
    files.sessions.get(session_id).map(|ws| ws.filtered_files_cached(&files.filter.text))
}

pub fn filtered_sidebar_files(host: &dyn FilesHost, session_id: &str) -> Vec<String> {
    filtered_sidebar_files_cached(host, session_id).map_or_else(Vec::new, |list| list.to_vec())
}

/// The files of `session_id`'s workspace whose path holds `query`, best first: the server's
/// finds, then the files the tree has listed.
pub fn filtered_files(host: &dyn FilesHost, session_id: &str, query: &str) -> Vec<String> {
    host.files().sessions.get(session_id).map_or_else(Vec::new, |ws| ws.filtered_files_cached(query).to_vec())
}

pub fn submit_files_filter(host: &mut dyn FilesHost, tx: &mut Tx) {
    let Some(sid) = host.active_session_id().map(str::to_owned) else { return };
    let pick = {
        let files = host.files();
        let Some(ws) = files.sessions.get(&sid) else { return };
        let filtered = ws.filtered_files_cached(&files.filter.text);
        ws.highlighted_filter_path
            .as_deref()
            .filter(|&p| filtered.iter().any(|f| f.as_str() == p))
            .map(str::to_owned)
            .or_else(|| filtered.first().cloned())
    };
    if let Some(path) = pick {
        host.files_mut().filter.focused = false;
        open_workspace_file_or_page(host, &path, false, tx);
    }
}

pub fn request_sidebar_file_search(host: &mut dyn FilesHost) {
    let Some(sid) = host.active_session_id().map(str::to_owned) else { return };
    let q = host.files().filter.text.clone();
    request_file_search(host, &sid, &q);
}

/// Asks the server for `session_id`'s files that match `query`, once per query.
pub fn request_file_search(host: &mut dyn FilesHost, session_id: &str, query: &str) {
    crate::data::request_file_search(host, session_id, query, false);
}

/// Route-driven active-session file search used by the workspace tree view: defers while route
/// side effects are armed and cancels stale route-driven fetches for other sessions.
pub fn request_tree_file_search(host: &mut dyn FilesHost, session_id: &str, query: &str) {
    crate::data::request_file_search(host, session_id, query, true);
}
