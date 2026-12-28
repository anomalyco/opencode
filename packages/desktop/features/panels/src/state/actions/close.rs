//! Closing a side tab (and the New-tab / closing-animation follow-ups) and reopening the last one.

use std::rc::Rc;

use rune::Tx;

use crate::closing::Event as ClosingEvent;
use crate::host::PanelsHost;
use crate::keys::run_closing;
use crate::state::resolve::resolve_side_region_for;
use crate::state::{
    CloseTabGuardEvent, ResolvedEntry, ResolvedRegion, SideMenu, find_panel, flight, panes_shown,
    release_strip_width_holds, resolve_side_region, session_side_mut, side_open, side_stored_open,
};
use crate::tabs::{ClosedSideTab, close_session_tab, push_closed_tab, session_tab_pane, split_panel_key, take_closed_tab};
use crate::{ClosedTabInfo, SessionPane};

use super::{
    finish_show_pane_tab, focus_panel_tab, open_side_tab_for_session, prune_chosen_new_tab,
    reconcile_pane_focus_after_close, set_side_open, view_session,
};

pub fn close_side_tab(host: &mut dyn PanelsHost, key: &str, tx: &mut Tx) {
    let Some(sid) = host.panel_session_id().map(str::to_owned) else { return };
    close_side_tab_for_session(host, &sid, key, true, tx);
}

/// Closes `key` in `sid`'s strip (resolved through `PanelsHost::panel_root`). When
/// `is_foreground` is false (or `sid` is not the active strip), keeps foreground menus,
/// `shared_open`, closing animation, visibility callbacks, and focus untouched.
pub fn close_side_tab_for_session(
    host: &mut dyn PanelsHost,
    sid: &str,
    key: &str,
    is_foreground: bool,
    tx: &mut Tx,
) {
    if !host.side_tab_on_active_server(key) { return; }
    let sid = host.panel_root(sid).to_owned();
    let is_foreground = is_foreground && host.panel_session_id() == Some(sid.as_str());
    let was = if is_foreground { panes_shown(host) } else { (false, false) };
    // The tab's panel hears of the session it drew for.
    let view = if is_foreground { view_session(host, &sid) } else { sid.clone() };
    let resolve = |host: &dyn PanelsHost| -> Option<Rc<ResolvedRegion>> {
        if is_foreground {
            resolve_side_region(host)
        } else {
            Some(Rc::new(resolve_side_region_for(host, sid.clone(), view.clone(), false)))
        }
    };
    if is_foreground {
        host.side_mut().menu.close_tab_menu();
    }
    let reg = resolve(host);
    let entry = reg.as_ref().and_then(|r| r.entry(key)).cloned();
    if entry.as_ref().is_some_and(|e| !e.tab.can_close()) {
        return;
    }

    // Capture ClosedSideTab before removing the tab so the provider can still read its URL/state.
    let now_ms = host.now_ms();
    let closed_record = entry.as_ref().and_then(|e| {
        let info = e.provider.closed_info(host, &view, &e.tab);
        match info {
            ClosedTabInfo::Deny => None,
            ClosedTabInfo::Default if e.provider.transient || e.tab.transient => None,
            ClosedTabInfo::Default => Some(ClosedSideTab {
                key: key.to_owned(),
                title: e.tab.title.clone(),
                icon_name: None,
                file: e.tab.file.clone(),
                detail: None,
                data: None,
                closed_ms: now_ms,
            }),
            ClosedTabInfo::Allow(custom) => Some(ClosedSideTab {
                key: key.to_owned(),
                title: custom.title.unwrap_or_else(|| e.tab.title.clone()),
                icon_name: custom.icon_name,
                file: e.tab.file.clone(),
                detail: custom.detail,
                data: custom.data,
                closed_ms: now_ms,
            }),
        }
    });

    let was_pane = {
        let st = session_side_mut(host, &sid);
        if let Some(rec) = closed_record {
            push_closed_tab(&mut st.closed, rec);
        }
        let p = session_tab_pane(&st.tab_state.tabs, key);
        st.tab_state = close_session_tab(&st.tab_state, key);
        p
    };

    crate::width::clear_panel_compact(host, &sid, key);
    tx.request_cold_trim();
    if let Some(e) = &entry {
        host.on_side_tab_closing(&view, key, was_pane, tx);
        e.provider.close(host, &view, &e.tab.id, tx);
    }

    // As Desktop's region `close`: the bottom pane shuts with its last tab, and the side region
    // only once the whole strip is empty with no New tab left in its side pane. A side pane
    // whose last tab closed while the bottom pane holds one stays open on the empty pane.
    let next_reg = resolve(host);
    let strip_empty = next_reg.as_ref().is_none_or(|r| r.strip.is_empty());
    let side_new = host.side().adding.iter().any(|n| n.session_id == sid && n.pane != SessionPane::Bottom);
    let any_bottom = next_reg.as_ref().is_some_and(|r| r.strip.iter().any(|e| e.pane == SessionPane::Bottom));
    if was_pane == SessionPane::Bottom && !any_bottom {
        let side = host.side_mut();
        side.sessions.entry(sid.clone()).or_default().bottom_open = false;
        side.adding.retain(|n| !(n.session_id == sid && n.pane == SessionPane::Bottom));
        prune_chosen_new_tab(side);
        if is_foreground {
            side.menu = SideMenu::Closed;
        }
    }
    if was_pane != SessionPane::Bottom {
        super::promote_empty_split_panes(host.side_mut(), &sid, is_foreground);
    }
    if is_foreground
        && was_pane == SessionPane::Split
        && next_reg.as_ref().is_none_or(|r| !r.strip.iter().any(|e| e.pane == SessionPane::Split))
    {
        host.side_mut().menu = SideMenu::Closed;
    }
    if !is_foreground {
        if strip_empty && !side_new && !host.shared_side_panel() {
            session_side_mut(host, &sid).visibility.step(false);
        }
        return;
    }
    if strip_empty && !side_new && side_stored_open(host) {
        let held = entry.filter(|_| was_pane != SessionPane::Bottom);
        shut_side_region(host, &sid, held, was_pane, next_reg.as_deref(), tx);
        return;
    }
    reconcile_pane_focus_after_close(host, &sid, was_pane, next_reg.as_deref(), Some(&mut *tx));
    if was_pane == SessionPane::Bottom {
        finish_show_pane_tab(host, was, tx);
        return;
    }
    // Remaining tabs close the gap at once (docs/kit-design.md: immediate).
    tx.instant();
    if let Some(active) = next_reg.as_ref().and_then(|r| r.active.as_deref()) {
        focus_panel_tab(host, &view, active, false);
    }
    host.on_side_visibility_changed(tx);
}

/// Shuts the routed session's side region once its strip has emptied with no New tab left in its
/// side pane, as closing its last tab does. Covers the last tab leaving on its own: a transient
/// tab whose plugin stopped listing it, such as a terminal whose shell exited. The official app
/// left the region open on a New tab there; it shuts here so `exit` matches the tab's close button.
pub(crate) fn shut_side_region_left_empty(
    host: &mut dyn PanelsHost,
    sid: &str,
    left: ResolvedEntry,
    tx: &mut Tx,
) -> bool {
    if host.panel_session_id() != Some(sid) || !side_stored_open(host) {
        return false;
    }
    if host.side().adding.iter().any(|n| n.session_id == sid && n.pane != SessionPane::Bottom) {
        return false;
    }
    let reg = resolve_side_region(host);
    if reg.as_ref().is_some_and(|r| !r.strip.is_empty()) {
        return false;
    }
    shut_side_region(host, sid, Some(left), SessionPane::Side, reg.as_deref(), tx);
    true
}

/// Slides `sid`'s side region shut on its spring, drawing `held` (the tab that left it) until it
/// lands, and moves focus off the panel when nothing populated remains.
fn shut_side_region(
    host: &mut dyn PanelsHost,
    sid: &str,
    held: Option<ResolvedEntry>,
    was_pane: SessionPane,
    next_reg: Option<&ResolvedRegion>,
    tx: &mut Tx,
) {
    // Restore animation in case the closing tab's provider or poll caller requested `tx.instant()`.
    tx.animated();
    flight::note_moved(host);
    let at = host.clock();
    let shared = host.shared_side_panel();
    let effects = {
        let side = host.side_mut();
        set_side_open(side, shared, sid, false);
        side.menu = SideMenu::Closed;
        held.map(|entry| side.closing.step(ClosingEvent::LastTabClosed { session_id: sid.to_owned(), entry: Box::new(entry), at }))
    };
    reconcile_pane_focus_after_close(host, sid, was_pane, next_reg, Some(&mut *tx));
    if let Some(effects) = effects {
        run_closing(effects, tx);
    }
    host.on_side_visibility_changed(tx);
}

pub fn reopen_closed_side_tab(host: &mut dyn PanelsHost, key: Option<&str>, tx: &mut Tx) -> bool {
    let Some(sid) = host.panel_session_id().map(str::to_owned) else {
        return false;
    };
    if host.side().sessions.get(&sid).is_none_or(|st| st.closed.is_empty()) {
        return false;
    }
    let Some(closed) = take_closed_tab(&mut session_side_mut(host, &sid).closed, key) else {
        return false;
    };
    release_strip_width_holds(host);
    host.side_mut().close_guard.step(CloseTabGuardEvent::RegionOpened);
    if side_open(host) {
        tx.instant();
    }
    let view = view_session(host, &sid);
    if let Some((plugin, tab_id)) = split_panel_key(&closed.key)
        && let Some(prov) = find_panel(host, plugin)
        && prov.restore(host, &view, tab_id, closed.data.as_deref(), tx)
    {
        host.on_side_visibility_changed(tx);
        return true;
    }
    open_side_tab_for_session(host, &sid, &closed.key, None, false, false);
    host.on_side_visibility_changed(tx);
    true
}
