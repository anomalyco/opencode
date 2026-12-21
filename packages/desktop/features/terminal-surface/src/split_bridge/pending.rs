//! Pending overlay action state, snapshot identity tokens, and origin validation for the lazy
//! `terminal_overlays` WebAssembly split boundary.

#![forbid(unsafe_code)]

use rune::PointerPress;

use crate::{TerminalSurfaceHost, TerminalWorkspace, ops, panel_key, rename};

/// Snapshot identity captured when a link-follow click is deferred while `terminal_overlays`
/// downloads, ensuring replay never opens a different link after output, scroll, or resize.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LinkSnapToken {
    generation: u64,
    written: u64,
    scroll_offset: u64,
    grid: (u16, u16),
    alt_screen: bool,
    row_id: u128,
    row_hash: u64,
}

pub(super) enum PendingAction {
    Find { wk: String, tid: String },
    Menu { wk: String, tid: String, origin_active: Option<String>, press: PointerPress },
    TabMenu { wk: String, id: String, origin_active: Option<String>, press: PointerPress },
    RenameStart { wk: String, id: String, origin_active: Option<String>, source: rename::Source },
    FollowLink {
        wk: String,
        tid: String,
        origin_active: Option<String>,
        pos: (u16, u16),
        flags: (bool, bool),
        snap: LinkSnapToken,
    },
}

impl PendingAction {
    pub(super) fn is_visual(&self) -> bool {
        matches!(self, Self::Find { .. })
    }

    pub(super) fn matches_workspace(&self, ws_key: &str) -> bool {
        match self {
            Self::Find { wk, .. }
            | Self::Menu { wk, .. }
            | Self::TabMenu { wk, .. }
            | Self::RenameStart { wk, .. }
            | Self::FollowLink { wk, .. } => wk == ws_key,
        }
    }

    pub(super) fn matches_tab(&self, ws_key: &str, tab_id: &str) -> bool {
        match self {
            Self::Find { wk, tid }
            | Self::Menu { wk, tid, .. }
            | Self::FollowLink { wk, tid, .. } => wk == ws_key && tid == tab_id,
            Self::TabMenu { wk, id, .. } | Self::RenameStart { wk, id, .. } => {
                wk == ws_key && id == tab_id
            }
        }
    }

    pub(super) fn matches_server(&self, server_base: &str) -> bool {
        let wk = match self {
            Self::Find { wk, .. }
            | Self::Menu { wk, .. }
            | Self::TabMenu { wk, .. }
            | Self::RenameStart { wk, .. }
            | Self::FollowLink { wk, .. } => wk,
        };
        wk.split_once('\0').is_some_and(|(srv, _)| srv == server_base)
    }
}

pub(super) fn effective_active_tab(ws: &TerminalWorkspace) -> Option<&str> {
    ws.active.as_deref().or_else(|| ws.tabs.first().map(|t| t.id.as_str()))
}

pub(super) fn capture_workspace_active(host: &dyn TerminalSurfaceHost, wk: &str) -> Option<String> {
    host.terminal_untracked()
        .workspaces
        .get(wk)
        .and_then(|ws| effective_active_tab(ws).map(str::to_owned))
}

pub(super) fn capture_active_origin(host: &dyn TerminalSurfaceHost) -> Option<(String, Option<String>)> {
    let wk = ops::active_terminal_workspace_key(host)?;
    let active = capture_workspace_active(host, &wk);
    Some((wk, active))
}

pub(super) fn capture_link_token(
    host: &dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    row: u16,
) -> Option<LinkSnapToken> {
    let tab = ops::terminal_tab_untracked(host, wk, tid)?;
    let snap = tab.session.snapshot();
    let generation = tab.session.generation();
    let row_data = snap.screen_rows.get(usize::from(row))?;
    Some(LinkSnapToken {
        generation,
        written: snap.written,
        scroll_offset: snap.scrollbar.offset,
        grid: (snap.cols, snap.rows),
        alt_screen: snap.alt_screen,
        row_id: row_data.id,
        row_hash: row_data.content_hash,
    })
}

fn routed_workspace<'a>(host: &'a dyn TerminalSurfaceHost, wk: &str) -> Option<&'a TerminalWorkspace> {
    let server_ok = host.is_story_stage()
        || (host.is_checked_out_server_routed()
            && wk.split_once('\0').is_some_and(|(srv, _)| srv == ops::server_id_str(host)));
    if !server_ok || ops::active_terminal_workspace_key(host).as_deref() != Some(wk) {
        return None;
    }
    host.terminal_untracked().workspaces.get(wk)
}

pub(super) fn tab_is_active_routed(
    host: &dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    narrow_layout: bool,
) -> bool {
    let Some(ws) = routed_workspace(host, wk) else {
        return false;
    };
    if effective_active_tab(ws) != Some(tid) || !ws.tabs.iter().any(|t| t.id == tid) {
        return false;
    }
    if narrow_layout {
        return host.narrow_terminal_active();
    }
    host.side_tab_visible(&panel_key(tid))
}

/// Validates a deferred pointer action (`Menu` or `FollowLink`) that may target a visible sibling
/// tab in a split/bottom pane without making it `ws.active`: requires `ws.active` unchanged, the
/// target tab still present, and the tab still visible in its pane. In narrow layout, stored desktop
/// pane openness (`side_tab_visible`) is never consulted so actions cannot replay over conversation.
pub(super) fn tab_is_visible_routed(
    host: &dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    origin_active: Option<&str>,
    narrow_layout: bool,
) -> bool {
    let Some(ws) = routed_workspace(host, wk) else {
        return false;
    };
    let active = effective_active_tab(ws);
    if active != origin_active || !ws.tabs.iter().any(|t| t.id == tid) {
        return false;
    }
    if narrow_layout {
        return host.narrow_terminal_active() && active == Some(tid);
    }
    host.side_tab_visible(&panel_key(tid))
}

/// Validates a deferred wide tab-strip action (`TabMenu` or `RenameStart`); rejected in narrow
/// layout because `narrow::view` renders its own strip without `side_ops::tab_label`.
pub(super) fn tab_label_matches_origin(
    host: &dyn TerminalSurfaceHost,
    wk: &str,
    id: &str,
    origin_active: Option<&str>,
    narrow_layout: bool,
) -> bool {
    if narrow_layout {
        return false;
    }
    let Some(ws) = routed_workspace(host, wk) else {
        return false;
    };
    effective_active_tab(ws) == origin_active && ws.tabs.iter().any(|t| t.id == id)
}
