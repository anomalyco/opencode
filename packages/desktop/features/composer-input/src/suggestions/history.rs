//! Shift+↑'s list of sent prompts over the composer (`editor.tsx` `ComposerEditorPopover` with
//! `history`): a search field pinned over whole rows, the highlighted one previewed in the
//! draft. Focus leaving it for the draft keeps the preview to edit (`popover.close`); leaving
//! it for anywhere else puts the draft back (`popover.dismiss`).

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

/// The sent prompts the history list's query finds, newest first, by id (`history:<n>`) and
/// title (`interaction.ts` `suggestions`: the label and the description, lowercased).
pub fn history_rows(host: &dyn SuggestionsHost, query: &str) -> Vec<(String, String)> {
    let query = query.trim().to_lowercase();
    host.prompts()
        .entries(host.shell_mode())
        .iter()
        .enumerate()
        .filter(|(_, e)| contains_fold(&e.text, &query))
        .map(|(i, e)| (format!("history:{i}"), e.text.clone()))
        .collect()
}

/// `hay.to_lowercase().contains(needle_lower)` for an already-lowercased `needle_lower`: a
/// zero-alloc ASCII byte scan when both are ASCII, the Unicode lowercase otherwise.
fn contains_fold(hay: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if hay.is_ascii() && needle_lower.is_ascii() {
        let nb = needle_lower.as_bytes();
        return hay.as_bytes().windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb));
    }
    hay.to_lowercase().contains(needle_lower)
}

struct PreparedHistory {
    rows: Vec<(String, String)>,
    active: Option<String>,
    font: TextStyle,
    lit: Color,
    list_h: f32,
}

fn prepare_history_view(host: &dyn SuggestionsHost, p: &Pal, boundary: Option<f32>) -> Option<PreparedHistory> {
    let Popover::History { list, .. } = &host.suggest().state else { return None };
    let rows = history_rows(host, &list.query);
    let active = list.active.id().map(str::to_owned);
    let font = if host.shell_mode() { SHELL_TITLE } else { TITLE };
    let lit = if p.dark { Color::WHITE.alpha(0.10) } else { p.hover };
    let limit = max_height(boundary.unwrap_or(2.0 * 320.0), true, true);
    let list_h = (rows.len().max(1) as f32 * ROW_H).min(limit - 2.0 * PAD - 28.0);
    Some(PreparedHistory { rows, active, font, lit, list_h })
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
    if !suggest.state.is_open() {
        let height = if s.has_composer() {
            cx.layout_with("composer", |r| {
                (r[3].is_finite() && r[3] > 0.0).then(|| r[3].round().to_bits())
            })
            .flatten()
            .map(f32::from_bits)
            .filter(|&h| h > 0.0)
        } else {
            None
        };
        suggest.composer_height.set(height);
    }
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
    for (idx, (id, title)) in prepared.rows.iter().enumerate() {
        let y = idx as f32 * ROW_H;
        let is_active = prepared.active.as_deref() == Some(id.as_str());
        if !is_active && !window.is_none_or(|w| w.contains(y, ROW_H)) {
            if let Some((_, n)) = &mut skipped {
                *n += 1;
            } else {
                skipped = Some((idx, 1));
            }
            continue;
        }
        flush_gap(&mut row_els, &mut skipped);
        let (point, pick) = (id.clone(), id.clone());
        let title = if title.is_empty() {
            opencode_i18n::t!("ui.promptInput.history.contextOnly").to_owned()
        } else {
            title.replace('\n', " ")
        };
        row_els.push(
            row_shell(p, id, title, prepared.font, is_active, prepared.lit)
                .on_pointer_move_local(move |s: &mut H, _, tx: &mut Tx| on_pointed(s, &point, tx))
                .on_press(move |s: &mut H, tx: &mut Tx| on_pick(s, &pick, tx)),
        );
    }
    flush_gap(&mut row_els, &mut skipped);
    let active_key = prepared.active.as_deref().map(|id| format!("history-row-{id}"));
    let search = suggest_search::<H>(
        p,
        &s.suggest().search,
        opencode_i18n::t!("ui.promptInput.history"),
        opencode_i18n::t!("ui.promptInput.history.search"),
        active_key.as_deref(),
    );
    Some(frame_shell(p, width, prepared.list_h, search, row_els, window.is_some()).on_press(|_: &mut H| {}))
}
