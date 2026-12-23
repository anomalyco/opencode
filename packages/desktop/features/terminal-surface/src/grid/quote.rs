//! Where a terminal quote's comment editor stands: beside the rows the quote came from, as
//! official's does (`packages/gui-plugins/src/terminal/quote.tsx:112-122` hands the composer an
//! anchor; `quote-machine.ts` `anchorOf`, `selectQuoteSourcePlace` and `quotePosition` place it
//! from the selection's first and last cells, inside the terminal's bounds).

use opencode_ui::keymap::modifier_label;
use opencode_ui::palette::{Elevate, Pal};
use opencode_ui::style::{OUTLINE_QUOTE, composer_fill};
use rune::{Anim, El, Spring, TextStyle, Transition, Tx, el, icon, row, text};
use terminal::{SelectionOp, TerminalSnapshot};

use crate::{TerminalSurfaceHost, ops};

const INSTANT: Anim = Anim::INSTANT;
const QUOTE_BUTTON: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);

/// The mark the editor measures from: the top left of the first quoted row.
pub const ORIGIN_KEY: &str = "terminal-quote-origin";

/// The quoted rows' place, for the comment editor (`ComposerQuoteAnchor`).
#[derive(Clone, Debug, PartialEq)]
pub struct QuotePlace {
    /// The element the editor stays inside: the terminal's pane (`quotePosition`'s `bounds`).
    pub bounds: &'static str,
    /// The element `boxes` are measured from.
    pub origin: &'static str,
    /// One row: its selected cells' box. More rows: the first and the last row at the column
    /// the selection ends in, which the editor is centred on (`quotePosition`'s `center`).
    pub boxes: Vec<[f32; 4]>,
    /// The selection is one row: the editor goes above it, else below its end.
    pub single: bool,
}

/// Where the quoted rows stood when they were read (`QuoteSource`, `quote-machine.ts:46-52`):
/// the first row in the view, the rows scrolled above the view, the bytes written so far and
/// the grid's size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct QuoteSource {
    row: u16,
    offset: u64,
    written: u64,
    grid: (u16, u16),
}

impl QuoteSource {
    #[inline]
    pub(crate) fn matches_snap(self, snap: &TerminalSnapshot) -> bool {
        self.written == snap.written && self.grid == (snap.cols, snap.rows)
    }
}

impl crate::TerminalTab {
    /// The quote last taken with its comment editor, while its rows still hold. The screen is
    /// drawn again when it changes: the mark the editor measures from is on the screen in the
    /// frame the editor opens, not when the shell next draws.
    pub fn quote_source(&self) -> Option<QuoteSource> {
        self.quote_source.get()
    }
}

/// The selection's place in `snap`.
pub(crate) fn place(snap: &TerminalSnapshot, cell_w: f32, cell_h: f32) -> Option<(QuoteSource, QuotePlace)> {
    let rows: Vec<(usize, u16, u16)> = snap.screen_rows.iter().enumerate()
        .filter_map(|(r, row)| {
            let mut selected = row.bg_spans.iter().filter(|s| s.selected);
            let first = selected.next()?;
            Some((r, first.start_col, selected.last().unwrap_or(first).end_col))
        })
        .collect();
    let (&(top, start, first_end), &(bottom, _, end)) = (rows.first()?, rows.last()?);
    let single = top == bottom;
    let end_x = f32::from(end) * cell_w;
    let boxes = if single {
        vec![[f32::from(start) * cell_w, 0.0, f32::from(first_end.saturating_sub(start)) * cell_w, cell_h]]
    } else {
        vec![[end_x, 0.0, 0.0, cell_h], [end_x, (bottom - top) as f32 * cell_h, 0.0, cell_h]]
    };
    let source = QuoteSource { row: top as u16, offset: snap.scrollbar.offset, written: snap.written, grid: (snap.cols, snap.rows) };
    Some((source, QuotePlace { bounds: super::VIEWPORT_KEY, origin: ORIGIN_KEY, boxes, single }))
}

/// The mark at the first quoted row's top left in the screen's layer, in or out of view. None
/// once output was written or the grid resized since the read: either can move or evict the
/// rows, and the editor then stands at the composer (`selectQuoteSourcePlace`,
/// `quote-machine.ts:258-281`). Scrolling moves the rows by whole rows, and the mark with them.
pub(super) fn origin(snap: &TerminalSnapshot, source: QuoteSource, cell_h: f32, row_offset: u16) -> Option<El> {
    #[cfg(target_arch = "wasm32")]
    {
        crate::split_bridge::quote_origin(snap, source, cell_h, row_offset)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        origin_impl(snap, source, cell_h, row_offset)
    }
}

pub(crate) fn origin_impl(snap: &TerminalSnapshot, source: QuoteSource, cell_h: f32, row_offset: u16) -> Option<El> {
    if source.written != snap.written || source.grid != (snap.cols, snap.rows) {
        return None;
    }
    let row = i64::from(source.row) + source.offset as i64 - snap.scrollbar.offset as i64 - i64::from(row_offset);
    Some(el().key(ORIGIN_KEY).absolute(0.0, row as f32 * cell_h).size(1.0, 1.0).inert())
}

/// How [`take_selection`] updates `TerminalTab::quote_source` when consuming a selection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum QuoteSourceMode {
    /// Context-menu quote: leave `quote_source` untouched.
    Preserve,
    /// Alt-click toolbar quote: clear `quote_source` without capturing an anchor.
    Clear,
    /// Toolbar quote: capture an anchor at `(cell_w, cell_h)` and store it in `quote_source`.
    Capture(f32, f32),
}

pub(crate) fn take_selection(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    mode: QuoteSourceMode,
) -> Option<(String, Option<QuotePlace>)> {
    let t = ops::terminal_tab_mut(host, wk, tid)?;
    let text = t.session.selected_text()?;
    let placed = match mode {
        QuoteSourceMode::Preserve => None,
        QuoteSourceMode::Clear => {
            t.quote_source.set(None);
            None
        }
        QuoteSourceMode::Capture(cw, ch) => {
            // The editor opens beside the rows the quote came from (`quote.tsx`'s anchor): read
            // where they are before the selection goes.
            let found = place(&t.session.snapshot(), cw, ch);
            t.quote_source.set(found.as_ref().map(|(source, _)| *source));
            found.map(|(_, place)| place)
        }
    };
    t.session.select(SelectionOp::Clear);
    Some((text, placed))
}

fn handle_quote_press(host: &mut dyn TerminalSurfaceHost, ws_key: &str, tab_id: &str, cell: (f32, f32), tx: &mut Tx) {
    // The button's click opens the quote's comment editor; with Alt held it skips the comment,
    // as its tooltip says (`quote.tsx`: `skipComment: event.altKey`).
    let comment = !tx.mods().alt;
    let mode = if comment { QuoteSourceMode::Capture(cell.0, cell.1) } else { QuoteSourceMode::Clear };
    #[cfg(target_arch = "wasm32")]
    let Some((text, place)) = crate::split_bridge::core_ops::take_selection_quote(host, ws_key, tab_id, mode) else {
        return;
    };
    #[cfg(not(target_arch = "wasm32"))]
    let Some((text, place)) = take_selection(host, ws_key, tab_id, mode) else {
        return;
    };
    // A selection whose rows can't be read still opens its editor, at the composer.
    let place = comment.then(|| place.unwrap_or_else(|| QuotePlace { bounds: super::VIEWPORT_KEY, origin: ORIGIN_KEY, boxes: Vec::new(), single: true }));
    host.quote_terminal_selection(&text, place, tx);
}

/// Floating Quote button matching Desktop's `TerminalQuote` toolbar.
#[cfg(target_arch = "wasm32")]
pub(crate) fn render_bar_impl<H: 'static>(p: &Pal, ws_key: &str, tab_id: &str, cell: (f32, f32)) -> El {
    let (wk, tid) = (ws_key.to_owned(), tab_id.to_owned());
    let button = quote_button_shell(p).on_press(move |app: &mut H, tx: &mut Tx| {
        crate::split_bridge::core_ops::with_host_mut(app, |h| handle_quote_press(h, &wk, &tid, cell, tx));
    });
    quote_toolbar_shell(p, button)
}

/// Floating Quote button matching Desktop's `TerminalQuote` toolbar.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn render_bar_impl<H: TerminalSurfaceHost + 'static>(p: &Pal, ws_key: &str, tab_id: &str, cell: (f32, f32)) -> El {
    let (wk, tid) = (ws_key.to_owned(), tab_id.to_owned());
    let button = quote_button_shell(p)
        .on_press(move |app: &mut H, tx: &mut Tx| handle_quote_press(app, &wk, &tid, cell, tx));
    quote_toolbar_shell(p, button)
}

fn quote_button_shell(p: &Pal) -> El {
    row()
        .key("quote-add")
        .role("button")
        .label_static(opencode_i18n::t!("session.quote.add"))
        .help(opencode_i18n::t!("session.quote.addWithoutComment"))
        .help_keys([modifier_label(rune::ChordMod::Alt)])
        .h(24.0)
        .px(9.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .child(icon(&OUTLINE_QUOTE, 16.0).color(p.text))
        .child(text(opencode_i18n::t!("session.quote.add")).font(QUOTE_BUTTON).color(p.text))
}

fn quote_toolbar_shell(p: &Pal, button: El) -> El {
    row()
        .key("quote-toolbar")
        .role("toolbar")
        .label_static(opencode_i18n::t!("session.quote.actions"))
        .padding(2.0)
        .gap(2.0)
        .center_y()
        .radius(8.0)
        .fill(composer_fill(p))
        .elevate(p.raised)
        .transition(Transition::none())
        .motion(Spring::NONE)
        .opacity_motion(INSTANT)
        .keeps_text_selection()
        .child(button)
}
