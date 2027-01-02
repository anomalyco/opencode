//! Rendering and memoization of individual preset options.

use std::any::TypeId;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use opencode_kit::model::effort_label;
use opencode_search::case_fold::{contains_fold, lower_query};
use opencode_ui::palette::Pal;
use opencode_ui::popover as pop;
use opencode_ui::virtual_key::{with_prefixed_key, with_u64_key};
use rune::{Color, El, PointerEvent, Span, TextStyle, Tx, col, el, icon, rich, row, text};
use rustc_hash::FxHasher;

use super::{ROW_TEXT, keys_label, maker_icon, mod_label, offer_name, offer_tag, speed_mark};
use crate::presets::actions::{choose_row, toggle_favorite_row};
use crate::presets::details;
use crate::presets::reorder::{self, Placement, ROW_H};
use crate::presets::state::{Row, RowKind};
use crate::presets::{
    Offer, STAR, STAR_FILLED, Speed, bolts_of, dated_offer_label, short_offer_label, speed_name,
};
use crate::{PickerHost, Pickers};

/// The widest a model's budget label or plugin badge grows before it truncates.
const BUDGET_W: f32 = 120.0;
const KEY_SLOT: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0).features("\"tnum\"");

pub(super) struct PresetRowData<'a> {
    pub(super) r: &'a Row<'a>,
    pub(super) number: Option<usize>,
    /// The model's id, where another model of its provider has the same name.
    pub(super) model_id: Option<&'a str>,
    pub(super) provider: Option<&'a str>,
    pub(super) is_active: bool,
    pub(super) is_cur: bool,
    pub(super) highlight_q: &'a str,
    pub(super) drag: Option<(usize, Placement)>,
    pub(super) offered: &'a [Speed],
    pub(super) offer: Option<&'a Offer>,
    /// The model's budget label or plugin badge (`Models.SetBadges`), and whether it is critical.
    pub(super) budget: Option<(String, bool)>,
    pub(super) pos: usize,
    pub(super) total: usize,
}

#[inline(never)]
fn preset_row_hash(
    type_id: TypeId,
    p: &Pal,
    pk: &Pickers,
    d: &PresetRowData<'_>,
) -> (Option<Range<usize>>, u64) {
    let mark = name_match_range(offer_name(&d.r.model.name, d.offer), d.highlight_q);
    let kind_tag = match d.r.kind {
        RowKind::Preset(i) => (1u8, i),
        RowKind::Model => (0u8, 0),
    };
    let mut h = FxHasher::default();
    (type_id, p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::glass::stamp()).hash(&mut h);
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
        d.r.model.latest(),
        pk.catalog.models.family(&d.r.model.key),
    )
        .hash(&mut h);
    (
        &d.r.preset,
        d.number,
        d.model_id,
        d.provider,
        opencode_ui::style::hover_none(),
        d.is_active,
        d.is_cur,
        d.pos,
        d.total,
    )
        .hash(&mut h);
    d.drag
        .map(|(index, placement)| {
            (
                index,
                std::mem::discriminant(&placement),
                placement.offset().to_bits(),
            )
        })
        .hash(&mut h);
    (
        mark.as_ref().map(|m| (m.start, m.end)),
        d.offer
            .map(|o| (o.free, o.off.to_bits(), o.until.as_deref())),
        d.offered.len(),
        d.budget.as_ref().map(|(label, critical)| (label.as_str(), *critical)),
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
    let name_el = matched_name(p, offer_name(&d.r.model.name, d.offer), mark);
    // Share the remaining width between model and provider after the fixed controls.
    let mut name_group = row()
        .key("preset-name")
        .gap(6.0)
        .center_y()
        .grow(1.0)
        .min_w(0.0)
        .shrink()
        .child(name_el);
    if let Some(variant) = d.r.preset.variant.as_deref() {
        let eff = effort_label(variant);
        name_group = name_group.child(text(eff).font(ROW_TEXT).color(super::effort_ink(p)));
    }
    if let Some(sp) = d.r.preset.speed.as_deref() {
        name_group = name_group.child(speed_mark(p, sp, bolts_of(sp, d.offered)));
    }
    if let Some(id) = d.model_id {
        // Colliding IDs differ at either end (e.g. `-value` vs `-fast`, or `bytedance/` vs
        // `volcengine/`), so elide the middle and keep the separator dot outside it.
        name_group = name_group
            .child(text("·").font(ROW_TEXT).color(p.faint))
            .child(
                text(id)
                    .key("preset-model-id")
                    .font(ROW_TEXT)
                    .color(p.faint)
                    .dir(rune::Direction::Ltr)
                    .truncate_middle()
                    .shrink()
                    .help_when_truncated(id)
                    .help_above(),
            );
    }
    if let Some(provider) = d.provider {
        name_group = name_group.child(
            text(["·  ", provider].concat())
                .key("preset-provider")
                .font(ROW_TEXT)
                .color(p.faint)
                .truncate_fade()
                .shrink()
                .help_when_truncated(provider)
                .help_above(),
        );
    }
    if let Some(offer) = d.offer {
        let mut tag = offer_tag(p, short_offer_label(offer));
        if let Some(date) = dated_offer_label(offer) {
            tag = tag.help(date).help_above();
        }
        name_group = name_group.child(tag);
    }
    if d.r.model.latest() {
        name_group = name_group.child(pop::badge(p, opencode_i18n::t!("model.tag.latest")));
    }

    let fav_label = if is_preset {
        opencode_i18n::t!("model.presets.unfavorite")
    } else {
        opencode_i18n::t!("model.presets.favorite")
    };
    let star_glyph = if is_preset { &STAR_FILLED } else { &STAR };
    let star_color = if is_preset {
        p.icon_muted
    } else {
        p.icon_faint
    };
    let star_btn = (hooks.wire_star)(
        // Hidden from assistive tech: a button can't live inside a listbox option. The option's
        // description says what Mod+F does to it instead.
        el().key("preset-star")
            .a11y_hidden()
            .role("button")
            .label_static(fav_label)
            .help(fav_label)
            .help_above()
            .checked(is_preset)
            .tab_index(-1)
            .preserve_focus_on_press(true)
            .size(22.0, 22.0)
            .radius(4.0)
            .center()
            .hover(p.hover)
            .child(icon(star_glyph, 14.0).color(star_color)),
        d.r.id.clone(),
    );
    // Numbers replace the hover actions in a fixed end slot. Never trade the maker
    // icon for a shortcut or grip: it identifies every model, even during a drag.
    let mut actions = row().key("preset-actions").size(44.0, ROW_H).center_y().justify_end();
    if let Some(number) = d.number {
        actions = actions.child(
            text(keys_label(&[mod_label(), &number.to_string()])).font(KEY_SLOT).color(p.text),
        );
    } else {
        if d.drag.is_some() {
            let dot = || el().size(2.0, 2.0).radius(1.0).fill(p.icon_muted);
            let column = || col().gap(2.0).child(dot()).child(dot()).child(dot());
            actions = actions.child(
                row().size(22.0, ROW_H).center().gap(2.0).child(column()).child(column()),
            );
        }
        actions = actions.child(star_btn);
        if !opencode_ui::style::hover_none() && !matches!(d.drag, Some((_, Placement::Lifted(_)))) {
            actions = actions.group_opacity(0.0, 1.0);
        }
    }

    let mut line = row()
        .w_full()
        .h(ROW_H)
        .pl(8.0)
        .pr(5.0)
        .gap(8.0)
        .center_y()
        .radius(5.0)
        .fill(if d.is_active {
            p.pressed
        } else {
            Color::TRANSPARENT
        })
        .child(maker_icon(p, pk, d.r.model))
        .child(name_group)
        .children(d.budget.as_ref().map(|(label, critical)| {
            text(label.as_str())
                .key("preset-budget")
                .font(ROW_TEXT)
                .color(if *critical { p.v2.danger.fg } else { p.faint })
                .max_w(BUDGET_W)
                .truncate()
                .help_when_truncated(label.as_str())
                .help_above()
        }))
        .child(actions);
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
            with_u64_key("preset-grip-", index as u64, |k| el().key(k))
                .size(22.0, ROW_H)
                .pin(None, Some(0.0), Some(27.0), None)
                .preserve_focus_on_press(true),
            index,
        );
        let mut slot = row().w_full().h(ROW_H);
        if matches!(placement, Placement::Lifted(_)) {
            slot = slot.raise();
            // The normal pressed fill is translucent; keep passing labels behind the row.
            let lifted = if opencode_ui::glass::is_active() { p.layer1.alpha(0.96) } else { p.layer3 };
            line = line.fill(lifted).box_shadow(Pal::ring_in(p.border));
        }
        line = slot
            .child(
                line.absolute(0.0, 0.0)
                    .offset(0.0, placement.offset())
                    .offset_motion(rune::Anim::INSTANT),
            )
            .children(d.number.is_none().then_some(handle));
    }
    let mut row_label = offer_name(&d.r.model.name, d.offer).to_owned();
    if let Some(variant) = d.r.preset.variant.as_deref() {
        crate::view::push_label_part(&mut row_label, &effort_label(variant));
    }
    if let Some(sp) = d.r.preset.speed.as_deref() {
        crate::view::push_label_part(&mut row_label, &speed_name(Some(sp)));
    }
    if let Some(id) = d.model_id {
        row_label.push_str(", ");
        row_label.push_str(id);
    }
    if let Some(provider) = d.provider {
        row_label.push_str(", ");
        row_label.push_str(provider);
    }
    if let Some(offer) = d.offer {
        row_label.push_str(", ");
        row_label.push_str(&short_offer_label(offer));
    }
    if d.r.model.latest() {
        row_label.push_str(", ");
        row_label.push_str(opencode_i18n::t!("model.tag.latest"));
    }
    if let Some((label, _)) = d.budget.as_ref() {
        row_label.push_str(", ");
        row_label.push_str(label);
    }
    (hooks.wire_row)(
        line.role("option")
            .label(row_label)
            .position_in_set(d.pos, d.total)
            .description(format!("{fav_label} ({})", keys_label(&[mod_label(), "F"])))
            .hover_group()
            .checked(d.is_cur)
            .preserve_focus_on_press(true),
        d.r.id.clone(),
    )
}

pub(super) fn memo_preset_row<S: PickerHost>(p: &Pal, pk: &Pickers, data: PresetRowData<'_>) -> El {
    let (mark, hash) = preset_row_hash(TypeId::of::<S>(), p, pk, &data);
    // `rune::memo` assigns its ID as the root element's key, preserving `model-presets-row-*` lookups.
    with_prefixed_key("model-presets-row-", data.r.id.as_str(), |key| {
        rune::memo(key, hash, || {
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
                let pointed = Rc::<str>::from(row_id.as_str());
                let left = Rc::clone(&pointed);
                line.on_press(move |s: &mut S, tx: &mut Tx| {
                    tx.instant();
                    choose_row(s, &row_id, tx);
                })
                .on_pointer_move_local(move |s: &mut S, at: PointerEvent, tx: &mut Tx| {
                    details::row_pointed(s, &pointed, [at.window_x, at.window_y], tx);
                })
                .on_hover_change(move |s: &mut S, inside, tx: &mut Tx| {
                    if inside {
                        tx.live_only();
                    } else {
                        details::row_left(s, &left, tx);
                    }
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
    let lower_q = lower_query(q);
    let lower_q: &str = &lower_q;
    // Skip `name.to_lowercase()` allocation on unmatched rows while preserving exact byte
    // offsets and `is_char_boundary` checks (including `İ`, `K`, and contextual `Σ`) on hits.
    if !contains_fold(name, lower_q) {
        return None;
    }
    let lower_name = name.to_lowercase();
    if lower_name.len() != name.len() {
        return None;
    }
    let at = lower_name.find(lower_q)?;
    let end = at + lower_q.len();
    (end <= name.len() && name.is_char_boundary(at) && name.is_char_boundary(end))
        .then_some(at..end)
}

fn matched_name(p: &Pal, name: &str, mark: Option<Range<usize>>) -> El {
    let label = if let Some(r) = mark {
        rich(name.to_owned(), vec![Span::new(r.start, r.end).weight(530.0)])
    } else {
        text(name.to_owned())
    };
    label
        .font(ROW_TEXT)
        .color(p.text)
        .shrink()
        .truncate_fade()
        .help_when_truncated(name)
        .help_above()
}
