//! Inline PDF preview host for the Files pane: manages bounded loopback preview tokens (`server`)
//! and isolated `ContextKind::Private` browser-pane tabs rendering workspace/remote PDFs inline
//! with Chromium's built-in PDF viewer.

#[cfg(not(target_arch = "wasm32"))]
mod server;
mod view;

use std::sync::Arc;

use opencode_kernel::Slot;
use rune::Tx;

#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::hash::{Hash, Hasher};
#[cfg(not(target_arch = "wasm32"))]
use browser_pane::{ContextKind, EngineStatus};
#[cfg(not(target_arch = "wasm32"))]
use rustc_hash::FxHashMap;

use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::files::FilesHost;
#[cfg(not(target_arch = "wasm32"))]
use crate::surfaces::browser::links::{LinkOpen, LinkSource};
#[cfg(not(target_arch = "wasm32"))]
use server::{PdfHttpServer, PdfPollStamp, PendingNav, UrlDrift, is_drifted_url, pending_from_url, surface_key};

pub use view::view;

pub(crate) static PDF_PREVIEWS: Slot<PdfPreviews> = Slot::new();

#[cfg(not(target_arch = "wasm32"))]
pub(super) enum PdfPreviewPhase {
    Spawning,
    Attached {
        tab_id: u64,
        last_loading: bool,
        last_load_error: Option<String>,
        pending: PendingNav,
    },
    Failed(String),
}

#[cfg(not(target_arch = "wasm32"))]
enum PdfPhaseEvent {
    BytesRefreshed,
    TabAttached(u64),
    TabDetached(u64),
    SnapshotSynced { loading: bool, load_error: Option<String> },
    NavigationIssued { from: String },
    NavigationCleared,
    NavigationRetried,
    NavigationResetRetries,
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) struct PdfPreviewEntry {
    pub(super) token: String,
    pub(super) url: String,
    pub(super) surface_key: String,
    pub(super) bytes_rev: u64,
    pub(super) phase: PdfPreviewPhase,
}

#[cfg(not(target_arch = "wasm32"))]
impl PdfPreviewEntry {
    pub(super) fn tab_id(&self) -> Option<u64> {
        match &self.phase {
            PdfPreviewPhase::Attached { tab_id, .. } => Some(*tab_id),
            PdfPreviewPhase::Spawning | PdfPreviewPhase::Failed(_) => None,
        }
    }

    pub(super) fn error(&self) -> Option<&str> {
        match &self.phase {
            PdfPreviewPhase::Failed(err) => Some(err.as_str()),
            PdfPreviewPhase::Spawning | PdfPreviewPhase::Attached { .. } => None,
        }
    }

    fn step(&mut self, event: PdfPhaseEvent) -> Option<u64> {
        use PdfPhaseEvent as E;
        use PdfPreviewPhase as P;
        match (&mut self.phase, event) {
            (p @ P::Failed(_), E::BytesRefreshed) => *p = P::Spawning,
            (p, E::TabAttached(tab_id)) => {
                let old = match p { P::Attached { tab_id, .. } => Some(*tab_id), P::Spawning | P::Failed(_) => None };
                *p = P::Attached { tab_id, last_loading: true, last_load_error: None, pending: PendingNav::Idle };
                return old;
            }
            (p, E::TabDetached(closed)) if matches!(&*p, P::Attached { tab_id, .. } if *tab_id == closed) => {
                *p = P::Spawning;
                return Some(closed);
            }
            (P::Attached { last_loading, last_load_error, .. }, E::SnapshotSynced { loading, load_error }) => {
                (*last_loading, *last_load_error) = (loading, load_error);
            }
            (P::Attached { pending, .. }, E::NavigationIssued { from }) => {
                *pending = PendingNav::Awaiting { from, retries: 0 };
            }
            (P::Attached { pending, .. }, E::NavigationCleared) => *pending = PendingNav::Idle,
            (P::Attached { pending, .. }, E::NavigationRetried) => pending.note_retry(),
            (P::Attached { pending, .. }, E::NavigationResetRetries) => pending.reset_retries(),
            (_, E::BytesRefreshed | E::TabDetached(_) | E::SnapshotSynced { .. } | E::NavigationIssued { .. }
                | E::NavigationCleared | E::NavigationRetried | E::NavigationResetRetries) => {}
        }
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct PdfPreviews {
    /// Indexed as `sid -> path -> entry` so lookups borrow `(&str, &str)` without allocating;
    /// empty inner maps are removed on deletion so `entries.is_empty()` stays exact.
    pub(super) entries: FxHashMap<String, HashMap<String, PdfPreviewEntry>>,
    pub(super) tab_to_file: FxHashMap<u64, (String, String)>,
    pub(super) focused_tab: Option<u64>,
    pub(super) rev: u64,
    pub(super) last_status_seq: u64,
    /// Last settled idle `poll` input stamp; cleared whenever `poll` mutates state.
    last_poll_stamp: Cell<Option<PdfPollStamp>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl PdfPreviews {
    pub(super) fn get(&self, sid: &str, path: &str) -> Option<&PdfPreviewEntry> {
        self.entries.get(sid).and_then(|by_path| by_path.get(path))
    }

    fn get_mut(&mut self, sid: &str, path: &str) -> Option<&mut PdfPreviewEntry> {
        self.entries.get_mut(sid).and_then(|by_path| by_path.get_mut(path))
    }

    fn insert(&mut self, sid: &str, path: &str, entry: PdfPreviewEntry) {
        if let Some(by_path) = self.entries.get_mut(sid) {
            by_path.insert(path.to_owned(), entry);
        } else {
            let mut by_path = HashMap::with_capacity(1);
            by_path.insert(path.to_owned(), entry);
            self.entries.insert(sid.to_owned(), by_path);
        }
    }

    fn remove(&mut self, sid: &str, path: &str) -> Option<PdfPreviewEntry> {
        let by_path = self.entries.get_mut(sid)?;
        let entry = by_path.remove(path)?;
        if by_path.is_empty() {
            self.entries.remove(sid);
        }
        Some(entry)
    }
}

#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub struct PdfPreviews;

impl PdfPreviews {
    /// Approximate heap bytes retained by active PDF preview registrations and the loopback PDF
    /// server (excluding PDF payloads already accounted under `app.files.docs`).
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            use std::mem::size_of;
            let mut total = self
                .entries
                .capacity()
                .saturating_mul(size_of::<(String, HashMap<String, PdfPreviewEntry>)>() + 1)
                .saturating_add(
                    self.tab_to_file
                        .capacity()
                        .saturating_mul(size_of::<(u64, (String, String))>() + 1),
                )
                .saturating_add(PdfHttpServer::estimated_bytes_if_started());
            for (sid, by_path) in &self.entries {
                total = total.saturating_add(sid.capacity()).saturating_add(
                    by_path
                        .capacity()
                        .saturating_mul(size_of::<(String, PdfPreviewEntry)>() + 1),
                );
                for (path, entry) in by_path {
                    total = total
                        .saturating_add(path.capacity())
                        .saturating_add(entry.token.capacity())
                        .saturating_add(entry.url.capacity())
                        .saturating_add(entry.surface_key.capacity());
                    match &entry.phase {
                        PdfPreviewPhase::Spawning => {}
                        PdfPreviewPhase::Attached { last_load_error, pending, .. } => {
                            total = total
                                .saturating_add(last_load_error.as_ref().map_or(0, String::capacity))
                                .saturating_add(pending.capacity());
                        }
                        PdfPreviewPhase::Failed(err) => {
                            total = total.saturating_add(err.capacity());
                        }
                    }
                }
            }
            for (sid, path) in self.tab_to_file.values() {
                total = total
                    .saturating_add(sid.capacity())
                    .saturating_add(path.capacity());
            }
            total
        }
    }
}

/// Returns `true` when no inline PDF preview entries are active (fast-path guard).
#[cfg(not(target_arch = "wasm32"))]
pub fn is_empty(app: &App) -> bool {
    app.kernel
        .slots
        .try_untracked(&PDF_PREVIEWS)
        .is_none_or(|p| p.entries.is_empty())
}

/// Returns `true` when `poll` has pending work (engine status transition, spawning/reopening a
/// tab, active load/error transition, or a drifted URL), and `false` once attached PDF tabs are
/// idle so `PollMode::Quiet` ticks can defer `files.poll`.
pub(crate) fn has_pending_work(app: &App) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(pdfs) = app.kernel.slots.try_untracked(&PDF_PREVIEWS) else {
            return false;
        };
        if pdfs.entries.is_empty() {
            return false;
        }
        let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
        if pdfs.last_status_seq != host.status_seq() {
            return true;
        }
        let can_open = can_open_pdf_tab(app);
        pdfs.entries.values().flat_map(|m| m.values()).any(|entry| {
            if entry.url.is_empty() {
                return false;
            }
            match &entry.phase {
                PdfPreviewPhase::Failed(_) => false,
                PdfPreviewPhase::Spawning => can_open,
                PdfPreviewPhase::Attached { tab_id, last_loading: ll, last_load_error: err, pending } => {
                    host.tab(*tab_id).map_or(can_open, |t| {
                        let d = pending.classify(&t.url, &entry.url, t.loading, t.load_error.is_some());
                        t.loading || *ll || t.load_error != *err || d.needs_poll()
                    })
                }
            }
        })
    }
}

/// Whether `tab_id` belongs to an inline Files-pane PDF preview (hidden from user browser tabs).
#[cfg(not(target_arch = "wasm32"))]
pub fn is_pdf_tab(app: &App, tab_id: u64) -> bool {
    app.kernel
        .slots
        .try_untracked(&PDF_PREVIEWS)
        .is_some_and(|p| p.tab_to_file.contains_key(&tab_id))
}

/// Browser tab IDs for inline PDF previews currently visible in any open pane (or actively loading).
#[cfg(not(target_arch = "wasm32"))]
pub fn active_visible_tab_ids(app: &App) -> Vec<u64> {
    let Some(pdfs) = app.kernel.slots.try_untracked(&PDF_PREVIEWS) else {
        return Vec::new();
    };
    if pdfs.entries.is_empty() {
        return Vec::new();
    }
    let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
    let mut out = Vec::new();
    for entry in pdfs.entries.values().flat_map(|m| m.values()) {
        if let Some(tid) = entry.tab_id()
            && host.tab(tid).is_some_and(|t| t.loading)
            && !out.contains(&tid)
        {
            out.push(tid);
        }
    }
    out.sort_unstable();
    let parent_visible = !app.window.hidden
        && !rune::Tracked::untracked(&app.workspace_panes.browser).visibility.window.is_hidden()
        && !app.settings_open();
    if !parent_visible {
        return out;
    }
    for (sid, path) in app.visible_file_tabs() {
        if let Some(entry) = pdfs.get(&sid, &path)
            && let Some(tid) = entry.tab_id()
            && host.tab(tid).is_some()
            && !out.contains(&tid)
        {
            out.push(tid);
        }
    }
    out
}

/// Handles an engine-initiated tab close for an inline PDF preview tab.
#[cfg(not(target_arch = "wasm32"))]
pub fn on_engine_tab_closed(app: &mut App, tab_id: u64) -> bool {
    if !is_pdf_tab(app, tab_id) {
        return false;
    }
    let pdfs = app.kernel.slots.get_mut(&PDF_PREVIEWS);
    let Some((sid, path)) = pdfs.tab_to_file.remove(&tab_id) else {
        return false;
    };
    if pdfs.focused_tab == Some(tab_id) {
        pdfs.focused_tab = None;
    }
    if let Some(entry) = pdfs.get_mut(&sid, &path) {
        entry.step(PdfPhaseEvent::TabDetached(tab_id));
    }
    pdfs.rev = pdfs.rev.wrapping_add(1);
    crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
    true
}

/// Closes every inline PDF preview tab and revokes all loopback tokens (window close / quit).
#[cfg(not(target_arch = "wasm32"))]
pub fn close_all(app: &mut App) {
    if is_empty(app) {
        return;
    }
    let entries = {
        let pdfs = app.kernel.slots.get_mut(&PDF_PREVIEWS);
        pdfs.tab_to_file.clear();
        pdfs.focused_tab = None;
        pdfs.rev = pdfs.rev.wrapping_add(1);
        std::mem::take(&mut pdfs.entries)
    };
    let srv = PdfHttpServer::global().ok();
    for entry in entries.into_values().flat_map(|m| m.into_values()) {
        if let Some(ref s) = srv {
            s.revoke(&entry.token);
        }
        if let Some(tid) = entry.tab_id() {
            close_detached_tab(app, tid);
        }
    }
}

/// Forwards IME input to the currently focused inline PDF preview surface.
pub fn on_ime(app: &mut App, ime: &rune::Ime) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, ime);
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if app.composer.focused || crate::plugin_host::field_focused(app) {
            return false;
        }
        let Some(tid) = app
            .kernel
            .slots
            .try_untracked(&PDF_PREVIEWS)
            .and_then(|p| p.focused_tab)
        else {
            return false;
        };
        if !rune::Tracked::untracked(&app.workspace_panes.browser)
            .host
            .tab_ime_needs_dispatch(tid, ime)
        {
            return false;
        }
        app.workspace_panes.browser.host.embed_ime(tid, ime)
    }
}

/// Registers or refreshes bounded PDF bytes for `(sid, path)`, updating the loopback token and
/// opening or reloading the isolated `ContextKind::Private` PDF viewer tab.
pub fn sync_preview(app: &mut App, sid: &str, path: &str, bytes: Arc<[u8]>) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, sid, path, bytes);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let srv = PdfHttpServer::global();
        let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
        let stalled = if let Ok(srv) = &srv
            && let Some(e) = app.kernel.slots.try_untracked(&PDF_PREVIEWS).and_then(|p| p.get(sid, path))
            && e.error().is_none()
            && e.tab_id().is_none_or(|id| host.tab(id).is_none_or(|t| t.load_error.is_none()))
            && srv.refresh_matching_entry(&e.token, path, &bytes)
        {
            match &e.phase {
                PdfPreviewPhase::Attached { tab_id, pending, .. }
                    if host.tab(*tab_id).is_some_and(|t| pending.is_stalled(&t.url, &e.url, t.loading)) =>
                {
                    Some((*tab_id, e.url.clone()))
                }
                _ => return,
            }
        } else {
            None
        };
        if let Some((tid, url)) = stalled {
            let from = navigate_pdf_tab(app, tid, &url, opencode_kit::path::basename(path));
            let ev = from.map_or(PdfPhaseEvent::NavigationCleared, |_| PdfPhaseEvent::NavigationResetRetries);
            let pdfs = app.kernel.slots.get_mut(&PDF_PREVIEWS);
            if let Some(e) = pdfs.get_mut(sid, path) { e.step(ev); }
            pdfs.rev = pdfs.rev.wrapping_add(1);
            app.sync_visible_browser_tabs();
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
            return;
        }
        let registered = srv.and_then(|srv| {
            let pair = srv.register(bytes, path)?;
            Ok((srv, pair))
        });
        match registered {
            Ok((srv, (token, url))) => {
                let existing_tab = {
                    let pdfs = app.kernel.slots.get_mut(&PDF_PREVIEWS);
                    if let Some(entry) = pdfs.get_mut(sid, path) {
                        srv.revoke(&entry.token);
                        entry.token = token;
                        entry.url.clone_from(&url);
                        entry.bytes_rev = entry.bytes_rev.wrapping_add(1);
                        entry.step(PdfPhaseEvent::BytesRefreshed);
                        entry.tab_id()
                    } else {
                        pdfs.insert(
                            sid,
                            path,
                            PdfPreviewEntry {
                                token,
                                url: url.clone(),
                                surface_key: surface_key(sid, path),
                                bytes_rev: 1,
                                phase: PdfPreviewPhase::Spawning,
                            },
                        );
                        None
                    }
                };
                let (opened_tab, nav_from, recovering) = if let Some(tid) = existing_tab
                    && let Some(recovering) = app.workspace_panes.browser.host.tab(tid).map(|t| t.load_error.is_some())
                {
                    (None, navigate_pdf_tab(app, tid, &url, opencode_kit::path::basename(path)), recovering)
                } else {
                    (can_open_pdf_tab(app).then(|| open_pdf_tab(app, &url, path)), None, false)
                };
                let status_seq = rune::Tracked::untracked(&app.workspace_panes.browser).host.status_seq();
                let pdfs = app.kernel.slots.get_mut(&PDF_PREVIEWS);
                if let Some(tid) = opened_tab {
                    if let Some(old) = pdfs.get_mut(sid, path).and_then(|e| e.step(PdfPhaseEvent::TabAttached(tid))) {
                        pdfs.tab_to_file.remove(&old);
                    }
                    pdfs.tab_to_file.insert(tid, (sid.to_owned(), path.to_owned()));
                } else if let Some(entry) = pdfs.get_mut(sid, path)
                    && let PdfPreviewPhase::Attached { pending, .. } = &entry.phase
                {
                    let ev = pending
                        .resolve_reload_from(nav_from, &srv, recovering)
                        .map_or(PdfPhaseEvent::NavigationCleared, |from| PdfPhaseEvent::NavigationIssued { from });
                    entry.step(ev);
                }
                pdfs.last_status_seq = status_seq;
                pdfs.rev = pdfs.rev.wrapping_add(1);
                app.sync_visible_browser_tabs();
                crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
            }
            Err(err) => {
                let closed_tid = {
                    let pdfs = app.kernel.slots.get_mut(&PDF_PREVIEWS);
                    let prev = pdfs.remove(sid, path);
                    let closed = prev.as_ref().and_then(|p| detach_removed_entry(pdfs, p));
                    pdfs.insert(
                        sid,
                        path,
                        PdfPreviewEntry {
                            token: String::new(),
                            url: String::new(),
                            surface_key: surface_key(sid, path),
                            bytes_rev: 0,
                            phase: PdfPreviewPhase::Failed(err),
                        },
                    );
                    pdfs.rev = pdfs.rev.wrapping_add(1);
                    closed
                };
                if let Some(tid) = closed_tid {
                    close_detached_tab(app, tid);
                }
                crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
            }
        }
    }
}

/// Closes the inline PDF preview for `(sid, path)` and revokes its loopback token immediately.
pub fn close_preview(app: &mut App, sid: &str, path: &str) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, sid, path);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if app.kernel.slots.try_untracked(&PDF_PREVIEWS).is_none_or(|p| p.get(sid, path).is_none()) {
            return;
        }
        let closed_tid = {
            let pdfs = app.kernel.slots.get_mut(&PDF_PREVIEWS);
            let Some(entry) = pdfs.remove(sid, path) else { return };
            pdfs.rev = pdfs.rev.wrapping_add(1);
            detach_removed_entry(pdfs, &entry)
        };
        if let Some(tid) = closed_tid {
            close_detached_tab(app, tid);
        }
        app.sync_visible_browser_tabs();
        crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
    }
}

/// Closes all inline PDF previews owned by session `sid` and revokes their loopback tokens.
pub fn forget_session(app: &mut App, sid: &str) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, sid);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if app.kernel.slots.try_untracked(&PDF_PREVIEWS).is_none_or(|p| !p.entries.contains_key(sid)) {
            return;
        }
        let mut closed_tids: Vec<u64> = {
            let pdfs = app.kernel.slots.get_mut(&PDF_PREVIEWS);
            let Some(by_path) = pdfs.entries.remove(sid) else { return };
            pdfs.rev = pdfs.rev.wrapping_add(1);
            by_path.into_values().filter_map(|e| detach_removed_entry(pdfs, &e)).collect()
        };
        closed_tids.sort_unstable();
        for tid in closed_tids {
            close_detached_tab(app, tid);
        }
        app.sync_visible_browser_tabs();
        crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
    }
}

/// Per-frame poll syncing browser engine status transitions, lazily attaching tabs after engine
/// recovery, and confining PDF tabs to their own loopback document URL (routing clicked web links
/// safely out of the Files pane).
pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, tx);
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if is_empty(app) {
            return false;
        }
        let mock = app.use_mock_browser();
        let (status_seq, need_open, drifted) = {
            let pdfs = app.kernel.slots.untracked(&PDF_PREVIEWS);
            let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
            let status_seq = host.status_seq();
            let tabs_seq = host.tabs_seq();
            // `can_open_pdf_tab` depends only on `mock` and `host.status()`, which only changes
            // when `status_seq` advances, so reuse it on matching `(status_seq, mock)` without
            // acquiring the shared engine mutex on idle polls.
            let can_open = match pdfs.last_poll_stamp.get() {
                Some(prev) if prev.status_seq == status_seq && prev.mock == mock => {
                    if prev.rev == pdfs.rev && prev.tabs_seq == tabs_seq {
                        return false;
                    }
                    prev.can_open
                }
                _ => can_open_pdf_tab(app),
            };
            let mut need_open: Vec<(String, String, String)> = Vec::new();
            let mut drifted: Vec<(String, String, u64, String, Option<String>)> = Vec::new();
            let mut state_changed = pdfs.last_status_seq != status_seq;
            for (sid, by_path) in &pdfs.entries {
                for (path, entry) in by_path {
                    if entry.url.is_empty() { continue; }
                    match &entry.phase {
                        PdfPreviewPhase::Spawning if can_open => {
                            need_open.push((sid.clone(), path.clone(), entry.url.clone()));
                        }
                        PdfPreviewPhase::Failed(_) | PdfPreviewPhase::Spawning => {}
                        PdfPreviewPhase::Attached { tab_id, last_loading: ll, last_load_error: le, pending } => {
                            let Some(tab) = host.tab(*tab_id) else {
                                if can_open { need_open.push((sid.clone(), path.clone(), entry.url.clone())); }
                                continue;
                            };
                            let d = pending.classify(&tab.url, &entry.url, tab.loading, tab.load_error.is_some());
                            state_changed |= tab.loading != *ll || tab.load_error != *le || d == UrlDrift::ClearPending;
                            if let Some(clicked) = d.nav_action(&tab.url) {
                                drifted.push((sid.clone(), path.clone(), *tab_id, entry.url.clone(), clicked));
                            }
                        }
                    }
                }
            }
            if !state_changed && need_open.is_empty() && drifted.is_empty() {
                pdfs.last_poll_stamp.set(Some(PdfPollStamp {
                    rev: pdfs.rev,
                    status_seq,
                    tabs_seq,
                    mock,
                    can_open,
                }));
                return false;
            }
            need_open.sort_unstable();
            drifted.sort_unstable();
            (status_seq, need_open, drifted)
        };
        for (sid, path, url) in need_open {
            let tid = open_pdf_tab(app, &url, &path);
            let pdfs = app.kernel.slots.get_mut(&PDF_PREVIEWS);
            if let Some(old_tab) = pdfs.get_mut(&sid, &path).map(|e| e.step(PdfPhaseEvent::TabAttached(tid))) {
                if let Some(old) = old_tab {
                    pdfs.tab_to_file.remove(&old);
                }
                pdfs.tab_to_file.insert(tid, (sid, path));
            }
        }
        for (sid, path, tid, own_url, clicked_url) in drifted {
            let from = navigate_pdf_tab(app, tid, &own_url, "");
            if let Some(e) = app.kernel.slots.get_mut(&PDF_PREVIEWS).get_mut(&sid, &path) {
                let ev = match (clicked_url.is_some(), from) {
                    (true, Some(from)) => PdfPhaseEvent::NavigationIssued { from },
                    (false, Some(_)) => PdfPhaseEvent::NavigationRetried,
                    (_, None) => PdfPhaseEvent::NavigationCleared,
                };
                e.step(ev);
            }
            if let Some(url) = clicked_url
                && !PdfHttpServer::is_own_url_if_started(&url)
                && app.external_url_allowed_for_session(Some(&sid), &url)
            {
                app.route_web_or_app_link(Some(&sid), &url, LinkSource::FileViewer, LinkOpen::Click, tx);
            }
        }
        let snaps: Vec<(String, String, bool, Option<String>, bool)> = {
            let pdfs = app.kernel.slots.untracked(&PDF_PREVIEWS);
            let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
            let mut out = Vec::new();
            for (sid, by_path) in &pdfs.entries {
                for (path, e) in by_path {
                    if let Some(tab) = e.tab_id().and_then(|tid| host.tab(tid)) {
                        let settled = !is_drifted_url(&tab.url, &e.url) || (!tab.loading && tab.load_error.is_some());
                        out.push((sid.clone(), path.clone(), tab.loading, tab.load_error.clone(), settled));
                    }
                }
            }
            out
        };
        {
            let pdfs = app.kernel.slots.get_mut(&PDF_PREVIEWS);
            pdfs.last_status_seq = status_seq;
            for (sid, path, loading, load_error, settled) in snaps {
                if let Some(e) = pdfs.get_mut(&sid, &path) {
                    e.step(PdfPhaseEvent::SnapshotSynced { loading, load_error });
                    if settled { e.step(PdfPhaseEvent::NavigationCleared); }
                }
            }
            pdfs.rev = pdfs.rev.wrapping_add(1);
            pdfs.last_poll_stamp.set(None);
        }
        app.sync_visible_browser_tabs();
        crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
        tx.instant();
        true
    }
}

/// Version stamp mixed into `Dep::FilesDoc` so plugin-rendered `ui.codeView` rebuilds whenever
/// the PDF preview's engine status, load state, or IME caret changes.
pub fn doc_version_stamp(app: &App, sid: &str, path: &str) -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, sid, path);
        0
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !opencode_feature_files::pdf::is_pdf(path) {
            return 0;
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let browser = rune::Tracked::untracked(&app.workspace_panes.browser);
        browser.host.status_seq().hash(&mut h);
        if let Some(pdfs) = app.kernel.slots.try_untracked(&PDF_PREVIEWS)
            && let Some(entry) = pdfs.get(sid, path)
        {
            (entry.bytes_rev, entry.tab_id(), entry.error()).hash(&mut h);
            if let Some(tid) = entry.tab_id() {
                if let Some(tab) = browser.host.tab(tid) {
                    (tab.loading, tab.load_error.as_deref()).hash(&mut h);
                }
                browser.host.surface_ime_stamp(&entry.surface_key, tid).hash(&mut h);
            }
        }
        h.finish()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn can_open_pdf_tab(app: &App) -> bool {
    if app.use_mock_browser() {
        return true;
    }
    !matches!(
        rune::Tracked::untracked(&app.workspace_panes.browser).host.status(),
        EngineStatus::Unsupported | EngineStatus::Failed(_)
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn open_pdf_tab(app: &mut App, url: &str, path: &str) -> u64 {
    let prev_focused = app
        .workspace_panes
        .browser
        .host
        .focused_tab_id()
        .filter(|&id| !crate::plugin_host::native::embeds::is_embed_tab(app, id));
    let title = opencode_kit::path::basename(path);
    let tab_id = if app.use_mock_browser() {
        let id = app
            .workspace_panes
            .browser
            .host
            .insert_mock_tab(url, title, EngineStatus::Ready);
        app.workspace_panes.browser.host.set_mock_history(id, false, false);
        id
    } else {
        app.workspace_panes.browser.host.open_tab_with_context(
            url,
            Vec::new(),
            ContextKind::Private,
            false,
            true,
        )
    };
    if let Some(prev) = prev_focused {
        app.workspace_panes.browser.host.focus_tab(prev);
    }
    tab_id
}

#[cfg(not(target_arch = "wasm32"))]
fn navigate_pdf_tab(app: &mut App, tid: u64, url: &str, title: &str) -> Option<String> {
    if app.use_mock_browser() {
        app.workspace_panes.browser.host.set_mock_page(tid, url, title);
    } else {
        app.workspace_panes.browser.host.navigate_with_policy(tid, url, false);
    }
    app.workspace_panes.browser.host.tab(tid).and_then(|t| pending_from_url(&t.url, url))
}

#[cfg(not(target_arch = "wasm32"))]
fn detach_removed_entry(pdfs: &mut PdfPreviews, entry: &PdfPreviewEntry) -> Option<u64> {
    if let Ok(srv) = PdfHttpServer::global() {
        srv.revoke(&entry.token);
    }
    let tid = entry.tab_id()?;
    pdfs.tab_to_file.remove(&tid);
    if pdfs.focused_tab == Some(tid) {
        pdfs.focused_tab = None;
    }
    Some(tid)
}

#[cfg(not(target_arch = "wasm32"))]
fn close_detached_tab(app: &mut App, tid: u64) {
    if app.workspace_panes.browser.host.tab(tid).is_some() {
        app.workspace_panes.browser.host.close_tab(tid);
    }
}