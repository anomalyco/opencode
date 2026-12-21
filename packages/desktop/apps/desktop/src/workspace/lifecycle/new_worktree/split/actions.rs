//! Unloaded and pending UI request, dismissal, retry, and overlay-predicate entrypoints for
//! `#[rune::split("workspace_tools")]` (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use opencode_feature_workspace_tools::new_worktree::TriggerBranch;
use opencode_kernel::{AppOverlays, OverlayEntry, OverlayEvent, OverlayKind};
use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use rune::{Cx, El, Key, KeyEvent, Tracked, Tx};
use session_view::palette::Pal;

use super::lazy::{
    is_slot_stale, mark_stale, request_load_inner, restore_phase_if_idle, schedule_if_eligible,
    schedule_poll_now,
};
use super::modal::{
    BROWSE_BUTTON_KEYS, PICKER_BUTTON_KEYS, render_branch_picker, render_browse,
    render_unloaded_trigger,
};
use super::pending::{
    BRANCH_TRIGGER, BrowseRequest, PendingBranchPicker, PendingBrowse, PendingCycle, ServerOrigin,
    StaleBranchPicker, StaleBrowse, UiOrigin, WORKTREE_PICKER_OVERLAY_ID, branch_picker_valid,
    browse_valid, consumes_pending_key, is_settings_open, ui_blocked,
};
use super::{WORKSPACE_TOOLS_SPLIT, ready_module};
use crate::new_worktree::NEW_WORKTREE;
use crate::surfaces::split::{LoadPhase, toast_load_failure};
use crate::view::home::browse;
use crate::{App, Route};

const SURFACE_NAME: &str = "workspace tools";

/// Pushes a pending overlay entry whose `dismiss_on_escape` starts `false` when blocked by
/// Settings or a permission/question dock so `escape::key` cannot pop it before the dock or
/// Settings handles Escape.
pub(crate) fn push_pending_overlay(s: &mut App, id: &'static str, return_focus: Option<String>) {
    let mut entry = OverlayEntry::new(id, OverlayKind::Dialog);
    if let Some(focus) = return_focus {
        entry = entry.with_return_focus(focus);
    }
    entry.dismiss_on_escape = !ui_blocked(s);
    let _effects = s.kernel.step_overlay(OverlayEvent::Push(entry));
}

/// Keeps a topmost pending overlay's `dismiss_on_escape` aligned with `!ui_blocked(s)` without
/// reordering overlays beneath another topmost dialog or dropping its saved `return_focus`.
pub(crate) fn sync_overlay_escape(s: &mut App, id: &'static str) {
    let allow = !ui_blocked(s);
    if s.kernel.overlays.top().is_some_and(|top| top.id == id && top.dismiss_on_escape != allow) {
        let mut entry = OverlayEntry::new(id, OverlayKind::Dialog);
        entry.dismiss_on_escape = allow;
        let _effects = s.kernel.step_overlay(OverlayEvent::Push(entry));
    }
}

pub(super) fn maybe_schedule_escape_sync(s: &App, id: &'static str, blocked: bool) {
    if s.kernel.overlays.top().is_some_and(|top| top.id == id && top.dismiss_on_escape == blocked) {
        schedule_poll_now(s);
    }
}

pub(super) fn request_cycle_location(s: &mut App, ev: &KeyEvent, tx: &mut Tx) {
    let draft_id = match Tracked::untracked(&s.route) { Route::Draft(id) => id.clone(), _ => return };
    let active_key = s.checkout.active_untracked().clone();
    let Some(server_origin) = ServerOrigin::capture_for(s, &active_key) else { return };
    let Some(ui) = UiOrigin::capture_active(s) else { return };
    let stale = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
        if is_slot_stale(st) {
            let _changed = mark_stale(st);
            true
        } else {
            st.lazy.pending_cycle = Some(PendingCycle { ui, server_origin, draft_id, event: Box::new(ev.clone()) });
            false
        }
    };
    s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    if stale {
        toast_load_failure(s, SURFACE_NAME, true);
    } else {
        request_load_inner(s, true, true, Some(tx));
    }
}

pub(in super::super) fn request_branch_picker(s: &mut App, tx: &mut Tx) {
    let draft_id = match Tracked::untracked(&s.route) { Route::Draft(id) => id.clone(), _ => return };
    let active_key = s.checkout.active_untracked().clone();
    let Some(server_origin) = ServerOrigin::capture_for(s, &active_key) else { return };
    let Some(ui) = UiOrigin::capture_active(s) else { return };
    let composer_focused = Tracked::untracked(&s.composer).focused;
    let (is_stale, prev_open) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
        let prev_open = st.lazy.has_branch_picker();
        let prev_restore = st
            .lazy
            .pending_branch_picker
            .as_ref()
            .map(|p| p.restore_composer)
            .or_else(|| st.lazy.stale_branch_picker.as_ref().map(|p| p.restore_composer))
            .unwrap_or(false);
        let restore_composer = composer_focused || prev_restore;
        st.lazy.pending_branch_picker = None;
        st.lazy.stale_branch_picker = None;
        if is_slot_stale(st) {
            let _changed = mark_stale(st);
            st.lazy.stale_branch_picker = Some(StaleBranchPicker { ui, restore_composer });
            (true, prev_open)
        } else {
            st.lazy.pending_branch_picker = Some(PendingBranchPicker { ui, server_origin, draft_id, restore_composer });
            (false, prev_open)
        }
    };
    if composer_focused {
        s.composer.focused = false;
    }
    tx.instant();
    s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    if !prev_open {
        push_pending_overlay(s, WORKTREE_PICKER_OVERLAY_ID, Some(BRANCH_TRIGGER.to_owned()));
    }
    if is_stale {
        if !prev_open {
            toast_load_failure(s, "branch picker", true);
        }
    } else {
        request_load_inner(s, true, true, Some(tx));
    }
}

pub(super) fn toggle_branch_picker(s: &mut App, tx: &mut Tx) {
    if let Some(m) = ready_module(s) {
        if s.kernel.slots.get(&NEW_WORKTREE).picker.is_open() {
            (m.close_branch_picker)(s, tx);
        } else {
            (m.open_branch_picker)(s, tx);
        }
        return;
    }
    let open = s.kernel.slots.try_untracked(&WORKSPACE_TOOLS_SPLIT).is_some_and(|st| st.lazy.has_branch_picker());
    if open {
        dismiss_branch_picker(s, true, tx);
    } else {
        request_branch_picker(s, tx);
    }
}

pub(in super::super) fn dismiss_branch_picker(s: &mut App, restore: bool, tx: &mut Tx) {
    let removed = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_TOOLS_SPLIT).and_then(|st| {
        let pending = st.lazy.pending_branch_picker.take().map(|p| p.restore_composer);
        let stale = st.lazy.stale_branch_picker.take().map(|p| p.restore_composer);
        let restore_composer = pending.or(stale)?;
        restore_phase_if_idle(st);
        Some(restore_composer)
    });
    let Some(restore_composer) = removed else { return };
    tx.instant();
    s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    AppOverlays::on_overlay_closed(s, WORKTREE_PICKER_OVERLAY_ID);
    if restore && restore_composer && s.fixture_run.stage.is_none() && s.has_composer() {
        s.composer.focused = true;
    }
    schedule_if_eligible(s);
}

pub(in super::super) fn dismiss_branch_picker_overlay(s: &mut App, tx: &mut Tx) {
    dismiss_branch_picker(s, true, tx);
}

pub(super) fn retry_branch_picker(s: &mut App, tx: &mut Tx) {
    let valid = s
        .kernel
        .slots
        .try_untracked(&WORKSPACE_TOOLS_SPLIT)
        .and_then(|st| st.lazy.pending_branch_picker.as_ref())
        .is_some_and(|p| branch_picker_valid(s, p, false));
    if valid {
        request_load_inner(s, true, true, Some(tx));
    } else {
        dismiss_branch_picker(s, true, tx);
    }
}

pub(super) fn is_branch_picker_pending_open(s: &App) -> bool {
    !is_settings_open(s, true)
        && !s.dock_shown()
        && s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT).lazy.check_branch_picker(s, true) == Some(true)
}

pub(in super::super) fn is_branch_picker_overlay_open(s: &App) -> bool {
    let blocked = is_settings_open(s, true) || s.dock_shown();
    let st = s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT);
    if st.lazy.has_branch_picker() {
        maybe_schedule_escape_sync(s, WORKTREE_PICKER_OVERLAY_ID, blocked);
    }
    if blocked {
        return false;
    }
    if let Some(valid) = st.lazy.check_branch_picker(s, true) {
        if !valid {
            schedule_poll_now(s);
            return false;
        }
        if st.phase != LoadPhase::Initialized && st.slot.value().is_some() {
            schedule_poll_now(s);
        } else if st.phase == LoadPhase::Initialized {
            schedule_if_eligible(s);
        }
        return true;
    }
    st.phase == LoadPhase::Initialized && s.kernel.slots.get(&NEW_WORKTREE).picker.is_open()
}

pub(in super::super) fn branch_picker_pending_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if is_settings_open(s, false) || s.dock_shown() {
        if s.kernel.slots.try_untracked(&WORKSPACE_TOOLS_SPLIT).is_some_and(|st| st.lazy.has_branch_picker()) {
            sync_overlay_escape(s, WORKTREE_PICKER_OVERLAY_ID);
        }
        return false;
    }
    let Some(valid) = s
        .kernel
        .slots
        .try_untracked(&WORKSPACE_TOOLS_SPLIT)
        .and_then(|st| st.lazy.check_branch_picker(s, false))
    else {
        return false;
    };
    if ev.key == Key::Escape {
        dismiss_branch_picker(s, true, tx);
        return valid;
    }
    valid && consumes_pending_key(ev, tx, PICKER_BUTTON_KEYS)
}

pub(in super::super) fn unloaded_trigger(s: &App, p: &Pal, current: TriggerBranch<'_>) -> El {
    render_unloaded_trigger(s, p, current)
}

pub(in super::super) fn pending_branch_picker_view(s: &App, p: &Pal) -> Option<[El; 2]> {
    render_branch_picker(s, p)
}

fn install_browse(
    s: &mut App,
    ui: Box<UiOrigin>,
    request: BrowseRequest,
    was_open: bool,
    temp_swapped: bool,
    tx: &mut Tx,
) {
    let is_stale = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
        st.lazy.pending_browse = None;
        st.lazy.stale_browse = None;
        if is_slot_stale(st) {
            let _changed = mark_stale(st);
            st.lazy.stale_browse = Some(StaleBrowse { ui });
            true
        } else {
            st.lazy.pending_browse = Some(PendingBrowse { ui, request });
            false
        }
    };
    s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    if is_stale {
        if !was_open {
            toast_load_failure(s, "project browser", true);
        }
    } else {
        request_load_inner(s, true, true, (!temp_swapped).then_some(tx));
    }
}

pub(crate) fn request_browse_open(s: &mut App, tx: &mut Tx) {
    let Some((ui, temp_swapped)) = UiOrigin::capture_for_browse(s) else { return };
    let was_open = browse::begin_unloaded_projects(s, tx);
    install_browse(s, ui, BrowseRequest::Projects, was_open, temp_swapped, tx);
}

pub(crate) fn request_browse_history(s: &mut App, key: &ServerKey, project: &Project, tx: &mut Tx) {
    let Some(server_origin) = ServerOrigin::capture_for(s, key) else { return };
    let Some((ui, temp_swapped)) = UiOrigin::capture_for_browse(s) else { return };
    let was_open = browse::begin_unloaded_history(s, key, project, tx);
    let request = BrowseRequest::History { server_origin, server: key.clone(), project: project.clone() };
    install_browse(s, ui, request, was_open, temp_swapped, tx);
}

pub(crate) fn cancel_pending_browse(s: &mut App) {
    let cleared = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_TOOLS_SPLIT).is_some_and(|st| {
        let had = st.lazy.pending_browse.take().is_some() | st.lazy.stale_browse.take().is_some();
        if had {
            restore_phase_if_idle(st);
        }
        had
    });
    if cleared {
        s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
        schedule_if_eligible(s);
    }
}

pub(crate) fn has_pending_browse(s: &App) -> bool {
    s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT).lazy.has_browse()
}

pub(super) fn retry_browse(s: &mut App, tx: &mut Tx) {
    let valid = s
        .kernel
        .slots
        .try_untracked(&WORKSPACE_TOOLS_SPLIT)
        .and_then(|st| st.lazy.pending_browse.as_ref())
        .is_some_and(|p| browse_valid(s, p, false));
    if valid {
        request_load_inner(s, true, true, Some(tx));
    } else {
        browse::close(s, tx);
    }
}

pub(crate) fn browse_pending_key(ev: &KeyEvent, tx: &Tx) -> bool {
    consumes_pending_key(ev, tx, BROWSE_BUTTON_KEYS)
}

pub(crate) fn pending_browse_view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    render_browse(s, p, cx)
}
