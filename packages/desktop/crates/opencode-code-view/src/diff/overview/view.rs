//! Pure-Rune primitive rendering for the Review overview & hunk navigator rail:
//! merged added/removed/mixed bands, comment ticks, Find ticks, 180 Hz live viewport lens,
//! hover crosshair, and floating target preview tooltip (`0` GPU textures, `0` backdrop blur).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Drag, El, Phase, PointerEvent, TextStyle, Tx, col, el, memo, row, text};

use super::index::OverviewIndex;
#[cfg(target_arch = "wasm32")]
use super::index::{CommentedLines, SavedCommentsVersion};
use super::{
    BUCKETS, BandKind, MAX_TICKS, MIN_OVERVIEW_ROWS, MIN_VIEW_W, RAIL_H_BUCKET, RAIL_W, RailEvent,
    RailMode, ScrubDrag, apply_rail_event, frac_to_bucket, frac_to_tick_bucket, jump_to_row_impl,
    nearest_band, nearest_tick, ops, resolve_scrub_row, step_rail_impl,
};
use crate::HEADER_H;
use crate::diff::state::DiffDocState;
#[cfg(not(target_arch = "wasm32"))]
use crate::notes::LineNotes;

/// Minimum visual height of a hunk band marker.
const MIN_BAND_H: f32 = 2.0;
/// Maximum `root_key` byte length retained by the single-slot `RAIL_KEYS` TLS (`<= ~1.1 KiB`).
const MAX_CACHED_ROOT_KEY_BYTES: usize = 256;

struct RailKeys {
    root: Rc<str>,
    track: Rc<str>,
    overview: Rc<str>,
    scroll_target: Rc<str>,
}

rune::tls::thread_local! {
    static RAIL_KEYS: RefCell<Option<RailKeys>> = const { RefCell::new(None) };
    static RAIL_KEYS_REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn clear_rail_keys_on_rest() {
    let dropped = RAIL_KEYS
        .try_with(|slot| slot.try_borrow_mut().ok().and_then(|mut s| s.take()))
        .ok()
        .flatten();
    drop(dropped);
}

fn build_rail_keys(root_key: &str) -> (Rc<str>, Rc<str>, Rc<str>) {
    (
        with_prefixed_key(root_key, "-overview-track", |k| Rc::from(k)),
        with_prefixed_key(root_key, "-overview", |k| Rc::from(k)),
        with_prefixed_key(root_key, "/scroll-scroll-area/scroll", |k| Rc::from(k)),
    )
}

fn rail_keys(root_key: &str) -> (Rc<str>, Rc<str>, Rc<str>) {
    if root_key.len() > MAX_CACHED_ROOT_KEY_BYTES {
        return build_rail_keys(root_key);
    }
    let cached = RAIL_KEYS.try_with(|slot| {
        let mut slot = slot.try_borrow_mut().ok()?;
        if let Some(entry) = slot.as_ref()
            && &*entry.root == root_key
        {
            return Some((
                (
                    Rc::clone(&entry.track),
                    Rc::clone(&entry.overview),
                    Rc::clone(&entry.scroll_target),
                ),
                false,
            ));
        }
        let (track, overview, scroll_target) = build_rail_keys(root_key);
        *slot = Some(RailKeys {
            root: Rc::from(root_key),
            track: Rc::clone(&track),
            overview: Rc::clone(&overview),
            scroll_target: Rc::clone(&scroll_target),
        });
        Some(((track, overview, scroll_target), true))
    });
    let Some((keys, stored)) = cached.ok().flatten() else {
        return build_rail_keys(root_key);
    };
    if stored {
        RAIL_KEYS_REST_REGISTERED
            .try_with(|registered| {
                if !registered.replace(true) {
                    rune::register_thread_rest_hook(clear_rail_keys_on_rest);
                }
            })
            .ok();
    }
    keys
}

const TIP_PRIMARY: TextStyle = TextStyle::new(11.0, 530.0)
    .lh(16.0)
    .tracking(0.02)
    .features("'tnum' 1, 'lnum' 1");
const TIP_MUTED: TextStyle = TextStyle::new(11.0, 440.0)
    .lh(16.0)
    .tracking(0.02)
    .features("'tnum' 1, 'lnum' 1");

type GetDiffMut<S> = Rc<dyn Fn(&mut S) -> &mut DiffDocState>;

trait RailOps {
    fn ensure_index(&self, doc: &DiffDocState);
    fn wire_track(&self, track: El, drag_target: Rc<str>) -> El;
}

const _: Option<&dyn RailOps> = None;

fn wire_track_for<S: 'static>(track: El, get_mut: &GetDiffMut<S>, drag_target: Rc<str>) -> El {
    let (gm_layout, gm_hover, gm_move, gm_drag) = (
        get_mut.clone(),
        get_mut.clone(),
        get_mut.clone(),
        get_mut.clone(),
    );
    track
        .on_layout_tx(move |s: &mut S, r: [f32; 4], tx: &mut Tx| {
            on_rail_layout((gm_layout)(s), r[3], tx);
        })
        .on_hover_change(move |s: &mut S, inside: bool, tx: &mut Tx| {
            if inside {
                tx.live_only();
            } else {
                apply_rail_event((gm_hover)(s), RailEvent::PointerLeave, tx);
            }
        })
        .on_pointer_move_local(move |s: &mut S, ev: PointerEvent, tx: &mut Tx| {
            on_rail_pointer_move((gm_move)(s), ev, tx);
        })
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            handle_rail_drag((gm_drag)(s), &drag_target, d, tx);
        })
}

#[cfg(not(target_arch = "wasm32"))]
struct RailHooks<'a, S: 'static> {
    s: &'a S,
    get_mut: &'a GetDiffMut<S>,
    notes: Option<&'a dyn LineNotes<S>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<S: 'static> RailOps for RailHooks<'_, S> {
    fn ensure_index(&self, doc: &DiffDocState) { doc.overview.ensure_index(self.s, doc, self.notes); }
    fn wire_track(&self, track: El, drag_target: Rc<str>) -> El { wire_track_for(track, self.get_mut, drag_target) }
}

#[cfg(target_arch = "wasm32")]
struct ErasedRailHooks<'a, 'b, 'c, S: 'static> {
    get_mut: &'a GetDiffMut<S>,
    saved_comments_version: Cell<Option<SavedCommentsVersion<'b>>>,
    commented_lines: Cell<Option<CommentedLines<'c>>>,
}

#[cfg(target_arch = "wasm32")]
impl<S: 'static> RailOps for ErasedRailHooks<'_, '_, '_, S> {
    fn ensure_index(&self, doc: &DiffDocState) {
        doc.overview.ensure_index_inner(doc, self.saved_comments_version.take(), self.commented_lines.take());
    }
    fn wire_track(&self, track: El, drag_target: Rc<str>) -> El { wire_track_for(track, self.get_mut, drag_target) }
}

#[inline(never)]
fn on_rail_layout(doc: &DiffDocState, h: f32, tx: &mut Tx) {
    if !doc.overview.on_rail_height(h, &doc.state) {
        tx.live_only();
    }
}

#[inline(never)]
fn on_rail_pointer_move(doc: &mut DiffDocState, ev: PointerEvent, tx: &mut Tx) {
    let frac = norm_frac(ev.y, ev.h);
    let marker_h = painted_marker_height(doc.overview.viewport.rail_h.get(), ev.h);
    let row = if marker_h > 0.0 {
        doc.overview.resolve_click_row(doc, norm_frac(ev.y, marker_h), frac)
    } else {
        resolve_scrub_row(ops::row_count(&doc.state), frac)
    };
    apply_rail_event(doc, RailEvent::PointerMove { frac, row }, tx);
}

/// Builds the overview navigator rail and optional floating hover/scrub preview tooltip for
/// `doc`. Returns `None` when the diff is empty, tiny, non-overflowing, narrow, or has zero
/// change/comment/find signals.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::type_complexity)]
#[inline]
pub(crate) fn build_rail<S: 'static>(
    s: &S,
    p: &Pal,
    root_key: &str,
    sticky_cap: bool,
    get: &Rc<dyn Fn(&S) -> &DiffDocState>,
    get_mut: &Rc<dyn Fn(&mut S) -> &mut DiffDocState>,
    notes: Option<&dyn LineNotes<S>>,
) -> Option<(El, Option<El>)> {
    let hooks = RailHooks { s, get_mut, notes };
    build_rail_inner((get)(s), p, root_key, sticky_cap, &hooks)
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn build_rail_erased<S: 'static>(
    doc: &DiffDocState,
    p: &Pal,
    root_key: &str,
    sticky_cap: bool,
    get_mut: &GetDiffMut<S>,
    saved_comments_version: Option<SavedCommentsVersion<'_>>,
    commented_lines: Option<CommentedLines<'_>>,
) -> Option<(El, Option<El>)> {
    let hooks = ErasedRailHooks {
        get_mut,
        saved_comments_version: Cell::new(saved_comments_version),
        commented_lines: Cell::new(commented_lines),
    };
    build_rail_inner(doc, p, root_key, sticky_cap, &hooks)
}

#[inline(never)]
fn build_rail_inner(
    doc: &DiffDocState,
    p: &Pal,
    root_key: &str,
    sticky_cap: bool,
    rail_ops: &dyn RailOps,
) -> Option<(El, Option<El>)> {
    let total = ops::row_count(&doc.state);
    if total < MIN_OVERVIEW_ROWS { return None; }
    let view_w = doc.overview.view_w.get();
    if view_w > 0.0 && view_w < MIN_VIEW_W { return None; }
    let vis = ops::visible_rows(&doc.state);
    if !vis.is_empty() && vis.start == 0 && vis.end >= total { return None; }

    rail_ops.ensure_index(doc);
    let (key, has_signals) = doc
        .overview
        .with_cache(|idx| idx.map(|c| (c.key, !c.is_empty_signals())))?;
    if !has_signals {
        return None;
    }

    let (rail_key, overview_key, scroll_target) = rail_keys(root_key);
    if doc.overview.viewport.rail_h.get() <= 0.0
        && let Some(h) = rune::memo::layout_with(&rail_key, |r| r[3])
        && h.is_finite()
        && h > 0.0
    {
        doc.overview.viewport.rail_h.set(h);
    }
    let mode = doc.overview.mode;
    let scrubbing = matches!(mode, RailMode::Scrubbing { .. });
    if !scrubbing || ops::viewport_thumb_h(&doc.overview.viewport) <= 0.0 {
        doc.overview.sync_viewport_fallback(&doc.state, true);
    }
    let rail_h = doc.overview.viewport.rail_h.get();
    let rail_h_bucket = if rail_h.is_finite() && rail_h > 1.0 {
        (rail_h / RAIL_H_BUCKET).floor() as i32
    } else {
        -1
    };

    let markers = with_prefixed_key(root_key, "-overview-markers", |k| {
        memo(
            k,
            (p.theme, p.generation, key, rail_h_bucket, scrubbing),
            || {
                doc.overview.with_cache(|idx| match idx {
                    Some(c) => build_markers(p, c, marker_layout_height(rail_h), scrubbing),
                    None => el(),
                })
            },
        )
    });

    let (fill_a, border_a) = match (p.dark, scrubbing) {
        (true, true) => (0.14, 0.34),
        (true, false) => (0.09, 0.20),
        (false, true) => (0.11, 0.28),
        (false, false) => (0.07, 0.16),
    };
    let thumb = el()
        .key("thumb")
        .absolute(0.0, 0.0)
        .live_rect(&doc.overview.viewport.thumb_rect)
        .radius(2.0)
        .fill(p.text.alpha(fill_a))
        .border(0.5, p.text.alpha(border_a));

    let crosshair = match mode {
        RailMode::Hovering { frac, .. } | RailMode::Scrubbing { frac, .. } if rail_h > 1.0 => {
            let y = (frac.clamp(0.0, 1.0) * (rail_h - 1.0)).round();
            Some(
                el().key("crosshair")
                    .pin(Some(1.0), Some(y), Some(1.0), None)
                    .h(1.0)
                    .fill(p.text.alpha(if scrubbing { 0.55 } else { 0.35 })),
            )
        }
        _ => None,
    };

    let files = ops::files(&doc.state);
    let focus_file = ops::only(&doc.state).and_then(|i| files.get(i)).or_else(|| files.first().filter(|_| files.len() == 1));
    let base_label = ops::diff_label();
    let track = col()
        .key(rail_key)
        .w(RAIL_W)
        .grow(1.0)
        .min_h(0.0)
        .clip_soft(0.0)
        .fill(p.code_bg)
        .border_sides([0.0, 0.0, 0.0, 0.5], p.border_muted)
        .role("navigation");
    let track = match focus_file.map(ops::file_path).filter(|path| !path.is_empty()) {
        Some(path) => track.label(format!("{base_label}: {path}")),
        None => track.label_static(base_label),
    }
    .wheel_scrolls(&*scroll_target);
    let track = rail_ops
        .wire_track(track, scroll_target)
        .child(markers)
        .child(thumb)
        .children(crosshair);

    let cap = sticky_cap.then(|| {
        el().key("header-cap")
            .w(RAIL_W)
            .h(HEADER_H)
            .fill(p.bg_base)
            .border_sides([0.0, 0.0, 1.0, 0.5], p.border)
            .border_layout()
    });
    let rail = col()
        .key(overview_key)
        .w(RAIL_W)
        .h_full()
        .children(cap)
        .child(track);

    let tooltip = build_tooltip(
        p,
        doc,
        mode,
        rail_h,
        if sticky_cap { HEADER_H } else { 0.0 },
    );
    Some((rail, tooltip))
}

fn norm_frac(y: f32, h: f32) -> f32 {
    if y.is_finite() && h.is_finite() && h > 0.0 {
        (y / h).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Bucketed layout height shared by marker painting and pointer hit-testing so resizing within a
/// [`RAIL_H_BUCKET`] keeps painted bands/ticks and click targets aligned (while the viewport thumb
/// and scrubbing still use exact `rail_h`).
#[inline]
fn marker_layout_height(rail_h: f32) -> f32 {
    if rail_h.is_finite() && rail_h > 1.0 {
        ((rail_h / RAIL_H_BUCKET).floor() * RAIL_H_BUCKET).max(RAIL_H_BUCKET)
    } else {
        0.0
    }
}

/// Bucketed marker height for pointer hit-testing derived from the last recorded layout height
/// `known_h` (matching the currently painted markers even when `on_layout_tx` suppresses a
/// `<= 0.5 pt` bucket-crossing resize), falling back to `live_h` only when `known_h <= 0.0`.
#[inline]
fn painted_marker_height(known_h: f32, live_h: f32) -> f32 {
    marker_layout_height(if known_h > 0.0 { known_h } else { live_h })
}

#[inline]
fn fmt_marker_key<'a>(prefix: &str, mut n: usize, buf: &'a mut [u8; 24]) -> &'a str {
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let pb = prefix.as_bytes();
    let Some(start) = i.checked_sub(pb.len()) else {
        return "";
    };
    buf[start..i].copy_from_slice(pb);
    std::str::from_utf8(&buf[start..]).unwrap_or("")
}

fn build_markers(p: &Pal, idx: &OverviewIndex, rail_h: f32, active: bool) -> El {
    let mut layer = el().key("markers").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    if rail_h <= 1.0 {
        return layer;
    }
    let rect = |prefix: &str, n: usize, x, y, w, h, r, fill| {
        let mut buf = [0u8; 24];
        el().key(fmt_marker_key(prefix, n, &mut buf)).absolute(x, y).size(w, h).radius(r).fill(fill)
    };
    let band_alpha = if active { 0.94 } else { 0.78 };
    let (add_c, del_c) = (p.diff.add_bar.alpha(band_alpha), p.diff.del_bar.alpha(band_alpha));
    let b_scale = rail_h / BUCKETS as f32;

    for (i, band) in idx.bands.iter().enumerate() {
        let top = (f32::from(band.start_bucket) * b_scale).floor();
        let raw_h = f32::from(band.end_bucket.saturating_sub(band.start_bucket)) * b_scale;
        let h = raw_h.max(MIN_BAND_H).ceil().min((rail_h - top).max(0.0));
        if h <= 0.0 {
            continue;
        }
        match band.kind {
            BandKind::Added => layer = layer.child(rect("b", i, 4.0, top, 6.0, h, 1.0, add_c)),
            BandKind::Removed => layer = layer.child(rect("b", i, 4.0, top, 6.0, h, 1.0, del_c)),
            BandKind::Mixed => {
                // Split side-by-side (3pt removed | 3pt added) so mixed hunks stay crisp in both themes.
                layer = layer
                    .child(rect("bd", i, 4.0, top, 3.0, h, 0.5, del_c))
                    .child(rect("ba", i, 7.0, top, 3.0, h, 0.5, add_c));
            }
        }
    }

    let t_scale = (rail_h - 2.0).max(0.0) / (MAX_TICKS.saturating_sub(1).max(1)) as f32;
    let tick_y = |bucket: u8, h: f32| (f32::from(bucket) * t_scale).round().clamp(0.0, (rail_h - h).max(0.0));
    for (i, tick) in idx.comments.iter().enumerate() {
        layer = layer.child(rect("c", i, 2.0, tick_y(tick.bucket, 2.0), 10.0, 2.0, 1.0, p.interactive));
    }
    for (i, tick) in idx.finds.iter().enumerate() {
        let (h, color) = if tick.active { (3.0, p.warning) } else { (2.0, p.warning.alpha(0.82)) };
        layer = layer.child(rect("f", i, 1.0, tick_y(tick.bucket, h), 12.0, h, 0.5, color));
    }
    layer
}

fn build_tooltip(
    p: &Pal,
    doc: &DiffDocState,
    mode: RailMode,
    rail_h: f32,
    top_offset: f32,
) -> Option<El> {
    if rail_h <= 1.0 {
        return None;
    }
    let (frac, marker_frac, row_idx) = match mode {
        RailMode::Hovering { frac, row } => {
            (frac, norm_frac(frac * rail_h, marker_layout_height(rail_h)), row)
        }
        RailMode::Scrubbing { frac, last_row } => (frac, frac, last_row),
        RailMode::Idle => return None,
    };
    let meta = ops::row_meta(&doc.state, row_idx)?;
    let files = ops::files(&doc.state);
    let file = files.get(meta.file)?;
    let multi_file = ops::only(&doc.state).is_none() && files.len() > 1;
    let (_, file_name) = ops::path_split(ops::file_path(file));
    let line_no = meta.new_line.or(meta.old_line);

    let (adds, dels, has_comment, has_find) = doc.overview.with_cache(|idx| match idx {
        Some(c) => {
            let b = frac_to_bucket(marker_frac);
            let tb = frac_to_tick_bucket(marker_frac);
            let band = nearest_band(&c.bands, b);
            (
                band.map_or(0, |x| x.adds),
                band.map_or(0, |x| x.dels),
                nearest_tick(&c.comments, tb).is_some(),
                nearest_tick(&c.finds, tb).is_some(),
            )
        }
        None => (0, 0, false, false),
    });

    let name_max_w = (doc.overview.view_w.get() * 0.55).clamp(110.0, 180.0);
    let file_el = || {
        text(file_name)
            .font(TIP_PRIMARY)
            .color(p.text)
            .max_w(name_max_w)
            .shrink()
            .min_w(0.0)
            .truncate_fade()
    };
    let count_el = |node: El, color| node.dir(rune::Direction::Ltr).font(TIP_MUTED).color(color);
    let mut content = row().gap(6.0).center_y().min_w(0.0);
    if let Some(dot) = has_comment.then_some(p.interactive).or_else(|| has_find.then_some(p.warning)) {
        content = content.child(el().size(5.0, 5.0).radius(2.5).fill(dot));
    }
    if multi_file {
        content = content.child(file_el());
    }
    if let Some(n) = line_no {
        let (ty, color) = if multi_file { (TIP_MUTED, p.muted) } else { (TIP_PRIMARY, p.text) };
        content = content.child(rune::el::text_fmt(format_args!("L{n}")).font(ty).color(color));
    } else if !multi_file {
        content = content.child(file_el());
    }
    if adds > 0 {
        content = content.child(count_el(rune::el::text_fmt(format_args!("+{adds}")), p.diff.add_text));
    }
    if dels > 0 {
        content = content.child(count_el(rune::el::text_fmt(format_args!("-{dels}")), p.diff.del_text));
    }

    let tip_y =
        top_offset + (frac.clamp(0.0, 1.0) * rail_h - 12.0).clamp(4.0, (rail_h - 28.0).max(4.0));
    let tip_max_w = (doc.overview.view_w.get() - RAIL_W - 14.0).clamp(160.0, 280.0);
    Some(
        row()
            .key("overview-tooltip")
            .pin(None, Some(tip_y), Some(RAIL_W + 6.0), None)
            .max_w(tip_max_w)
            .px(7.0)
            .py(4.0)
            .radius(6.0)
            .fill(p.layer1)
            .elevate(p.floating)
            .child(content),
    )
}

/// Scrolls the diff viewport directly to normalized position `scroll_frac` (`0.0..=1.0`) via
/// `Tx::scroll_to_y`, avoiding `reveal_at_top`'s jump-to-bottom-first round-trip on long diffs.
fn scrub_to_frac(
    doc: &mut DiffDocState,
    scroll_target: &str,
    scroll_frac: f32,
    rail_h: f32,
    tx: &mut Tx,
) {
    let frac = if scroll_frac.is_finite() {
        scroll_frac.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if let Some((cur_y, max_y, view_y)) = doc.overview.viewport.last_scroll() {
        if max_y <= 0.5 {
            return;
        }
        let at_top = frac <= 1e-6;
        let at_bottom = frac >= 1.0 - 1e-6;
        let target_y = if at_top {
            0.0
        } else if at_bottom {
            max_y
        } else {
            (frac * max_y).clamp(0.0, max_y)
        };
        if (at_top && cur_y <= 0.0)
            || (at_bottom && cur_y >= max_y)
            || (!at_top && !at_bottom && (cur_y - target_y).abs() < 0.25)
        {
            return;
        }
        if at_bottom {
            // Land at the true bottom even when newly mounted wrapped tail rows expand `max_y`,
            // while also queueing an ordered `scroll_offsets` clamp so a same-frame drag to the
            // end supersedes any earlier `scroll_to_y` in this transaction.
            tx.scroll_to_bottom_instant(scroll_target.to_owned());
            tx.scroll_to_y(scroll_target.to_owned(), f32::MAX);
        } else {
            tx.scroll_to_y(scroll_target.to_owned(), target_y);
        }
        doc.overview
            .viewport
            .preview_scroll(target_y, max_y, view_y, rail_h);
        return;
    }
    let row = resolve_scrub_row(ops::row_count(&doc.state), frac);
    jump_to_row_impl(doc, row, tx);
}

/// Handles pointer down, drag move, and release on the overview navigator track.
///
/// Grabbing inside the live viewport thumb preserves the interior grab offset and maps
/// `0..=(rail_h - thumb_h)` monotonically across `0..=max_y` with zero initial jump.
/// Pressing the track outside the thumb snaps to a nearby narrow marker or centers the thumb
/// on the pointer, then drags smoothly from there.
fn handle_rail_drag(doc: &mut DiffDocState, scroll_target: &str, d: &Drag, tx: &mut Tx) {
    if d.phase == Phase::Up {
        doc.overview.scrub = None;
        apply_rail_event(doc, RailEvent::DragEnd { cancelled: d.cancelled() }, tx);
        return;
    }
    let known_h = doc.overview.viewport.rail_h.get();
    let fallback_h = if d.h.is_finite() && d.h > 1.0 {
        d.h
    } else if known_h.is_finite() && known_h > 1.0 {
        known_h
    } else {
        0.0
    };
    let rail_h = match d.phase {
        Phase::Down => fallback_h,
        Phase::Move => match doc.overview.scrub {
            Some(s) if known_h.is_finite() && known_h > 1.0 && (known_h - s.rail_h).abs() >= 0.5 => {
                known_h
            }
            Some(s) => s.rail_h,
            None => fallback_h,
        },
        Phase::Up => 0.0,
    };
    if rail_h <= 1.0 || !d.y.is_finite() {
        tx.live_only();
        return;
    }

    match d.phase {
        Phase::Down => {
            let (thumb_top, thumb_h, overflows) = doc.overview.current_thumb(&doc.state, rail_h);
            if !overflows {
                doc.overview.scrub = None;
                tx.live_only();
                return;
            }
            if (rail_h - known_h).abs() >= 0.5 {
                doc.overview.viewport.rail_h.set(rail_h);
            }
            let travel = (rail_h - thumb_h).max(0.0);
            let y = d.y.clamp(0.0, rail_h);
            if y >= thumb_top && y <= thumb_top + thumb_h {
                let grab = (y - thumb_top).clamp(0.0, thumb_h);
                let scroll_frac = if travel > 0.5 {
                    (thumb_top / travel).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let row = resolve_scrub_row(ops::row_count(&doc.state), scroll_frac);
                doc.overview.scrub = Some(ScrubDrag {
                    grab,
                    rail_h,
                    hold_y: Some(d.y),
                });
                doc.overview.mode = RailMode::Scrubbing {
                    frac: scroll_frac,
                    last_row: row,
                };
                return;
            }

            let grab = thumb_h * 0.5;
            let marker_h = painted_marker_height(known_h, rail_h);
            if marker_h > 0.0
                && let Some(anchor_row) =
                    doc.overview.resolve_marker_row(doc, norm_frac(y, marker_h))
            {
                let total = ops::row_count(&doc.state);
                let row_frac = if total > 1 {
                    (anchor_row as f32 / (total - 1) as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                doc.overview.scrub = Some(ScrubDrag {
                    grab,
                    rail_h,
                    hold_y: None,
                });
                apply_rail_event(
                    doc,
                    RailEvent::Press {
                        frac: row_frac,
                        row: anchor_row,
                    },
                    tx,
                );
                return;
            }

            let desired_top = (y - grab).clamp(0.0, travel);
            let scroll_frac = if travel > 0.5 {
                (desired_top / travel).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let row = resolve_scrub_row(ops::row_count(&doc.state), scroll_frac);
            doc.overview.scrub = Some(ScrubDrag {
                grab,
                rail_h,
                hold_y: None,
            });
            doc.overview.mode = RailMode::Scrubbing {
                frac: scroll_frac,
                last_row: row,
            };
            scrub_to_frac(doc, scroll_target, scroll_frac, rail_h, tx);
        }
        Phase::Move => {
            if let Some(s) = doc.overview.scrub
                && let Some(hold_y) = s.hold_y
                && (d.y - hold_y).abs() < 1e-4
            {
                tx.live_only();
                return;
            }
            let (_, thumb_h, overflows) = doc.overview.current_thumb(&doc.state, rail_h);
            if !overflows {
                tx.live_only();
                return;
            }
            let travel = (rail_h - thumb_h).max(0.0);
            if travel <= 0.5 {
                tx.live_only();
                return;
            }
            let grab = doc
                .overview
                .scrub
                .map_or(thumb_h * 0.5, |s| s.grab)
                .clamp(0.0, thumb_h);
            let desired_top = (d.y - grab).clamp(0.0, travel);
            let scroll_frac = (desired_top / travel).clamp(0.0, 1.0);
            let row = resolve_scrub_row(ops::row_count(&doc.state), scroll_frac);
            doc.overview.scrub = Some(ScrubDrag {
                grab,
                rail_h,
                hold_y: None,
            });
            scrub_to_frac(doc, scroll_target, scroll_frac, rail_h, tx);
            let effects = step_rail_impl(
                &mut doc.overview.mode,
                RailEvent::DragMove {
                    frac: scroll_frac,
                    row,
                },
            );
            if !effects.redraw {
                tx.live_only();
            }
        }
        Phase::Up => {}
    }
}
