//! Two-machine controller (`Card` + `State`), tuning knobs, polling, and overlay view for the
//! session-tab hover preview (`tab-popover.tsx`, `tab-popover-machine.ts`, `tab-popover.css`).
//!
//! [`Card`] is Kobalte's `HoverCard` on the hovered tab with the tab's `popoverOpen`
//! (`tab-nav.tsx:182-185, 535-550`), and [`State`] is the preview shared by every strip
//! (`TabPreviewState`), which hears the card open and close. On native desktop platforms
//! (`floating`), the open card floats beyond narrow sidebars and window edges via a passive
//! `rune::popup::PopupHost` surface, degrading cleanly to the same-window anchored card whenever
//! native popup hosting is unavailable or disabled.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use opencode_ui::palette::Pal;
#[cfg(not(target_arch = "wasm32"))]
use rune::Direction;
use rune::machine::Attempt;
use rune::{Cx, El, Tx, WakeKey};
use rune_knobs::{Group, Knob};

#[cfg(not(target_arch = "wasm32"))]
use super::card::{CardContent, CardMeasureCache};
use super::card::{W, fallback_card, resolve_card};
use super::floating;
use super::host::TabPreviewHost;
use super::scroll::{
    SCROLL_SETTLE_SECS, ScrollGate, ScrollHold, ScrollHoldEffect, ScrollHoldEvent, step_scroll_hold,
};

/// Diagnostic surface policy for the session-tab hover preview card.
pub const TAB_PREVIEW_SURFACE: Knob = Knob::choice(
    "Tab preview surface",
    &["Native popup", "In-window"],
    0,
)
.about("Render the session-tab hover preview card as a native floating popup or inside the window")
.hints(&[
    "Float beyond window edges via passive PopupHost with automatic in-window fallback (default)",
    "Always render inside the parent window overlay",
]);

/// `rune-knobs` tuning group for the session-tab hover preview card.
pub const TAB_PREVIEW_KNOBS: Group = Group::new("Tab preview", "window", &[TAB_PREVIEW_SURFACE]);

/// The hover before a card first shows (`TAB_PREVIEW_OPEN_DELAY_MS`).
const OPEN_DELAY: f64 = 0.75;
/// After a card closes, the next tab's opens at once within this (`TAB_PREVIEW_SKIP_WINDOW_MS`).
const SKIP_WINDOW: f64 = 0.5;
const PREVIEW_WAKE_KEY: WakeKey = WakeKey::new(0x7461_6270_7265_7630);

/// `TabPreviewState`: `cold` waits the full open delay; `open` and `warm` (just closed) open the
/// next preview at once. `instant` marks a preview opened during such a streak (Desktop's card
/// has no entrance either way, `tab-popover.css:28-45`).
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Cold {
        attempt: Attempt,
    },
    Open {
        attempt: Attempt,
        tab: String,
        anchor: String,
        instant: bool,
    },
    /// Closed a moment ago, until `until` on the app's clock (`warm.start`).
    Warm {
        attempt: Attempt,
        until: f64,
        instant: bool,
    },
}

impl Default for State {
    fn default() -> State {
        State::Cold {
            attempt: Attempt(0),
        }
    }
}

/// `TabPreviewEvent`. `Closed` is also `owner.disposed`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event<'a> {
    Opened { tab: &'a str, anchor: &'a str },
    Closed(&'a str),
    WarmExpired { attempt: Attempt },
}

/// `transitionTabPreview`. The warm timer is the `until` the state carries, so `warm.start`
/// and `warm.clear` have nothing left to do.
pub fn step(state: &mut State, event: Event<'_>, now: f64) {
    match event {
        Event::Opened { tab, anchor } => {
            if matches!(state, State::Open { tab: t, anchor: a, .. } if t == tab && a == anchor) {
                return;
            }
            let attempt = attempt(state);
            let instant = !matches!(state, State::Cold { .. });
            // Another tab's preview takes over at once and closes the one that was up.
            *state = State::Open {
                attempt,
                tab: tab.to_owned(),
                anchor: anchor.to_owned(),
                instant,
            };
        }
        Event::Closed(tab) => {
            let State::Open {
                attempt,
                tab: t,
                instant,
                ..
            } = state
            else {
                return;
            };
            if t != tab {
                return;
            }
            *state = State::Warm {
                attempt: Attempt(attempt.0 + 1),
                until: now + SKIP_WINDOW,
                instant: *instant,
            };
        }
        Event::WarmExpired { attempt: due } => {
            if let State::Warm { attempt, .. } = state
                && *attempt == due
            {
                *state = State::Cold { attempt: due };
            }
        }
    }
}

fn attempt(state: &State) -> Attempt {
    match state {
        State::Cold { attempt } | State::Open { attempt, .. } | State::Warm { attempt, .. } => {
            *attempt
        }
    }
}

/// `selectTabPreviewOpenDelay`: Kobalte reads it as the pointer enters a tab.
fn open_delay(state: &State) -> f64 {
    if matches!(state, State::Cold { .. }) {
        OPEN_DELAY
    } else {
        0.0
    }
}

/// Kobalte's `HoverCard` on the hovered tab, with that tab's `popoverOpen`.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Card {
    /// The pointer is on no tab.
    #[default]
    Away,
    /// The pointer rests on `tab` and its card is closed, refused or shut by its menu: it asks
    /// again only when the pointer comes back (Kobalte opens on `pointerenter`), however often
    /// the tab says the pointer is on it.
    Resting { tab: String, anchor: String },
    /// The pointer entered `tab`: its card asks to open at `at` (`openWithDelay`), unless the
    /// pointer leaves first (`cancelOpening`).
    Waiting {
        tab: String,
        anchor: String,
        at: f64,
    },
    /// `tab` took the card (`popoverOpen`): it shows while nothing blocks it.
    Asked { tab: String, anchor: String },
}

/// The card, and the preview it feeds. `card` and `scroll` (plus the native `measure_cache`)
/// live behind interior mutability so transient hover, scroll, and measure updates
/// (`Away`/`Waiting`/`Resting`) never bump `Tracked<Preview>`; only real `Open`/`Closed` state
/// changes call `TabPreviewHost::preview_mut`.
#[derive(Default)]
pub struct Preview {
    card: RefCell<Card>,
    scroll: Rc<RefCell<ScrollGate>>,
    state: State,
    #[cfg(not(target_arch = "wasm32"))]
    measure_cache: RefCell<Option<Box<CardMeasureCache>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Preview {
    pub(super) fn measure_card(&self, content: &CardContent, dir: Direction) -> (f32, f32) {
        CardMeasureCache::measure(&self.measure_cache, content, dir)
    }

    pub(super) fn clear_measure_cache(&self) {
        CardMeasureCache::clear(&self.measure_cache);
    }

    #[cfg(feature = "perf-monitor")]
    pub(super) fn measure_cache_bytes(&self) -> usize {
        CardMeasureCache::estimated_bytes(&self.measure_cache)
    }
}

fn resolved_anchor_key(id: &str, raw_anchor: &str, vertical: bool) -> String {
    // Beside a side tab, its top is the row's as drawn (`right-start` of the 28 tall trigger),
    // not the top of the slot that reaches half the gap above it.
    // Compares `t-{id}` in place (no `format!` probe) and builds the pill key at its exact size.
    if vertical && raw_anchor.strip_prefix("t-") == Some(id) {
        [raw_anchor, "-pill"].concat()
    } else {
        raw_anchor.to_owned()
    }
}

/// Records wheel activity over a scrollable tab strip so speculative warm previews defer
/// until scroll settles without mutating `Tracked<Preview>` unless an open card closes.
pub fn preview_scroll_wheel(host: &mut dyn TabPreviewHost, tx: &mut Tx) {
    host.clear_hover_prefetch(tx);
    if !host.allows_preview_untracked() {
        tx.cancel_wake(PREVIEW_WAKE_KEY);
        tx.live_only();
        return;
    }
    let now = tx.clock();
    let (wake_at, was_open) = {
        let p = host.preview_untracked();
        let mut g = p.scroll.borrow_mut();
        let deadline = match step_scroll_hold(&mut g.hold, ScrollHoldEvent::Wheel { now }) {
            ScrollHoldEffect::DeferUntil(d) => d,
            ScrollHoldEffect::None | ScrollHoldEffect::Expired => now + SCROLL_SETTLE_SECS,
        };
        (deadline, matches!(p.state, State::Open { .. }))
    };
    if was_open {
        if settle_preview(host, now, tx) {
            tx.instant();
        }
    } else {
        tx.wake_at_key(PREVIEW_WAKE_KEY, wake_at);
    }
}

/// Notes physical pointer movement on a `TabStrip` so deliberate hover after scroll settles
/// is never mistaken for a still-pointer scroll pass.
pub fn preview_pointer_moved(host: &dyn TabPreviewHost, at: [f32; 2], tx: &mut Tx) {
    let p = host.preview_untracked();
    let mut g = p.scroll.borrow_mut();
    if g.last_pointer
        .is_none_or(|prev| (prev[0] - at[0]).abs() > 0.5 || (prev[1] - at[1]).abs() > 0.5)
    {
        let _ = step_scroll_hold(&mut g.hold, ScrollHoldEvent::PointerMoved);
    }
    g.last_pointer = Some(at);
    tx.live_only();
}

/// Dismisses any pending or open tab hover card on pointer press without re-asking until the
/// pointer leaves and re-enters a tab.
pub fn preview_pointer_pressed(host: &mut dyn TabPreviewHost, tx: &mut Tx) {
    let transitioned = {
        let p = host.preview_untracked();
        let mut card = p.card.borrow_mut();
        match &*card {
            Card::Waiting { tab, anchor, .. } | Card::Asked { tab, anchor } => {
                *card = Card::Resting {
                    tab: tab.clone(),
                    anchor: anchor.clone(),
                };
                true
            }
            Card::Away | Card::Resting { .. } => false,
        }
    };
    if !transitioned && !matches!(host.preview_untracked().state, State::Open { .. }) {
        return;
    }
    let now = tx.clock();
    if settle_preview(host, now, tx) {
        tx.instant();
    }
}

/// The pointer came onto (`inside`) or left a `TabStrip` tab `id` (anchored at `t-{id}`).
pub fn preview_hover(host: &mut dyn TabPreviewHost, id: &str, inside: bool, tx: &mut Tx) {
    let anchor = format!("t-{id}");
    preview_hover_at(host, id, &anchor, inside, tx);
}

/// The pointer came onto (`inside`) or left tab `id`, whose row element is keyed `anchor`.
pub fn preview_hover_at(
    host: &mut dyn TabPreviewHost,
    id: &str,
    anchor: &str,
    inside: bool,
    tx: &mut Tx,
) {
    if inside && !host.allows_preview_untracked() {
        tx.live_only();
        return;
    }
    let now = tx.clock();
    expire_preview(host, now);
    let scroll_until = {
        let p = host.preview_untracked();
        let mut g = p.scroll.borrow_mut();
        match step_scroll_hold(&mut g.hold, ScrollHoldEvent::HoverCheck { now, inside }) {
            ScrollHoldEffect::DeferUntil(until) => Some(until),
            ScrollHoldEffect::None | ScrollHoldEffect::Expired => None,
        }
    };
    // A draft has no session, so it never takes the card (`!props.session`).
    let draft = host.is_draft_tab(id);
    {
        let p = host.preview_untracked();
        let mut card = p.card.borrow_mut();
        if !inside {
            // Leaving the tab cancels its opening, and the pointer off the tab and its card
            // closes it (`onHoverOutside`, `closeDelay` 0).
            if matches!(
                &*card,
                Card::Waiting { tab, .. } | Card::Asked { tab, .. } | Card::Resting { tab, .. }
                    if tab == id
            ) {
                *card = Card::Away;
            }
        } else if !matches!(
            &*card,
            Card::Waiting { tab, anchor: a, .. }
                | Card::Asked { tab, anchor: a }
                | Card::Resting { tab, anchor: a }
                if tab == id && a == anchor
        ) {
            *card = if draft {
                Card::Resting {
                    tab: id.to_owned(),
                    anchor: anchor.to_owned(),
                }
            } else {
                let at = (now + open_delay(&p.state)).max(scroll_until.unwrap_or(now));
                Card::Waiting {
                    tab: id.to_owned(),
                    anchor: anchor.to_owned(),
                    at,
                }
            };
        }
    }
    // The strip draws its hover by hover groups, so only the card opening or closing changes
    // what the view draws; a hover that doesn't runs no view.
    if settle_preview(host, now, tx) {
        tx.instant();
    } else {
        tx.live_only();
    }
}

/// Dismisses any pending or open tab hover card (e.g. on window blur).
pub fn clear_preview(host: &mut dyn TabPreviewHost, tx: &mut Tx) {
    let now = tx.clock();
    // Only blur drops the warm streak; visibility and tab removal preserve the existing skip window.
    if !host.allows_preview_untracked() {
        if reset_preview(host, now, tx) {
            tx.instant();
        }
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    host.preview_untracked().clear_measure_cache();
    let idle = {
        let p = host.preview_untracked();
        {
            let mut g = p.scroll.borrow_mut();
            if matches!(
                step_scroll_hold(&mut g.hold, ScrollHoldEvent::Clear),
                ScrollHoldEffect::Expired
            ) {
                tx.cancel_wake(PREVIEW_WAKE_KEY);
            }
        }
        matches!(&*p.card.borrow(), Card::Away) && !matches!(p.state, State::Open { .. })
    };
    if idle {
        floating::sync_previewed(host, None, tx);
        return;
    }
    *host.preview_untracked().card.borrow_mut() = Card::Away;
    if settle_preview(host, now, tx) {
        tx.instant();
    }
}

/// Cancels all delayed opening and returns to a cold, away state without reusing the warm streak.
fn reset_preview(host: &mut dyn TabPreviewHost, now: f64, tx: &mut Tx) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    host.preview_untracked().clear_measure_cache();
    tx.cancel_wake(PREVIEW_WAKE_KEY);
    let (open_tab, was_shown) = match &host.preview_untracked().state {
        State::Open { tab, .. } => (Some(tab.clone()), preview_open(host, tab)),
        _ => (None, false),
    };
    {
        let p = host.preview_untracked();
        let _ = step_scroll_hold(&mut p.scroll.borrow_mut().hold, ScrollHoldEvent::Clear);
        *p.card.borrow_mut() = Card::Away;
    }
    if open_tab.is_some() || matches!(host.preview_untracked().state, State::Warm { .. }) {
        let p = host.preview_mut();
        if let Some(tab) = open_tab {
            step(&mut p.state, Event::Closed(&tab), now);
        }
        if let State::Warm { attempt, .. } = &p.state {
            let attempt = *attempt;
            step(&mut p.state, Event::WarmExpired { attempt }, now);
        }
    }
    floating::sync_previewed(host, None, tx);
    was_shown
}

fn rest_preview_tab(host: &mut dyn TabPreviewHost, tab_id: &str, now: f64, tx: &mut Tx) -> bool {
    let rested = {
        let p = host.preview_untracked();
        let mut card = p.card.borrow_mut();
        match &*card {
            Card::Waiting { tab, anchor, .. } | Card::Asked { tab, anchor } if tab == tab_id => {
                *card = Card::Resting {
                    tab: tab.clone(),
                    anchor: anchor.clone(),
                };
                true
            }
            _ => false,
        }
    };
    if !rested {
        return false;
    }
    settle_preview(host, now, tx)
}

/// Whether tab `id`'s card shows once it has it (`open() && !previewBlocked()`): a narrow
/// window's tabs show none (`tab-popover.tsx:61`).
fn preview_open(host: &dyn TabPreviewHost, id: &str) -> bool {
    !host.preview_blocked(id) && !host.is_narrow()
}

/// The tab uid whose hover card is currently open (kept built in virtualized strips).
pub fn previewed_tab(host: &dyn TabPreviewHost) -> Option<&str> {
    previewed(host).map(|(tab, _)| tab)
}

/// The tab and its row anchor key whose card shows now.
fn previewed(host: &dyn TabPreviewHost) -> Option<(&str, &str)> {
    let State::Open { tab, anchor, .. } = &host.preview().state else {
        return None;
    };
    preview_open(host, tab).then_some((tab.as_str(), anchor.as_str()))
}

pub(super) fn resolved_previewed(host: &dyn TabPreviewHost) -> Option<(&str, String, bool)> {
    let (id, raw_anchor) = previewed(host)?;
    let vertical = host.layout_has_sidebar();
    Some((id, resolved_anchor_key(id, raw_anchor, vertical), vertical))
}

fn expire_preview(host: &mut dyn TabPreviewHost, now: f64) {
    let expired = match &host.preview_untracked().state {
        State::Warm { attempt, until, .. } if now + 1e-9 >= *until => Some(*attempt),
        _ => None,
    };
    if let Some(attempt) = expired {
        step(
            &mut host.preview_mut().state,
            Event::WarmExpired { attempt },
            now,
        );
    }
}

/// The card's opening comes due, a menu takes the tab, and the preview hears whether the
/// card is open (`createComputed` over `open() && !previewBlocked()`). Returns `true` when the
/// visible `(tab, anchor)` changed.
fn settle_preview(host: &mut dyn TabPreviewHost, now: f64, tx: &mut Tx) -> bool {
    if !host.allows_preview_untracked() {
        return reset_preview(host, now, tx);
    }
    let (scroll_until, scroll_expired) = {
        let p = host.preview_untracked();
        let scroll_open = matches!(p.scroll.borrow().hold, ScrollHold::Open);
        if scroll_open {
            (None, false)
        } else {
            let mut g = p.scroll.borrow_mut();
            match step_scroll_hold(&mut g.hold, ScrollHoldEvent::Settle { now }) {
                ScrollHoldEffect::DeferUntil(u) => (Some(u), false),
                ScrollHoldEffect::Expired => (None, true),
                ScrollHoldEffect::None => (None, false),
            }
        }
    };
    if let Some(until) = scroll_until {
        let mut card = host.preview_untracked().card.borrow_mut();
        if let Card::Asked { tab, anchor } = &mut *card {
            let (tab, anchor) = (std::mem::take(tab), std::mem::take(anchor));
            *card = Card::Waiting {
                tab,
                anchor,
                at: until,
            };
        }
    }
    let waiting = {
        let h: &dyn TabPreviewHost = host;
        let p = h.preview_untracked();
        match &*p.card.borrow() {
            Card::Waiting { tab, at, .. } => {
                let effective_at = scroll_until.map_or(*at, |u| (*at).max(u));
                if now + 1e-3 < effective_at {
                    WaitingAction::Defer(effective_at)
                } else {
                    WaitingAction::Resolve {
                        blocked: h.preview_blocked(tab),
                    }
                }
            }
            _ => WaitingAction::NotWaiting,
        }
    };
    match waiting {
        WaitingAction::Defer(effective_at) => tx.wake_at_key(PREVIEW_WAKE_KEY, effective_at),
        WaitingAction::Resolve { blocked } => {
            tx.cancel_wake(PREVIEW_WAKE_KEY);
            // The card asks to open; a blocked tab refuses, and the card doesn't ask again
            // until the pointer comes back (`if (value && previewBlocked()) return`).
            let mut card = host.preview_untracked().card.borrow_mut();
            if let Card::Waiting { tab, anchor, .. } = &mut *card {
                let (tab, anchor) = (std::mem::take(tab), std::mem::take(anchor));
                *card = if blocked {
                    Card::Resting { tab, anchor }
                } else {
                    Card::Asked { tab, anchor }
                };
            }
        }
        WaitingAction::NotWaiting => {
            if let Some(until) = scroll_until {
                tx.wake_at_key(PREVIEW_WAKE_KEY, until);
            } else if scroll_expired {
                tx.cancel_wake(PREVIEW_WAKE_KEY);
            }
        }
    }
    // Its menu opening closes the tab's card (`if (open) setPopoverOpen(false)`).
    let (rest_asked, sync) = {
        let h: &dyn TabPreviewHost = host;
        let p = h.preview_untracked();
        let card = p.card.borrow();
        let rest_asked = matches!(
            &*card,
            Card::Asked { tab, .. } if h.tab_menu_open_untracked(tab)
        );
        let open = if rest_asked {
            None
        } else {
            match &*card {
                Card::Asked { tab, anchor } if preview_open(h, tab) => {
                    Some((tab.as_str(), anchor.as_str()))
                }
                _ => None,
            }
        };
        let sync = match (&p.state, open) {
            (State::Open { .. }, None) => StateSync::Close,
            (_, Some((tab, anchor)))
                if !matches!(
                    &p.state,
                    State::Open {
                        tab: shown,
                        anchor: shown_a,
                        ..
                    } if shown.as_str() == tab && shown_a.as_str() == anchor
                ) =>
            {
                StateSync::Open
            }
            _ => StateSync::Keep,
        };
        (rest_asked, sync)
    };
    if rest_asked {
        let mut card = host.preview_untracked().card.borrow_mut();
        if let Card::Asked { tab, anchor } = &mut *card {
            let (tab, anchor) = (std::mem::take(tab), std::mem::take(anchor));
            *card = Card::Resting { tab, anchor };
        }
    }
    // Every poll comes here: the tracked preview is written only when the card opens or closes.
    let changed = match sync {
        StateSync::Keep => false,
        StateSync::Close => {
            let closed = {
                let h: &dyn TabPreviewHost = host;
                match &h.preview_untracked().state {
                    State::Open { tab, .. } => Some((tab.clone(), preview_open(h, tab))),
                    _ => None,
                }
            };
            if let Some((tab, was_shown)) = closed {
                step(&mut host.preview_mut().state, Event::Closed(&tab), now);
                was_shown
            } else {
                false
            }
        }
        StateSync::Open => {
            let p = host.preview_mut();
            let card = p.card.borrow();
            if let Card::Asked { tab, anchor } = &*card {
                step(
                    &mut p.state,
                    Event::Opened {
                        tab: tab.as_str(),
                        anchor: anchor.as_str(),
                    },
                    now,
                );
            }
            true
        }
    };
    sync_floating_previewed(host, tx);
    changed
}

/// Syncs the settled `State::Open` target to `floating` using borrowed `&str`s (and a stack
/// buffer for `t-{id}-pill` keys up to 256 bytes) so open steady ticks do not allocate.
fn sync_floating_previewed(host: &dyn TabPreviewHost, tx: &mut Tx) {
    let State::Open {
        tab,
        anchor: raw_anchor,
        ..
    } = &host.preview_untracked().state
    else {
        floating::sync_previewed(host, None, tx);
        return;
    };
    let (tab, raw_anchor) = (tab.as_str(), raw_anchor.as_str());
    if host.layout_has_sidebar() && raw_anchor.strip_prefix("t-") == Some(tab) {
        let suffix = b"-pill";
        let mut stack = [0u8; 256];
        if raw_anchor.len() <= stack.len() - suffix.len() {
            let need = raw_anchor.len() + suffix.len();
            stack[..raw_anchor.len()].copy_from_slice(raw_anchor.as_bytes());
            stack[raw_anchor.len()..need].copy_from_slice(suffix);
            if let Ok(anchor) = std::str::from_utf8(&stack[..need]) {
                floating::sync_previewed(host, Some((tab, anchor)), tx);
                return;
            }
        }
        let anchor = [raw_anchor, "-pill"].concat();
        floating::sync_previewed(host, Some((tab, anchor.as_str())), tx);
    } else {
        floating::sync_previewed(host, Some((tab, raw_anchor)), tx);
    }
}

enum WaitingAction {
    NotWaiting,
    Defer(f64),
    Resolve { blocked: bool },
}

enum StateSync {
    Keep,
    Close,
    Open,
}

/// `poll`: the warm streak ends, a card's opening comes due, blocks come and go, and native
/// `PopupHost` configure/retry/fallback events drain.
pub fn poll(host: &mut dyn TabPreviewHost, now: f64, tx: &mut Tx) -> bool {
    let idle = {
        let p = host.preview_untracked();
        (matches!(&p.state, State::Cold { .. })
            || matches!(&p.state, State::Warm { until, .. } if now + 1e-9 < *until))
            && matches!(&*p.card.borrow(), Card::Away | Card::Resting { .. })
            && matches!(p.scroll.borrow().hold, ScrollHold::Open)
    };
    if idle {
        // Before the first preview closes (`Attempt(0)`), `floating` stays default-idle unless a
        // contended parent release or host wake bumped `wake_epoch`.
        if matches!(
            &host.preview_untracked().state,
            State::Cold { attempt } if attempt.0 == 0
        ) && floating::wake_epoch(host) == 0
        {
            return false;
        }
        // `floating` lives in `tab_preview/floating.rs` without a read-only `is_idle()` probe
        // (and `(false, None)` does not prove idle while `Closing`, `RetryWake::Armed`, or
        // `PopupHost::has_live_popups()`), so keep draining it; `Card` is `Away | Resting`, so
        // any returned `rest_tab` is a no-op and `sync_previewed(None)` already ran on close.
        let (popup_redraw, _) = floating::poll(host, now, tx);
        if popup_redraw {
            tx.instant();
        }
        return popup_redraw;
    }
    expire_preview(host, now);
    let settled = settle_preview(host, now, tx);
    let (popup_redraw, rest_tab) = floating::poll(host, now, tx);
    let rested = rest_tab.is_some_and(|tab| rest_preview_tab(host, &tab, now, tx));
    let changed = settled || popup_redraw || rested;
    if changed {
        tx.instant();
    }
    changed
}

/// The card, floating natively via passive `PopupHost` when available or anchored at the window's
/// root on fallback (`tab-popover.tsx`, `tab-popover.css`).
pub fn view<H: TabPreviewHost + 'static>(host: &H, p: &Arc<Pal>, cx: &mut Cx<H>) -> Option<El> {
    let Some((id, anchor, vertical, content)) = resolve_card(host) else {
        floating::stage_none(host);
        return None;
    };
    if floating::try_stage_native(host, &id, &anchor, vertical, &content, p, cx) {
        return None;
    }
    let max_w = cx
        .layout_with("zoom", |r| (r[2] - 24.0).max(0.0))
        .unwrap_or(W);
    Some(fallback_card(
        &content,
        p,
        anchor,
        vertical,
        max_w,
        cx.env().scale,
    ))
}
