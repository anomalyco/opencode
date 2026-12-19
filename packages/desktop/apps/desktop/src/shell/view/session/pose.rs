//! Single-window `PoseOnly` ownership and `on_near_top_if` wiring for the session timeline
//! (`rune#6503`).

use session_view::palette::Pal;

use crate::{App, Route};

/// Handles `El::on_near_top_if` crossings for session `session`, recording raw scrollport
/// proximity unconditionally so leaving the bottom on short-overflow timelines (`max < 200 pt`)
/// never loses pagination, and returning `true` only when the active flip alters the slow
/// older-page loading indicator.
pub(crate) fn on_near_top(app: &mut App, session: &str, near_top: bool) -> bool {
    let ends = rune::Tracked::untracked(&app.timeline_fx.ends);
    let at_end_or_due = ends.at_end(session) || ends.due(session);
    app.pages.set_near_top(session, near_top, at_end_or_due)
}

/// Returns the displayed session ID when the session timeline owns this window's single
/// `PoseOnly` retained scroll layer (`POSE_MAX_ARMED_LAYERS == 1`), declining fail-closed during
/// loading, Settings, fixture stages, assistive speech, settled pure-CPU software mode, narrow
/// non-conversation tabs, or empty transcripts.
///
/// Keeps `RetainedLayerSpec` attached across sidebar/panel flights and resizes: Rune already
/// declines `PoseOnly` live during active animations, layout changes, and pointer captures, so
/// staying attached avoids dropping/reallocating the timeline layer and triggering double
/// `timeline-area` + `timeline-fade` rebuilds on toggle/resize boundaries.
pub(crate) fn timeline_owns_pose(app: &App) -> Option<&str> {
    let Route::Session { id, .. } = rune::Tracked::untracked(&app.route) else {
        return None;
    };
    if app.narrow() && app.narrow_view() != crate::narrow::CONVERSATION {
        return None;
    }
    let shown = app.displayed_session(id)?;
    if app.loading_session(id)
        || app.settings_open()
        || app.fixture_run.stage.is_some()
        || crate::speech::listening(app)
        || session_view::TimelineHost::is_settled_software(app)
    {
        return None;
    }
    let non_empty = rune::Tracked::untracked(&app.transcripts)
        .get(shown)
        .is_some_and(|t| !t.messages.is_empty());
    non_empty.then_some(shown)
}

/// Resolves the certified `owner_slot = 0` [`rune::present::RetainedLayerId`] for `session` when
/// the timeline currently owns this window's `PoseOnly` slot.
pub(crate) fn layer_id(
    app: &App,
    p: &Pal,
    session: &str,
) -> Option<rune::present::RetainedLayerId> {
    if !opencode_ui::scroller::use_legacy_retained_layer()
        || timeline_owns_pose(app) != Some(session)
    {
        return None;
    }
    let window_id = app.kernel.slots.untracked(&crate::panels::SIDE).window_id();
    let scale = opencode_ui::scroller::device_scale();
    Some(session_view::timeline::pose_layer_id(window_id, session, p, scale))
}

fn shown_session(app: &App) -> Option<&str> {
    let Route::Session { id, .. } = rune::Tracked::untracked(&app.route) else {
        return None;
    };
    app.displayed_session(id)
}

/// Syncs clamped-sticky header state after each drawn frame (`PoseOnly` included), waking `poll`
/// strictly on a `false <-> true` crossing so steady scrolling stays on `PoseOnly`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn on_frame_drawn(app: &App) {
    let Some(sid) = shown_session(app) else { return };
    if rune::Tracked::untracked(&app.timeline_fx.ends).recall.sync_clamped_sticky(sid)
        && let Some(w) = rune::Tracked::untracked(&app.waker).as_ref()
    {
        w();
    }
}

/// Returns `true` when the displayed timeline's clamped-sticky state flipped since the last commit.
pub(crate) fn poll_sticky_fade(app: &App) -> bool {
    let Some(sid) = shown_session(app) else { return false };
    rune::Tracked::untracked(&app.timeline_fx.ends).recall.poll_clamped_sticky(sid)
}

/// Runs post-scheduler timeline checks outside `SKIP_TIMELINE_QUIET`: interrupted smooth
/// return-to-end glide detection and clamped-sticky header crossings.
pub(crate) fn poll_timeline(app: &App, now: f64, tx: &mut rune::Tx) -> bool {
    session_view::jump::poll_glide(app, now, tx);
    poll_sticky_fade(app)
}