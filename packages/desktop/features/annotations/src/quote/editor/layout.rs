//! Where the editor stands: over its quote's text, else by its card, inside the timeline's band.

use super::super::QuoteHost;
use super::super::comment::{Anchor, Bounds};
use super::super::place::{self, Place, Placing};

/// `quote-comment.tsx` `GAP`, `WIDTH`.
const GAP: f32 = 8.0;
const WIDTH: f32 = 320.0;

pub(super) struct ViewMeasure {
    pub(super) vw: f32,
    pub(super) vh: f32,
    pub(super) origin: [f32; 2],
    pub(super) measured: Option<f32>,
    pub(super) chip: Option<[f32; 4]>,
    pub(super) scroll: Option<[f32; 4]>,
    pub(super) dock: Option<[f32; 4]>,
    pub(super) anchor_origin: Option<[f32; 4]>,
    pub(super) reduced_motion: bool,
    pub(super) hover_none: bool,
}

pub(super) struct EditorLayout {
    pub(super) width: f32,
    pub(super) band: [f32; 4],
    pub(super) available: f32,
    pub(super) place: Place,
    /// The card's top in `band` and its measured height.
    pub(super) card_top: f32,
    pub(super) card_h: f32,
    pub(super) measured: bool,
    pub(super) preview_lines: usize,
}

pub(super) fn resolve_editor_layout(host: &dyn QuoteHost, m: &ViewMeasure) -> EditorLayout {
    let q = host.quotes();
    let [ox, oy] = m.origin;
    let shell = |r: [f32; 4]| [r[0] - ox, r[1] - oy, r[2], r[3]];
    let width = WIDTH.min(m.vw - GAP * 2.0);
    if q.opening.get() == 0.0
        && let Some(h) = m.measured
    {
        q.opening.set(h);
    }
    let opening = q.opening.get();
    let height = m.measured.unwrap_or(0.0);
    let rect = m.chip.map(shell).unwrap_or([GAP, m.vh - GAP, 0.0, 0.0]);
    let header = if host.narrow() || !matches!(q.comment.anchor().map(|a| &a.bounds), Some(Bounds::Timeline(_))) { 0.0 } else { session_view::style::HEADER_H };
    let was = q.placing.get();
    let spot = q
        .comment
        .anchor()
        .and_then(|a| (opening > 0.0).then(|| source_position(a, m, &shell, width, opening, header, was)).flatten());
    // The bottom edge stays where it opened as the draft grows upward. By its text it's drawn in
    // the timeline's band, so it goes out under the header or the composer with the text.
    let (band, left, bottom, available, place) = match spot {
        Some(spot) => {
            // Drawn over the whole window (a terminal's), it stays inside it (`quote-comment.tsx:101-106`).
            let bottom = if spot.band[0] == 0.0 { (m.vh - GAP).min((GAP + opening).max(spot.top + opening)) } else { spot.top + opening };
            ([0.0, spot.band[0], m.vw, spot.band[1]], spot.left, bottom, (bottom - spot.band[0] - GAP).max(opening), spot.place)
        }
        None => {
            let above = rect[1] - opening - GAP;
            let desired = if above >= GAP { above } else { rect[1] + rect[3] + GAP };
            let bottom = (m.vh - GAP).min((GAP + opening).max(desired + opening));
            ([0.0, 0.0, m.vw, m.vh], rect[0], bottom, (bottom - GAP).max(0.0), Place::Card)
        }
    };
    let left = left.max(GAP).min(m.vw - width - GAP);
    let top = if band[1] == 0.0 { GAP.max(bottom - height) } else { bottom - height };
    let mut next = was;
    let event = place::Event::Placed { place, at: [left - band[0], top - band[1]], glide: !m.reduced_motion };
    for effect in place::step(&mut next, event) {
        place::AT.with(|at| match effect {
            place::Effect::Glide(to) => at.set(to),
            place::Effect::Land(to) => at.snap(to),
        });
    }
    q.placing.set(next);
    let preview_lines = if q.comment.anchor().is_some() { 2 } else { 4 };
    EditorLayout {
        width, band, available, place, card_top: top - band[1], card_h: height, measured: m.measured.is_some(), preview_lines,
    }
}

/// Where a popover wanting `wanted` tall stands `gap` from the card: away from the quoted text
/// while it fits there or has more room, else on the other side. Its offset from the card's top
/// and its height, never under `floor`. None once the card has scrolled out of the band.
pub(super) fn popover_spot(l: &EditorLayout, wanted: f32, floor: f32, gap: f32) -> Option<(f32, f32)> {
    let (top, bottom, band_h) = (l.card_top, l.card_top + l.card_h, l.band[3]);
    if bottom <= 0.0 || top >= band_h {
        return None;
    }
    let above = (top - GAP - gap).max(0.0);
    let below = (band_h - bottom - GAP - gap).max(0.0);
    let prefer_above = match l.place {
        Place::Below => false,
        Place::Above | Place::Card | Place::Pinned => true,
    };
    let (room, other) = if prefer_above { (above, below) } else { (below, above) };
    let keep = wanted <= room || room >= other;
    let h = wanted.min(if keep { room } else { other }.max(floor));
    Some((if prefer_above == keep { -(h + gap) } else { l.card_h + gap }, h))
}

/// Where the editor stands by its quote's text: its top and left for its opening height, and
/// the timeline's band under the header and over the composer, `[top, height]`, it's drawn in.
struct Spot {
    top: f32,
    left: f32,
    place: Place,
    band: [f32; 2],
}

/// `ComposerQuoteAnchor` and `quotePosition`: over a short or backward quote, else under it,
/// whichever fits in the timeline, centred on its visible lines. Where neither fits it keeps the
/// side it's on and scrolls with its text, out of the band when the text goes (Kit, t1564);
/// while the text's row isn't laid out it waits past the band's edge the text left by.
#[inline(never)]
fn source_position(
    a: &Anchor, m: &ViewMeasure, shell: &dyn Fn([f32; 4]) -> [f32; 4], width: f32, height: f32, header: f32, was: Placing,
) -> Option<Spot> {
    let view = shell(m.scroll?);
    let (b_top, b_bottom, b_left, b_right) = (view[1], view[1] + view[3], view[0], view[0] + view[2]);
    // The timeline runs on under the composer.
    let dock = m.dock.map(shell).map_or(b_bottom, |d| d[1]);
    let band = [b_top + header, (b_bottom.min(dock) - b_top - header).max(0.0)];
    let (high, low) = (band[0] + GAP, band[0] + band[1] - GAP - height);
    // A terminal's editor is drawn over the whole window, as official's (`fixed`, clamped to the
    // viewport): only its place is kept inside the pane.
    let element = matches!(a.bounds, Bounds::Element(_));
    let spot = |top: f32, left: f32, place: Place| Some(Spot { top, left, place, band: if element { [0.0, m.vh] } else { band } });
    if m.hover_none {
        return spot(low.max(high), (b_left + b_right - width) * 0.5, Place::Pinned);
    }
    let centred = |l: f32, r: f32| ((l + r - width) / 2.0).max(b_left + GAP).min((b_left + GAP).max(b_right - width - GAP));
    let preferred = if a.short || a.backward { Place::Above } else { Place::Below };
    let side = match was.place() {
        Some(side @ (Place::Above | Place::Below)) => side,
        _ => preferred,
    };
    let Some(origin) = m.anchor_origin.map(shell).filter(|_| !(element && a.rects.is_empty())) else {
        // A write or a resize moved its rows, or the terminal is hidden: at the composer
        // (`quote-machine.ts:258-281`, `quote-comment.tsx:96-101`).
        if element {
            return None;
        }
        let left = was.at().map_or_else(|| centred(b_left, b_right), |[x, _]| x);
        let gone_up = was.at().is_some_and(|[_, y]| y < band[1] / 2.0);
        return spot(if gone_up { band[0] - height * 2.0 - GAP } else { band[0] + band[1] + GAP }, left, side);
    };
    let rects: Vec<[f32; 4]> = a.rects.iter().map(|r| [origin[0] + r[0], origin[1] + r[1], r[2], r[3]]).collect();
    let (first, last) = (rects.first()?, rects.last()?);
    let (top, bottom) = (first[1], last[1] + last[3]);
    let visible: Vec<&[f32; 4]> = rects.iter().filter(|r| r[1] + r[3] > b_top.max(top) && r[1] < b_bottom.min(bottom)).collect();
    let shown: Vec<&[f32; 4]> = if visible.is_empty() { rects.iter().collect() } else { visible };
    let left = shown.iter().map(|r| r[0]).fold(f32::INFINITY, f32::min);
    let right = shown.iter().map(|r| r[0] + r[2]).fold(f32::NEG_INFINITY, f32::max);
    let y = |place: Place| if place == Place::Above { top - height - GAP } else { bottom + GAP };
    let other = if preferred == Place::Above { Place::Below } else { Place::Above };
    let fits = |place: Place| (high..=low).contains(&y(place));
    let Some(place) = [preferred, other].into_iter().find(|&p| fits(p)).or((!element).then_some(side)) else {
        // `quotePosition`: where neither side fits, at the pane's bottom edge.
        return spot(low, centred(left, right), Place::Pinned);
    };
    spot(y(place), centred(left, right), place)
}
