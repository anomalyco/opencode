//! Review's keys: cycling the changed files and the diff viewer's own keys.

use rune::{KeyEvent, Tx};

use super::state::session_review;
use super::with_review_mut;
use crate::App;

/// Depth-first changed-file order with subfolders before sibling files, matching
/// `plugins/review/kinds.js` and Desktop's `packages/gui-plugins/src/review/kinds.ts`.
fn sorted_review_paths(paths: &[String]) -> Vec<String> {
    use std::collections::{BTreeMap, HashMap};
    let mut children: HashMap<String, BTreeMap<(bool, String), String>> = HashMap::new();
    for p in paths {
        let mut cur = String::new();
        let parts: Vec<&str> = p.split('/').collect();
        for (i, name) in parts.iter().enumerate() {
            let parent = cur.clone();
            if !cur.is_empty() {
                cur.push('/');
            }
            cur.push_str(name);
            let is_file = i + 1 == parts.len();
            children.entry(parent).or_default().entry((is_file, (*name).to_owned())).or_insert_with(|| cur.clone());
        }
    }
    fn walk(parent: &str, children: &HashMap<String, BTreeMap<(bool, String), String>>, out: &mut Vec<String>) {
        if let Some(entries) = children.get(parent) {
            for ((is_file, _), path) in entries {
                if *is_file {
                    out.push(path.clone());
                } else {
                    walk(path, children, out);
                }
            }
        }
    }
    let mut out = Vec::with_capacity(paths.len());
    walk("", &children, &mut out);
    out
}

/// Cycles to the next (`forward == true`) or previous changed file in Review's single-file preview,
/// matching `SessionReviewV2` (`packages/session-ui/src/v2/components/session-review-v2.tsx:215-262`).
fn step_review_file(app: &mut App, sid: &str, forward: bool, tx: &mut Tx) -> bool {
    let target = {
        let Some(sr) = session_review(app, sid).filter(|sr| !sr.listed.is_empty()) else {
            return false;
        };
        let order = sorted_review_paths(&sr.listed);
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
        if sr.tree.reveal(&target, tx) {
            sr.bump_tree_rev();
        }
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
    if !app.is_review_active() {
        return false;
    }
    let Some(sid) = app.active_session_id().map(str::to_owned) else { return false };
    let unmodified = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.shift;
    if unmodified && matches!(ev.key, rune::Key::Left | rune::Key::Right) {
        let diff_find_focused =
            session_review(app, &sid).is_some_and(|sr| sr.diffs.find_open() && sr.diffs.find.input.focused);
        let in_tree = tx.focused().is_some_and(|k| k.starts_with("rt:") || k.starts_with("ft:"));
        let in_comment = {
            let lc = app.kernel.slots.get(&crate::line_comments::LINE_COMMENTS);
            lc.active_card.is_some() || lc.any_draft_focused(&sid)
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
    if app.composer.focused || !app.kernel.slots.get(&crate::panels::SIDE).focus.is_focused() {
        return false;
    }
    if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && tx.focused().is_none()
        && let rune::Key::Text(ref t) = ev.key
        && matches!(t.as_str(), "[" | "]")
        && session_review(app, &sid).is_some_and(|sr| sr.diffs.only().is_some())
    {
        return step_review_file(app, &sid, t == "]", tx);
    }
    app.kernel.slots.get_mut(&crate::review::REVIEW).sessions.get_mut(&sid).is_some_and(|sr| sr.diffs.handle_key(ev, tx, &crate::code_view::DesktopKeys))
}
