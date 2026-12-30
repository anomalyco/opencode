//! How the session row splits between the chat panel and the side region
//! (`session/session-panel-width.ts`, `session/screen-layout.ts`). The side region has no width of
//! its own: the chat panel keeps one (600 until the divider is dragged, then the session's own) and
//! the side region takes the rest of the row, so it grows with the window rather than the chat.
//!
//! Also owns transient per-window compact (tape) panel size overrides so any panel can collapse
//! below the drag minimum without mutating persisted `session_width` / `bottom_height` (including
//! `None`/unset) or shrinking sibling tabs.

use std::collections::HashSet;

use crate::SessionPane;
use crate::host::PanelsHost;
use crate::resize::DragAxis;
use crate::state::{
    BOTTOM_DEFAULT_H, SPLIT_DEFAULT_RATIO, SessionSideState, all_panels, bottom_open,
    live_new_tabs, shown_new_tab, side_open,
};
use crate::tabs::{session_pane_tab, session_tab_pane};

/// `DEFAULT_SESSION_WIDTH` (`shell/state/layout.tsx`).
pub const SESSION_DEFAULT_W: f32 = 600.0;
/// `SESSION_PANEL_WIDTH_MIN`: room for the session header's title beside its controls.
pub const SESSION_MIN_W: f32 = 400.0;
/// `SIDE_PANE_WIDTH_MIN`: how narrow a drag takes the side region.
pub const SIDE_PANE_MIN_W: f32 = 320.0;
/// Transient compact (tape) bar height for Bottom pane when sibling tabs keep the strip shown.
pub const COMPACT_BOTTOM_BAR_H: f32 = 28.0;
/// Transient compact (tape) total card height for Bottom pane when it is the sole tab (chromeless).
pub const COMPACT_BOTTOM_H: f32 = 46.0;
/// Transient compact (tape) total card height for Bottom pane when sibling tabs keep the bar open.
pub const COMPACT_BOTTOM_WITH_BAR_H: f32 = 80.5;
/// Transient compact (tape) bar height for Side pane when the narrow fallback bar renders.
pub const COMPACT_SIDE_BAR_H: f32 = 32.0;
/// Transient compact (tape) width for a chromeless narrow vertical Side strip.
pub const COMPACT_SIDE_W: f32 = 52.0;
/// `SESSION_PANEL_WIDTH_FIT`: the chat panel's floor until the divider is dragged.
const SESSION_FIT_W: f32 = 450.0;
/// `REVIEW_PANE_WIDTH_FIT` and `_SPLIT`: what the side region keeps until the divider is
/// dragged, wider while a panel shows split diffs.
const REVIEW_FIT_W: f32 = 480.0;
const REVIEW_FIT_SPLIT_W: f32 = 800.0;
/// The row's inline insets (`px-[var(--shell-inline-inset,8px)]`) and the gap between its panes.
const ROW_INSET: f32 = 8.0;
const ROW_GAP: f32 = 8.0;

/// Explicit state machine tracking whether a divider drag promotes a compact (tape) panel to Full.
///
/// Enters [`CompactDrag::Armed`] on pointer down so a plain click (`Down -> Up`) keeps compact
/// active; promotes to [`CompactDrag::Promoted`] only on the first `Move`, and restores the exact
/// prior compact override on a cancelled drag.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CompactDrag {
    #[default]
    Idle,
    Armed { session_id: String, panel_key: String },
    Promoted { session_id: String, panel_key: String },
}

/// Events delivered to [`CompactDrag::step`].
pub enum CompactDragEvent {
    Down { active_compact: Option<(String, String)>, clicks: u32 },
    Move,
    Up { cancelled: bool },
}

/// Effect returned by [`CompactDrag::step`].
pub enum CompactDragEffect {
    None,
    Promote(String, String),
    Restore(String, String),
}

impl CompactDrag {
    pub fn step(&mut self, event: CompactDragEvent) -> CompactDragEffect {
        let prev = std::mem::take(self);
        let (next, effect) = match (prev, event) {
            (_, CompactDragEvent::Down { active_compact: Some((sid, key)), clicks: ..=1 }) => (
                Self::Armed { session_id: sid, panel_key: key },
                CompactDragEffect::None,
            ),
            (_, CompactDragEvent::Down { .. }) => (Self::Idle, CompactDragEffect::None),
            (Self::Armed { session_id, panel_key }, CompactDragEvent::Move) => (
                Self::Promoted { session_id: session_id.clone(), panel_key: panel_key.clone() },
                CompactDragEffect::Promote(session_id, panel_key),
            ),
            (Self::Promoted { session_id, panel_key }, CompactDragEvent::Up { cancelled: true }) => {
                (Self::Idle, CompactDragEffect::Restore(session_id, panel_key))
            }
            (_, CompactDragEvent::Up { .. }) => (Self::Idle, CompactDragEffect::None),
            (state, CompactDragEvent::Move) => (state, CompactDragEffect::None),
        };
        *self = next;
        effect
    }

    fn forget_session(&mut self, session_id: &str) {
        if matches!(self, Self::Armed { session_id: s, .. } | Self::Promoted { session_id: s, .. } if s == session_id) {
            *self = Self::Idle;
        }
    }
}

/// Transient, per-window compact panel override registry (never persisted to `ui.json`).
#[derive(Clone, Debug, Default)]
pub struct CompactState {
    pub active: HashSet<(String, String)>,
    pub bottom_drag: CompactDrag,
    pub chat_drag: CompactDrag,
}

/// Sets or clears `key`'s transient compact (tape) override for `session_id`.
pub fn set_panel_compact(host: &mut dyn PanelsHost, session_id: &str, key: &str, compact: bool) {
    let set = &mut host.side_mut().compact.active;
    if compact {
        set.insert((session_id.to_owned(), key.to_owned()));
    } else {
        set.retain(|(s, k)| !(s == session_id && k == key));
    }
}

/// Clears any transient compact override for `key` when its tab closes.
pub fn clear_panel_compact(host: &mut dyn PanelsHost, session_id: &str, key: &str) {
    set_panel_compact(host, session_id, key, false);
}

/// Drops all transient compact overrides and armed drags belonging to a deleted session.
pub fn forget_session_compact(host: &mut dyn PanelsHost, session_id: &str) {
    let compact = &mut host.side_mut().compact;
    compact.active.retain(|(s, _)| s != session_id);
    compact.bottom_drag.forget_session(session_id);
    compact.chat_drag.forget_session(session_id);
}

/// Whether `pane` currently holds exactly one stored tab and zero live New tab entries for `sid`.
pub fn is_sole_tab_in_pane(host: &dyn PanelsHost, sid: &str, pane: SessionPane, active: &str) -> bool {
    let Some(st) = host.side().sessions.get(sid) else { return false };
    let tabs = &st.tab_state.tabs;
    let count = tabs
        .all
        .iter()
        .filter(|k| host.side_tab_on_active_server(k) && session_tab_pane(tabs, k) == pane)
        .count();
    count == 1 && live_new_tabs(host, sid, pane, Some(active)).is_empty()
}

/// If the currently displayed active tab in `pane` for the routed session uses the transient
/// compact override effectively, returns `Some((session_id, panel_key))`.
///
/// Generic rules:
/// - Never compact inside `SessionPane::Split`.
/// - Never compact when covered by an active New tab view (`shown_new_tab`).
/// - In `SessionPane::Side`, compact applies only when it is the **sole tab** in `Side` (zero
///   sibling tabs, zero live New tab entries) and there is no `Split` sibling, so sibling tabs are
///   never squeezed or hidden.
pub fn active_compact_in_pane(host: &dyn PanelsHost, pane: SessionPane) -> Option<(String, String)> {
    if pane == SessionPane::Split {
        return None;
    }
    let side = host.side();
    if side.compact.active.is_empty() {
        return None;
    }
    let sid = host.panel_session_id()?;
    if pane == SessionPane::Bottom && !bottom_open(host) {
        return None;
    }
    let st = side.sessions.get(sid)?;
    let tabs = &st.tab_state.tabs;
    let active = session_pane_tab(tabs, pane).filter(|k| host.side_tab_on_active_server(k))?;
    if shown_new_tab(host, sid, pane, Some(active)).is_some() {
        return None;
    }
    if pane == SessionPane::Side {
        let has_split = tabs.all.iter().any(|k| host.side_tab_on_active_server(k) && session_tab_pane(tabs, k) == SessionPane::Split)
            || side.adding.iter().any(|n| n.session_id == sid && n.pane == SessionPane::Split);
        if has_split || !is_sole_tab_in_pane(host, sid, SessionPane::Side, active) {
            return None;
        }
    }
    side.compact
        .active
        .iter()
        .any(|(s, k)| s == sid && k == active)
        .then(|| (sid.to_owned(), active.to_owned()))
}

/// Whether `key` in `sid` is currently eligible to enter transient compact mode.
/// Prevents latching a latent override in `Split` or multi-tab `Side` that would collapse later
/// when a sibling closes.
pub fn is_panel_compact_eligible(host: &dyn PanelsHost, sid: &str, key: &str) -> bool {
    let side = host.side();
    let Some(st) = side.sessions.get(sid) else { return false };
    let tabs = &st.tab_state.tabs;
    if !host.side_tab_on_active_server(key) || !tabs.all.iter().any(|k| k == key) {
        return false;
    }
    match session_tab_pane(tabs, key) {
        SessionPane::Split => false,
        SessionPane::Bottom => true,
        SessionPane::Side => {
            let has_split = tabs.all.iter().any(|k| host.side_tab_on_active_server(k) && session_tab_pane(tabs, k) == SessionPane::Split)
                || side.adding.iter().any(|n| n.session_id == sid && n.pane == SessionPane::Split);
            !has_split && is_sole_tab_in_pane(host, sid, SessionPane::Side, key)
        }
    }
}

/// Whether the primary `Side` pane currently hides its tab bar (sole-tab compact mode).
/// When true, [`crate::view::toggle_in_strip`] returns `false` so the native top-right side panel
/// toggle stays visible inside the chat header.
pub fn side_bar_hidden(host: &dyn PanelsHost) -> bool {
    active_compact_in_pane(host, SessionPane::Side).is_some()
}

/// `sessionPanelWidthMax`: the widest the chat panel gets in `available` (the row less its gap).
///
/// When `available` cannot satisfy both the chat floor (`SESSION_FIT_W` / `SESSION_MIN_W`) and
/// `SIDE_PANE_MIN_W` (for example on a narrow desktop window or when a docked `window.right` panel
/// shrinks `window-main`), both panes share `available` proportionally (matching
/// `split_drag::ratio_bounds`) so the side panel never collapses to `0 pt`.
pub fn session_width_max(available: f32, split: bool, resized: bool) -> f32 {
    if !available.is_finite() || available <= 0.0 {
        return 0.0;
    }
    let chat_floor = if resized { SESSION_MIN_W } else { SESSION_FIT_W };
    let min_total = chat_floor + SIDE_PANE_MIN_W;
    if available < min_total {
        return available * (chat_floor / min_total);
    }
    let pane = if resized {
        SIDE_PANE_MIN_W
    } else if split {
        REVIEW_FIT_SPLIT_W
    } else {
        REVIEW_FIT_W
    };
    chat_floor.max(available - pane)
}

/// `clampSessionPanelWidth`: a stored width, raised to the minimum and kept below the maximum.
pub fn clamp_session_width(width: f32, available: f32, split: bool, resized: bool) -> f32 {
    if !available.is_finite() || available <= 0.0 {
        return 0.0;
    }
    let max_w = session_width_max(available, split, resized);
    let min_w = SESSION_MIN_W.min(max_w);
    width.max(min_w).min(max_w)
}

/// Outer `side-region` slot width (`w + ROW_GAP` when open with positive width, else `0.0`).
#[inline]
pub fn side_slot_width(w: f32) -> f32 {
    if w.is_finite() && w > 0.0 { w + ROW_GAP } else { 0.0 }
}

/// The session row's width less the gap between its panes (`available` in `screen-layout.ts`),
/// for a window `zoomed_w` wide.
pub fn session_row_available(host: &dyn PanelsHost, zoomed_w: f32) -> f32 {
    (zoomed_w - host.sidebar_shown_w() - ROW_INSET * 2.0 - ROW_GAP).max(0.0)
}

/// Coarse drag step for plugins that consume dimensions and for terminal grid updates.
pub(crate) const DRAG_BUCKET_PX: f32 = 32.0;

pub fn quantize_bucket(v: f32) -> f32 {
    if !v.is_finite() || v <= 0.0 {
        0.0
    } else {
        ((v.floor() / DRAG_BUCKET_PX).floor() * DRAG_BUCKET_PX).max(1.0)
    }
}

/// Whether `exact` moved into a different 32 pt bucket than `slot`'s held drag size (or `slot`
/// has not yet been seeded, so one commit is needed to sync inner body dimensions).
pub fn drag_bucket_crossed(slot: &std::cell::Cell<Option<f32>>, exact: f32) -> bool {
    slot.get().is_none_or(|held| quantize_bucket(held).to_bits() != quantize_bucket(exact).to_bits())
}

/// Holds the starting exact dimension while dragging: when `bucket_step` is `false`, keeps the
/// exact drag-start dimension across the entire drag (0 view rebuilds); when `bucket_step` is
/// `true`, steps on 32 pt bucket boundaries. Bypasses/clears while compact and snaps exact idle.
pub fn quantize_drag_w(
    slot: &std::cell::Cell<Option<f32>>,
    exact: f32,
    resizing: bool,
    compact: bool,
    bucket_step: bool,
) -> f32 {
    if compact || !resizing {
        slot.set((!compact).then_some(exact));
        return exact;
    }
    if !bucket_step {
        return slot.get().unwrap_or_else(|| {
            slot.set(Some(exact));
            exact
        });
    }
    let q_exact = quantize_bucket(exact);
    if let Some(held) = slot.get()
        && quantize_bucket(held).to_bits() == q_exact.to_bits()
    {
        return held;
    }
    slot.set(Some(q_exact));
    q_exact
}

/// The width the routed session stores for its chat panel, and whether the user dragged it.
fn stored_session_width(host: &dyn PanelsHost) -> (f32, bool) {
    let stored = live_or_stored(host, host.side().chat_resize.dragging(), DragAxis::Chat, |st| st.session_width)
        .or(host.side().default_session_width);
    (stored.unwrap_or(SESSION_DEFAULT_W), stored.is_some())
}

/// Whether a side panel asks for the wider minimum (`region.wide`): any of them, shown or not,
/// as the review does while its diffs are split.
pub fn side_wide(host: &dyn PanelsHost) -> bool {
    all_panels(host).iter().any(|p| p.is_wide(host))
}

/// The chat panel's width beside an open side region (`resizedWidth`).
pub fn chat_width(host: &dyn PanelsHost, zoomed_w: f32) -> f32 {
    if host.timeline_hidden() {
        return 0.0;
    }
    let avail = session_row_available(host, zoomed_w);
    if active_compact_in_pane(host, SessionPane::Side).is_some() {
        let min_total = SESSION_MIN_W + COMPACT_SIDE_W;
        if avail < min_total {
            return avail * (SESSION_MIN_W / min_total);
        }
        return (avail - COMPACT_SIDE_W).max(SESSION_MIN_W).min(avail);
    }
    let (width, resized) = stored_session_width(host);
    clamp_session_width(width, avail, side_wide(host), resized)
}

/// The side region's open width: what the chat panel leaves of the row (or the full row width
/// inside the normal outer left/right insets when the timeline is hidden).
pub fn side_width(host: &dyn PanelsHost, zoomed_w: f32) -> f32 {
    if host.timeline_hidden() {
        return (zoomed_w - host.sidebar_shown_w() - ROW_INSET * 2.0).max(0.0);
    }
    let avail = session_row_available(host, zoomed_w);
    (avail - chat_width(host, zoomed_w)).max(0.0)
}

/// Layout key published by [`crate::view::resize_handle`] while a host-driven sidebar or
/// side-region width transition (not an interactive drag) is in flight.
pub const TARGET_WIDTH_KEY: &str = "timeline-target-width";

fn target_width_bits(r: [f32; 4]) -> u32 {
    r[2].to_bits()
}

/// Reads the in-flight target `"timeline-area"` width published under [`TARGET_WIDTH_KEY`].
///
/// Uses a single non-capturing projection so `rune::memo` callers (where `Tracked` reads are
/// paused) share one `LayoutRead` entry and invalidate on flight entry, reversal, drag
/// interruption, and landing.
#[inline]
pub fn read_target_timeline_width() -> Option<f32> {
    rune::memo::layout_with(TARGET_WIDTH_KEY, target_width_bits)
        .map(f32::from_bits)
        .filter(|w| w.is_finite() && *w > 0.0)
}

/// Target outer width of `"timeline-area"` in logical points while a docked sidebar or
/// side-region width spring is in flight (and no horizontal divider drag is active).
///
/// Matches the non-narrow shell row: `window-main` (`zoomed_w`) less the docked sidebar
/// (`sidebar_shown_w`), the target `side-region` slot (`side_slot_width`), and the panel's two
/// `ROW_INSET` (8 pt) horizontal margins.
pub fn target_timeline_width(host: &dyn PanelsHost, zoomed_w: f32) -> Option<f32> {
    if host.narrow() || !zoomed_w.is_finite() || zoomed_w <= 0.0 {
        return None;
    }
    let side = host.side();
    let resizing_w = side.chat_resize.dragging() || host.sidebar_resizing();
    if resizing_w || !(host.sidebar_flying() || side.is_side_flying()) {
        return None;
    }
    let on_session = host.active_session_id().is_some() && !host.settings_open();
    let slot_w = if on_session && side_open(host) {
        side_slot_width(side_width(host, zoomed_w))
    } else {
        0.0
    };
    let target = (zoomed_w - host.sidebar_shown_w() - slot_w - ROW_INSET * 2.0).max(0.0);
    (target > 0.0).then_some(target)
}

/// The widest a drag takes the chat panel (`panel.max`).
pub fn chat_width_max(host: &dyn PanelsHost, zoomed_w: f32) -> f32 {
    session_width_max(session_row_available(host, zoomed_w), side_wide(host), true)
}

fn routed_side(host: &dyn PanelsHost) -> Option<&SessionSideState> {
    host.panel_session_id().and_then(|id| host.side().sessions.get(id))
}

/// The live value of a drag on `axis` while `dragging`, else what the routed session stores.
fn live_or_stored(host: &dyn PanelsHost, dragging: bool, axis: DragAxis, stored: impl FnOnce(&SessionSideState) -> Option<f32>) -> Option<f32> {
    let live = dragging.then(|| host.panel_session_id().and_then(|id| host.side().live_drag.get(axis, host.panel_root(id))));
    // A live drag's `Some(None)` (cleared) wins over the stored value.
    live.flatten().unwrap_or_else(|| routed_side(host).and_then(stored))
}

/// The side pane's share of the side region's height while a pane splits below it.
pub fn split_ratio(host: &dyn PanelsHost) -> f32 {
    live_or_stored(host, host.side().split_resize.dragging(), DragAxis::Split, |st| st.split_ratio).unwrap_or(SPLIT_DEFAULT_RATIO)
}

/// The bottom pane's effective height (chromeless `46 pt` when sole compact tab, `80.5 pt` when
/// compact with sibling tabs keeping the strip visible, else stored/default).
pub fn bottom_height(host: &dyn PanelsHost) -> f32 {
    if let Some((sid, active)) = active_compact_in_pane(host, SessionPane::Bottom) {
        let sole = is_sole_tab_in_pane(host, &sid, SessionPane::Bottom, &active);
        return if sole { COMPACT_BOTTOM_H } else { COMPACT_BOTTOM_WITH_BAR_H };
    }
    live_or_stored(host, host.side().bottom_resize.dragging(), DragAxis::Bottom, |st| st.bottom_height).unwrap_or(BOTTOM_DEFAULT_H)
}
