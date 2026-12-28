//! Review's keys: cycling the changed files and the diff viewer's own keys.

use rune::{KeyEvent, Tx};

use super::state::session_review;
use super::with_review_mut;
use crate::App;

/// Cycles to the next (`forward == true`) or previous changed file in Review's single-file preview,
/// matching `SessionReviewV2` (`packages/session-ui/src/v2/components/session-review-v2.tsx:215-262`).
fn step_review_file(app: &mut App, sid: &str, forward: bool, tx: &mut Tx) -> bool {
    let target = {
        let Some(sr) = session_review(app, sid).filter(|sr| !sr.listed.is_empty()) else {
            return false;
        };
        let order = opencode_code_view::data::review::sort_review_paths(&sr.listed);
        if order.is_empty() {
            return false;
        }
        let at = sr.active_path.as_deref().and_then(|a| order.iter().position(|p| p == a)).unwrap_or(0);
        let len = order.len();
        order[if forward { (at + 1) % len } else { (at + len - 1) % len }].clone()
    };
    tx.instant();
    with_review_mut(app, sid, |sr| {
        sr.show(&target);
        sr.reveal_in_tree(&target, tx);
    });
    crate::review::request_missing_file_texts(app, sid);
    crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
    if matches!(tx.focused(), Some("review-prev-file" | "review-next-file")) {
        tx.focus(if forward { "review-next-file" } else { "review-prev-file" }, false);
    }
    true
}

/// Keys for the routed session's review while its tab shows:
/// - Bare Left/Right cycles previous/next changed file anywhere outside editable inputs and tree
///   rows (`packages/session-ui/src/v2/components/session-review-v2.tsx:228-262`).
/// - With the side pane focused, the diff viewer's own keys (hunks, `[`/`]`, copy, find).
pub fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    crate::files::split::ready_review_module(app).is_some_and(|m| (m.key_diff)(app, ev, tx))
}

pub(crate) fn key_impl(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let stage = app.fixture_run.stage.is_some();
    let visible = if stage {
        app.is_review_active()
    } else {
        !app.narrow() && app.side_tab_visible(crate::review::REVIEW_KEY)
    };
    if !visible {
        return false;
    }
    let Some(sid) = app.active_session_id().map(str::to_owned) else { return false };
    let (review_pane, side_focused, active_pane_focus, covered_by_new_tab) = {
        let side = app.kernel.slots.get(&crate::panels::SIDE);
        let panel_sid = app.panel_session_id();
        let review_pane = panel_sid
            .and_then(|psid| side.sessions.get(psid))
            .map_or(crate::panels::SessionPane::Side, |st| {
                crate::panels::tabs::session_tab_pane(&st.tab_state.tabs, crate::review::REVIEW_KEY)
            });
        let covered = !stage
            && panel_sid.is_some_and(|psid| {
                app.shown_new_tab(psid, review_pane, Some(crate::review::REVIEW_KEY)).is_some()
            });
        (review_pane, side.focus.is_focused(), side.active_pane_focus, covered)
    };
    if covered_by_new_tab {
        return false;
    }
    let unmodified = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.shift;
    if unmodified
        && matches!(ev.key, rune::Key::Left | rune::Key::Right)
        && (stage || !side_focused || active_pane_focus == review_pane)
    {
        let diff_find_focused =
            session_review(app, &sid).is_some_and(|sr| sr.diffs.find_open() && sr.diffs.find.input.focused);
        let in_tree = tx.focused().is_some_and(|k| k.starts_with("rt:") || k.starts_with("ft:"));
        let in_comment = {
            let server = app.comment_server_for_session(&sid);
            let same = crate::servers::runtime::same_peer_key;
            let lc = app.kernel.slots.get(&crate::line_comments::LINE_COMMENTS);
            lc.has_active_card_for(&server, same) || lc.any_draft_focused_matching(&server, &sid, same)
        };
        if !app.composer.focused
            && !crate::plugin_host::field_focused(app)
            && !app.kernel.slots.get(&crate::find::FIND).input.focused
            && !diff_find_focused
            && !in_tree
            && !in_comment
        {
            let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
            let forward = (ev.key == rune::Key::Right) ^ rtl;
            if step_review_file(app, &sid, forward, tx) {
                return true;
            }
        }
    }
    if app.composer.focused || !side_focused || (!stage && active_pane_focus != review_pane) {
        return false;
    }
    if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && tx.focused().is_none()
        && let rune::Key::Text(ref t) = ev.key
        && matches!(t.as_str(), "[" | "]")
        && session_review(app, &sid).is_some_and(|sr| sr.diffs.only().is_some())
    {
        return step_review_file(app, &sid, t == "]", tx);
    }
    if session_review(app, &sid).is_none() {
        return false;
    }
    let mut handled = false;
    with_review_mut(app, &sid, |sr| {
        handled = sr.diffs.handle_key(ev, tx, &crate::code_view::DesktopKeys);
    });
    handled
}
