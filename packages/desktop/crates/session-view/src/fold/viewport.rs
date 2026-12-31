//! Non-generic viewport-width and fold-bracket resolution helpers outlined from [`super`].

use opencode_kit::model::ProseText;
use opencode_ui::virtual_key::with_prefixed_key;

use super::{Fold, VIEWPORT_W, compute_fold_bracket, default_viewport, fold_bracket_cached};
use crate::recall::Recall;
use crate::user_markdown::UserMarkdownScan;

pub(super) mod ops {
    use crate::TimelineHost;

    pub(in crate::fold) trait FoldViewportOps: 'static {
        fn fold_user_messages(&self) -> bool;
        fn wrap_code_blocks(&self) -> bool;
        fn timeline_frame(&self) -> Option<&'static str>;
        fn is_primary_session(&self, session: &str) -> bool;
    }

    const _: Option<&dyn FoldViewportOps> = None;

    impl<S: TimelineHost> FoldViewportOps for S {
        fn fold_user_messages(&self) -> bool {
            <S as TimelineHost>::fold_user_messages(self)
        }

        fn wrap_code_blocks(&self) -> bool {
            <S as TimelineHost>::wrap_code_blocks(self)
        }

        fn timeline_frame(&self) -> Option<&'static str> {
            <S as TimelineHost>::timeline_frame(self)
        }

        fn is_primary_session(&self, session: &str) -> bool {
            crate::genui::is_primary_session(self, Some(session))
        }
    }
}

fn clamped_viewport_bits(r: [f32; 4]) -> u32 {
    r[2].clamp(0.0, default_viewport()).to_bits()
}

/// Read the same width the timeline wraps at as the split moves. Fall back to the
/// outer frame or `scroll-{session}` before the growth stack first lays out.
fn read_timeline_width<T: PartialEq + 'static>(
    s: &dyn ops::FoldViewportOps,
    session: &str,
    f: impl Fn([f32; 4]) -> T + Copy + 'static,
) -> Option<T> {
    if !s.is_primary_session(session) {
        return with_prefixed_key("scroll-", session, |key| rune::memo::layout_with(key, f));
    }
    if let Some(held_w) = crate::timeline::held_width() {
        if !crate::timeline::keep_layout_rect("timeline") {
            match s.timeline_frame() {
                Some(frame) => {
                    let _ = crate::timeline::keep_layout_rect(frame);
                }
                None => {
                    let _ = with_prefixed_key("scroll-", session, crate::timeline::keep_layout_rect);
                }
            }
        }
        return Some(f([0.0, 0.0, held_w, 0.0]));
    }
    rune::memo::layout_with("timeline", f).or_else(|| match s.timeline_frame() {
        Some(frame) => rune::memo::layout_with(frame, f),
        None => with_prefixed_key("scroll-", session, |key| rune::memo::layout_with(key, f)),
    })
}

#[inline(never)]
pub(super) fn viewport(s: &dyn ops::FoldViewportOps, session: &str) -> f32 {
    let v = s
        .fold_user_messages()
        .then(|| read_timeline_width(s, session, clamped_viewport_bits))
        .flatten()
        .map_or_else(default_viewport, f32::from_bits);
    VIEWPORT_W.set(v);
    v
}

fn viewport_for_bracket(
    s: &dyn ops::FoldViewportOps,
    session: &str,
    def: f32,
    bracket: Option<(f32, f32)>,
) -> f32 {
    let Some((lo, hi)) = bracket else {
        return def;
    };
    let pred = move |r: [f32; 4]| r[2].clamp(0.0, def) < hi;
    let folded = read_timeline_width(s, session, pred);
    if folded == Some(true) { lo } else { def }
}

#[inline(never)]
pub(super) fn viewport_for_prose(
    s: &dyn ops::FoldViewportOps,
    session: &str,
    text: &ProseText,
    scan: UserMarkdownScan,
) -> f32 {
    let def = default_viewport();
    if !s.fold_user_messages() {
        return def;
    }
    let wrap_code = scan.is_active() && scan.has_code_block() && s.wrap_code_blocks();
    let bracket = fold_bracket_cached(text.content_hash(), text.len(), wrap_code, || {
        text.with_str(|body| compute_fold_bracket(body, def, wrap_code, scan))
    });
    viewport_for_bracket(s, session, def, bracket)
}

#[inline(never)]
pub(super) fn viewport_for_scan(
    s: &dyn ops::FoldViewportOps,
    session: &str,
    text: &str,
    scan: UserMarkdownScan,
) -> f32 {
    let def = default_viewport();
    if !s.fold_user_messages() {
        return def;
    }
    let wrap_code = scan.is_active() && scan.has_code_block() && s.wrap_code_blocks();
    let bracket = fold_bracket_cached(
        crate::user_markdown::content_hash(text),
        text.len(),
        wrap_code,
        || compute_fold_bracket(text, def, wrap_code, scan),
    );
    viewport_for_bracket(s, session, def, bracket)
}

#[inline(never)]
pub(super) fn viewport_for(s: &dyn ops::FoldViewportOps, session: &str, text: &str) -> f32 {
    if !s.fold_user_messages() {
        return default_viewport();
    }
    viewport_for_scan(s, session, text, crate::user_markdown::scan_str(text))
}

#[inline(never)]
pub(super) fn place<'a>(
    s: &'a dyn ops::FoldViewportOps,
    session: &'a str,
) -> impl Fn(&str) -> Fold + 'a {
    let viewport = viewport(s, session);
    move |_| Fold { viewport }
}

/// Whether user prompt row `u-{id}` was drawn above the top edge of `session`'s viewport.
#[inline(never)]
pub(super) fn row_past_top(recall: &Recall, session: &str, id: &str) -> bool {
    let marks = recall.marks(session);
    marks
        .view_drawn_rect()
        .zip(with_prefixed_key("u-", id, |row| marks.row_drawn_rect(row)))
        .is_some_and(|(view, row)| row[1] < view[1] - 0.5)
}
