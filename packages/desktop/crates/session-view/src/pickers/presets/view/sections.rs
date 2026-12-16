//! Viewport layout for preset rows, group headings, and search notices.

use rune::{El, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::rows::memo_preset_row;
use super::{HEADING, ROW_TEXT, SMALL, alt_label, heading_key, keys_label, speed_icon};
use crate::palette::Pal;
use crate::pickers::presets::reorder::{EDGE, Placement, ROW_H as PRESET_ROW_H};
use crate::pickers::presets::state::{Entry, PresetView, Row, RowKind, row_offer};
use crate::pickers::presets::{
    Offer, Preset, STAR, Speed, same_preset, speed_name, speed_query, tune,
};
use crate::pickers::{PickerHost, Pickers};
use crate::popover as pop;

const PRESET_BANNER_EST_H: f32 = 34.0;
/// A space between two words of [`SMALL`] text laid out as separate elements.
const NOTE_WORD_GAP: f32 = 3.0;

/// Only adjacent saved favorites can trade places. A heading ends the run, as do Recent
/// and the current, unstarred model. Catalog copies also carry `RowKind::Preset`.
fn favorite(entry: &Entry<'_>) -> Option<usize> {
    if let Entry::Row { row, .. } = entry
        && let RowKind::Preset(index) = row.kind
        && !row.is_catalog_row()
    {
        return Some(index);
    }
    None
}

struct RowRenderArgs<'a> {
    row: &'a Row<'a>,
    number: Option<usize>,
    host: Option<&'a str>,
    is_active: bool,
    is_cur: bool,
    highlight_q: &'a str,
    show_effort: bool,
    drag: Option<(usize, Placement)>,
    offered: &'a [Speed],
    offer: Option<&'a Offer>,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn list_section_inner(
    p: &Pal,
    pk: &Pickers,
    view: PresetView,
    query: &str,
    entry_list: &[Entry<'_>],
    active: Option<&Row<'_>>,
    current: Option<&Preset>,
    max_h: f32,
    render_row: &dyn Fn(RowRenderArgs<'_>) -> El,
    wire_dismiss: &dyn Fn(El) -> El,
) -> El {
    let (_, speed_rest) = speed_query(query);
    let highlight_q = if speed_rest.is_empty() {
        query
    } else {
        speed_rest.as_str()
    };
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
                .child(
                    text(opencode_i18n::t!("dialog.model.empty"))
                        .font(ROW_TEXT)
                        .color(p.faint),
                ),
        );
    } else {
        let mut total_h = 8.0_f32;
        for (idx, entry) in entry_list.iter().enumerate() {
            total_h += match entry {
                Entry::Heading { .. } => {
                    if idx == 0 {
                        24.0
                    } else {
                        30.0
                    }
                }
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
                Entry::Row {
                    row: r,
                    number,
                    host,
                } => {
                    let is_active = active.is_some_and(|a| a.id == r.id);
                    let is_cur = same_preset(Some(&r.preset), current);
                    let drag = if view == PresetView::Presets
                        && !r.is_catalog_row()
                        && (idx > 0 && favorite(&entry_list[idx - 1]).is_some()
                            || entry_list.get(idx + 1).and_then(favorite).is_some())
                    {
                        favorite(entry).map(|i| (i, pk.preset_menu.drag.placement(i)))
                    } else {
                        None
                    };
                    // Keep the pressed slot mounted while edge scrolling past it.
                    if is_active
                        || is_cur
                        || matches!(drag, Some((_, Placement::Lifted(_))))
                        || window.contains(y, PRESET_ROW_H)
                    {
                        body = flush_gap(body, &mut skipped);
                        let offered = if r.preset.speed.is_some() {
                            pk.speeds_for(&r.model.key)
                        } else {
                            Vec::new()
                        };
                        let offer = row_offer(pk, r.model, r.preset.speed.as_deref());
                        let show_effort = !r.is_offer_row()
                            && (matches!(r.kind, RowKind::Preset(_))
                                || r.preset.variant.is_some()
                                || is_cur);
                        body = body.child(render_row(RowRenderArgs {
                            row: r,
                            number: *number,
                            host: host.as_deref(),
                            is_active,
                            is_cur,
                            highlight_q,
                            show_effort,
                            drag,
                            offered: &offered,
                            offer: offer.as_ref(),
                        }));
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
                            .child(
                                text(label.clone())
                                    .font(HEADING)
                                    .color(p.faint)
                                    .truncate_fade()
                                    .shrink()
                                    .min_w(0.0),
                            )
                            .children(
                                count
                                    .map(|n| text(n.to_string()).font(HEADING).color(p.icon_faint)),
                            ),
                    );
                    y += h;
                }
                Entry::Moved => {
                    body = flush_gap(body, &mut skipped);
                    let note = opencode_i18n::t!("model.presets.speeds.note");
                    let kbd = tune::kbd_chip(p, &keys_label(&[alt_label(), "F"]));
                    let dismiss = wire_dismiss(
                        el().key("model-presets-dismiss")
                            .role("button")
                            .label_static(opencode_i18n::t!("common.dismiss"))
                            .tab_index(-1)
                            .preserve_focus_on_press(true)
                            .size(20.0, 20.0)
                            .radius(4.0)
                            .center()
                            .hover(p.hover)
                            .child(icon(&ic::CLOSE, 14.0).color(p.icon_muted)),
                    );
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
                            .child(speed_icon(p, 1))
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
                                        text(word.to_owned())
                                            .font(SMALL)
                                            .color(p.muted)
                                            .wrap()
                                            .shrink()
                                            .min_w(0.0)
                                    }))
                                    .child(kbd),
                            )
                            .child(dismiss),
                    );
                    y += PRESET_BANNER_EST_H;
                }
                Entry::Found { speed, count } => {
                    body = flush_gap(body, &mut skipped);
                    let bolts = match speed.as_str() {
                        "flex" | "standby" => 0,
                        "ultrafast" => 2,
                        _ => 1,
                    };
                    let sp_name = speed_name(Some(speed));
                    let msg = if *count > 0 {
                        opencode_i18n::plural!(
                            "model.presets.speeds.found",
                            *count,
                            speed = sp_name
                        )
                    } else {
                        opencode_i18n::t!("model.presets.speeds.none", speed = sp_name)
                    };
                    body = body.child(note_banner(
                        p,
                        "model-presets-found",
                        speed_icon(p, bolts),
                        msg,
                    ));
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
                    body = body.child(note_banner(
                        p,
                        "model-presets-offered",
                        icon(&STAR, 16.0).color(p.icon_muted),
                        msg,
                    ));
                    y += PRESET_BANNER_EST_H;
                }
            }
        }
        body = flush_gap(body, &mut skipped);
    }

    // Opt out of GPU pose-only scroll so `window_layout_with` wakes on band crossings.
    let viewport = col()
        .w_full()
        .max_h(max_h)
        .shrink()
        .min_h(0.0)
        .on_scroll_offset(|_| {})
        .scroll_drag_auto_scroll(
            rune::DragAutoScroll::new(EDGE, 360.0)
                .on_pointer_drag(pk.preset_menu.drag.can_scroll()),
        );
    crate::scroller::scroller("model-presets-scroll").hidden(viewport, body)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn list_section<S: PickerHost>(
    s: &S,
    p: &Pal,
    view: PresetView,
    single: bool,
    query: &str,
    entry_list: &[Entry<'_>],
    active: Option<&Row<'_>>,
    current: Option<&Preset>,
    max_h: f32,
) -> El {
    let pk = s.pickers();
    list_section_inner(
        p,
        pk,
        view,
        query,
        entry_list,
        active,
        current,
        max_h,
        &|a| {
            memo_preset_row::<S>(
                p,
                pk,
                a.row,
                a.number,
                a.host,
                view,
                single,
                a.is_active,
                a.is_cur,
                a.highlight_q,
                a.show_effort,
                a.drag,
                a.offered,
                a.offer,
            )
        },
        &|btn| {
            btn.on_press(|s: &mut S, tx: &mut Tx| {
                tx.instant();
                s.pickers_mut().presets_store.note_speeds();
            })
        },
    )
}

fn note_banner(p: &Pal, key: &'static str, glyph: El, msg: String) -> El {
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
        .child(glyph)
        .child(
            text(msg)
                .font(SMALL)
                .color(p.muted)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        )
}
