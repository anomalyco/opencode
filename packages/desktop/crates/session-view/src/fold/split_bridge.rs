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
            s, p, a.session, a.id, a.shown, a.words, a.fold, a.quotes, a.surface, a.bottom_pad,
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

fn is_list_or_quote(line: &str) -> bool {
    let rest = line.trim_start_matches([' ', '\t']);
    if rest.starts_with('>')
        || rest.starts_with("- ")
        || rest.starts_with("* ")
        || rest.starts_with("+ ")
    {
        return true;
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && matches!(rest.as_bytes().get(digits).copied(), Some(b'.' | b')'))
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

fn estimate_markdown_lines(trimmed: &str, width: f32) -> usize {
    if trimmed.is_empty() || !width.is_finite() || width <= 0.0 {
        return 0;
    }
    // Conservative upper-bound unit width (`0.6 * em`, matching `CODE.size * 0.6` in
    // `user_markdown/height.rs`; `2` units for wide ASCII and non-ASCII/CJK/emoji) so `cpl` is a
    // lower bound on characters per line and wrapped bold/CJK/heading lines are never missed.
    let cell_w = (crate::style::bubble_font(true).size.max(1.0) * 0.6).max(1.0);
    let cpl = ((width / cell_w).floor() as usize).max(1);
    let unit_cap = cpl.saturating_mul(OVER.saturating_add(1));
    let mut est = 0usize;
    let mut in_fence = false;
    for line in trimmed.split('\n') {
        if is_fence(line) {
            in_fence = !in_fence;
            est = est.saturating_add(2);
        } else if in_fence {
            est = est.saturating_add(line_units(line, unit_cap).div_ceil(cpl).max(1));
        } else if line.trim().is_empty() {
            est = est.saturating_add(1);
        } else {
            let wrapped = line_units(line, unit_cap).div_ceil(cpl).max(1);
            let add = if is_atx_heading(line) || line.contains('|') {
                wrapped.saturating_mul(2)
            } else if is_list_or_quote(line) {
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
) -> (El, bool) {
    if let Some(h) = HOOKS.get() {
        let args = FoldViewArgs { session, id, shown, words, fold, quotes, surface, bottom_pad };
        return (h.view)(s, p, args);
    }
    if !s.fold_user_messages() || !may_fold_unloaded(shown, fold.viewport, quotes) {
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
