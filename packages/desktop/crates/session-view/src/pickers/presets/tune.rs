//! Effort & speed tuning bar, speed submenu, and keyboard hint footer for the preset menu
//! (`packages/app/src/providers/models/preset-menu.tsx`, `opencode#69456`).

use opencode_kit::model::effort_label;
use rune::{Align, Color, El, Side, Spring, TextStyle, Transition, Tx, col, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use super::actions::{flip_speed, open_speeds, set_effort, set_speed};
use super::state::{PresetView, Row, RowKind, row_offer};
use super::view::{
    HEADING, ROW_TEXT, SMALL, SMALL_MED, alt_label, keys_label, mod_label, promo_pill, speed_icon,
};
use super::{
    Speed, effort_scale, format_factor, ordered_speeds, short_effort_label, speed_description,
    speed_name, toggle_speed,
};
use crate::palette::{Elevate as _, Pal};
use crate::pickers::PickerHost;

const SPEED_MENU_W: f32 = 320.0;
/// A level's side padding, in letters of its name, when the levels share their track by length.
const LEVEL_PAD_CHARS: f32 = 3.0;
const HINT_TEXT: TextStyle = TextStyle::new(11.0, 500.0).lh(14.0);
const KBD_TEXT: TextStyle = TextStyle::new(10.0, 600.0).lh(14.0);
const FOOTNOTE: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0);

pub(super) fn tune_bar<S: PickerHost>(
    s: &S,
    p: &Pal,
    row_item: &Row<'_>,
    has_any_speeds: bool,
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

    let speed_chip = has_any_speeds.then(|| {
        let speed_on = row_item.preset.speed.is_some();
        let disabled = offered.is_empty();
        let shown = row_item
            .preset
            .speed
            .clone()
            .or_else(|| toggle_speed(offered))
            .unwrap_or_else(|| "fast".to_owned());
        let factor = offered.iter().find(|sp| sp.id == shown).and_then(|sp| sp.factor);
        let mut tip_parts = vec![speed_name(Some(&shown))];
        if let Some(f) = factor {
            tip_parts.push(format_factor(f));
        }
        tip_parts.push(keys_label(&[alt_label(), "F"]));
        let tip = tip_parts.join(" · ");

        let fg = if disabled {
            p.icon_faint
        } else if speed_on {
            p.text
        } else {
            p.muted
        };
        let fallback_speed = [Speed { id: "fast".into(), faster: true, factor: None, promotion: None }];
        let icon_list = if offered.is_empty() { &fallback_speed[..] } else { offered };

        let mut toggle = row()
            .key("model-presets-speed-toggle")
            .role("button")
            .label(speed_name(Some(&shown)))
            .checked(speed_on)
            .tab_index(-1)
            .preserve_focus_on_press(true)
            .h_full()
            .pl(10.0)
            .pr(if offered.len() > 1 { 8.0 } else { 10.0 })
            .gap(5.0)
            .center_y()
            .child(speed_icon(Some(&shown), icon_list, fg))
            .child(text(speed_name(Some(&shown))).font(if speed_on { SMALL_MED } else { SMALL }).color(fg));
        if disabled {
            toggle = toggle.disabled(true);
        } else {
            toggle = toggle.help(tip).help_above().hover(p.hover).on_press(|s: &mut S, tx: &mut Tx| {
                tx.instant();
                flip_speed(s, true);
            });
        }

        let more = (offered.len() > 1).then(|| {
            let expanded = s.pickers().preset_menu.speeds_open.is_some();
            let more_tip = format!(
                "{} · {}",
                opencode_i18n::t!("model.presets.speeds"),
                keys_label(&[alt_label(), "⇧", "F"])
            );
            row()
                .key("model-presets-speed-more")
                .role("button")
                .label_static(opencode_i18n::t!("model.presets.speeds"))
                .help(more_tip)
                .help_above()
                .expanded(expanded)
                .tab_index(-1)
                .preserve_focus_on_press(true)
                .h_full()
                .px(6.0)
                .center()
                .hover(p.hover)
                .child(icon(&ic::CHEVRON_DOWN, 14.0).color(if expanded { p.text } else { fg }))
                .on_press(|s: &mut S, tx: &mut Tx| {
                    tx.instant();
                    let open = s.pickers().preset_menu.speeds_open.is_none();
                    open_speeds(s, open);
                })
        });

        let divider = (offered.len() > 1).then(|| el().w(1.0).h(16.0).fill(p.border));
        row()
            .key("model-presets-speed")
            .role("group")
            .label_static(opencode_i18n::t!("model.presets.speed"))
            .h(28.0)
            .radius(6.0)
            .clip_rounded(6.0)
            .center_y()
            .fill(if speed_on { p.layer2 } else { Color::TRANSPARENT })
            .box_shadow(Pal::ring_in(if speed_on { p.border } else { p.border_muted }))
            .child(toggle)
            .children(divider)
            .children(more)
    });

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
                .children(speed_chip),
        )
}

pub(super) fn speed_submenu<S: PickerHost>(
    s: &S,
    p: &Pal,
    row_item: &Row<'_>,
    offered: &[Speed],
    active_idx: usize,
) -> El {
    let pk = s.pickers();
    let title = opencode_i18n::t!("model.presets.speeds.title", model = &*row_item.model.name);
    let mut list = col()
        .key("model-presets-speeds")
        .role("menu")
        .label_static(opencode_i18n::t!("model.presets.speeds"))
        .w(SPEED_MENU_W)
        .padding(4.0)
        .radius(8.0)
        .fill(p.layer2)
        .elevate(p.floating)
        .transition(Transition::none())
        .motion(Spring::NONE)
        .preserve_focus_on_press(true)
        .on_press(|_: &mut S| {})
        .child(
            row()
                .key("speed-menu-heading")
                .w_full()
                .h(24.0)
                .px(10.0)
                .pb(4.0)
                .items_end()
                .child(text(title).font(HEADING).color(p.faint).truncate_fade().shrink().min_w(0.0)),
        );

    for (place, sp) in ordered_speeds(offered).into_iter().enumerate() {
        let checked = row_item.preset.speed == sp;
        let is_active = place == active_idx;
        let offer = sp.as_deref().and_then(|id| row_offer(pk, row_item.model, Some(id)));
        let factor = match sp.as_deref() {
            None => Some(1.0),
            Some(id) => offered.iter().find(|x| x.id == id).and_then(|x| x.factor),
        };
        let pick_sp = sp.clone();
        let mut opt = row()
            .key(format!("speed-option-{}", sp.as_deref().unwrap_or("standard")))
            .role("menuitemradio")
            .checked(checked)
            .w_full()
            .h(30.0)
            .px(10.0)
            .gap(8.0)
            .center_y()
            .radius(5.0)
            .preserve_focus_on_press(true)
            .fill(if is_active { p.pressed } else { Color::TRANSPARENT })
            .child(
                row()
                    .w(20.0)
                    .center()
                    .child(speed_icon(sp.as_deref(), offered, p.icon_muted)),
            )
            .child(text(speed_name(sp.as_deref())).font(ROW_TEXT).color(p.text))
            .child(
                text(speed_description(sp.as_deref(), offered))
                    .font(ROW_TEXT)
                    .color(p.faint)
                    .truncate_fade()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
            .children(offer.as_ref().map(|o| promo_pill(p, o)))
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
                .px(10.0)
                .pt(6.0)
                .pb(4.0)
                .child(text(opencode_i18n::t!("model.presets.speeds.footnote")).font(FOOTNOTE).color(p.faint)),
        );

    list.anchored_fit("model-presets-speed", Side::Top, Align::End, 4.0).anchored_round()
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