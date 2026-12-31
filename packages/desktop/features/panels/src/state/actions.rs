//! Side, split, and bottom pane state mutations (open, close, select, move, toggle, reopen).

mod close;
mod place;

use rune::Tx;

use crate::host::PanelsHost;
use crate::tabs::{SessionTabs, move_session_tab, session_tab_pane, split_panel_key};
use crate::{PanelRegistration, SESSION_PANES, SessionPane};

use super::{
    BackgroundOpenEvent, CloseTabGuardEvent, NewTabEntry, ResolvedRegion, SavedKeyboardFocus,
    SessionSideState, SideMenu, SideState, WidthHoldEvent, bottom_open, bottom_stored_open,
    find_panel, panes_shown, release_strip_width_holds, resolve_side_region, session_side_mut,
    shown_new_tab, side_open, side_stored_open,
};

pub use close::{close_side_tab, close_side_tab_for_session, reopen_closed_side_tab};
pub(crate) use close::shut_side_region_left_empty;
pub use place::{open_side_tab, open_side_tab_for_session, show_side_tab};

pub(crate) fn promote_empty_split_panes(side: &mut SideState, sid: &str, is_foreground: bool) {
    let has_split = side.sessions.get(sid).is_some_and(|st| {
        st.tab_state
            .tabs
            .all
            .iter()
            .any(|k| session_tab_pane(&st.tab_state.tabs, k) == SessionPane::Split)
    });
    if has_split {
        return;
    }
    for n in &mut side.adding {
        if n.session_id == sid && n.pane == SessionPane::Split {
            n.pane = SessionPane::Side;
        }
    }
    if !is_foreground {
        return;
    }
    if let Some(chosen) = side.chosen_new_tab.remove(&SessionPane::Split) {
        side.chosen_new_tab.entry(SessionPane::Side).or_insert(chosen);
    }
    if side.active_pane_focus == SessionPane::Split {
        side.active_pane_focus = SessionPane::Side;
    }
}

/// Begins a background open (`BackgroundOpen::Active`) and snapshots current keyboard focus.
pub fn begin_keeping_keyboard(host: &mut dyn PanelsHost) {
    let composer_focused = host.composer_focused();
    let side = host.side_mut();
    let saved = SavedKeyboardFocus {
        composer_focused,
        side_focus: side.focus.mode(),
        active_pane_focus: side.active_pane_focus,
    };
    side.background_open.step(BackgroundOpenEvent::Begin(saved));
}

/// Ends the active background open and restores the focus snapshot saved by [`begin_keeping_keyboard`].
pub fn end_keeping_keyboard(host: &mut dyn PanelsHost) {
    let saved = {
        let side = host.side_mut();
        let Some(saved) = side.background_open.step(BackgroundOpenEvent::End) else {
            return;
        };
        side.focus.restore(saved.side_focus);
        side.active_pane_focus = saved.active_pane_focus;
        saved
    };
    host.set_composer_focused(saved.composer_focused);
}

/// Runs `open`, which shows a tab for someone other than the user (an agent's tool), leaving
/// the keyboard where it was: now, and when the tab's panel hears at the next poll that it
/// was selected, as a restored tab's does.
pub fn keeping_keyboard<H: PanelsHost, R>(host: &mut H, open: impl FnOnce(&mut H) -> R) -> R {
    begin_keeping_keyboard(host);
    let out = open(host);
    end_keeping_keyboard(host);
    out
}

/// Lands `tx` at once if showing a pane tab did not change which panes are visible (`was`);
/// else animates it, so the pane flies on `SIDE_SPRING` even from a poll, whose commit Rune
/// otherwise lands at once, and after the poll's later systems ([`super::flight`]). Callers
/// that may call `tx.instant()` after showing a tab (a scroll to a line) finish again with the
/// `was` they began with.
fn animate_if_panes_moved(host: &dyn PanelsHost, was: (bool, bool), tx: &mut Tx) -> bool {
    if panes_shown(host) != was {
        // Under reduced motion the slot width/height snaps immediately; commit instantly too so
        // opacity and newly mounted presence tracks don't fade a panel in over an empty void.
        if host.reduced_motion() || opencode_ui::style::settled_software() {
            tx.instant();
            super::flight::cancel(host);
        } else {
            tx.animated();
            super::flight::note_moved(host);
        }
        true
    } else {
        false
    }
}

fn focus_panel_tab(host: &mut dyn PanelsHost, view: &str, key: &str, restored: bool) {
    if let Some((plugin, tab_id)) = split_panel_key(key)
        && let Some(prov) = find_panel(host, plugin)
    {
        prov.focus(host, view, tab_id, restored);
    }
}

fn pane_enter_target(
    host: &dyn PanelsHost,
    sid: &str,
    pane: SessionPane,
) -> Option<(PanelRegistration, String)> {
    let r = resolve_side_region(host)?;
    let stored = if let Some(s) = host.side().sessions.get(sid) {
        &s.tab_state.tabs
    } else {
        SessionTabs::empty()
    };
    let act_key = r.pane_active(pane, stored)?;
    if shown_new_tab(host, sid, pane, Some(act_key.as_str())).is_some() {
        return None;
    }
    let entry = r.entry(&act_key)?;
    Some((entry.provider, entry.tab.id.clone()))
}

pub fn finish_show_pane_tab(host: &mut dyn PanelsHost, was: (bool, bool), tx: &mut Tx) {
    if !animate_if_panes_moved(host, was, tx) {
        tx.instant();
    }
    host.on_side_visibility_changed(tx);
}

/// Lands a tab shown with `show` at once when its pane was already on screen, as switching
/// tabs does; a pane it opens flies on `SIDE_SPRING`, as the region's toggle does.
pub fn show_pane_tab<H: PanelsHost, R>(host: &mut H, tx: &mut Tx, show: impl FnOnce(&mut H) -> R) -> R {
    let was = panes_shown(host);
    let out = show(host);
    finish_show_pane_tab(host, was, tx);
    out
}

/// The session a panel of strip `strip` hears of: the routed one while that strip is on the page
/// (a subagent draws on its root's strip, and Desktop's panels get the routed session:
/// `panels.tsx` `panelInput(view)`), else the strip's own.
fn view_session(host: &dyn PanelsHost, strip: &str) -> String {
    match host.active_session_id() {
        Some(routed) if host.panel_session_id() == Some(strip) => routed.to_owned(),
        _ => strip.to_owned(),
    }
}

/// A subagent's own strip, as builds before its page showed its root's kept one: its tabs join
/// the strip its page shows now, once, after the root's own, so an update loses no tab. True
/// when it had any.
pub fn adopt_child_strip(host: &mut dyn PanelsHost, child: &str) -> bool {
    let root = host.panel_root(child).to_owned();
    if root == child || host.side().sessions.get(child).is_none_or(|own| own.tab_state.tabs.all.is_empty()) {
        return false;
    }
    let side = host.side_mut();
    let own = side.sessions.get_mut(child).map(|own| std::mem::take(&mut own.tab_state.tabs)).unwrap_or_default();
    let tabs = &mut side.sessions.entry(root).or_default().tab_state.tabs;
    for key in own.all {
        if !tabs.all.contains(&key) {
            if let Some(pane) = own.panes.get(&key) {
                tabs.panes.insert(key.clone(), *pane);
            }
            tabs.all.push(key);
        }
    }
    true
}

/// Mutates `sid`'s stored side state without allocating a key `String` when already present.
fn with_session_mut<R>(
    side: &mut SideState,
    sid: &str,
    f: impl FnOnce(&mut SessionSideState) -> R,
) -> R {
    if let Some(st) = side.sessions.get_mut(sid) {
        f(st)
    } else {
        f(side.sessions.entry(sid.to_owned()).or_default())
    }
}

/// Sets the side region's open state: shared across sessions while `sharedSidePanel` is on
/// (`tabs.tsx` `setRegion`, #64950), otherwise per-session.
fn set_side_open(side: &mut SideState, shared: bool, sid: &str, open: bool) {
    if shared {
        side.shared_open = Some(open);
        if open {
            side.shared_mounted.insert(sid.to_owned());
        }
    } else {
        with_session_mut(side, sid, |st| st.visibility.step(open));
    }
}

pub(super) fn prune_chosen_new_tab(side: &mut SideState) {
    side.prune_chosen_new_tab();
}

fn pane_populated(
    host: &dyn PanelsHost,
    sid: &str,
    reg: Option<&ResolvedRegion>,
    pane: SessionPane,
) -> bool {
    let open = match pane {
        SessionPane::Bottom => bottom_open(host),
        SessionPane::Side | SessionPane::Split => side_open(host),
    };
    open && (reg.is_some_and(|r| !r.pane_entries(pane).is_empty())
        || host.side().adding.iter().any(|n| n.session_id == sid && n.pane == pane))
}

/// Keeps keyboard focus on a still-populated open pane after a tab or New-tab dismissal, or
/// returns focus to the prompt once no populated pane remains.
pub(super) fn reconcile_pane_focus_after_close(
    host: &mut dyn PanelsHost,
    sid: &str,
    was_pane: SessionPane,
    reg: Option<&ResolvedRegion>,
    tx: Option<&mut Tx>,
) {
    let current = host.side().active_pane_focus;
    if pane_populated(host, sid, reg, current) {
        return;
    }
    let next = {
        let h: &dyn PanelsHost = &*host;
        reg.map(|r| r.active_pane)
            .filter(|&p| pane_populated(h, sid, reg, p))
            .or_else(|| SESSION_PANES.into_iter().find(|&p| pane_populated(h, sid, reg, p)))
    };
    if let Some(next) = next {
        host.side_mut().active_pane_focus = next;
        return;
    }
    if host.side().focus.is_focused() {
        let saved = {
            let side = host.side_mut();
            side.focus.blur();
            side.active_pane_focus = SessionPane::Side;
            let slot = if was_pane == SessionPane::Bottom { &mut side.bottom_return_focus } else { &mut side.side_return_focus };
            take_return_focus(slot, sid)
        };
        host.blur_panel_fields();
        if let Some(tx) = tx {
            restore_panel_focus(host, saved.as_deref(), "prompt", tx);
        }
    }
}

pub fn open_side_new_tab(host: &mut dyn PanelsHost, pane: SessionPane) -> String {
    host.wake_panel_launchers();
    let Some(sid) = host.panel_session_id().map(str::to_owned) else {
        return String::new();
    };
    host.wake_pane_plugins(&sid, pane == SessionPane::Bottom);
    let over = resolve_side_region(host).and_then(|reg| {
        let stored = if let Some(s) = host.side().sessions.get(&sid) {
            &s.tab_state.tabs
        } else {
            SessionTabs::empty()
        };
        reg.pane_active(pane, stored)
    });
    let shared = host.shared_side_panel();
    let id = {
        let side = host.side_mut();
        let token = side.next_new_serial;
        let id = format!("new:{token}");
        side.next_new_serial += 1;
        side.adding.push(NewTabEntry {
            id: id.clone(),
            pane,
            session_id: sid.clone(),
            over,
        });
        side.chosen_new_tab.insert(pane, id.clone());
        side.width_holds[pane as usize].step(WidthHoldEvent::Release);
        side.focus.focus();
        side.active_pane_focus = pane;
        side.close_guard.step(CloseTabGuardEvent::RegionOpened);
        if pane == SessionPane::Bottom {
            side.sessions.entry(sid).or_default().bottom_open = true;
        } else {
            set_side_open(side, shared, &sid, true);
        }
        id
    };
    host.set_composer_focused(false);
    id
}

pub fn dismiss_side_new_tab(host: &mut dyn PanelsHost, new_id: &str) {
    let Some(sid) = host.panel_session_id().map(str::to_owned) else { return };
    let pane = host.side().adding.iter().find(|n| n.id == new_id).map(|n| n.pane);
    {
        let side = host.side_mut();
        side.adding.retain(|n| n.id != new_id);
        prune_chosen_new_tab(side);
    }
    // Desktop's `dismiss` empties the region only when the strip holds no tab in any pane and
    // no New tab is left (`new-tab-machine.ts`); with a bottom tab the side region stays open.
    let reg = resolve_side_region(host);
    if pane == Some(SessionPane::Bottom) {
        let any_bottom_tab = reg
            .as_ref()
            .is_some_and(|r| r.strip.iter().any(|e| e.pane == SessionPane::Bottom && !e.tab.hidden));
        let any_bottom_new = host
            .side()
            .adding
            .iter()
            .any(|n| n.session_id == sid && n.pane == SessionPane::Bottom);
        if !any_bottom_tab && !any_bottom_new {
            let side = host.side_mut();
            with_session_mut(side, &sid, |st| st.bottom_open = false);
            side.menu = SideMenu::Closed;
        }
    }
    let strip_empty = reg.as_ref().is_none_or(|r| r.strip.is_empty());
    let any_new = host.side().adding.iter().any(|n| n.session_id == sid);
    if strip_empty && !any_new {
        let shared = host.shared_side_panel();
        let side = host.side_mut();
        set_side_open(side, shared, &sid, false);
    }
    if let Some(was_pane) = pane {
        reconcile_pane_focus_after_close(host, &sid, was_pane, reg.as_deref(), None);
    } else if strip_empty && !any_new {
        reconcile_pane_focus_after_close(host, &sid, SessionPane::Side, reg.as_deref(), None);
    }
}

/// Toggles the right-hand side region on its smooth spring (`⌥⌘B` or `⇧⌘R`).
pub fn toggle_side_region(host: &mut dyn PanelsHost, tx: &mut Tx) {
    toggle_side_region_inner(host, tx, false);
}

/// Toggles the right-hand side region from the header/strip panel toggle button itself.
pub fn press_side_toggle(host: &mut dyn PanelsHost, tx: &mut Tx) {
    if host.toggle_panel_layout(true, tx) {
        return;
    }
    toggle_side_region_inner(host, tx, true);
}

/// Opens or closes the right-hand side region idempotently (no-op when already in `open`).
pub fn set_side_region_open(host: &mut dyn PanelsHost, open: bool, from_toggle: bool, tx: &mut Tx) {
    if side_stored_open(host) == open {
        return;
    }
    toggle_side_region_inner(host, tx, from_toggle);
}

fn capture_return_focus(sid: &str, tx: &Tx) -> Option<(String, String)> {
    if tx.focus_within("side-region") || tx.focus_within("side-panel") || tx.focus_within("bottom-dock") || tx.focus_within("bottom-panel") {
        return None;
    }
    let key = match tx.focused()? {
        "side-toggle-slot" => "side-toggle",
        "" => return None,
        k => k,
    };
    Some((sid.to_owned(), key.to_owned()))
}

fn take_return_focus(slot: &mut Option<(String, String)>, sid: &str) -> Option<String> {
    slot.take().and_then(|(saved_sid, key)| (saved_sid == sid).then_some(key))
}

fn restore_panel_focus(host: &mut dyn PanelsHost, saved: Option<&str>, fallback: &str, tx: &mut Tx) {
    let target = saved.unwrap_or(fallback);
    if target == "prompt" { host.set_composer_focused(true); }
    tx.return_focus(target, tx.focus_visible());
}

fn toggle_side_region_inner(host: &mut dyn PanelsHost, tx: &mut Tx, from_toggle: bool) {
    // Narrow windows fold the side region into the mobile view switcher (`side_open` is false),
    // so toggling it must not alter stored visibility or steal focus onto an unmounted panel (#2792).
    if host.narrow() {
        return;
    }
    let Some(sid) = host.panel_session_id().map(str::to_owned) else { return };
    let was = panes_shown(host);
    host.side_mut().menu = SideMenu::Closed;
    let was_open = side_stored_open(host);
    let shared = host.shared_side_panel();
    if was_open {
        let on_toggle = from_toggle || matches!(tx.focused(), Some("side-toggle" | "side-toggle-slot"));
        let returning = host.side().focus.is_focused() && host.side().active_pane_focus != SessionPane::Bottom;
        // Closing gives focus back to the prompt when it was in the region (`panels.tsx`
        // `toggle`'s `giveBackFocus`), rather than to nothing.
        // The toggle in the region's strip belongs to the session: closing from it hands focus to
        // the header's toggle (`panels.tsx`, opencode#65308, UP-146).
        let saved = {
            let side = host.side_mut();
            set_side_open(side, shared, &sid, false);
            if returning { side.focus.blur(); }
            take_return_focus(&mut side.side_return_focus, &sid)
        };
        if on_toggle {
            tx.focus_when_shown("side-toggle", tx.focus_visible());
        } else if returning {
            let fallback = if tx.system_screen_reader() { "side-toggle" } else { "prompt" };
            restore_panel_focus(host, saved.as_deref(), fallback, tx);
        }
        if returning { host.blur_panel_fields(); }
        animate_if_panes_moved(host, was, tx);
        host.on_side_visibility_changed(tx);
        return;
    }

    let prior = capture_return_focus(&sid, tx);
    host.wake_panel_launchers();
    host.wake_pane_plugins(&sid, false);
    {
        let side = host.side_mut();
        side.side_return_focus = prior;
        set_side_open(side, shared, &sid, true);
        side.focus.focus();
        side.active_pane_focus = SessionPane::Side;
        side.close_guard.step(CloseTabGuardEvent::RegionOpened);
    }
    // Drop composer focus before `focus_when_shown` lands (matching `toggle_bottom_region`), so
    // `sync_main_focus` does not blur side focus on same-frame follow-up polls or queued keys when
    // the active tab does not claim focus itself (for example Review or other non-terminal tabs).
    host.set_composer_focused(false);
    // Opening moves focus into it (`panels.tsx` `toggle`): the prompt gives up the keyboard
    // above, and without this nothing had it, so a reader heard nothing.
    tx.focus_when_shown("side-panel", tx.focus_visible());

    // Wake launchers when opening an empty side panel.
    sync_empty_side(host, false);
    if let Some((provider, tab_id)) = pane_enter_target(host, &sid, SessionPane::Side) {
        let view = view_session(host, &sid);
        provider.enter(host, &view, &tab_id);
    }
    animate_if_panes_moved(host, was, tx);
    host.on_side_visibility_changed(tx);
}

/// Desktop's New tab `sync` (`new-tab-machine.ts`): a side region open with nothing in its
/// strip, hidden tabs included, shows a New tab once per such span, as when it opens empty. A
/// region whose last side tab leaves on its own (a terminal that exits) shuts instead, as
/// closing that tab does (`shut_side_region_left_empty`). A side region whose only tabs are in
/// the bottom pane shows the empty pane, as Desktop's does.
/// Whether the server hasn't listed the routed session yet (a subagent's page at launch): what a
/// plugin keeps for it can't be read, so the tabs it lists for it aren't known.
pub fn routed_unlisted(host: &dyn PanelsHost) -> bool {
    host.is_live() && host.active_session_id().is_some_and(|id| host.session_directory(id).is_none_or(str::is_empty))
}

pub fn sync_empty_side(host: &mut dyn PanelsHost, defer_route_settle: bool) -> bool {
    let Some(id) = host.panel_session_id() else { return false };
    let stored_empty = host.side().sessions.get(id).is_none_or(|st| {
        !st.tab_state.tabs.all.iter().any(|k| host.side_tab_on_active_server(k))
    });
    let candidate = side_stored_open(host) && stored_empty;
    if candidate && (host.side().empty_span.within(id) || defer_route_settle) {
        return false;
    }
    // Pinned tabs fill the strip without being stored.
    let open_empty = candidate && resolve_side_region(host).is_none_or(|r| r.strip.is_empty());
    if !host.side().empty_span.moves(id, open_empty) {
        return false;
    }
    let id = id.to_owned();
    if !host.side_mut().empty_span.step(&id, open_empty) {
        return false;
    }
    // True 0-tab empty state renders the launcher card stack directly without a "New tab" pill.
    let _ = host.wake_panel_launchers();
    true
}

pub fn toggle_bottom_region(host: &mut dyn PanelsHost, tx: &mut Tx) {
    // Narrow windows hide the bottom pane (`bottom_open` is false), so toggling it must not alter
    // stored visibility or steal focus onto an unmounted panel (#2792).
    if host.narrow() {
        return;
    }
    let Some(sid) = host.panel_session_id().map(str::to_owned) else { return };
    let was = panes_shown(host);
    if bottom_stored_open(host) {
        let returning = host.side().focus.is_focused() && host.side().active_pane_focus == SessionPane::Bottom;
        let saved = {
            let side = host.side_mut();
            side.menu = SideMenu::Closed;
            side.sessions.entry(sid.clone()).or_default().bottom_open = false;
            if returning { side.focus.blur(); }
            take_return_focus(&mut side.bottom_return_focus, &sid)
        };
        if returning {
            host.blur_panel_fields();
            restore_panel_focus(host, saved.as_deref(), "prompt", tx);
        }
        tx.request_cold_trim();
        animate_if_panes_moved(host, was, tx);
        host.on_side_visibility_changed(tx);
        return;
    }

    let prior = capture_return_focus(&sid, tx);
    host.wake_pane_plugins(&sid, true);
    {
        let side = host.side_mut();
        side.bottom_return_focus = prior;
        side.menu = SideMenu::Closed;
        with_session_mut(side, &sid, |st| st.bottom_open = true);
        side.focus.focus();
        side.active_pane_focus = SessionPane::Bottom;
        side.close_guard.step(CloseTabGuardEvent::RegionOpened);
    }
    host.set_composer_focused(false);
    tx.focus_when_shown("bottom-panel", tx.focus_visible());
    if let Some((provider, tab_id)) = pane_enter_target(host, &sid, SessionPane::Bottom) {
        let view = view_session(host, &sid);
        provider.enter(host, &view, &tab_id);
    }
    animate_if_panes_moved(host, was, tx);
    host.on_side_visibility_changed(tx);
}

/// Hides the pane showing `key` (Desktop's `layout.hide`): the bottom pane, or the side region.
pub fn hide_side_tab(host: &mut dyn PanelsHost, key: &str, tx: &mut Tx) {
    if !host.side_tab_on_active_server(key) { return; }
    let Some(sid) = host.panel_session_id().map(str::to_owned) else { return };
    let is_bottom = host
        .side()
        .sessions
        .get(&sid)
        .is_some_and(|st| session_tab_pane(&st.tab_state.tabs, key) == SessionPane::Bottom);
    if is_bottom {
        let was = panes_shown(host);
        let returning = host.side().focus.is_focused() && host.side().active_pane_focus == SessionPane::Bottom;
        {
            let side = host.side_mut();
            side.sessions.entry(sid).or_default().bottom_open = false;
            if returning {
                side.focus.blur();
            }
        }
        if returning {
            host.blur_panel_fields();
            tx.return_focus("prompt", tx.focus_visible());
        }
        tx.request_cold_trim();
        animate_if_panes_moved(host, was, tx);
        host.on_side_visibility_changed(tx);
        return;
    }
    if side_stored_open(host) {
        toggle_side_region(host, tx);
    }
}

pub fn select_side_tab(host: &mut dyn PanelsHost, key: &str, tx: &mut Tx) {
    if !host.side_tab_on_active_server(key) { return; }
    let Some(sid) = host.panel_session_id().map(str::to_owned) else { return };
    // Switching tabs is always instant (rules.md).
    tx.instant();
    host.side_mut().menu.close_tab_menu();
    // A plugin's field in the tab left behind gives up the keyboard, as the app's own do.
    host.blur_panel_fields();
    host.on_side_tab_selected(key);
    let pane = {
        let side = host.side_mut();
        let p = with_session_mut(side, &sid, |st| {
            let p = session_tab_pane(&st.tab_state.tabs, key);
            st.tab_state.tabs.active = Some(key.to_owned());
            st.tab_state.tabs.selected.insert(p, key.to_owned());
            p
        });
        side.adding.retain(|n| !(n.session_id == sid && n.pane == p));
        prune_chosen_new_tab(side);
        side.focus.focus();
        side.active_pane_focus = p;
        side.close_guard.step(CloseTabGuardEvent::RegionOpened);
        p
    };
    // A tab picked past the strip's edge, by a key or a click on its visible part, scrolls
    // into view, as Desktop's focused trigger does.
    tx.scroll_into_view_in(
        format!("side-tab-scroll-{}", pane.name()),
        format!("side-tab-{}", crate::view::safe_id(key)),
    );

    let view = view_session(host, &sid);
    focus_panel_tab(host, &view, key, false);
    host.on_side_visibility_changed(tx);
}

pub fn move_side_tab(host: &mut dyn PanelsHost, key: &str, pane: SessionPane, before: Option<&str>, tx: &mut Tx) {
    let Some(sid) = host.panel_session_id().map(str::to_owned) else { return };
    tx.instant();
    let shared = host.shared_side_panel();
    release_strip_width_holds(host);
    let was_open = if pane == SessionPane::Bottom {
        host.side().sessions.get(&sid).is_some_and(|st| st.bottom_open)
    } else {
        side_stored_open(host)
    };
    {
        let side = host.side_mut();
        side.close_guard.step(CloseTabGuardEvent::RegionOpened);
        let actual_pane = with_session_mut(side, &sid, |st| {
            st.tab_state.tabs = move_session_tab(&st.tab_state.tabs, key, pane, before);
            let actual = session_tab_pane(&st.tab_state.tabs, key);
            if actual == SessionPane::Bottom {
                st.bottom_open = true;
            }
            actual
        });
        promote_empty_split_panes(side, &sid, true);
        if actual_pane != SessionPane::Bottom {
            set_side_open(side, shared, &sid, true);
        }
        side.active_pane_focus = actual_pane;
    }
    if !was_open {
        host.wake_pane_plugins(&sid, pane == SessionPane::Bottom);
    }
    host.on_side_visibility_changed(tx);
}

pub fn promote_preview_tab(host: &mut dyn PanelsHost, key: &str) {
    let Some(sid) = host.panel_session_id().map(str::to_owned) else { return };
    if host
        .side()
        .sessions
        .get(&sid)
        .is_none_or(|st| st.tab_state.preview.as_deref() != Some(key))
    {
        return;
    }
    session_side_mut(host, &sid).tab_state.preview = None;
}
