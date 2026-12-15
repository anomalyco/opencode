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
use crate::pickers::presets::actions::{choose_row, toggle_favorite_row};
use crate::pickers::presets::reorder::{self, Placement, ROW_H};
use crate::pickers::presets::state::{PresetView, Row, RowKind};
use crate::pickers::presets::{Offer, STAR, STAR_FILLED, Speed, bolts_of};
use crate::pickers::{PickerHost, Pickers};

const KEY_SLOT: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0).features("\"tnum\"");

struct PresetRowData<'a> {
    r: &'a Row<'a>,
    number: Option<usize>,
    host: Option<&'a str>,
    view: PresetView,
    single: bool,
    is_active: bool,
    is_cur: bool,
    show_effort: bool,
    drag: Option<(usize, Placement)>,
    offered: &'a [Speed],
    offer: Option<&'a Offer>,
}

#[inline(never)]
fn preset_row_hash(
    type_id: TypeId,
    p: &Pal,
    pk: &Pickers,
    d: &PresetRowData<'_>,
    query: &str,
) -> (Option<Range<usize>>, u64) {
    let mark = name_match_range(&d.r.model.name, query);
    let kind_tag = match d.r.kind {
        RowKind::Preset(i) => (1u8, i),
        RowKind::Model => (0u8, 0),
    };
    let mut h = FxHasher::default();
    (type_id, p.theme, p.generation, p.dark, p.forced, p.readable).hash(&mut h);
    (
        opencode_i18n::locale().id(),
        opencode_i18n::direction() as u8,
    )
        .hash(&mut h);
    (
        d.r.id.as_str(),
        kind_tag,
        d.r.model.key.as_ref(),
        d.r.model.name.as_ref(),
        pk.catalog.models.family(&d.r.model.key),
    )
        .hash(&mut h);
    (
        &d.r.preset,
        d.number,
        d.host,
        d.view as u8,
        d.single,
        d.is_active,
        d.is_cur,
        d.show_effort,
    )
        .hash(&mut h);
    d.drag
        .map(|(index, placement)| {
            (
                index,
                std::mem::discriminant(&placement),
                placement.offset().to_bits(),
                crate::style::hover_none(),
            )
        })
        .hash(&mut h);
    (
        mark.as_ref().map(|m| (m.start, m.end)),
        d.offer
            .map(|o| (o.free, o.off.to_bits(), o.until.as_deref())),
        d.offered.len(),
    )
        .hash(&mut h);
    d.r.preset
        .speed
        .as_deref()
        .map(|sp| bolts_of(sp, d.offered))
        .hash(&mut h);
    for sp in d.offered {
        (sp.id.as_str(), sp.faster, sp.factor.map(f64::to_bits)).hash(&mut h);
    }
    (mark, h.finish())
}

struct PresetRowHooks<'a> {
    wire_star: &'a dyn Fn(El, String) -> El,
    wire_grip: &'a dyn Fn(El, usize) -> El,
    wire_row: &'a dyn Fn(El, String) -> El,
}

#[inline(never)]
fn preset_row_inner(
    p: &Pal,
    pk: &Pickers,
    d: &PresetRowData<'_>,
    mark: Option<Range<usize>>,
    hooks: &PresetRowHooks<'_>,
) -> El {
    let is_preset = matches!(d.r.kind, RowKind::Preset(_));
    let key_str = d
        .number
        .map(|n| keys_label(&[mod_label(), &n.to_string()]))
        .unwrap_or_default();
    let shortcut = text(key_str).font(KEY_SLOT).color(p.faint);
    let key_slot = row().key("preset-key").size(26.0, ROW_H).center();
    let key_slot = if d.drag.is_some() {
        // Reveal the queue's six-dot grip on hover, in the shortcut's existing space.
        let dot = || el().size(2.0, 2.0).radius(1.0).fill(p.icon_muted);
        let column = || col().gap(2.25).child(dot()).child(dot()).child(dot());
        let grip = row()
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .gap(2.0)
            .child(column())
            .child(column());
        if crate::style::hover_none() || matches!(d.drag, Some((_, Placement::Lifted(_)))) {
            key_slot.child(grip)
        } else {
            key_slot
                .child(shortcut.group_opacity(1.0, 0.0))
                .child(grip.group_opacity(0.0, 1.0))
        }
    } else {
        key_slot.child(shortcut)
    };

    let name_el = matched_name(p, &d.r.model.name, mark);
    // Beside who serves it, the name keeps its own width and the host takes the room left, so the
    // host shortens first (`preset-menu.css`: the name's `flex-grow: 0`, the host's `flex: 1 1 0`).
    // Not `.grow(0.0)`: Rune's grow is `flex: g 1 0`, whose zero basis left the name no width.
    let mut name_group = row()
        .key("preset-name")
        .gap(6.0)
        .center_y()
        .min_w(0.0)
        .shrink()
        .child(name_el);
    if d.host.is_none() {
        name_group = name_group.grow(1.0);
    }
    if d.show_effort {
        let eff = match d.r.preset.variant.as_deref() {
            Some(v) => effort_label(v),
            None => opencode_i18n::t!("common.default").to_owned(),
        };
        name_group = name_group.child(text(eff).font(ROW_TEXT).color(p.faint));
    }
    if let Some(sp) = d.r.preset.speed.as_deref() {
        name_group = name_group.child(speed_mark(p, sp, d.offered));
    }
    if let Some(offer) = d.offer {
        name_group = name_group.child(promo_pill(p, offer));
    }

    let host_el = d.host.map(|h| {
        row()
            .key("preset-host")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .justify_end()
            .center_y()
            .child(
                text(h.to_owned())
                    .font(SMALL)
                    .color(p.faint)
                    .truncate_fade()
                    .shrink()
                    .min_w(0.0),
            )
    });

    let fav_label = if is_preset {
        opencode_i18n::t!("model.presets.unfavorite")
    } else {
        opencode_i18n::t!("model.presets.favorite")
    };
    let star_visible = d.is_active || d.single || (d.view == PresetView::All && is_preset);
    let star_glyph = if is_preset { &STAR_FILLED } else { &STAR };
    let star_color = if is_preset {
        p.icon_muted
    } else {
        p.icon_faint
    };
    let mut star_btn = (hooks.wire_star)(
        el().key("preset-star")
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
            .child(icon(star_glyph, 14.0).color(star_color)),
        d.r.id.clone(),
    );
    if !star_visible {
        star_btn = star_btn.group_opacity(0.0, 1.0);
    }

    let check_slot = row()
        .key("preset-check")
        .w(14.0)
        .center()
        .children(d.is_cur.then(|| icon(&ic::CHECK, 16.0).color(p.icon)));

    let mut line = row()
        .w_full()
        .h(ROW_H)
        .pl(8.0)
        .pr(10.0)
        .gap(10.0)
        .center_y()
        .radius(5.0)
        .fill(if d.is_active {
            p.pressed
        } else {
            Color::TRANSPARENT
        })
        .child(key_slot)
        .child(maker_icon(p, pk, d.r.model))
        .child(name_group)
        .children(host_el)
        .child(star_btn)
        .child(check_slot);
    if !d.is_active && !matches!(d.drag, Some((_, Placement::Lifted(_)))) {
        line = if d.drag.is_some() {
            line.group_fill(p.hover)
        } else {
            line.hover(p.hover)
        };
    }
    if let Some((index, placement)) = d.drag {
        // Only the grip captures a drag. The rest of the row still pans on touch and clicks
        // normally. Keep its hit area in the stationary slot so local travel includes scrolling.
        let handle = (hooks.wire_grip)(
            el().key(format!("preset-grip-{index}"))
                .size(38.0, ROW_H)
                .preserve_focus_on_press(true),
            index,
        );
        let mut slot = row().w_full().h(ROW_H);
        if matches!(placement, Placement::Lifted(_)) {
            slot = slot.raise();
            // The normal pressed fill is translucent; keep passing labels behind the row.
            line = line.fill(p.layer3).box_shadow(Pal::ring_in(p.border));
        }
        line = slot
            .child(
                line.absolute(0.0, 0.0)
                    .offset(0.0, placement.offset())
                    .offset_motion(rune::Anim::INSTANT),
            )
            .child(handle);
    }
    (hooks.wire_row)(
        line.role("option")
            .hover_group()
            .checked(d.is_cur)
            .preserve_focus_on_press(true),
        d.r.id.clone(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn memo_preset_row<S: PickerHost>(
    p: &Pal,
    pk: &Pickers,
    r: &Row<'_>,
    number: Option<usize>,
    host: Option<&str>,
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
    let data = PresetRowData {
        r,
        number,
        host,
        view,
        single,
        is_active,
        is_cur,
        show_effort,
        drag,
        offered,
        offer,
    };
    let (mark, hash) = preset_row_hash(TypeId::of::<S>(), p, pk, &data, query);
    // `rune::memo` assigns its ID as the root element's key, preserving `model-presets-row-*` lookups.
    rune::memo(format!("model-presets-row-{}", r.id), hash, || {
        let wire_star = |btn: El, star_id: String| {
            btn.on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                toggle_favorite_row(s, &star_id, tx);
            })
        };
        let wire_grip = |handle: El, index: usize| {
            handle.on_drag(move |s: &mut S, d, tx| reorder::pointer(s, index, d, tx))
        };
        let wire_row = |line: El, row_id: String| {
            line.on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                choose_row(s, &row_id, tx);
            })
        };
        preset_row_inner(
            p,
            pk,
            &data,
            mark,
            &PresetRowHooks {
                wire_star: &wire_star,
                wire_grip: &wire_grip,
                wire_row: &wire_row,
            },
        )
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
    (end <= name.len() && name.is_char_boundary(at) && name.is_char_boundary(end))
        .then_some(at..end)
}

fn matched_name(p: &Pal, name: &str, mark: Option<Range<usize>>) -> El {
    if let Some(r) = mark {
        return rich(
            name.to_owned(),
            vec![Span::new(r.start, r.end).weight(530.0)],
        )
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
