//! UI for the model preset control and popover menu
//! (`packages/app/src/providers/models/preset-menu.tsx` and `preset-menu.css`, `opencode#69456`).

mod details;
mod rows;
mod sections;

use opencode_kit::model::{Model, effort_label};
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::popover as pop;
use opencode_ui::style::UI;
use rune::{Align, Color, El, KeyPlatform, Side, Spring, SpringPair, TextStyle, Transition, Tx, Vec2, col, el, icon, row, text};

use super::actions::ops as preset_ops;
use super::state::{Row, SpeedEvent, SpeedMenu, active_row_in, current_model, current_preset};
use super::{BOLT, CLOCK, Offer, Speed, bolts_of, maker_of, speed_name};
use crate::{Kind, PickerHost, menu};

const MENU_W: f32 = 415.0;
const LIST_MAX_H: f32 = 358.0;

const BUTTON: TextStyle = UI.lh(20.0);
pub(super) const HEADING: TextStyle = TextStyle::new(11.5, 510.0).lh(14.0).tracking(0.01).features("\"tnum\"");
pub(super) const SMALL: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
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

fn maker_icon(p: &Pal, pk: &crate::Pickers, model: &Model) -> El {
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

/// Composer trigger for the model preset menu (`ModelPresetControl`).
pub fn trigger<S: PickerHost>(s: &S, p: &Pal, chevron: bool) -> El {
    let open = s.pickers().open() == Some(Kind::Model);
    let sel = s.selection().model;
    let pk = s.pickers();
    let item = current_model(s).filter(|_| pk.is_model_available(&sel));
    let cur = item.and_then(|_| current_preset(s));
    let name = pk.model_name(&sel);
    let show_go = crate::go_badge::is_go(item.map_or(sel.provider.as_str(), Model::provider));
    let variant = cur.as_ref().and_then(|c| c.variant.as_deref());
    let speed = item.zip(cur.as_ref().and_then(|c| c.speed.as_deref()));
    let account = item.and_then(trigger_account);
    let has_trailing = variant.is_some() || speed.is_some() || (chevron && account.is_some());
    let mut current = name.trim().to_owned();
    let mut words = row().key("preset-trigger-words").shrink().min_w(0.0).gap(6.0).center_y();
    let name_el = text(name).key("model-name").font(BUTTON).color(p.text).shrink().truncate_fade();
    // Wrap without a gap so `words`'s 6 pt gap does not double `go_badge::BEFORE`.
    let name_el = if show_go {
        row()
            .key("model-go")
            .shrink()
            .min_w(0.0)
            .center_y()
            .child(name_el)
            .child(crate::go_badge::badge(p, chevron && !has_trailing))
    } else {
        name_el
    };
    words = words.child(name_el);
    if let Some(variant) = variant {
        let label = effort_label(variant);
        crate::view::push_label_part(&mut current, &label);
        words = words.child(text(label).key("preset-variant").font(BUTTON).color(effort_ink(p)));
    }
    if let Some((item, sp)) = speed {
        let offered = pk.speeds_for(&item.key);
        crate::view::push_label_part(&mut current, &speed_name(Some(sp)));
        words = words.child(speed_mark(p, sp, &offered));
    }
    // Fold the account with the chevron before the model name has to truncate.
    if chevron && let Some(account) = account {
        crate::view::push_label_part(&mut current, account);
        words = words
            .child(text("·").key("preset-account-dot").font(BUTTON).color(p.faint))
            .child(text(account).key("preset-account").font(BUTTON).color(p.faint).shrink().truncate_fade());
    }
    let button = crate::chrome::ghost_with(p, Kind::Model.key(), words, chevron, open);
    let mut button = crate::view::apply_trigger_label(button, Kind::Model.choose_label(), &current)
        .has_popup(if s.picker_uses_drawer(Kind::Model) {
            rune::HasPopup::Dialog
        } else {
            rune::HasPopup::Menu
        })
        .expanded(open)
        .motion(Spring::NONE)
        .preserve_focus_on_press(true);
    if open {
        button = button.fill(p.pressed).hover(Color::TRANSPARENT);
    } else if !opencode_ui::style::narrow() {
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
        tx.color_motion(Spring::NONE);
    })
}

/// Measured `[no_chevron, chevron]` width of the preset trigger for narrow toolbar folding.
pub fn trigger_label_w<S: PickerHost>(s: &S, measure: impl Fn(&str) -> f32) -> [f32; 2] {
    let sel = s.selection().model;
    let pk = s.pickers();
    let item = current_model(s).filter(|_| pk.is_model_available(&sel));
    let cur = item.and_then(|_| current_preset(s));
    let name = pk.model_name(&sel);
    let show_go = crate::go_badge::is_go(item.map_or(sel.provider.as_str(), Model::provider));
    let variant = cur.as_ref().and_then(|c| c.variant.as_deref());
    let speed = item.zip(cur.as_ref().and_then(|c| c.speed.as_deref()));
    let account = item.and_then(trigger_account);
    let mut w = measure(&name);
    if let Some(variant) = variant {
        w += 6.0 + measure(&effort_label(variant));
    }
    if let Some((item, speed)) = speed {
        w += 6.0 + SPEED_SIZE;
        if bolts_of(speed, &pk.speeds_for(&item.key)) > 1 {
            w += BOLT_OFFSET;
        }
    }
    let has_trailing_chev = variant.is_some() || speed.is_some() || account.is_some();
    let go_no = if show_go { crate::go_badge::room(false) } else { 0.0 };
    let go_chev = if show_go { crate::go_badge::room(!has_trailing_chev) } else { 0.0 };
    let full = account.map_or(w, |account| w + 6.0 + measure("·") + 6.0 + measure(account));
    [w + go_no, full + go_chev]
}

mod layer_ops {
    use opencode_ui::palette::Pal;
    use rune::{El, Side, Spring, Tx, el};
    use rune_knobs::Knobs;

    use super::super::state::{Entry, Row};
    use super::super::{Preset, Speed, tune};
    use super::sections;
    use crate::{PickerHost, menu};

    pub(super) struct ListSectionArgs<'a, 'b> {
        pub(super) query: &'a str,
        pub(super) entry_list: &'a [Entry<'b>],
        pub(super) active: Option<&'a Row<'b>>,
        pub(super) current: Option<&'a Preset>,
        pub(super) scroll_max_h: f32,
    }

    pub(super) struct SpeedSubmenuArgs<'a, 'b> {
        pub(super) row: &'a Row<'b>,
        pub(super) active_speeds: &'a [Speed],
        pub(super) sel_idx: usize,
        pub(super) menu_w: f32,
        pub(super) win_w: f32,
    }

    pub(super) trait LayerOps {
        fn knobs(&self) -> &Knobs;
        fn number_hints(&self) -> bool;
        fn presets_side(&self) -> Side;
        fn scrim(&self) -> El;
        fn search_header(&self, p: &Pal, active_desc: String) -> El;
        fn list_section(&self, p: &Pal, args: ListSectionArgs<'_, '_>) -> El;
        fn tune_bar(&self, p: &Pal, row: &Row<'_>, offered: &[Speed], menu_w: f32) -> El;
        fn wire_surface(&self, surface: El) -> El;
        fn speed_submenu(&self, p: &Pal, args: SpeedSubmenuArgs<'_, '_>) -> El;
    }

    const _: Option<&dyn LayerOps> = None;

    impl<S: PickerHost> LayerOps for S {
        fn knobs(&self) -> &Knobs { <S as PickerHost>::knobs(self) }
        fn number_hints(&self) -> bool { self.picker_number_hints() }
        fn presets_side(&self) -> Side { self.picker_presets_side() }
        fn scrim(&self) -> El {
            el().key("picker-presets-dismiss")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .focusable(false)
                .a11y_hidden()
                .on_press(|s: &mut S, tx: &mut Tx| {
                    tx.color_motion(Spring::NONE);
                    s.close_picker_with(menu::CloseReason::Outside, tx);
                })
        }
        fn search_header(&self, p: &Pal, active_desc: String) -> El {
            super::search_header::<S>(self, p, active_desc)
        }
        fn list_section(&self, p: &Pal, args: ListSectionArgs<'_, '_>) -> El {
            sections::list_section::<S>(
                self,
                p,
                args.query,
                args.entry_list,
                args.active,
                args.current,
                args.scroll_max_h,
            )
        }
        fn tune_bar(&self, p: &Pal, row: &Row<'_>, offered: &[Speed], menu_w: f32) -> El {
            tune::tune_bar::<S>(self, p, row, offered, menu_w)
        }
        fn wire_surface(&self, surface: El) -> El {
            surface.on_press(|_: &mut S| {})
        }
        fn speed_submenu(&self, p: &Pal, args: SpeedSubmenuArgs<'_, '_>) -> El {
            tune::speed_submenu::<S>(
                self,
                p,
                args.row,
                args.active_speeds,
                args.sel_idx,
                args.menu_w,
                args.win_w,
            )
        }
    }
}

#[inline(never)]
fn layer_inner(
    s: &dyn preset_ops::PresetOps,
    p: &Pal,
    host_type: std::any::TypeId,
    ops: &dyn layer_ops::LayerOps,
) -> Vec<El> {
    let scrim = ops.scrim().press_on_down().press_focuses_below();

    let [win_w, win_h] = rune::memo::layout_size("zoom").unwrap_or([1200.0, 800.0]);
    let menu_w = MENU_W.min((win_w - 16.0).max(280.0));
    let scroll_max_h = LIST_MAX_H.min(win_h * 0.5).max(120.0);

    let sel = s.selection();
    let inputs = (
        host_type,
        (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
        (opencode_i18n::locale().id(), opencode_i18n::direction() as u8),
        (
            opencode_ui::style::hover_none(),
            opencode_ui::style::touch_controls(),
            opencode_ui::scroller::device_scale().to_bits(),
            KeyPlatform::current(),
        ),
        (menu_w.to_bits(), scroll_max_h.to_bits()),
        (&sel.agent, &sel.model, sel.effort as u8),
        ops.number_hints(),
    );
    let mut open_submenu: Option<(Row<'_>, Vec<Speed>)> = None;
    // Memoize the clipped interior (leaving the outer `"model-presets"` surface and
    // `place_pinned` anchor outside so `tune` layout lookups keep finding `"model-presets"`).
    let inner = rune::region_with("model-presets-surface", inputs, || {
        let pk = s.pickers();
        let query = pk.search.text.trim();
        let entry_list = preset_ops::entries(s);
        let active = active_row_in(&entry_list, &pk.preset_menu.active);
        let current = preset_ops::current_preset(s);
        let active_speeds: Vec<Speed> = active
            .map(|r| pk.speeds_for(&r.model.key))
            .unwrap_or_default();

        // Keep text input focused while assistive tech follows the selected speed option.
        let active_desc = match pk.preset_menu.speed_menu {
            SpeedMenu::Open(index) if !active_speeds.is_empty() => super::ordered_speeds(&active_speeds)
                .get(index)
                .map(|speed| super::tune::option_key(speed.as_deref())),
            _ => active.map(|r| format!("model-presets-row-{}", r.id)),
        };
        let search_bar = ops.search_header(p, active_desc.unwrap_or_default());
        let list_body = ops.list_section(
            p,
            layer_ops::ListSectionArgs {
                query,
                entry_list: &entry_list,
                active,
                current: current.as_ref(),
                scroll_max_h,
            },
        );
        let tune = active
            .filter(|row| row.model.effort_levels().next().is_some() || !active_speeds.is_empty())
            .map(|row| ops.tune_bar(p, row, &active_speeds, menu_w));
        if pk.preset_menu.speed_menu.is_open()
            && let Some(row) = active
            && !active_speeds.is_empty()
        {
            open_submenu = Some((row.clone(), active_speeds));
        }

        // The clip goes on a child: on the surface it would clip its own elevation shadows and ring.
        col()
            .w_full()
            .shrink()
            .min_h(0.0)
            .clip_rounded(8.0)
            .child(search_bar)
            .child(list_body)
            .children(tune)
    });

    let surface = ops
        .wire_surface(
            col()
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
                .preserve_focus_on_press(true),
        )
        .child(inner);

    // One side for as long as it is open. Official's is Kobalte's `placement="top-start"` with
    // its default flip (`preset-menu.tsx:297`), which is plainly a bug here: on a new session
    // the short Favorites list fits above the composer and a search's longer one doesn't, so
    // the menu jumped over its trigger between two keystrokes.
    let preferred_side = ops.presets_side();
    let pinned_side = rune::memo::layout_size("zoom")
        .and_then(|window| {
            rune::memo::window_layout_with(Kind::Model.key(), move |trigger| {
                pop::pinned(preferred_side, trigger, window, 6.0).0
            })
        })
        .unwrap_or(preferred_side);
    let anchored = pop::place_pinned(ops.knobs(), surface, Kind::Model.key(), preferred_side, Align::Start, 6.0)
        .transition(model_popover_transition(pinned_side, Align::Start))
        .enter_in_instant();
    let mut out = vec![scrim, anchored];

    if let SpeedMenu::Open(sel_idx) = s.pickers().preset_menu.speed_menu {
        let resolved = open_submenu.or_else(|| {
            let entry_list = preset_ops::entries(s);
            let pk = s.pickers();
            let row = active_row_in(&entry_list, &pk.preset_menu.active)?.clone();
            let speeds = pk.speeds_for(&row.model.key);
            Some((row, speeds))
        });
        if let Some((row, active_speeds)) = resolved
            && !active_speeds.is_empty()
        {
            out.push(ops.speed_submenu(
                p,
                layer_ops::SpeedSubmenuArgs {
                    row: &row,
                    active_speeds: &active_speeds,
                    sel_idx,
                    menu_w,
                    win_w,
                },
            ));
        }
    }
    out.extend(details::card(s, p, win_w));
    out
}

/// Snappy open/close transition for the model preset popover: scales gently and lifts out from
/// the trigger edge (`0.22 s` slight-bounce open, `0.14 s` crisp close). Rune reduces this to a
/// short opacity fade when Reduce Motion is enabled.
fn model_popover_transition(side: Side, align: Align) -> Transition {
    if opencode_ui::style::settled_software() {
        return Transition::none();
    }
    let cross = match align {
        Align::Start => 0.0,
        Align::Center => 0.5,
        Align::End => 1.0,
    };
    let (way, anchor) = match side {
        Side::Top => (Vec2::new(0.0, 1.0), Vec2::new(cross, 1.0)),
        Side::Bottom => (Vec2::new(0.0, -1.0), Vec2::new(cross, 0.0)),
        Side::Left => (Vec2::new(1.0, 0.0), Vec2::new(1.0, cross)),
        Side::Right => (Vec2::new(-1.0, 0.0), Vec2::new(0.0, cross)),
    };
    let open = Transition::scale_anchor(0.91, anchor)
        .combined(Transition::offset(way.x * 10.0, way.y * 10.0));
    let close = Transition::scale_anchor(0.94, anchor)
        .combined(Transition::offset(way.x * 6.0, way.y * 6.0));
    Transition::asymmetric(open, close).springs(SpringPair::new(Spring::new(0.22, 0.14), Spring::new(0.14, 0.0)))
}

/// Full overlay layer: outside scrim, anchored preset popover, and optional speed submenu.
pub fn layer<S: PickerHost>(s: &S, p: &Pal) -> Vec<El> {
    layer_inner(s, p, std::any::TypeId::of::<S>(), s)
}

fn search_header<S: PickerHost>(s: &S, p: &Pal, active_desc: String) -> El {
    let placeholder = opencode_i18n::t!("dialog.model.search.placeholder");
    let field = pop::search_field(p, "model-presets-search", &s.pickers().search, placeholder)
        .label_static(placeholder)
        .active_descendant(active_desc)
        .pl(10.0)
        .on_edit(|s: &mut S| &mut s.pickers_mut().search)
        .on_input_change(|s: &mut S, tx: &mut Tx| {
            let pm = &mut *s.pickers_mut().preset_menu;
            pm.drag.cancel();
            pm.active.clear();
            pm.speed_menu.step(SpeedEvent::Close);
            super::details::dismiss(s.pickers_mut());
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

    let input = row()
        .key("model-presets-field")
        .grow(1.0)
        .min_w(0.0)
        .h(32.0)
        .pr(4.0)
        .radius(6.0)
        .fill(p.layer2)
        .box_shadow(Pal::ring_in(p.border_muted))
        .center_y()
        .preserve_focus_on_press(true)
        .child(field)
        .children(clear);
    row().w_full().pt(7.0).px(7.0).center_y().child(input)
}

/// A heading's key, by what it says (a list never says one thing twice), so it is the same
/// element when rows come and go above it and the list can be held by it (`Tx::keep_on_screen`).
pub(super) fn heading_key(label: &str) -> String {
    format!("preset-heading-{label}")
}

/// An offer as plain text in the theme's accent, beside the effort it shares a line with: a filled
/// pill read as a button, and its fixed green ignored the theme.
pub(super) fn offer_tag(p: &Pal, label: String) -> El {
    text(label).key("preset-offer").font(ROW_TEXT).color(p.accent)
}

/// A free model's name without the "Free" its offer tag already says ("Flint 1.1 Free" beside
/// "Free" read "free free"). A name that is only the word keeps it.
pub(super) fn offer_name<'a>(name: &'a str, offer: Option<&Offer>) -> &'a str {
    if !offer.is_some_and(|o| o.free) {
        return name;
    }
    let trimmed = name.trim_end();
    [" Free", "-Free", "(Free)"]
        .iter()
        .find_map(|suffix| crate::order::strip_ascii_suffix_ci(trimmed, suffix))
        .map(|stem| stem.trim_end_matches([' ', '-']))
        .filter(|stem| !stem.is_empty())
        .unwrap_or(name)
}
