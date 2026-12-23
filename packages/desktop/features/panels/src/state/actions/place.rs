//! Placing a tab in a pane: open (optionally as a preview) or show it, reveal its pane and wake
//! its plugin.

use std::collections::HashSet;

use rune::Tx;

use crate::host::PanelsHost;
use crate::state::{CloseTabGuardEvent, Visibility, WidthHoldEvent, all_panels, resolve_side_region};
use crate::tabs::{open_session_tab, place_session_tabs, preview_session_tab, session_tab_pane, split_panel_key};
use crate::SessionPane;

use super::{focus_panel_tab, prune_chosen_new_tab, set_side_open, view_session, with_session_mut};

enum PlaceMode {
    Open { target: Option<SessionPane>, preview: bool, first: bool },
    Show { target: Option<SessionPane> },
}

/// Resolves `session_id`'s root strip, ensures the plugin is loaded, places `key` per `mode`,
/// reveals and wakes its pane, notifies its provider, and updates the narrow-screen view.
fn activate_placed_tab(host: &mut dyn PanelsHost, session_id: &str, key: &str, mode: PlaceMode) {
    if !host.side_tab_on_active_server(key) { return; }
    // A child session's tabs are its root's (`PanelsHost::panel_root`).
    let strip = host.panel_root(session_id).to_owned();
    let session_id = strip.as_str();
    let plugin = split_panel_key(key).map(|(pl, _)| pl);
    if let Some(pl) = plugin {
        host.ensure_panel_plugin(pl);
    }
    let was = host
        .side()
        .sessions
        .get(session_id)
        .map_or((Visibility::Unseen, false), |st| (st.visibility, st.bottom_open));
    let was_shared = host.side().shared_open;
    let shared = host.shared_side_panel();
    let is_active = host.is_checked_out_server_routed() && host.panel_session_id() == Some(session_id);
    let was_side_open = if shared { was_shared.unwrap_or(false) } else { was.0.open() };
    let panel = plugin.and_then(|pl| all_panels(host).into_iter().find(|p| p.plugin == pl));

    let (focus_pane, pre_woken, actual_pane) = match mode {
        PlaceMode::Open { target, preview, first } => {
            let pane_choice = target.or_else(|| panel.map(|p| p.default_pane));
            let pre_woken = if is_active && !host.narrow() {
                let target_is_bottom = pane_choice == Some(SessionPane::Bottom);
                let was_open = if target_is_bottom { was.1 } else { was_side_open };
                (!was_open).then(|| {
                    host.wake_pane_plugins(session_id, target_is_bottom);
                    target_is_bottom
                })
            } else {
                None
            };
            let transient_launchers: HashSet<String> = is_active
                .then(|| resolve_side_region(host))
                .flatten()
                .filter(|r| r.session_id == session_id)
                .map(|r| r.entries.iter().filter(|e| e.tab.transient).map(|e| e.key.clone()).collect())
                .unwrap_or_default();
            let actual_pane = with_session_mut(host.side_mut(), session_id, |st| {
                st.tab_state = if preview {
                    preview_session_tab(&st.tab_state, key, &transient_launchers, pane_choice)
                } else {
                    open_session_tab(&st.tab_state, key, &transient_launchers, first, pane_choice)
                };
                session_tab_pane(&st.tab_state.tabs, key)
            });
            (true, pre_woken, actual_pane)
        }
        PlaceMode::Show { target } => {
            let fallback = panel.map(|p| p.home_pane(host));
            let prefix = plugin.map(|pl| format!("{pl}:")).unwrap_or_default();
            let actual_pane = with_session_mut(host.side_mut(), session_id, |st| {
                let sibling = st.tab_state.tabs.all.iter().any(|k| k.starts_with(&prefix));
                let mut next = st.tab_state.tabs.clone();
                if !next.all.iter().any(|k| k == key) {
                    next.all.push(key.to_owned());
                }
                next.active = Some(key.to_owned());
                let target = target.or(if sibling { None } else { fallback });
                st.tab_state.tabs = place_session_tabs(&st.tab_state.tabs, next, target);
                session_tab_pane(&st.tab_state.tabs, key)
            });
            (false, None, actual_pane)
        }
    };

    let opened_pane = {
        let side = host.side_mut();
        let mut revealed = None;
        if actual_pane == SessionPane::Bottom {
            with_session_mut(side, session_id, |st| st.bottom_open = true);
            if !was.1 {
                revealed = Some(true);
            }
        } else if is_active || !shared {
            set_side_open(side, shared, session_id, true);
            if !was_side_open {
                revealed = Some(false);
            }
        }
        if is_active && focus_pane {
            side.width_holds[actual_pane as usize].step(WidthHoldEvent::Release);
            side.focus.focus();
            side.active_pane_focus = actual_pane;
        }
        side.adding.retain(|n| !(n.session_id == session_id && n.pane == actual_pane));
        prune_chosen_new_tab(side);
        if is_active && !side.background_open.is_active() {
            side.close_guard.step(CloseTabGuardEvent::RegionOpened);
        }
        revealed
    };
    if is_active && !host.narrow() && let Some(is_bottom) = opened_pane && pre_woken != Some(is_bottom) {
        host.wake_pane_plugins(session_id, is_bottom);
    }

    // The tab's panel and the narrow window's view hear of the session on the page.
    let view = view_session(host, session_id);
    focus_panel_tab(host, &view, key, !is_active);
    // A background open (`keeping_keyboard`) keeps the narrow-screen view while leaving the pane
    // revealed for when the window widens (`packages/app/src/runtime/plugin/host-apis.tsx:793-806`).
    if !host.side().background_open.is_active() && host.place_narrow(&view, key, was) && shared {
        host.side_mut().shared_open = was_shared;
    }
}

/// Opens or focuses `key` (`"{plugin}:{tab_id}"`) in `session_id` (defaults to active session).
pub fn open_side_tab_for_session(
    host: &mut dyn PanelsHost,
    session_id: &str,
    key: &str,
    target_pane: Option<SessionPane>,
    preview: bool,
    first: bool,
) {
    activate_placed_tab(host, session_id, key, PlaceMode::Open { target: target_pane, preview, first });
}

/// Desktop's `layout.open(key, session, { tab: "select" })`: adds `key` at the strip's end
/// when it isn't there, without replacing a preview tab, selects it, and shows its pane. A
/// new tab lands in `target`, else beside its plugin's last tab, else in its panel's default
/// pane.
pub fn show_side_tab(host: &mut dyn PanelsHost, session_id: &str, key: &str, target: Option<SessionPane>) {
    activate_placed_tab(host, session_id, key, PlaceMode::Show { target });
}

pub fn open_side_tab(
    host: &mut dyn PanelsHost,
    key: &str,
    target_pane: Option<SessionPane>,
    preview: bool,
    first: bool,
    tx: &mut Tx,
) {
    if !host.side_tab_on_active_server(key) { return; }
    let Some(sid) = host.active_session_id().map(str::to_owned) else { return };
    open_side_tab_for_session(host, &sid, key, target_pane, preview, first);
    host.on_side_visibility_changed(tx);
}
