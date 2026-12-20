//! Terminal memory accounting ([`TerminalPane::estimated_bytes`]) and explicit hidden `GRID_ROWS`
//! rest/idle trimming ([`GridTrim`]).

#![forbid(unsafe_code)]

use std::time::Duration;

use rune::Tx;
use rune::machine::Effects;
use rune::time::Instant;

use crate::poll::SideVisCache;
use crate::{TerminalPane, TerminalSurfaceHost, TerminalTab, TerminalWorkspace, grid, ops, persist};

/// Grace period a hidden terminal tab retains its shaped `GRID_ROWS` before automatic eviction.
pub const HIDDEN_GRID_TRIM_DELAY: Duration = Duration::from_secs(10);

/// Explicit rest/idle eviction machine for hidden `GRID_ROWS` caches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GridTrim {
    /// No hidden tabs in this window hold cached `GRID_ROWS`.
    #[default]
    Clean,
    /// At least one hidden tab holds cached `GRID_ROWS`; scheduled to wake and evict at `trim_at`.
    Waiting { trim_at: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridTrimEvent {
    /// Evaluated on poll with whether any hidden tab's grace window expired and the earliest
    /// expiry instant among remaining hidden tabs.
    Tick { has_expired: bool, next_future: Option<Instant>, now: Instant },
    /// Explicit rest/clear hook flushed hidden caches directly.
    Cleared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridTrimEffect {
    /// Evict hidden tabs owned by this window whose grace deadline has elapsed.
    TrimExpired,
    /// Schedule a one-shot wake so eviction still runs when the window goes idle.
    Wake(Duration),
}

impl GridTrim {
    pub fn step(&mut self, event: GridTrimEvent) -> Effects<GridTrimEffect> {
        match (*self, event) {
            (_, GridTrimEvent::Cleared)
            | (_, GridTrimEvent::Tick { has_expired: false, next_future: None, .. }) => {
                *self = Self::Clean;
                Effects::none()
            }
            (prev, GridTrimEvent::Tick { has_expired: false, next_future: Some(at), now }) => {
                *self = Self::Waiting { trim_at: at };
                if prev == (Self::Waiting { trim_at: at }) {
                    Effects::none()
                } else {
                    Effects::one(GridTrimEffect::Wake(at.saturating_duration_since(now)))
                }
            }
            (_, GridTrimEvent::Tick { has_expired: true, next_future: None, .. }) => {
                *self = Self::Clean;
                Effects::one(GridTrimEffect::TrimExpired)
            }
            (_, GridTrimEvent::Tick { has_expired: true, next_future: Some(at), now }) => {
                *self = Self::Waiting { trim_at: at };
                Effects::two(GridTrimEffect::TrimExpired, GridTrimEffect::Wake(at.saturating_duration_since(now)))
            }
        }
    }
}

/// Zero-allocation lookup of the host window's active terminal workspace.
fn active_workspace(host: &dyn TerminalSurfaceHost) -> Option<&TerminalWorkspace> {
    let pane = host.terminal_untracked();
    if host.is_story_stage() {
        return pane.workspaces.get(host.story_workspace_key());
    }
    let sid = host.active_session_id()?;
    let srv = ops::server_id_str(host);
    let root = host.panel_root(sid);
    pane.workspaces
        .iter()
        .find(|(k, _)| k.split_once('\0') == Some((srv, root)))
        .map(|(_, ws)| ws)
}

#[inline]
fn active_tab_id(ws: &TerminalWorkspace) -> Option<&str> {
    ws.active.as_deref().or_else(|| ws.tabs.first().map(|t| t.id.as_str()))
}

fn is_tab_visible(
    host: &dyn TerminalSurfaceHost,
    active_ws: Option<&TerminalWorkspace>,
    vis: &SideVisCache,
    story: bool,
    tab_id: &str,
    pkey: &str,
) -> bool {
    let Some(ws) = active_ws else { return false };
    if story {
        return active_tab_id(ws) == Some(tab_id);
    }
    ws.tabs.iter().any(|t| t.id == tab_id)
        && vis.peek(tab_id).unwrap_or_else(|| host.side_tab_visible(pkey))
}

/// Zero-allocation per-frame check that evicts hidden tabs' `GRID_ROWS` caches after
/// [`HIDDEN_GRID_TRIM_DELAY`] while keeping active visible tabs (including narrow-mode and
/// multi-window visible tabs) 100% warm. Schedules a one-shot wake so idle windows still trim.
pub(crate) fn poll_hidden_grid_trim(
    host: &mut dyn TerminalSurfaceHost,
    tx: &mut Tx,
    vis: &mut SideVisCache,
) {
    if !grid::has_cached_rows() {
        if host.terminal_untracked().grid_trim != GridTrim::Clean {
            drop(host.terminal_mut().grid_trim.step(GridTrimEvent::Cleared));
        }
        return;
    }
    let story = host.is_story_stage();
    // Fast path: when `GridTrim::Clean` and `GRID_ROWS` holds only a single wide/story-visible tab
    // of the active workspace, `scan_hidden_rows` would only refresh `TabVis::Shown { narrow: false }`
    // (whose timestamp is never read) and stay `Clean`. Skip `Instant::now()` and `pane_owns_tab`.
    if host.terminal_untracked().grid_trim == GridTrim::Clean
        && let Some(ws) = active_workspace(host)
    {
        let active_id = active_tab_id(ws);
        if story {
            if active_id.is_some_and(grid::only_cached_tab_is_shown) {
                return;
            }
        } else {
            let matches_focus = vis.focus_id().is_some_and(|fid| {
                ws.tabs.iter().any(|t| t.id == fid) && grid::only_cached_tab_is_shown(fid)
            });
            if matches_focus {
                return;
            }
            let same_as_focus = active_id.is_some() && active_id == vis.focus_id();
            if !same_as_focus
                && let Some(id) = active_id
                && grid::only_cached_tab_is_shown(id)
                && ws.tabs.iter().any(|t| t.id == id)
                && vis.is_visible(host, id)
            {
                return;
            }
        }
    }
    let now = Instant::now();
    let (has_expired, next_future) = {
        let active_ws = active_workspace(host);
        grid::scan_hidden_rows(
            host.terminal_untracked(),
            |tab_id, pkey| is_tab_visible(host, active_ws, vis, story, tab_id, pkey),
            now,
            HIDDEN_GRID_TRIM_DELAY,
        )
    };
    let cur = host.terminal_untracked().grid_trim;
    let steady = !has_expired
        && match (cur, next_future) {
            (GridTrim::Clean, None) => true,
            (GridTrim::Waiting { trim_at }, Some(at)) if trim_at == at => true,
            _ => false,
        };
    if steady {
        return;
    }
    let effects = host.terminal_mut().grid_trim.step(GridTrimEvent::Tick { has_expired, next_future, now });
    for effect in effects {
        match effect {
            GridTrimEffect::TrimExpired => {
                let _ = grid::evict_expired_rows(host.terminal_untracked(), now, HIDDEN_GRID_TRIM_DELAY);
            }
            GridTrimEffect::Wake(after) => tx.wake_after(after),
        }
    }
}

impl TerminalPane {
    /// Approximate total heap bytes retained across live terminal sessions, unhydrated `stored`
    /// workspace metadata, `persist::CACHE`, and thread-local `GRID_ROWS` caches.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self
            .workspaces
            .capacity()
            .saturating_mul(std::mem::size_of::<(String, TerminalWorkspace)>() + 8);
        for (wk, ws) in &self.workspaces {
            total = total
                .saturating_add(wk.capacity())
                .saturating_add(ws.directory.capacity())
                .saturating_add(ws.active.as_ref().map_or(0, String::capacity))
                .saturating_add(ws.failure.as_ref().map_or(0, String::capacity))
                .saturating_add(ws.tabs.capacity().saturating_mul(std::mem::size_of::<TerminalTab>()));
            for tab in &ws.tabs {
                total = total
                    .saturating_add(tab.id.capacity())
                    .saturating_add(tab.title.capacity())
                    .saturating_add(tab.cwd.capacity())
                    .saturating_add(tab.preedit.as_ref().map_or(0, |p| p.text.capacity()))
                    .saturating_add(tab.find.as_ref().map_or(0, |f| f.text.capacity()))
                    .saturating_add(tab.session.estimated_bytes());
            }
        }

        total = total.saturating_add(
            self.stored
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, persist::StoredWorkspace)>() + 8),
        );
        for (wk, sw) in &self.stored {
            total = total
                .saturating_add(wk.capacity())
                .saturating_add(sw.estimated_bytes());
        }

        total = total.saturating_add(self.lru_order.capacity().saturating_mul(std::mem::size_of::<String>()));
        for k in &self.lru_order {
            total = total.saturating_add(k.capacity());
        }

        if let Ok(shells) = self.server_shells.try_borrow() {
            total = total.saturating_add(
                shells
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(String, Option<String>)>() + 8),
            );
            for (k, v) in shells.iter() {
                total = total
                    .saturating_add(k.capacity())
                    .saturating_add(v.as_ref().map_or(0, String::capacity));
            }
        }

        total
            .saturating_add(self.idle_detach.estimated_bytes())
            .saturating_add(persist::cache_estimated_bytes())
            .saturating_add(grid::grid_rows_estimated_bytes())
    }
}
