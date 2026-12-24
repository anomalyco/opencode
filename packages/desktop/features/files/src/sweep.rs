//! Periodic, closed-panel, full-rest, and tab-hibernation sweeps for [`FilesPane`].
//!
//! Protects every currently visible file tab (`host.visible_file_tabs()`), active plugin
//! `Workspace.OpenDocument` handles (`!ws.tab_opened.contains(path)`), active-session media while
//! the Files panel is visible, and documents holding an open Find bar or line selection. All
//! read-only pre-checks avoid bumping `Tracked` slots on clean windows, and evicted payloads
//! (including final `Arc<[u8]>` PDF drops after revoking loopback preview tokens) drop off the UI
//! thread via `opencode_code_view::drop_off_ui`.

use std::collections::HashSet;

use crate::cache_budget::{HIDDEN_DOC_BUDGET, LARGE_DOC_THRESHOLD};
use crate::{FilesHost, FilesPane, SessionFiles};

/// Tighter byte budget across eligible hidden text `docs` while the Files panel is closed,
/// keeping small (`< 2 MiB`) source files warm while evicting multi-MiB logs/CSVs.
pub(crate) const CLOSED_DOC_BUDGET: usize = 2 * 1024 * 1024;

/// Explicit intensity mode for periodic and idle [`FilesPane`] cache sweeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilesSweepMode {
    /// 30-second active sweep while no Files tab or workspace tree is visible.
    ActiveClosed,
    /// 5-minute active quiet maintenance pass.
    Maintenance,
    /// Full `App::on_rest` idle pass.
    FullRest,
}

fn can_evict_preview(ws: &SessionFiles, path: &str) -> bool {
    ws.is_evictable_owner(path)
        && !ws
            .docs
            .get(path)
            .is_some_and(opencode_code_view::CodeDocState::find_open)
}

fn diagram_owned_by_plugin(ws: &SessionFiles) -> bool {
    ws.docs
        .iter()
        .any(|(path, doc)| !ws.is_evictable_owner(path) && ws.diagram.matches_doc(doc))
}

fn can_evict_text_doc(
    reads: &crate::content::Reads,
    sid: &str,
    ws: &SessionFiles,
    path: &str,
    doc: &opencode_code_view::CodeDocState,
    keep_active_media: bool,
) -> bool {
    let image_blocks = if keep_active_media {
        ws.images.contains_key(path)
    } else {
        ws.images.get(path).is_some_and(crate::image::FileImage::has_error)
    };
    doc.content().is_text()
        && ws.is_evictable_owner(path)
        && !doc.find_open()
        && doc.selection().is_none()
        && !reads.running(sid, path)
        && !ws.pending_jump.contains_key(path)
        && !ws.link_opens.contains_key(path)
        && !image_blocks
}

impl FilesPane {
    /// Fast read-only pre-check for periodic and rest `FilesPane` sweeps (zero allocations and
    /// zero `Tracked` bumps on clean windows).
    pub fn has_prunable_files(
        &self,
        mode: FilesSweepMode,
        files_visible: bool,
        active_sid: Option<&str>,
        is_live: bool,
    ) -> bool {
        if mode == FilesSweepMode::ActiveClosed && files_visible {
            return false;
        }
        if crate::markdown::has_trimmable_cache() {
            return true;
        }
        let doc_budget = if !files_visible {
            CLOSED_DOC_BUDGET
        } else {
            HIDDEN_DOC_BUDGET
        };
        let script_pins = self.mounted_script_pins.borrow();
        let is_pinned = |sid: &str, path: &str| {
            (files_visible && self.shown_visible.iter().any(|(s, p)| s == sid && p == path))
                || (self.shown_side_open
                    && self.mounted_image_pins.iter().any(|(s, p)| s == sid && p == path))
                || (active_sid == Some(sid) && script_pins.iter().any(|(s, p)| s == sid && p == path))
        };
        let mut doc_total: usize = 0;
        for (sid, ws) in &self.sessions {
            let keep_active_media = files_visible && active_sid == Some(sid.as_str());
            if (is_live && !keep_active_media && ws.has_evictable_image(|p| is_pinned(sid, p)))
                || ws.tables.keys().any(|p| can_evict_preview(ws, p) && !is_pinned(sid, p))
                || ws.html.keys().any(|p| can_evict_preview(ws, p) && !is_pinned(sid, p))
                || (is_live
                    && !keep_active_media
                    && ws.pdfs.iter().any(|(p, pdf)| {
                        pdf.has_bytes()
                            && ws.is_evictable_owner(p)
                            && !self.reads.running(sid, p)
                            && !is_pinned(sid, p)
                    }))
                || (ws.diagram.has_any()
                    && !keep_active_media
                    && !diagram_owned_by_plugin(ws))
            {
                return true;
            }
            for (path, doc) in &ws.docs {
                if is_pinned(sid, path) {
                    continue;
                }
                if doc.has_cached_highlights() || doc.has_find_slab() {
                    return true;
                }
                if is_live && can_evict_text_doc(&self.reads, sid, ws, path, doc, keep_active_media) {
                    doc_total = doc_total.saturating_add(doc.resident_bytes());
                    if doc_total > doc_budget {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Fast read-only check for whether `sid` retains any reloadable file payloads that
    /// [`hibernate_sessions`] can offload while preserving lightweight tab/tree UI state.
    pub fn has_hibernatable_payloads(&self, sid: &str, is_live: bool) -> bool {
        let Some(ws) = self.sessions.get(sid) else {
            return false;
        };
        (is_live && ws.has_evictable_image(|_| false))
            || ws.tables.keys().any(|p| can_evict_preview(ws, p))
            || ws.html.keys().any(|p| can_evict_preview(ws, p))
            || (is_live
                && ws.pdfs.iter().any(|(p, pdf)| {
                    pdf.has_bytes() && ws.is_evictable_owner(p) && !self.reads.running(sid, p)
                }))
            || (ws.diagram.has_any() && !diagram_owned_by_plugin(ws))
            || ws.code_paths.keys().any(|p| !ws.docs.contains_key(p))
            || !matches!(ws.search, crate::Search::Idle)
            || ws.docs.iter().any(|(path, doc)| {
                doc.has_cached_highlights()
                    || doc.has_find_slab()
                    || (is_live && can_evict_text_doc(&self.reads, sid, ws, path, doc, false))
            })
    }
}

/// Sweeps hidden [`FilesPane`] caches according to `mode`, protecting every currently visible
/// file tab, active-session media when the Files panel is visible, plugin `Workspace.OpenDocument`
/// handles, and active Find/selections, and never calls `host.files_mut()` when nothing in
/// `FilesPane` is evictable.
pub fn sweep_files(host: &mut dyn FilesHost, mode: FilesSweepMode) -> bool {
    let visible = host.visible_file_tabs();
    let files_visible = !visible.is_empty() || host.files_tree_shown_session().is_some();
    if mode == FilesSweepMode::ActiveClosed && files_visible {
        return false;
    }
    let mut trimmed = false;
    if crate::markdown::has_trimmable_cache() {
        crate::markdown::rest_trim_cache();
        trimmed = true;
    }
    let side_open = host.side_open();
    let is_live = host.is_live();
    let active_sid = host.active_session_id().map(str::to_owned);
    let doc_budget = if !files_visible {
        CLOSED_DOC_BUDGET
    } else {
        HIDDEN_DOC_BUDGET
    };

    let mut img_victims: Vec<(String, String)> = Vec::new();
    let mut preview_victims: Vec<(String, String)> = Vec::new();
    let mut hl_victims: Vec<(String, String)> = Vec::new();
    let mut pdf_victims: Vec<(String, String)> = Vec::new();
    let mut diagram_sessions: Vec<String> = Vec::new();
    let mut doc_victims: Vec<(String, String)> = Vec::new();

    {
        let pane = host.files();
        let script_pins = pane.mounted_script_pins.borrow();
        let is_pinned = |sid: &str, path: &str| {
            visible.iter().any(|(s, p)| s == sid && p == path)
                || (side_open && pane.mounted_image_pins.iter().any(|(s, p)| s == sid && p == path))
                || (active_sid.as_deref() == Some(sid)
                    && script_pins.iter().any(|(s, p)| s == sid && p == path))
        };
        let mut doc_total: usize = 0;
        let mut eligible_docs: Vec<(String, String, u64, usize)> = Vec::new();

        for (sid, ws) in &pane.sessions {
            let keep_active_media = files_visible && active_sid.as_deref() == Some(sid.as_str());
            let has_dir = is_live && host.session_directory(sid).is_some_and(|d| !d.is_empty());
            if is_live && !keep_active_media {
                for (path, img) in &ws.images {
                    if !img.has_error() && !is_pinned(sid, path) {
                        img_victims.push((sid.clone(), path.clone()));
                    }
                }
                for (path, pdf) in &ws.pdfs {
                    if pdf.has_bytes()
                        && ws.is_evictable_owner(path)
                        && !pane.reads.running(sid, path)
                        && !is_pinned(sid, path)
                        && crate::data::read_directory(host, sid, path).is_some()
                    {
                        pdf_victims.push((sid.clone(), path.clone()));
                    }
                }
            }
            for path in ws.tables.keys().chain(ws.html.keys()) {
                if can_evict_preview(ws, path) && !is_pinned(sid, path) {
                    preview_victims.push((sid.clone(), path.clone()));
                }
            }
            if ws.diagram.has_any() && !keep_active_media && !diagram_owned_by_plugin(ws) {
                diagram_sessions.push(sid.clone());
            }
            for (path, doc) in &ws.docs {
                if is_pinned(sid, path) {
                    continue;
                }
                if doc.has_cached_highlights() || doc.has_find_slab() {
                    hl_victims.push((sid.clone(), path.clone()));
                }
                if has_dir && can_evict_text_doc(&pane.reads, sid, ws, path, doc, keep_active_media) {
                    let bytes = doc
                        .resident_bytes()
                        .saturating_sub(doc.highlight_bytes())
                        .saturating_sub(doc.find_slab_bytes());
                    doc_total = doc_total.saturating_add(bytes);
                    let used = ws.doc_last_used.get(path).copied().unwrap_or(0);
                    eligible_docs.push((sid.clone(), path.clone(), used, bytes));
                }
            }
        }
        if doc_total > doc_budget {
            eligible_docs.sort_unstable_by_key(|(_, _, used, bytes)| {
                (*bytes < LARGE_DOC_THRESHOLD, *used)
            });
            for (sid, path, _, bytes) in eligible_docs {
                if doc_total <= doc_budget {
                    break;
                }
                doc_total = doc_total.saturating_sub(bytes);
                doc_victims.push((sid, path));
            }
        }
    }

    if img_victims.is_empty()
        && preview_victims.is_empty()
        && hl_victims.is_empty()
        && pdf_victims.is_empty()
        && diagram_sessions.is_empty()
        && doc_victims.is_empty()
    {
        return trimmed;
    }

    // Borrowed keys: the set is done before `doc_victims` is consumed below.
    let doc_victim_set: HashSet<(&str, &str)> = doc_victims.iter().map(|(s, p)| (s.as_str(), p.as_str())).collect();
    let mut dropped_pdfs: Vec<std::sync::Arc<[u8]>> = Vec::new();
    {
        let pane = host.files_mut();
        for (sid, path) in img_victims {
            if let Some(ws) = pane.sessions.get_mut(&sid) {
                ws.evict_image(&path);
            }
        }
        for sid in diagram_sessions {
            if let Some(ws) = pane.sessions.get_mut(&sid) {
                ws.diagram.clear_all();
                ws.diagram_find = Default::default();
            }
        }
        for (sid, path) in hl_victims {
            if doc_victim_set.contains(&(sid.as_str(), path.as_str())) {
                continue;
            }
            if let Some(doc) = pane.sessions.get_mut(&sid).and_then(|w| w.docs.get_mut(&path)) {
                doc.clear_highlights_off_ui();
                doc.drop_find_slab_off_ui();
            }
        }
        for (sid, path) in preview_victims {
            if doc_victim_set.contains(&(sid.as_str(), path.as_str())) {
                continue;
            }
            if let Some(ws) = pane.sessions.get_mut(&sid) {
                ws.evict_preview(&path);
            }
        }
        for (sid, path) in doc_victims {
            pane.reads.clear(&sid, &path);
            if let Some(ws) = pane.sessions.get_mut(&sid) {
                ws.evict_doc(&path);
            }
        }
        for (sid, path) in &pdf_victims {
            pane.reads.clear(sid, path);
            if let Some(bytes) = pane.sessions.get_mut(sid).and_then(|w| w.evict_pdf(path)) {
                dropped_pdfs.push(bytes);
            }
        }
        pane.maybe_drop_image_cache();
    }
    // Revoke loopback HTTP preview tokens BEFORE offloading `dropped_pdfs` so the final
    // `Arc<[u8]>` 1 -> 0 deallocation runs off the UI thread.
    for (sid, path) in pdf_victims {
        host.close_pdf_preview(&sid, &path);
    }
    if !dropped_pdfs.is_empty() {
        opencode_code_view::drop_off_ui(dropped_pdfs);
    }
    true
}

/// Evicts reloadable [`SessionFiles`] payloads (text docs, images, parsed tables/HTML, PDFs,
/// non-plugin diagrams, highlight/Find slabs, orphaned code-path checks, and filter search
/// results) for hibernated sessions off the UI thread while preserving lightweight tab/tree UI
/// state and any retained documents' Find state or Markdown links.
pub fn hibernate_sessions(host: &mut dyn FilesHost, sids: &[&str]) -> bool {
    if sids.is_empty() {
        return false;
    }
    let is_live = host.is_live();
    let dir_flags: Vec<(&str, bool)> = sids
        .iter()
        .map(|&sid| (sid, is_live && host.session_directory(sid).is_some_and(|d| !d.is_empty())))
        .collect();
    let pdf_candidates: Vec<(String, String)> = if is_live {
        let pane = host.files();
        let mut out = Vec::new();
        for &sid in sids {
            let Some(ws) = pane.sessions.get(sid) else { continue };
            for (path, pdf) in &ws.pdfs {
                if pdf.has_bytes()
                    && ws.is_evictable_owner(path)
                    && !pane.reads.running(sid, path)
                    && crate::data::read_directory(host, sid, path).is_some()
                {
                    out.push((sid.to_owned(), path.clone()));
                }
            }
        }
        out
    } else {
        Vec::new()
    };

    let mut closed_pdfs: Vec<(String, String)> = Vec::new();
    let mut dropped_pdfs: Vec<std::sync::Arc<[u8]>> = Vec::new();
    let mut dropped_code_paths = Vec::new();
    let mut dropped_searches = Vec::new();
    let mut evicted_any = false;

    {
        let pane = host.files_mut();
        {
            let FilesPane {
                sessions,
                reads,
                shown_visible,
                mounted_image_pins,
                mounted_script_pins,
                last_vis_stamp,
                ..
            } = pane;
            let vis_before = shown_visible.len();
            shown_visible.retain(|(s, _)| !sids.contains(&s.as_str()));
            if shown_visible.len() != vis_before {
                last_vis_stamp.set(None);
            }
            mounted_image_pins.retain(|(s, _)| !sids.contains(&s.as_str()));
            mounted_script_pins.borrow_mut().retain(|(s, _)| !sids.contains(&s.as_str()));

            for (sid, path) in pdf_candidates {
                reads.clear(&sid, &path);
                if let Some(bytes) = sessions.get_mut(&sid).and_then(|w| w.evict_pdf(&path)) {
                    dropped_pdfs.push(bytes);
                    closed_pdfs.push((sid, path));
                    evicted_any = true;
                }
            }

            for &(sid, has_dir) in &dir_flags {
                let Some(ws) = sessions.get_mut(sid) else {
                    continue;
                };
                if is_live {
                    evicted_any |= ws.evict_hidden_images(|_| false);
                }
                if ws.diagram.has_any() && !diagram_owned_by_plugin(ws) {
                    ws.diagram.clear_all();
                    ws.diagram_find = Default::default();
                    evicted_any = true;
                }
                if has_dir {
                    let doc_paths: Vec<String> = ws
                        .docs
                        .iter()
                        .filter(|(p, doc)| can_evict_text_doc(reads, sid, ws, p, doc, false))
                        .map(|(p, _)| p.clone())
                        .collect();
                    for path in doc_paths {
                        reads.clear(sid, &path);
                        evicted_any |= ws.evict_doc(&path);
                    }
                }
                for doc in ws.docs.values_mut() {
                    if doc.has_cached_highlights() || doc.has_find_slab() {
                        doc.clear_highlights_off_ui();
                        doc.drop_find_slab_off_ui();
                        evicted_any = true;
                    }
                }
                let preview_paths: Vec<String> = ws
                    .tables
                    .keys()
                    .chain(ws.html.keys())
                    .filter(|p| can_evict_preview(ws, p))
                    .cloned()
                    .collect();
                for path in preview_paths {
                    evicted_any |= ws.evict_preview(&path);
                }
                let stale_cp: Vec<String> = ws
                    .code_paths
                    .keys()
                    .filter(|p| !ws.docs.contains_key(*p))
                    .cloned()
                    .collect();
                for path in stale_cp {
                    if let Some(cp) = ws.code_paths.remove(&path) {
                        dropped_code_paths.push(cp);
                        evicted_any = true;
                    }
                }
                crate::shrink_if_empty(&mut ws.code_paths);
                if !matches!(ws.search, crate::Search::Idle) {
                    dropped_searches.push(std::mem::take(&mut ws.search));
                    evicted_any = true;
                }
            }
        }
        pane.maybe_drop_image_cache();
    }
    // Revoke loopback HTTP preview tokens BEFORE offloading `dropped_pdfs` so the final
    // `Arc<[u8]>` 1 -> 0 deallocation runs off the UI thread.
    for (sid, path) in closed_pdfs {
        host.close_pdf_preview(&sid, &path);
    }
    if !dropped_pdfs.is_empty() || !dropped_code_paths.is_empty() || !dropped_searches.is_empty() {
        opencode_code_view::drop_off_ui((dropped_pdfs, dropped_code_paths, dropped_searches));
    }
    if crate::markdown::has_trimmable_cache() {
        crate::markdown::rest_trim_cache();
        evicted_any = true;
    }
    evicted_any
}
