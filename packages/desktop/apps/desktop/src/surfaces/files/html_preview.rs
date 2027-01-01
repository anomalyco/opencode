//! Inline browser preview for HTML files in the Files viewer.
//!
//! On native desktop, this keeps hidden isolated `oc-preview://` browser tabs for open non-virtual
//! HTML file tabs (both inside and outside the session folder), binds them to the session server,
//! and mounts their CEF surfaces directly in the file viewer without creating side-panel browser
//! tabs. When the browser engine is unavailable, installing, or fails to load, it renders an
//! explicit status card with a `View source` action rather than falling back to stripped text.

use std::collections::HashMap;

use opencode_kernel::Slot;
use opencode_ui::palette::Pal;
use rune::{El, Tx};
#[cfg(not(target_arch = "wasm32"))]
mod view;

use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::files::FilesHost;
#[cfg(not(target_arch = "wasm32"))]
use crate::surfaces::browser::preview::PreviewTarget;
#[cfg(not(target_arch = "wasm32"))]
use browser_pane::EngineStatus;

pub(crate) static HTML_PREVIEWS: Slot<HtmlPreviews> = Slot::new();

#[derive(Default)]
pub struct HtmlPreviews {
    entries: HashMap<(String, String), HtmlPreviewEntry>,
    tab_to_file: HashMap<u64, (String, String)>,
    focused_tab: Option<u64>,
    rev: u64,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum HtmlPreviewPhase {
    /// Entry registered, hidden preview tab not opened yet.
    Spawning,
    /// Hidden browser tab attached to this file tab.
    Attached {
        tab_id: u64,
        last_loading: bool,
        last_load_error: Option<String>,
        last_refusal: Option<String>,
    },
    /// Path resolution refused this live preview; terminal until the file tab closes.
    Refused(&'static str),
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct HtmlPreviewEntry {
    phase: HtmlPreviewPhase,
    doc_rev: u64,
}

impl HtmlPreviewEntry {
    #[cfg(not(target_arch = "wasm32"))]
    fn tab_id(&self) -> Option<u64> {
        match self.phase {
            HtmlPreviewPhase::Attached { tab_id, .. } => Some(tab_id),
            HtmlPreviewPhase::Spawning | HtmlPreviewPhase::Refused(_) => None,
        }
    }

    #[cfg(feature = "perf-monitor")]
    fn error(&self) -> Option<&str> {
        match self.phase {
            HtmlPreviewPhase::Refused(code) => Some(code),
            HtmlPreviewPhase::Spawning | HtmlPreviewPhase::Attached { .. } => None,
        }
    }
}

impl HtmlPreviews {
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = self
            .entries
            .capacity()
            .saturating_mul(std::mem::size_of::<((String, String), HtmlPreviewEntry)>() + 1)
            .saturating_add(
                self.tab_to_file
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(u64, (String, String))>() + 1),
            );
        for ((sid, path), entry) in &self.entries {
            total = total
                .saturating_add(sid.capacity())
                .saturating_add(path.capacity())
                .saturating_add(entry.error().map_or(0, str::len));
        }
        for (sid, path) in self.tab_to_file.values() {
            total = total.saturating_add(sid.capacity()).saturating_add(path.capacity());
        }
        total
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn surface_key(sid: &str, path: &str) -> String {
    ["files-html-browser-", sid, "-", path].concat()
}

#[cfg(not(target_arch = "wasm32"))]
fn can_open_preview(app: &App) -> bool {
    if app.use_mock_browser() || !app.browser_preview_supported() {
        return false;
    }
    !matches!(
        rune::Tracked::untracked(&app.workspace_panes.browser).host.status(),
        EngineStatus::Unsupported | EngineStatus::Failed(_)
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn doc_rev(app: &App, sid: &str, path: &str) -> u64 {
    app.files()
        .sessions
        .get(sid)
        .and_then(|ws| ws.docs.get(path))
        .map_or(0, |d| d.rev)
}

#[cfg(not(target_arch = "wasm32"))]
fn is_rendered_html(app: &App, sid: &str, path: &str) -> bool {
    crate::files::html::is_html_path(path)
        && !crate::files::data::is_virtual(path)
        && app
            .kernel
            .slots
            .try_untracked(&crate::files::FILES)
            .and_then(|files| files.sessions.get(sid))
            .is_some_and(|ws| crate::files::markdown::shows_rendered(ws, path))
}

/// Returns `true` when no inline HTML browser preview entry exists.
pub fn is_empty(app: &App) -> bool {
    app.kernel
        .slots
        .try_untracked(&HTML_PREVIEWS)
        .is_none_or(|p| p.entries.is_empty())
}

/// Whether the inline browser preview owns rendering for `path` (instead of the static
/// `html::Page` reader used on `wasm32`, mock-browser fixtures, and virtual files).
pub fn handles_path(app: &App, path: &str) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, path);
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::files::html::is_html_path(path)
            && !app.use_mock_browser()
            && !crate::files::data::is_virtual(path)
    }
}

/// Whether `tab_id` belongs to an inline Files-pane HTML preview (hidden from user browser tabs).
pub fn is_html_tab(app: &App, tab_id: u64) -> bool {
    app.kernel
        .slots
        .try_untracked(&HTML_PREVIEWS)
        .is_some_and(|p| p.tab_to_file.contains_key(&tab_id))
}

/// Browser tab IDs for inline HTML previews currently visible in an open file pane (or loading).
pub fn active_visible_tab_ids(app: &App) -> Vec<u64> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        Vec::new()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(previews) = app.kernel.slots.try_untracked(&HTML_PREVIEWS) else {
            return Vec::new();
        };
        if previews.entries.is_empty() {
            return Vec::new();
        }
        let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
        let mut out = Vec::new();
        for entry in previews.entries.values() {
            if let Some(tid) = entry.tab_id()
                && host.tab(tid).is_some_and(|t| t.loading)
                && !out.contains(&tid)
            {
                out.push(tid);
            }
        }
        let parent_visible = !app.window.hidden
            && !rune::Tracked::untracked(&app.workspace_panes.browser)
                .visibility
                .window
                .is_hidden()
            && !app.settings_open();
        if !parent_visible {
            return out;
        }
        for (sid, path) in app.visible_file_tabs() {
            if !is_rendered_html(app, &sid, &path) {
                continue;
            }
            if let Some(entry) = previews.entries.get(&(sid, path))
                && let Some(tid) = entry.tab_id()
                && host.tab(tid).is_some()
                && !out.contains(&tid)
            {
                out.push(tid);
            }
        }
        out
    }
}

/// Handles an engine-initiated tab close for an inline HTML preview tab.
pub fn on_engine_tab_closed(app: &mut App, tab_id: u64) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, tab_id);
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(key) = app
            .kernel
            .slots
            .get_mut(&HTML_PREVIEWS)
            .tab_to_file
            .remove(&tab_id)
        else {
            return false;
        };
        app.revoke_preview_binding(tab_id);
        let previews = app.kernel.slots.get_mut(&HTML_PREVIEWS);
        if let Some(entry) = previews.entries.get_mut(&key) {
            entry.phase = HtmlPreviewPhase::Spawning;
        }
        if previews.focused_tab == Some(tab_id) {
            previews.focused_tab = None;
        }
        previews.rev = previews.rev.wrapping_add(1);
        crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
        true
    }
}

/// Closes every inline HTML browser preview (window close/quit).
pub fn close_all(app: &mut App) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if is_empty(app) {
            return;
        }
        let entries = std::mem::take(&mut app.kernel.slots.get_mut(&HTML_PREVIEWS).entries);
        {
            let previews = app.kernel.slots.get_mut(&HTML_PREVIEWS);
            previews.tab_to_file.clear();
            previews.focused_tab = None;
            previews.rev = previews.rev.wrapping_add(1);
        }
        for entry in entries.into_values() {
            if let Some(tid) = entry.tab_id() {
                app.revoke_preview_binding(tid);
                if app.workspace_panes.browser.host.tab(tid).is_some() {
                    app.workspace_panes.browser.host.close_tab(tid);
                }
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
    }
}

/// Forwards IME input to the currently focused inline HTML preview surface.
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
            .try_untracked(&HTML_PREVIEWS)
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

#[cfg(not(target_arch = "wasm32"))]
fn desired_keys(app: &App) -> Vec<(String, String)> {
    let active_sid = app.active_session_id().map(str::to_owned);
    let mut desired: Vec<(String, String)> = app
        .all_open_file_tabs()
        .into_iter()
        .filter(|(sid, path)| {
            active_sid.as_deref().is_none_or(|active| active == sid)
                // Only a rendered, non-virtual HTML preview (not forced source from an
                // agent/plugin open) may start a live script-running browser preview.
                && is_rendered_html(app, sid, path)
        })
        .collect();
    desired.sort();
    desired.dedup();
    desired
}

/// Whether `files.poll` must keep running for inline HTML browser previews.
pub fn has_pending_work(app: &App) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let can_open = can_open_preview(app);
        let Some(previews) = app.kernel.slots.try_untracked(&HTML_PREVIEWS) else {
            return false;
        };
        if previews.entries.is_empty() {
            return can_open && !desired_keys(app).is_empty();
        }
        if !can_open {
            return true;
        }
        let desired = desired_keys(app);
        let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
        for (key, entry) in &previews.entries {
            if !desired.contains(key) {
                return true;
            }
            match &entry.phase {
                HtmlPreviewPhase::Spawning => return true,
                HtmlPreviewPhase::Refused(_) => {}
                HtmlPreviewPhase::Attached { tab_id, last_loading, last_load_error, last_refusal } => {
                    let Some(tab) = host.tab(*tab_id) else { return true };
                    if tab.loading
                        || *last_loading
                        || tab.load_error != *last_load_error
                        || tab.refusal != *last_refusal
                        || doc_rev(app, &key.0, &key.1) != entry.doc_rev
                    {
                        return true;
                    }
                }
            }
        }
        desired.iter().any(|key| !previews.entries.contains_key(key))
    }
}

/// Closes the inline HTML preview for `(sid, path)` (for example when its file tab closes).
pub fn close_preview(app: &mut App, sid: &str, path: &str) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if is_empty(app) {
            return;
        }
        let Some(entry) = app
            .kernel
            .slots
            .get_mut(&HTML_PREVIEWS)
            .entries
            .remove(&(sid.to_owned(), path.to_owned()))
        else {
            return;
        };
        cleanup_entry(app, entry);
        let previews = app.kernel.slots.get_mut(&HTML_PREVIEWS);
        previews.rev = previews.rev.wrapping_add(1);
        app.sync_visible_browser_tabs();
        crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, sid, path);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn cleanup_entry(app: &mut App, entry: HtmlPreviewEntry) {
    let Some(tid) = entry.tab_id() else {
        return;
    };
    app.revoke_preview_binding(tid);
    {
        let previews = app.kernel.slots.get_mut(&HTML_PREVIEWS);
        previews.tab_to_file.remove(&tid);
        if previews.focused_tab == Some(tid) {
            previews.focused_tab = None;
        }
    }
    if app.workspace_panes.browser.host.tab(tid).is_some() {
        app.workspace_panes.browser.host.close_tab(tid);
    }
}

/// Per-frame poll keeping hidden browser preview tabs in sync with open HTML file tabs.
pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, tx);
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let can_open = can_open_preview(app);
        let desired = desired_keys(app);
        let mut close_keys: Vec<(String, String)> = Vec::new();
        let mut new_keys: Vec<((String, String), u64)> = Vec::new();
        let mut spawn_keys: Vec<(String, String)> = Vec::new();
        let mut reload: Vec<(u64, (String, String), u64)> = Vec::new();
        let mut snapshots_changed = false;
        {
            let previews = app.kernel.slots.untracked(&HTML_PREVIEWS);
            let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
            if previews.entries.is_empty() && (!can_open || desired.is_empty()) {
                return false;
            }
            for (key, entry) in &previews.entries {
                if !can_open || !desired.contains(key) {
                    close_keys.push(key.clone());
                    continue;
                }
                match &entry.phase {
                    HtmlPreviewPhase::Spawning => spawn_keys.push(key.clone()),
                    HtmlPreviewPhase::Refused(_) => {}
                    HtmlPreviewPhase::Attached { tab_id, last_loading, last_load_error, last_refusal } => {
                        if let Some(tab) = host.tab(*tab_id) {
                            let rev = doc_rev(app, &key.0, &key.1);
                            if rev != entry.doc_rev {
                                reload.push((*tab_id, key.clone(), rev));
                            }
                            if tab.loading != *last_loading
                                || tab.load_error != *last_load_error
                                || tab.refusal != *last_refusal
                            {
                                snapshots_changed = true;
                            }
                        } else {
                            close_keys.push(key.clone());
                        }
                    }
                }
            }
            if can_open {
                for key in &desired {
                    if !previews.entries.contains_key(key) && !new_keys.iter().any(|(k, _)| k == key) {
                        new_keys.push((key.clone(), doc_rev(app, &key.0, &key.1)));
                    }
                }
            }
        }
        if close_keys.is_empty()
            && new_keys.is_empty()
            && spawn_keys.is_empty()
            && reload.is_empty()
            && !snapshots_changed
        {
            return false;
        }
        for key in close_keys {
            if let Some(entry) = app.kernel.slots.get_mut(&HTML_PREVIEWS).entries.remove(&key) {
                cleanup_entry(app, entry);
            }
        }
        for (key, rev) in new_keys {
            app.kernel.slots.get_mut(&HTML_PREVIEWS).entries.insert(
                key.clone(),
                HtmlPreviewEntry { phase: HtmlPreviewPhase::Spawning, doc_rev: rev },
            );
            spawn_keys.push(key);
        }
        for (tid, key, rev) in reload {
            if app.workspace_panes.browser.host.tab(tid).is_some() {
                app.workspace_panes.browser.host.reload(tid);
            }
            if let Some(entry) = app
                .kernel
                .slots
                .get_mut(&HTML_PREVIEWS)
                .entries
                .get_mut(&key)
            {
                entry.doc_rev = rev;
            }
        }
        for key in spawn_keys {
            let target = if crate::files::data::is_outside(&key.1) {
                app.resolve_outside_html_target(&key.0, &key.1)
            } else {
                app.resolve_workspace_file_target(&key.0, &key.1, false)
            };
            let phase = match target {
                PreviewTarget::Preview { display_url, spec } => {
                    let prev_focused = app
                        .workspace_panes
                        .browser
                        .host
                        .focused_tab_id()
                        .filter(|&id| {
                            !crate::plugin_host::native::embeds::is_embed_tab(app, id)
                        });
                    let tab_id = app
                        .workspace_panes
                        .browser
                        .host
                        .open_preview_tab(&display_url, spec, false);
                    if let Some(prev) = prev_focused {
                        app.workspace_panes.browser.host.focus_tab(prev);
                    }
                    app.bind_preview_tab_for(tab_id, None, Some(&key.0));
                    HtmlPreviewPhase::Attached {
                        tab_id,
                        last_loading: true,
                        last_load_error: None,
                        last_refusal: None,
                    }
                }
                PreviewTarget::Refused(code) => HtmlPreviewPhase::Refused(code),
                PreviewTarget::NotPreview => HtmlPreviewPhase::Refused("browser.address.workspace"),
            };
            let previews = app.kernel.slots.get_mut(&HTML_PREVIEWS);
            if let HtmlPreviewPhase::Attached { tab_id, .. } = phase {
                previews.tab_to_file.insert(tab_id, key.clone());
            }
            if let Some(entry) = previews.entries.get_mut(&key) {
                entry.phase = phase;
            }
        }
        {
            let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
            let previews = app.kernel.slots.get_mut(&HTML_PREVIEWS);
            for entry in previews.entries.values_mut() {
                if let HtmlPreviewPhase::Attached { tab_id, last_loading, last_load_error, last_refusal } = &mut entry.phase
                    && let Some(tab) = host.tab(*tab_id)
                {
                    *last_loading = tab.loading;
                    *last_load_error = tab.load_error.clone();
                    *last_refusal = tab.refusal.clone();
                }
            }
            previews.rev = previews.rev.wrapping_add(1);
        }
        app.sync_visible_browser_tabs();
        crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
        tx.instant();
        true
    }
}

/// Version stamp mixed into `Dep::FilesDoc` so the file viewer swaps between the static fallback
/// and the live browser surface as the engine/tab state changes.
pub fn doc_version_stamp(app: &App, sid: &str, path: &str) -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, sid, path);
        0
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !crate::files::html::is_html_path(path) {
            return 0;
        }
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let browser = rune::Tracked::untracked(&app.workspace_panes.browser);
        browser.host.status_seq().hash(&mut h);
        if let Some(previews) = app.kernel.slots.try_untracked(&HTML_PREVIEWS)
            && let Some(entry) = previews.entries.get(&(sid.to_owned(), path.to_owned()))
        {
            entry.doc_rev.hash(&mut h);
            match &entry.phase {
                HtmlPreviewPhase::Spawning => 0u8.hash(&mut h),
                HtmlPreviewPhase::Refused(code) => (2u8, code).hash(&mut h),
                HtmlPreviewPhase::Attached { tab_id, last_loading, last_load_error, last_refusal } => {
                    (1u8, tab_id, last_loading, last_load_error.as_deref(), last_refusal.as_deref()).hash(&mut h);
                    if let Some(tab) = browser.host.tab(*tab_id) {
                        (tab.loading, tab.load_error.as_deref(), tab.refusal.as_deref()).hash(&mut h);
                    }
                    browser
                        .host
                        .surface_ime_stamp(&surface_key(sid, path), *tab_id)
                        .hash(&mut h);
                }
            }
        }
        h.finish()
    }
}

/// Host-provided live browser surface (or engine status/error card) for HTML file `(sid, path)`,
/// mounted inside the Files viewer.
pub fn view(app: &App, p: &Pal, sid: &str, path: &str) -> Option<El> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, p, sid, path);
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        view::view(app, p, sid, path)
    }
}
