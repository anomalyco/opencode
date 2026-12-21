//! Main-session focus owns its shortcuts immediately, including between queued input events.

use std::cell::RefCell;

use opencode_kernel::{CommandEntry, KernelBuilder, Slot};

use crate::App;
use super::{CloseTabGuardEvent, SIDE, SessionPane, SideFocusEvent, SideMenu, state::layout};

static SIDE_REOPENING: Slot<RefCell<Option<String>>> = Slot::new();

/// Mirrors `packages/app/src/runtime/plugin/closed-tabs.ts` createSideFocus: a focus or
/// pointer event in the main session forgets the last side-panel target.
pub(crate) fn blur_side_focus(s: &mut App) -> bool {
    let mut changed = false;
    if s.kernel.slots.untracked(&SIDE).focus.is_focused() {
        s.kernel.slots.get_mut(&SIDE).focus.blur();
        changed = true;
    }
    if crate::files::split::ready_module(s).is_some_and(|m| (m.blur_files_filter)(s)) {
        changed = true;
    }
    changed
}

/// Disarms `CloseTabGuard` if currently armed (no-op with zero tracked writes when disarmed).
pub(crate) fn disarm_close_guard(s: &mut App) -> bool {
    if s.kernel.slots.untracked(&SIDE).close_guard.is_armed() {
        s.kernel.slots.get_mut(&SIDE).close_guard.step(CloseTabGuardEvent::Disarm);
        return true;
    }
    false
}

fn point_in_rect(r: [f32; 4], [x, y]: [f32; 2]) -> bool {
    r[2] > 0.0 && r[3] > 0.0 && x >= r[0] && x <= r[0] + r[2] && y >= r[1] && y <= r[1] + r[3]
}

fn point_in_panel_regions(s: &App, at: [f32; 2]) -> bool {
    let side = s.kernel.slots.untracked(&SIDE);
    if side.menu.is_open() && side.drawn_rects.menu.get().is_some_and(|r| point_in_rect(r, at)) {
        return true;
    }
    let (side_shown, bottom_shown) = crate::panels::panes_shown(s);
    if side_shown && side.drawn_rects.side.get().is_some_and(|r| point_in_rect(r, at)) {
        return true;
    }
    if bottom_shown && side.drawn_rects.bottom.get().is_some_and(|r| point_in_rect(r, at)) {
        return true;
    }
    false
}

/// Called from the window root's `.on_any_press`: disarms `CloseTabGuard` and clears
/// `SideFocus` whenever a pointer press lands outside the open side/bottom panel regions
/// (matching Desktop's capture-phase `pointerdown` in `closed-tabs.ts:146-153,186-195`).
pub(crate) fn on_window_press(s: &mut App, at: [f32; 2]) -> bool {
    let mut changed = disarm_close_guard(s);
    let side = s.kernel.slots.untracked(&SIDE);
    if matches!(side.menu, SideMenu::View { .. })
        && !side.drawn_rects.menu.get().is_some_and(|r| point_in_rect(r, at))
    {
        s.kernel.slots.get_mut(&SIDE).menu.close();
        changed = true;
    }
    if s.narrow() {
        return changed | sync_main_focus(s);
    }
    let side_focused = s.kernel.slots.untracked(&SIDE).focus.is_focused();
    let filter_focused = crate::files::split::ready_module(s).is_some_and(|m| (m.files_filter_focused)(s));
    if (side_focused || filter_focused) && !point_in_panel_regions(s, at) {
        changed |= blur_side_focus(s);
    }
    changed
}

pub(crate) fn sync_main_focus(s: &mut App) -> bool {
    // Region opens relinquish composer focus before focus_when_shown lands. Tx::focused
    // can still name the old prompt then; trust the model, not that stale event snapshot.
    // Timeline focus is handled by its on_focus_change callback in view/session.rs.
    if s.composer.focused || s.find_focused() {
        return blur_side_focus(s);
    }
    false
}

pub(super) fn note_side_reopening(app: &App, bottom: bool) {
    if bottom
        || app.side_open()
        || app.kernel.slots.untracked(&SIDE).background_open.is_active()
    {
        return;
    }
    if let Some(slot) = app.kernel.slots.try_untracked(&SIDE_REOPENING) {
        *slot.borrow_mut() = app.active_session_id().map(str::to_owned);
    }
}

fn clear_side_reopening(app: &App) {
    if let Some(slot) = app.kernel.slots.try_untracked(&SIDE_REOPENING) {
        slot.borrow_mut().take();
    }
}

/// Hydrates an already-selected `review:changes` tab in `SessionPane::Split` when reopening the
/// side region did not already trigger `on_panel_focused` for Review (e.g. `toggle_side_region`
/// and `press_side_toggle` only enter `SessionPane::Side`).
pub(crate) fn hydrate_reopened_split_review(app: &mut App) {
    let reopened = app
        .kernel
        .slots
        .try_untracked(&SIDE_REOPENING)
        .and_then(|slot| slot.borrow_mut().take());
    let Some(sid) = reopened else { return };
    if !app.side_open()
        || app.kernel.slots.untracked(&SIDE).background_open.is_active()
        || app.active_session_id() != Some(sid.as_str())
    {
        return;
    }
    let Some(panel_sid) = app.panel_session_id() else { return };
    if app.pane_shown_tab(SessionPane::Split).as_deref() == Some(crate::review::REVIEW_KEY)
        && app.shown_new_tab(panel_sid, SessionPane::Split, Some(crate::review::REVIEW_KEY)).is_none()
    {
        crate::plugin_host::native::diff::open_review(app, &sid);
    }
}

pub(super) fn on_panel_focused(app: &mut App, plugin: &str, session: &str, tab: &str, restored: bool) {
    crate::plugin_host::panels::focused(app, plugin, session, tab, restored);
    if plugin == "review"
        && tab == "changes"
        && !app.kernel.slots.untracked(&SIDE).background_open.is_active()
        && app.active_session_id() == Some(session)
    {
        clear_side_reopening(app);
        crate::plugin_host::native::diff::open_review(app, session);
    }
}

pub(super) fn register(builder: &mut KernelBuilder<App>) {
    builder.register_slot(&SIDE_REOPENING);
    builder.add_command(
        CommandEntry::<App>::from_key(
            "side.swap",
            opencode_i18n::key!("rune.panel.view.swap"),
            crate::commands::order::SIDE_SWAP,
            |s, tx| layout::swap(s, tx),
        )
        .keybind("ctrl+alt+s")
        .section("session")
        .when(|s| s.in_root_session() && layout::can_swap(s)),
    );
    // A shortcut from the composer that moved the keyboard into the side region (its command
    // may run a frame later) leaves the selected tab's label muted (`FocusMode::Quiet`).
    // Known: `egg.poll` (in `INGEST_LOCAL`) and `notifications.poll` can focus the composer;
    // precaution: `speech.poll` adjusts focus before composer focus sync.
    builder
        .schedule(crate::tick::stage::INGEST_DISPATCH, "panels.sync_composer", |s, _, _| {
            clear_side_reopening(s);
            let mut changed = sync_main_focus(s);
            let composing = s.composer.focused;
            let side = s.kernel.slots.get(&SIDE);
            let in_terminal = !composing
                && side.focus.is_armed()
                && side.focus.is_focused()
                && s.terminal_focus().is_some();
            let sync = SideFocusEvent::SyncComposer { composing, in_terminal };
            // Written only when it changes: a write to the side state rebuilds every region reading it.
            if s.kernel.slots.get(&SIDE).focus.would_change(sync) {
                changed |= s.kernel.slots.get_mut(&SIDE).focus.sync_composer(composing, in_terminal);
            }
            changed
        })
        .after("speech.poll");
}
