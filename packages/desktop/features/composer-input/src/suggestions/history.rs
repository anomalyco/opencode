//! Shift+↑'s list of sent prompts over the composer (`editor.tsx` `ComposerEditorPopover` with
//! `history`): a search field pinned over whole rows, the highlighted one previewed in the
//! draft. Focus leaving it for the draft keeps the preview to edit (`popover.close`); leaving
//! it for anywhere else puts the draft back (`popover.dismiss`).

use std::borrow::Cow;

use opencode_ui::popover::ViewportWindow;
use rune::{Color, Cx, El, TextStyle, Transition, Tx, col, el, row, text};
use session_view::composer::composer_fill;
use session_view::palette::{Elevate as _, Pal};
use session_view::scroller::{Bar, scroller};
use session_view::style::UI;

use super::SuggestionsHost;
use super::machine::Popover;
use super::popover::{boundary, max_height, suggest_search};

/// `palette-menu-row[data-size=compact]` (`palette-menu.css:40-67`): 28 tall, 8 in, 6 pt corners.
const ROW_H: f32 = 28.0;
const PAD: f32 = 6.0;
/// Row-count threshold above which [`view`] windows offscreen rows behind exact-height spacers.
const WINDOW_THRESHOLD: usize = 24;
/// `palette-menu-title`: 13 at 530 on the 16 pt compact line, -0.04 tracking.
const TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
/// A shell entry's title: the mono face at 440.
const SHELL_TITLE: TextStyle = TextStyle::new(13.0, 440.0).mono().lh(16.0).tracking(-0.04);

/// Trims and lowercases `query`, borrowing it without allocating when it is already lowercase ASCII.
fn fold_query(query: &str) -> Cow<'_, str> {
    let trimmed = query.trim();
    if trimmed.is_ascii() && !trimmed.as_bytes().iter().any(u8::is_ascii_uppercase) {
        Cow::Borrowed(trimmed)
    } else {
        Cow::Owned(trimmed.to_lowercase())
    }
}

/// Collects matching `(index, text)` history entries, newest first, mapped by `map`.
fn collect_matching<'a, T>(host: &'a dyn SuggestionsHost, query: &str, mut map: impl FnMut(usize, &'a str) -> T) -> Vec<T> {
    let query = fold_query(query);
    let entries = host.prompts().entries(host.shell_mode());
    let mut out = if query.is_empty() { Vec::with_capacity(entries.len()) } else { Vec::new() };
    for (i, entry) in entries.iter().enumerate() {
        if contains_fold(&entry.text, &query) {
            out.push(map(i, entry.text.as_str()));
        }
    }
    out
}

/// The sent prompts the history list's query finds, newest first, as row IDs (`history:<n>`),
/// without cloning prompt text.
pub fn history_ids(host: &dyn SuggestionsHost, query: &str) -> Vec<String> {
    collect_matching(host, query, |i, _| format!("history:{i}"))
}

/// The sent prompts the history list's query finds, newest first, by id (`history:<n>`) and
/// title (`interaction.ts` `suggestions`: the label and the description, lowercased).
pub fn history_rows(host: &dyn SuggestionsHost, query: &str) -> Vec<(String, String)> {
    collect_matching(host, query, |i, text| (format!("history:{i}"), text.to_owned()))
}

/// Parses a canonical `history:<index>` row ID (rejecting leading zeros and signs) so
/// `parse_history_id(id) == Some(i)` iff `id == format!("history:{i}")`.
fn parse_history_id(id: &str) -> Option<usize> {
    let rest = id.strip_prefix("history:")?;
    let bytes = rest.as_bytes();
    if bytes.is_empty() || (bytes.len() > 1 && bytes[0] == b'0') || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    rest.parse().ok()
}

/// Whether `id` names a currently matching history entry for `query`, without building row IDs
/// or cloning prompt text.
pub(super) fn has_history_id(host: &dyn SuggestionsHost, query: &str, id: &str) -> bool {
    let Some(index) = parse_history_id(id) else {
        return false;
    };
    let Some(entry) = host.prompts().entries(host.shell_mode()).get(index) else {
        return false;
    };
    let query = fold_query(query);
    contains_fold(&entry.text, &query)
}

/// The first (newest) matching history row ID for `query`, stopping at the first match instead of
/// scanning every entry or allocating the full ID list.
pub(super) fn first_history_id(host: &dyn SuggestionsHost, query: &str) -> Option<String> {
    let query = fold_query(query);
    host.prompts()
        .entries(host.shell_mode())
        .iter()
        .enumerate()
        .find_map(|(i, entry)| contains_fold(&entry.text, &query).then(|| format!("history:{i}")))
}

/// `hay.to_lowercase().contains(needle_lower)` for an already-lowercased `needle_lower`, without
/// allocating `hay.to_lowercase()` except for long-query/haystack Two-Way fallback or when
/// contextual Greek final sigma (`Σ` -> `ς`/`σ`) can affect a non-ASCII query.
fn contains_fold(hay: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    // Avoid quadratic `O(n * m)` worst-case scans by delegating long queries to `str::contains` (Two-Way).
    if needle_lower.len() > 32 && hay.len() > 128 {
        return hay.to_lowercase().contains(needle_lower);
    }
    let nb = needle_lower.as_bytes();
    let ascii_needle = needle_lower.is_ascii();
    // Only `İ` (`\u{0130}` -> `i\u{0307}`) and `K` (`\u{212A}` -> `k`) lowercase from non-ASCII
    // into ASCII, and UTF-8 multi-byte sequences never contain ASCII bytes. Check `nb` before
    // `hay.is_ascii()` so queries without `i` or `k` skip scanning the entire prompt twice.
    if ascii_needle && ((!nb.contains(&b'i') && !nb.contains(&b'k')) || hay.is_ascii()) {
        return hay.as_bytes().windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb));
    }
    if !ascii_needle && hay.contains('Σ') {
        return hay.to_lowercase().contains(needle_lower);
    }
    let mut needle_chars = needle_lower.chars();
    let Some(first) = needle_chars.next() else {
        return true;
    };
    let rest = needle_chars.as_str();
    let mut stream = hay.chars().flat_map(char::to_lowercase);
    while let Some(ch) = stream.next() {
        if ch == first {
            let mut probe = stream.clone();
            if rest.chars().all(|want| probe.next() == Some(want)) {
                return true;
            }
        }
    }
    false
}

struct PreparedHistory<'a> {
    rows: Vec<(usize, &'a str)>,
    active: Option<&'a str>,
    active_index: Option<usize>,
    font: TextStyle,
    lit: Color,
    list_h: f32,
}

fn prepare_history_view<'a>(host: &'a dyn SuggestionsHost, p: &Pal, boundary: Option<f32>) -> Option<PreparedHistory<'a>> {
    let Popover::History { list, .. } = &host.suggest().state else { return None };
    let rows = collect_matching(host, &list.query, |i, text| (i, text));
    let active = list.active.id();
    let active_index = active.and_then(parse_history_id);
    let font = if host.shell_mode() { SHELL_TITLE } else { TITLE };
    let lit = if p.dark { Color::WHITE.alpha(0.10) } else { p.hover };
    let limit = max_height(boundary.unwrap_or(2.0 * 320.0), true, true);
    let list_h = (rows.len().max(1) as f32 * ROW_H).min(limit - 2.0 * PAD - 28.0);
    Some(PreparedHistory { rows, active, active_index, font, lit, list_h })
}

fn on_pointed(host: &mut dyn SuggestionsHost, id: &str, tx: &mut Tx) {
    super::suggest_pointed(host, id, tx);
}

fn on_pick(host: &mut dyn SuggestionsHost, id: &str, tx: &mut Tx) {
    super::suggest_pick(host, id, tx);
}

fn row_shell(p: &Pal, id: &str, title: String, font: TextStyle, is_active: bool, lit: Color) -> El {
    row()
        .key(format!("history-row-{id}"))
        .role("option")
        .label(title.clone())
        .focus_selected(is_active)
        .w_full()
        .h(ROW_H)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(if is_active { lit } else { Color::TRANSPARENT })
        .child(text(title).font(font).color(p.text).truncate().grow(1.0).shrink().min_w(0.0))
}

fn frame_shell(p: &Pal, width: f32, list_h: f32, search: El, row_els: Vec<El>, windowed: bool) -> El {
    let mut items = col().key("history-list").role("listbox").label_static(opencode_i18n::t!("ui.promptInput.history")).w_full();
    if row_els.is_empty() {
        items = items.child(
            row()
                .key("empty")
                .h(28.0)
                .px(8.0)
                .center_y()
                .child(text(opencode_i18n::t!("ui.promptInput.noMatchingItems")).font(UI).color(p.muted)),
        );
    } else {
        items = items.children(row_els);
    }
    let mut viewport = col().w_full().h(list_h);
    if windowed {
        // Opt out of GPU pose-only scroll so `window_layout_with` wakes on band crossings.
        viewport = viewport.on_scroll_offset(|_| {});
    }
    col()
        .elevate(p.raised)
        .key("history")
        .above("composer", 8.0)
        .w(width)
        .padding(PAD)
        .radius(10.0)
        .fill(composer_fill(p))
        .clip_soft(0.0)
        .transition(Transition::none())
        .preserve_focus_on_press(true)
        .child(search)
        // `MenuScroll` (`editor.tsx:1314`).
        .child(scroller("history-scroll").bar(Bar::MenuScroll).build::<()>(p, viewport, items))
}

pub fn view<H: SuggestionsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Option<El> {
    let suggest = s.suggest();
    if !suggest.state.is_history() {
        return None;
    }
    let width = cx
        .layout_with("composer", |r| if r[2].is_finite() && r[2] > 0.0 { r[2].round().to_bits() } else { 0 })
        .map_or(0.0, f32::from_bits);
    let prepared = prepare_history_view(s, p, boundary(cx))?;
    let total_h = prepared.rows.len() as f32 * ROW_H;
    let window = (prepared.rows.len() > WINDOW_THRESHOLD)
        .then(|| ViewportWindow::read("history-scroll", "history-list", prepared.list_h).clamped(total_h, prepared.list_h));
    let mut row_els = Vec::with_capacity(if window.is_some() { 32 } else { prepared.rows.len() });
    let mut skipped: Option<(usize, usize)> = None;
    let flush_gap = |out: &mut Vec<El>, skipped: &mut Option<(usize, usize)>| {
        if let Some((first, n)) = skipped.take() {
            out.push(el().key(format!("history-gap-{first}")).w_full().h(n as f32 * ROW_H).transition(Transition::none()));
        }
    };
    for (idx, &(entry_idx, title)) in prepared.rows.iter().enumerate() {
        let y = idx as f32 * ROW_H;
        let is_active = prepared.active_index == Some(entry_idx);
        if !is_active && !window.is_none_or(|w| w.contains(y, ROW_H)) {
            if let Some((_, n)) = &mut skipped {
                *n += 1;
            } else {
                skipped = Some((idx, 1));
            }
            continue;
        }
        flush_gap(&mut row_els, &mut skipped);
        let id = format!("history:{entry_idx}");
        let pick = id.clone();
        let title = if title.is_empty() {
            opencode_i18n::t!("ui.promptInput.history.contextOnly").to_owned()
        } else {
            title.replace('\n', " ")
        };
        let row_el = row_shell(p, &id, title, prepared.font, is_active, prepared.lit);
        row_els.push(
            row_el
                .on_pointer_move_local(move |s: &mut H, _, tx: &mut Tx| on_pointed(s, &id, tx))
                .on_press(move |s: &mut H, tx: &mut Tx| on_pick(s, &pick, tx)),
        );
    }
    flush_gap(&mut row_els, &mut skipped);
    let active_key = prepared.active.map(|id| format!("history-row-{id}"));
    let search = suggest_search::<H>(
        p,
        &s.suggest().search,
        opencode_i18n::t!("ui.promptInput.history"),
        opencode_i18n::t!("ui.promptInput.history.search"),
        active_key.as_deref(),
    );
    Some(frame_shell(p, width, prepared.list_h, search, row_els, window.is_some()).on_press(|_: &mut H| {}))
}
