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
/// loading, zoom `!= 1.0`, Settings, fixture stages, assistive speech, settled pure-CPU software
/// mode, active panel/sidebar resizes or flights, narrow non-conversation tabs, or empty
/// transcripts.
pub(crate) fn timeline_owns_pose(app: &App) -> Option<&str> {
    let Route::Session { id, .. } = rune::Tracked::untracked(&app.route) else {
        return None;
    };
    if app.narrow() && app.narrow_view() != crate::narrow::CONVERSATION {
        return None;
    }
    let shown = app.displayed_session(id)?;
    if app.loading_session(id)
        || (app.effective_zoom_untracked() - 1.0).abs() > 1e-4
        || app.settings_open()
        || app.fixture_run.stage.is_some()
        || crate::speech::listening(app)
        || session_view::TimelineHost::is_settled_software(app)
    {
        return None;
    }
    let side = app.kernel.slots.untracked(&crate::panels::SIDE);
    if side.chat_resize.dragging()
        || side.split_resize.dragging()
        || side.bottom_resize.dragging()
        || side.edge_flight.is_flying()
        || side.pane_flight.get() != crate::panels::state::flight::PaneFlight::Idle
        || side.closing.session().is_some()
        || side.pane_drag.active()
        || matches!(
            rune::Tracked::untracked(&app.gestures.sidebar_drag),
            crate::view::sidebar::Resize::Dragging(_)
        )
        || rune::Tracked::untracked(&app.workspace_panes.panel_sidebar).is_dragging()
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
    if timeline_owns_pose(app) != Some(session) {
        return None;
    }
    let window_id = app.kernel.slots.untracked(&crate::panels::SIDE).window_id();
    let scale = opencode_ui::scroller::device_scale();
    Some(session_view::timeline::pose_layer_id(window_id, session, p, scale))
}