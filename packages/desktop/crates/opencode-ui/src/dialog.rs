//! Desktop's four dialog sizes (`overlays/dialog/dialog.css`, `dialog.tsx`; anomalyco/opencode
//! #63432, #64206, #64882, #66339) and the shared `.command-palette-compact` search-list chrome
//! (`shell/commands/dialog.css:145-234`, `ui/forms/search-list/search-list.css`). Every dialog
//! takes a [`DialogSize`]; none sets its own width or height (`scripts/dialog-size.sh`).
//!
//! - `Normal`: 480 wide, 368 tall, for confirmations, sign-ins and small forms.
//! - `Tall`: 480 × 600, for a short form that reveals a list under a choice (`dialog.css:163-180`).
//! - `Large`: 680 × 600, for palettes, pickers and lists.
//! - `XLarge`: 880 × 680, for long documents and settings-like panels.
//!
//! Each clamps to the window. A dialog that fits its content grows up to its size's height; a
//! tall or larger one, or an anchored normal one, keeps its top edge where the full height would
//! put it, so only its bottom edge moves as the content changes.

use std::cell::Cell;
use std::rc::Rc;

use rune::{Color, ColorSpan, El, Icon, Span, Spring, TextEdit, TextStyle, Transition, col, el, icon, row, text};
use rune_kit::search::Fold;
use rune_theme_opencode::icons as ic;

use crate::palette::{Elevate as _, Pal};
use crate::scroller::{Bar, scroller};
use crate::style::{UI, field};
use crate::widgets::{DIALOG_CLOSE, DialogKind, dialog_card};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DialogSize {
    #[default]
    Normal,
    Tall,
    Large,
    XLarge,
    Fullscreen,
}

impl DialogSize {
    /// `width: min(calc(100vw - 32px), …)`.
    pub fn width(self, win_w: f32) -> f32 {
        let w = match self {
            DialogSize::Normal | DialogSize::Tall => 480.0,
            DialogSize::Large => 680.0,
            DialogSize::XLarge => 880.0,
            DialogSize::Fullscreen => return (win_w - 32.0).max(0.0),
        };
        (win_w - 32.0).min(w).max(0.0)
    }

    /// `--dialog-height`: the fixed height, and the most a fitting dialog grows to.
    pub fn height(self, win_h: f32) -> f32 {
        match self {
            DialogSize::Normal => (win_h - 32.0).min(368.0),
            DialogSize::Tall | DialogSize::Large => (win_h - 96.0).min(600.0),
            DialogSize::XLarge => (win_h - 96.0).min(680.0),
            DialogSize::Fullscreen => win_h - 32.0,
        }
        .max(0.0)
    }

    /// The most a fitting dialog grows to: its height when it keeps its top edge, else the
    /// window less 32 (`max-height: calc(100vh - 32px)`).
    pub fn max_height(self, win_h: f32, anchored: bool) -> f32 {
        if anchored || self != DialogSize::Normal { self.height(win_h) } else { (win_h - 32.0).max(0.0) }
    }

    /// The kept top edge (`margin-top: calc((100vh - var(--dialog-height)) / 2)`).
    pub fn top(self, win_h: f32) -> f32 {
        ((win_h - self.height(win_h)) / 2.0).max(0.0)
    }
}

/// Dialog presence: a small centred scale with its scrim. Rune reduces this to a short
/// opacity fade when Reduce Motion is enabled (no travel or scale).
pub fn transition() -> Transition {
    if crate::style::settled_software() {
        return Transition::none();
    }
    Transition::scale(0.96).springs(rune::SpringPair::new(Spring::new(0.2, 0.0), Spring::new(0.15, 0.0)))
}

/// The backdrop uses the card's timing without scaling the window-sized scrim.
pub fn scrim_transition() -> Transition {
    if crate::style::settled_software() {
        return Transition::none();
    }
    Transition::opacity().springs(transition().springs)
}

/// Shared dialog heading: the calibrated medium Inter face.
pub const TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);

/// Shared `.command-palette-compact` search-list layout metrics and typography.
pub const COMPACT_HEAD_H: f32 = 6.0 + 28.0 + 6.0 + 1.0 + 2.0;
pub const COMPACT_SECTION_H: f32 = 10.0 + 18.0 + 2.0;
pub const COMPACT_ROW_H: f32 = 32.0;
pub const COMPACT_ROW_GAP: f32 = 2.0;
pub const COMPACT_EMPTY_H: f32 = 120.0;
pub const COMPACT_SECTION_STYLE: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0).tracking(0.05);
pub const COMPACT_TIME_STYLE: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0).tracking(0.05).features("'tnum' 1");

/// Height, horizontal insets, and gap for [`compact_search_row`].
#[derive(Clone, Copy)]
pub struct SearchRowMetrics { pub h: f32, pub pl: f32, pub pr: f32, pub gap: f32 }

pub const COMPACT_SEARCH_ROW: SearchRowMetrics = SearchRowMetrics { h: 28.0, pl: 6.0, pr: 6.0, gap: 6.0 };
pub const COMPACT_SEARCH_ROW_WIDE: SearchRowMetrics = SearchRowMetrics { h: 28.0, pl: 8.0, pr: 6.0, gap: 8.0 };

/// Element keys and accessibility label for [`compact_dialog_card`].
#[derive(Clone, Copy)]
pub struct CompactCard { pub dialog: &'static str, pub label: &'static str, pub search: &'static str, pub divider: &'static str }

thread_local! {
    /// One-slot cache for [`Fold::for_language`] keyed by BCP 47 locale tag, cleared on thread rest.
    static FOLD_CACHE: Cell<Option<(&'static str, Fold)>> = const { Cell::new(None) };
    static FOLD_REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

fn clear_fold_cache_on_rest() {
    FOLD_CACHE.try_with(|cell| cell.set(None)).ok();
}

fn cached_fold(tag: &'static str) -> Fold {
    if let Ok(Some((cached_tag, fold))) = FOLD_CACHE.try_with(Cell::get)
        && cached_tag == tag
    {
        return fold;
    }
    let fold = Fold::for_language(tag);
    FOLD_REST_HOOK
        .try_with(|done| {
            if !done.replace(true) {
                rune::register_thread_rest_hook(clear_fold_cache_on_rest);
            }
        })
        .ok();
    FOLD_CACHE.try_with(|cell| cell.set(Some((tag, fold)))).ok();
    fold
}

fn first_match_range(s: &str, q: &str) -> Option<(usize, usize)> {
    let trimmed = q.trim();
    if trimmed.is_empty() || s.is_empty() {
        return None;
    }
    if s.is_ascii() && trimmed.is_ascii() {
        let (hay, needle) = (s.as_bytes(), trimmed.as_bytes());
        if needle.len() > hay.len() {
            return None;
        }
        let first = needle[0];
        let at = hay
            .windows(needle.len())
            .position(|w| w[0].eq_ignore_ascii_case(&first) && w.eq_ignore_ascii_case(needle))?;
        return Some((at, at + needle.len()));
    }
    let (lower, needle) = (s.to_lowercase(), trimmed.to_lowercase());
    if needle.is_empty() || lower.len() != s.len() {
        return None;
    }
    let at = lower.find(&needle)?;
    let end = at + needle.len();
    // Mixed-width folds (e.g. 'İ' + 'ẞ') can preserve byte length while shifting UTF-8 offsets.
    if !s.is_char_boundary(at) || !s.is_char_boundary(end) {
        return None;
    }
    Some((at, end))
}

/// First case-insensitive match of `q` in `s`, as an accent-coloured [`Span`].
pub fn first_match_span(s: &str, q: &str, accent: Color) -> Option<Span> {
    first_match_range(s, q).map(|(start, end)| Span::new(start, end).color(accent))
}

fn with_color_span(t: El, start: usize, end: usize, accent: Color) -> El {
    if let (Ok(start), Ok(end)) = (u32::try_from(start), u32::try_from(end)) {
        return t.color_spans_shared(Rc::from([ColorSpan::new(start, end, accent)]));
    }
    t
}

/// Renders `s` with fade truncation and the first case-insensitive match of `q` in `accent` (`SearchHighlight`).
pub fn highlight_match(s: &str, q: &str, style: TextStyle, color: Color, accent: Color) -> El {
    let t = text(s).font(style).color(color).truncate_fade();
    match first_match_range(s, q) {
        Some((start, end)) => with_color_span(t, start, end, accent),
        None => t,
    }
}

/// Renders `s` truncated with ellipsis and the first locale-folded match of `q` in `accent`.
pub fn highlight_folded(s: &str, q: &str, style: TextStyle, color: Color, accent: Color) -> El {
    let t = text(s).font(style).color(color).truncate();
    let trimmed = q.trim();
    if trimmed.is_empty() || s.is_empty() {
        return t;
    }
    let fold = cached_fold(opencode_i18n::locale().tag());
    match fold.find(s, trimmed).first() {
        Some(r) => with_color_span(t, r.start, r.end, accent),
        None => t,
    }
}

/// Muted 16 pt magnifying-glass glyph for compact search headers.
pub fn compact_search_icon(p: &Pal) -> El { icon(&ic::MAGNIFYING_GLASS, 16.0).color(p.icon_muted) }

/// Single-line transparent search input (`text-input-v2` base) with explicit placeholder ink.
pub fn compact_search_field_colored(edit: &TextEdit, p: &Pal, key: &'static str, placeholder: &'static str, placeholder_ink: Color) -> El {
    field(edit, UI)
        .key(key).single_line().grow(1.0).shrink().min_w(0.0).color(p.text)
        .placeholder(placeholder, placeholder_ink).caret(p.text, p.selection).selection_style(p.field_selection)
}

/// Marks a search field as a list-filtering combobox pointing at the highlighted row.
pub fn combobox_field(input: El, active: Option<String>) -> El {
    let input = input.role("combobox").has_popup(rune::HasPopup::Listbox).auto_complete(rune::AutoComplete::List);
    match active { Some(id) => input.active_descendant(id), None => input }
}

/// Single-line transparent search input using `.command-palette-compact`'s half-strength base ink.
pub fn compact_search_field(edit: &TextEdit, p: &Pal, key: &'static str, placeholder: &'static str) -> El {
    compact_search_field_colored(edit, p, key, placeholder, p.text.alpha(p.text.a * 0.5))
}

/// Compact search row: leading icon or back button, single-line input, and optional trailing clear
/// button (`>= 36 pt` tall under [`crate::style::touch_controls`] so `36×36` clear buttons fit
/// without overflow).
pub fn compact_search_row(key: &'static str, m: SearchRowMetrics, leading: El, input: El, trailing: Option<El>) -> El {
    let h = if crate::style::touch_controls() { m.h.max(36.0) } else { m.h };
    row().key(key).h(h).pl(m.pl).pr(m.pr).gap(m.gap).center_y().child(leading).child(input).children(trailing)
}

/// Compact icon button (`20×20 pt` with `4 pt` corners on desktop; expanded to a `36×36 pt`
/// touch target under [`crate::style::touch_controls`] while keeping the centered glyph unchanged).
pub fn compact_icon_button(p: &Pal, key: &'static str, label: &'static str, glyph: El) -> El {
    let touch = crate::style::touch_controls();
    let side = if touch { 36.0 } else { 20.0 };
    let radius = if touch { 6.0 } else { 4.0 };
    el().key(key).role("button").label_static(label).size(side, side).radius(radius).center().hover(p.hover).child(glyph)
}

/// Compact search-input clear button (`common.clear`, instant hover transition).
pub fn compact_clear_button(p: &Pal, key: &'static str, glyph: &'static Icon) -> El {
    compact_icon_button(p, key, opencode_i18n::t!("common.clear"), icon(glyph, 16.0).color(p.icon_muted))
}

/// Shared 20×20 dialog close button (`common.close`, `DIALOG_CLOSE` glyph).
pub fn dialog_close_button(p: &Pal, key: &'static str) -> El {
    compact_icon_button(p, key, opencode_i18n::t!("common.close"), icon(&DIALOG_CLOSE, 16.0).color(p.icon_muted)).press(p.pressed)
}

/// Shared 20×20 dialog back button (`common.goBack`, mirrored 14 pt `ARROW_LEFT` glyph).
pub fn dialog_back_button(p: &Pal, key: &'static str) -> El {
    compact_icon_button(p, key, opencode_i18n::t!("common.goBack"), icon(&ic::ARROW_LEFT, 14.0).mirror_in_rtl().color(p.icon_muted)).press(p.pressed)
}

/// Compact list group heading (`30 pt` tall, `8 pt` horizontal padding, `10 pt` above / `2 pt` below).
pub fn compact_group_heading(p: &Pal, key: &'static str, title: &'static str) -> El {
    row().key(key).h(COMPACT_SECTION_H).px(8.0).pt(10.0).pb(2.0).center_y().child(text(title).font(COMPACT_SECTION_STYLE).color(p.faint))
}

/// Compact section/description bar (`30 pt` tall, `14 pt` horizontal padding, optional trailing control).
pub fn compact_section_bar(p: &Pal, key: &'static str, note: &'static str, trailing: Option<El>) -> El {
    row().key(key).w_full().h(COMPACT_SECTION_H).px(14.0).pt(10.0).pb(2.0).gap(8.0).center_y()
        .child(text(note).font(COMPACT_SECTION_STYLE).color(p.faint).truncate().grow(1.0).shrink().min_w(0.0))
        .children(trailing)
}

/// Centered `120 pt` empty-state block (`search-list-empty`).
pub fn compact_empty_box(p: &Pal, key: &'static str, message: Option<&'static str>) -> El {
    col().key(key).w_full().h(COMPACT_EMPTY_H).center().children(message.map(|msg| text(msg).font(UI).color(p.muted)))
}

/// Empty-state results wrapper (`results_key` holding `empty_key`).
pub fn compact_empty_results(p: &Pal, results_key: &'static str, empty_key: &'static str, message: &'static str) -> El {
    col().key(results_key).w_full().child(compact_empty_box(p, empty_key, Some(message)))
}

/// Standard `.command-palette-compact` results column (`6 pt` horizontal/bottom padding, `2 pt` gap).
pub fn compact_results_col(key: &'static str) -> El { col().key(key).w_full().px(6.0).pb(6.0).gap(COMPACT_ROW_GAP) }

/// Content height of `count` uniform `COMPACT_ROW_H` rows inside [`compact_results_col`].
pub fn compact_rows_height(count: usize) -> f32 { count as f32 * (COMPACT_ROW_H + COMPACT_ROW_GAP) - COMPACT_ROW_GAP + 6.0 }

/// Compact search-list option row (`32 pt` tall, `8/6 pt` horizontal padding, `6 pt` corners).
pub fn compact_option_row(p: &Pal, key: String, label: String, active: bool, gap: f32) -> El {
    row().key(key).role("option").label(label).focus_selected(active).w_full().h(COMPACT_ROW_H).pl(8.0).pr(6.0).gap(gap).center_y().radius(6.0)
        .fill(if active { p.hover } else { Color::TRANSPARENT }).transition(Transition::none()).motion(Spring::NONE)
}

/// `Bar::MenuScroll` listbox scroller (`role="listbox"`, `scroll_h` tall).
#[inline]
pub fn compact_listbox_scroll<S: 'static>(key: &'static str, label: &'static str, p: &Pal, scroll_h: f32, list: El) -> El {
    compact_listbox_scroll_inner(key, label, p, scroll_h, list)
}

#[inline(never)]
fn compact_listbox_scroll_inner(key: &'static str, label: &'static str, p: &Pal, scroll_h: f32, list: El) -> El {
    scroller(key).bar(Bar::MenuScroll).build::<()>(p, col().role("listbox").label_static(label).w_full().h(scroll_h), list)
}

/// `.command-palette-compact` dialog card (`12 pt` rounded `p.bg_base` surface with `p.overlay`
/// elevation, search wrapper, `::after` hairline, optional section bar, and scrollable body).
pub fn compact_dialog_card(p: &Pal, card: CompactCard, size: [f32; 2], search: El, section: Option<El>, scroll: El) -> El {
    col().key(card.dialog).role("dialog").label_static(card.label).w(size[0]).h(size[1]).radius(12.0)
        .fill(p.bg_base).elevate(p.overlay).clip_soft(0.0).transition(Transition::none()).motion(Spring::NONE)
        .child(col().key(card.search).w_full().pt(6.0).px(6.0).child(search))
        .child(rune::hairline(p.border).key(card.divider).w_full().mt(6.0).mb(2.0))
        .children(section)
        .child(scroll.shrink().min_h(0.0))
}

/// List-surface dialog card (`DialogKind::List`, `clip_soft(0.0)`), ready for sizing and children.
#[inline]
pub fn compact_list_surface(p: &Pal, key: &'static str, label: impl Into<String>) -> El {
    compact_list_surface_inner(p, key, label.into())
}

#[inline(never)]
fn compact_list_surface_inner(p: &Pal, key: &'static str, label: String) -> El {
    dialog_card(p, DialogKind::List).key(key).label(label).clip_soft(0.0)
}

/// Instant full-window scrim plus `dialog` positioned horizontally centred at `size.top(eff_h)`,
/// keeping the dialog clear above any open on-screen keyboard (`keyboard_inset()`).
pub fn compact_modal_layer(scrim_key: &'static str, p: &Pal, size: DialogSize, win: [f32; 2], dialog: El) -> [El; 2] {
    let [win_w, win_h] = win;
    let [top, right, bottom, left] = crate::style::safe_area();
    let scrim = el().key(scrim_key);
    let scrim = if top + right + bottom + left > 0.0 {
        scrim.pin(Some(-left), Some(-top), Some(-right), Some(-bottom))
    } else {
        scrim.absolute(0.0, 0.0).w_full().h_full()
    }
    .fill(p.scrim)
    .transition(Transition::none());
    let dialog_top = crate::style::dialog_top_inset();
    let top_above_safe = (dialog_top - top).max(0.0);
    let kb = crate::style::keyboard_inset();
    let kb_above_safe = (kb - bottom).max(0.0);
    let has_extra = top_above_safe > 0.0 || kb_above_safe > 0.0;
    // Callers using `dialog_window()` already subtract `top.max(dialog_top)` and `bottom.max(kb)`,
    // whereas raw `"window"`/`"zoomed"` callers do not; clamp against measured `"zoom"` so neither
    // overlaps window controls/keyboard and unmeasured frames never double-subtract.
    let eff_h = if has_extra && let Some([_, zoom_h]) = rune::memo::layout_size("zoom") {
        win_h.min((zoom_h - top.max(dialog_top) - bottom.max(kb)).max(0.0))
    } else {
        win_h
    };
    let dialog = if has_extra {
        dialog.max_h(size.height(eff_h))
    } else {
        dialog
    };
    [
        scrim,
        dialog.absolute(
            (win_w - size.width(win_w)) / 2.0,
            top_above_safe + size.top(eff_h),
        ),
    ]
}
