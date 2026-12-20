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
    let Some(h) = HOOKS.get() else {
        return None;
    };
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

fn may_fold_unloaded(shown: &str, viewport: f32, quotes: bool) -> bool {
    let trimmed = shown.trim_end();
    let scan = crate::user_markdown::scan_str(shown);
    if scan.is_active() && scan.has_block() {
        return true;
    }
    if trimmed.len() <= 30 * OVER {
        return trimmed.split('\n').count() > OVER;
    }
    if scan.is_active() {
        return true;
    }
    super::plain_lines(shown, super::text_width(viewport, quotes)) > OVER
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
