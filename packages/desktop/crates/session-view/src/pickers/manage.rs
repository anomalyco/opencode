//! Manage models, the model list's sliders button (Desktop's `DialogManageModels`,
//! `providers/models/manage.tsx`, `manage.css`): every model the server lists, by provider, each
//! with a switch that shows or hides it in the list, and one per provider for all of its models.
//! The choices are the prefs' `user` visibility (`models.tsx:116-144`).

use std::any::TypeId;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use opencode_ui::model_paint::{Event as PaintEvent, PaintTracker};
use rune::{Align, Color, Cursor, Drag, El, EscapeBand, Key, KeyEvent, Phase, PointerButton, Side, TextEdit, TextStyle, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use rustc_hash::{FxHashSet, FxHasher};

use super::{Model, ModelAction, PickerHost, host, mark, search};
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal};
use crate::popover::{self as pop, MENU, Opt};
use crate::style::{UI, UI_MED};

const MENU_KEYS: [&str; 2] = ["enable-all", "disable-all"];
const SECTION_HEADER_H: f32 = 44.0;
const SECTION_MODELS_TOP_H: f32 = 4.5;
const SECTION_MODELS_CHROME_H: f32 = 12.5;
const MANAGE_ROW_H: f32 = 36.0;
const SECTION_GAP: f32 = 8.0;

/// Open provider options menu (`⋯`) in Manage models.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderMenu {
    /// Section category key (`provider` or `FREE_GROUP_KEY`).
    pub provider: String,
    /// Highlighted item index (`0` = Enable all, `1` = Disable all).
    pub active: Option<usize>,
    /// Whether the menu was opened via keyboard (controls focus ring on restore).
    pub by_keys: bool,
}

/// The open dialog: its query, the providers folded shut, the open provider options menu, and
/// active drag-to-toggle paint state (`opencode#67754`).
pub struct Manage {
    pub search: TextEdit,
    pub collapsed: HashSet<String>,
    pub menu: Option<ProviderMenu>,
    pub paint: PaintTracker,
}

fn more_key(provider: &str) -> String {
    format!("manage-more-{provider}")
}

fn menu_surface_key(provider: &str) -> String {
    format!("manage-menu-{provider}")
}

fn focused_menu_index(tx: &Tx) -> Option<usize> {
    let focused = tx.focused()?;
    MENU_KEYS.iter().position(|&k| k == focused)
}

fn open_menu<S: PickerHost>(s: &mut S, provider: &str, by_keys: bool, entry: usize, tx: &mut Tx) {
    tx.instant();
    if let Some(m) = s.pickers_mut().manage.as_mut() {
        m.search.focused = false;
        m.menu = Some(ProviderMenu {
            provider: provider.to_owned(),
            active: by_keys.then_some(entry),
            by_keys,
        });
    }
    if by_keys {
        tx.focus(MENU_KEYS[entry], true);
    } else {
        tx.focus(menu_surface_key(provider), false);
    }
}

fn close_menu<S: PickerHost>(s: &mut S, by_keys: bool, tx: &mut Tx) -> bool {
    let Some(menu) = s.pickers_mut().manage.as_mut().and_then(|m| m.menu.take()) else {
        return false;
    };
    tx.instant();
    tx.focus(more_key(&menu.provider), by_keys && menu.by_keys);
    true
}

fn toggle_menu<S: PickerHost>(s: &mut S, provider: &str, tx: &mut Tx) {
    let closing = s.pickers().manage.as_ref().and_then(|m| m.menu.as_ref()).is_some_and(|m| m.provider == provider);
    let by_keys = tx.by_keys();
    if closing {
        close_menu(s, by_keys, tx);
    } else {
        open_menu(s, provider, by_keys, 0, tx);
    }
}

fn trigger_menu_key<S: PickerHost>(s: &mut S, provider: &str, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.mods != Default::default() || !matches!(ev.key, Key::Down | Key::Up) {
        return false;
    }
    if s.pickers().manage.as_ref().and_then(|m| m.menu.as_ref()).is_some() {
        return false;
    }
    let entry = if ev.key == Key::Up { MENU_KEYS.len() - 1 } else { 0 };
    open_menu(s, provider, true, entry, tx);
    true
}

fn hover_menu<S: PickerHost>(s: &mut S, idx: usize, tx: &mut Tx) {
    tx.instant();
    if let Some(m) = s.pickers_mut().manage.as_mut().and_then(|m| m.menu.as_mut()) {
        m.active = Some(idx);
    }
    tx.focus(MENU_KEYS[idx], false);
}

fn sync_menu_active<S: PickerHost>(s: &mut S, idx: usize, tx: &mut Tx) {
    if let Some(m) = s.pickers_mut().manage.as_mut().and_then(|m| m.menu.as_mut())
        && m.active != Some(idx)
    {
        tx.instant();
        m.active = Some(idx);
    } else {
        tx.live_only();
    }
}

fn apply_menu_pick<S: PickerHost>(s: &mut S, provider: &str, keys: &[String], shown: bool, tx: &mut Tx) {
    let ring = s.pickers().manage.as_ref().and_then(|m| m.menu.as_ref()).is_some_and(|m| m.by_keys);
    tx.instant();
    s.pickers_mut().set_shown(keys.to_vec(), shown);
    if let Some(m) = s.pickers_mut().manage.as_mut() {
        m.menu = None;
    }
    tx.focus(more_key(provider), ring);
}

fn menu_key<S: PickerHost>(s: &mut S, provider: &str, keys: &[String], ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(menu) = s.pickers().manage.as_ref().and_then(|m| m.menu.clone()) else {
        return false;
    };
    let no_mod = ev.mods == Default::default();
    let is_space = matches!(&ev.key, Key::Text(t) if t == " ") && no_mod;
    match &ev.key {
        Key::Escape => {
            if !tx.key_repeat() {
                close_menu(s, true, tx);
            }
            true
        }
        Key::Tab if !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt) => {
            if !tx.key_repeat() {
                close_menu(s, true, tx);
            }
            true
        }
        Key::Down | Key::Up | Key::Home | Key::End if no_mod => {
            let n = MENU_KEYS.len();
            let cur = focused_menu_index(tx).or(menu.active);
            let next = match &ev.key {
                Key::Home => 0,
                Key::End => n - 1,
                Key::Down => cur.map_or(0, |i| (i + 1) % n),
                _ => cur.map_or(n - 1, |i| (i + n - 1) % n),
            };
            if let Some(m) = s.pickers_mut().manage.as_mut().and_then(|m| m.menu.as_mut()) {
                m.active = Some(next);
            }
            tx.instant();
            tx.focus(MENU_KEYS[next], true);
            true
        }
        Key::Enter if no_mod => activate_menu_item(s, provider, keys, menu.active, tx),
        _ if is_space => activate_menu_item(s, provider, keys, menu.active, tx),
        _ => false,
    }
}

fn activate_menu_item<S: PickerHost>(s: &mut S, provider: &str, keys: &[String], active: Option<usize>, tx: &mut Tx) -> bool {
    if tx.key_repeat() {
        return true;
    }
    match focused_menu_index(tx).or(active) {
        Some(0) => apply_menu_pick(s, provider, keys, true, tx),
        Some(1) => apply_menu_pick(s, provider, keys, false, tx),
        _ => {}
    }
    true
}

struct ManageSection<'a> {
    /// Collapse/menu/element key (`provider` or `FREE_GROUP_KEY`, `picker-sections.ts`).
    category: String,
    /// Underlying provider id (`"opencode"` for the free section).
    provider_id: String,
    free: bool,
    models: Vec<&'a Model>,
}

/// `dialog-title` and `dialog-description` as `.search-dialog` sets them (`shell/search-list.css`,
/// `#64882`): 13 on 20 at 440 in `text-base`, the description muted.
const TITLE: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
const DESCRIPTION: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);

impl super::Pickers {
    /// Opens Manage models with an empty search, its field taking the keys.
    pub fn open_manage(&mut self) {
        let mut search = TextEdit::new("");
        search.focused = true;
        self.manage = Some(Manage { search, collapsed: HashSet::new(), menu: None, paint: PaintTracker::default() });
    }

    pub fn close_manage(&mut self) {
        self.manage = None;
    }

    /// Every model the query finds by provider, name or id (`manage.tsx:48-68`,
    /// `provider-group.tsx`), grouped by provider in Desktop's order with Console workspace
    /// providers kept together and free models split into a section of their own, last.
    fn manage_sections(&self) -> Vec<ManageSection<'_>> {
        let query = self.manage.as_ref().map_or("", |m| m.search.text.as_str()).trim().to_owned();
        let mut models: Vec<&Model> = self.catalog.models.iter()
            .filter(|m| !m.is_speed())
            .filter(|m| query.is_empty() || search::score(&query, &[m.group.as_ref(), m.name.as_ref(), m.id()]).is_some())
            .collect();
        models.sort_by(|a, b| host::cmp_provider_rank(a, b).then_with(|| super::order::newest_first(a, b)));
        let mut groups: Vec<(String, Vec<&Model>)> = Vec::new();
        for m in models {
            match groups.last_mut() {
                Some((p, list)) if p.as_str() == m.provider() => list.push(m),
                _ => groups.push((m.provider().to_owned(), vec![m])),
            }
        }
        let split = opencode_kit::model::split_free_models(groups);
        let managed = self.console_provider_ids();
        let first_managed = split.groups.iter().position(|g| managed.contains(&g.category));
        let mut sections: Vec<ManageSection<'_>> = Vec::new();
        for (idx, group) in split.groups.iter().enumerate() {
            if !managed.contains(&group.category) {
                sections.push(ManageSection {
                    category: group.category.clone(),
                    provider_id: group.items[0].provider().to_owned(),
                    free: false,
                    models: group.items.clone(),
                });
                continue;
            }
            if Some(idx) != first_managed {
                continue;
            }
            for mg in split.groups.iter().filter(|g| managed.contains(&g.category)) {
                sections.push(ManageSection {
                    category: mg.category.clone(),
                    provider_id: mg.items[0].provider().to_owned(),
                    free: false,
                    models: mg.items.clone(),
                });
            }
        }
        if let Some(free) = split.free {
            let provider_id = free.items[0].provider().to_owned();
            sections.push(ManageSection {
                category: free.category,
                provider_id,
                free: true,
                models: free.items,
            });
        }
        sections
    }

    fn set_shown(&mut self, keys: Vec<String>, shown: bool) {
        self.prefs.set_visibility(keys.iter().map(String::as_str), shown);
    }
}

/// The scrim and the dialog over the window while Manage models is open.
pub fn layer<S: PickerHost>(s: &S, p: &Pal) -> Vec<El> {
    let pk = s.pickers();
    let Some(m) = &pk.manage else { return Vec::new() };
    let sections = pk.manage_sections();
    let searching = !m.search.text.trim().is_empty();

    let field = crate::style::field(&m.search, UI)
        .key("manage-models-input")
        .single_line()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .color(p.text)
        .placeholder(opencode_i18n::t!("common.search.placeholder"), p.faint)
        .caret(p.text, p.selection).selection_style(p.field_selection)
        .on_edit_opt(|s: &mut S| s.pickers_mut().manage_search_mut())
        .on_input_change(|s: &mut S, _: &mut Tx| {
            // Clear any open inline-portaled provider menu so filtering out its section never
            // leaves a hidden menu consuming Escape.
            if let Some(m) = s.pickers_mut().manage.as_mut() {
                m.menu = None;
            }
        })
        .on_input_key(|s: &mut S, ev, tx: &mut Tx| {
            if ev.key != Key::Escape || s.pickers().manage.as_ref().is_some_and(|m| m.search.is_composing()) {
                return false;
            }
            if close_menu(s, true, tx) {
                return true;
            }
            tx.instant();
            s.pickers_mut().close_manage();
            true
        });
    // `manage-models-search` (`providers/models/manage.css:1-9`, `#64882`): 8 pt sides & bottom,
    // 32 pt field, 6 pt gap to a full-width hairline across the dialog.
    let search_row = col().key("manage-models-search").w_full().px(8.0).pb(8.0).gap(6.0)
        .child(row().key("field").h(32.0).w_full().pl(8.0).pr(8.0).gap(8.0).center_y()
            .child(icon(&ic::MAGNIFYING_GLASS, 16.0).color(p.icon_muted))
            .child(field))
        .child(rune::hairline(p.border).key("manage-models-rule").mx(-8.0));

    let total_h = if sections.is_empty() {
        128.0
    } else {
        let mut h = 8.0_f32;
        for (idx, sec) in sections.iter().enumerate() {
            if idx > 0 {
                h += SECTION_GAP;
            }
            let open = searching || !m.collapsed.contains(&sec.category);
            h += SECTION_HEADER_H
                + if open { SECTION_MODELS_CHROME_H + sec.models.len() as f32 * MANAGE_ROW_H } else { 0.0 };
        }
        h
    };
    let max_vp_h = crate::dialog::DialogSize::Large.height(f32::INFINITY);
    let window = pop::ViewportWindow::read("manage-models-scroll", "manage-models-list", max_vp_h)
        .clamped(total_h, max_vp_h);

    let mut body = col().key("manage-models-list").w_full().px(8.0).pb(8.0).gap(SECTION_GAP);
    if sections.is_empty() {
        let mut status = row().key("manage-models-empty").w_full().min_h(120.0).gap(4.0).center()
            .child(text(opencode_i18n::t!("dialog.model.empty")).font(UI).color(p.muted));
        if searching {
            status = status.child(text(format!("\"{}\"", m.search.text.trim())).font(UI).color(p.faint));
        }
        body = body.child(status);
    }
    let active_drag_key = m.paint.active_key();
    let mut mounted_keys: FxHashSet<&str> = FxHashSet::default();
    let mut y = 0.0_f32;
    for (idx, sec) in sections.iter().enumerate() {
        if idx > 0 {
            y += SECTION_GAP;
        }
        let open = searching || !m.collapsed.contains(&sec.category);
        let menu = m.menu.as_ref().filter(|menu| menu.provider == sec.category).map(|menu| {
            // `packages/app/src/providers/models/manage.tsx:34-40`: toggling a section's visibility
            // scopes strictly to that provider's paid (`free == false`) or free (`free == true`) models.
            let keys = pk.catalog.models.iter()
                .filter(|x| !x.is_speed() && x.provider() == sec.provider_id && x.free() == sec.free)
                .map(|x| x.key.to_string())
                .collect();
            (menu.active, keys)
        });
        // `provider-model-group` (`settings.css`): `bg-layer-01`, 8 pt radius, inset 0.5 pt `border-muted`.
        let mut section = col().key(format!("manage-provider-{}", sec.category)).w_full().radius(8.0)
            .fill(p.layer1).box_shadow(Pal::ring_in(p.border_muted)).clip_rounded(8.0);
        section = section.child(header::<S>(s, p, sec, open, searching, menu));
        if open {
            let rows_top = y + SECTION_HEADER_H + SECTION_MODELS_TOP_H;
            section = section.child(rows(
                s,
                p,
                &sec.category,
                &sec.models,
                rows_top,
                window,
                active_drag_key,
                &mut mounted_keys,
            ));
        }
        y += SECTION_HEADER_H + if open { SECTION_MODELS_CHROME_H + sec.models.len() as f32 * MANAGE_ROW_H } else { 0.0 };
        body = body.child(section);
    }
    m.paint.retain_keys(|k| mounted_keys.contains(k));

    let dialog = col()
        .elevate(p.overlay)
        .key("manage-models")
        .role("dialog")
        .label_static(opencode_i18n::t!("dialog.model.manage"))
        // `<Dialog size="large">` (`providers/models/manage.tsx`), clamped to the window by the
        // modal layer's padding (32 across, 96 down).
        .w_full()
        .max_w(crate::dialog::DialogSize::Large.width(f32::INFINITY))
        .h(crate::dialog::DialogSize::Large.height(f32::INFINITY))
        .shrink()
        .min_h(0.0)
        .radius(12.0)
        .fill(p.bg_base)
        .transition(Transition::none())
        .motion(rune::Spring::NONE)
        .escape_band(EscapeBand::MODAL)
        .modal(true, |s: &mut S| s.pickers_mut().close_manage())
        .child(
            col()
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .clip_rounded(12.0)
                // `.search-dialog`'s `dialog-header` (`#64882`): 14 pt above, 16 at the sides, 8 below the
                // title and its description, and Connect an integration at its end.
                .child(row().key("manage-models-header").w_full().pt(14.0).px(16.0).pb(8.0)
                    .child(col().grow(1.0).shrink().gap(2.0)
                        .child(text(opencode_i18n::t!("dialog.model.manage")).font(TITLE).color(p.text))
                        .child(text(opencode_i18n::t!("dialog.model.manage.description")).font(DESCRIPTION).color(p.muted)))
                    .children(s.picker_model_actions().contains(&ModelAction::Connect).then(|| connect::<S>(p))))
                .child(search_row)
                // `settings-panel`: no bar, as Desktop hides it (`manage.tsx:134-135`, `settings.css:593-607`).
                // `on_scroll_offset` opts out of GPU pose-only scroll so `window_layout_with` wakes on band crossings.
                .child(crate::scroller::scroller("manage-models-scroll").hidden(col().w_full().grow(1.0).shrink().min_h(0.0).on_scroll_offset(|_| {}), body)),
        );
    let scrim = el().key("manage-models-scrim").absolute(0.0, 0.0).w_full().h_full().fill(p.scrim).transition(Transition::none());
    let modal = col().key("manage-models-modal").absolute(0.0, 0.0).w_full().h_full().px(16.0).py(48.0).center().transition(Transition::none()).child(dialog).raise();
    vec![scrim, modal]
}

/// A provider's header (`provider-group.tsx:222-270`, `manage.css:34-60`): icon, name, chevron to
/// the right of the name, and an `outline-dots` menu trigger pinned 16 pt from the end.
fn header<S: PickerHost>(s: &S, p: &Pal, sec: &ManageSection<'_>, open: bool, searching: bool, menu: Option<(Option<usize>, Vec<String>)>) -> El {
    let category = sec.category.as_str();
    let models = sec.models.as_slice();
    let free = sec.free;
    let menu_open = menu.is_some();
    let name: &str = if free {
        opencode_i18n::t!("provider.connect.opencode.freeName")
    } else {
        models.first().map_or(category, |m| m.group.as_ref())
    };
    let first: &str = models.first().map_or("", |m| m.key.as_ref());
    let fold = category.to_owned();
    let mut trigger = row().key("trigger").role("button").expanded(open).label(format!("{name} models")).w_full().min_h(36.0)
        .pl(12.0).pr(40.0).center_y().radius(6.0)
        .child(row().key("label").gap(8.0).center_y().shrink().min_w(0.0)
            .child(icon(mark::mark(first), 16.0).color(p.icon))
            .child(text(name.to_owned()).font(UI_MED).color(p.text).truncate().shrink().min_w(0.0))
            .child(crate::style::turn_icon(icon(&ic::CHEVRON_DOWN, 14.0).key("chevron").color(p.icon_muted).ml(-2.0),
                if open { 0.0 } else { -std::f32::consts::FRAC_PI_2 }).mirror_in_rtl()));
    if !searching {
        trigger = trigger.hover(p.hover).press(p.pressed).on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            let Some(m) = s.pickers_mut().manage.as_mut() else { return };
            if !m.collapsed.remove(&fold) {
                m.collapsed.insert(fold.clone());
            }
        });
    }
    let menu_id = category.to_owned();
    let key_id = category.to_owned();
    let mut more = el()
        .key(more_key(category))
        .role("button")
        .label_static(opencode_i18n::t!("common.moreOptions"))
        .expanded(menu_open)
        // `<IconButton size="small">` (`provider-group.tsx:269`, `icon-button.css:29-33`): 20 × 20, radius 4.
        .size(20.0, 20.0)
        .radius(4.0)
        .center()
        .fill(if menu_open { p.pressed } else { Color::TRANSPARENT })
        .hover(if menu_open { Color::TRANSPARENT } else { p.hover })
        .press(p.pressed)
        .pin(None, Some(12.0), Some(16.0), None)
        .press_on_down()
        .on_key(move |s: &mut S, ev, tx| trigger_menu_key(s, &key_id, ev, tx))
        .on_press(move |s: &mut S, tx: &mut Tx| toggle_menu(s, &menu_id, tx))
        .child(icon(&ic::OUTLINE_DOTS, 16.0).color(p.icon_muted));
    if let Some((active, keys)) = menu {
        let dismiss_outside = |s: &mut S, tx: &mut Tx| {
            close_menu(s, false, tx);
        };
        let scrim = pop::scrim::<S>(format!("manage-menu-dismiss-{category}"), dismiss_outside)
            .a11y_hidden()
            .press_on_down()
            .on_secondary_press(move |s: &mut S, _: rune::PointerPress, tx: &mut Tx| dismiss_outside(s, tx));
        let menu = provider_menu::<S>(s, p, category, active, keys)
            .escape_band(EscapeBand::POPOVER)
            .on_escape(|s: &mut S, tx: &mut Tx| {
                close_menu(s, true, tx);
            });
        more = more
            .portal(crate::portal::POPOVERS, scrim)
            .portal(crate::portal::POPOVERS, menu);
    }
    row().key("header").w_full().padding(4.0).center_y().child(trigger).child(more)
}

/// The provider header's `⋯` menu (`provider-group.tsx:251-269`): Enable all / Disable all models.
fn provider_menu<S: PickerHost>(s: &S, p: &Pal, provider: &str, active: Option<usize>, keys: Vec<String>) -> El {
    let key_provider = provider.to_owned();
    let key_models = keys.clone();
    let option = |idx: usize, key: &str, label: &str, shown: bool| {
        let pick_provider = provider.to_owned();
        let pick_keys = keys.clone();
        pop::option_tx(
            p,
            MENU,
            Opt::new(key, label).role("menuitem").active(active == Some(idx)),
            move |s: &mut S, tx: &mut Tx| hover_menu(s, idx, tx),
            move |s: &mut S, tx: &mut Tx| apply_menu_pick(s, &pick_provider, &pick_keys, shown, tx),
        )
        .focusable(true)
        .focus_inset(p)
        .on_focus_change(move |s: &mut S, focused: bool, tx: &mut Tx| {
            if focused {
                sync_menu_active(s, idx, tx);
            } else {
                tx.live_only();
            }
        })
    };
    let menu = pop::surface::<S>(p, MENU, menu_surface_key(provider), opencode_i18n::t!("common.moreOptions"))
        .w(180.0)
        .focusable(true)
        .tab_index(-1)
        .no_focus_ring()
        .on_key(move |s: &mut S, ev, tx| menu_key(s, &key_provider, &key_models, ev, tx))
        .child(
            col().w_full().padding(MENU.inset).gap(2.0)
                .child(option(0, MENU_KEYS[0], opencode_i18n::t!("settings.models.enableAll"), true))
                .child(option(1, MENU_KEYS[1], opencode_i18n::t!("settings.models.disableAll"), false)),
        );
    pop::place(s.knobs(), menu, &more_key(provider), Side::Bottom, Align::End, 4.0)
}

/// A provider's models (`manage.tsx:74-99`, `manage.css:73-91`): 8 pt sides & bottom inset, a
/// 0.5 pt top rule, 4 pt gap, then 36 pt rows each flipping its switch. Offscreen rows collapse
/// into exact-height spacers while mounted rows memoize individually and keep `record_rect` live.
#[allow(clippy::too_many_arguments)]
fn rows<'a, S: PickerHost>(
    s: &S,
    p: &Pal,
    category: &str,
    models: &[&'a Model],
    rows_top: f32,
    window: pop::ViewportWindow,
    active_drag_key: Option<&str>,
    mounted_keys: &mut FxHashSet<&'a str>,
) -> El {
    let pk = s.pickers();
    let mut list = col().key("rows").w_full().pt(4.0);
    let mut skipped: Option<(usize, usize)> = None;
    let flush_gap = |list: El, skipped: &mut Option<(usize, usize)>| -> El {
        if let Some((first, count)) = skipped.take() {
            list.child(
                el().key(format!("manage-gap-{category}-{first}"))
                    .w_full()
                    .h(count as f32 * MANAGE_ROW_H)
                    .transition(Transition::none()),
            )
        } else {
            list
        }
    };
    for (idx, m) in models.iter().enumerate() {
        let row_y = rows_top + idx as f32 * MANAGE_ROW_H;
        if window.contains(row_y, MANAGE_ROW_H) || active_drag_key == Some(m.key.as_ref()) {
            list = flush_gap(list, &mut skipped);
            mounted_keys.insert(m.key.as_ref());
            list = list.child(memo_manage_row::<S>(p, m, pk.visible(m)));
        } else {
            match &mut skipped {
                Some((_, count)) => *count += 1,
                None => skipped = Some((idx, 1)),
            }
        }
    }
    list = flush_gap(list, &mut skipped);
    col().key("models").w_full().px(8.0).pb(8.0)
        .child(rune::rule(0.5, p.border).key("rows-rule").w_full())
        .child(list)
}

fn memo_manage_row<S: PickerHost>(p: &Pal, m: &Model, shown: bool) -> El {
    let mut h = FxHasher::default();
    (TypeId::of::<S>(), p.theme, p.generation, p.dark, p.forced, p.readable).hash(&mut h);
    (opencode_i18n::locale().id(), opencode_i18n::direction() as u8, m.key.as_ref(), m.name.as_ref(), shown).hash(&mut h);
    // `rune::memo` assigns its ID as the root element's key, preserving `manage-*`.
    rune::memo(format!("manage-{}", m.key), h.finish(), || build_manage_row::<S>(p, m, shown))
}

fn build_manage_row<S: PickerHost>(p: &Pal, m: &Model, shown: bool) -> El {
    let key = m.key.to_string();
    let press = key.clone();
    let layout_key = key.clone();
    let drag_key = key.clone();
    row()
        .role("switch")
        .label(m.name.to_string())
        .w_full()
        .h(MANAGE_ROW_H)
        .px(8.0)
        .gap(12.0)
        .center_y()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .hover(p.hover)
        .press(p.pressed)
        .on_layout_tx(move |s: &mut S, rect, tx: &mut Tx| {
            if let Some(m) = s.pickers().manage.as_ref() {
                m.paint.record_rect(&layout_key, rect);
            }
            tx.live_only();
        })
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            manage_paint_drag(s, &drag_key, shown, d, tx);
        })
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            if consume_manage_paint_click(s) {
                return;
            }
            s.pickers_mut().set_shown(vec![press.clone()], !shown);
        })
        .child(text(m.name.to_string()).font(UI_MED).color(p.text).grow(1.0).shrink().min_w(0.0).truncate())
        .child(switch::<S>(p, "switch", shown, move |s: &mut S| {
            if consume_manage_paint_click(s) {
                return;
            }
            s.pickers_mut().set_shown(vec![key.clone()], !shown);
        }))
}

fn consume_manage_paint_click<S: PickerHost>(s: &mut S) -> bool {
    let Some(m) = s.pickers_mut().manage.as_mut() else { return false };
    if !m.paint.suppresses_click() {
        return false;
    }
    let _ = m.paint.step(PaintEvent::ClickConsumed);
    true
}

fn manage_paint_drag<S: PickerHost>(s: &mut S, key: &str, shown: bool, d: &Drag, tx: &mut Tx) {
    let effect = {
        let Some(m) = s.pickers_mut().manage.as_mut() else { return tx.live_only() };
        match d.phase {
            Phase::Down => {
                let mouse = tx.button() == PointerButton::Primary && !crate::style::touch_controls();
                if !mouse {
                    let _ = m.paint.step(PaintEvent::PointerIgnored);
                    return tx.live_only();
                }
                m.paint.step(PaintEvent::RowPressed { key, visible: shown })
            }
            Phase::Move => {
                if !m.paint.painting() {
                    return tx.live_only();
                }
                let Some(hit) = m.paint.hit(d.window_point()) else { return tx.live_only() };
                m.paint.step(PaintEvent::RowEntered { key: &hit })
            }
            Phase::Up => {
                if !m.paint.painting() {
                    return tx.live_only();
                }
                let ev = if d.cancelled() { PaintEvent::PointerCancelled } else { PaintEvent::PointerReleased };
                let _ = m.paint.step(ev);
                return tx.live_only();
            }
        }
    };
    if let Some(eff) = effect {
        let cur = s.pickers().catalog.models.iter().find(|m| m.key.as_ref() == eff.key).map(|m| s.pickers().visible(m));
        if cur != Some(eff.visible) {
            tx.instant();
            s.pickers_mut().set_shown(vec![eff.key], eff.visible);
        } else {
            tx.live_only();
        }
    } else {
        tx.live_only();
    }
}

/// Desktop's switch (`switch.css:20-152`): 24 × 16 with 4 pt corners, a 12 pt thumb with 2 pt
/// corners, track sheen, elevation, and depth-shaded thumb.
fn switch<S: PickerHost>(p: &Pal, key: &str, on: bool, flip: impl Fn(&mut S) + 'static) -> El {
    let label = if on { opencode_i18n::t!("project.settings.autoAccept.on") } else { opencode_i18n::t!("project.settings.autoAccept.off") };
    rune_kit::Switch::new(on)
        .web()
        .label(label)
        .hide_label()
        .on_toggle_tx(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            flip(s);
        })
        .build(&crate::palette::kit(p))
        .key(key.to_owned())
}

/// The header's `button-v2` neutral at size small with its plus (`manage.tsx:107-109`): it
/// closes Manage models and hands Connect to the host.
#[allow(deprecated)]
fn connect<S: PickerHost>(p: &Pal) -> El {
    rune_kit::Button::new(ModelAction::Connect.label())
        .size(rune_kit::ButtonSize::Small)
        .icon(&ic::PLUS)
        .on_press(|s: &mut S, tx: &mut Tx| {
            tx.instant();
            s.pickers_mut().close_manage();
            s.picker_model_action(ModelAction::Connect, tx);
        })
        .build(&crate::palette::kit(p))
        .key("manage-models-connect")
        .mr(-2.0)
}
