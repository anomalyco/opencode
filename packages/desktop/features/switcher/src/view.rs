//! The palette drawn as Desktop's `CommandPaletteView` (`shell/commands/dialog.tsx`): the compact
//! dialog (`dialog.css:141-234`) over `SearchList` (`ui/forms/search-list/search-list.css`), its
//! rows `PaletteRow` with `palette-menu.css`'s title and `keybind.css`'s chips.

use opencode_i18n::t;
use opencode_ui::dialog as dlg;
use opencode_ui::palette::Pal;
use opencode_ui::style::{UI, UI_SMALL, touch_controls};
use opencode_ui::virtual_key::{format_u64, with_prefixed_key, with_stack_key_parts};
use opencode_ui::widgets::DialogSize;
use rune::{Cx, Direction, El, RetainedRegion, Span, TextStyle, Tx, col, el, row, text};

mod entry_row;
mod memo;
mod parts;
mod scope;
mod snippet;
mod tabs;

use memo::memo_row;
use snippet::{SNIPPET_H, SnippetQuery, snippet};

pub use opencode_ui::dialog::highlight_match as highlighted;
pub use parts::relative_time;
pub use snippet::{snippet_line, snippet_line_parts};

use crate::entries::{Action, Entry, active, empty, entries_cached};
use crate::shown::Empty;
use crate::{FullTextRow, SwitcherHost, SwitcherMode, SwitcherPalette};

/// Non-last section bottom padding (`dialog.css:185-187`: `padding-bottom: 4px`).
const SECTION_PB: f32 = 4.0;
/// A row whose description goes under its title in a window 640 pt or narrower (`min-height: 40px`).
const STACKED_H: f32 = 40.0;

fn entry_height(stacked: bool) -> f32 {
    if touch_controls() {
        44.0
    } else if stacked {
        STACKED_H
    } else {
        dlg::COMPACT_ROW_H
    }
}

/// `e`'s row height: with its line of context, stacked, or one line.
fn height(s: &dyn SwitcherHost, e: &Entry, sq: Option<&SnippetQuery<'_>>, fulltext: &[FullTextRow]) -> f32 {
    if snippet(e, sq, fulltext).is_some() { SNIPPET_H.max(entry_height(false)) } else { entry_height(stacked(s, e)) }
}

/// Whether `e`'s row stacks its description under its title: the window is 640 pt or narrower
/// and it has one (a file's row keeps its own line).
fn stacked(s: &dyn SwitcherHost, e: &Entry) -> bool {
    let w = s.narrow_width();
    w > 0.0 && w <= 640.0 && !e.description.is_empty() && !matches!(e.action, Action::File(_))
}

/// `command-palette-meta` (`packages/app/src/shell/commands/dialog.css:62-76`): 11/16 at 440,
/// +0.05 tracking, tabular figures.
const META: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0).tracking(0.05).features("\"tnum\"");

/// `s`'s width as a text that inherits `dir` draws it, so the measure and the drawn text share
/// one shaped layout.
fn width_in(s: &str, spans: &[Span], style: TextStyle, dir: Direction) -> f32 {
    rune::text::measure_with(s, spans, style, None, rune::text::RichLayoutOptions::new().direction(dir)).0
}

/// The scrim, and the dialog where Desktop puts it: `<Dialog size="large" fit>`
/// (`shell/commands/dialog.tsx`), as tall as its rows and growing down from the top edge.
pub fn view<H: SwitcherPalette>(s: &H, p: &Pal, cx: &Cx<H>) -> [El; 2] {
    let win = cx.layout_size("window").or_else(|| cx.layout_size("zoomed")).unwrap_or([1280.0, 820.0]);
    let size = DialogSize::Large;
    let w = size.width(win[0]);
    dlg::compact_modal_layer("switcher-scrim", p, size, win, dialog(s, p, w, size.height(win[1])))
}

#[derive(Clone, Copy)]
struct SectionSpec {
    group: &'static str,
    sec_top: f32,
    w: f32,
    max_h: f32,
}

trait SwitcherDialogOps {
    fn wire_input(&self, input: El) -> El;
    fn retained_section(&self, host_el: El, region: &RetainedRegion, spec: SectionSpec) -> El;
    fn section_rows(&self, p: &Pal, spec: SectionSpec) -> El;
    fn scroll(&self, p: &Pal, viewport: El, content: El) -> El;
    fn wire_modal(&self, card: El) -> El;
    /// The project chip before the query and the project the query names after it (`scope.rs`).
    fn scope_chip(&self, p: &Pal) -> Option<El>;
    fn scope_hint(&self, p: &Pal) -> Option<El>;
    /// The type tabs under the field (`tabs.rs`).
    fn type_tabs(&self, p: &Pal) -> El;
}

const _: Option<&dyn SwitcherDialogOps> = None;

impl<H: SwitcherPalette> SwitcherDialogOps for H {
    fn wire_input(&self, input: El) -> El {
        input
            .on_edit(|s: &mut H| &mut s.switcher_mut().search)
            .on_input_change(|s: &mut H, _: &mut Tx| s.switcher_mut().query_changed())
            .on_input_key(|s: &mut H, ev, tx| crate::nav_or_shortcut(s, ev, tx))
    }

    fn retained_section(&self, host_el: El, region: &RetainedRegion, spec: SectionSpec) -> El {
        host_el.retained(region, move |s: &H, cx: &mut Cx<H>| {
            s.with_retained_palette(cx, |pal| build_section_rows(s, pal, spec.group, spec.sec_top, spec.w, spec.max_h))
        })
    }

    fn section_rows(&self, p: &Pal, spec: SectionSpec) -> El {
        build_section_rows(self, p, spec.group, spec.sec_top, spec.w, spec.max_h)
    }

    fn scroll(&self, p: &Pal, viewport: El, content: El) -> El {
        opencode_ui::scroller::scroller("switcher-scroll")
            .bar(opencode_ui::scroller::Bar::MenuScroll)
            .build::<H>(p, viewport, content)
    }

    fn wire_modal(&self, card: El) -> El {
        card.modal_tx(true, |s: &mut H, tx: &mut Tx| crate::close_with_tx(s, true, tx))
    }

    fn scope_chip(&self, p: &Pal) -> Option<El> {
        scope::chip(self, p)
    }

    fn scope_hint(&self, p: &Pal) -> Option<El> {
        scope::hint(self, p)
    }

    fn type_tabs(&self, p: &Pal) -> El {
        tabs::strip(self, p)
    }
}

struct MemoRowArgs<'a, 'b> {
    e: &'a Entry,
    lit: bool,
    q: &'a str,
    sq: Option<&'a SnippetQuery<'b>>,
    w: f32,
    place: (usize, usize),
    fulltext: &'a [FullTextRow],
}

trait SectionRowsOps {
    fn memo_row(&self, p: &Pal, args: MemoRowArgs<'_, '_>) -> El;
}

const _: Option<&dyn SectionRowsOps> = None;

impl<H: SwitcherHost + 'static> SectionRowsOps for H {
    fn memo_row(&self, p: &Pal, args: MemoRowArgs<'_, '_>) -> El {
        memo_row(self, p, args.e, args.lit, args.q, args.sq, args.w, args.place, args.fulltext)
    }
}

/// The dialog itself, `w` wide and as tall as its rows up to `max_h`.
pub fn dialog<H: SwitcherPalette>(s: &H, p: &Pal, w: f32, max_h: f32) -> El {
    dialog_inner(s, p, w, max_h, s)
}

#[inline(never)]
fn dialog_inner(host: &dyn SwitcherHost, p: &Pal, w: f32, max_h: f32, ops: &dyn SwitcherDialogOps) -> El {
    let q = host.switcher().query();
    let rows = entries_cached(host);
    let lit_key = active(host, &rows);
    let fulltext = crate::fulltext_rows_cached(host, q);
    let sq = SnippetQuery::new(q, &fulltext);
    // Use the row already ranked for this frame; polling just to rediscover it used to run the
    // entire search a second time. Asked once per lit row (`prefetch`), not on every view.
    // A session on this window's server only: another server's isn't this one's to load.
    if let Some(Action::Session(id)) = lit_key.as_deref().and_then(|key| rows.iter().find(|e| e.key == key)).map(|e| &e.action) {
        crate::prefetch(host, id);
    }
    // One field for every tab of the unified dialog: the tab under it says what it searches.
    let placeholder = if host.unified_search() { t!("common.search.placeholder") } else { dialog_placeholder(host) };
    // The highlighted row is the field's active descendant (`SearchList`'s `aria-activedescendant`).
    let input =
        dlg::compact_search_field(&host.switcher().search, p, "switcher-input", placeholder)
            .label(placeholder)
            .role("combobox")
            .has_popup(rune::HasPopup::Listbox)
            .auto_complete(rune::AutoComplete::List)
            .expanded(true)
            .controls("switcher-scroll");
    let input = ops.wire_input(match lit_key.as_deref() {
        Some(k) => input.active_descendant(format!("sw-{k}")),
        None => input,
    });
    let search_metrics = dlg::SearchRowMetrics { h: entry_height(false) - 4.0, ..dlg::COMPACT_SEARCH_ROW };
    // The project a session tab is narrowed to leads the query; the one it names ends it.
    let leading = match ops.scope_chip(p) {
        Some(chip) => row().key("switcher-lead").gap(search_metrics.gap).center_y().child(dlg::compact_search_icon(p)).child(chip),
        None => dlg::compact_search_icon(p),
    };
    let field = dlg::compact_search_row("switcher-field", search_metrics, leading, input, ops.scope_hint(p));
    let search = col().key("switcher-head").w_full().child(field).children(host.unified_search().then(|| ops.type_tabs(p)));

    let mut results = col().key("switcher-results").w_full().px(6.0).pb(6.0);
    let mut content_h = 0.0_f32;
    let window = host.switcher().band.window(max_h - dlg::COMPACT_HEAD_H - entry_height(false) + dlg::COMPACT_ROW_H - tabs::height(host));
    let mode = host.switcher().mode;
    let rows_w = (w - 12.0).max(0.0);
    let mut i = 0;
    let mut sec_idx = 0usize;
    while i < rows.len() {
        let group = rows[i].group;
        let end = rows[i..].iter().position(|e| e.group != group).map_or(rows.len(), |n| i + n);
        let last = end == rows.len();
        let bare = i == 0 && last && matches!(mode, SwitcherMode::Commands | SwitcherMode::Sessions | SwitcherMode::Archived | SwitcherMode::QuickOpen);
        // Keep sticky section headings outside `RetainedRegion` so Rune's retained splicer never
        // rejects section row splices with `UnsupportedSubtree`.
        let mut section = section_shell(p, group, bare, last);
        let sec_top = content_h + if bare { 4.0 } else { dlg::COMPACT_SECTION_H + dlg::COMPACT_ROW_GAP };
        let mut sec_rows_h = 0.0_f32;
        for e in &rows[i..end] {
            sec_rows_h += height(host, e, sq.as_ref(), &fulltext) + dlg::COMPACT_ROW_GAP;
        }
        sec_rows_h = (sec_rows_h - dlg::COMPACT_ROW_GAP).max(0.0);
        let spec = SectionSpec { group, sec_top, w, max_h };
        if let Some(region) = host.switcher().section_regions.get(sec_idx) {
            let rows_host = ops.retained_section(
                with_prefixed_key("sw-rows-region-", group, |k| col().key(k)).w(rows_w).h(sec_rows_h),
                region,
                spec,
            );
            section = section.child(rows_host);
        } else {
            section = section.child(ops.section_rows(p, spec));
        }
        content_h = sec_top + sec_rows_h + if last { 0.0 } else { SECTION_PB };
        results = results.child(section);
        i = end;
        sec_idx += 1;
    }
    host.switcher().band.built(&window);
    let (results, content_h) = finish_results(host, p, results, rows.is_empty(), content_h);
    let header = dlg::COMPACT_HEAD_H + entry_height(false) - dlg::COMPACT_ROW_H + tabs::height(host);
    let scroll_h = content_h.min(max_h - header).max(0.0);
    // `MenuScroll`: the thumb shows while the list scrolls (`search-list.tsx:311`).
    let scroll = ops.scroll(p, scroll_box(host, scroll_h, placeholder), results);
    let card = dlg::CompactCard { dialog: "switcher", label: placeholder, search: "switcher-search", divider: "switcher-divider" };
    ops.wire_modal(dlg::compact_dialog_card(p, card, [w, header + scroll_h], search, None, scroll))
}

/// Isolated [`rune::RetainedRegion`] builder for one section's rows (`sw-rows-{group}`), keeping
/// sticky section headings, the search input, scroller, and modal outside the retained subtree.
/// `sec_top` is precomputed in [`dialog`] so building a section never re-measures earlier ones.
fn build_section_rows<H: SwitcherHost + 'static>(
    s: &H,
    p: &Pal,
    target_group: &'static str,
    sec_top: f32,
    w: f32,
    max_h: f32,
) -> El {
    build_section_rows_inner(s, p, SectionSpec { group: target_group, sec_top, w, max_h }, s)
}

#[inline(never)]
fn build_section_rows_inner(host: &dyn SwitcherHost, p: &Pal, spec: SectionSpec, ops: &dyn SectionRowsOps) -> El {
    let SectionSpec { group: target_group, sec_top, w, max_h } = spec;
    let rows = entries_cached(host);
    let window = host.switcher().band.window(max_h - dlg::COMPACT_HEAD_H - entry_height(false) + dlg::COMPACT_ROW_H - tabs::height(host));
    let mut out = with_prefixed_key("sw-rows-", target_group, |k| col().key(k)).w_full().gap(dlg::COMPACT_ROW_GAP);
    let Some(i) = rows.iter().position(|e| e.group == target_group) else {
        host.switcher().band.built(&window);
        return out;
    };
    let end = rows[i..].iter().position(|e| e.group != target_group).map_or(rows.len(), |n| i + n);
    let q = host.switcher().query();
    let lit_key = active(host, &rows);
    let fulltext = crate::fulltext_rows_cached(host, q);
    let sq = SnippetQuery::new(q, &fulltext);
    let size = end - i;
    let mut layout: Vec<(f32, bool, bool)> = Vec::with_capacity(size);
    let mut visible_sessions: Vec<&str> = Vec::new();
    let mut scan_top = sec_top;
    for e in &rows[i..end] {
        let h = height(host, e, sq.as_ref(), &fulltext);
        let lit = lit_key.as_deref() == Some(e.key.as_str());
        let visible = lit || (scan_top < window.end && scan_top + h > window.start);
        if visible
            && let Action::Session(id) = &e.action
        {
            visible_sessions.push(id.as_str());
        }
        layout.push((h, lit, visible));
        scan_top += h + dlg::COMPACT_ROW_GAP;
    }
    let _marks_guard = (!visible_sessions.is_empty()).then(|| crate::begin_marks_cache(host, &visible_sessions));
    let mut skipped = (0usize, 0.0_f32);
    for (n, (e, &(h, lit, visible))) in rows[i..end].iter().zip(&layout).enumerate() {
        if visible {
            if skipped.0 > 0 {
                out = out.child(gap_for(target_group, n, skipped));
                skipped = (0, 0.0);
            }
            out = out.child(ops.memo_row(p, MemoRowArgs { e, lit, q, sq: sq.as_ref(), w, place: (n + 1, size), fulltext: &fulltext }));
        } else {
            skipped = (skipped.0 + 1, skipped.1 + h);
        }
    }
    if skipped.0 > 0 {
        out = out.child(gap_for(target_group, size, skipped));
    }
    host.switcher().band.built(&window);
    out
}

fn dialog_placeholder(s: &dyn SwitcherHost) -> &'static str {
    match s.switcher().mode {
        SwitcherMode::Sessions | SwitcherMode::Archived => t!("home.sessions.search.placeholder"),
        SwitcherMode::QuickOpen => t!("palette.quickOpen.placeholder"),
        SwitcherMode::Commands => t!("command.commands.search"),
        // `palette.search.placeholder.home` on Home (`HomeCommandPalette`).
        _ if s.is_home() => t!("palette.search.placeholder.home"),
        _ => t!("palette.search.placeholder"),
    }
}

fn section_shell(p: &Pal, group: &'static str, bare: bool, last: bool) -> El {
    // Space inside the section, so the next header meets this one and pushes it up. For a
    // reader the section is a group named by its header, and the header only a picture.
    with_prefixed_key("sw-section-", group, |k| col().key(k))
        .w_full()
        .pt(if bare { 4.0 } else { 0.0 })
        .gap(dlg::COMPACT_ROW_GAP)
        .pb(if last { 0.0 } else { SECTION_PB })
        .role("group")
        .label(group)
        .children((!bare).then(|| dlg::compact_group_heading(p, "header", group).w_full().fill(p.bg_base).sticky_top(0.0).a11y_hidden()))
}

fn finish_results(s: &dyn SwitcherHost, p: &Pal, mut results: El, is_empty: bool, mut content_h: f32) -> (El, f32) {
    let partial = s.palette_indexing_history();
    if is_empty && !partial {
        match empty(s) {
            // Still searching with nothing to show: a quiet line where the first section's
            // header goes, blank until the wait is long enough to say so.
            waiting @ (Empty::Blank | Empty::Loading) => {
                let said = (waiting == Empty::Loading).then(|| text(t!("common.loading")).font(UI).color(p.muted));
                results = results.child(row().key("switcher-loading").w_full().h(dlg::COMPACT_ROW_H).px(6.0).center_y().children(said));
                content_h = dlg::COMPACT_ROW_H + 6.0;
            }
            done => {
                let said = if done == Empty::Failed { t!("common.requestFailed") } else { t!("palette.empty") };
                results = dlg::compact_empty_results(p, "switcher-results", "switcher-empty", said);
                content_h = dlg::COMPACT_EMPTY_H;
            }
        }
    } else {
        content_h += 6.0;
    }
    if partial {
        results = results.child(
            row()
                .key("switcher-indexing")
                .role("status")
                .w_full()
                .h(dlg::COMPACT_ROW_H)
                .px(6.0)
                .center_y()
                .child(text(t!("rune.search.partial")).font(UI_SMALL).color(p.muted)),
        );
        content_h += dlg::COMPACT_ROW_H;
    }
    (results, content_h)
}

fn scroll_box(s: &dyn SwitcherHost, scroll_h: f32, label: &'static str) -> El {
    // `search-list.css:63-92`, `search-list.tsx:141-163`: rows fade out over 24 past the
    // bottom edge and under the stuck section header, each linear, at full strength
    // once 15 are hidden.
    col()
        .role("listbox")
        .label_static(label)
        .w_full()
        .h(scroll_h)
        .scroll_fade(rune::ScrollFade::strength(24.0).linear().below_sticky())
        .on_scroll_offset(s.switcher().band.watch(s.waker()))
}

/// `count` rows left unbuilt before row `n` of `group`, as tall as they and the gaps between them.
fn gap_for(group: &str, n: usize, (count, h): (usize, f32)) -> El {
    let mut n_buf = [0u8; 20];
    with_stack_key_parts(&["sw-gap-", group, "-", format_u64(n as u64, &mut n_buf)], |k| el().key(k))
        .w_full()
        .h(h + (count - 1) as f32 * dlg::COMPACT_ROW_GAP)
        .a11y_hidden()
}
