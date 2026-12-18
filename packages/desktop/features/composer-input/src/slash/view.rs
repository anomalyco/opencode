//! Windowed `/` command popover over the composer, matching `opencode_ui::popover::composer_popup`
//! (`ListSurface`, keycap trail, no section or lead) while reading directly from the shared
//! `Slash::projection` `Rc<[Item]>` so offscreen rows allocate no strings or `PopoverRow`s.

use std::rc::Rc;

use opencode_ui::keycap::{self, Size, Tone};
use opencode_ui::popover::{LIST, SEARCH_H, TOUCH_MENU_ROW_H, ViewportWindow, lit, surface};
use opencode_ui::scroller::scroller;
use opencode_ui::style::{UI, keyboard_inset, safe_area, touch_controls};
use rune::{Cx, El, TextStyle, Transition, Tx, col, el, row, text};
use session_view::palette::Pal;

use super::{Item, SlashHost, resolve_matches};
use crate::suggestions::machine::Popover;
use crate::suggestions::popover::{boundary, max_height, pick_suggestion, suggest_search};
use crate::suggestions::{SuggestionsHost, suggest_pointed};

const POPUP_KEY: &str = "commands";
const LIST_KEY: &str = "commands-list";
const SCROLL_KEY: &str = "commands-scroll";
/// Matches `opencode_ui::popover`'s `COMPOSER_WORDS` (13/24 regular, normal tracking).
const WORDS: TextStyle = TextStyle::new(13.0, 440.0).lh(24.0);
/// Matches `opencode_ui::popover`'s `COMPOSER_ROW_H` (`editor.tsx:72-82`).
const ROW_H: f32 = 28.0;
/// Matches `opencode_ui::popover`'s `COMPOSER_PAD` (`LIST.inset`).
const PAD: f32 = LIST.inset;
/// Matches `opencode_ui::popover`'s `COMPOSER_MAX_H`.
const MAX_H: f32 = 320.0;
/// Matches `opencode_ui::popover`'s `COMPOSER_EMPTY_H` (`editor.tsx:1376`).
const EMPTY_H: f32 = 32.0;
/// Row-count threshold above which offscreen rows collapse into exact-height spacers.
const WINDOW_THRESHOLD: usize = 24;

fn on_pointed(host: &mut dyn SuggestionsHost, id: &str, tx: &mut Tx) {
    suggest_pointed(host, id, tx);
}

fn on_pick(host: &mut dyn SuggestionsHost, id: &str, tx: &mut Tx) {
    pick_suggestion(host, id, tx);
}

fn flush_gap(out: &mut Vec<El>, skipped: &mut Option<(usize, usize)>, row_h: f32) {
    if let Some((first, n)) = skipped.take() {
        out.push(
            el().key(format!("popup-gap-{first}"))
                .w_full()
                .h(n as f32 * row_h)
                .transition(Transition::none()),
        );
    }
}

fn command_row<H: SuggestionsHost + 'static>(
    p: &Pal,
    item: &Item,
    row_h: f32,
    is_active: bool,
) -> El {
    let id: Rc<str> = Rc::from(item.id.as_str());
    let id_press = Rc::clone(&id);
    let label = if item.label.contains([
        '\n', '\r', '\x0B', '\x0C', '\u{0085}', '\u{2028}', '\u{2029}',
    ]) {
        rune::text::collapse_whitespace(&item.label).into_owned()
    } else {
        item.label.clone()
    };
    let mut words = row()
        .key("words")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(text(label).key("label").font(WORDS).color(p.text));
    // `Item.description` is already whitespace-collapsed when `slash_list` builds the projection.
    if !item.description.is_empty() {
        words = words.child(
            text(item.description.clone())
                .key("description")
                .font(WORDS)
                .color(p.muted)
                .truncate(),
        );
    }
    let trail = (!item.keycaps.is_empty()).then(|| {
        let tone = if is_active { Tone::Selected } else { Tone::Row };
        keycap::chord(p, &item.keycaps, Size::Sm, tone).key("keys")
    });
    row()
        .key(item.row_key.clone())
        .role("option")
        .label(item.label.clone())
        .focus_selected(is_active)
        .preserve_focus_on_press(true)
        // Rows reorder as search results arrive; they land in place rather than sliding.
        .instant_changes()
        .w_full()
        .h(row_h)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(LIST.row_radius)
        .fill(lit(p, is_active))
        .clip_soft(0.0)
        .child(words)
        .children(trail)
        // Pointer move highlights immediately (`onPointerMove`); not `on_hover` which animates fill.
        .on_pointer_move_local(move |s: &mut H, _, tx: &mut Tx| on_pointed(s, &id, tx))
        // Picks on release over the row it went down on (`editor.tsx:1388`, `onClick`); VoiceOver too.
        .on_press(move |s: &mut H, tx: &mut Tx| on_pick(s, &id_press, tx))
}

/// The `/` popover over the composer: each command's `/name`, its description, and its keys
/// in words at the end (`editor.tsx:1400-1402`: `keybind.join("+")`, muted).
pub fn commands_view<H: SlashHost + SuggestionsHost + 'static>(
    s: &H,
    p: &Pal,
    cx: &Cx<H>,
) -> Option<El> {
    let state = &s.slash_suggest().state;
    let list_state = state.commands()?;
    let query = list_state.query.as_str();
    let active = list_state.active.id();
    let has_search = matches!(state, Popover::CommandMenu(_));
    let width = cx
        .layout_with("composer", |r| {
            if r[2].is_finite() && r[2] > 0.0 {
                r[2].round().to_bits()
            } else {
                0
            }
        })
        .map_or(0.0, f32::from_bits);
    let timeline_h = boundary(cx);
    let (list, indices) = resolve_matches(s, query)?;
    let count = indices.as_ref().map_or(list.len(), |ids| ids.len());
    let row_h = if touch_controls() {
        TOUCH_MENU_ROW_H
    } else {
        ROW_H
    };
    let search_h = if has_search { SEARCH_H } else { 0.0 };
    let total_h = search_h + count as f32 * row_h + 2.0 * PAD;
    let mut h = total_h.min(max_height(
        timeline_h.unwrap_or(2.0 * MAX_H),
        has_search,
        false,
    ));
    if count > 0 {
        let top_inset = safe_area()[0];
        let kb_inset = keyboard_inset();
        if (top_inset > 0.0 || kb_inset > 0.0)
            && let Some(room) = rune::memo::window_layout_with("composer", move |r| {
                (r[1] - 8.0 - (top_inset + 8.0)).max(0.0)
            })
        {
            h = h.min(room);
        }
    }
    let window = (count > WINDOW_THRESHOLD)
        .then(|| ViewportWindow::read(SCROLL_KEY, LIST_KEY, h).clamped(total_h, h));
    let mut items = Vec::with_capacity(if window.is_some() { 32 } else { count });
    let mut active_key: Option<&str> = None;
    let mut y = PAD + search_h;
    let mut skipped: Option<(usize, usize)> = None;
    for idx in 0..count {
        let item = match &indices {
            Some(ids) => &list[ids[idx]],
            None => &list[idx],
        };
        let is_active = active == Some(item.id.as_str());
        if has_search && is_active && active_key.is_none() {
            active_key = Some(item.row_key.as_str());
        }
        if is_active || window.is_none_or(|w| w.contains(y, row_h)) {
            flush_gap(&mut items, &mut skipped, row_h);
            items.push(command_row::<H>(p, item, row_h, is_active).position_in_set(idx + 1, count));
        } else if let Some((_, n)) = &mut skipped {
            *n += 1;
        } else {
            skipped = Some((idx, 1));
        }
        y += row_h;
    }
    flush_gap(&mut items, &mut skipped, row_h);
    let label = opencode_i18n::t!("ui.promptInput.commands");
    // The commands menu searches in a field of its own, its placeholder the slash (`editor.tsx:201-211`).
    let search = has_search
        .then(|| suggest_search::<H>(p, &s.slash_suggest().search, label, "/", active_key));
    let list_el = col()
        .key(LIST_KEY)
        .w_full()
        .padding(PAD)
        .children(search)
        .children(items);
    let body = if count == 0 {
        list_el
            .child(
                row()
                    .key("empty")
                    .role("status")
                    .h(EMPTY_H)
                    .px(8.0)
                    .center_y()
                    .child(
                        text(opencode_i18n::t!("ui.promptInput.noMatchingItems"))
                            .font(UI)
                            .color(p.muted),
                    ),
            )
            .key(SCROLL_KEY)
    } else {
        // Rows scroll under the padding with no fade and no bar (`no-scrollbar`), cut where the height ends.
        let mut viewport = col().w_full().h(h).scroll_margin(PAD);
        if window.is_some() {
            // Opt out of GPU pose-only scroll so `window_layout_with` wakes on band crossings.
            viewport = viewport.on_scroll_offset(|_| {});
        }
        scroller(SCROLL_KEY).hidden(viewport, list_el)
    };
    Some(
        surface::<H>(p, LIST, POPUP_KEY, label)
            .role("listbox")
            .label(label)
            .above("composer", 8.0)
            .w(width)
            .clip_soft(0.0)
            .transition(Transition::none())
            // A press anywhere on it leaves the composer focused: a blur would close the popover
            // under the pointer before its row's press landed (Kit's Scrawl, Nov 8).
            .preserve_focus_on_press(true)
            .child(body)
            .on_press(|_: &mut H| {}),
    )
}
