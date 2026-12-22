//! Bind review events and effects to browser tabs, window layout, and user input.

use std::cell::RefCell;
use std::time::Duration;

use browser_policy::{
    AppSchemeAction, AppSchemeSource, classify_app_link, is_confirmed_app_scheme_url,
    is_strict_rfc3986_uri,
};
use rune::{Tx, WakeKey};
use rune::time::Instant;

use super::super::super::host::{BrowserSurfaceHost, browser_panel_key};
use super::super::super::openers::{
    active_browser_tab_for_session_on, browser_panel_shows, browser_tab_owner,
};
use super::super::copy_link_with_toast;
use super::{
    AppLinkPhase, AppLinkReview, ReviewEffect, ReviewEvent, TabAnchor, TargetMeasure, TtlPhase,
    WindowBound, step_review,
};

const REVIEW_TTL_SECS: u64 = 60;
/// Unique even ASCII `WakeKey` (`b"lnk_rev0"`, LSB `0`) for app-link review 60 s TTL downgrades.
const LINK_REVIEW_WAKE_KEY: WakeKey = WakeKey::new(0x6c6e_6b5f_7265_7630);

thread_local! {
    /// Armed `LINK_REVIEW_WAKE_KEY` deadline keyed by `BrowserSurfaceHost::browser_cell().0`
    /// so sibling windows stay isolated and steady-state layout callbacks skip idle `Tx` writes.
    static ARMED_REVIEW_WAKES: RefCell<Vec<(u64, Instant)>> = const { RefCell::new(Vec::new()) };
}

/// Syncs `LINK_REVIEW_WAKE_KEY` to the earliest `WakeArmed` review TTL deadline for this window,
/// cancelling the key once no armed review remains.
fn sync_review_wake(app: &dyn BrowserSurfaceHost, now: Instant, hint: Option<Duration>, tx: &mut Tx) {
    let earliest = app
        .browser_untracked()
        .active_app_reviews
        .borrow()
        .values()
        .filter(|r| r.ttl == TtlPhase::WakeArmed)
        .map(|r| r.expires_at)
        .min();
    let cell_id = app.browser_cell().0;
    ARMED_REVIEW_WAKES.with(|wakes| {
        let mut wakes = wakes.borrow_mut();
        wakes.retain(|&(id, at)| id == cell_id || at > now);
        let pos = wakes.iter().position(|&(id, _)| id == cell_id);
        match (pos, earliest) {
            (Some(i), Some(at)) if hint.is_none() && wakes[i].1 == at && at > now => {}
            (Some(i), Some(at)) => {
                wakes[i].1 = at;
                let delay = at.saturating_duration_since(now);
                tx.wake_after_key(LINK_REVIEW_WAKE_KEY, hint.map_or(delay, |d| delay.min(d)));
            }
            (None, Some(at)) => {
                wakes.push((cell_id, at));
                let delay = at.saturating_duration_since(now);
                tx.wake_after_key(LINK_REVIEW_WAKE_KEY, hint.map_or(delay, |d| delay.min(d)));
            }
            (Some(i), None) => {
                wakes.swap_remove(i);
                tx.cancel_wake(LINK_REVIEW_WAKE_KEY);
            }
            (None, None) => {}
        }
    });
}

fn random_review_token() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write as _;
        write!(out, "{b:02x}").ok();
    }
    Some(out)
}

pub fn queue_browser_app_link_review(
    app: &mut dyn BrowserSurfaceHost,
    sid: &str,
    href: &str,
    source: AppSchemeSource,
) -> bool {
    if classify_app_link(href, source).is_none() {
        return false;
    }
    // Never fall back to another session's focused browser tab (`review-rd-tools.md` §2).
    let active = app.active_server();
    let existing = active_browser_tab_for_session_on(app, active, sid).or_else(|| {
        let b = app.browser();
        b.tabs_for(active, sid)?
            .iter()
            .rev()
            .copied()
            .find(|&id| b.host.tab(id).is_some())
    });
    let tab_id = if let Some(id) = existing {
        let key = browser_panel_key(id);
        app.open_side_tab_for_session(sid, &key, None, false, false);
        id
    } else {
        app.open_new_browser_tab_for_session(Some(sid), "about:blank", None, true)
    };
    queue_browser_app_link_review_for_tab(app, tab_id, href, source)
}

pub fn queue_browser_app_link_review_for_tab(
    app: &mut dyn BrowserSurfaceHost,
    tab_id: u64,
    href: &str,
    source: AppSchemeSource,
) -> bool {
    let b = app.browser();
    let Some(tab) = b.host.tab(tab_id) else {
        return false;
    };
    // Defense-in-depth (Finding 4): page-origin app links are permitted ONLY on default,
    // non-agent, non-preview tabs (never `RemoteServer`, `Private`, `Artifact`, or `Preview`).
    if source == AppSchemeSource::Page
        && (!matches!(tab.context, browser_pane::ContextKind::Default)
            || tab.prompts.agent_driven
            || tab.preview.is_some())
    {
        return false;
    }
    if !is_strict_rfc3986_uri(href) {
        return false;
    }
    let Some(mut action) = classify_app_link(href, source) else {
        return false;
    };
    // Official (`refusal-notice.ts:52-54`, `chromium.ts:377,399,424,871,887,907`):
    // page editor schemes downgrade to Copy without direct user input on this document.
    if source == AppSchemeSource::Page
        && !tab.prompts.doc.document_input
        && browser_policy::is_page_only_app_scheme(href)
    {
        action = AppSchemeAction::Copy;
    }
    let Some(token) = random_review_token() else {
        return false;
    };
    let anchor = if !tab.loading {
        TabAnchor::Settled(tab.url.clone())
    } else if source == AppSchemeSource::Conversation {
        TabAnchor::UnsettledConversation
    } else {
        TabAnchor::UnsettledPage(tab.url.clone())
    };
    let ttl = if matches!(action, AppSchemeAction::Open | AppSchemeAction::Mail) {
        TtlPhase::Unscheduled
    } else {
        TtlPhase::CopyOnly
    };
    b.active_app_reviews.borrow_mut().insert(
        tab_id,
        AppLinkReview {
            token,
            tab_id,
            url: href.to_owned(),
            source,
            action,
            expires_at: Instant::now() + Duration::from_secs(REVIEW_TTL_SECS),
            anchor,
            measure: TargetMeasure::Unmeasured,
            win: WindowBound::Unknown,
            ttl,
            phase: AppLinkPhase::Unshown,
        },
    );
    app.bump_panels_scope();
    true
}

/// Clears all active native app-link reviews immediately.
pub fn clear_native_app_link_reviews(app: &mut dyn BrowserSurfaceHost) {
    let b = app.browser();
    if !b.active_app_reviews.borrow().is_empty() {
        b.active_app_reviews.borrow_mut().clear();
        app.bump_panels_scope();
    }
}

/// Drains page-origin `EngineMsg::AppLinkBlocked` notices and prunes/expires active reviews.
pub fn poll_app_link_reviews(app: &mut dyn BrowserSurfaceHost) -> bool {
    let mut changed = false;
    if app.browser().host.has_app_links() {
        let links: Vec<_> = app.browser_mut().host.drain_app_links().collect();
        for (tab_id, url) in links {
            if !app.is_embed_tab(tab_id)
                && queue_browser_app_link_review_for_tab(app, tab_id, &url, AppSchemeSource::Page)
            {
                changed = true;
            }
        }
    }
    changed |= sync_app_link_reviews(app);
    changed
}

pub fn is_browser_tab_drawn_in_open_pane(app: &dyn BrowserSurfaceHost, tab_id: u64) -> bool {
    if app.window_blurred()
        || app.narrow()
        || app.settings_open()
        || !browser_tab_owner(app, tab_id)
            .is_some_and(|(srv, owner)| browser_panel_shows(app, srv, owner))
    {
        return false;
    }
    if !app.is_browser_side_tab_visible(tab_id) {
        return false;
    }
    let Some(sid) = app.panel_session_id() else {
        return false;
    };
    let key = browser_panel_key(tab_id);
    app.is_strip_tab_not_covered_by_new_tab(sid, &key)
}

pub fn is_browser_tab_currently_selected_and_open(
    app: &dyn BrowserSurfaceHost,
    tab_id: u64,
) -> bool {
    is_browser_tab_drawn_in_open_pane(app, tab_id)
}

/// Tears down reviews whose tab closed/navigated/loaded/hid or window blurred, and
/// downgrades 60 s TTL-expired reviews (`notice-actions.ts:21-25`) to Copy-only.
pub fn sync_app_link_reviews(app: &mut dyn BrowserSurfaceHost) -> bool {
    if app.browser().active_app_reviews.borrow().is_empty() {
        return false;
    }
    if app.window_blurred() {
        app.browser().active_app_reviews.borrow_mut().clear();
        app.bump_panels_scope();
        return true;
    }
    let pane_open =
        !app.narrow() && !app.settings_open() && (app.side_open() || app.bottom_open());
    // Evaluate pane visibility before borrowing `active_app_reviews` mutably because
    // `side_tab_visible` resolves the side region without holding the RefCell guard.
    let tab_ids: Vec<u64> = app.browser().active_app_reviews.borrow().keys().copied().collect();
    let states: Vec<(u64, bool, bool)> = tab_ids
        .into_iter()
        .map(|tab_id| {
            let shows_owner = browser_tab_owner(app, tab_id)
                .is_some_and(|(srv, owner)| browser_panel_shows(app, srv, owner));
            let tab_visible =
                shows_owner && pane_open && is_browser_tab_drawn_in_open_pane(app, tab_id);
            (tab_id, shows_owner, tab_visible)
        })
        .collect();
    let now = Instant::now();
    let mut changed = false;
    let b = app.browser();
    let before = b.active_app_reviews.borrow().len();
    b.active_app_reviews.borrow_mut().retain(|&tab_id, r| {
        let Some(tab) = b.host.tab(tab_id) else {
            return false;
        };
        let (shows_owner, tab_visible) = states
            .iter()
            .find_map(|&(id, owner, vis)| (id == tab_id).then_some((owner, vis)))
            .unwrap_or((false, false));
        let eff = step_review(
            r,
            ReviewEvent::SyncTab {
                tab_url: &tab.url,
                loading: tab.loading,
                shows_owner,
                pane_open,
                active: tab_visible,
                now,
            },
        );
        if eff == ReviewEffect::Changed {
            changed = true;
        }
        eff != ReviewEffect::Destroy
    });
    changed |= b.active_app_reviews.borrow().len() != before;
    if changed {
        app.bump_panels_scope();
    }
    changed
}

fn step_by_token(
    app: &dyn BrowserSurfaceHost,
    token: &str,
    f: impl FnOnce(&mut AppLinkReview) -> ReviewEffect,
) -> Option<(u64, ReviewEffect)> {
    let mut reviews = app.browser().active_app_reviews.borrow_mut();
    let r = reviews.values_mut().find(|r| r.token == token)?;
    Some((r.tab_id, f(r)))
}

/// Tracks the drawn screen rect of an active review bar so the 500 ms activation timer starts
/// ONLY once the bar is visible AND stationary in the focused window.
pub fn observe_app_link_review_layout(
    app: &mut dyn BrowserSurfaceHost,
    token: &str,
    rect: [f32; 4],
    tx: &mut Tx,
) {
    tx.live_only();
    let now = Instant::now();
    if app.window_blurred() {
        clear_native_app_link_reviews(app);
        sync_review_wake(app, now, None, tx);
        return;
    }
    let tab_id = app
        .browser()
        .active_app_reviews
        .borrow()
        .values()
        .find(|r| r.token == token)
        .map(|r| r.tab_id);
    let Some(tab_id) = tab_id else {
        sync_review_wake(app, now, None, tx);
        return;
    };
    let visible_now = is_browser_tab_currently_selected_and_open(app, tab_id)
        && rect[2] > 0.5
        && rect[3] > 0.5;
    let eff = {
        let mut reviews = app.browser().active_app_reviews.borrow_mut();
        let Some(r) = reviews.get_mut(&tab_id).filter(|r| r.token == token) else {
            return;
        };
        step_review(r, ReviewEvent::BarLayout { rect, visible_now, now })
    };
    let hint = match eff {
        ReviewEffect::WakeAfter(d) => Some(d),
        ReviewEffect::BumpInstant => {
            app.bump_panels_scope();
            tx.instant();
            None
        }
        _ => None,
    };
    sync_review_wake(app, now, hint, tx);
}

/// Records pointer-down (`Phase::Down`) on Open/Copy or Dismiss (`activation-delay.ts:13-53`).
pub fn note_app_link_pointer(
    app: &mut dyn BrowserSurfaceHost,
    token: &str,
    is_action: bool,
    phase: rune::Phase,
    cancelled: bool,
    tx: &mut Tx,
) {
    tx.live_only();
    match phase {
        rune::Phase::Down => {
            let _ = step_by_token(app, token, |r| {
                step_review(r, ReviewEvent::PointerDown { is_action, now: Instant::now() })
            });
        }
        rune::Phase::Up if cancelled => {
            let _ = step_by_token(app, token, |r| {
                step_review(r, ReviewEvent::PointerCancel { is_action })
            });
        }
        _ => {}
    }
}

/// Re-evaluates `fits()` whenever the window viewport resizes while a review bar is active.
pub fn observe_app_link_window_rect(
    app: &mut dyn BrowserSurfaceHost,
    win_rect: [f32; 4],
    tx: &mut Tx,
) -> bool {
    let mut flipped = false;
    {
        let mut reviews = app.browser().active_app_reviews.borrow_mut();
        if reviews.is_empty() {
            return false;
        }
        let now = Instant::now();
        for r in reviews.values_mut() {
            flipped |=
                step_review(r, ReviewEvent::WindowRect { win_rect, now }) == ReviewEffect::BumpInstant;
        }
    }
    if flipped {
        app.bump_panels_scope();
        tx.instant();
    }
    flipped
}

fn apply_fit_event(
    app: &mut dyn BrowserSurfaceHost,
    token: &str,
    ev: ReviewEvent<'_>,
    tx: &mut Tx,
) {
    if matches!(step_by_token(app, token, |r| step_review(r, ev)), Some((_, ReviewEffect::BumpInstant)))
    {
        app.bump_panels_scope();
        tx.instant();
    } else {
        tx.live_only();
    }
}

pub fn observe_app_link_target_box(
    app: &mut dyn BrowserSurfaceHost,
    token: &str,
    rect: [f32; 4],
    win_rect: Option<[f32; 4]>,
    tx: &mut Tx,
) {
    apply_fit_event(
        app,
        token,
        ReviewEvent::TargetBox { box_rect: rect, win_rect, now: Instant::now() },
        tx,
    );
}

pub fn observe_app_link_target_text(
    app: &mut dyn BrowserSurfaceHost,
    token: &str,
    rect: [f32; 4],
    tx: &mut Tx,
) {
    apply_fit_event(
        app,
        token,
        ReviewEvent::TargetText { text_size: [rect[2], rect[3]], now: Instant::now() },
        tx,
    );
}

/// Handles a native click/key activation (`El::on_press`) on the review bar's Open/Copy button.
pub fn confirm_app_link_review(app: &mut dyn BrowserSurfaceHost, token: &str, tx: &mut Tx) {
    if sync_app_link_reviews(app) {
        sync_review_wake(app, Instant::now(), None, tx);
    }
    if app.window_blurred() {
        return;
    }
    let by_keys = tx.by_keys();
    let Some((tab_id, ReviewEffect::Activated)) = step_by_token(app, token, |r| {
        step_review(r, ReviewEvent::TryActivate { is_action: true, by_keys, now: Instant::now() })
    }) else {
        return;
    };
    if !is_browser_tab_currently_selected_and_open(app, tab_id) {
        return;
    }
    let Some(review) = app.browser().active_app_reviews.borrow_mut().remove(&tab_id) else {
        return;
    };
    sync_review_wake(app, Instant::now(), None, tx);
    if review.token != token {
        return;
    }
    let can_open = matches!(review.action, AppSchemeAction::Open | AppSchemeAction::Mail)
        && review.target_fits
        && Instant::now() < review.expires_at;
    if can_open && app.is_live() && is_confirmed_app_scheme_url(&review.url, review.source) {
        app.open_confirmed_app_url(tx, &review.url, review.source);
    } else {
        copy_link_with_toast(app, tx, review.url);
    }
    app.bump_panels_scope();
    tx.instant();
}

/// Handles a native click/key activation (`El::on_press`) on the review bar's Dismiss button.
pub fn dismiss_app_link_review(app: &mut dyn BrowserSurfaceHost, token: &str, tx: &mut Tx) {
    let synced = sync_app_link_reviews(app);
    let by_keys = tx.by_keys();
    if let Some((tab_id, ReviewEffect::Activated)) = step_by_token(app, token, |r| {
        step_review(r, ReviewEvent::TryActivate { is_action: false, by_keys, now: Instant::now() })
    }) {
        app.browser().active_app_reviews.borrow_mut().remove(&tab_id);
        sync_review_wake(app, Instant::now(), None, tx);
        app.bump_panels_scope();
        tx.instant();
    } else if synced {
        sync_review_wake(app, Instant::now(), None, tx);
    }
}