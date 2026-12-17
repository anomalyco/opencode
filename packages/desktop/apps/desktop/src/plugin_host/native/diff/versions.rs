//! The versions a plugin's `Dep::Diff*` reads hash to, so a signal fires only when what it reads changed.

use std::hash::{Hash, Hasher};

use rune_kit::diff::DiffMode;

use super::state::{live_review_base_of, review_totals, session_review, sources, status};
use crate::App;
use crate::code_view::ExpandMode;
use crate::review::ChangeMode;

/// The version of what `Dep::DiffTotals(session)` reads (`DiffDocument:Totals`).
pub fn totals_version(app: &App, session: &str) -> (usize, u32, u32) {
    review_totals(session_review(app, session))
}

/// The version of what `Dep::DiffMeta(session)` reads: source, status, error, active path and
/// available sources, without hunk line counts or sticky headers.
pub fn meta_version(app: &App, session: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let sr = session_review(app, session);
    (
        sr.map_or(ChangeMode::Git, |r| r.mode).name(),
        status(sr),
        sr.and_then(|r| r.load.failed()),
        sr.and_then(|r| r.active_path.as_deref()),
        sources(app, session),
    )
        .hash(&mut h);
    h.finish()
}

/// The version of what `Dep::DiffTree(session)` reads: the visible change-tree rows, their
/// folder expansion and counts, and each changed file's status kind (`add`, `del`, `mix`).
pub fn tree_version(app: &App, session: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    if let Some(sr) = session_review(app, session) {
        let len = sr.tree.visible_len();
        len.hash(&mut h);
        for i in 0..len {
            if let Some((node, tr)) = sr.tree.row(i) {
                (tr.id, node.dir, tr.depth, node.dir && sr.tree.is_expanded(tr.id), sr.folder_label(tr.id)).hash(&mut h);
            }
        }
        sr.listed.len().hash(&mut h);
        for path in &sr.listed {
            let st = sr.tree.get(path).and_then(|n| n.data.as_ref()).map(|m| m.status);
            (path, st).hash(&mut h);
        }
        sr.highlighted_filter_path.hash(&mut h);
    }
    crate::files::view::tree_width_bits("review-tree", session).hash(&mut h);
    h.finish()
}

pub type FindVersion = (usize, usize, String, bool);
pub type DiffVersion = (u64, u64, u64, bool, bool, Option<usize>, Option<FindVersion>);

/// The version of what `Dep::Diff(session)` reads: the session stamp (kept at `.0` for
/// `Diff.Changed`), `diffs.keys_rev()` / `diffs.rev()` (bumped when header collapse, fold
/// reveal, wrap toggle, or offline text failure rebuilds rows without touching `sr.stamp`),
/// the active modes, sticky header, and find bar.
pub fn version(app: &App, session: &str) -> DiffVersion {
    let review = app.kernel.slots.get(&crate::review::REVIEW);
    let sr = review.session_for(session, live_review_base_of(&app.source));
    // The find bar the diff draws over itself: open, its matches, its field.
    let find = sr.map(|sr| &sr.diffs).filter(|d| d.find_open()).map(|d| (d.find_count(), d.find_index(), d.find.input.text.clone(), d.find.input.focused));
    let diff_mode = sr.map_or(review.diff_mode, |sr| sr.effective_diff_mode(review.diff_mode));
    (
        sr.map_or(0, |sr| sr.stamp),
        sr.map_or(0, |sr| sr.diffs.keys_rev()),
        sr.map_or(0, |sr| sr.diffs.rev()),
        diff_mode == DiffMode::Split,
        review.expand_mode == ExpandMode::Expand,
        sr.and_then(|sr| sr.diffs.sticky_file()),
        find,
    )
}

/// The version of what `Dep::DiffView(session)` reads: the diff document state (`version`)
/// plus the session's wide-Review line comments and inline draft editors (`LINE_COMMENTS`).
pub fn view_version(app: &App, session: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    version(app, session).hash(&mut h);
    let server = app.comment_server_for_session(session);
    server.hash(&mut h);
    app.kernel
        .slots
        .get(&crate::line_comments::LINE_COMMENTS)
        .surface_version_matching(&server, session, crate::line_comments::Surface::Review, crate::servers::runtime::same_peer_key)
        .hash(&mut h);
    h.finish()
}

/// The version of what `Dep::NarrowReview(session)` reads: the session stamp, each open
/// narrow diff's path and row/wrap revisions, and the session's narrow-Review line comments.
pub fn narrow_version(app: &App, session: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    opencode_ui::style::touch_controls().hash(&mut h);
    if let Some(sr) = session_review(app, session) {
        sr.stamp.hash(&mut h);
        sr.narrow.open_diffs().len().hash(&mut h);
        for (path, doc) in sr.narrow.open_diffs() {
            (path, doc.keys_rev(), doc.rev()).hash(&mut h);
        }
    }
    let server = app.comment_server_for_session(session);
    server.hash(&mut h);
    app.kernel
        .slots
        .get(&crate::line_comments::LINE_COMMENTS)
        .surface_version_matching(&server, session, crate::line_comments::Surface::Narrow, crate::servers::runtime::same_peer_key)
        .hash(&mut h);
    h.finish()
}
