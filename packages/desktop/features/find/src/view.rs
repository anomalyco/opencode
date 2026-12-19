//! Session header Find bar (`TimelineSearchBar`), match preview popover, and native Edit menu items.

use opencode_ui::find_bar::{COUNT_FONT, chrome_with_count, close_button_shell, input_base, step_button_shell};
use opencode_ui::focus::FocusExt;
use opencode_ui::keymap::Bind;
use opencode_ui::palette::{Elevate as _, kit};
use opencode_ui::style::INSTANT;
use opencode_ui::virtual_key::with_u64_key;
use rune::{
    Align, Color, Direction, El, MenuItem, PointerEvent, Shadow, Side, Span, Spring, TextStyle,
    Transition, Tx, WheelEvent, col, el, rich, row, text,
};
use session_view::palette::Pal;

use crate::FindHost;
use crate::preview::{self, MAX_MARKERS, PreviewEvent, Zone, bucket_of, build_card};

const PREVIEW_W: f32 = 336.0;
const RAIL_W: f32 = 24.0;
const RAIL_PAD_Y: f32 = 6.0;
const PROMPT_FONT: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const ROLE_FONT: TextStyle = TextStyle::new(11.0, 530.0).lh(16.0);
const SNIPPET_FONT: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0);

/// The session header's Find bar (`TimelineSearchBar`).
pub fn bar<H: FindHost + 'static>(s: &H, p: &Pal) -> Option<El> {
    let find = s.find();
    if !find.is_open() {
        return None;
    }
    let total = find.count();
    let previews = s.find_previews_enabled();
    let count_el = (!find.input.text.is_empty()).then(|| {
        let shown = if total > 0 { find.active_index() + 1 } else { 0 };
        // Until the worker has matched the rows off screen, the total isn't known.
        let label = if find.counting() { format!("{shown}/\u{2026}") } else { format!("{shown}/{total}") };
        if !previews || find.preview_count() == 0 {
            return text(label).key("find-count").font(COUNT_FONT).color(p.muted);
        }
        let open = find.preview_open();
        row()
            .key("find-count")
            .role("button")
            .label(opencode_i18n::t!("rune.a11y.find.match", at = shown, count = total))
            .h(20.0)
            .px(4.0)
            .center()
            .radius(4.0)
            .fill(if open { p.row_active } else { Color::TRANSPARENT })
            .hover(p.hover)
            .press(p.pressed)
            .hover_motion(INSTANT, INSTANT)
            .focus_inset(p)
            .preserve_focus_on_press(true)
            .on_hover_change(|s: &mut H, inside, tx: &mut Tx| preview::on_hover(s, Zone::Trigger, inside, tx))
            .on_press(|s: &mut H, tx: &mut Tx| preview::on_toggle_pin(s, tx))
            .on_wheel(|s: &mut H, ev: WheelEvent, tx: &mut Tx| preview::on_wheel(s, ev, tx))
            .child(text(label).font(COUNT_FONT).color(if open { p.text } else { p.muted }))
    });
    let input = input_base(p, "find", &find.input, opencode_i18n::t!("session.search.placeholder"), s.spellcheck())
        .on_edit(|s: &mut H| &mut s.find_mut().input)
        .on_input_change(|s: &mut H, tx: &mut Tx| crate::typed(s, tx))
        .on_input_key(|s: &mut H, ev, tx| crate::input_key(s, ev, tx))
        .on_focus_change(|s: &mut H, focused, tx: &mut Tx| {
            if !focused
                && s.find().preview_pinned()
                && preview::dispatch(s, PreviewEvent::Close, Some(tx))
            {
                tx.instant();
            }
        });
    let close = close_button_shell(p, "find").on_press(|s: &mut H, tx: &mut Tx| crate::close(s, tx));
    let enabled = total > 0;
    let step = |up: bool| {
        let b = step_button_shell(p, "find", up, enabled);
        if enabled {
            b.on_press(move |s: &mut H, tx: &mut Tx| {
                // Keep focus in the Find field when stepping by pointer (`onMouseDown -> preventDefault`).
                s.find_mut().input.focused = true;
                tx.focus("find-input", false);
                crate::step(s, if up { -1 } else { 1 }, tx);
            })
        } else {
            b
        }
    };
    Some(chrome_with_count(
        p,
        "find-bar",
        "find",
        None,
        find.input.focused,
        count_el,
        input,
        [step(true), step(false)],
        close,
    ))
}

/// Anchored match preview card + compact marker rail shown while hovering or pinning `find-count`.
pub fn preview_overlay<H: FindHost + 'static>(s: &H, p: &Pal) -> Option<El> {
    if !s.find_previews_enabled() {
        return None;
    }
    let find = s.find();
    let index = find.preview_index()?;
    let results = find.complete_results()?;
    let card = build_card(results, index)?;
    let width = rune::memo::layout_size("zoom")
        .filter(|r| r[0] > 0.0)
        .map_or(PREVIEW_W, |[w, _]| (w - 16.0).clamp(0.0, PREVIEW_W));

    let title_el = match card.prompt {
        Some(prompt) => text(prompt)
            .key("find-preview-prompt")
            .font(PROMPT_FONT)
            .color(p.text)
            .truncate_fade()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .dir(Direction::Auto),
        None => {
            let role = if card.is_user {
                opencode_i18n::t!("rune.find.preview.prompt")
            } else {
                opencode_i18n::t!("rune.find.preview.reply")
            };
            text(role)
                .key("find-preview-prompt")
                .font(ROLE_FONT)
                .color(p.muted)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
        }
    };
    let header = row()
        .key("find-preview-header")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(title_el)
        .child(text(card.ordinal).key("find-preview-ordinal").font(COUNT_FONT).color(p.muted));

    let spans: Vec<Span> = card
        .marks
        .into_iter()
        .map(|r| Span::new(r.start, r.end).bg(p.accent, 2.0).color(p.bg_deep).weight(530.0))
        .collect();
    let snippet = rich(card.snippet, spans)
        .key("find-preview-snippet")
        .font(SNIPPET_FONT)
        .color(p.muted)
        .wrap()
        .max_lines(3)
        .w_full()
        .dir(Direction::Auto);

    let card_el = col()
        .key("find-preview-card")
        .role("button")
        .label(opencode_i18n::t!("rune.a11y.find.match", at = index + 1, count = results.total))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .px(10.0)
        .py(8.0)
        .gap(4.0)
        .radius(6.0)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .focusable(false)
        .preserve_focus_on_press(true)
        .on_press(|s: &mut H, tx: &mut Tx| {
            if let Some(i) = s.find().preview_index() {
                preview::on_jump(s, i, tx);
            }
        })
        .child(header)
        .child(snippet);

    let sep = el().key("find-preview-sep").w(1.0).my(6.0).fill(p.border_muted);
    let surface = row()
        .key("find-preview")
        .role("dialog")
        .label_static(opencode_i18n::t!("rune.find.preview.label"))
        .w(width)
        .items_stretch()
        .radius(8.0)
        .fill(p.layer1)
        .transition(Transition::none())
        .motion(Spring::NONE)
        .instant_changes()
        .preserve_focus_on_press(true)
        .on_press(|_: &mut H| {})
        .child(card_el)
        .child(sep)
        .child(build_rail::<H>(p, results.total, index, find.active_index()));
    let surface = if kit(p).forced.is_some() {
        surface.box_shadow(Shadow { spread: 1.0, color: p.text, ..Shadow::default() })
    } else {
        surface.elevate(p.floating)
    };

    Some(
        col()
            .key("find-preview-wrap")
            .pt(6.0)
            .transition(Transition::none())
            .motion(Spring::NONE)
            .preserve_focus_on_press(true)
            .on_hover_change(|s: &mut H, inside, tx: &mut Tx| preview::on_hover(s, Zone::Surface, inside, tx))
            .on_wheel(|s: &mut H, ev: WheelEvent, tx: &mut Tx| preview::on_wheel(s, ev, tx))
            .child(surface)
            .anchored_fit("find-count", Side::Bottom, Align::End, 0.0)
            .anchored_round(),
    )
}

fn build_rail<H: FindHost + 'static>(p: &Pal, total: usize, cur: usize, active: usize) -> El {
    let slots = total.min(MAX_MARKERS);
    let preview_slot = bucket_of(cur, total);
    let active_slot = bucket_of(active, total);
    let bucketed = total > MAX_MARKERS;
    let slot_h = (84.0 / slots.max(1) as f32).clamp(4.0, 18.0);
    let mut rail = col()
        .key("find-preview-rail")
        .w(RAIL_W)
        .py(RAIL_PAD_Y)
        .px(3.0)
        .items_center()
        .preserve_focus_on_press(true);
    if bucketed {
        rail = rail
            .on_pointer_move_local(|s: &mut H, ev: PointerEvent, tx: &mut Tx| {
                let n = s.find().preview_count();
                if n == 0 {
                    tx.live_only();
                    return;
                }
                let idx = preview::index_for_rail_y(ev.y - RAIL_PAD_Y, (ev.h - 2.0 * RAIL_PAD_Y).max(1.0), n);
                preview::on_select(s, idx, tx);
            })
            .on_press(|s: &mut H, tx: &mut Tx| {
                if let Some(i) = s.find().preview_index() {
                    preview::on_jump(s, i, tx);
                }
            });
    }
    for slot in 0..slots {
        let (bw, bh, fill) = if slot == preview_slot {
            (14.0, 3.0, p.accent)
        } else if slot == active_slot {
            (10.0, 2.0, p.accent.alpha(0.45))
        } else {
            (8.0, 2.0, p.faint.alpha(0.45))
        };
        let marker = with_u64_key("find-marker-", slot as u64, |k| row().key(k))
            .w_full()
            .h(slot_h)
            .center()
            .radius(2.0)
            .hover(p.hover)
            .press(p.pressed)
            .hover_motion(INSTANT, INSTANT)
            .focusable(false)
            .preserve_focus_on_press(true)
            .child(el().size(bw, bh).radius(1.5).fill(fill));
        let marker = if bucketed {
            marker.on_press(move |s: &mut H, tx: &mut Tx| preview::on_jump_slot(s, slot, tx))
        } else {
            marker
                .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| {
                    if inside {
                        preview::on_select(s, slot, tx);
                    } else {
                        tx.live_only();
                    }
                })
                .on_press(move |s: &mut H, tx: &mut Tx| preview::on_jump(s, slot, tx))
        };
        rail = rail.child(marker);
    }
    rail
}

fn keyed<H: 'static>(item: MenuItem<H>, bind: Bind) -> MenuItem<H> {
    match bind.shortcut() {
        Some(keys) => item.key_equivalent(keys),
        None => item,
    }
}

/// Native macOS Edit menu items (`keys_first` so focused fields and `on_key` see them first),
/// with the keys their commands have now: a group after Select All, ahead of the items AppKit
/// adds to the menu's end (AutoFill, Dictation, Emoji & Symbols).
pub fn menu_items<H: FindHost + 'static>() -> Vec<MenuItem<H>> {
    let item = |title, id, key: Bind, f: fn(&mut H, &mut Tx)| {
        keyed(MenuItem::new(title, f).id(id).menu("Edit").after("selectAll:"), key).keys_first()
    };
    [
        MenuItem::separator().menu("Edit").after("selectAll:"),
        item(opencode_i18n::t!("rune.menu.edit.find"), "Edit/Find", Bind::Find, |s, tx| crate::open_from_menu(s, tx)),
        item(opencode_i18n::t!("rune.menu.edit.findNext"), "Edit/FindNext", Bind::FindNext, |s, tx| crate::step(s, 1, tx)),
        item(opencode_i18n::t!("rune.menu.edit.findPrevious"), "Edit/FindPrevious", Bind::FindPrev, |s, tx| crate::step(s, -1, tx)),
    ]
    .into()
}
