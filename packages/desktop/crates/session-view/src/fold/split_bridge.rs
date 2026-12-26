//! Safe function-pointer hook table and readiness bridge for `#[rune::split("prompt_folds")]`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Inherits
//! `#![forbid(unsafe_code)]` from the `session-view` crate root. Until `prompt_folds` finishes
//! loading, unloaded callers never hold static edges into `FOLD_THRESHOLDS`, bracket search,
//! Markdown visual-height estimation, fold chrome, `fold::{press, flip}`, or `user_quotes`
//! caches/renderers (`QUOTE_BRACKETS`, `LINES`, `view_inner`).

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use rune::{Color, El, Tracked, Tx, row, text};

use super::{Fold, OVER};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::UI;
use crate::user_markdown::UserMarkdownScan;

/// Load lifecycle mirrored from `opencode-desktop`'s `prompt_folds` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PromptFoldsLoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

struct FoldViewArgs<'a> {
    session: &'a str,
    id: &'a str,
    shown: &'a str,
    words: El,
    fold: Fold,
    quotes: bool,
    surface: Color,
    bottom_pad: f32,
    force_overflow: bool,
}

#[derive(Clone, Copy)]
struct PromptFoldsHooks {
    compute_fold_bracket: fn(&str, f32, bool, UserMarkdownScan) -> Option<(f32, f32)>,
    #[allow(clippy::type_complexity)]
    fold_bracket_cached:
        fn(u64, usize, bool, &mut dyn FnMut() -> Option<(f32, f32)>) -> Option<(f32, f32)>,
    rest_trim: fn(bool, bool),
    cache_bytes: fn() -> usize,
    lines_with_scan: fn(&str, f32, bool, UserMarkdownScan) -> usize,
    view: fn(&dyn Any, &Pal, FoldViewArgs<'_>) -> (El, bool),
    press: fn(&mut dyn Any, &str, &str, &mut Tx),
    flip: fn(&mut dyn Any, &str, bool, &mut Tx),
    user_quotes_view: fn(&dyn Any, &Pal, &str, &str, bool) -> Option<El>,
}

thread_local! {
    static HOOKS: Cell<Option<PromptFoldsHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<PromptFoldsLoadState> = const { Cell::new(PromptFoldsLoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
}

pub fn register_host(wake: fn(), reload: fn(&mut dyn Any)) {
    HOST_WAKE.set(Some(wake));
    HOST_RELOAD.set(Some(reload));
}

pub fn set_load_state(next: PromptFoldsLoadState) {
    if LOAD_STATE.replace(next) != next {
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
    }
}

#[inline]
pub fn has_request() -> bool {
    LOAD_REQ.get() || RETRY_REQ.get()
}

pub fn take_requests() -> (bool, bool) {
    (LOAD_REQ.replace(false), RETRY_REQ.replace(false))
}

#[inline]
pub fn has_deferred() -> bool {
    DEFERRED_RENDERED.get()
}

#[inline]
pub fn take_deferred() -> bool {
    DEFERRED_RENDERED.replace(false)
}

#[inline]
pub(super) fn is_loaded() -> bool {
    HOOKS.get().is_some()
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn request_load() {
    if LOAD_STATE.get() == PromptFoldsLoadState::Idle
        && !LOAD_REQ.replace(true)
        && let Some(wake) = HOST_WAKE.get()
    {
        wake();
    }
}

fn defer_load() {
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load();
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), PromptFoldsLoadState::Failed { stale: false }) {
        return;
    }
    RETRY_REQ.set(true);
    LOAD_REQ.set(true);
    set_load_state(PromptFoldsLoadState::Loading);
    if let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

fn fold_bracket_cached_hook(
    hash: u64,
    len: usize,
    wrap_code: bool,
    compute: &mut dyn FnMut() -> Option<(f32, f32)>,
) -> Option<(f32, f32)> {
    super::fold_bracket_cached_impl(hash, len, wrap_code, compute)
}

fn view_hook<S: TimelineHost>(h: &dyn Any, p: &Pal, a: FoldViewArgs<'_>) -> (El, bool) {
    match h.downcast_ref::<S>() {
        Some(s) => super::view_impl(
            s, p, a.session, a.id, a.shown, a.words, a.fold, a.quotes, a.surface, a.bottom_pad, a.force_overflow,
        ),
        None => (a.words, false),
    }
}

fn press_hook<S: TimelineHost>(h: &mut dyn Any, session: &str, id: &str, tx: &mut Tx) {
    if let Some(s) = h.downcast_mut::<S>() {
        super::press_impl(s, session, id, tx);
    }
}

fn flip_hook<S: TimelineHost>(h: &mut dyn Any, id: &str, past: bool, tx: &mut Tx) {
    if let Some(s) = h.downcast_mut::<S>() {
        super::flip_impl(s, id, past, tx);
    }
}

fn user_quotes_view_hook<S: TimelineHost>(
    h: &dyn Any,
    p: &Pal,
    session: &str,
    id: &str,
    pending: bool,
) -> Option<El> {
    h.downcast_ref::<S>()
        .and_then(|s| crate::user_quotes::view_split_impl(s, p, session, id, pending))
}

pub fn install_split_hooks<S: TimelineHost>() {
    HOOKS.set(Some(PromptFoldsHooks {
        compute_fold_bracket: super::compute_fold_bracket_impl,
        fold_bracket_cached: fold_bracket_cached_hook,
        rest_trim: super::rest_trim_impl,
        cache_bytes: super::cache_bytes_impl,
        lines_with_scan: super::lines_with_scan_impl,
        view: view_hook::<S>,
        press: press_hook::<S>,
        flip: flip_hook::<S>,
        user_quotes_view: user_quotes_view_hook::<S>,
    }));
}

pub(super) fn compute_fold_bracket(
    text: &str,
    def: f32,
    wrap_code: bool,
    scan: UserMarkdownScan,
) -> Option<(f32, f32)> {
    HOOKS.get().and_then(|h| (h.compute_fold_bracket)(text, def, wrap_code, scan))
}

pub(super) fn fold_bracket_cached(
    hash: u64,
    len: usize,
    wrap_code: bool,
    compute: impl FnOnce() -> Option<(f32, f32)>,
) -> Option<(f32, f32)> {
    let h = HOOKS.get()?;
    let mut compute = Some(compute);
    let mut run = || compute.take().and_then(|f| f());
    (h.fold_bracket_cached)(hash, len, wrap_code, &mut run)
}

#[inline]
pub(crate) fn rest_trim(has_active: bool, full_rest: bool) {
    if let Some(h) = HOOKS.get() {
        (h.rest_trim)(has_active, full_rest);
    }
}

#[inline]
pub(crate) fn cache_bytes() -> usize {
    HOOKS.get().map_or(0, |h| (h.cache_bytes)())
}

pub(super) fn lines_with_scan(
    text: &str,
    width: f32,
    wrap_code: bool,
    scan: UserMarkdownScan,
) -> usize {
    if let Some(h) = HOOKS.get() {
        return (h.lines_with_scan)(text, width, wrap_code, scan);
    }
    super::plain_lines(text, width)
}

fn has_over_hard_lines(trimmed: &str) -> bool {
    trimmed.bytes().filter(|&b| b == b'\n').nth(OVER - 1).is_some()
}

fn is_atx_heading(line: &str) -> bool {
    let rest = line.trim_start_matches(' ');
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    (1..=6).contains(&hashes)
        && rest.as_bytes().get(hashes).is_none_or(|&b| b == b' ' || b == b'\t')
}

/// Horizontal code-block padding (`USER_MD.code_pad.0 * 2.0 + 1.0`) matching `user_markdown/height.rs:61`.
const CODE_BLOCK_PAD_X: f32 = 21.0;
/// Monospace code cell width (`CODE.size * 0.6`, `13.0 * 0.6`) matching `user_markdown/height.rs:62`.
const CODE_CELL_W: f32 = 7.8;
/// Horizontal blockquote indent matching `user_markdown/height.rs:144`.
const QUOTE_INDENT_X: f32 = 8.5;
/// Top-level and nested list indents (`USER_MD.list.0` / `list_nested`) matching `user_markdown/height.rs:124-130`.
const LIST_INDENT_X: f32 = 20.0;
const LIST_NESTED_INDENT_X: f32 = 22.0;

fn strip_quote_prefix(mut line: &str, max_depth: usize) -> (usize, &str) {
    let mut depth = 0usize;
    while depth < max_depth {
        let Some(after) = line.trim_start_matches([' ', '\t']).strip_prefix('>') else {
            break;
        };
        depth = depth.saturating_add(1);
        line = after.strip_prefix([' ', '\t']).unwrap_or(after);
    }
    (depth, line)
}

fn leading_indent_cols(line: &str) -> usize {
    line.bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .map(|b| if b == b'\t' { 2 } else { 1 })
        .sum()
}

fn strip_list_marker(s: &str) -> Option<&str> {
    let after = s.strip_prefix(['-', '*', '+']).and_then(|r| r.strip_prefix([' ', '\t']));
    if after.is_some() {
        return after;
    }
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > 9 {
        return None;
    }
    s.get(digits..)
        .and_then(|r| r.strip_prefix(['.', ')']))
        .and_then(|r| r.strip_prefix([' ', '\t']))
}

fn strip_container_prefixes(mut line: &str, in_list_ctx: bool) -> (&str, f32, usize, bool) {
    let mut indent_x = 0.0f32;
    let mut quote_depth = 0usize;
    let mut list_depth = 0usize;
    loop {
        let indent = leading_indent_cols(line);
        let allow_deep = in_list_ctx || list_depth > 0;
        if indent >= 4 && !allow_deep {
            break;
        }
        let trimmed = line.trim_start_matches([' ', '\t']);
        if let Some(after) = trimmed.strip_prefix('>') {
            quote_depth = quote_depth.saturating_add(1);
            indent_x += QUOTE_INDENT_X;
            line = after.strip_prefix([' ', '\t']).unwrap_or(after);
            continue;
        }
        if let Some(after) = strip_list_marker(trimmed) {
            let step = if list_depth == 0 {
                LIST_INDENT_X + ((indent / 2) as f32) * LIST_NESTED_INDENT_X
            } else {
                LIST_NESTED_INDENT_X
            };
            list_depth = list_depth.saturating_add(1);
            indent_x += step;
            line = after;
            continue;
        }
        break;
    }
    (line, indent_x, quote_depth, list_depth > 0)
}

fn is_fence(line: &str) -> bool {
    let rest = line.trim_start_matches([' ', '\t']);
    if let Some(after) = rest.strip_prefix("```") {
        return !after.trim_start_matches('`').contains('`');
    }
    rest.starts_with("~~~")
}

fn char_units(c: char) -> usize {
    if !c.is_ascii() || c.is_ascii_uppercase() || matches!(c, 'm' | 'w' | '@' | '%') {
        return 2;
    }
    1
}

fn line_units(line: &str, cap: usize) -> usize {
    if line.len().div_ceil(4) > cap {
        return cap.saturating_add(1);
    }
    let mut units = 0usize;
    for c in line.chars() {
        units = units.saturating_add(char_units(c));
        if units > cap {
            return units;
        }
    }
    units
}

fn cols_for_width(avail: f32, cell_w: f32) -> usize {
    ((avail.max(0.0) / cell_w).floor() as usize).max(1)
}

fn estimate_markdown_lines(trimmed: &str, width: f32) -> usize {
    if trimmed.is_empty() || !width.is_finite() || width <= 0.0 {
        return 0;
    }
    // Conservative upper-bound unit width (`0.6 * em`, matching `CODE.size * 0.6` in
    // `user_markdown/height.rs`; `2` units for wide ASCII and non-ASCII/CJK/emoji) so `cpl` is a
    // lower bound on characters per line and wrapped bold/CJK/heading/code lines are never missed.
    let cell_w = (crate::style::bubble_font(true).size.max(1.0) * 0.6).max(1.0);
    let code_cell_w = cell_w.max(CODE_CELL_W);
    let mut est = 0usize;
    let mut in_fence = false;
    let mut in_list_ctx = false;
    let mut fence_quote_depth = 0usize;
    let mut fence_indent_x = 0.0f32;
    for line in trimmed.split('\n') {
        if in_fence {
            let (quote_depth, rest) = strip_quote_prefix(line, fence_quote_depth);
            let quote_indent_x = (quote_depth as f32) * QUOTE_INDENT_X;
            if quote_depth == fence_quote_depth && is_fence(rest) {
                in_fence = false;
                est = est.saturating_add(2);
            } else {
                let inner_w = width - fence_indent_x.max(quote_indent_x) - CODE_BLOCK_PAD_X;
                let cpl = cols_for_width(inner_w, code_cell_w);
                let cap = cpl.saturating_mul(OVER.saturating_add(1));
                est = est.saturating_add(line_units(rest, cap).div_ceil(cpl).max(1));
            }
            if est > OVER {
                return est;
            }
            continue;
        }
        let (rest, container_indent_x, quote_depth, saw_list) =
            strip_container_prefixes(line, in_list_ctx);
        let indent_cols = leading_indent_cols(rest);
        let is_blank = rest.trim().is_empty();
        let can_fence = in_list_ctx || saw_list || indent_cols < 4;
        if can_fence && is_fence(rest) {
            in_fence = true;
            in_list_ctx = saw_list || in_list_ctx;
            fence_quote_depth = quote_depth;
            let extra_list_x = ((indent_cols / 2) as f32) * LIST_NESTED_INDENT_X;
            let base_indent_x = if saw_list {
                container_indent_x.max(LIST_INDENT_X)
            } else {
                container_indent_x
            };
            fence_indent_x = base_indent_x + extra_list_x;
            est = est.saturating_add(2);
        } else if is_blank {
            in_list_ctx = in_list_ctx && quote_depth == 0;
            est = est.saturating_add(1);
        } else {
            in_list_ctx = saw_list || (in_list_ctx && indent_cols >= 2);
            let indented_code = indent_cols >= 4;
            let extra_pad_x = if indented_code { CODE_BLOCK_PAD_X } else { 0.0 };
            let line_cell_w = if indented_code { code_cell_w } else { cell_w };
            let cpl = cols_for_width(width - container_indent_x - extra_pad_x, line_cell_w);
            let cap = cpl.saturating_mul(OVER.saturating_add(1));
            let content = if indented_code { rest } else { rest.trim_start_matches([' ', '\t']) };
            let wrapped = line_units(content, cap).div_ceil(cpl).max(1);
            let add = if is_atx_heading(rest) || rest.contains('|') {
                wrapped.saturating_mul(2)
            } else if saw_list || quote_depth > 0 {
                wrapped.saturating_add(1)
            } else {
                wrapped
            };
            est = est.saturating_add(add);
        }
        if est > OVER {
            return est;
        }
    }
    est
}

fn may_fold_unloaded(shown: &str, viewport: f32, quotes: bool) -> bool {
    let trimmed = shown.trim_end();
    if trimmed.is_empty() {
        return false;
    }
    let width = super::text_width(viewport, quotes);
    if !width.is_finite() || width <= 0.0 {
        return has_over_hard_lines(trimmed);
    }
    let scan = crate::user_markdown::scan_str(shown);
    if !scan.is_active() {
        return super::plain_lines(shown, width) > OVER;
    }
    if scan.has_mermaid() || scan.has_media() {
        return true;
    }
    estimate_markdown_lines(trimmed, width) > OVER
}

#[allow(clippy::too_many_arguments)]
pub(super) fn view<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    id: &str,
    shown: &str,
    words: El,
    fold: Fold,
    quotes: bool,
    surface: Color,
    bottom_pad: f32,
    force_overflow: bool,
) -> (El, bool) {
    if let Some(h) = HOOKS.get() {
        let args = FoldViewArgs { session, id, shown, words, fold, quotes, surface, bottom_pad, force_overflow };
        return (h.view)(s, p, args);
    }
    if !s.fold_user_messages() || (!force_overflow && !may_fold_unloaded(shown, fold.viewport, quotes)) {
        return (words, false);
    }
    defer_load();
    (words, false)
}

pub(super) fn press<S: TimelineHost>(s: &mut S, session: &str, id: &str, tx: &mut Tx) {
    if let Some(h) = HOOKS.get() {
        (h.press)(s, session, id, tx);
        return;
    }
    request_load();
}

pub(super) fn flip<S: TimelineHost>(s: &mut S, id: &str, past: bool, tx: &mut Tx) {
    if let Some(h) = HOOKS.get() {
        (h.flip)(s, id, past, tx);
        return;
    }
    request_load();
}

fn unloaded_quotes_failed<S: TimelineHost>(p: &Pal, stale: bool) -> El {
    let label = if stale {
        opencode_i18n::t!("rune.plugins.reload")
    } else {
        opencode_i18n::t!("common.retry")
    };
    row()
        .key("quotes")
        .role("button")
        .label_static(label)
        .self_start()
        .h(20.0)
        .px(6.0)
        .center()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_default(p)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            if stale {
                if let Some(reload) = HOST_RELOAD.get() {
                    reload(s);
                }
                return;
            }
            request_retry();
        })
        .child(text(label).font(UI).color(p.muted))
}

pub(crate) fn user_quotes_view<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    id: &str,
    pending: bool,
) -> Option<El> {
    if let Some(h) = HOOKS.get() {
        return (h.user_quotes_view)(s, p, session, id, pending);
    }
    if opencode_kit::model::user_comments(id).is_empty() {
        return None;
    }
    defer_load();
    match LOAD_STATE.get() {
        PromptFoldsLoadState::Failed { stale } => Some(unloaded_quotes_failed::<S>(p, stale)),
        PromptFoldsLoadState::Idle
        | PromptFoldsLoadState::Loading
        | PromptFoldsLoadState::Ready => None,
    }
}
