//! Safe `Copy` 5-function hook table and direct `workspace_diff` forwarders for `diff::overview`.
//!
//! Compiled strictly under `target_arch = "wasm32"` (`opencode-code-view` has no `build.rs`
//! check-cfg for split web builds). Native builds bypass this module completely with direct calls.
//! `opencode-desktop` calls [`install_hooks`] synchronously before Frame 0 on unsplit `wasm32`,
//! and inside `workspace_diff`'s `install_hooks` on split builds, keeping `diff::overview` bodies
//! out of `app_bg.wasm` and `workspace_code.wasm` while `workspace_diff` is unloaded.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use opencode_ui::palette::Pal;
use rune::{El, Tx};

use super::index::{CommentedLines, SavedCommentsVersion};
use super::{
    DiffOverview, RailEffects, RailEvent, RailMode, jump_to_row_impl, step_rail_impl, view,
};
use crate::diff::state::DiffDocState;
use crate::notes::LineNotes;

type GetDiffMut<S> = Rc<dyn Fn(&mut S) -> &mut DiffDocState>;
type BuildRailFn = fn(
    &DiffDocState,
    &Pal,
    &str,
    bool,
    &dyn Any,
    Option<SavedCommentsVersion<'_>>,
    Option<CommentedLines<'_>>,
) -> Option<(El, Option<El>)>;

#[derive(Clone, Copy)]
struct DiffOverviewHooks {
    build_rail: BuildRailFn,
    clear: fn(&mut DiffOverview),
    estimated_bytes: fn(&DiffOverview) -> usize,
    step_rail: fn(&mut RailMode, RailEvent) -> RailEffects,
    jump_to_row: fn(&mut DiffDocState, usize, &mut Tx),
}

thread_local! {
    static HOOKS: Cell<Option<DiffOverviewHooks>> = const { Cell::new(None) };
}

fn build_rail_hook<S: 'static>(
    doc: &DiffDocState,
    p: &Pal,
    root_key: &str,
    sticky_cap: bool,
    get_mut: &dyn Any,
    saved_comments_version: Option<SavedCommentsVersion<'_>>,
    commented_lines: Option<CommentedLines<'_>>,
) -> Option<(El, Option<El>)> {
    let get_mut = get_mut.downcast_ref::<GetDiffMut<S>>()?;
    view::build_rail_erased(doc, p, root_key, sticky_cap, get_mut, saved_comments_version, commented_lines)
}

/// Installs the live `diff::overview` hook table for host `S` (idempotent).
#[inline(never)]
pub fn install_hooks<S: 'static>() {
    if HOOKS.get().is_none() {
        HOOKS.set(Some(DiffOverviewHooks {
            build_rail: build_rail_hook::<S>,
            clear: DiffOverview::clear_impl,
            estimated_bytes: DiffOverview::estimated_bytes_impl,
            step_rail: step_rail_impl,
            jump_to_row: jump_to_row_impl,
        }));
    }
}

#[allow(clippy::type_complexity)]
pub(crate) fn build_rail<S: 'static>(
    s: &S,
    p: &Pal,
    root_key: &str,
    sticky_cap: bool,
    get: &Rc<dyn Fn(&S) -> &DiffDocState>,
    get_mut: &GetDiffMut<S>,
    notes: Option<&dyn LineNotes<S>>,
) -> Option<(El, Option<El>)> {
    let h = HOOKS.get()?;
    let doc = (get)(s);
    if let Some(n) = notes {
        let mut version = |path: &str| n.saved_comments_version(s, path);
        let mut lines = |path: &str| n.commented_lines(s, path);
        let version: SavedCommentsVersion<'_> = &mut version;
        let lines: CommentedLines<'_> = &mut lines;
        return (h.build_rail)(doc, p, root_key, sticky_cap, get_mut, Some(version), Some(lines));
    }
    (h.build_rail)(doc, p, root_key, sticky_cap, get_mut, None, None)
}

pub(in crate::diff) fn clear(o: &mut DiffOverview) {
    if let Some(h) = HOOKS.get() { (h.clear)(o); } else { o.clear_unloaded(); }
}

pub(in crate::diff) fn estimated_bytes(o: &DiffOverview) -> usize {
    HOOKS.get().map_or(0, |h| (h.estimated_bytes)(o))
}

pub(super) fn step_rail(mode: &mut RailMode, ev: RailEvent) -> RailEffects {
    HOOKS.get().map_or_else(RailEffects::default, |h| (h.step_rail)(mode, ev))
}

pub(super) fn jump_to_row(doc: &mut DiffDocState, row: usize, tx: &mut Tx) {
    if let Some(h) = HOOKS.get() { (h.jump_to_row)(doc, row, tx); }
}

/// Direct inline accessors used by `workspace_diff`-resident overview code (`mod.rs`, `view.rs`, `index.rs`).
pub(super) mod ops {
    use std::ops::Range;

    use rune::Tx;
    use rune_kit::diff::{DiffMode, DiffRowMeta, DiffState, FileDiff, LineRef, Side};

    use super::super::{ViewportLive, painted_thumb_rect, scroll_viewport_rect};
    use crate::diff::state::{DiffDocState, state_ops};

    #[inline] pub(in super::super) fn row_count(st: &DiffState) -> usize { state_ops::row_count(st) }
    #[inline] pub(in super::super) fn visible_rows(st: &DiffState) -> Range<usize> { state_ops::visible_rows(st) }
    #[inline] pub(in super::super) fn files(st: &DiffState) -> &[FileDiff] { state_ops::files(st) }
    #[inline] pub(in super::super) fn files_ptr(st: &DiffState) -> usize { st.files_ptr() }
    #[inline] pub(in super::super) fn file_path(f: &FileDiff) -> &str { f.path() }
    #[inline] pub(in super::super) fn keys_rev(st: &DiffState) -> u64 { state_ops::keys_rev(st) }
    #[inline] pub(in super::super) fn mode(st: &DiffState) -> DiffMode { state_ops::mode(st) }
    #[inline] pub(in super::super) fn only(st: &DiffState) -> Option<usize> { state_ops::only(st) }
    #[inline] pub(in super::super) fn collapsed(st: &DiffState, f: usize) -> bool { state_ops::collapsed(st, f) }
    #[inline] pub(in super::super) fn row_meta(st: &DiffState, i: usize) -> Option<DiffRowMeta> { state_ops::row_meta(st, i) }
    #[inline] pub(in super::super) fn row_of_line(st: &DiffState, f: usize, side: Side, line: u32) -> Option<usize> { state_ops::row_of_line(st, f, side, line) }
    #[inline] pub(in super::super) fn scroll_to_file(st: &mut DiffState, f: usize, tx: &mut Tx) { state_ops::scroll_to_file(st, f, tx); }
    #[inline] pub(in super::super) fn scroll_to_line(st: &mut DiffState, f: usize, lr: LineRef, tx: &mut Tx) { state_ops::scroll_to_line(st, f, lr, tx); }
    #[inline] pub(in super::super) fn find_rev(doc: &DiffDocState) -> u64 { doc.find_rev() }
    #[inline] pub(in super::super) fn for_each_find_hit(doc: &DiffDocState, mut f: impl FnMut(usize, Side, u32, bool)) {
        for (a, b, c, d) in doc.find_hit_lines() { f(a, b, c, d); }
    }
    #[inline] pub(in super::super) fn viewport_apply_scroll(vp: &ViewportLive, off_y: f32, max_y: f32, view_y: f32, snap: bool) { vp.apply_scroll(off_y, max_y, view_y, snap); }
    #[inline] pub(in super::super) fn viewport_write_thumb(vp: &ViewportLive, next: [f32; 4], snap: bool) { vp.write_thumb(next, snap); }
    #[inline] pub(in super::super) fn viewport_snap_thumb(vp: &ViewportLive, next: [f32; 4]) { vp.thumb_rect.snap(next); }
    #[inline] pub(in super::super) fn viewport_thumb_h(vp: &ViewportLive) -> f32 { vp.thumb_rect.get()[3] }
    #[inline] pub(in super::super) fn viewport_scroll_rect(off_y: f32, max_y: f32, view_y: f32, rail_h: f32) -> [f32; 4] { scroll_viewport_rect(off_y, max_y, view_y, rail_h) }
    #[inline] pub(in super::super) fn viewport_painted_rect(ratio: f32, frac: f32, rail_h: f32) -> [f32; 4] { painted_thumb_rect(ratio, frac, rail_h) }
    #[inline] pub(in super::super) fn viewport_clear(vp: &ViewportLive) { vp.clear(); }
    #[inline] pub(in super::super) fn path_split(path: &str) -> (&str, &str) { opencode_kit::path::split(path) }
    #[inline] pub(in super::super) fn diff_label() -> &'static str { opencode_i18n::t!("rune.diff.label") }
}
