//! UI for the experimental model preset control and popover menu
//! (`packages/app/src/providers/models/preset-menu.tsx` and `preset-menu.css`, `opencode#69456`).

mod rows;
mod sections;

use opencode_kit::model::{Model, effort_label};
use rune::{Align, Color, El, KeyPlatform, Spring, TextStyle, Transition, Tx, col, el, icon, row, text};

use super::actions::set_view;
use super::state::{
    PresetView, SpeedEvent, SpeedMenu, active_row, current_model, current_preset, effective_view, entries,
};
use super::{BOLT, CLOCK, Offer, Speed, bolts_of, maker_of, offer_label, speed_name};
use crate::palette::{Elevate as _, Pal};
use crate::pickers::{Kind, PickerHost, menu};
use crate::popover as pop;
use crate::style::UI;

const MENU_W: f32 = 415.0;
const LIST_MAX_H: f32 = 358.0;

const BUTTON: TextStyle = UI.lh(20.0);
pub(super) const HEADING: TextStyle = TextStyle::new(11.5, 510.0).lh(14.0).tracking(0.01).features("\"tnum\"");
pub(super) const SMALL: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
pub(super) const SMALL_MED: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);
const PROMO: TextStyle = TextStyle::new(11.0, 560.0).lh(14.0);
const PROMO_FREE: TextStyle = TextStyle::new(11.0, 600.0).lh(14.0);
pub(super) const ROW_TEXT: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0);

fn effort_ink(p: &Pal) -> Color {
    if p.dark && !p.forced && !p.readable { p.muted.mix(p.faint, 0.25) } else { p.muted }
}

pub(super) fn mod_label() -> &'static str {
    if KeyPlatform::current() == KeyPlatform::Mac { "⌘" } else { "Ctrl" }
}

pub(super) fn alt_label() -> &'static str {
    if KeyPlatform::current() == KeyPlatform::Mac { "⌥" } else { "Alt" }
}

pub(super) fn keys_label(parts: &[&str]) -> String {
    if KeyPlatform::current() == KeyPlatform::Mac {
        parts.concat()
    } else {
        parts.join("+")
    }
}

fn maker_icon(p: &Pal, pk: &crate::pickers::Pickers, model: &Model) -> El {
    let fam = pk.catalog.models.family(&model.key);
    // Claude Agent lists Claude Code's own ids, an alias ("fable") or a full id
    // ("claude-fable-5"), and gives no family but Haiku's (`claude-agent/provider.ts`). So only
    // its full ids named their maker and its aliases fell back to the provider's mark: Fable 5.2
    // wore Claude's logo beside a Fable 5 wearing Anthropic's. Every model it serves is
    // Anthropic's. Desktop's `makerOf` has the same gap, which is plainly a bug: the icon is the
    // maker's "so a model looks the same whichever provider serves it".
    let glyph = maker_of(model.id(), fam)
        .or_else(|| (model.provider() == "claude-agent").then_some("anthropic"))
        .and_then(|maker| opencode_ui::provider_mark::icon_for(maker, None, None))
        .unwrap_or_else(|| opencode_ui::provider_mark::mark(&model.key));
    el().key("preset-icon")
        .size(14.0, 14.0)
        .center()
        .child(icon(glyph, 14.0).color(p.icon_muted))
}

const SPEED_SIZE: f32 = 11.0;
const BOLT_OFFSET: f32 = 8.0;

// The composer, picker rows, tuning button and price menu all use this same mark.
pub(super) fn speed_icon(p: &Pal, bolts: u8) -> El {
    let bolt = || icon(&BOLT, SPEED_SIZE).color(p.text);
    match bolts {
        0 => icon(&CLOCK, SPEED_SIZE).color(p.text),
        1 => bolt(),
        _ => row()
            .key("speed-bolts")
            .center_y()
            .child(bolt())
            .child(bolt().ml(BOLT_OFFSET - SPEED_SIZE)),
    }
}

fn speed_mark(p: &Pal, speed: &str, offered: &[Speed]) -> El {
    let title = speed_name(Some(speed));
    row()
        .key("speed-mark")
        .center_y()
        .help(title.clone())
        .help_above()
        .label(title)
        .child(speed_icon(p, bolts_of(speed, offered)))
}

// Match the serving provider, since the same Claude model can also come from Console or Go.
fn trigger_account(model: &Model) -> Option<&'static str> {
    (model.provider() == "claude-agent").then_some("Claude Agent")
}

/// Composer trigger for the experimental model preset menu (`ModelPresetControl`).
pub fn trigger<S: PickerHost>(s: &S, p: &Pal, chevron: bool) -> El {
    let open = s.pickers().open() == Some(Kind::Model);
    let sel = s.selection().model;
    let pk = s.pickers();
    let item = current_model(s).filter(|_| pk.is_model_available(&sel));
    let cur = item.and_then(|_| current_preset(s));
    let name = pk.model_name(&sel);
    let mut current = name.trim().to_owned();
    let mut words = row().key("preset-trigger-words").shrink().min_w(0.0).gap(6.0).center_y();
    words = words.child(text(name).key("model-name").font(BUTTON).color(p.text).shrink().truncate_fade());
    if let Some(variant) = cur.as_ref().and_then(|c| c.variant.as_deref()) {
        let label = effort_label(variant);
        crate::pickers::view::push_label_part(&mut current, &label);
        words = words.child(text(label).key("preset-variant").font(BUTTON).color(effort_ink(p)));
    }
    if let (Some(item), Some(sp)) = (item, cur.as_ref().and_then(|c| c.speed.as_deref())) {
        let offered = pk.speeds_for(&item.key);
        crate::pickers::view::push_label_part(&mut current, &speed_name(Some(sp)));
        words = words.child(speed_mark(p, sp, &offered));
    }
    // Fold the account with the chevron before the model name has to truncate.
    if chevron && let Some(account) = item.and_then(trigger_account) {
        crate::pickers::view::push_label_part(&mut current, account);
        words = words
            .child(text("·").key("preset-account-dot").font(BUTTON).color(p.faint))
            .child(text(account).key("preset-account").font(BUTTON).color(p.faint).shrink().truncate_fade());
    }
    let button = crate::composer::ghost_with(p, Kind::Model.key(), words, chevron, open);
    let mut button = crate::pickers::view::apply_trigger_label(button, Kind::Model.choose_label(), &current)
        .expanded(open)
        .fill(p.hover)
        .box_shadow(Pal::ring_in(p.border_muted))
        .motion(Spring::NONE)
        .preserve_focus_on_press(true);
    if open {
        button = button.fill(p.pressed).hover(Color::TRANSPARENT);
    } else if !crate::style::narrow() {
        button = button
            .help(Kind::Model.choose_label())
            .help_above()
            .help_keys(opencode_ui::keymap::Bind::Model.keycaps());
    }
    button.on_press(|s: &mut S, tx: &mut Tx| {
        let pointer = !tx.by_keys() && !tx.focus_visible() && tx.focused() == Some(Kind::Model.key());
        let gesture = if pointer {
            menu::Gesture::Pointer
        } else {
            menu::Gesture::Keyboard(menu::EntryFocus::First)
        };
        s.open_picker_with(Kind::Model, gesture, tx);
        tx.instant();
    })
}

/// Measured `[no_chevron, chevron]` width of the preset trigger for narrow toolbar folding.
pub fn trigger_label_w<S: PickerHost>(s: &S, measure: impl Fn(&str) -> f32) -> [f32; 2] {
    let sel = s.selection().model;
    let pk = s.pickers();
    let item = current_model(s).filter(|_| pk.is_model_available(&sel));
    let cur = item.and_then(|_| current_preset(s));
    let name = pk.model_name(&sel);
    let mut w = measure(&name);
    if let Some(variant) = cur.as_ref().and_then(|c| c.variant.as_deref()) {
        w += 6.0 + measure(&effort_label(variant));
    }
    if let (Some(item), Some(speed)) = (item, cur.as_ref().and_then(|c| c.speed.as_deref())) {
        w += 6.0 + SPEED_SIZE;
        if bolts_of(speed, &pk.speeds_for(&item.key)) > 1 {
            w += BOLT_OFFSET;
        }
    }
    let full = item.and_then(trigger_account).map_or(w, |account| w + 6.0 + measure("·") + 6.0 + measure(account));
    [w, full]
}

/// Full overlay layer: outside scrim, anchored preset popover, and optional speed submenu.
pub fn layer<S: PickerHost>(s: &S, p: &Pal) -> Vec<El> {
    let scrim = pop::scrim::<S>("picker-presets-dismiss", |s: &mut S, tx| {
        s.close_picker_with(menu::CloseReason::Outside, tx);
    })
    .press_on_down()
    .press_focuses_below();

    let win_h = rune::memo::layout_with("zoom", |r| r[3]).unwrap_or(800.0);
    let win_w = rune::memo::layout_with("zoom", |r| r[2]).unwrap_or(1200.0);
    let menu_w = MENU_W.min((win_w - 16.0).max(280.0));
    let scroll_max_h = LIST_MAX_H.min(win_h * 0.5).max(120.0);

    let pk = s.pickers();
    let view = effective_view(pk);
    // One list (`super::list`): no views to switch between.
    let single = s.picker_presets_single_list();
    let query = pk.search.text.trim();
    let entry_list = entries(s);
    let active = active_row(s);
    let current = current_preset(s);
    let active_speeds: Vec<Speed> = active
        .as_ref()
        .map(|r| pk.speeds_for(&r.model.key))
        .unwrap_or_default();

    // Keep text input focused while assistive tech follows the selected speed option.
    let active_desc = match pk.preset_menu.speed_menu {
        SpeedMenu::Open(index) if !active_speeds.is_empty() => super::ordered_speeds(&active_speeds)
            .get(index)
            .map(|speed| super::tune::option_key(speed.as_deref())),
        _ => active.as_ref().map(|r| format!("model-presets-row-{}", r.id)),
    };
    let search_bar = search_header::<S>(s, p, view, single, active_desc.unwrap_or_default());
    let list_body = sections::list_section::<S>(s, p, view, query, &entry_list, active.as_ref(), current.as_ref(), scroll_max_h);
    let tune = active
        .as_ref()
        .filter(|row| row.model.effort_levels().next().is_some() || !active_speeds.is_empty())
        .map(|row| super::tune::tune_bar::<S>(s, p, row, &active_speeds, menu_w));

    // The clip goes on a child: on the surface it would clip its own elevation shadows and ring.
    let inner = col()
        .w_full()
        .shrink()
        .min_h(0.0)
        .clip_rounded(8.0)
        .child(search_bar)
        .child(list_body)
        .children(tune);

    let surface = col()
        .key("model-presets")
        .role("menu")
        .label_static(opencode_i18n::t!("model.presets.label"))
        .w(menu_w)
        .radius(8.0)
        .fill(p.layer1)
        .elevate(p.floating)
        .transition(Transition::none())
        .motion(Spring::NONE)
        .instant_changes()
        .preserve_focus_on_press(true)
        .on_press(|_: &mut S| {})
        .child(inner);

    // One side for as long as it is open. Official's is Kobalte's `placement="top-start"` with
    // its default flip (`preset-menu.tsx:297`), which is plainly a bug here: on a new session
    // the short Favorites list fits above the composer and a search's longer one doesn't, so
    // the menu jumped over its trigger between two keystrokes.
    // Inline aligns with the model button but clears the entire draft when there is
    // room. Keep the trigger as the fallback for a tall composer or a short window.
    let side = s.picker_presets_side();
    let gap = match (rune::memo::window_layout("composer"), rune::memo::window_layout(Kind::Model.key())) {
        (Some([_, top, _, height]), Some([_, y, _, h])) if y >= top && y + h <= top + height + 1.0 => {
            let inset = match side {
                rune::Side::Top if top >= pop::MIN_ROOM + 16.0 => y - top,
                rune::Side::Bottom if win_h - top - height >= pop::MIN_ROOM + 16.0 => top + height - y - h,
                _ => 0.0,
            };
            7.0 + inset.max(0.0)
        }
        _ => 6.0,
    };
    let anchored = pop::place_pinned(s.knobs(), surface, Kind::Model.key(), side, Align::Start, gap);
    let mut out = vec![scrim, anchored];

    if let (SpeedMenu::Open(sel_idx), Some(row)) = (pk.preset_menu.speed_menu, active.as_ref())
        && !active_speeds.is_empty()
    {
        out.push(super::tune::speed_submenu::<S>(s, p, row, &active_speeds, sel_idx, menu_w, win_w));
    }
    out
}

fn search_header<S: PickerHost>(
    s: &S,
    p: &Pal,
    view: PresetView,
    single: bool,
    active_desc: String,
) -> El {
    let placeholder = if view == PresetView::All && !single {
        opencode_i18n::t!("model.presets.searchAll")
    } else {
        opencode_i18n::t!("dialog.model.search.placeholder")
    };
    let field = pop::search_field(p, "model-presets-search", &s.pickers().search, placeholder)
        .label_static(opencode_i18n::t!("dialog.model.search.placeholder"))
        .active_descendant(active_desc)
        .pl(10.0)
        .on_edit(|s: &mut S| &mut s.pickers_mut().search)
        .on_input_change(|s: &mut S, tx: &mut Tx| {
            let pm = &mut s.pickers_mut().preset_menu;
            pm.drag.cancel();
            pm.active.clear();
            pm.speed_menu.step(SpeedEvent::Close);
            tx.scroll_to_y("model-presets-scroll", 0.0);
        })
        .on_input_key(|s: &mut S, ev, tx| s.picker_key(ev, tx));

    let clear = (!s.pickers().search.text.is_empty()).then(|| {
        pop::search_button::<S>(
            p, "model-presets-clear", &rune_theme_opencode::icons::CLOSE,
            opencode_i18n::t!("common.clear"),
            |s, tx| super::keys::clear_search(s.pickers_mut(), tx),
        )
        .tab_index(-1)
        .preserve_focus_on_press(true)
    });

    let tab_btn = |key: &'static str, label: &'static str, target: PresetView| {
        let on = view == target;
        let b = row()
            .key(key)
            .role("button")
            .label_static(label)
            .checked(on)
            .tab_index(-1)
            .preserve_focus_on_press(true)
            .px(10.0)
            .py(3.0)
            .radius(4.0)
            .center()
            .fill(if on { p.layer2 } else { Color::TRANSPARENT })
            .child(text(label).font(SMALL_MED).color(if on { p.text } else { p.faint }))
            .on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                set_view(s, target, tx);
            });
        if on { b } else { b.hover(p.hover) }
    };

    let views = row()
        .key("model-presets-views")
        .role("group")
        .label_static(opencode_i18n::t!("model.presets.view"))
        .gap(2.0)
        .padding(2.0)
        .radius(6.0)
        .fill(p.bg_base)
        .box_shadow(Pal::ring_in(p.border_muted))
        .child(tab_btn("view-presets", opencode_i18n::t!("model.presets.view.presets"), PresetView::Presets))
        .child(tab_btn("view-all", opencode_i18n::t!("model.presets.view.all"), PresetView::All));

    let input = row()
        .key("model-presets-field")
        .grow(1.0)
        .min_w(0.0)
        .h(32.0)
        .pr(4.0)
        .radius(6.0)
        .fill(p.bg_base)
        .box_shadow(Pal::ring_in(p.border_muted))
        .center_y()
        .preserve_focus_on_press(true)
        .child(field)
        .children(clear);
    row().w_full().pt(7.0).px(7.0).gap(6.0).center_y()
        .child(input)
        .children((!single).then_some(views))
}

/// A heading's key, by what it says (a list never says one thing twice), so it is the same
/// element when rows come and go above it and the list can be held by it (`Tx::keep_on_screen`).
pub(super) fn heading_key(label: &str) -> String {
    format!("preset-heading-{label}")
}

pub(super) fn promo_pill(p: &Pal, offer: &Offer) -> El {
    let label = offer_label(offer);
    let (bg, fg, font) = if offer.free {
        (p.diff_add, p.v2.text_inverse, PROMO_FREE)
    } else {
        (p.diff_add.alpha(0.12), p.diff_add, PROMO)
    };
    row()
        .key("preset-promo")
        .h(18.0)
        .px(6.0)
        .radius(9.0)
        .center()
        .fill(bg)
        .child(text(label).font(font).color(fg))
}
