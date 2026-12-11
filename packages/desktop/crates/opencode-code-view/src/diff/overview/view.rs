//! Pure-Rune primitive rendering for the Review overview & hunk navigator rail:
//! merged added/removed/mixed bands, comment ticks, Find ticks, 180 Hz live viewport lens,
//! hover crosshair, and floating target preview tooltip (`0` GPU textures, `0` backdrop blur).

use std::rc::Rc;

use opencode_ui::palette::{Elevate as _, Pal};
use rune::{Drag, El, Phase, PointerEvent, TextStyle, Tx, col, el, memo, row, text};

use super::index::OverviewIndex;
use super::{
    BUCKETS, BandKind, MAX_TICKS, MIN_OVERVIEW_ROWS, MIN_VIEW_W, RAIL_W, RailEvent, RailMode,
    apply_rail_event, frac_to_bucket, frac_to_tick_bucket, nearest_band, nearest_tick,
    resolve_scrub_row,
};
use crate::HEADER_H;
use crate::diff::state::DiffDocState;
use crate::notes::LineNotes;

/// Minimum visual height of a hunk band marker.
const MIN_BAND_H: f32 = 2.0;

const TIP_PRIMARY: TextStyle = TextStyle::new(11.0, 530.0)
    .lh(16.0)
    .tracking(0.02)
    .features("'tnum' 1, 'lnum' 1");
const TIP_MUTED: TextStyle = TextStyle::new(11.0, 440.0)
    .lh(16.0)
    .tracking(0.02)
    .features("'tnum' 1, 'lnum' 1");

/// Builds the overview navigator rail and optional floating hover/scrub preview tooltip for
/// `doc`. Returns `None` when the diff is empty, tiny, non-overflowing, narrow, or has zero
/// change/comment/find signals.
#[allow(clippy::type_complexity)]
pub(crate) fn build_rail<S: 'static>(
    s: &S,
    p: &Pal,
    root_key: &str,
    sticky_cap: bool,
    get: &Rc<dyn Fn(&S) -> &DiffDocState>,
    get_mut: &Rc<dyn Fn(&mut S) -> &mut DiffDocState>,
    notes: Option<&dyn LineNotes<S>>,
) -> Option<(El, Option<El>)> {
    let doc = (get)(s);
    let total = doc.row_count();
    if total < MIN_OVERVIEW_ROWS {
        return None;
    }
    let view_w = doc.overview.view_w.get();
    if view_w > 0.0 && view_w < MIN_VIEW_W {
        return None;
    }
    let vis = doc.visible_rows();
    if !vis.is_empty() && vis.start == 0 && vis.end >= total {
        return None;
    }

    doc.overview.ensure_index(s, doc, notes);
    let (key, has_signals) = {
        let borrow = doc.overview.cache.borrow();
        let idx = borrow.as_ref()?;
        (idx.key, !idx.is_empty_signals())
    };
    if !has_signals {
        return None;
    }

    let rail_key = [root_key, "-overview-track"].concat();
    if doc.overview.viewport.rail_h.get() <= 0.0
        && let Some(h) = rune::memo::layout_with(&rail_key, |r| r[3])
        && h.is_finite()
        && h > 0.0
    {
        doc.overview.viewport.rail_h.set(h);
    }
    doc.overview.sync_viewport_fallback(&doc.state, true);
    let rail_h = doc.overview.viewport.rail_h.get();
    let mode = doc.overview.mode;
    let scrubbing = matches!(mode, RailMode::Scrubbing { .. });
    let rail_h_q = rail_h.round() as i32;

    let markers = memo(
        [root_key, "-overview-markers"].concat(),
        (p.theme, p.generation, key, rail_h_q, scrubbing),
        || {
            let borrow = doc.overview.cache.borrow();
            let Some(idx) = borrow.as_ref() else {
                return el();
            };
            build_markers(p, idx, rail_h, scrubbing)
        },
    );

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

    let (gm_layout, gm_hover, gm_move, gm_drag) = (
        get_mut.clone(),
        get_mut.clone(),
        get_mut.clone(),
        get_mut.clone(),
    );
    let scroll_target = [root_key, "/scroll-scroll-area/scroll"].concat();
    let track = col()
        .key(rail_key)
        .w(RAIL_W)
        .grow(1.0)
        .min_h(0.0)
        .fill(p.code_bg)
        .border_sides([0.0, 0.0, 0.0, 0.5], p.border_muted)
        .role("navigation")
        .label(opencode_i18n::t!("rune.diff.label").to_owned())
        .wheel_scrolls(scroll_target)
        .on_layout_tx(move |s: &mut S, r: [f32; 4], tx: &mut Tx| {
            let doc = (gm_layout)(s);
            if !doc.overview.on_rail_height(r[3], &doc.state) {
                tx.live_only();
            }
        })
        .on_hover_change(move |s: &mut S, inside: bool, tx: &mut Tx| {
            if !inside {
                apply_rail_event((gm_hover)(s), RailEvent::PointerLeave, tx);
            } else {
                tx.live_only();
            }
        })
        .on_pointer_move_local(move |s: &mut S, ev: PointerEvent, tx: &mut Tx| {
            let doc = (gm_move)(s);
            let frac = norm_frac(ev.y, ev.h);
            let row = doc.overview.resolve_click_row(doc, frac);
            apply_rail_event(doc, RailEvent::PointerMove { frac, row }, tx);
        })
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            let doc = (gm_drag)(s);
            let h = if d.h > 0.0 { d.h } else { doc.overview.viewport.rail_h.get() };
            let frac = norm_frac(d.y, h);
            let ev = match d.phase {
                Phase::Down => RailEvent::Press { frac, row: doc.overview.resolve_click_row(doc, frac) },
                Phase::Move => RailEvent::DragMove { frac, row: resolve_scrub_row(doc.row_count(), frac) },
                Phase::Up => RailEvent::DragEnd { cancelled: d.cancelled() },
            };
            apply_rail_event(doc, ev, tx);
        })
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
        .key([root_key, "-overview"].concat())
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
    if h > 0.0 { (y / h).clamp(0.0, 1.0) } else { 0.0 }
}

fn build_markers(p: &Pal, idx: &OverviewIndex, rail_h: f32, active: bool) -> El {
    let mut layer = el().key("markers").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    if rail_h <= 1.0 {
        return layer;
    }
    let rect = |key: String, x, y, w, h, r, fill| el().key(key).absolute(x, y).size(w, h).radius(r).fill(fill);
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
            BandKind::Added => layer = layer.child(rect(format!("b{i}"), 4.0, top, 6.0, h, 1.0, add_c)),
            BandKind::Removed => layer = layer.child(rect(format!("b{i}"), 4.0, top, 6.0, h, 1.0, del_c)),
            BandKind::Mixed => {
                // Split side-by-side (3pt removed | 3pt added) so mixed hunks stay crisp in both themes.
                layer = layer
                    .child(rect(format!("bd{i}"), 4.0, top, 3.0, h, 0.5, del_c))
                    .child(rect(format!("ba{i}"), 7.0, top, 3.0, h, 0.5, add_c));
            }
        }
    }

    let t_scale = (rail_h - 2.0).max(0.0) / (MAX_TICKS.saturating_sub(1).max(1)) as f32;
    let tick_y = |bucket: u8, h: f32| (f32::from(bucket) * t_scale).round().clamp(0.0, (rail_h - h).max(0.0));
    for (i, tick) in idx.comments.iter().enumerate() {
        layer = layer.child(rect(format!("c{i}"), 2.0, tick_y(tick.bucket, 2.0), 10.0, 2.0, 1.0, p.interactive));
    }
    for (i, tick) in idx.finds.iter().enumerate() {
        let (h, color) = if tick.active { (3.0, p.warning) } else { (2.0, p.warning.alpha(0.82)) };
        layer = layer.child(rect(format!("f{i}"), 1.0, tick_y(tick.bucket, h), 12.0, h, 0.5, color));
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
    let (frac, row_idx) = match mode {
        RailMode::Hovering { frac, row } => (frac, row),
        RailMode::Scrubbing { frac, last_row } => (frac, last_row),
        RailMode::Idle => return None,
    };
    if rail_h <= 1.0 {
        return None;
    }
    let meta = doc.row_meta(row_idx)?;
    let files = doc.files();
    let file = files.get(meta.file)?;
    let multi_file = doc.only().is_none() && files.len() > 1;
    let (_, file_name) = opencode_kit::path::split(file.path());
    let line_label = meta.new_line.or(meta.old_line).map(|n| format!("L{n}"));

    let (adds, dels, has_comment, has_find) = {
        let borrow = doc.overview.cache.borrow();
        if let Some(idx) = borrow.as_ref() {
            let b = frac_to_bucket(frac);
            let tb = frac_to_tick_bucket(frac);
            let band = nearest_band(&idx.bands, b);
            (
                band.map_or(0, |x| x.adds),
                band.map_or(0, |x| x.dels),
                nearest_tick(&idx.comments, tb).is_some(),
                nearest_tick(&idx.finds, tb).is_some(),
            )
        } else {
            (0, 0, false, false)
        }
    };

    let name_max_w = (doc.overview.view_w.get() * 0.55).clamp(110.0, 180.0);
    let file_el = || {
        text(file_name.to_owned())
            .font(TIP_PRIMARY)
            .color(p.text)
            .max_w(name_max_w)
            .shrink()
            .min_w(0.0)
            .truncate_fade()
    };
    let count_el = |s: String, color| text(s).dir(rune::Direction::Ltr).font(TIP_MUTED).color(color);
    let mut content = row().gap(6.0).center_y().min_w(0.0);
    if let Some(dot) = has_comment.then_some(p.interactive).or_else(|| has_find.then_some(p.warning)) {
        content = content.child(el().size(5.0, 5.0).radius(2.5).fill(dot));
    }
    if multi_file {
        content = content.child(file_el());
    }
    if let Some(lbl) = line_label {
        let (ty, color) = if multi_file { (TIP_MUTED, p.muted) } else { (TIP_PRIMARY, p.text) };
        content = content.child(text(lbl).font(ty).color(color));
    } else if !multi_file {
        content = content.child(file_el());
    }
    if adds > 0 {
        content = content.child(count_el(format!("+{adds}"), p.diff.add_text));
    }
    if dels > 0 {
        content = content.child(count_el(format!("-{dels}"), p.diff.del_text));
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
