//! UI for the experimental model preset control and popover menu
//! (`packages/app/src/providers/models/preset-menu.tsx` and `preset-menu.css`, `opencode#69456`).

use std::any::TypeId;
use std::hash::{Hash, Hasher};
use std::ops::Range;

use opencode_kit::model::{Model, effort_label};
use rune::{Align, Color, El, Side, Span, Spring, TextStyle, Transition, Tx, col, el, icon, rich, row, text};
use rune_theme_opencode::icons as ic;
use rustc_hash::FxHasher;

use super::actions::{choose_row, set_view, toggle_favorite_row};
use super::state::{
    Entry, PresetView, Row, RowKind, active_row, catalog_offers_speeds, current_model,
    current_preset, effective_view, entries, row_offer,
};
use super::{
    BOLT, CLOCK, Offer, STAR, STAR_FILLED, Speed, bolts_of, maker_of, offer_label, same_preset,
    speed_name, speed_query,
};
use crate::palette::{Elevate as _, Pal};
use crate::pickers::{Kind, PickerHost, menu};
use crate::popover as pop;
use crate::style::UI;

const MENU_W: f32 = 440.0;
const LIST_MAX_H: f32 = 344.0;
const PRESET_ROW_H: f32 = 30.0;
const PRESET_BANNER_EST_H: f32 = 34.0;

const BUTTON: TextStyle = UI.lh(20.0);
pub(super) const HEADING: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0).tracking(0.01).features("\"tnum\"");
const COUNT: TextStyle = TextStyle::new(11.0, 500.0).lh(14.0).features("\"tnum\"");
const KEY_SLOT: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0).features("\"tnum\"");
pub(super) const SMALL: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
pub(super) const SMALL_MED: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);
const PROMO: TextStyle = TextStyle::new(11.0, 560.0).lh(14.0);
const PROMO_FREE: TextStyle = TextStyle::new(11.0, 600.0).lh(14.0);
pub(super) const ROW_TEXT: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0);
/// A space between two words of [`SMALL`] text laid out as separate elements.
const NOTE_WORD_GAP: f32 = 3.0;

pub(super) fn mod_label() -> &'static str {
    if cfg!(target_os = "macos") { "⌘" } else { "Ctrl" }
}

pub(super) fn alt_label() -> &'static str {
    if cfg!(target_os = "macos") { "⌥" } else { "Alt" }
}

pub(super) fn keys_label(parts: &[&str]) -> String {
    if cfg!(target_os = "macos") {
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
        .size(16.0, 16.0)
        .center()
        .child(icon(glyph, 16.0).color(p.icon_muted))
}

pub(super) fn speed_icon(speed: Option<&str>, offered: &[Speed], color: Color) -> El {
    let Some(speed) = speed else {
        return el().size(14.0, 14.0);
    };
    let bolts = bolts_of(speed, offered);
    if bolts == 0 {
        icon(&CLOCK, 14.0).color(color)
    } else if bolts > 1 {
        row()
            .key("speed-bolts")
            .center_y()
            .child(icon(&BOLT, 14.0).color(color))
            .child(icon(&BOLT, 14.0).color(color).ml(-5.0))
    } else {
        icon(&BOLT, 14.0).color(color)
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
        .child(speed_icon(Some(speed), offered, p.icon_muted))
}

/// Composer trigger for the experimental model preset menu (`ModelPresetControl`).
pub fn trigger<S: PickerHost>(s: &S, p: &Pal, chevron: bool) -> El {
    let open = s.pickers().open() == Some(Kind::Model);
    let cur = current_preset(s);
    let item = current_model(s);
    let pk = s.pickers();
    let name = item
        .map(|m| m.name.to_string())
        .unwrap_or_else(|| opencode_i18n::t!("dialog.model.select.title").to_owned());
    let mut words = row().key("preset-trigger-words").shrink().min_w(0.0).gap(6.0).center_y();
    words = words.child(text(name).key("model-name").font(BUTTON).color(p.muted).shrink().truncate_fade());
    if let Some(variant) = cur.as_ref().and_then(|c| c.variant.as_deref()) {
        words = words.child(text(effort_label(variant)).key("preset-variant").font(BUTTON).color(p.faint));
    }
    if let (Some(item), Some(sp)) = (item, cur.as_ref().and_then(|c| c.speed.as_deref())) {
        let offered = pk.speeds_for(&item.key);
        words = words.child(speed_mark(p, sp, &offered));
    }
    let body = match item {
        Some(item) => row()
            .key("preset-trigger-body")
            .shrink()
            .min_w(0.0)
            .gap(6.0)
            .center_y()
            .child(maker_icon(p, pk, item))
            .child(words),
        None => words,
    };
    let caret = crate::pickers::view::caret_for(s.knobs(), Kind::Model, chevron);
    let mut button = crate::composer::ghost_caret(p, Kind::Model.key(), body, caret, open)
        .label_static(Kind::Model.choose_label())
        .expanded(open)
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
    let cur = current_preset(s);
    let item = current_model(s);
    let name = item
        .map(|m| m.name.as_ref())
        .unwrap_or_else(|| opencode_i18n::t!("dialog.model.select.title"));
    let mut w = measure(name);
    if item.is_some() {
        w += 16.0 + 6.0;
    }
    if let Some(variant) = cur.as_ref().and_then(|c| c.variant.as_deref()) {
        w += 6.0 + measure(&effort_label(variant));
    }
    if cur.as_ref().and_then(|c| c.speed.as_deref()).is_some() {
        w += 6.0 + 16.0;
    }
    [w, w]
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
    // One list (`super::list`): no views to switch between, and every row shows its star.
    let single = s.picker_presets_single_list();
    let query = pk.search.text.trim();
    let entry_list = entries(s);
    let row_count = entry_list.iter().filter(|e| matches!(e, Entry::Row { .. })).count();
    let active = active_row(s);
    let current = current_preset(s);
    let has_any_speeds = catalog_offers_speeds(pk);
    let active_speeds: Vec<Speed> = active
        .as_ref()
        .map(|r| pk.speeds_for(&r.model.key))
        .unwrap_or_default();

    let search_bar = search_header::<S>(s, p, view, single, query, row_count, active.as_ref().map(|r| r.id.as_str()));
    let list_body = list_section::<S>(s, p, view, single, query, &entry_list, active.as_ref(), current.as_ref(), scroll_max_h);
    let tune = active
        .as_ref()
        .map(|row| super::tune::tune_bar::<S>(s, p, row, has_any_speeds, &active_speeds));
    let hints = super::tune::hints_footer(p, view, single, active.as_ref(), !active_speeds.is_empty());

    let surface = col()
        .key("model-presets")
        .role("menu")
        .label_static(opencode_i18n::t!("model.presets.label"))
        .w(menu_w)
        .radius(8.0)
        .fill(p.layer1)
        .elevate(p.floating)
        .clip_rounded(8.0)
        .transition(Transition::none())
        .motion(Spring::NONE)
        .instant_changes()
        .preserve_focus_on_press(true)
        .on_press(|_: &mut S| {})
        .child(search_bar)
        .child(rune::hairline(p.border_muted).w_full())
        .child(list_body)
        .children(tune)
        .child(hints);

    let anchored = pop::place(s.knobs(), surface, Kind::Model.key(), Side::Top, Align::Start, 6.0);
    let mut out = vec![scrim, anchored];

    if let (Some(sel_idx), Some(row)) = (pk.preset_menu.speeds_open, active.as_ref())
        && active_speeds.len() >= 2
    {
        out.push(super::tune::speed_submenu::<S>(s, p, row, &active_speeds, sel_idx));
    }
    out
}

fn search_header<S: PickerHost>(
    s: &S,
    p: &Pal,
    view: PresetView,
    single: bool,
    query: &str,
    row_count: usize,
    active_id: Option<&str>,
) -> El {
    let placeholder = if view == PresetView::All && !single {
        opencode_i18n::t!("model.presets.searchAll")
    } else {
        opencode_i18n::t!("dialog.model.search.placeholder")
    };
    let active_desc = active_id.map(|id| format!("model-presets-row-{id}")).unwrap_or_default();
    let field = pop::search_field(p, "model-presets-search", &s.pickers().search, placeholder)
        .label_static(opencode_i18n::t!("dialog.model.search.placeholder"))
        .active_descendant(active_desc)
        .pl(12.0)
        .on_edit(|s: &mut S| &mut s.pickers_mut().search)
        .on_input_change(|s: &mut S, tx: &mut Tx| {
            let pm = &mut s.pickers_mut().preset_menu;
            pm.active.clear();
            pm.speeds_open = None;
            tx.scroll_to_y("model-presets-scroll", 0.0);
        })
        .on_input_key(|s: &mut S, ev, tx| super::keys::handle(s, ev, tx));

    let count = (!query.is_empty()).then(|| {
        let label = opencode_i18n::plural!("model.presets.count", row_count);
        text(label).key("model-presets-count").font(COUNT).color(p.faint)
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

    row()
        .key("model-presets-field")
        .w_full()
        .h(40.0)
        .pr(6.0)
        .gap(8.0)
        .center_y()
        .preserve_focus_on_press(true)
        .child(field)
        .children(count)
        .children((!single).then_some(views))
}

#[allow(clippy::too_many_arguments)]
fn list_section<S: PickerHost>(
    s: &S,
    p: &Pal,
    view: PresetView,
    single: bool,
    query: &str,
    entry_list: &[Entry<'_>],
    active: Option<&Row<'_>>,
    current: Option<&super::Preset>,
    max_h: f32,
) -> El {
    let pk = s.pickers();
    let (_, speed_rest) = speed_query(query);
    let highlight_q = if speed_rest.is_empty() { query } else { speed_rest.as_str() };
    let mut body = col()
        .key("model-presets-list")
        .role("listbox")
        .label_static(opencode_i18n::t!("model.presets.label"))
        .w_full()
        .padding(4.0);

    if entry_list.is_empty() {
        body = body.child(
            row()
                .key("model-presets-empty")
                .w_full()
                .px(10.0)
                .py(7.0)
                .child(text(opencode_i18n::t!("dialog.model.empty")).font(ROW_TEXT).color(p.faint)),
        );
    } else {
        let mut total_h = 8.0_f32;
        for (idx, entry) in entry_list.iter().enumerate() {
            total_h += match entry {
                Entry::Heading { .. } => if idx == 0 { 24.0 } else { 30.0 },
                Entry::Row { .. } => PRESET_ROW_H,
                Entry::Moved | Entry::Found { .. } | Entry::Offered { .. } => PRESET_BANNER_EST_H,
            };
        }
        let window = pop::ViewportWindow::read("model-presets-scroll", "model-presets-list", max_h)
            .clamped(total_h, max_h);
        let mut y = 4.0_f32;
        let mut skipped: Option<(usize, usize)> = None;
        let flush_gap = |body: El, skipped: &mut Option<(usize, usize)>| -> El {
            if let Some((first, count)) = skipped.take() {
                body.child(
                    el().key(format!("preset-gap-{first}"))
                        .w_full()
                        .h(count as f32 * PRESET_ROW_H)
                        .transition(Transition::none()),
                )
            } else {
                body
            }
        };
        for (idx, entry) in entry_list.iter().enumerate() {
            match entry {
                Entry::Row { row: r, number, host } => {
                    let is_active = active.is_some_and(|a| a.id == r.id);
                    let is_cur = same_preset(Some(&r.preset), current);
                    if is_active || is_cur || window.contains(y, PRESET_ROW_H) {
                        body = flush_gap(body, &mut skipped);
                        let offered = if r.preset.speed.is_some() { pk.speeds_for(&r.model.key) } else { Vec::new() };
                        let offer = row_offer(pk, r.model, r.preset.speed.as_deref());
                        let show_effort = !r.is_offer_row()
                            && (matches!(r.kind, RowKind::Preset(_)) || r.preset.variant.is_some() || is_cur);
                        body = body.child(memo_preset_row::<S>(
                            p,
                            pk,
                            r,
                            *number,
                            host.as_deref(),
                            view,
                            single,
                            is_active,
                            is_cur,
                            highlight_q,
                            show_effort,
                            &offered,
                            offer.as_ref(),
                        ));
                    } else {
                        match &mut skipped {
                            Some((_, count)) => *count += 1,
                            None => skipped = Some((idx, 1)),
                        }
                    }
                    y += PRESET_ROW_H;
                }
                Entry::Heading { label, count } => {
                    body = flush_gap(body, &mut skipped);
                    let h = if idx == 0 { 24.0 } else { 30.0 };
                    body = body.child(
                        row()
                            .key(heading_key(label))
                            .w_full()
                            .h(h)
                            .px(10.0)
                            .pb(4.0)
                            .gap(8.0)
                            .items_end()
                            .justify_between()
                            .child(text(label.clone()).font(HEADING).color(p.faint).truncate_fade().shrink().min_w(0.0))
                            .children(count.map(|n| text(n.to_string()).font(HEADING).color(p.icon_faint))),
                    );
                    y += h;
                }
                Entry::Moved => {
                    body = flush_gap(body, &mut skipped);
                    let note = opencode_i18n::t!("model.presets.speeds.note");
                    let kbd = super::tune::kbd_chip(p, &keys_label(&[alt_label(), "F"]));
                    let dismiss = el()
                        .key("model-presets-dismiss")
                        .role("button")
                        .label_static(opencode_i18n::t!("common.dismiss"))
                        .tab_index(-1)
                        .preserve_focus_on_press(true)
                        .size(20.0, 20.0)
                        .radius(4.0)
                        .center()
                        .hover(p.hover)
                        .child(icon(&ic::CLOSE, 14.0).color(p.icon_muted))
                        .on_press(|s: &mut S, tx: &mut Tx| {
                            tx.instant();
                            s.pickers_mut().presets_store.note_speeds();
                        });
                    body = body.child(
                        row()
                            .key("model-presets-moved")
                            .w_full()
                            .min_h(30.0)
                            .mb(4.0)
                            .pl(10.0)
                            .pr(4.0)
                            .py(6.0)
                            .gap(8.0)
                            .center_y()
                            .radius(5.0)
                            .fill(p.hover)
                            .child(icon(&BOLT, 16.0).color(p.icon_muted))
                            // The note wraps in the room between its icon and its close button, as
                            // Desktop's does (`min-w-0 flex-1` on a wrapping span): on one line it ran
                            // under its keycap and pushed the close button out of the menu. Its
                            // sentence ends in the keycap ("… Pick a model, then ⌥F"), so the keycap
                            // wraps with the words. A language without spaces is one word here, which
                            // wraps inside itself.
                            .child(
                                row()
                                    .key("model-presets-moved-words")
                                    .label_static(note)
                                    .grow(1.0)
                                    .min_w(0.0)
                                    .flex_wrap()
                                    .gaps(0.0, NOTE_WORD_GAP)
                                    .center_y()
                                    .children(note.split_whitespace().map(|word| {
                                        text(word.to_owned()).font(SMALL).color(p.muted).wrap().shrink().min_w(0.0)
                                    }))
                                    .child(kbd),
                            )
                            .child(dismiss),
                    );
                    y += PRESET_BANNER_EST_H;
                }
                Entry::Found { speed, count } => {
                    body = flush_gap(body, &mut skipped);
                    let sp_icon = if speed == "flex" || speed == "standby" { &CLOCK } else { &BOLT };
                    let sp_name = speed_name(Some(speed));
                    let msg = if *count > 0 {
                        opencode_i18n::plural!("model.presets.speeds.found", *count, speed = sp_name)
                    } else {
                        opencode_i18n::t!("model.presets.speeds.none", speed = sp_name)
                    };
                    body = body.child(note_banner(p, "model-presets-found", sp_icon, msg));
                    y += PRESET_BANNER_EST_H;
                }
                Entry::Offered { free, count } => {
                    body = flush_gap(body, &mut skipped);
                    let msg = if *count > 0 {
                        if *free {
                            opencode_i18n::plural!("model.presets.offers.free", *count)
                        } else {
                            opencode_i18n::plural!("model.presets.offers.any", *count)
                        }
                    } else {
                        opencode_i18n::t!("model.presets.offers.none").to_owned()
                    };
                    body = body.child(note_banner(p, "model-presets-offered", &STAR, msg));
                    y += PRESET_BANNER_EST_H;
                }
            }
        }
        body = flush_gap(body, &mut skipped);
    }

    // Opt out of GPU pose-only scroll so `window_layout_with` wakes on band crossings.
    let viewport = col().w_full().max_h(max_h).shrink().min_h(0.0).on_scroll_offset(|_| {});
    crate::scroller::scroller("model-presets-scroll").hidden(viewport, body)
}

/// A heading's key, by what it says (a list never says one thing twice), so it is the same
/// element when rows come and go above it and the list can be held by it (`Tx::keep_on_screen`).
pub(super) fn heading_key(label: &str) -> String {
    format!("preset-heading-{label}")
}

fn note_banner(p: &Pal, key: &'static str, glyph: &'static rune::Icon, msg: String) -> El {
    row()
        .key(key)
        .w_full()
        .min_h(30.0)
        .mb(4.0)
        .px(10.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .radius(5.0)
        .fill(p.hover)
        .child(icon(glyph, 16.0).color(p.icon_muted))
        .child(text(msg).font(SMALL).color(p.muted).wrap().grow(1.0).min_w(0.0))
}

#[allow(clippy::too_many_arguments)]
fn memo_preset_row<S: PickerHost>(
    p: &Pal,
    pk: &crate::pickers::Pickers,
    r: &Row<'_>,
    number: Option<usize>,
    host: Option<&str>,
    view: PresetView,
    single: bool,
    is_active: bool,
    is_cur: bool,
    query: &str,
    show_effort: bool,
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
        preset_row::<S>(p, pk, r, number, host, view, single, is_active, is_cur, mark, show_effort, offered, offer)
    })
}

#[allow(clippy::too_many_arguments)]
fn preset_row<S: PickerHost>(
    p: &Pal,
    pk: &crate::pickers::Pickers,
    r: &Row<'_>,
    number: Option<usize>,
    host: Option<&str>,
    view: PresetView,
    single: bool,
    is_active: bool,
    is_cur: bool,
    mark: Option<Range<usize>>,
    show_effort: bool,
    offered: &[Speed],
    offer: Option<&Offer>,
) -> El {
    let is_preset = matches!(r.kind, RowKind::Preset(_));
    let key_str = number.map(|n| keys_label(&[mod_label(), &n.to_string()])).unwrap_or_default();
    let key_slot = row()
        .key("preset-key")
        .w(26.0)
        .center()
        .child(text(key_str).font(KEY_SLOT).color(p.faint));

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
        .role("option")
        .checked(is_cur)
        .w_full()
        .h(30.0)
        .pl(8.0)
        .pr(10.0)
        .gap(10.0)
        .center_y()
        .radius(5.0)
        .hover_group()
        .preserve_focus_on_press(true)
        .fill(if is_active { p.pressed } else { Color::TRANSPARENT })
        .child(key_slot)
        .child(maker_icon(p, pk, r.model))
        .child(name_group)
        .children(host_el)
        .child(star_btn)
        .child(check_slot)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            choose_row(s, &row_id, tx);
        });
    if !is_active {
        line = line.hover(p.hover);
    }
    line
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

