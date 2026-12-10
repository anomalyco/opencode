//! Active, maintenance, and full-rest trim helpers for `FilesPane`, `TurnDiffs`, and
//! `session-view` TLS caches, factored out of `maintenance.rs` to stay well under file-size caps.

use std::collections::HashSet;

use rune::Tracked;

use super::maintenance::SweepMode;
use crate::{App, Route, Source};

/// Sweeps hidden `FilesPane` caches using a fast untracked pre-check so clean windows never bump
/// `FILES` or allocate.
pub(super) fn prune_files(s: &mut App, mode: SweepMode) {
    let files_mode = match mode {
        SweepMode::Active => crate::files::FilesSweepMode::ActiveClosed,
        SweepMode::Maintenance => crate::files::FilesSweepMode::Maintenance,
        SweepMode::FullRest => crate::files::FilesSweepMode::FullRest,
    };
    let should_sweep = match s.kernel.slots.try_untracked(&crate::files::FILES) {
        Some(pane) if !pane.sessions.is_empty() => {
            let files_visible = s.files_visible();
            let active_sid = match Tracked::untracked(&s.route) {
                Route::Session { id, .. } => Some(id.as_str()),
                _ => None,
            };
            let is_live = matches!(*Tracked::untracked(&s.source), Source::Live { .. });
            pane.has_prunable_files(files_mode, files_visible, active_sid, is_live)
        }
        _ => {
            if crate::files::markdown::has_trimmable_cache() {
                crate::files::markdown::rest_trim_cache();
            }
            false
        }
    };
    if should_sweep {
        let _ = crate::files::sweep_files(s, files_mode);
    }
}

/// Trims cold `TurnDiffs` entries after an untracked `has_trimmable` pre-check so clean windows
/// never bump `Tracked<TurnDiffs>`.
pub(super) fn trim_turn_diffs(s: &mut App, mode: SweepMode) {
    let full_rest = mode == SweepMode::FullRest;
    let active_sid = match Tracked::untracked(&s.route) {
        Route::Session { id, .. } => Some(id.as_str()),
        _ => None,
    };
    if Tracked::untracked(&s.turn_diffs).has_trimmable(active_sid, full_rest) {
        let active_owned = active_sid.map(str::to_owned);
        s.turn_diffs.trim_cold(active_owned.as_deref(), full_rest);
    }
}

/// Active 30-second UI-thread TLS trim: retains `session-view` timeline caches and execute-code
/// `VIEWABLE` sets against all open tabs, kept sessions, and sibling windows (preserving 0 ms tab
/// switches and keeping visible active tool diffs warm).
pub(super) fn trim_session_view_tls_active(s: &App, kept_ids: &HashSet<String>) {
    let win_id = &Tracked::untracked(&s.window).id;
    if crate::windows::any_other_window_unreported(win_id) {
        return;
    }
    let mut kept_open: Vec<String> = kept_ids.iter().cloned().collect();
    for t in Tracked::untracked(&s.tabs) {
        if !t.is_draft() {
            kept_open.push(t.id.clone());
        }
    }
    if let Route::Session { id, .. } = Tracked::untracked(&s.route) {
        kept_open.push(id.clone());
    }
    if let Some(o) = Tracked::untracked(&s.opening) {
        kept_open.push(o.id.clone());
        if let Route::Session { id, .. } = &o.from {
            kept_open.push(id.clone());
        }
    }
    kept_open.extend(Tracked::untracked(&s.running).iter().cloned());
    kept_open.extend(crate::windows::other_windows_all_shown(win_id));
    kept_open.sort_unstable();
    kept_open.dedup();
    let kept_open_refs: Vec<&str> = kept_open.iter().map(String::as_str).collect();
    session_view::trim_caches_active(&kept_open_refs);
}
