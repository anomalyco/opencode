//! Non-generic UI builders and state helpers outlined from [`super::manage`].

use std::any::TypeId;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use opencode_ui::model_paint::Event as PaintEvent;
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::popover::{self as pop, MENU};
use opencode_ui::style::{UI, UI_MED};
use opencode_ui::virtual_key::{format_index_key, with_prefixed_key, with_stack_key_parts};
use rune::{
    Align, Color, Drag, El, EscapeBand, Key, KeyEvent, Phase, PointerButton, Side, TextEdit,
    TextStyle, Transition, Tx, col, el, icon, row, text,
};
use rune_theme_opencode::icons as ic;
use rustc_hash::FxHasher;

use super::super::Pickers;
#[cfg(not(target_arch = "wasm32"))]
use super::super::mark;
use super::{ManageSection, ProviderMenu};

pub(super) const MENU_KEYS: [&str; 2] = ["enable-all", "disable-all"];
pub(super) const SECTION_HEADER_H: f32 = 44.0;
pub(super) const SECTION_MODELS_TOP_H: f32 = 4.5;
pub(super) const SECTION_MODELS_CHROME_H: f32 = 12.5;
pub(super) const MANAGE_ROW_H: f32 = 36.0;
pub(super) const SECTION_GAP: f32 = 8.0;

/// `dialog-title` and `dialog-description` as `.search-dialog` sets them (`shell/search-list.css`,
/// `#64882`): 13 on 20 at 440 in `text-base`, the description muted.
const TITLE: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
const DESCRIPTION: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);

pub(super) fn more_key(provider: &str) -> String {
    format!("manage-more-{provider}")
}

pub(super) fn menu_surface_key(provider: &str) -> String {
    format!("manage-menu-{provider}")
}

fn focused_menu_index(tx: &Tx) -> Option<usize> {
    let focused = tx.focused()?;
    MENU_KEYS.iter().position(|&k| k == focused)
}

#[inline(never)]
pub(super) fn open_menu(
    pk: &mut Pickers,
    provider: &str,
    by_keys: bool,
    entry: usize,
    tx: &mut Tx,
) {
    tx.instant();
    if let Some(m) = pk.manage.as_mut() {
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

#[inline(never)]
pub(super) fn close_menu(pk: &mut Pickers, by_keys: bool, tx: &mut Tx) -> bool {
    let Some(menu) = pk.manage.as_mut().and_then(|m| m.menu.take()) else {
        return false;
    };
    tx.instant();
    tx.focus(more_key(&menu.provider), by_keys && menu.by_keys);
    true
}

#[inline(never)]
pub(super) fn toggle_menu(pk: &mut Pickers, provider: &str, tx: &mut Tx) {
    let closing = pk
        .manage
        .as_ref()
        .and_then(|m| m.menu.as_ref())
        .is_some_and(|m| m.provider == provider);
    let by_keys = tx.by_keys();
    if closing {
        close_menu(pk, by_keys, tx);
    } else {
        open_menu(pk, provider, by_keys, 0, tx);
    }
}

#[inline(never)]
pub(super) fn trigger_menu_key(
    pk: &mut Pickers,
    provider: &str,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    if ev.mods != Default::default() || !matches!(ev.key, Key::Down | Key::Up) {
        return false;
    }
    if pk.manage.as_ref().and_then(|m| m.menu.as_ref()).is_some() {
        return false;
    }
    let entry = if ev.key == Key::Up {
        MENU_KEYS.len() - 1
    } else {
        0
    };
    open_menu(pk, provider, true, entry, tx);
    true
}

#[inline(never)]
pub(super) fn hover_menu(pk: &mut Pickers, idx: usize, tx: &mut Tx) {
    tx.instant();
    if let Some(m) = pk.manage.as_mut().and_then(|m| m.menu.as_mut()) {
        m.active = Some(idx);
    }
    tx.focus(MENU_KEYS[idx], false);
}

#[inline(never)]
pub(super) fn sync_menu_active(pk: &mut Pickers, idx: usize, tx: &mut Tx) {
    if let Some(m) = pk.manage.as_mut().and_then(|m| m.menu.as_mut())
        && m.active != Some(idx)
    {
        tx.instant();
        m.active = Some(idx);
    } else {
        tx.live_only();
    }
}

#[inline(never)]
pub(super) fn apply_menu_pick(
    pk: &mut Pickers,
    provider: &str,
    keys: &[String],
    shown: bool,
    tx: &mut Tx,
) {
    let ring = pk
        .manage
        .as_ref()
        .and_then(|m| m.menu.as_ref())
        .is_some_and(|m| m.by_keys);
    tx.instant();
    pk.set_manage_shown(keys.to_vec(), shown);
    if let Some(m) = pk.manage.as_mut() {
        m.menu = None;
    }
    tx.focus(more_key(provider), ring);
}

#[inline(never)]
pub(super) fn menu_key(
    pk: &mut Pickers,
    provider: &str,
    keys: &[String],
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    let Some(menu) = pk.manage.as_ref().and_then(|m| m.menu.clone()) else {
        return false;
    };
    let no_mod = ev.mods == Default::default();
    let is_space = matches!(&ev.key, Key::Text(t) if t == " ") && no_mod;
    match &ev.key {
        Key::Escape => {
            if !tx.key_repeat() {
                close_menu(pk, true, tx);
            }
            true
        }
        Key::Tab if !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt) => {
            if !tx.key_repeat() {
                close_menu(pk, true, tx);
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
            if let Some(m) = pk.manage.as_mut().and_then(|m| m.menu.as_mut()) {
                m.active = Some(next);
            }
            tx.instant();
            tx.focus(MENU_KEYS[next], true);
            true
        }
        Key::Enter if no_mod => activate_menu_item(pk, provider, keys, menu.active, tx),
        _ if is_space => activate_menu_item(pk, provider, keys, menu.active, tx),
        _ => false,
    }
}

fn activate_menu_item(
    pk: &mut Pickers,
    provider: &str,
    keys: &[String],
    active: Option<usize>,
    tx: &mut Tx,
) -> bool {
    if tx.key_repeat() {
        return true;
    }
    match focused_menu_index(tx).or(active) {
        Some(0) => apply_menu_pick(pk, provider, keys, true, tx),
        Some(1) => apply_menu_pick(pk, provider, keys, false, tx),
        _ => {}
    }
    true
}

#[inline(never)]
pub(super) fn search_field_face(p: &Pal, search: &TextEdit) -> El {
    opencode_ui::style::field(search, UI)
        .key("manage-models-input")
        .label_static(opencode_i18n::t!("dialog.model.search.placeholder"))
        .single_line()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .color(p.text)
        .placeholder(opencode_i18n::t!("common.search.placeholder"), p.faint)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
}

#[inline(never)]
pub(super) fn search_row(p: &Pal, field: El) -> El {
    // `manage-models-search` (`providers/models/manage.css:1-9`, `#64882`): 8 pt sides & bottom,
    // 32 pt field, 6 pt gap to a full-width hairline across the dialog.
    col()
        .key("manage-models-search")
        .w_full()
        .px(8.0)
        .pb(8.0)
        .gap(6.0)
        .child(
            row()
                .key("field")
                .h(32.0)
                .w_full()
                .pl(8.0)
                .pr(8.0)
                .gap(8.0)
                .center_y()
                .child(icon(&ic::MAGNIFYING_GLASS, 16.0).color(p.icon_muted))
                .child(field),
        )
        .child(rune::hairline(p.border).key("manage-models-rule").mx(-8.0))
}

#[inline(never)]
pub(super) fn viewport_window(
    sections: &[ManageSection<'_>],
    collapsed: &HashSet<String>,
    searching: bool,
) -> pop::ViewportWindow {
    let total_h = if sections.is_empty() {
        128.0
    } else {
        let mut h = 8.0_f32;
        for (idx, sec) in sections.iter().enumerate() {
            if idx > 0 {
                h += SECTION_GAP;
            }
            let open = searching || !collapsed.contains(&sec.category);
            h += SECTION_HEADER_H
                + if open {
                    SECTION_MODELS_CHROME_H + sec.models.len() as f32 * MANAGE_ROW_H
                } else {
                    0.0
                };
        }
        h
    };
    let max_vp_h = opencode_ui::dialog::DialogSize::Large.height(f32::INFINITY);
    pop::ViewportWindow::read("manage-models-scroll", "manage-models-list", max_vp_h)
        .clamped(total_h, max_vp_h)
}

#[inline(never)]
pub(super) fn empty_state(p: &Pal, searching: bool, query: &str) -> El {
    let mut status = row()
        .key("manage-models-empty")
        .w_full()
        .min_h(120.0)
        .gap(4.0)
        .center()
        .child(
            text(opencode_i18n::t!("dialog.model.empty"))
                .font(UI)
                .color(p.muted),
        );
    if searching {
        status = status.child(
            rune::el::text_fmt(format_args!("\"{}\"", query.trim()))
                .font(UI)
                .color(p.faint),
        );
    }
    status
}

#[inline(never)]
pub(super) fn section_menu_keys(pk: &Pickers, sec: &ManageSection<'_>) -> Vec<String> {
    // `packages/app/src/providers/models/manage.tsx:34-40`: toggling a section's visibility
    // scopes strictly to that provider's paid (`free == false`) or free (`free == true`) models.
    pk.catalog
        .models
        .iter()
        .filter(|x| !x.is_speed() && x.provider() == sec.provider_id && x.free() == sec.free)
        .map(|x| x.key.to_string())
        .collect()
}

#[inline(never)]
pub(super) fn section_frame(p: &Pal, category: &str, header_el: El, rows_el: Option<El>) -> El {
    // `provider-model-group` (`settings.css`): `bg-layer-01`, 8 pt radius, inset 0.5 pt `border-muted`.
    with_prefixed_key("manage-provider-", category, |k| col().key(k))
        .w_full()
        .radius(8.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border_muted))
        .clip_rounded(8.0)
        .child(header_el)
        .children(rows_el)
}

#[inline(never)]
pub(super) fn dialog_shell(p: &Pal, search_el: El, body: El, connect_btn: Option<El>) -> El {
    col()
        .elevate(p.overlay)
        .key("manage-models")
        .role("dialog")
        .label_static(opencode_i18n::t!("dialog.model.manage"))
        // `<Dialog size="large">` (`providers/models/manage.tsx`), clamped to the window by the
        // modal layer's padding (32 across, 96 down).
        .w_full()
        .max_w(opencode_ui::dialog::DialogSize::Large.width(f32::INFINITY))
        .h(opencode_ui::dialog::DialogSize::Large.height(f32::INFINITY))
        .shrink()
        .min_h(0.0)
        .radius(12.0)
        .fill(p.bg_base)
        .transition(Transition::none())
        .motion(rune::Spring::NONE)
        .escape_band(EscapeBand::MODAL)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .clip_rounded(12.0)
                // `.search-dialog`'s `dialog-header` (`#64882`): 14 pt above, 16 at the sides, 8 below the
                // title and its description, and Connect an integration at its end.
                .child(
                    row()
                        .key("manage-models-header")
                        .w_full()
                        .pt(14.0)
                        .px(16.0)
                        .pb(8.0)
                        .child(
                            col()
                                .grow(1.0)
                                .shrink()
                                .gap(2.0)
                                .child(
                                    text(opencode_i18n::t!("dialog.model.manage"))
                                        .font(TITLE)
                                        .color(p.text),
                                )
                                .child(
                                    text(opencode_i18n::t!("dialog.model.manage.description"))
                                        .font(DESCRIPTION)
                                        .color(p.muted),
                                ),
                        )
                        .children(connect_btn),
                )
                .child(search_el)
                // `settings-panel`: no bar, as Desktop hides it (`manage.tsx:134-135`, `settings.css:593-607`).
                // `on_scroll_offset` opts out of GPU pose-only scroll so `window_layout_with` wakes on band crossings.
                .child(
                    opencode_ui::scroller::scroller("manage-models-scroll").hidden(
                        col()
                            .w_full()
                            .grow(1.0)
                            .shrink()
                            .min_h(0.0)
                            .on_scroll_offset(|_| {}),
                        body,
                    ),
                ),
        )
}

#[inline(never)]
pub(super) fn modal_layers(p: &Pal, dialog: El) -> Vec<El> {
    let scrim = el()
        .key("manage-models-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(p.scrim)
        .transition(Transition::none());
    let modal = col()
        .key("manage-models-modal")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .px(16.0)
        .py(48.0)
        .center()
        .transition(Transition::none())
        .child(dialog)
        .raise();
    vec![scrim, modal]
}

#[inline(never)]
pub(super) fn header_trigger_face(p: &Pal, sec: &ManageSection<'_>, open: bool) -> El {
    let name: &str = if sec.free {
        opencode_i18n::t!("provider.connect.opencode.freeName")
    } else {
        sec.models
            .first()
            .map_or(sec.category.as_str(), |m| m.group.as_ref())
    };
    let first: &str = sec.models.first().map_or("", |m| m.key.as_ref());
    #[cfg(target_arch = "wasm32")]
    let glyph = super::split_bridge::provider_mark(first);
    #[cfg(not(target_arch = "wasm32"))]
    let glyph = Some(mark::mark(first));
    row()
        .key("trigger")
        .role("button")
        .expanded(open)
        .label(format!("{name} models"))
        .w_full()
        .min_h(36.0)
        .pl(12.0)
        .pr(40.0)
        .center_y()
        .radius(6.0)
        .child(
            row()
                .key("label")
                .gap(8.0)
                .center_y()
                .shrink()
                .min_w(0.0)
                .children(glyph.map(|g| icon(g, 16.0).color(p.icon)))
                .child(
                    text(name.to_owned())
                        .font(UI_MED)
                        .color(p.text)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                )
                .child(
                    opencode_ui::style::turn_icon(
                        icon(&ic::CHEVRON_DOWN, 14.0)
                            .key("chevron")
                            .color(p.icon_muted)
                            .ml(-2.0),
                        if open {
                            0.0
                        } else {
                            -std::f32::consts::FRAC_PI_2
                        },
                    )
                    .mirror_in_rtl(),
                ),
        )
}

#[inline(never)]
pub(super) fn more_button_face(p: &Pal, category: &str, menu_open: bool) -> El {
    el().key(more_key(category))
        .role("button")
        .label_static(opencode_i18n::t!("common.moreOptions"))
        .expanded(menu_open)
        // `<IconButton size="small">` (`provider-group.tsx:269`, `icon-button.css:29-33`): 20 × 20, radius 4.
        .size(20.0, 20.0)
        .radius(4.0)
        .center()
        .fill(if menu_open {
            p.pressed
        } else {
            Color::TRANSPARENT
        })
        .hover(if menu_open {
            Color::TRANSPARENT
        } else {
            p.hover
        })
        .press(p.pressed)
        .pin(None, Some(12.0), Some(16.0), None)
        .press_on_down()
        .child(icon(&ic::OUTLINE_DOTS, 16.0).color(p.icon_muted))
}

#[inline(never)]
pub(super) fn header_row(trigger: El, more: El) -> El {
    row()
        .key("header")
        .w_full()
        .padding(4.0)
        .center_y()
        .child(trigger)
        .child(more)
}

#[inline(never)]
pub(super) fn finish_provider_menu(
    knobs: &rune_knobs::Knobs,
    provider: &str,
    surface: El,
    opt0: El,
    opt1: El,
) -> El {
    let menu = surface
        .w(180.0)
        .focusable(true)
        .tab_index(-1)
        .no_focus_ring()
        .child(
            col()
                .w_full()
                .padding(MENU.inset)
                .gap(2.0)
                .child(opt0)
                .child(opt1),
        );
    pop::place(
        knobs,
        menu,
        &more_key(provider),
        Side::Bottom,
        Align::End,
        4.0,
    )
}

#[inline(never)]
pub(super) fn gap_el(category: &str, first: usize, count: usize) -> El {
    let mut first_buf = [0u8; 32];
    let first_suffix = format_index_key(b"-", first, &mut first_buf);
    with_stack_key_parts(&["manage-gap-", category, first_suffix.as_ref()], |k| {
        el().key(k)
    })
    .w_full()
    .h(count as f32 * MANAGE_ROW_H)
    .transition(Transition::none())
}

#[inline(never)]
pub(super) fn rows_wrap(p: &Pal, list: El) -> El {
    col()
        .key("models")
        .w_full()
        .px(8.0)
        .pb(8.0)
        .child(rune::rule(0.5, p.border).key("rows-rule").w_full())
        .child(list)
}

#[inline(never)]
pub(super) fn row_hash(host_type: TypeId, p: &Pal, key: &str, name: &str, shown: bool) -> u64 {
    let mut h = FxHasher::default();
    (
        host_type,
        p.theme,
        p.generation,
        p.dark,
        p.forced,
        p.readable,
    )
        .hash(&mut h);
    (
        opencode_i18n::locale().id(),
        opencode_i18n::direction() as u8,
        opencode_ui::style::touch_controls(),
        key,
        name,
        shown,
    )
        .hash(&mut h);
    h.finish()
}

#[inline(never)]
pub(super) fn paint_drag(pk: &mut Pickers, key: &str, shown: bool, d: &mut Drag, tx: &mut Tx) {
    if d.touch() || tx.button() != PointerButton::Primary {
        return tx.live_only();
    }
    let point = d.window_point();
    let from = d.data_xy();
    d.set_data_xy(point);
    match d.phase {
        Phase::Down => {
            let Some(m) = pk.manage.as_mut() else {
                return tx.live_only();
            };
            if let Some(effect) = m.paint.step(PaintEvent::RowPressed {
                key,
                visible: shown,
            }) {
                tx.instant();
                pk.set_manage_shown(vec![effect.key], effect.visible);
            }
            return;
        }
        Phase::Up if d.cancelled() => {
            if let Some(m) = pk.manage.as_mut() {
                let _ = m.paint.step(PaintEvent::PointerCancelled);
            }
            return tx.live_only();
        }
        Phase::Move | Phase::Up => {}
    }

    let effects = {
        let Some(m) = &pk.manage else {
            return tx.live_only();
        };
        m.paint.sweep(from, point, &|key, visible| {
            pk.catalog
                .models
                .find_key(key)
                .is_some_and(|model| super::is_model_visible(pk, model) != visible)
        })
    };
    if d.phase == Phase::Up
        && let Some(m) = pk.manage.as_mut()
    {
        let _ = m.paint.step(PaintEvent::PointerReleased);
    }
    let Some(first) = effects.first() else {
        return tx.live_only();
    };
    let visible = first.visible;
    tx.instant();
    pk.set_manage_shown(effects.into_iter().map(|effect| effect.key).collect(), visible);
}
