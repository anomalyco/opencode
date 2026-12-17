//! Workspace file paths, tab IDs (`file://<path>`), fuzzy ranking, and server/fixture loaders.

use std::collections::{BTreeSet, HashMap};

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

/// Shared handoff slot between a spawned file-search worker and the UI thread; dropping the owning
/// `Arc` cancels the request so `FindGuard` neither stores a stale reply nor wakes the window.
pub(crate) struct FindSlot {
    waker: Option<rune::Waker>,
    batch: Option<crate::FindBatch>,
}

/// Lifecycle of one session's debounced or running live workspace file search.
pub(crate) enum FindState {
    Debouncing { due: rune::time::Instant, server: Server, directory: String, query: String },
    Running(std::sync::Arc<std::sync::Mutex<FindSlot>>),
}

/// Active per-session file-search entry scoped to its normalized server base, canonical
/// [`crate::path_index::DirKey`], and monotonic sequence number.
pub(crate) struct FindFetch {
    pub(crate) server_base: String,
    pub(crate) dir_key: crate::path_index::DirKey,
    pub(crate) seq: u64,
    pub(crate) state: FindState,
}

/// Delivers the completed (or empty fallback) [`crate::FindBatch`] on drop while the owning slot
/// stays alive, so a worker unwind settles `Search::Searching` and cancelled searches stay silent.
struct FindGuard {
    slot: std::sync::Weak<std::sync::Mutex<FindSlot>>,
    pending: Option<crate::FindBatch>,
}

impl Drop for FindGuard {
    fn drop(&mut self) {
        let Some(batch) = self.pending.take() else { return };
        let Some(slot) = self.slot.upgrade() else { return };
        let waker = {
            let mut state = slot.lock().unwrap_or_else(|e| e.into_inner());
            state.batch = Some(batch);
            state.waker.take()
        };
        if let Some(w) = waker { w(); }
    }
}

fn spawn_live_find(
    waker: Option<rune::Waker>,
    server: Server,
    directory: String,
    dir_key: crate::path_index::DirKey,
    session_id: String,
    seq: u64,
    query: String,
) -> Option<std::sync::Arc<std::sync::Mutex<FindSlot>>> {
    let slot = std::sync::Arc::new(std::sync::Mutex::new(FindSlot { waker, batch: None }));
    let mut guard = FindGuard {
        slot: std::sync::Arc::downgrade(&slot),
        pending: Some(crate::FindBatch { dir_key, session_id, seq, query, found: Vec::new() }),
    };
    rune::task::spawn("file-find", move || {
        if let Some(batch) = guard.pending.as_mut() {
            batch.found = fetch_live_find(&server, &directory, &batch.query, 100);
        }
        drop(guard);
    })
    .ok()?;
    Some(slot)
}

fn find_root_matches(host: &dyn crate::FilesHost, sid: &str, dir_key: &crate::path_index::DirKey) -> bool {
    host.session_live_dir_key(sid)
        .is_some_and(|(base, dir)| !base.is_empty() && !dir.is_empty() && dir_key.matches_live(&base, &dir))
}

/// Advances per-session debounced file searches, spawns due workers (settling immediately on spawn
/// failure), drains completed replies, and prunes stale or forgotten entries without calling
/// `files_mut` while all entries remain waiting or running.
pub(crate) fn poll_file_searches(host: &mut dyn crate::FilesHost, tx: &mut rune::Tx) -> bool {
    let (mut due_sids, mut landed, mut prune) = (Vec::new(), Vec::new(), Vec::new());
    let mut now: Option<rune::time::Instant> = None;
    {
        let files = host.files();
        for (sid, entry) in &files.find_fetches {
            let searching = files
                .sessions
                .get(sid)
                .is_some_and(|ws| matches!(ws.search, crate::Search::Searching { .. }));
            match &entry.state {
                FindState::Debouncing { .. } if !searching => prune.push(sid.clone()),
                FindState::Debouncing { due, .. } => {
                    let t = *now.get_or_insert_with(rune::time::Instant::now);
                    if t < *due { tx.wake_after(*due - t); } else { due_sids.push(sid.clone()); }
                }
                FindState::Running(_) if !searching => prune.push(sid.clone()),
                FindState::Running(slot) => {
                    let (batch, dead) = {
                        let mut state = slot.lock().unwrap_or_else(|e| e.into_inner());
                        let batch = state.batch.take();
                        let dead = batch.is_none() && std::sync::Arc::weak_count(slot) == 0;
                        (batch, dead)
                    };
                    if let Some(batch) = batch {
                        prune.push(sid.clone());
                        if batch.session_id == *sid { landed.push(batch); }
                    } else if dead {
                        prune.push(sid.clone());
                    }
                }
            }
        }
    }
    if due_sids.is_empty() && prune.is_empty() { return false; }
    let mut ready_to_spawn = Vec::new();
    {
        let pane = host.files_mut();
        for sid in &prune { pane.find_fetches.remove(sid); }
        for sid in due_sids {
            if let Some(entry) = pane.find_fetches.remove(&sid) { ready_to_spawn.push((sid, entry)); }
        }
        crate::shrink_if_empty(&mut pane.find_fetches);
    }
    let mut changed = false;
    for (sid, entry) in ready_to_spawn {
        let FindState::Debouncing { server, directory, query, .. } = entry.state else { continue };
        let awaiting = host.files().sessions.get(&sid).is_some_and(|ws| {
            ws.search_seq == entry.seq
                && matches!(&ws.search, crate::Search::Searching { query: q, .. } if q == &query)
        });
        if !awaiting { continue; }
        if !find_root_matches(host, &sid, &entry.dir_key) {
            if let Some(ws) = host.files_mut().sessions.get_mut(&sid) {
                ws.search = crate::Search::Idle;
                changed = true;
            }
            continue;
        }
        let waker = host.files().waker.clone();
        if let Some(slot) = spawn_live_find(
            waker, server, directory, entry.dir_key.clone(), sid.clone(), entry.seq, query.clone(),
        ) {
            host.files_mut().find_fetches.insert(
                sid,
                FindFetch {
                    server_base: entry.server_base,
                    dir_key: entry.dir_key,
                    seq: entry.seq,
                    state: FindState::Running(slot),
                },
            );
        } else if let Some(ws) = host.files_mut().sessions.get_mut(&sid) {
            changed |= ws.search.answered(&query, Vec::new());
        }
    }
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
    let stuck: Vec<(String, String)> = {
        let sessions = &host.files().sessions;
        prune.into_iter().filter_map(|sid| match &sessions.get(&sid)?.search {
            crate::Search::Searching { query, .. } => Some((sid, query.clone())),
            _ => None,
        }).collect()
    };
    if !stuck.is_empty() {
        let pane = host.files_mut();
        for (sid, query) in stuck {
            if let Some(ws) = pane.sessions.get_mut(&sid) { changed |= ws.search.answered(&query, Vec::new()); }
        }
    }
    changed
}

impl crate::FilesPane {
    /// True when any active file search targets `server_base` (read-only for untracked checks).
    pub fn has_pending_searches_for(&self, server_base: &str) -> bool {
        let base = crate::watch::normalize_server_base(server_base);
        !base.is_empty() && self.find_fetches.values().any(|f| f.server_base == base)
    }

    /// Cancels outstanding per-session file searches targeting `server_base`, bumps their sequence
    /// counters, and resets matching `Search::Searching` sessions to `Search::Idle` so a removed or
    /// replaced connection at the same base URL cannot accept an obsolete reply.
    pub fn forget_server_searches(&mut self, server_base: &str) {
        let base = crate::watch::normalize_server_base(server_base);
        if base.is_empty() || self.find_fetches.is_empty() { return; }
        let mut removed = Vec::new();
        self.find_fetches.retain(|sid, entry| {
            let drop_it = entry.server_base == base;
            if drop_it { removed.push(sid.clone()); }
            !drop_it
        });
        if removed.is_empty() { return; }
        crate::shrink_if_empty(&mut self.find_fetches);
        for sid in removed {
            if let Some(ws) = self.sessions.get_mut(&sid) {
                self.find_seq = self.find_seq.wrapping_add(1).max(1);
                ws.search_seq = self.find_seq;
                if matches!(ws.search, crate::Search::Searching { .. }) {
                    ws.search = crate::Search::Idle;
                }
            }
        }
    }

    /// Re-attaches `waker` to active running file-search slots and wakes once if any search is
    /// debouncing or already holds an untaken batch.
    pub(crate) fn update_find_waker(&self, waker: &rune::Waker) {
        if self.find_fetches.is_empty() { return; }
        let mut wake = false;
        for entry in self.find_fetches.values() {
            match &entry.state {
                FindState::Debouncing { .. } => wake = true,
                FindState::Running(slot) => {
                    let mut state = slot.lock().unwrap_or_else(|e| e.into_inner());
                    state.waker = Some(waker.clone());
                    if state.batch.is_some() { wake = true; }
                }
            }
        }
        if wake { waker(); }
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
            || self.reads.has_active()
            || !self.find_fetches.is_empty()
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
fn fetch_skill_file(server: &Server, directory: &str, path: &str) -> FilePayload {
    let location = location(directory);
    if let Some(rest) = skill_file(path) {
        let (id, file) = rest.split_once('/').unwrap_or((rest, ""));
        match server.get_bytes(&format!("/api/experimental/skill/{}/file/{}?{location}", percent_encode(id), encode_fs_path(file))) {
            Ok(bytes) => return payload(path, bytes),
            Err(e) if e.status() == Some(404) => {}
            Err(e) => return FilePayload::Failed(e),
        }
    }
    let bytes = match server.get_bytes(&format!("/api/skill?{location}")) {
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

pub fn fetch_live_file_payload(server: &Server, directory: &str, path: &str) -> FilePayload {
    if is_virtual_skill(path) {
        return fetch_skill_file(server, directory, path);
    }
    let limit = file_read_limit(path);
    if is_machine_file(path) {
        let res = match limit {
            Some(max) => server.machine_file_with_limit(path, max),
            None => server.machine_file(path),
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
        Some(max) => server.get_bytes_with_limit(&url, max),
        None => server.get_bytes(&url),
    };
    match read_payload(read_path, res) {
        FilePayload::Missing if is_live_directory(server, directory, path) => FilePayload::Directory,
        other => other,
    }
}

/// Reports whether `path` is a directory after `/api/fs/read/` returned 404.
fn is_live_directory(server: &Server, directory: &str, path: &str) -> bool {
    if opencode_kit::path::is_absolute(path) {
        return crate::code_paths::absolute_path_is_dir(server, directory, path);
    }
    let target = normalize_path(path);
    if target.is_empty() || directory.is_empty() {
        return false;
    }
    let parent = opencode_kit::path::parent(&target);
    let fold = opencode_kit::path::windows(directory);
    fetch_live_dir(server, directory, parent).is_some_and(|entries| {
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

/// Lists direct children of `rel_dir` (`""` for workspace root) via `/api/fs/list`.
/// Returns `None` when the server/network request fails or returns an invalid payload,
/// distinguishing a failed ask from a legitimately empty directory (`Some(vec![])`).
pub fn fetch_live_dir(server: &Server, directory: &str, rel_dir: &str) -> Option<Vec<(String, bool)>> {
    let entries = opencode_kit::servers::fs::list_entries(server, directory, rel_dir).ok()??;
    Some(
        entries
            .into_iter()
            .filter_map(|(raw, is_dir)| {
                let p = normalize_path(&raw);
                (!p.is_empty()).then_some((p, is_dir))
            })
            .collect(),
    )
}

/// Searches workspace files via `/api/fs/find`, at most `limit` of them.
pub fn fetch_live_find(server: &Server, directory: &str, query: &str, limit: usize) -> Vec<String> {
    let Ok(raw) = opencode_kit::servers::fs::find_paths(server, directory, query, true, Some(limit)) else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    raw.into_iter()
        .map(|path| normalize_path(&path))
        .filter(|norm| !norm.is_empty() && seen.insert(norm.clone()))
        .collect()
}

/// Builds a `TreeModel` over known files and directories; empty directories keep a placeholder
/// sentinel child so they render with an expandable folder chevron until opened.
pub fn build_workspace_tree(
    files: &crate::path_index::PackedPaths,
    dirs: &BTreeSet<String>,
    expanded: &BTreeSet<String>,
) -> TreeModel<FileNode<bool>> {
    let mut entries: Vec<(String, bool)> = files.iter().map(|p| (p.to_owned(), false)).collect();
    for d in dirs {
        let prefix = format!("{d}/");
        let has_child = files.has_prefix(&prefix)
            || opencode_search::path_index::btree_has_prefix(dirs, &prefix);
        if !has_child {
            entries.push((format!("{d}/__placeholder__"), true));
        }
    }
    let mut tree = FileTree::new()
        .compact_folders(false)
        .build(entries.iter().map(|(p, placeholder)| (p.as_str(), *placeholder)));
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
