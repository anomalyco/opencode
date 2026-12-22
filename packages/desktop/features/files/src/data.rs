//! Workspace file paths, tab IDs (`file://<path>`), fuzzy ranking, and server/fixture loaders.

use std::collections::{BTreeSet, HashMap};

use opencode_kit::async_task::AsyncLatest;
use opencode_kit::client::Server;
use opencode_search::query::{encode_fs_path, percent_encode};
use rune_kit::{FileNode, FileTree, TreeModel};
use serde_json::Value;

#[allow(unused_imports)]
pub use opencode_search::file_rank::{
    OPEN_TAB_ID, OPEN_TAB_KEY, document_path, file_tab_id, file_tab_key, file_tab_path, normalize_path,
    parse_path_and_line,
};

std::thread_local! {
    /// Per-`FilesPane` (`Weak<Cell<[f32; 2]>>` of `pane.stage_size`) tracked version at which
    /// `any_paths_building()` is false, zero sessions own videos or `Decode::Decoding` images,
    /// and zero sessions have active `tree_load` / `tree_refresh` work. Keying on `Weak` prevents
    /// pointer-reuse ABA across windows, and caching strictly the zero-video / zero-decoding /
    /// zero-tree-work case guarantees zero stale skips on interior-mutable video/image updates.
    static CLEAN_SESSION_WORK: std::cell::RefCell<Vec<(std::rc::Weak<std::cell::Cell<[f32; 2]>>, u64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn clean_session_work_hit(pane_key: &std::rc::Rc<std::cell::Cell<[f32; 2]>>, files_ver: u64) -> bool {
    if files_ver == 0 {
        return false;
    }
    let ptr = std::rc::Rc::as_ptr(pane_key);
    CLEAN_SESSION_WORK.with_borrow(|entries| {
        entries.iter().any(|(w, v)| *v == files_ver && std::ptr::eq(w.as_ptr(), ptr))
    })
}

fn mark_clean_session_work(pane_key: &std::rc::Rc<std::cell::Cell<[f32; 2]>>, files_ver: u64) {
    if files_ver == 0 {
        return;
    }
    let ptr = std::rc::Rc::as_ptr(pane_key);
    CLEAN_SESSION_WORK.with_borrow_mut(|entries| {
        entries.retain(|(w, _)| w.strong_count() > 0);
        if let Some((_, v)) = entries.iter_mut().find(|(w, _)| std::ptr::eq(w.as_ptr(), ptr)) {
            *v = files_ver;
        } else {
            entries.push((std::rc::Rc::downgrade(pane_key), files_ver));
        }
        if entries.capacity() > 16 && entries.len() <= 4 {
            entries.shrink_to(4);
        }
    });
}

/// Active per-session debounced file search backed by [`rune::Latest`] (100 ms debounce, shared
/// 4-worker concurrency cap, and pre-execution cancellation) plus an atomic flag to skip starting
/// `fetch_live_find` if superseded or forgotten just after dequeuing.
pub(crate) struct FindFetch {
    pub(crate) server_base: String,
    pub(crate) fetch: AsyncLatest<crate::FindBatch>,
    pub(crate) active: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(crate) route_driven: bool,
}

impl FindFetch {
    pub(crate) fn cancel(&self) {
        self.active.store(false, std::sync::atomic::Ordering::Release);
        self.fetch.cancel();
    }
}

/// Runs `fetch_live_find` under `catch_unwind` (skipping the request if cancelled) and returns an
/// empty [`crate::FindBatch`] on unwind so `Latest` still settles and wakes `poll_files`.
async fn run_live_find(
    srv: Server,
    directory: String,
    session_id: String,
    seq: u64,
    query: String,
    active: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> crate::FindBatch {
    let dir_key = crate::path_index::DirKey::live(&srv.base, &directory);
    let found = if active.load(std::sync::atomic::Ordering::Acquire) {
        let mut fut = std::pin::pin!(fetch_live_find(&srv, &directory, &query, 100));
        std::future::poll_fn(|cx| {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| std::future::Future::poll(fut.as_mut(), cx))) {
                Ok(poll) => poll,
                Err(_) => std::task::Poll::Ready(Vec::new()),
            }
        })
        .await
    } else {
        Vec::new()
    };
    crate::FindBatch { dir_key, session_id, seq, query, found }
}

fn reset_cancelled_searches(pane: &mut crate::FilesPane, removed: Vec<String>) -> bool {
    let mut reset = false;
    for sid in removed {
        if let Some(ws) = pane.sessions.get_mut(&sid) {
            pane.find_seq = pane.find_seq.wrapping_add(1).max(1);
            ws.search_seq = pane.find_seq;
            if matches!(ws.search, crate::Search::Searching { .. }) {
                ws.search = crate::Search::Idle;
                reset = true;
            }
        }
    }
    reset
}

/// Asks the server for `session_id`'s files that match `query`, once per query.
/// Route-driven calls require the checked-out active session, cancel stale route-driven fetches
/// for other sessions, and coalesce into `FilesPane::deferred_search` while side effects are armed.
pub(crate) fn request_file_search(host: &mut dyn crate::FilesHost, session_id: &str, query: &str, route_driven: bool) {
    let q = query.trim();
    if q.is_empty() || (route_driven && host.checked_out_active_session_id() != Some(session_id)) {
        if host.files_untracked().deferred_search_query(session_id).is_some() { host.files_mut().deferred_search = None; }
        return;
    }
    let Some((srv, directory)) = crate::ops::live_server_and_dir(host, session_id) else { return };
    let server_base = crate::watch::normalize_server_base(&srv.base).to_owned();
    if server_base.is_empty() { return; }
    let deferred = route_driven && host.is_route_side_effects_armed();
    let (has_other, clear_def, already_deferred, already_asked, promote_explicit) = {
        let f = host.files_untracked();
        let cur_def = f.deferred_search.as_ref().map(|(s, _)| s == session_id);
        (
            route_driven && f.find_fetches.iter().any(|(other, e)| other != session_id && e.route_driven),
            if route_driven { cur_def.is_some() } else { cur_def == Some(true) },
            f.has_deferred_search(session_id, q),
            f.sessions.get(session_id).is_some_and(|ws| ws.search.asked() == Some(q)),
            !route_driven && f.find_fetches.get(session_id).is_some_and(|e| e.route_driven),
        )
    };
    if !has_other && !promote_explicit && ((already_asked && !clear_def) || (deferred && already_deferred && !already_asked)) { return; }
    let pane = host.files_mut();
    if has_other {
        let mut removed = Vec::new();
        pane.find_fetches.retain(|other, e| if other != session_id && e.route_driven { e.cancel(); removed.push(other.clone()); false } else { true });
        crate::shrink_if_empty(&mut pane.find_fetches);
        reset_cancelled_searches(pane, removed);
    }
    if deferred {
        if already_asked { pane.deferred_search = None; } else if !already_deferred { pane.deferred_search = Some((session_id.to_owned(), q.to_owned())); }
        return;
    }
    if route_driven { pane.deferred_search = None; } else { pane.clear_deferred_search(session_id); }
    if promote_explicit && let Some(e) = pane.find_fetches.get_mut(session_id) { e.route_driven = false; }
    let (sid, q) = (session_id.to_owned(), q.to_owned());
    let seq = {
        let ws = pane.sessions.entry(sid.clone()).or_default();
        if !ws.ask_search(&q) { return; }
        pane.find_seq = pane.find_seq.wrapping_add(1).max(1);
        ws.search_seq = pane.find_seq;
        pane.find_seq
    };
    submit_file_search(pane, sid, server_base, (srv, directory), seq, q, route_driven);
}

/// Submits (or supersedes) `sid`'s per-session [`rune::Latest`] file search with a 100 ms debounce.
fn submit_file_search(
    pane: &mut crate::FilesPane,
    sid: String,
    server_base: String,
    (srv, directory): (Server, String),
    seq: u64,
    query: String,
    route_driven: bool,
) {
    let active = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let waker = pane.waker.as_ref();
    let entry = match pane.find_fetches.entry(sid.clone()) {
        std::collections::hash_map::Entry::Occupied(o) => {
            let entry = o.into_mut();
            entry.active.store(false, std::sync::atomic::Ordering::Release);
            entry.active = std::sync::Arc::clone(&active);
            entry.server_base = server_base;
            entry.route_driven = route_driven;
            entry
        }
        std::collections::hash_map::Entry::Vacant(v) => v.insert(FindFetch {
            server_base,
            fetch: waker.cloned().map_or_else(AsyncLatest::default, AsyncLatest::new).debounce(std::time::Duration::from_millis(100)),
            active: std::sync::Arc::clone(&active),
            route_driven,
        }),
    };
    entry.fetch.request((srv, directory, sid, seq, query, active), |(srv, dir, sid, seq, q, active)| {
        run_live_find(srv, dir, sid, seq, q, active)
    });
}

fn find_root_matches(host: &dyn crate::FilesHost, sid: &str, dir_key: &crate::path_index::DirKey) -> bool {
    host.session_live_dir_key(sid)
        .is_some_and(|(base, dir)| !base.is_empty() && !dir.is_empty() && dir_key.matches_live(&base, &dir))
}

/// Drains settled per-session file searches and cancels/prunes entries whose session disappeared,
/// left [`crate::Search::Searching`], or settled without a reply, without calling `files_mut` while
/// all remain pending.
pub(crate) fn poll_file_searches(host: &mut dyn crate::FilesHost) -> bool {
    let (mut landed, mut prune) = (Vec::new(), Vec::new());
    {
        let active = host.checked_out_active_session_id();
        let files = host.files();
        for (sid, entry) in &files.find_fetches {
            let searching = (!entry.route_driven || active == Some(sid.as_str()))
                && files
                    .sessions
                    .get(sid)
                    .is_some_and(|ws| matches!(ws.search, crate::Search::Searching { .. }));
            if !searching {
                entry.cancel();
                prune.push(sid.clone());
            } else if let Some(batch) = entry.fetch.take() {
                prune.push(sid.clone());
                if batch.session_id == *sid { landed.push(batch); }
            } else if !entry.fetch.is_busy() {
                entry.cancel();
                prune.push(sid.clone());
            }
        }
    }
    if prune.is_empty() { return false; }
    {
        let pane = host.files_mut();
        for sid in &prune {
            if let Some(removed) = pane.find_fetches.remove(sid) { removed.cancel(); }
        }
        crate::shrink_if_empty(&mut pane.find_fetches);
    }
    let mut changed = false;
    for batch in landed {
        let awaiting = host.files().sessions.get(&batch.session_id).is_some_and(|ws| {
            ws.search_seq == batch.seq
                && matches!(&ws.search, crate::Search::Searching { query, .. } if query == &batch.query)
        });
        if !awaiting { continue; }
        let same_root = find_root_matches(host, &batch.session_id, &batch.dir_key);
        if let Some(ws) = host.files_mut().sessions.get_mut(&batch.session_id) {
            changed |= if same_root {
                ws.search.answered(&batch.query, batch.found)
            } else {
                ws.search = crate::Search::Idle;
                true
            };
        }
    }
    let stuck: Vec<String> = {
        let sessions = &host.files().sessions;
        prune
            .into_iter()
            .filter(|sid| sessions.get(sid).is_some_and(|ws| matches!(ws.search, crate::Search::Searching { .. })))
            .collect()
    };
    if !stuck.is_empty() {
        changed |= reset_cancelled_searches(host.files_mut(), stuck);
    }
    changed
}

impl crate::FilesPane {
    fn deferred_matches_server(&self, base: &str) -> bool {
        self.deferred_search.as_ref().is_some_and(|(sid, _)| self.sessions.get(sid).is_none_or(|ws| !ws.bound_to_other_server(base)))
    }

    /// True when any active or deferred file search targets `server_base` (read-only for untracked checks).
    pub fn has_pending_searches_for(&self, server_base: &str) -> bool {
        let base = crate::watch::normalize_server_base(server_base);
        !base.is_empty() && (self.deferred_matches_server(base) || self.find_fetches.values().any(|f| f.server_base == base))
    }

    /// Cancels and drops outstanding per-session file searches targeting `server_base`, bumps their
    /// sequence counters, and resets matching `Search::Searching` sessions to `Search::Idle` so a
    /// removed or replaced connection at the same base URL cannot accept an obsolete reply.
    pub fn forget_server_searches(&mut self, server_base: &str) {
        let base = crate::watch::normalize_server_base(server_base);
        if base.is_empty() { return; }
        if self.deferred_matches_server(base) { self.deferred_search = None; }
        if self.find_fetches.is_empty() { return; }
        let mut removed = Vec::new();
        self.find_fetches.retain(|sid, entry| {
            if entry.server_base == base {
                entry.cancel();
                removed.push(sid.clone());
                false
            } else {
                true
            }
        });
        if removed.is_empty() { return; }
        crate::shrink_if_empty(&mut self.find_fetches);
        reset_cancelled_searches(self, removed);
    }

    /// O(1) check of non-session fields that can become active without bumping `Tracked<FilesPane>`.
    #[inline]
    fn has_direct_pending_work(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        let loading_auth_video = self.auth_videos.has_loading();
        #[cfg(target_arch = "wasm32")]
        let loading_auth_video = false;
        loading_auth_video
            || self.fullscreen_video_needs_reconcile()
            || self.pending_dir_batches.get() > 0
            || self.downloads.has_pending()
            || self.reads.has_active()
            || !self.find_fetches.is_empty()
            || self.deferred_search.is_some()
            || self.shown != self.shown_watched
            || !self.pending_mounted_images.borrow().is_empty()
            || !self.pending_script_reads.borrow().is_empty()
            || crate::markdown::has_pending_fence_syntax()
    }

    /// True when any file-pane worker, decode, tree load/refresh, watch transition, or video
    /// surface has pending work that must poll on `PollMode::Quiet` ticks instead of deferring.
    pub fn has_pending_work(&self) -> bool {
        self.has_pending_work_versioned(0)
    }

    /// Versioned O(1) variant of [`Self::has_pending_work`]: skips scanning `shared_dirs` and
    /// `sessions` once `files_ver` is certified clean (zero videos, zero decoding images, zero
    /// building path indexes, and zero active tree loads/refreshes).
    pub fn has_pending_work_versioned(&self, files_ver: u64) -> bool {
        if self.has_direct_pending_work() {
            return true;
        }
        if self.sessions.is_empty() && self.shared_dirs.is_empty() {
            return false;
        }
        if clean_session_work_hit(&self.stage_size, files_ver) {
            return false;
        }
        if self.any_paths_building() {
            return true;
        }
        let mut any_work = false;
        let mut certifiable_clean = true;
        let mut now: Option<rune::time::Instant> = None;
        for ws in self.sessions.values() {
            if !ws.videos.is_empty() {
                certifiable_clean = false;
                if ws.videos.values().any(crate::video::FileVideo::has_pending_work) {
                    any_work = true;
                    break;
                }
            }
            // Check `is_pending()` before `lands()` (matching `poll.rs`) so an image finishing
            // decode between the two checks cannot make both return `false` and certify clean.
            for img in ws.images.values() {
                if img.is_pending() {
                    certifiable_clean = false;
                } else if img.lands() {
                    any_work = true;
                    certifiable_clean = false;
                    break;
                }
            }
            if any_work {
                break;
            }
            // Keep `certifiable_clean = false` for future timers so they are never cached clean
            // without a version bump, while reporting `any_work = true` only once active or due.
            match ws.tree_load {
                crate::TreeLoad::Loading { .. } => {
                    any_work = true;
                    certifiable_clean = false;
                    break;
                }
                crate::TreeLoad::RetryWait { retry_at, .. } => {
                    certifiable_clean = false;
                    if *now.get_or_insert_with(rune::time::Instant::now) >= retry_at {
                        any_work = true;
                        break;
                    }
                }
                crate::TreeLoad::Idle | crate::TreeLoad::Failed | crate::TreeLoad::Ready => {}
            }
            match ws.tree_refresh {
                crate::TreeRefresh::Running { .. } | crate::TreeRefresh::RunningStale { .. } => {
                    any_work = true;
                    certifiable_clean = false;
                    break;
                }
                crate::TreeRefresh::Scheduled { due } => {
                    certifiable_clean = false;
                    if *now.get_or_insert_with(rune::time::Instant::now) >= due {
                        any_work = true;
                        break;
                    }
                }
                crate::TreeRefresh::Idle
                | crate::TreeRefresh::Cooldown { .. }
                | crate::TreeRefresh::Stale => {}
            }
        }
        if !any_work && certifiable_clean {
            mark_clean_session_work(&self.stage_size, files_ver);
        }
        any_work
    }

    /// True when `files.poll` has zero pending work and zero live videos or in-flight image
    /// decodes that could wake asynchronously without bumping `files_ver` (O(1) on certified frames).
    pub fn is_certifiable_quiet(&self, files_ver: u64) -> bool {
        if self.has_direct_pending_work() {
            return false;
        }
        if self.sessions.is_empty() && self.shared_dirs.is_empty() {
            return true;
        }
        clean_session_work_hit(&self.stage_size, files_ver)
    }
}

/// `path` inside `directory`, relative to it; `None` for a path outside it.
pub fn relative_path(path: &str, directory: &str) -> Option<String> {
    let rel = if opencode_kit::path::is_absolute(path) {
        opencode_kit::path::strip_dir(path, directory)?
    } else {
        path.trim_start_matches("./")
    };
    let rel = normalize_path(rel);
    (!rel.is_empty()).then_some(rel)
}

#[derive(Clone, Debug)]
pub enum FilePayload {
    Text(String),
    Html { source: String, document: std::sync::Arc<super::html::Page> },
    Table { source: String, document: std::sync::Arc<super::delimited::Table> },
    Binary(usize),
    /// A picture file's bytes (`image::is_image`).
    Image(Vec<u8>),
    /// A PDF document's bounded bytes (`pdf::is_pdf`).
    Pdf(Vec<u8>),
    /// A PDF document exceeding `pdf::MAX_PDF_BYTES`; carries its byte length for fallback UI.
    PdfTooLarge(usize),
    /// The path named a directory rather than a file (discovered after a 404 from `/api/fs/read/`).
    Directory,
    Missing,
    /// The read failed for another reason (the server away, a sign-in page answering): the raw
    /// error, which the panel says in words and which a reopen reads again. Desktop's
    /// `FileEntryState` tells these apart too (`content-machine.ts`).
    Failed(opencode_kit::wire_error::WireError),
}

/// A skill's file that is no file on a disk (`isVirtualSkill`, official
/// `packages/app/src/workspaces/files/model.tsx:245`): `skill://<id>/<file>`, or a built-in
/// skill's older `/builtin/<file>`.
pub fn is_virtual_skill(path: &str) -> bool {
    skill_file(path).is_some() || path.starts_with("/builtin/")
}

/// The `<id>/<file>` of a `skill://<id>/<file>` path.
fn skill_file(path: &str) -> Option<&str> {
    path.get(..8).filter(|scheme| scheme.eq_ignore_ascii_case("skill://")).map(|_| &path[8..])
}

/// A file on one of the server's machines (`lnx:/home/kit/out.mp4`, `opencode_kit::machine_path`),
/// read through the server's machine routes.
pub fn is_machine_file(path: &str) -> bool {
    opencode_kit::machine_path::is_machine_path(path)
}

/// A file in no folder this client can show or open: a skill's virtual file, or a machine's.
pub fn is_virtual(path: &str) -> bool {
    is_virtual_skill(path) || is_machine_file(path)
}

/// Whether `path` is no file of the session's folder: one outside it by its absolute path, a
/// skill's virtual file or a machine's. Such a file is in no tree and opens in no external app.
pub fn is_outside(path: &str) -> bool {
    is_virtual(path) || opencode_kit::path::is_absolute(path)
}

/// The `directory` argument for reading `path` in `sid` on the active server: an outside absolute
/// file carries its own parent folder (`""` suffices while `sid`'s folder is still empty), whereas
/// workspace-relative and virtual skill reads require `sid`'s non-empty session folder.
pub fn read_directory(host: &dyn crate::FilesHost, sid: &str, path: &str) -> Option<String> {
    let dir = host.session_directory(sid)?;
    if !dir.is_empty() {
        return Some(dir.to_owned());
    }
    (!is_virtual(path) && opencode_kit::path::is_absolute(path)).then(String::new)
}

/// A skill's virtual file (`readBuiltin`, `model.tsx:257-269`, anomalyco/opencode#66201):
/// `skill://<id>/<file>` is read through the server, which loads what a skill serves on demand
/// (an MCP server's); a `/builtin/` path, and a `skill://` one on a server from before that
/// endpoint (it answers 404), has its body inline in the skills list, where official read both
/// until that change.
/// Returns `(direct_file_route, skills_list_route)` for a virtual skill path.
pub(crate) fn skill_read_routes(directory: &str, path: &str) -> (Option<String>, String) {
    let location = location(directory);
    let direct = skill_file(path).map(|rest| {
        let (id, file) = rest.split_once('/').unwrap_or((rest, ""));
        format!(
            "/api/experimental/skill/{}/file/{}?{location}",
            percent_encode(id),
            encode_fs_path(file)
        )
    });
    (direct, format!("/api/skill?{location}"))
}

async fn fetch_skill_file(server: &Server, directory: &str, path: &str) -> FilePayload {
    let (direct, list) = skill_read_routes(directory, path);
    if let Some(route) = direct {
        match server.get_bytes(&route).await {
            Ok(bytes) => return payload(path, bytes),
            Err(e) if e.status() == Some(404) => {}
            Err(e) => return FilePayload::Failed(e),
        }
    }
    let bytes = match server.get_bytes(&list).await {
        Ok(bytes) => bytes,
        Err(e) if e.status() == Some(404) => return FilePayload::Missing,
        Err(e) => return FilePayload::Failed(e),
    };
    let body = opencode_kit::servers::fs::find_skill_content_bytes(&bytes, path);
    body.map_or(FilePayload::Missing, |content| payload(path, content.into_bytes()))
}

/// The `location[directory]` query parameter for `directory`.
fn location(directory: &str) -> String {
    format!("location%5Bdirectory%5D={}", percent_encode(directory))
}

/// Elevated remote read limit for raster images (`128 MiB` native; `64 MiB` wasm32).
#[cfg(not(target_arch = "wasm32"))]
const MAX_REMOTE_IMAGE_BYTES: u64 = 128 << 20;
#[cfg(target_arch = "wasm32")]
const MAX_REMOTE_IMAGE_BYTES: u64 = 64 << 20;

/// Explicit byte budget for binary preview types that legitimately exceed the `16 MiB` inline
/// `/api/fs/read/` code-viewer cap (PDFs up to `MAX_PDF_BYTES`, images up to
/// `MAX_REMOTE_IMAGE_BYTES`).
fn file_read_limit(path: &str) -> Option<u64> {
    if super::pdf::is_pdf(path) {
        Some(super::pdf::MAX_PDF_BYTES as u64)
    } else if super::image::is_image(path) {
        Some(MAX_REMOTE_IMAGE_BYTES)
    } else {
        None
    }
}

/// A read's payload: the file's bytes, `Missing` for a 404, `PdfTooLarge` when a remote PDF
/// exceeds `MAX_PDF_BYTES`, else the failure.
fn read_payload(path: &str, read: Result<Vec<u8>, opencode_kit::wire_error::WireError>) -> FilePayload {
    match read {
        Ok(bytes) => payload(path, bytes),
        Err(e) if e.status() == Some(404) => FilePayload::Missing,
        Err(opencode_kit::wire_error::WireError {
            kind: opencode_kit::wire_error::WireKind::TooLarge { limit, length },
            ..
        }) if super::pdf::is_pdf(path) => {
            FilePayload::PdfTooLarge(usize::try_from(length.unwrap_or(limit)).unwrap_or(usize::MAX))
        }
        Err(e) => FilePayload::Failed(e),
    }
}

pub async fn fetch_live_file_payload(server: &Server, directory: &str, path: &str) -> FilePayload {
    if is_virtual_skill(path) {
        return fetch_skill_file(server, directory, path).await;
    }
    let limit = file_read_limit(path);
    if is_machine_file(path) {
        let res = match limit {
            Some(max) => server.machine_file_with_limit(path, max).await,
            None => server.machine_file(path).await,
        };
        return read_payload(path, res);
    }
    // A file outside the session's folder is read with its own folder as the Location and its
    // name as the path, as Desktop reads it (`/api/fs/read/todo.md?location[directory]=<folder>`).
    let (read_dir, read_path) = if opencode_kit::path::is_absolute(path) {
        let folder = opencode_kit::path::parent(path);
        (if folder.is_empty() { "/" } else { folder }, opencode_kit::path::basename(path))
    } else {
        (directory, path)
    };
    let url = format!("/api/fs/read/{}?{}", encode_fs_path(read_path), location(read_dir));
    let res = match limit {
        Some(max) => server.get_bytes_with_limit(&url, max).await,
        None => server.get_bytes(&url).await,
    };
    match read_payload(read_path, res) {
        FilePayload::Missing => {
            if is_live_directory(server, directory, path).await { FilePayload::Directory } else { FilePayload::Missing }
        }
        other => other,
    }
}

/// Reports whether `path` is a directory after `/api/fs/read/` returned 404.
async fn is_live_directory(server: &Server, directory: &str, path: &str) -> bool {
    if opencode_kit::path::is_absolute(path) {
        return crate::code_paths::absolute_path_is_dir(server, directory, path).await;
    }
    let target = normalize_path(path);
    if target.is_empty() || directory.is_empty() {
        return false;
    }
    let parent = opencode_kit::path::parent(&target);
    let fold = opencode_kit::path::windows(directory);
    fetch_live_dir(server, directory, parent).await.is_some_and(|entries| {
        entries.iter().any(|(p, is_dir)| *is_dir && (p == &target || (fold && p.eq_ignore_ascii_case(&target))))
    })
}

/// What the viewer shows of file `path`'s `bytes`: a picture, a table, a page, text, or a
/// binary file's size.
fn payload(path: &str, bytes: Vec<u8>) -> FilePayload {
    if super::image::is_image(path) {
        return FilePayload::Image(bytes);
    }
    if super::pdf::is_pdf(path) {
        return if bytes.len() > super::pdf::MAX_PDF_BYTES {
            FilePayload::PdfTooLarge(bytes.len())
        } else {
            FilePayload::Pdf(bytes)
        };
    }
    if bytes.contains(&0) {
        return FilePayload::Binary(bytes.len());
    }
    match String::from_utf8(bytes) {
        Ok(s) => match super::delimited::Table::parse(path, &s) {
            Some(document) => FilePayload::Table { source: s, document: document.into() },
            None => match super::html::Page::parse(path, &s) {
                Some(document) => FilePayload::Html { source: s, document },
                None => FilePayload::Text(s),
            },
        },
        Err(e) => FilePayload::Binary(e.into_bytes().len()),
    }
}

/// Outcome of a live `/api/fs/list` or `/api/fs/find` call, distinguishing a missing workspace
/// location (`404 LocationNotFoundError`) and a missing path (`404 FileNotFoundError`) from
/// untagged `404`s and transient failures.
pub(crate) enum FsFetch<T> {
    Ok(T),
    MissingLocation,
    MissingPath,
    Failed,
}

fn classify_fs_error<T>(err: opencode_kit::wire_error::WireError) -> FsFetch<T> {
    match err.kind {
        opencode_kit::wire_error::WireKind::Status { status: 404, ref tag, .. } => {
            match tag.as_deref() {
                Some("LocationNotFoundError") => FsFetch::MissingLocation,
                Some("FileNotFoundError") => FsFetch::MissingPath,
                _ => FsFetch::Failed,
            }
        }
        _ => FsFetch::Failed,
    }
}

/// Lists direct children of `rel_dir` (`""` for workspace root) via `/api/fs/list`, keeping
/// `404 LocationNotFoundError` and `404 FileNotFoundError` distinct from transient errors.
pub(crate) async fn fetch_live_dir_status(
    server: &Server,
    directory: &str,
    rel_dir: &str,
) -> FsFetch<Vec<(String, bool)>> {
    match opencode_kit::servers::fs::list_entries(server, directory, rel_dir).await {
        Ok(Some(entries)) => FsFetch::Ok(
            entries
                .into_iter()
                .filter_map(|(raw, is_dir)| {
                    let p = normalize_path(&raw);
                    (!p.is_empty()).then_some((p, is_dir))
                })
                .collect(),
        ),
        Ok(None) => FsFetch::Failed,
        Err(err) => classify_fs_error(err),
    }
}

/// Lists direct children of `rel_dir` (`""` for workspace root) via `/api/fs/list`.
/// Returns `None` when the server/network request fails or returns an invalid payload,
/// distinguishing a failed ask from a legitimately empty directory (`Some(vec![])`).
pub async fn fetch_live_dir(server: &Server, directory: &str, rel_dir: &str) -> Option<Vec<(String, bool)>> {
    match fetch_live_dir_status(server, directory, rel_dir).await {
        FsFetch::Ok(entries) => Some(entries),
        FsFetch::MissingLocation | FsFetch::MissingPath | FsFetch::Failed => None,
    }
}

/// Searches workspace files via `/api/fs/find`, keeping `404 LocationNotFoundError` distinct
/// from transient failures so callers can avoid futile follow-up `/api/fs/list` probes.
pub(crate) async fn fetch_live_find_status(
    server: &Server,
    directory: &str,
    query: &str,
    limit: usize,
) -> FsFetch<Vec<String>> {
    let raw = match opencode_kit::servers::fs::find_paths(server, directory, query, true, Some(limit)).await {
        Ok(raw) => raw,
        Err(err) => return classify_fs_error(err),
    };
    let mut seen = BTreeSet::new();
    FsFetch::Ok(
        raw.into_iter()
            .map(|path| normalize_path(&path))
            .filter(|norm| !norm.is_empty() && seen.insert(norm.clone()))
            .collect(),
    )
}

/// Searches workspace files via `/api/fs/find`, at most `limit` of them.
pub async fn fetch_live_find(server: &Server, directory: &str, query: &str, limit: usize) -> Vec<String> {
    match fetch_live_find_status(server, directory, query, limit).await {
        FsFetch::Ok(paths) => paths,
        FsFetch::MissingLocation | FsFetch::MissingPath | FsFetch::Failed => Vec::new(),
    }
}

/// Builds a `TreeModel` over known files and directories; empty directories keep a placeholder
/// sentinel child so they render with an expandable folder chevron until opened.
pub fn build_workspace_tree(
    files: &crate::path_index::PackedPaths,
    dirs: &BTreeSet<String>,
    expanded: &BTreeSet<String>,
) -> TreeModel<FileNode<bool>> {
    let mut prefix = String::new();
    let mut placeholders = Vec::new();
    for d in dirs {
        prefix.clear();
        prefix.push_str(d);
        prefix.push('/');
        let has_child = files.has_prefix(&prefix)
            || opencode_search::path_index::btree_has_prefix(dirs, &prefix);
        if !has_child {
            prefix.push_str("__placeholder__");
            placeholders.push(prefix.clone());
        }
    }
    let mut tree = FileTree::new().compact_folders(false).build(
        files.iter().map(|p| (p, false)).chain(placeholders.iter().map(|p| (p.as_str(), true))),
    );
    for d in expanded {
        tree.set_expanded(d, true);
    }
    tree
}

/// Case-insensitive fuzzy/substring scorer for `⌘P` and sidebar file search.
pub fn rank_file_query(paths: &[String], query: &str) -> Vec<String> {
    opencode_search::file_rank::rank_file_query_with(paths, query, rune::text::compare_names)
}

pub fn load_fixture_workspace(fixture: &Value) -> (BTreeSet<String>, HashMap<String, String>) {
    let mut files = BTreeSet::new();
    let mut contents = HashMap::new();
    for (k, v) in fixture["file_contents"].as_object().into_iter().flatten() {
        let norm = document_path(k);
        if norm.is_empty() {
            continue;
        }
        // A file outside the folder (an absolute path) and a skill's virtual file have a body and
        // are no row of the tree.
        if !is_outside(&norm) {
            files.insert(norm.clone());
        }
        if let Some(s) = v.as_str() {
            contents.insert(norm, s.to_owned());
        }
    }
    for item in fixture["files"].as_array().into_iter().flatten() {
        if item["type"].as_str() == Some("directory") {
            continue;
        }
        let Some(norm) = item["path"].as_str().map(normalize_path).filter(|n| !n.is_empty()) else {
            continue;
        };
        files.insert(norm.clone());
        contents.entry(norm.clone()).or_insert_with(|| format!("// {norm}\n"));
    }
    (files, contents)
}
