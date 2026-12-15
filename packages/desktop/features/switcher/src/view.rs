//! The palette drawn as Desktop's `CommandPaletteView` (`shell/commands/dialog.tsx`): the compact
//! dialog (`dialog.css:141-234`) over `SearchList` (`ui/forms/search-list/search-list.css`), its
//! rows `PaletteRow` with `palette-menu.css`'s title and `keybind.css`'s chips.

use opencode_i18n::t;
use opencode_ui::dialog as dlg;
use opencode_ui::focus::FocusExt as _;
use opencode_ui::palette::Pal;
use opencode_ui::style::{UI, UI_SMALL, touch_controls};
use opencode_ui::widgets::DialogSize;
use rune::{Cx, Direction, El, Span, TextStyle, Tx, col, el, row, text};

mod entry_row;
mod memo;
mod parts;
mod snippet;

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
fn height(s: &dyn SwitcherHost, e: &Entry, sq: Option<&SnippetQuery>, fulltext: &[FullTextRow]) -> f32 {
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

/// The dialog itself, `w` wide and as tall as its rows up to `max_h`.
pub fn dialog<H: SwitcherPalette>(s: &H, p: &Pal, w: f32, max_h: f32) -> El {
    let host: &dyn SwitcherHost = s;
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
    let placeholder = dialog_placeholder(host);
    // The highlighted row is the field's active descendant (`SearchList`'s `aria-activedescendant`).
    let input = dlg::compact_search_field(&host.switcher().search, p, "switcher-input", placeholder).label(placeholder);
    let input = match lit_key.as_deref() {
        Some(k) => input.active_descendant(format!("palette-row-{k}")),
        None => input,
    }
    .on_edit(|s: &mut H| &mut s.switcher_mut().search)
    .on_input_change(|s: &mut H, _: &mut Tx| s.switcher_mut().query_changed())
    .on_input_key(|s: &mut H, ev, tx| crate::nav_or_shortcut(s, ev, tx));
    let search_metrics = dlg::SearchRowMetrics { h: entry_height(false) - 4.0, ..dlg::COMPACT_SEARCH_ROW };
    let filter = (host.switcher().mode == SwitcherMode::Sessions && host.project_filter_enabled()).then(|| {
        let sw = host.switcher();
        let label = if sw.session_editor.is_some() {
            t!("command.session.search")
        } else {
            sw.filter.as_ref().map_or(t!("home.projects.all"), |f| f.title.as_str())
        };
        row().key("switcher-project").role("button").label(label.to_owned()).center_y().gap(4.0)
            .h(entry_height(false) - 4.0).px(7.0).max_w(w * 0.42).radius(5.0).fill(p.layer2).hover(p.hover)
            .preserve_focus_on_press(true).focus_inset(p).expanded(sw.session_editor.is_some())
            .child(text(label.to_owned()).font(UI_SMALL).color(p.text).truncate().dir(Direction::Auto))
            .child(rune::icon(&rune_theme_opencode::icons::CHEVRON_DOWN, 12.0).color(p.icon_muted)
                .icon_rotation(if sw.session_editor.is_some() { std::f32::consts::PI } else { 0.0 }))
            .on_press(|s: &mut H, tx: &mut Tx| crate::quick_open::toggle_filter(s, tx))
    });
    let search = dlg::compact_search_row("switcher-field", search_metrics, dlg::compact_search_icon(p), input, filter);

    let mut results = col().key("switcher-results").w_full().px(6.0).pb(6.0);
    let mut content_h = 0.0_f32;
    let window = host.switcher().band.window(max_h - dlg::COMPACT_HEAD_H - entry_height(false) + dlg::COMPACT_ROW_H);
    let mode = host.switcher().mode;
    let rows_w = (w - 12.0).max(0.0);
    let mut i = 0;
    let mut sec_idx = 0usize;
    while i < rows.len() {
        let group = rows[i].group;
        let end = rows[i..].iter().position(|e| e.group != group).map_or(rows.len(), |n| i + n);
        let last = end == rows.len();
        let bare = i == 0 && last && matches!(mode, SwitcherMode::Commands | SwitcherMode::Sessions | SwitcherMode::Archived);
        // Keep sticky section headings outside `RetainedRegion` so Rune's retained splicer never
        // rejects section row splices with `UnsupportedSubtree`.
        let mut section = section_shell(p, group, bare, last);
        let sec_top = content_h + if bare { 4.0 } else { dlg::COMPACT_SECTION_H + dlg::COMPACT_ROW_GAP };
        let mut sec_rows_h = 0.0_f32;
        for e in &rows[i..end] {
            sec_rows_h += height(host, e, sq.as_ref(), &fulltext) + dlg::COMPACT_ROW_GAP;
        }
        sec_rows_h = (sec_rows_h - dlg::COMPACT_ROW_GAP).max(0.0);
        if let Some(region) = host.switcher().section_regions.get(sec_idx) {
            let rows_host = col()
                .key(format!("sw-rows-region-{group}"))
                .w(rows_w)
                .h(sec_rows_h)
                .retained(region, move |s: &H, cx: &mut Cx<H>| {
                    s.with_retained_palette(cx, |pal| build_section_rows(s, pal, group, w, max_h))
                });
            section = section.child(rows_host);
        } else {
            section = section.child(build_section_rows(s, p, group, w, max_h));
        }
        content_h = sec_top + sec_rows_h + if last { 0.0 } else { SECTION_PB };
        results = results.child(section);
        i = end;
        sec_idx += 1;
    }
    host.switcher().band.built(&window);
    let (results, content_h) = finish_results(host, p, results, rows.is_empty(), content_h);
    let header = dlg::COMPACT_HEAD_H + entry_height(false) - dlg::COMPACT_ROW_H;
    let scroll_h = content_h.min(max_h - header).max(0.0);
    // `MenuScroll`: the thumb shows while the list scrolls (`search-list.tsx:311`).
    let scroll = opencode_ui::scroller::scroller("switcher-scroll")
        .bar(opencode_ui::scroller::Bar::MenuScroll)
        .build::<H>(p, scroll_box(host, scroll_h, placeholder), results);
    let card = dlg::CompactCard { dialog: "switcher", label: placeholder, search: "switcher-search", divider: "switcher-divider" };
    dlg::compact_dialog_card(p, card, [w, header + scroll_h], search, None, scroll).modal(true, |s: &mut H| crate::close(s, true))
}

/// Isolated [`rune::RetainedRegion`] builder for one section's rows (`sw-rows-{group}`), keeping
/// sticky section headings, the search input, scroller, and modal outside the retained subtree.
fn build_section_rows<H: SwitcherHost + 'static>(s: &H, p: &Pal, target_group: &'static str, w: f32, max_h: f32) -> El {
    let host: &dyn SwitcherHost = s;
    let q = host.switcher().query();
    let rows = entries_cached(host);
    let lit_key = active(host, &rows);
    let fulltext = crate::fulltext_rows_cached(host, q);
    let sq = SnippetQuery::new(q, &fulltext);
    let window = host.switcher().band.window(max_h - dlg::COMPACT_HEAD_H - entry_height(false) + dlg::COMPACT_ROW_H);
    let mode = host.switcher().mode;
    let mut out = col().key(format!("sw-rows-{target_group}")).w_full().gap(dlg::COMPACT_ROW_GAP);
    let mut content_h = 0.0_f32;
    let mut i = 0;
    while i < rows.len() {
        let group = rows[i].group;
        let end = rows[i..].iter().position(|e| e.group != group).map_or(rows.len(), |n| i + n);
        let last = end == rows.len();
        let bare = i == 0 && last && matches!(mode, SwitcherMode::Commands | SwitcherMode::Sessions | SwitcherMode::Archived);
        let mut top = content_h + if bare { 4.0 } else { dlg::COMPACT_SECTION_H + dlg::COMPACT_ROW_GAP };
        if group == target_group {
            let size = end - i;
            let mut layout: Vec<(f32, bool, bool)> = Vec::with_capacity(size);
            let mut visible_sessions: Vec<&str> = Vec::new();
            let mut scan_top = top;
            for e in &rows[i..end] {
                let h = height(host, e, sq.as_ref(), &fulltext);
                let lit = lit_key.as_deref() == Some(e.key.as_str());
                let visible = lit || (scan_top < window.end && scan_top + h > window.start);
                if visible
                    && let Action::Session(id) | Action::RemoteSession { id, .. } = &e.action
                {
                    visible_sessions.push(id.as_str());
                }
                layout.push((h, lit, visible));
                scan_top += h + dlg::COMPACT_ROW_GAP;
            }
            let _marks_guard = (!visible_sessions.is_empty())
                .then(|| crate::begin_marks_cache(host, &visible_sessions));
            let mut skipped = (0usize, 0.0_f32);
            for (n, (e, &(h, lit, visible))) in rows[i..end].iter().zip(&layout).enumerate() {
                if visible {
                    if skipped.0 > 0 {
                        out = out.child(gap_for(group, n, skipped));
                        skipped = (0, 0.0);
                    }
                    out = out.child(memo_row(s, p, e, lit, q, sq.as_ref(), w, (n + 1, size), &fulltext));
                } else {
                    skipped = (skipped.0 + 1, skipped.1 + h);
                }
            }
            if skipped.0 > 0 {
                out = out.child(gap_for(group, size, skipped));
            }
            host.switcher().band.built(&window);
            return out;
        }
        for e in &rows[i..end] {
            top += height(host, e, sq.as_ref(), &fulltext) + dlg::COMPACT_ROW_GAP;
        }
        content_h = top - dlg::COMPACT_ROW_GAP + if last { 0.0 } else { SECTION_PB };
        i = end;
    }
    host.switcher().band.built(&window);
    out
}

fn dialog_placeholder(s: &dyn SwitcherHost) -> &'static str {
    if s.switcher().session_editor.is_some() { return t!("session.new.project.search"); }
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
    col()
        .key(format!("sw-section-{group}"))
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
    el().key(format!("sw-gap-{group}-{n}")).w_full().h(h + (count - 1) as f32 * dlg::COMPACT_ROW_GAP).a11y_hidden()
}
