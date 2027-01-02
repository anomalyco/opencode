//! Panel polling, IME forwarding, and side/dock region keyboard shortcuts.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_ui::keymap::{Bind, is_bare_escape};
use rune::{Ime, Key, KeyEvent, Tx};

use crate::{PanelRegistration, SessionPane};
use crate::closing::{Effect, Event};
use crate::host::PanelsHost;
use crate::state::{
    CloseTabGuardEffect, CloseTabGuardEvent, EmptySpan, ResolvedEntry,
    ResolvedRegion, SideMenu, SideState, adopt_child_strip, all_panels, bottom_open, close_side_tab, dismiss_side_new_tab,
    release_pane_width_hold, reopen_closed_side_tab, resolve_side_region, routed_unlisted, select_side_tab, shown_new_tab,
    shut_side_region_left_empty, side_open, sync_empty_side,
    toggle_bottom_region, toggle_side_region,
};
use crate::tabs::{SessionTabState, SessionTabs, panel_key, session_tab_pane};

pub fn select_adjacent_side_tab(host: &mut dyn PanelsHost, offset: i32, tx: &mut Tx) -> bool {
    let Some(reg) = resolve_side_region(host) else { return false };
    let pane = host.side().active_pane_focus;
    let keys: Vec<&str> = reg.pane_entries(pane).into_iter().map(|e| e.key.as_str()).collect();
    if keys.len() <= 1 {
        return false;
    }
    let stored = if let Some(s) = host.side().sessions.get(&reg.session_id) {
        &s.tab_state.tabs
    } else {
        SessionTabs::empty()
    };
    let cur = reg.pane_active(pane, stored);
    if let Some(next) = adjacent(&keys, cur.as_deref(), offset) {
        select_side_tab(host, &next, tx);
        return true;
    }
    false
}

/// The last tab a close is sliding shut, which `pane` draws until the region lands, so the
/// flight shows what it closes rather than an empty pane.
/// Input runs after the frame's poll, so a tab shown since then already hides it.
pub fn closing_side_entry<'a>(
    host: &'a dyn PanelsHost,
    reg: &ResolvedRegion,
    pane: SessionPane,
) -> Option<&'a ResolvedEntry> {
    let held = host.side().closing.held(&reg.session_id, pane)?;
    (host.side_tab_on_active_server(&held.key) && side_region_shut(host, &reg.session_id, Some(reg)))
        .then_some(held)
}

/// `sid`'s side region is shut with nothing in it: no side tab, and no New tab on its way.
fn side_region_shut(host: &dyn PanelsHost, sid: &str, reg: Option<&ResolvedRegion>) -> bool {
    if host.panel_session_id() != Some(sid)
        || side_open(host)
        || host.side().adding.iter().any(|n| n.session_id == sid && n.pane != SessionPane::Bottom)
    {
        return false;
    }
    let resolved;
    let reg = match reg {
        Some(r) => Some(r),
        None => {
            resolved = resolve_side_region(host);
            resolved.as_deref()
        }
    };
    reg.is_none_or(|r| r.strip.iter().all(|e| e.pane == SessionPane::Bottom))
}

pub(crate) fn run_closing(effects: Vec<Effect>, tx: &mut Tx) -> bool {
    let mut changed = false;
    for effect in effects {
        match effect {
            Effect::WakeAfter(after) => tx.wake_after(after),
            Effect::Redraw => {
                tx.request_cold_trim();
                changed = true;
            }
        }
    }
    changed
}

fn tabs_check_stamp(host: &dyn PanelsHost) -> u64 {
    let mut h = DefaultHasher::new();
    host.panel_tabs_stamp().hash(&mut h);
    host.side().resolved_gen.get().hash(&mut h);
    h.finish()
}

/// Polls panel animations, stored-tab rekeying/pruning (when any tab/panel input moved),
/// and empty-side New tab sync. Native panels and plugins run as their own scheduled systems.
pub fn poll_panels(host: &mut dyn PanelsHost, tx: &mut Tx) -> bool {
    poll_panels_deferred(host, tx, false)
}

/// Like [`poll_panels`], deferring synchronous `resolve_side_region` calls (`prune_stale_transient`
/// and `sync_empty_side`) while `defer_route_settle` is true (route side effects armed).
pub fn poll_panels_deferred(
    host: &mut dyn PanelsHost,
    tx: &mut Tx,
    defer_route_settle: bool,
) -> bool {
    // A subagent's page reached with a strip of its own from an older build.
    let (adopt, needs_shared_mount) = {
        let side = host.side();
        let active = host.active_session_id();
        let panel_sid = active.map(|id| host.panel_root(id));
        let adopt = active
            .filter(|routed| {
                panel_sid != Some(*routed)
                    && side.sessions.get(*routed).is_some_and(|st| !st.tab_state.tabs.all.is_empty())
            })
            .map(str::to_owned);
        let needs_shared_mount = if host.shared_side_panel() && side.shared_open == Some(true) {
            panel_sid.filter(|sid| !side.shared_mounted.contains(*sid)).map(str::to_owned)
        } else {
            None
        };
        (adopt, needs_shared_mount)
    };
    let mut changed = adopt.is_some_and(|routed| adopt_child_strip(host, &routed));
    if let Some(sid) = needs_shared_mount {
        host.side_mut().shared_mounted.insert(sid);
    }
    if let Some(sid) = host.side().closing.session().map(str::to_owned) {
        let shut = side_region_shut(host, &sid, None);
        let clock = host.clock();
        let effects = host.side_mut().closing.step(Event::Frame { clock, shut });
        if run_closing(effects, tx) {
            host.on_side_visibility_changed(tx);
            changed = true;
        }
    }
    let (has_session, has_stored_tabs, has_all_tabs) = match host.panel_session_id() {
        Some(sid) => {
            let side = host.side();
            let (has_stored, has_all) = side.sessions.get(sid).map_or((false, false), |st| {
                let has_all = !st.tab_state.tabs.all.is_empty();
                (has_all || any_tab_key(&st.tab_state, |_| true), has_all)
            });
            (true, has_stored || side.any_transient_session_tab_key(sid, |_| true), has_all)
        }
        None => (false, false, false),
    };
    if has_stored_tabs {
        let stamp = tabs_check_stamp(host);
        if host.side().tabs_stamp.get() != Some(stamp)
            && let Some(sid) = host.panel_session_id().map(str::to_owned)
        {
            let before_gen = host.side().resolved_gen.get();
            let mut mutated_side = false;
            let mut resolved_recomputed = false;
            let mut deferred_transient = false;
            let panels = all_panels(host);
            let needs_rekey = {
                let side = host.side();
                let is_legacy =
                    |k: &str| panels.iter().any(|prov| is_legacy_plugin_key(k, prov.plugin));
                side.sessions.get(&sid).is_some_and(|st| any_tab_key(&st.tab_state, &is_legacy))
                    || side.any_transient_session_tab_key(&sid, &is_legacy)
            };
            if needs_rekey {
                mutated_side = true;
                changed |= rekey_plugins(host.side_mut(), &sid, &panels);
            }
            // A plugin lists its tabs from what it kept for the session, and that is kept under
            // the session's folder: while the server hasn't listed the routed session (a
            // subagent's page at launch) its list is empty, and a tab it doesn't name isn't a
            // closed one. The check runs again when the session is listed (`tabs_check_stamp`).
            let has_transient_tab = !routed_unlisted(host)
                && host.side().sessions.get(&sid).is_some_and(|st| {
                    any_tab_key(&st.tab_state, |k| {
                        is_transient_key(k, &panels) && host.side_tab_on_active_server(k)
                    })
                });
            if has_transient_tab {
                if defer_route_settle {
                    deferred_transient = true;
                } else {
                    let prev_reg = host
                        .side()
                        .resolved
                        .borrow()
                        .as_ref()
                        .and_then(|(_, _, r)| r.clone());
                    let reg = resolve_side_region(host);
                    resolved_recomputed =
                        !matches!((&prev_reg, &reg), (Some(a), Some(b)) if Rc::ptr_eq(a, b));
                    if let Some(reg) = reg {
                        let listed: HashSet<&str> =
                            reg.entries.iter().map(|e| e.key.as_str()).collect();
                        // The side tab that left this session's strip since its last resolve, shown
                        // (a restored tab stays listed hidden until its plugin knows it). Only a tab
                        // seen leaving shuts the region: a restore or session switch finding a stale
                        // one doesn't. It's drawn while the region slides shut.
                        let left = prev_reg.as_ref().filter(|prev| prev.session_id == sid).and_then(|prev| {
                            let side = prev.strip.iter().filter(|e| e.pane != SessionPane::Bottom && !e.tab.hidden && !listed.contains(e.key.as_str()));
                            side.clone()
                                .find(|e| prev.active.as_deref() == Some(e.key.as_str()))
                                .or_else(|| side.clone().next_back())
                                .cloned()
                        });
                        drop(prev_reg);
                        let needs_prune = host.side().sessions.get(&sid).is_some_and(|st| {
                            any_tab_key(&st.tab_state, |k| {
                                !listed.contains(k)
                                    && is_transient_key(k, &panels)
                                    && host.side_tab_on_active_server(k)
                            })
                        });
                        if needs_prune {
                            mutated_side = true;
                            let foreign: Vec<String> = host.side().sessions.get(&sid).map_or_else(
                                Vec::new,
                                |st| {
                                    let t = &st.tab_state.tabs;
                                    t.all
                                        .iter()
                                        .chain(t.active.iter())
                                        .chain(t.selected.values())
                                        .chain(t.panes.keys())
                                        .chain(st.tab_state.preview.iter())
                                        .filter(|k| !host.side_tab_on_active_server(k))
                                        .cloned()
                                        .collect()
                                },
                            );
                            if let Some(st) = host.side_mut().sessions.get_mut(&sid) {
                                changed |= prune_stale_transient(
                                    &mut st.tab_state,
                                    &listed,
                                    &foreign,
                                    &panels,
                                );
                            }
                            crate::state::promote_empty_split_panes(host.side_mut(), &sid, true);
                            if let Some(left) = left {
                                changed |= shut_side_region_left_empty(host, &sid, left, tx);
                            }
                        }
                    }
                }
            }
            if !deferred_transient {
                let after = if !mutated_side
                    && !resolved_recomputed
                    && host.side().resolved_gen.get() == before_gen
                {
                    stamp
                } else {
                    tabs_check_stamp(host)
                };
                host.side().tabs_stamp.set(Some(after));
            }
        }
    }
    // A strip left empty while its region stays open shows a New tab, as Desktop's does.
    // Fast-skip when `tabs.all` is non-empty and `empty_span` is already `Outside`
    // (`sync_empty_side` would compute `open_empty = false` and return `false` without mutating),
    // or when `defer_route_settle` is active and `empty_span` is already `Outside`.
    let outside = matches!(host.side().empty_span, EmptySpan::Outside);
    let has_visible_all = has_all_tabs
        && host.panel_session_id().is_some_and(|sid| {
            host.side().sessions.get(sid).is_some_and(|st| {
                st.tab_state.tabs.all.iter().any(|k| host.side_tab_on_active_server(k))
            })
        });
    if has_session && !(defer_route_settle && outside) && (changed || !has_visible_all || !outside) {
        changed |= sync_empty_side(host, defer_route_settle);
    }
    changed
}

pub fn panels_ime(host: &mut dyn PanelsHost, ime: &Ime) -> bool {
    let any_open = side_open(host) || bottom_open(host) || host.narrow_panel_ime_active();
    if !any_open || host.composer_focused() || host.popup_holds_focus() {
        return false;
    }
    host.handle_panel_ime(ime)
}

/// Closes `key` in response to a keyboard close shortcut (`⌘W` / `Ctrl+W`), arming
/// `CloseTabGuard` when closing it empties and shuts either the side region or bottom dock.
pub fn close_side_tab_from_key(host: &mut dyn PanelsHost, key: &str, tx: &mut Tx) {
    let was_side = side_open(host);
    let was_bottom = bottom_open(host);
    close_side_tab(host, key, tx);
    if (was_side && !side_open(host)) || (was_bottom && !bottom_open(host)) {
        host.side_mut().close_guard.step(CloseTabGuardEvent::Emptied { now: tx.clock() });
    }
}

/// Single unified `⌘W` / `Ctrl+W` / File › Close Tab handler for the session side and bottom
/// panel regions (matching official `file.close` with `follows: "tab.close"`):
///
/// - If `CloseTabGuard` is still armed within its quiet window after emptying a panel region,
///   swallows the close shortcut (`true`) so repeated `⌘W` cannot close the session tab.
/// - If focus is explicitly in an open bottom dock with a closable selected tab (or shown New
///   tab), closes that bottom tab.
/// - While the side region is open (`side_open`), regardless of where keyboard focus sits
///   (composer, timeline, or side panel), closes the active visible side pane's selected closable
///   tab (or shown New tab).
/// - Otherwise (side region closed, empty, or selected tab is non-closable/pinned), returns
///   `false` so the caller falls through to closing the active session tab.
pub fn try_close_side_tab(host: &mut dyn PanelsHost, tx: &mut Tx) -> bool {
    let on_session = host.active_session_id().is_some() && !host.settings_open();
    if !on_session {
        return false;
    }

    let now = tx.clock();
    if host.side().close_guard.is_armed() {
        let event = CloseTabGuardEvent::CloseKey { now };
        let (next, effect) = host.side().close_guard.next(event);
        if next != host.side().close_guard {
            host.side_mut().close_guard.step(event);
        }
        if effect == CloseTabGuardEffect::Swallow {
            return true;
        }
    }

    let Some(sid) = host.panel_session_id().map(str::to_owned) else {
        return false;
    };

    if bottom_open(host)
        && host.side().focus.is_focused()
        && host.side().active_pane_focus == SessionPane::Bottom
    {
        let reg = resolve_side_region(host);
        if close_pane_active_tab(host, &sid, SessionPane::Bottom, reg.as_deref(), now, tx) {
            return true;
        }
    }

    if side_open(host) {
        let reg = resolve_side_region(host);
        for pane in side_close_panes(host, &sid, reg.as_deref()).into_iter().flatten() {
            if close_pane_active_tab(host, &sid, pane, reg.as_deref(), now, tx) {
                return true;
            }
        }
    }

    false
}

fn side_close_panes(host: &dyn PanelsHost, sid: &str, reg: Option<&ResolvedRegion>) -> [Option<SessionPane>; 2] {
    let has_split = reg.is_some_and(|r| !r.pane_entries(SessionPane::Split).is_empty())
        || host.side().adding.iter().any(|n| n.session_id == sid && n.pane == SessionPane::Split);
    let has_side = reg.is_some_and(|r| !r.pane_entries(SessionPane::Side).is_empty())
        || host.side().adding.iter().any(|n| n.session_id == sid && n.pane == SessionPane::Side);
    match (has_side, has_split) {
        (false, true) => [Some(SessionPane::Split), None],
        (true, false) => [Some(SessionPane::Side), None],
        (false, false) => [None, None],
        (true, true) => {
            let side = host.side();
            let preferred = if side.focus.is_focused()
                && matches!(side.active_pane_focus, SessionPane::Side | SessionPane::Split)
            {
                side.active_pane_focus
            } else if reg.is_some_and(|r| r.active_pane == SessionPane::Split) {
                SessionPane::Split
            } else {
                SessionPane::Side
            };
            let other = if preferred == SessionPane::Split { SessionPane::Side } else { SessionPane::Split };
            [Some(preferred), Some(other)]
        }
    }
}

fn close_pane_active_tab(
    host: &mut dyn PanelsHost,
    sid: &str,
    pane: SessionPane,
    reg: Option<&ResolvedRegion>,
    now: f64,
    tx: &mut Tx,
) -> bool {
    let pane_act = reg.and_then(|r| {
        let stored = if let Some(s) = host.side().sessions.get(sid) {
            &s.tab_state.tabs
        } else {
            SessionTabs::empty()
        };
        r.pane_active(pane, stored)
    });
    if let Some(nt) = shown_new_tab(host, sid, pane, pane_act.as_deref()).cloned() {
        if host.side().menu.is_open() {
            host.side_mut().menu = SideMenu::Closed;
        }
        let was_focused = host.side().focus.is_focused();
        let was_open = if pane == SessionPane::Bottom { bottom_open(host) } else { side_open(host) };
        release_pane_width_hold(host, pane);
        dismiss_side_new_tab(host, &nt.id);
        if was_focused && !host.side().focus.is_focused() {
            tx.return_focus("prompt", tx.focus_visible());
        }
        let closed_region = was_open && if pane == SessionPane::Bottom { !bottom_open(host) } else { !side_open(host) };
        if closed_region {
            tx.animated();
            crate::state::flight::note_moved(host);
            host.side_mut().close_guard.step(CloseTabGuardEvent::Emptied { now });
        } else {
            tx.instant();
        }
        return true;
    }
    let Some(act_key) = pane_act else {
        return false;
    };
    let can_close = reg
        .and_then(|r| r.entry(&act_key).map(|e| e.tab.can_close()))
        .unwrap_or(false);
    if !can_close {
        return false;
    }
    if host.side().menu.is_open() {
        host.side_mut().menu = SideMenu::Closed;
    }
    release_pane_width_hold(host, pane);
    close_side_tab_from_key(host, &act_key, tx);
    true
}

/// Dismisses an open side-panel menu or dispatches panel-scoped `Escape` handling (such as a
/// file filter or diff/file find bar) on bare `Escape`, without running user-rebindable panel
/// shortcuts.
pub fn panels_escape_key(host: &mut dyn PanelsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !is_bare_escape(ev, tx) || host.active_session_id().is_none() || host.settings_open() {
        return false;
    }
    if crate::menus::add_menu_key(host, ev, tx) {
        return true;
    }
    if host.side().menu.is_open() {
        tx.instant();
        host.side_mut().menu = SideMenu::Closed;
        return true;
    }
    (side_open(host) || bottom_open(host)) && host.handle_panel_key(ev, tx)
}

pub fn panels_key(host: &mut dyn PanelsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if is_bare_escape(ev, tx) {
        return panels_escape_key(host, ev, tx);
    }
    let on_session = host.active_session_id().is_some() && !host.settings_open();
    let region_visible = side_open(host) || bottom_open(host);
    if !on_session {
        return false;
    }

    if crate::menus::add_menu_key(host, ev, tx) {
        return true;
    }

    if ev.key == Key::Escape && host.side().menu.is_open() {
        tx.instant();
        host.side_mut().menu = SideMenu::Closed;
        return true;
    }

    // 1. Toggle side region: ⌥⌘B or Desktop's ⇧⌘R (`review.toggle`).
    if Bind::SideToggle.matches_tx(ev, tx) {
        if !host.toggle_panel_layout(false, tx) {
            toggle_side_region(host, tx);
        }
        return true;
    }

    // 2. The panels' commands (Toggle terminal, New terminal, Open review; chords in `keymap`).
    if host.handle_panel_command_key(ev, tx) {
        return true;
    }

    // 3. ⌘J toggles `SessionPane::Bottom` when bottom tabs exist.
    if Bind::BottomToggle.matches_tx(ev, tx) {
        if !host.narrow()
            && !bottom_open(host)
            && crate::dock::bottom_has_candidate(host)
            && let Some(sid) = host.panel_session_id().map(str::to_owned)
        {
            host.wake_pane_plugins(&sid, true);
        }
        if resolve_side_region(host).is_some_and(|r| r.strip.iter().any(|e| e.pane == SessionPane::Bottom)) {
            toggle_bottom_region(host, tx);
            return true;
        }
    }

    if !region_visible {
        return false;
    }

    // 4. Active panels' own scoped key handlers (e.g. Browser's ⌘L, ⌘R, ⇧⌘C, or Terminal's keys),
    // and the native views plugin panels place.
    if host.handle_panel_key(ev, tx) {
        return true;
    }

    if !host.side().focus.is_focused() {
        return false;
    }

    // While focus is inside a terminal (either its screen or its active tab), session tab
    // shortcuts (`⌘1..9`, `⌘T`, `⌘⇧T`, `⌘⇧[/]`) belong to the app's session tabs instead of the
    // side-panel strip. `Bind::TabClose` (`⌘W`) still closes the terminal in `key_terminal_in`.
    let in_terminal = host.terminal_focused(tx)
        || pane_shown_tab(host, host.side().active_pane_focus)
            .is_some_and(|k| k.starts_with("terminal:"));
    if in_terminal {
        return false;
    }

    // 5. Side-region tab strip shortcuts when focus is in the side/bottom tab strip.
    // (`Bind::TabClose` runs unconditionally through the unified `try_close_side_tab` route.)
    if Bind::PaneTabNew.matches_tx(ev, tx) {
        let pane = host.side().active_pane_focus;
        let visible = if pane == SessionPane::Bottom { bottom_open(host) } else { side_open(host) };
        let anchor_drawn = rune::memo::layout(crate::menus::pane_add_key(pane))
            .is_some_and(|r| r[2] > 0.0 && r[3] > 0.0);
        if !visible || !anchor_drawn {
            return false;
        }
        tx.instant();
        host.wake_panel_launchers();
        if resolve_side_region(host).is_none_or(|reg| crate::menus::add_menu_entries(&reg).is_empty()) {
            return false;
        }
        host.side_mut().menu = SideMenu::Add { pane, active: Some(0) };
        tx.focus_when_shown("side-add-menu", false);
        return true;
    }

    if Bind::TabReopen.matches_tx(ev, tx) {
        return reopen_closed_side_tab(host, None, tx);
    }

    // `closed-tabs.ts` sideTabShortcuts consumes numbered and previous/next tab chords
    // (tab_at, TabPrev/TabNext) even when there is no target in the focused pane.
    if let Some(idx) = Bind::tab_at(ev, tx) {
        let Some(reg) = resolve_side_region(host) else { return true };
        let keys: Vec<String> = reg
            .pane_entries(host.side().active_pane_focus)
            .into_iter()
            .map(|e| e.key.clone())
            .collect();
        let target = if idx == 8 { keys.last() } else { keys.get(idx) };
        if let Some(k) = target {
            let k = k.clone();
            select_side_tab(host, &k, tx);
        }
        return true;
    }

    if Bind::PaneTabPrev.matches_tx(ev, tx) || Bind::TabPrev.matches_tx(ev, tx) {
        select_adjacent_side_tab(host, -1, tx);
        return true;
    }
    if Bind::PaneTabNext.matches_tx(ev, tx) || Bind::TabNext.matches_tx(ev, tx) {
        select_adjacent_side_tab(host, 1, tx);
        return true;
    }

    false
}

/// The nearest other tab in `offset`'s direction, wrapping (`adjacentTabKey`).
fn adjacent(order: &[&str], current: Option<&str>, offset: i32) -> Option<String> {
    let n = order.len() as i32;
    let Some(index) = current.and_then(|c| order.iter().position(|k| *k == c)) else {
        return if offset < 0 { order.last() } else { order.first() }.map(|s| (*s).to_owned());
    };
    (1..n)
        .map(|step| order[(index as i32 + offset * step).rem_euclid(n) as usize])
        .next()
        .map(str::to_owned)
}

fn any_tab_key(tab_state: &SessionTabState, mut f: impl FnMut(&str) -> bool) -> bool {
    let t = &tab_state.tabs;
    t.all.iter().any(|k| f(k))
        || t.active.as_deref().is_some_and(&mut f)
        || t.selected.values().any(|k| f(k))
        || t.panes.keys().any(|k| f(k))
        || tab_state.preview.as_deref().is_some_and(f)
}

/// Removes unlisted transient keys from `all`, `panes`, `active`, `selected`, and `preview`,
/// mirroring `persist::scrub_legacy_perf` so closed/restarted tabs cannot linger as active.
fn prune_stale_transient(
    tab_state: &mut SessionTabState,
    listed: &HashSet<&str>,
    preserve: &[String],
    panels: &[PanelRegistration],
) -> bool {
    let is_preserved = |k: &str| preserve.iter().any(|p| p == k);
    let is_stale = |k: &str| !listed.contains(k) && !is_preserved(k) && is_transient_key(k, panels);
    let tabs = &mut tab_state.tabs;
    let mut changed = false;

    let before_all = tabs.all.len();
    tabs.all.retain(|k| !is_stale(k));
    changed |= tabs.all.len() != before_all;

    let stale_active_pane = tabs
        .active
        .as_deref()
        .filter(|k| is_stale(k))
        .map(|k| session_tab_pane(tabs, k));

    let before_panes = tabs.panes.len();
    tabs.panes.retain(|k, _| !is_stale(k));
    changed |= tabs.panes.len() != before_panes;

    if let Some(pane) = stale_active_pane {
        tabs.active = tabs
            .all
            .iter()
            .find(|k| !is_preserved(k) && session_tab_pane(tabs, k) == pane)
            .or_else(|| tabs.all.iter().find(|k| !is_preserved(k)))
            .cloned();
        changed = true;
    }

    let stale_panes: Vec<SessionPane> = tabs
        .selected
        .iter()
        .filter(|(_, k)| is_stale(k.as_str()))
        .map(|(&pane, _)| pane)
        .collect();
    for pane in stale_panes {
        match tabs
            .all
            .iter()
            .find(|k| !is_preserved(k) && session_tab_pane(tabs, k) == pane)
            .cloned()
        {
            Some(next) => {
                tabs.selected.insert(pane, next);
            }
            None => {
                tabs.selected.remove(&pane);
            }
        }
        changed = true;
    }

    if tab_state.preview.as_deref().is_some_and(is_stale) {
        tab_state.preview = None;
        changed = true;
    }

    changed |= crate::tabs::rebalance_split_pane(tabs);

    changed
}

fn is_transient_key(key: &str, panels: &[PanelRegistration]) -> bool {
    panels
        .iter()
        .any(|p| p.transient && key.strip_prefix(p.plugin).is_some_and(|r| r.starts_with(':')))
}

fn legacy_plugin_rest<'a>(key: &'a str, plugin: &str) -> Option<&'a str> {
    key.strip_prefix("plugin:")?.strip_prefix(plugin)?.strip_prefix('.')
}

fn is_legacy_plugin_key(key: &str, plugin: &str) -> bool {
    legacy_plugin_rest(key, plugin).is_some()
}

/// Moves registered plugins' tabs stored under the host's old `plugin` panel
/// (`plugin:<plugin>.<panel>`, `plugin:<plugin>.<panel>/<instance>`) to their own namespaces,
/// sharing `SideState::rekey_session_tabs_with` so transient references and `tabs.selected` stay
/// consistent with `rekey_session_tabs`.
fn rekey_plugins(side: &mut SideState, session_id: &str, panels: &[PanelRegistration]) -> bool {
    side.rekey_session_tabs_with(session_id, |k| {
        panels.iter().find_map(|prov| {
            let rest = legacy_plugin_rest(k, prov.plugin)?;
            Some(panel_key(prov.plugin, rest.split_once('/').map_or(rest, |(_, instance)| instance)))
        })
    })
}
