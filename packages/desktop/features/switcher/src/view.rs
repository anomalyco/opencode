//! The palette drawn as Desktop's `CommandPaletteView` (`shell/commands/dialog.tsx`): the compact
//! dialog (`dialog.css:141-234`) over `SearchList` (`ui/forms/search-list/search-list.css`), its
//! rows `PaletteRow` with `palette-menu.css`'s title and `keybind.css`'s chips.

use opencode_i18n::t;
use opencode_ui::dialog as dlg;
use opencode_ui::focus::FocusExt as _;
use opencode_ui::keycap;
use opencode_ui::keymap::{Bind, caps as keymap_caps};
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::style::{UI, UI_SMALL, touch_controls};
use opencode_ui::virtual_key::{format_u64, with_prefixed_key, with_stack_key_parts};
use opencode_ui::widgets::DialogSize;
use rune::{Cx, Direction, El, RetainedRegion, Span, Spring, TextStyle, Transition, Tx, col, el, row, text};
use rune_theme_opencode::icons as ic;

mod entry_row;
mod memo;
mod parts;
mod scope;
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
const UNIFIED_SECTION_PB: f32 = 8.0;
const UNIFIED_SEARCH_H: f32 = 36.0;
const UNIFIED_PAD_Y: f32 = 8.0;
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
pub(super) fn hides_session_description(s: &dyn SwitcherHost, e: &Entry) -> bool {
    crate::scope::active(s).is_some() && matches!(e.action, Action::Session(_) | Action::RemoteSession { .. })
}

fn stacked(s: &dyn SwitcherHost, e: &Entry) -> bool {
    let w = s.narrow_width();
    w > 0.0 && w <= 640.0 && !e.description.is_empty() && !matches!(e.action, Action::File(_)) && !hides_session_description(s, e)
}

fn header_height(host: &dyn SwitcherHost) -> f32 {
    if host.unified_search() {
        let search_h = UNIFIED_SEARCH_H.max(entry_height(false) - 4.0);
        UNIFIED_PAD_Y * 2.0 + search_h + 1.0 + 2.0
    } else {
        dlg::COMPACT_HEAD_H + entry_height(false) - dlg::COMPACT_ROW_H
    }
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
    fn back_button(&self, p: &Pal) -> El;
    fn clear_button(&self, p: &Pal) -> El;
    fn scope_trigger(&self, p: &Pal) -> Option<El>;
    fn commands_button(&self, p: &Pal) -> El;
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

    fn back_button(&self, p: &Pal) -> El {
        dlg::dialog_back_button(p, "switcher-back")
            .ml(-2.0)
            .preserve_focus_on_press(true)
            .on_press(|s: &mut H, tx: &mut Tx| crate::scope::cancel_pick(s, tx))
    }

    fn clear_button(&self, p: &Pal) -> El {
        dlg::compact_clear_button(p, "switcher-clear", &ic::XMARK_SMALL)
            .preserve_focus_on_press(true)
            .on_press(|s: &mut H, tx: &mut Tx| crate::clear_query(s, tx))
    }

    fn scope_trigger(&self, p: &Pal) -> Option<El> {
        scope::trigger(self, p)
    }

    fn commands_button(&self, p: &Pal) -> El {
        let mut caps = Bind::CommandSearch.keycaps();
        if caps.is_empty() {
            caps = Bind::Palette.keybind().chords().get(1).copied().map(keymap_caps).unwrap_or_default();
        }
        row()
            .key("switcher-commands-trigger")
            .role("button")
            .label_static(t!("command.commands.search"))
            .help(t!("command.commands.search"))
            .help_keys(caps)
            .size(24.0, 24.0)
            .center()
            .radius(6.0)
            .hover(p.hover)
            .press(p.pressed)
            .preserve_focus_on_press(true)
            .focus_inset(p)
            .transition(Transition::none())
            .motion(Spring::NONE)
            .child(keycap::cap(p, ">", keycap::Size::Sm, keycap::Tone::Quiet))
            .on_press(|s: &mut H, tx: &mut Tx| crate::open_command_search(s, tx))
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
    let unified = host.unified_search();
    let is_cmd = host.switcher().is_command_mode(unified);
    let q = host.switcher().query();
    let rows = entries_cached(host);
    let lit_key = active(host, &rows);
    let fulltext = crate::fulltext_rows_cached(host, if is_cmd { "" } else { q });
    let sq = SnippetQuery::new(q, &fulltext);
    // Use the row already ranked for this frame; polling just to rediscover it used to run the
    // entire search a second time. Asked once per lit row (`prefetch`), not on every view.
    // A session on this window's server only: another server's isn't this one's to load.
    if let Some(Action::Session(id)) = lit_key.as_deref().and_then(|key| rows.iter().find(|e| e.key == key)).map(|e| &e.action) {
        crate::prefetch(host, id);
    }
    let explicit_pick = crate::scope::explicit_pick(host);
    let can_back = host.switcher().pick.as_ref().is_some_and(|pk| pk.return_to.is_some());
    let placeholder = if explicit_pick {
        t!("session.new.project.search")
    } else if unified {
        t!("common.search.placeholder")
    } else {
        dialog_placeholder(host)
    };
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
    let search_metrics = if unified {
        dlg::SearchRowMetrics { h: UNIFIED_SEARCH_H.max(entry_height(false) - 4.0), pr: 8.0, ..dlg::COMPACT_SEARCH_ROW_WIDE }
    } else {
        dlg::SearchRowMetrics { h: entry_height(false) - 4.0, ..dlg::COMPACT_SEARCH_ROW }
    };
    let leading = if unified && can_back { ops.back_button(p) } else { dlg::compact_search_icon(p) };
    let trailing = if unified {
        let show_clear = !host.switcher().search.text.is_empty();
        let scope = ops.scope_trigger(p);
        let show_cmd = !explicit_pick && !is_cmd && !show_clear;
        let mut items = Vec::with_capacity(4);
        if show_clear {
            items.push(ops.clear_button(p));
        }
        if show_clear && scope.is_some() {
            items.push(el().key("switcher-scope-divider").mx(2.0).w(1.0).h(16.0).fill(p.border_muted).a11y_hidden());
        }
        if let Some(trigger) = scope {
            items.push(trigger);
        }
        if show_cmd {
            items.push(ops.commands_button(p));
        }
        (!items.is_empty()).then(|| row().key("switcher-trail").gap(4.0).center_y().shrink().children(items))
    } else {
        None
    };
    let field = dlg::compact_search_row("switcher-field", search_metrics, leading, input, trailing);

    let mut results = col().key("switcher-results").w_full().px(6.0).pb(6.0);
    let mut content_h = 0.0_f32;
    let header = header_height(host);
    let window = host.switcher().band.window(max_h - header);
    let mode = host.switcher().mode;
    let inline_pick = crate::scope::inline_token(host).is_some();
    let section_pb = if unified { UNIFIED_SECTION_PB } else { SECTION_PB };
    let rows_w = (w - 12.0).max(0.0);
    let mut i = 0;
    let mut sec_idx = 0usize;
    while i < rows.len() {
        let group = rows[i].group;
        let end = rows[i..].iter().position(|e| e.group != group).map_or(rows.len(), |n| i + n);
        let last = end == rows.len();
        let other_group = unified
            && mode == SwitcherMode::Sessions
            && (group == t!("sidebar.inbox.section.archived") || group == t!("palette.group.files"));
        let bare = i == 0
            && last
            && !other_group
            && !inline_pick
            && !(is_cmd && group != t!("palette.group.commands"))
            && (explicit_pick || is_cmd || matches!(mode, SwitcherMode::Commands | SwitcherMode::Sessions | SwitcherMode::Archived | SwitcherMode::QuickOpen));
        // Keep sticky section headings outside `RetainedRegion` so Rune's retained splicer never
        // rejects section row splices with `UnsupportedSubtree`.
        let mut section = section_shell(p, group, bare, last, section_pb);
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
        content_h = sec_top + sec_rows_h + if last { 0.0 } else { section_pb };
        results = results.child(section);
        i = end;
        sec_idx += 1;
    }
    host.switcher().band.built(&window);
    let (results, content_h) = finish_results(host, p, results, rows.is_empty(), content_h);
    let scroll_h = content_h.min(max_h - header).max(0.0);
    // `MenuScroll`: the thumb shows while the list scrolls (`search-list.tsx:311`).
    let scroll = ops.scroll(p, scroll_box(host, scroll_h, placeholder), results);
    if unified {
        let card = col()
            .key("switcher")
            .role("dialog")
            .label_static(placeholder)
            .w(w)
            .h(header + scroll_h)
            .radius(12.0)
            .fill(p.bg_base)
            .elevate(p.overlay)
            .clip_soft(0.0)
            .transition(Transition::none())
            .motion(Spring::NONE)
            .child(col().key("switcher-search").w_full().py(UNIFIED_PAD_Y).px(6.0).child(field))
            .child(rune::hairline(p.border).key("switcher-divider").w_full().mb(2.0))
            .child(scroll.shrink().min_h(0.0));
        return ops.wire_modal(card);
    }
    let card = dlg::CompactCard { dialog: "switcher", label: placeholder, search: "switcher-search", divider: "switcher-divider" };
    ops.wire_modal(dlg::compact_dialog_card(p, card, [w, header + scroll_h], field, None, scroll))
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
    let window = host.switcher().band.window(max_h - header_height(host));
    let mut out = with_prefixed_key("sw-rows-", target_group, |k| col().key(k)).w_full().gap(dlg::COMPACT_ROW_GAP);
    let Some(i) = rows.iter().position(|e| e.group == target_group) else {
        host.switcher().band.built(&window);
        return out;
    };
    let end = rows[i..].iter().position(|e| e.group != target_group).map_or(rows.len(), |n| i + n);
    let unified = host.unified_search();
    let is_cmd = host.switcher().is_command_mode(unified);
    let q = host.switcher().query();
    let highlight_q = crate::scope::pick_query(host).or_else(|| host.switcher().command_query(unified)).unwrap_or(q);
    let lit_key = active(host, &rows);
    let fulltext = crate::fulltext_rows_cached(host, if is_cmd { "" } else { q });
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
            out = out.child(ops.memo_row(p, MemoRowArgs { e, lit, q: highlight_q, sq: sq.as_ref(), w, place: (n + 1, size), fulltext: &fulltext }));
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

fn section_shell(p: &Pal, group: &'static str, bare: bool, last: bool, pb: f32) -> El {
    // Space inside the section, so the next header meets this one and pushes it up. For a
    // reader the section is a group named by its header, and the header only a picture.
    with_prefixed_key("sw-section-", group, |k| col().key(k))
        .w_full()
        .pt(if bare { 4.0 } else { 0.0 })
        .gap(dlg::COMPACT_ROW_GAP)
        .pb(if last { 0.0 } else { pb })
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
