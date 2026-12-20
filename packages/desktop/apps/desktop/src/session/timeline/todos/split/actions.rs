//! Unloaded interaction handlers for `tab_preview`, `todos`, and `tool_open` while
//! `#[rune::split("session_overlays")]` downloads (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use opencode_kit::model::SessionInfo;
use rune::{Cx, El, Tracked, Tx};
use session_view::ChangedFile;

use super::lazy::{
    SURFACE_NAME, can_bg_retry, is_slot_stale, mark_stale, maybe_schedule_background_load,
    request_load, restore_phase_if_idle, schedule_if_eligible, schedule_poll_now, warm_load,
};
use super::pending::{
    PendingHover, PendingTodoPanel, PendingToolOpen, ServerOrigin, SessionSnapshot, StaleTodoPanel,
    ToolOpenKind, UiOrigin, clone_changed_file, surface_is_clear,
};
use super::unloaded::{self, SeenEmpty};
use super::{SESSION_OVERLAYS_SPLIT, ready_module};
use crate::pill_menu::PillMenu;
use crate::surfaces::split::{LoadPhase, toast_load_failure};
use crate::tool_open::Target;
use crate::{App, Route};

const SCROLL_SETTLE_SECS: f64 = 0.14;

// ---------------------------------------------------------------------------------------------
// Tab preview (unloaded)

pub(super) fn on_scroll_wheel(s: &mut App, tx: &mut Tx) {
    App::clear_hover_prefetch(s, tx);
    let now = tx.clock();
    let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
    st.lazy.scroll_hold_until = st.lazy.scroll_hold_until.max(now + SCROLL_SETTLE_SECS);
    st.lazy.scroll_still_pointer.set(true);
    if st.lazy.pending_hover.take().is_some() {
        restore_phase_if_idle(st);
    }
}

pub(super) fn on_pointer_moved(s: &App, at: [f32; 2], tx: &mut Tx) {
    if let Some(st) = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT) {
        let moved = st.lazy.last_pointer.get().is_none_or(|prev| {
            (prev[0] - at[0]).abs() > 0.5 || (prev[1] - at[1]).abs() > 0.5
        });
        if moved {
            st.lazy.scroll_still_pointer.set(false);
        }
        st.lazy.last_pointer.set(Some(at));
    }
    tx.live_only();
}

pub(super) fn on_pointer_pressed(s: &mut App) {
    let Some(st) = s.kernel.slots.try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT) else { return };
    if let Some(hover) = st.lazy.pending_hover.take() {
        st.lazy.resting_hover = Some((hover.tab, hover.anchor));
        restore_phase_if_idle(st);
    }
}

pub(super) fn on_clear_preview(s: &mut App) {
    let Some(st) = s.kernel.slots.try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT) else { return };
    st.lazy.scroll_hold_until = 0.0;
    st.lazy.scroll_still_pointer.set(false);
    st.lazy.resting_hover = None;
    if st.lazy.pending_hover.take().is_some() {
        restore_phase_if_idle(st);
    }
}

pub(super) fn request_hover_at(s: &mut App, id: &str, anchor: &str, inside: bool, tx: &mut Tx) {
    if !inside {
        if let Some(st) = s.kernel.slots.try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT) {
            let cleared = st.lazy.pending_hover.as_ref().is_some_and(|h| h.tab == id)
                && st.lazy.pending_hover.take().is_some();
            if st.lazy.resting_hover.as_ref().is_some_and(|(t, _)| t == id) {
                st.lazy.resting_hover = None;
            }
            if cleared {
                restore_phase_if_idle(st);
            }
        }
        tx.live_only();
        return;
    }
    let is_draft = Tracked::untracked(&s.tabs)
        .iter()
        .find(|t| t.uid_eq(id))
        .is_some_and(crate::tabs::Tab::is_draft);
    if is_draft {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
        st.lazy.pending_hover = None;
        st.lazy.resting_hover = Some((id.to_owned(), anchor.to_owned()));
        restore_phase_if_idle(st);
        tx.live_only();
        return;
    }
    let now = tx.clock();
    let skip = App::narrow(s)
        || s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT).is_some_and(|st| {
            st.lazy.resting_hover.as_ref().is_some_and(|(t, a)| t == id && a == anchor)
                || st.lazy.pending_hover.as_ref().is_some_and(|h| h.tab == id && h.anchor == anchor)
                || (st.lazy.scroll_still_pointer.get() && now + 1e-6 < st.lazy.scroll_hold_until)
        });
    if skip {
        tx.live_only();
        return;
    }
    let ui = UiOrigin::capture(s);
    let warm = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
        st.lazy.resting_hover = None;
        if is_slot_stale(st) {
            None
        } else {
            st.lazy.pending_hover = Some(PendingHover {
                ui,
                tab: id.to_owned(),
                anchor: anchor.to_owned(),
            });
            if st.phase == LoadPhase::Idle {
                Some(false)
            } else if can_bg_retry(st, now) {
                Some(true)
            } else {
                None
            }
        }
    };
    if let Some(allow_retry) = warm {
        request_load(s, false, allow_retry, tx);
    }
    if ready_module(s).is_none() {
        tx.live_only();
    }
}

// ---------------------------------------------------------------------------------------------
// Todos (unloaded)

fn capture_active_session_server(s: &mut App, id: &str) -> Option<ServerOrigin> {
    let route_server = match Tracked::untracked(&s.route) {
        Route::Session { server, id: sid } if sid == id => server.clone(),
        _ => return None,
    };
    if !crate::agent_rows::route_matches_active_server(s) {
        return None;
    }
    ServerOrigin::capture_for(s, &route_server).filter(ServerOrigin::is_live_and_signed_in)
}

fn install_todo_panel(s: &mut App, id: &str, toast_if_stale: bool, tx: &mut Tx) -> bool {
    let Some(server_origin) = capture_active_session_server(s, id) else { return false };
    let Some(snapshot) = SessionSnapshot::capture(s, id) else { return false };
    let ui = UiOrigin::capture(s);
    let is_stale = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
        if is_slot_stale(st) {
            let _changed = mark_stale(st);
            st.lazy.stale_todo_panel = Some(StaleTodoPanel { ui });
            true
        } else {
            st.lazy.stale_todo_panel = None;
            st.lazy.pending_todo_panel = Some(PendingTodoPanel { ui, server_origin, snapshot });
            false
        }
    };
    crate::pill_menu::set(s, PillMenu::Todos, true);
    s.kernel.slots.touch(&SESSION_OVERLAYS_SPLIT);
    if is_stale {
        if toast_if_stale {
            toast_load_failure(s, "todo list", true);
        }
    } else {
        request_load(s, true, true, tx);
    }
    true
}

pub(super) fn toggle_todo_pill(s: &mut App, id: &str, tx: &mut Tx) {
    if let Some(m) = ready_module(s) {
        (m.todos_toggle_pill)(s, id, tx);
        return;
    }
    if *s.kernel.slots.untracked(&crate::pill_menu::PILL_MENU) == PillMenu::Todos {
        dismiss_todos(s);
        session_view::popover::motion::toggled(&s.diag.knobs, tx, false);
        return;
    }
    if install_todo_panel(s, id, true, tx) {
        session_view::popover::motion::toggled(&s.diag.knobs, tx, true);
    }
}

pub(super) fn retry_todo_panel(s: &mut App, tx: &mut Tx) {
    let valid = s
        .kernel
        .slots
        .try_untracked(&SESSION_OVERLAYS_SPLIT)
        .and_then(|st| st.lazy.pending_todo_panel.as_ref())
        .is_some_and(|panel| panel.is_valid(s, false));
    if valid {
        request_load(s, true, true, tx);
    } else {
        dismiss_todos(s);
    }
}

pub(super) fn dismiss_todos(s: &mut App) {
    let cleared = s.kernel.slots.try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT).is_some_and(|st| {
        let mut changed = false;
        if st.lazy.pending_todo_panel.take().is_some() {
            changed = true;
        }
        if st.lazy.stale_todo_panel.take().is_some() {
            changed = true;
        }
        if changed {
            restore_phase_if_idle(st);
        }
        changed
    });
    if cleared {
        s.kernel.slots.touch(&SESSION_OVERLAYS_SPLIT);
    }
    crate::pill_menu::close(s, PillMenu::Todos);
    if cleared {
        schedule_if_eligible(s);
    }
}

pub(super) fn todos_overlay_is_open(s: &App) -> bool {
    if !crate::pill_menu::is_open(s, PillMenu::Todos) {
        return false;
    }
    let Route::Session { id, .. } = &*s.route else {
        return false;
    };
    let split = s.kernel.slots.get(&SESSION_OVERLAYS_SPLIT);
    if split.phase == LoadPhase::Initialized {
        return true;
    }
    if let Some(valid) = split.lazy.check_todo_panel(s, true) {
        if !valid || split.slot.value().is_some() {
            schedule_poll_now(s);
        }
        return valid;
    }
    !unloaded::shown_todos(s, id).is_empty()
}

pub(super) fn render_pending_todos_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
    if !crate::pill_menu::is_open(s, PillMenu::Todos) {
        return Vec::new();
    }
    let Route::Session { id, .. } = &*s.route else {
        schedule_poll_now(s);
        return Vec::new();
    };
    let split = s.kernel.slots.get(&SESSION_OVERLAYS_SPLIT);
    if let Some(valid) = split.lazy.check_todo_panel(s, true) {
        if !valid || split.slot.value().is_some() {
            schedule_poll_now(s);
        }
        if !valid {
            return Vec::new();
        }
        return unloaded::render_pending_popover(s, cx, id);
    }
    if !unloaded::shown_todos(s, id).is_empty() {
        maybe_schedule_background_load(s);
        return unloaded::render_pending_popover(s, cx, id);
    }
    Vec::new()
}

pub(super) fn sync_todos_unloaded(s: &mut App, tx: &mut Tx) -> bool {
    if !crate::agent_rows::route_matches_active_server(s) {
        return false;
    }
    let Some(id_owned) = s.active_session_id().map(str::to_owned) else {
        return false;
    };
    let id = id_owned.as_str();
    let has_t = Tracked::untracked(&s.running).contains(id)
        && Tracked::untracked(&s.transcripts).contains_key(id);
    if !has_t {
        if *s.kernel.slots.untracked(&crate::pill_menu::PILL_MENU) == PillMenu::Todos {
            dismiss_todos(s);
            return true;
        }
        return false;
    }
    let scope_ref = crate::agent_rows::active_server_scope(s);
    let summary_ver = s.own_transcript_summary_version(id);
    let revert_ref = s.session_untracked(id).and_then(SessionInfo::revert);
    let cached = s
        .kernel
        .slots
        .try_untracked(&SESSION_OVERLAYS_SPLIT)
        .and_then(|st| st.lazy.todos_seen.as_ref())
        .filter(|seen| seen.matches(scope_ref, id, summary_ver, revert_ref))
        .map(|seen| seen.has_active);
    let has_active = match cached {
        Some(active) => active,
        None => {
            let active = !unloaded::shown_todos(s, id).is_empty();
            let scope = scope_ref.to_owned();
            let revert = revert_ref.map(str::to_owned);
            let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
            st.lazy.todos_seen = Some(SeenEmpty {
                scope,
                session: id_owned.clone(),
                summary_ver,
                revert,
                has_active: active,
            });
            active
        }
    };
    if !has_active {
        if *s.kernel.slots.untracked(&crate::pill_menu::PILL_MENU) == PillMenu::Todos {
            dismiss_todos(s);
            return true;
        }
        return false;
    }
    if *s.kernel.slots.untracked(&crate::pill_menu::PILL_MENU) == PillMenu::Todos {
        let has_any = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT).is_some_and(|st| {
            st.lazy.pending_todo_panel.is_some() || st.lazy.stale_todo_panel.is_some()
        });
        if !has_any {
            return install_todo_panel(s, id, false, tx);
        }
        return false;
    }
    warm_load(s, tx);
    false
}

// ---------------------------------------------------------------------------------------------
// Tool open (unloaded)

fn capture_session_server(s: &mut App, session: &str) -> Option<ServerOrigin> {
    let key = match Tracked::untracked(&s.route) {
        Route::Session { server, id } if id == session => server.clone(),
        _ => s.checkout.active_untracked().clone(),
    };
    ServerOrigin::capture_for(s, &key).filter(ServerOrigin::is_live_and_signed_in)
}

fn enqueue_tool_open(s: &mut App, session: &str, kind: ToolOpenKind, tx: &mut Tx) {
    let Some(server_origin) = capture_session_server(s, session) else { return };
    let Some(snapshot) = SessionSnapshot::capture(s, session) else { return };
    let ui = UiOrigin::capture(s);
    let is_stale = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
        if is_slot_stale(st) {
            let _changed = mark_stale(st);
            true
        } else {
            st.lazy.pending_tool_open =
                Some(PendingToolOpen { ui, server_origin, snapshot, kind });
            false
        }
    };
    s.kernel.slots.touch(&SESSION_OVERLAYS_SPLIT);
    if is_stale {
        toast_load_failure(s, SURFACE_NAME, true);
    } else {
        request_load(s, true, true, tx);
    }
}

pub(super) fn request_press_tool_step(s: &mut App, step: &str, tx: &mut Tx) {
    let Some(session) = s.active_session_id().map(str::to_owned) else { return };
    enqueue_tool_open(s, &session, ToolOpenKind::PressStep { step: step.to_owned() }, tx);
}

pub(super) fn request_open_tool_step(s: &mut App, step: &str, target: Target, tx: &mut Tx) {
    let Some(session) = s.active_session_id().map(str::to_owned) else { return };
    enqueue_tool_open(
        s,
        &session,
        ToolOpenKind::OpenStep { step: step.to_owned(), target },
        tx,
    );
}

pub(super) fn request_file_actions(
    s: &mut App,
    session: &str,
    anchor: &str,
    file: &ChangedFile,
    tx: &mut Tx,
) {
    enqueue_tool_open(
        s,
        session,
        ToolOpenKind::FileActions { anchor: anchor.to_owned(), file: clone_changed_file(file) },
        tx,
    );
}

pub(super) fn has_pending_tool_open(s: &App) -> bool {
    if !surface_is_clear(s) {
        return false;
    }
    s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT).is_some_and(|st| {
        st.lazy.pending_tool_open.as_ref().is_some_and(|item| item.is_valid_origin(s))
    })
}

pub(super) fn cancel_pending_tool_open(s: &mut App, tx: &mut Tx) -> bool {
    let was_valid = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT).is_some_and(|st| {
        st.lazy.pending_tool_open.as_ref().is_some_and(|item| item.is_valid_origin(s))
    });
    let had_any = s.kernel.slots.try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT).is_some_and(|st| {
        if st.lazy.pending_tool_open.take().is_none() {
            return false;
        }
        restore_phase_if_idle(st);
        true
    });
    if had_any {
        s.kernel.slots.touch(&SESSION_OVERLAYS_SPLIT);
        if was_valid {
            tx.instant();
        }
        schedule_if_eligible(s);
    }
    was_valid
}
