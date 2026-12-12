//! Effort & speed tuning bar, speed submenu, and keyboard hint footer for the preset menu
//! (`packages/app/src/providers/models/preset-menu.tsx`, `opencode#69456`).

use opencode_kit::model::effort_label;
use rune::{Align, Color, El, Side, Spring, TextStyle, Transition, Tx, col, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use super::actions::{flip_speed, open_speeds, set_effort, set_speed};
use super::state::{PresetView, Row, RowKind, row_offer};
use super::view::{
    HEADING, ROW_TEXT, SMALL, SMALL_MED, alt_label, keys_label, mod_label, promo_pill, speed_icon,
};
use super::{
    Speed, bolts_of, effort_scale, format_factor, ordered_speeds, short_effort_label, speed_description, speed_name,
};
use crate::palette::{Elevate as _, Pal};
use crate::pickers::PickerHost;

const SPEED_MENU_W: f32 = 320.0;
const COMPACT_W: f32 = 194.0;
const SPEED_GAP: f32 = 7.0;
const MARGIN: f32 = 8.0;
/// A level's side padding, in letters of its name, when the levels share their track by length.
const LEVEL_PAD_CHARS: f32 = 3.0;
const HINT_TEXT: TextStyle = TextStyle::new(11.0, 500.0).lh(14.0);
const KBD_TEXT: TextStyle = TextStyle::new(10.0, 600.0).lh(14.0);
const FOOTNOTE: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0);

pub(super) fn tune_bar<S: PickerHost>(
    s: &S,
    p: &Pal,
    row_item: &Row<'_>,
    offered: &[Speed],
) -> El {
    let mut levels: Vec<Option<String>> = vec![None];
    levels.extend(effort_scale(row_item.model.variants.iter().map(String::as_str)).into_iter().map(Some));
    let crowded = levels.len() + if offered.is_empty() { 0 } else { 2 } > 8;

    let mut level_track = row()
        .key("model-presets-levels")
        .role("group")
        .label_static(opencode_i18n::t!("model.presets.effort"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .padding(2.0)
        .radius(6.0)
        .fill(p.bg_base)
        .box_shadow(Pal::ring_in(p.border_muted));

    for level in levels {
        let on = row_item.preset.variant == level;
        let label = short_effort_label(level.as_deref(), crowded);
        let tip = level
            .as_deref()
            .map(effort_label)
            .unwrap_or_else(|| opencode_i18n::t!("common.default").to_owned());
        let key_name = format!("preset-level-{}", level.as_deref().unwrap_or("default"));
        let target = level.clone();
        let mut btn = row()
            .key(key_name)
            .role("button")
            .label(tip.clone())
            .help(tip)
            .help_above()
            .checked(on)
            .tab_index(-1)
            .preserve_focus_on_press(true)
            // Desktop's levels are `flex: 1 1 auto`: "a longer name takes the room a shorter one
            // doesn't need" (`preset-menu.css`). Rune's grow has no content basis, so each level
            // takes a share by the length of its name; equal shares cut "Medium" short beside a
            // speed chip while "Low" and "Max" had room to spare.
            .grow(label.chars().count() as f32 + LEVEL_PAD_CHARS)
            .min_w(0.0)
            .h(24.0)
            .px(4.0)
            .radius(4.0)
            .center()
            .fill(if on { p.layer2 } else { Color::TRANSPARENT })
            .child(
                text(label)
                    .font(if on { SMALL_MED } else { SMALL })
                    .color(if on { p.text } else { p.muted })
                    .truncate_fade()
                    .shrink()
                    .min_w(0.0),
            )
            .on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                set_effort(s, target.clone(), true);
            });
        if !on {
            btn = btn.hover(p.hover);
        }
        level_track = level_track.child(btn);
    }

    col()
        .key("model-presets-tune-wrap")
        .w_full()
        .child(rune::hairline(p.border_muted).w_full())
        .child(
            row()
                .key("model-presets-tune")
                .w_full()
                .padding(8.0)
                .gap(6.0)
                .center_y()
                .child(level_track)
                .children(speed_button::<S>(s, p, row_item.preset.speed.as_deref(), offered)),
        )
}

// Rune Inline replaces the split controls in packages/app/src/providers/models/preset-menu.tsx.
// A single alternative toggles; several need a price menu.
fn speed_button<S: PickerHost>(s: &S, p: &Pal, current: Option<&str>, offered: &[Speed]) -> Option<El> {
    if offered.is_empty() {
        return None;
    }
    let button = row()
        .key("model-presets-speed")
        .role("button")
        .tab_index(-1)
        .preserve_focus_on_press(true)
        .size(28.0, 28.0)
        .center()
        .hover_group()
        .help_above();

    let (button, mut label, factor, shortcut) = if let [only] = offered {
        let toggle = button.checked(current.is_some()).on_press(|s: &mut S, tx: &mut Tx| {
            tx.instant();
            flip_speed(s, true);
        });
        (toggle, speed_name(Some(&only.id)), only.factor, keys_label(&[alt_label(), "F"]))
    } else {
        let menu = button.expanded(s.pickers().preset_menu.speed_menu.is_open()).on_press(|s: &mut S, tx: &mut Tx| {
            tx.instant();
            open_speeds(s, !s.pickers().preset_menu.speed_menu.is_open());
        });
        let label = format!("{} · {}", opencode_i18n::t!("model.presets.speeds"), speed_name(current));
        (menu, label, speed_factor(current, offered), keys_label(&[alt_label(), "⇧", "F"]))
    };
    if let Some(factor) = factor {
        label.push_str(" · ");
        label.push_str(&format_factor(factor));
    }
    let mark = match current {
        Some(speed) => speed_icon(p, bolts_of(speed, offered)),
        None => {
            let bolts = u8::from(offered.iter().any(|speed| speed.faster));
            speed_icon(p, bolts).group_opacity(0.60, 1.0)
        }
    };
    Some(button.help(format!("{label} · {shortcut}")).label(label).child(mark))
}

fn speed_factor(speed: Option<&str>, offered: &[Speed]) -> Option<f64> {
    match speed {
        None => Some(1.0),
        Some(id) => offered.iter().find(|sp| sp.id == id).and_then(|sp| sp.factor),
    }
}

pub(super) fn option_key(speed: Option<&str>) -> String {
    format!("speed-option-{}", speed.unwrap_or("standard"))
}

// The official overlay (packages/app/src/providers/models/preset-menu.css) covers the
// selected row. Keep it beside the whole picker whenever at least the compact list fits.
// Rune flips Right to Left and tracks the bottom edge as the picker moves.
fn speed_placement(menu_w: f32, win_w: f32, preferred: f32) -> (&'static str, Side, f32) {
    if let Some([x, _, w, _]) = rune::memo::window_layout("picker-presets-dismiss") {
        let [_, right, _, left] = crate::style::safe_area();
        // Match anchored_in: intersect the scrim with the safe viewport, then mirror
        // the preferred side just as Rune mirrors Side::Right in RTL.
        let min_x = x.max(left);
        let max_x = (x + w).min(win_w - right);
        let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
        let width = rune::memo::window_layout_with("model-presets", move |[px, _, pw, _]| {
            let right = max_x - px - pw - MARGIN - SPEED_GAP;
            let left = px - min_x - MARGIN - SPEED_GAP;
            let primary = if rtl { left } else { right };
            let room = if primary >= SPEED_MENU_W { primary } else { left.max(right) };
            if room >= SPEED_MENU_W {
                Some(preferred.min(room.floor()))
            } else {
                (room >= COMPACT_W).then_some(COMPACT_W)
            }
        });
        if let Some(width) = width.flatten() {
            return ("model-presets", Side::Right, width);
        }
    }
    ("model-presets-speed", Side::Top, preferred.min(menu_w - 2.0 * MARGIN))
}

pub(super) fn speed_submenu<S: PickerHost>(
    s: &S,
    p: &Pal,
    row_item: &Row<'_>,
    offered: &[Speed],
    active_idx: usize,
    menu_w: f32,
    win_w: f32,
) -> El {
    let pk = s.pickers();
    // Leave space for “Fastest” beside a dated promotion, within the parent menu.
    let preferred = if offered.iter().any(|sp| sp.promotion.is_some()) {
        SPEED_MENU_W + 32.0
    } else {
        SPEED_MENU_W
    };
    let (anchor, side, width) = speed_placement(menu_w, win_w, preferred);
    let compact = width < SPEED_MENU_W;
    let pad = if compact { 7.0 } else { 10.0 };
    let title = opencode_i18n::t!("model.presets.speeds.title", model = &*row_item.model.name);
    let surface = col()
        .key("model-presets-speeds")
        .role("menu")
        .label_static(opencode_i18n::t!("model.presets.speeds"))
        .w(width)
        .padding(4.0)
        .radius(8.0)
        .fill(p.layer2)
        .elevate(p.floating)
        .transition(Transition::none())
        .motion(Spring::NONE)
        .preserve_focus_on_press(true)
        .on_press(|_: &mut S| {})
        // Observe instead of adding another scrim: the same press can still choose a
        // different model, change effort or dismiss the picker. The bolt handles its own tap.
        .on_any_press(|_: &mut S, _, point, tx| {
            tx.live_only();
            if (0.0..point.w).contains(&point.x) && (0.0..point.h).contains(&point.y) {
                return;
            }
            tx.read_presented("model-presets-speed", move |s: &mut S, rect, tx| {
                if rect.is_some_and(|([x, y, w, h], _)| {
                    (x..x + w).contains(&point.window_x) && (y..y + h).contains(&point.window_y)
                }) {
                    tx.live_only();
                } else {
                    open_speeds(s, false);
                }
            });
        });
    let mut list = col().w_full()
        .child(
            row()
                .key("speed-menu-heading")
                .w_full()
                .h(24.0)
                .px(pad)
                .pb(4.0)
                .items_end()
                .child(text(title).font(HEADING).color(p.faint).truncate_fade().shrink().min_w(0.0)),
        );

    for (place, sp) in ordered_speeds(offered).into_iter().enumerate() {
        let checked = row_item.preset.speed == sp;
        let is_active = place == active_idx;
        let offer = sp.as_deref().and_then(|id| row_offer(pk, row_item.model, Some(id)));
        let factor = speed_factor(sp.as_deref(), offered);
        let pick_sp = sp.clone();
        let mut opt = row()
            .key(option_key(sp.as_deref()))
            .role("menuitemradio")
            .checked(checked)
            .w_full()
            .h(30.0)
            .px(pad)
            .gap(if compact { 6.0 } else { 8.0 })
            .center_y()
            .radius(5.0)
            .preserve_focus_on_press(true)
            .fill(if is_active { p.pressed } else { Color::TRANSPARENT })
            .child(
                row()
                    .w(20.0)
                    .center()
                    .children(sp.as_deref().map(|id| speed_icon(p, bolts_of(id, offered)))),
            )
            .child(text(speed_name(sp.as_deref())).font(ROW_TEXT).color(p.text).truncate_fade().shrink().min_w(0.0))
            .child(if compact || (offer.is_some() && width < preferred) {
                spacer()
            } else {
                text(speed_description(sp.as_deref(), offered))
                    .font(ROW_TEXT)
                    .color(p.faint)
                    .truncate_fade()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
            })
            .children(offer.as_ref().filter(|_| !compact).map(|o| promo_pill(p, o)))
            .child(
                row()
                    .min_w(28.0)
                    .justify_end()
                    .children(factor.map(|f| text(format_factor(f)).font(SMALL).color(p.muted))),
            )
            .child(
                row()
                    .w(14.0)
                    .center()
                    .children(checked.then(|| icon(&ic::CHECK, 16.0).color(p.icon))),
            )
            .on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                set_speed(s, pick_sp.clone(), true);
            });
        if compact && let Some(offer) = offer {
            opt = opt.help(super::offer_label(&offer));
        }
        if !is_active {
            opt = opt.hover(p.hover);
        }
        list = list.child(opt);
    }

    list = list
        .child(rune::hairline(p.border_muted).w_full().mt(4.0))
        .child(
            row()
                .w_full()
                .px(pad)
                .pt(6.0)
                .pb(4.0)
                .child(text(opencode_i18n::t!("model.presets.speeds.footnote"))
                    .font(if compact { TextStyle::new(10.0, 440.0).lh(14.0) } else { FOOTNOTE })
                    .color(p.faint).shrink().wrap()),
        );

    let viewport = col().w_full().min_h(0.0).shrink();
    surface
        .child(crate::scroller::scroller("speed-options").hidden(viewport, list))
        .anchored_fit(anchor, side, Align::End, SPEED_GAP)
        .anchored_in("picker-presets-dismiss")
        .anchored_round()
}

pub(super) fn kbd_chip(p: &Pal, keys: &str) -> El {
    row()
        .h(16.0)
        .px(4.0)
        .radius(3.0)
        .center()
        .fill(p.pressed)
        .child(text(keys.to_owned()).font(KBD_TEXT).color(p.muted))
}

fn hint_item(p: &Pal, keys: &str, label: &str) -> El {
    row()
        .gap(5.0)
        .center_y()
        .child(kbd_chip(p, keys))
        .child(text(label.to_owned()).font(HINT_TEXT).color(p.faint))
}

pub(super) fn hints_footer(p: &Pal, view: PresetView, single: bool, active: Option<&Row<'_>>, has_speeds: bool) -> El {
    let mut strip = row()
        .key("model-presets-hints")
        .w_full()
        .h(30.0)
        .pl(12.0)
        .pr(12.0)
        .gap(14.0)
        .center_y()
        .fill(p.bg_base.alpha(0.4))
        .child(hint_item(p, "← →", opencode_i18n::t!("model.presets.hint.effort")));

    if has_speeds {
        strip = strip.child(hint_item(
            p,
            &keys_label(&[alt_label(), "F"]),
            opencode_i18n::t!("model.presets.hint.speed"),
        ));
    }

    // The one list has no other view for ⌘↵ to show.
    if !single {
        strip = strip.child(hint_item(
            p,
            &keys_label(&[mod_label(), "↵"]),
            if view == PresetView::All {
                opencode_i18n::t!("model.presets.hint.presets")
            } else {
                opencode_i18n::t!("model.presets.hint.all")
            },
        ));
    }

    if let Some(row) = active {
        strip = strip.child(hint_item(
            p,
            &keys_label(&[mod_label(), "F"]),
            if matches!(row.kind, RowKind::Preset(_)) {
                opencode_i18n::t!("model.presets.hint.unfavorite")
            } else {
                opencode_i18n::t!("model.presets.hint.favorite")
            },
        ));
    }

    strip = strip.child(spacer()).child(hint_item(
        p,
        "↵",
        if view == PresetView::All && !single {
            opencode_i18n::t!("model.presets.hint.use")
        } else {
            opencode_i18n::t!("model.presets.hint.done")
        },
    ));

    col()
        .key("model-presets-hints-wrap")
        .w_full()
        .child(rune::hairline(p.border_muted).w_full())
        .child(strip)
}