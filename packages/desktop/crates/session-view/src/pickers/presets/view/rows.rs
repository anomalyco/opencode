//! Rendering and memoization of individual preset options.

use std::any::TypeId;
use std::hash::{Hash, Hasher};
use std::ops::Range;

use opencode_kit::model::effort_label;
use rune::{Color, El, Span, TextStyle, Tx, col, el, icon, rich, row, text};
use rune_theme_opencode::icons as ic;
use rustc_hash::FxHasher;

use super::{ROW_TEXT, SMALL, keys_label, maker_icon, mod_label, promo_pill, speed_mark};
use crate::palette::Pal;
use crate::pickers::PickerHost;
use crate::pickers::presets::actions::{choose_row, toggle_favorite_row};
use crate::pickers::presets::reorder::{self, Placement, ROW_H};
use crate::pickers::presets::state::{PresetView, Row, RowKind};
use crate::pickers::presets::{Offer, STAR, STAR_FILLED, Speed, bolts_of};

const KEY_SLOT: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0).features("\"tnum\"");

#[allow(clippy::too_many_arguments)]
pub(super) fn memo_preset_row<S: PickerHost>(
    p: &Pal,
    pk: &crate::pickers::Pickers,
    r: &Row<'_>,
    number: Option<usize>,
    host: Option<&str>,
    usage: Option<(&str, bool, f64)>,
    view: PresetView,
    single: bool,
    is_active: bool,
    is_cur: bool,
    query: &str,
    show_effort: bool,
    drag: Option<(usize, Placement)>,
    offered: &[Speed],
    offer: Option<&Offer>,
) -> El {
    let mark = name_match_range(&r.model.name, query);
    let kind_tag = match r.kind {
        RowKind::Preset(i) => (1u8, i),
        RowKind::Model => (0u8, 0),
    };
    let mut h = FxHasher::default();
    (TypeId::of::<S>(), p.theme, p.generation, p.dark, p.forced, p.readable).hash(&mut h);
    (opencode_i18n::locale().id(), opencode_i18n::direction() as u8).hash(&mut h);
    (r.id.as_str(), kind_tag, r.model.key.as_ref(), r.model.name.as_ref(), pk.catalog.models.family(&r.model.key)).hash(&mut h);
    (&r.preset, number, host, view as u8, single, is_active, is_cur, show_effort).hash(&mut h);
    usage.map(|(label, critical, percent)| (label, critical, percent.to_bits())).hash(&mut h);
    drag.map(|(index, placement)| {
        (index, std::mem::discriminant(&placement), placement.offset().to_bits(), crate::style::hover_none())
    }).hash(&mut h);
    (
        mark.as_ref().map(|m| (m.start, m.end)),
        offer.map(|o| (o.free, o.off.to_bits(), o.until.as_deref())),
        offered.len(),
    )
        .hash(&mut h);
    r.preset.speed.as_deref().map(|sp| bolts_of(sp, offered)).hash(&mut h);
    for sp in offered {
        (sp.id.as_str(), sp.faster, sp.factor.map(f64::to_bits)).hash(&mut h);
    }
    // `rune::memo` assigns its ID as the root element's key, preserving `model-presets-row-*` lookups.
    rune::memo(format!("model-presets-row-{}", r.id), h.finish(), || {
        preset_row::<S>(p, pk, r, number, host, usage, view, single, is_active, is_cur, mark, show_effort, drag, offered, offer)
    })
}

#[allow(clippy::too_many_arguments)]
fn preset_row<S: PickerHost>(
    p: &Pal,
    pk: &crate::pickers::Pickers,
    r: &Row<'_>,
    number: Option<usize>,
    host: Option<&str>,
    usage: Option<(&str, bool, f64)>,
    view: PresetView,
    single: bool,
    is_active: bool,
    is_cur: bool,
    mark: Option<Range<usize>>,
    show_effort: bool,
    drag: Option<(usize, Placement)>,
    offered: &[Speed],
    offer: Option<&Offer>,
) -> El {
    let is_preset = matches!(r.kind, RowKind::Preset(_));
    let key_str = number.map(|n| keys_label(&[mod_label(), &n.to_string()])).unwrap_or_default();
    let shortcut = text(key_str).font(KEY_SLOT).color(p.faint);
    let key_slot = row().key("preset-key").size(26.0, ROW_H).center();
    let key_slot = if drag.is_some() {
        // Reveal the queue's six-dot grip on hover, in the shortcut's existing space.
        let dot = || el().size(2.0, 2.0).radius(1.0).fill(p.icon_muted);
        let column = || col().gap(2.25).child(dot()).child(dot()).child(dot());
        let grip = row().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center().gap(2.0)
            .child(column()).child(column());
        if crate::style::hover_none() || matches!(drag, Some((_, Placement::Lifted(_)))) {
            key_slot.child(grip)
        } else {
            key_slot.child(shortcut.group_opacity(1.0, 0.0)).child(grip.group_opacity(0.0, 1.0))
        }
    } else {
        key_slot.child(shortcut)
    };

    let name_el = matched_name(p, &r.model.name, mark);
    // Beside who serves it, the name keeps its own width and the host takes the room left, so the
    // host shortens first (`preset-menu.css`: the name's `flex-grow: 0`, the host's `flex: 1 1 0`).
    // Not `.grow(0.0)`: Rune's grow is `flex: g 1 0`, whose zero basis left the name no width.
    let mut name_group = row().key("preset-name").gap(6.0).center_y().min_w(0.0).shrink().child(name_el);
    if host.is_none() {
        name_group = name_group.grow(1.0);
    }
    if show_effort {
        let eff = match r.preset.variant.as_deref() {
            Some(v) => effort_label(v),
            None => opencode_i18n::t!("common.default").to_owned(),
        };
        name_group = name_group.child(text(eff).font(ROW_TEXT).color(p.faint));
    }
    if let Some(sp) = r.preset.speed.as_deref() {
        name_group = name_group.child(speed_mark(p, sp, offered));
    }
    if let Some(offer) = offer {
        name_group = name_group.child(promo_pill(p, offer));
    }

    let host_el = host.map(|h| {
        row()
            .key("preset-host")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .justify_end()
            .center_y()
            .child(text(h.to_owned()).font(SMALL).color(p.faint).truncate_fade().shrink().min_w(0.0))
    });

    let fav_label = if is_preset {
        opencode_i18n::t!("model.presets.unfavorite")
    } else {
        opencode_i18n::t!("model.presets.favorite")
    };
    let star_visible = is_active || single || (view == PresetView::All && is_preset);
    let star_id = r.id.clone();
    let star_glyph = if is_preset { &STAR_FILLED } else { &STAR };
    let star_color = if is_preset { p.icon_muted } else { p.icon_faint };
    let mut star_btn = el()
        .key("preset-star")
        .role("button")
        .label_static(fav_label)
        .help(fav_label)
        .help_above()
        .checked(is_preset)
        .tab_index(-1)
        .preserve_focus_on_press(true)
        .size(20.0, 20.0)
        .mr(-4.0)
        .radius(4.0)
        .center()
        .hover(p.hover)
        .child(icon(star_glyph, 14.0).color(star_color))
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            toggle_favorite_row(s, &star_id, tx);
        });
    if !star_visible {
        star_btn = star_btn.group_opacity(0.0, 1.0);
    }

    let check_slot = row()
        .key("preset-check")
        .w(14.0)
        .center()
        .children(is_cur.then(|| icon(&ic::CHECK, 16.0).color(p.icon)));

    let row_id = r.id.clone();
    let mut line = row()
        .w_full()
        .h(ROW_H)
        .pl(8.0)
        .pr(10.0)
        .gap(10.0)
        .center_y()
        .radius(5.0)
        .fill(if is_active { p.pressed } else { Color::TRANSPARENT })
        .child(key_slot)
        .child(maker_icon(p, pk, r.model))
        .child(name_group)
        .children(host_el)
        .children(usage.map(|value| crate::pickers::dialog::usage_meter::<S>(p, &r.model.name, value, true)))
        .child(star_btn)
        .child(check_slot);
    if !is_active && !matches!(drag, Some((_, Placement::Lifted(_)))) {
        line = if drag.is_some() { line.group_fill(p.hover) } else { line.hover(p.hover) };
    }
    if let Some((index, placement)) = drag {
        // Only the grip captures a drag. The rest of the row still pans on touch and clicks
        // normally. Keep its hit area in the stationary slot so local travel includes scrolling.
        let handle = el()
            .key(format!("preset-grip-{index}"))
            .size(38.0, ROW_H)
            .preserve_focus_on_press(true)
            .on_drag(move |s: &mut S, d, tx| reorder::pointer(s, index, d, tx));
        let mut slot = row().w_full().h(ROW_H);
        if matches!(placement, Placement::Lifted(_)) {
            slot = slot.raise();
            // The normal pressed fill is translucent; keep passing labels behind the row.
            line = line.fill(p.layer3).box_shadow(Pal::ring_in(p.border));
        }
        line = slot
            .child(line.absolute(0.0, 0.0).offset(0.0, placement.offset()).offset_motion(rune::Anim::INSTANT))
            .child(handle);
    }
    line.role("option")
        .hover_group()
        .checked(is_cur)
        .preserve_focus_on_press(true)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            choose_row(s, &row_id, tx);
        })
}

/// First case-insensitive match of `query` in `name`, using a zero-alloc ASCII byte scan
/// (matching `dialog::search_match`) before falling back to Unicode lowercasing.
fn name_match_range(name: &str, query: &str) -> Option<Range<usize>> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    if name.is_ascii() && q.is_ascii() {
        let (hay, needle) = (name.as_bytes(), q.as_bytes());
        return hay
            .windows(needle.len())
            .position(|w| w.eq_ignore_ascii_case(needle))
            .map(|at| at..at + needle.len());
    }
    let lower_name = name.to_lowercase();
    let lower_q = q.to_lowercase();
    if lower_name.len() != name.len() {
        return None;
    }
    let at = lower_name.find(&lower_q)?;
    let end = at + lower_q.len();
    (end <= name.len() && name.is_char_boundary(at) && name.is_char_boundary(end)).then_some(at..end)
}

fn matched_name(p: &Pal, name: &str, mark: Option<Range<usize>>) -> El {
    if let Some(r) = mark {
        return rich(name.to_owned(), vec![Span::new(r.start, r.end).weight(530.0)])
            .font(ROW_TEXT)
            .color(p.text)
            .truncate_fade()
            .shrink()
            .min_w(0.0);
    }
    text(name.to_owned())
        .font(ROW_TEXT)
        .color(p.text)
        .truncate_fade()
        .shrink()
        .min_w(0.0)
}
