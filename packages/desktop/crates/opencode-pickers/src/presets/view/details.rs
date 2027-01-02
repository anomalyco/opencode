//! The model details card beside the preset menu, level with the row it is about: Desktop's
//! `ModelDetails` (`details.tsx:47-143`), which the model dialog's flyout summarized in two
//! lines. Every model lists the same lines, checked or not, so two models compare line by line.

use opencode_kit::model::Model;
use opencode_ui::palette::{Elevate as _, Pal};
use rune::{Align, El, Icon, Side, Spring, TextStyle, Transition, col, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::{ROW_TEXT, maker_icon, provider_name};
use crate::Pickers;
use crate::presets::actions::ops::{self as preset_ops, PresetOps};
use crate::presets::state::Entry;

const W: f32 = 200.0;
/// From the row's end to the card: the list's 7 pt inset, then the 6 pt the menu keeps from its
/// trigger.
const GAP: f32 = 7.0 + 6.0;
/// What an anchored overlay keeps from the window's edge.
const MARGIN: f32 = 8.0;
const LINE_H: f32 = 24.0;
const PAD: f32 = 10.0;
const NAME: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0);

/// The card, while one shows and it fits beside the menu.
pub(super) fn card(s: &dyn PresetOps, p: &Pal) -> Option<El> {
    let pk = s.pickers();
    let id = pk.preset_details.shown()?;
    // The speed menu takes the same place, and a row being dragged has no place of its own.
    if pk.preset_menu.speed_menu.is_open() || pk.preset_menu.drag.engaged() {
        return None;
    }
    let anchor = format!("model-presets-row-{id}");
    // Beside the menu or not at all: over the list it would cover the rows it is about.
    let [left, _, width, _] = rune::memo::window_layout("picker-presets-dismiss")?;
    let [_, safe_right, _, safe_left] = opencode_ui::style::safe_area();
    let fits = rune::memo::window_layout_with(&anchor, move |[x, _, w, _]| {
        let before = x - left - safe_left;
        let after = left + width - safe_right - x - w;
        before.max(after) >= GAP + W + MARGIN
    })?;
    if !fits {
        return None;
    }
    let entry_list = preset_ops::entries(s);
    let model = entry_list.iter().flat_map(Entry::rows).find(|row| row.id == id)?.model;
    Some(
        face(p, pk, model)
            .anchored(anchor, Side::Right, Align::Start, GAP)
            .anchored_in("picker-presets-dismiss")
            .anchored_round(),
    )
}

fn face(p: &Pal, pk: &Pickers, model: &Model) -> El {
    let provider = provider_name(pk, model).to_owned();
    let context = pk
        .catalog
        .limits
        .get(&model.key)
        .copied()
        .filter(|tokens| *tokens > 0)
        .map_or_else(|| "—".to_owned(), |tokens| opencode_i18n::integer(i64::try_from(tokens).unwrap_or(i64::MAX)));
    let reads = |kind: &str| model.inputs.contains(kind);
    // The server names no reasoning capability: it offers effort levels for the models that reason.
    let reasons = model.effort_levels().next().is_some();
    let shell = col()
        .key("model-presets-details")
        .role("tooltip")
        .label(crate::model_label(model))
        .w(W)
        .radius(8.0);
    let shell = if opencode_ui::glass::is_active() {
        opencode_ui::glass::apply_menu(shell)
    } else {
        shell.fill(p.layer1).elevate(p.floating)
    };
    shell
        .transition(Transition::none())
        .motion(Spring::NONE)
        .child(
            row()
                .key("details-name")
                .w_full()
                .py(7.0)
                .px(PAD)
                .gap(8.0)
                .center_y()
                .child(maker_icon(p, pk, model))
                .child(text(model.name.to_string()).font(NAME).color(p.text).grow(1.0).min_w(0.0).max_lines(2))
                .children(model.latest().then(|| opencode_ui::popover::badge(p, opencode_i18n::t!("model.tag.latest")))),
        )
        .child(rune::hairline(p.border_muted).w_full())
        .child(
            col()
                .w_full()
                .py(4.0)
                .child(fact(p, "details-provider", opencode_i18n::t!("model.tooltip.provider"), provider))
                .child(fact(p, "details-context", opencode_i18n::t!("model.tooltip.context.label"), context)),
        )
        .child(rune::hairline(p.border_muted).w_full())
        .child(
            col()
                .w_full()
                .py(4.0)
                .child(ability(p, "details-image", (&ic::OUTLINE_PHOTO, 14.0), opencode_i18n::t!("model.details.input.image"), reads("image")))
                .child(ability(p, "details-pdf", (&ic::FILE_DOCUMENT, 16.0), opencode_i18n::t!("model.details.input.pdf"), reads("pdf")))
                .child(ability(p, "details-audio", (&ic::OUTLINE_AUDIO, 14.0), opencode_i18n::t!("model.details.input.audio"), reads("audio")))
                .child(ability(p, "details-video", (&ic::OUTLINE_VIDEO, 14.0), opencode_i18n::t!("model.details.input.video"), reads("video")))
                .child(ability(p, "details-reasoning", (&ic::OUTLINE_BRAIN, 14.0), opencode_i18n::t!("model.tooltip.reasoning"), reasons))
                .child(ability(p, "details-tools", (&ic::TERMINAL, 14.0), opencode_i18n::t!("model.details.tools"), model.tools())),
        )
}

/// A named fact: its name, then its value at the line's end.
fn fact(p: &Pal, key: &'static str, name: &'static str, value: String) -> El {
    row()
        .key(key)
        .w_full()
        .h(LINE_H)
        .px(PAD)
        .gap(12.0)
        .center_y()
        .child(text(name).font(ROW_TEXT).color(p.muted))
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .justify_end()
                .child(text(value).font(ROW_TEXT).color(p.text).shrink().min_w(0.0).truncate_fade()),
        )
}

/// Something a model can do, checked when this one does it. Its glyph comes with the size that
/// draws it as heavy as the others: the icons are drawn on 14 pt and 16 pt grids.
fn ability(p: &Pal, key: &'static str, (glyph, size): (&'static Icon, f32), name: &'static str, has: bool) -> El {
    let state = if has { opencode_i18n::t!("model.details.supported") } else { opencode_i18n::t!("rune.model.details.unsupported") };
    let mark = if has { icon(&ic::CHECK, 16.0).color(p.icon) } else { icon(&ic::DASH, 16.0).color(p.icon_faint) };
    row()
        .key(key)
        .label(format!("{name}: {state}"))
        .w_full()
        .h(LINE_H)
        .px(PAD)
        .gap(8.0)
        .center_y()
        .child(
            row()
                .size(16.0, 16.0)
                .center()
                .child(icon(glyph, size).color(if has { p.icon_muted } else { p.icon_faint })),
        )
        .child(text(name).font(ROW_TEXT).color(if has { p.muted } else { p.faint }).grow(1.0).min_w(0.0).truncate_fade())
        .child(mark)
}
