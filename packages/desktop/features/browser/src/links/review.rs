//! App-link review state and transitions for the native confirmation bar.

mod host;

pub use self::host::{
    clear_native_app_link_reviews, confirm_app_link_review, dismiss_app_link_review,
    is_browser_tab_currently_selected_and_open, is_browser_tab_drawn_in_open_pane,
    note_app_link_pointer, observe_app_link_review_layout, observe_app_link_target_box,
    observe_app_link_target_text, observe_app_link_window_rect, poll_app_link_reviews,
    queue_browser_app_link_review, queue_browser_app_link_review_for_tab, sync_app_link_reviews,
};

use std::time::Duration;

use browser_policy::{AppSchemeAction, AppSchemeSource};
use rune::time::Instant;

const REVIEW_GUARD_MS: u64 = 500;

/// Which review-bar buttons began a pointer press after the 500 ms stationary guard elapsed
/// (`activation-delay.ts:13-53`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmedPress { None, Action, Dismiss, Both }

impl ArmedPress {
    fn set(&mut self, is_action: bool, on: bool) {
        let (a, d) = (matches!(self, Self::Action | Self::Both), matches!(self, Self::Dismiss | Self::Both));
        *self = match if is_action { (on, d) } else { (a, on) } {
            (false, false) => Self::None,
            (true, false) => Self::Action,
            (false, true) => Self::Dismiss,
            (true, true) => Self::Both,
        };
    }

    fn take(&mut self, is_action: bool) -> bool {
        let had = matches!((*self, is_action), (Self::Action | Self::Both, true) | (Self::Dismiss | Self::Both, false));
        self.set(is_action, false);
        had
    }
}

#[derive(Clone, Copy, Debug)]
enum WindowBound { Unknown, Known([f32; 4]) }

#[derive(Clone, Copy, Debug)]
enum TargetMeasure {
    Unmeasured,
    BoxOnly([f32; 4]),
    TextOnly([f32; 2]),
    Clipped([f32; 4], [f32; 2]),
    Fits([f32; 4], [f32; 2]),
}

#[derive(Clone, Debug)]
enum TabAnchor { UnsettledConversation, UnsettledPage(String), Settled(String) }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TtlPhase { Unscheduled, WakeArmed, CopyOnly }

/// Explicit visibility and 500 ms stationary activation-guard phase for [`AppLinkReview`].
#[derive(Clone, Copy, Debug)]
pub enum AppLinkPhase {
    /// Created, not yet drawn with positive visible bounds in the selected browser tab.
    Unshown,
    /// Previously visible, now obscured or unselected (dropped on tab/panel switch).
    HiddenAfterShow,
    /// Currently visible and stationary at `bar_rect` since `visible_since`.
    Guarding { bar_rect: [f32; 4], visible_since: Instant, press: ArmedPress },
}

/// Read-only `Deref` view exposing `target_fits` to render/hash callers without storing a
/// redundant boolean field on [`AppLinkReview`].
#[derive(Clone, Copy, Debug)]
pub struct AppLinkFitView {
    pub target_fits: bool,
}

const FIT_TRUE: AppLinkFitView = AppLinkFitView { target_fits: true };
const FIT_FALSE: AppLinkFitView = AppLinkFitView { target_fits: false };

/// Host-owned single-use app-scheme review bound to one browser tab and the exact URL displayed
/// on the native 500 ms guarded review bar (`prompts/app_link.rs`), matching official
/// `notice-actions.ts:16-50` (60 s expiring random token) and `refusal-bar.tsx:18-63` (`fits()`).
#[derive(Clone, Debug)]
pub struct AppLinkReview {
    pub token: String,
    pub tab_id: u64,
    pub url: String,
    pub source: AppSchemeSource,
    pub action: AppSchemeAction,
    pub expires_at: Instant,
    anchor: TabAnchor,
    measure: TargetMeasure,
    win: WindowBound,
    ttl: TtlPhase,
    pub phase: AppLinkPhase,
}

impl AppLinkReview {
    fn fits(&self) -> bool { matches!(self.measure, TargetMeasure::Fits(..)) }
}

impl std::ops::Deref for AppLinkReview {
    type Target = AppLinkFitView;
    fn deref(&self) -> &Self::Target { if self.fits() { &FIT_TRUE } else { &FIT_FALSE } }
}

enum ReviewEvent<'a> {
    SyncTab { tab_url: &'a str, loading: bool, shows_owner: bool, pane_open: bool, active: bool, now: Instant },
    BarLayout { rect: [f32; 4], visible_now: bool, now: Instant },
    PointerDown { is_action: bool, now: Instant },
    PointerCancel { is_action: bool },
    WindowRect { win_rect: [f32; 4], now: Instant },
    TargetBox { box_rect: [f32; 4], win_rect: Option<[f32; 4]>, now: Instant },
    TargetText { text_size: [f32; 2], now: Instant },
    TryActivate { is_action: bool, by_keys: bool, now: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewEffect { None, Destroy, Changed, BumpInstant, LiveOnly, WakeAfter(Duration), Activated }

fn rects_stationary(a: [f32; 4], b: [f32; 4]) -> bool {
    (0..4).all(|i| (a[i] - b[i]).abs() <= 0.5)
}

fn update_fit(r: &mut AppLinkReview, next_box: Option<[f32; 4]>, next_text: Option<[f32; 2]>, strict_win: bool, now: Instant) -> ReviewEffect {
    let prev = r.fits();
    let (cur_box, cur_text) = match r.measure {
        TargetMeasure::Unmeasured => (None, None),
        TargetMeasure::BoxOnly(b) => (Some(b), None),
        TargetMeasure::TextOnly(t) => (None, Some(t)),
        TargetMeasure::Clipped(b, t) | TargetMeasure::Fits(b, t) => (Some(b), Some(t)),
    };
    r.measure = match (next_box.or(cur_box), next_text.or(cur_text)) {
        (Some(b), Some(t)) => {
            let ([bx, by, bw, bh], [tw, th]) = (b, t);
            let inside_box = bw > 0.5 && bh > 0.5 && tw <= bw + 0.5 && th <= bh + 0.5;
            let inside_win = match r.win {
                WindowBound::Known([wx, wy, ww, wh]) if ww > 0.5 && wh > 0.5 => {
                    bx >= wx - 1.0 && by >= wy - 1.0 && bx + bw <= wx + ww + 1.0 && by + bh <= wy + wh + 1.0
                }
                _ => !strict_win,
            };
            if inside_box && inside_win { TargetMeasure::Fits(b, t) } else { TargetMeasure::Clipped(b, t) }
        }
        (Some(b), None) => TargetMeasure::BoxOnly(b),
        (None, Some(t)) => TargetMeasure::TextOnly(t),
        (None, None) => TargetMeasure::Unmeasured,
    };
    if r.fits() != prev {
        // Restart 500 ms activation delay whenever button flips Copy <-> Open (`refusal-bar.tsx:63`).
        if let AppLinkPhase::Guarding { visible_since, press, .. } = &mut r.phase {
            *visible_since = now;
            *press = ArmedPress::None;
        }
        ReviewEffect::BumpInstant
    } else {
        ReviewEffect::LiveOnly
    }
}

fn step_review(r: &mut AppLinkReview, ev: ReviewEvent<'_>) -> ReviewEffect {
    match ev {
        ReviewEvent::SyncTab { tab_url, loading, shows_owner, pane_open, active, now } => {
            // Match official (`pane.ts:470-481`, `chromium.ts:886-890`): committed navigation
            // clears a settled notice; `about:blank`/mid-load tabs keep unsettled conversation reviews.
            match &r.anchor {
                TabAnchor::UnsettledConversation => {
                    if !loading { r.anchor = TabAnchor::Settled(tab_url.to_owned()); }
                }
                TabAnchor::UnsettledPage(pinned) => {
                    if tab_url != pinned { return ReviewEffect::Destroy; }
                    if !loading { r.anchor = TabAnchor::Settled(pinned.clone()); }
                }
                TabAnchor::Settled(pinned) => {
                    if tab_url != pinned || (r.source == AppSchemeSource::Page && loading) {
                        return ReviewEffect::Destroy;
                    }
                }
            }
            if !shows_owner || (!matches!(r.phase, AppLinkPhase::Unshown) && (!pane_open || !active)) {
                return ReviewEffect::Destroy;
            }
            if now >= r.expires_at && matches!(r.action, AppSchemeAction::Open | AppSchemeAction::Mail) {
                r.action = AppSchemeAction::Copy;
                r.ttl = TtlPhase::CopyOnly;
                return ReviewEffect::Changed;
            }
            ReviewEffect::None
        }
        ReviewEvent::BarLayout { rect, visible_now, now } => {
            if !visible_now {
                if !matches!(r.phase, AppLinkPhase::Unshown) { r.phase = AppLinkPhase::HiddenAfterShow; }
                return ReviewEffect::None;
            }
            if !matches!(r.phase, AppLinkPhase::Guarding { bar_rect, .. } if rects_stationary(bar_rect, rect)) {
                r.phase = AppLinkPhase::Guarding { bar_rect: rect, visible_since: now, press: ArmedPress::None };
            }
            if matches!(r.action, AppSchemeAction::Open | AppSchemeAction::Mail) {
                if now >= r.expires_at {
                    r.action = AppSchemeAction::Copy;
                    r.ttl = TtlPhase::CopyOnly;
                    return ReviewEffect::BumpInstant;
                }
                if r.ttl == TtlPhase::Unscheduled {
                    r.ttl = TtlPhase::WakeArmed;
                    return ReviewEffect::WakeAfter(r.expires_at.saturating_duration_since(now));
                }
            }
            ReviewEffect::None
        }
        ReviewEvent::PointerDown { is_action, now } => {
            if let AppLinkPhase::Guarding { visible_since, press, .. } = &mut r.phase {
                press.set(is_action, now.saturating_duration_since(*visible_since) >= Duration::from_millis(REVIEW_GUARD_MS));
            }
            ReviewEffect::None
        }
        ReviewEvent::PointerCancel { is_action } => {
            if let AppLinkPhase::Guarding { press, .. } = &mut r.phase { press.set(is_action, false); }
            ReviewEffect::None
        }
        ReviewEvent::WindowRect { win_rect, now } => {
            r.win = WindowBound::Known(win_rect);
            update_fit(r, None, None, true, now)
        }
        ReviewEvent::TargetBox { box_rect, win_rect, now } => {
            if let Some(w) = win_rect { r.win = WindowBound::Known(w); }
            update_fit(r, Some(box_rect), None, false, now)
        }
        ReviewEvent::TargetText { text_size, now } => update_fit(r, None, Some(text_size), false, now),
        ReviewEvent::TryActivate { is_action, by_keys, now } => {
            let AppLinkPhase::Guarding { visible_since, press, .. } = &mut r.phase else { return ReviewEffect::None };
            let took = press.take(is_action);
            let armed = if by_keys {
                now.saturating_duration_since(*visible_since) >= Duration::from_millis(REVIEW_GUARD_MS)
            } else {
                took
            };
            if armed { ReviewEffect::Activated } else { ReviewEffect::None }
        }
    }
}
