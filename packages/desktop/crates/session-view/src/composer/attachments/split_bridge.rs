//! Safe function-pointer hook table, readiness bridge, and unloaded placeholders for the
//! `#[rune::split("attachment_chips")]` WebAssembly chunk (`attachment_chips`).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Inherits
//! `#![forbid(unsafe_code)]` from the `session-view` crate root. Until `attachment_chips` loads,
//! unloaded Frame-0 callers keep zero static edges into `chips_inner`,
//! `timeline::attachments::view_inner`, or their `dyn ChipsOps` / `dyn AttachmentsOps` vtables
//! while keeping already-built composer quote and context cards visible.

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use opencode_i18n::t;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Tracked, Tx, col, el, row, spacer, text};

use crate::TimelineHost;
use crate::composer::ComposerHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{UI, bubble_max};

const ROW_H: f32 = 28.0;

/// Load lifecycle mirrored from `opencode-desktop`'s `attachment_chips` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AttachmentChipsLoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoadKind { Initial, Retry }

/// Consolidated request lifecycle mirrored with `HookSplitDriver`.
/// `Ready` is terminal here; `Ready` after `Failed { stale: true }` is prevented by
/// `HookSplitDriver` (driver-terminal) so stale loads never silently retry or install hooks.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum BridgeState {
    #[default]
    Idle,
    Requested(LoadKind),
    Loading,
    Failed { stale: bool },
    Ready,
}

impl BridgeState {
    fn visible(self) -> AttachmentChipsLoadState {
        match self {
            Self::Idle | Self::Requested(_) | Self::Loading => AttachmentChipsLoadState::Loading,
            Self::Failed { stale } => AttachmentChipsLoadState::Failed { stale },
            Self::Ready => AttachmentChipsLoadState::Ready,
        }
    }
}

#[derive(Clone, Copy)]
struct AttachmentChipsHooks {
    chips: fn(&dyn Any, &Pal) -> Option<El>,
    timeline_view: fn(&dyn Any, &Pal, &str) -> Option<El>,
}

thread_local! {
    static HOOKS: Cell<Option<AttachmentChipsHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static STATE: Cell<BridgeState> = const { Cell::new(BridgeState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
}

pub fn register_host(wake: fn(), reload: fn(&mut dyn Any)) {
    HOST_WAKE.set(Some(wake));
    HOST_RELOAD.set(Some(reload));
}

fn set_state(next: BridgeState) {
    if STATE.replace(next).visible() != next.visible() {
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
    }
}

pub fn set_load_state(next: AttachmentChipsLoadState) {
    let mapped = match (STATE.get(), next) {
        (BridgeState::Ready, _) | (_, AttachmentChipsLoadState::Ready) => BridgeState::Ready,
        (BridgeState::Failed { stale: true }, _)
        | (_, AttachmentChipsLoadState::Failed { stale: true }) => {
            BridgeState::Failed { stale: true }
        }
        (BridgeState::Requested(_), AttachmentChipsLoadState::Loading) => return,
        (_, AttachmentChipsLoadState::Loading) => BridgeState::Loading,
        (_, AttachmentChipsLoadState::Failed { stale: false }) => {
            BridgeState::Failed { stale: false }
        }
        (_, AttachmentChipsLoadState::Idle) => BridgeState::Idle,
    };
    set_state(mapped);
}

#[inline]
pub fn has_request() -> bool { matches!(STATE.get(), BridgeState::Requested(_)) }

#[inline]
pub fn take_requests() -> (bool, bool) {
    match STATE.get() {
        BridgeState::Requested(LoadKind::Initial) => { STATE.set(BridgeState::Loading); (true, false) }
        BridgeState::Requested(LoadKind::Retry) => { STATE.set(BridgeState::Loading); (true, true) }
        BridgeState::Idle | BridgeState::Loading | BridgeState::Failed { .. } | BridgeState::Ready => (false, false),
    }
}

#[inline]
pub fn has_deferred() -> bool { DEFERRED_RENDERED.get() }
#[inline]
pub fn take_deferred() -> bool { DEFERRED_RENDERED.replace(false) }

pub fn reset_on_close() {
    DEFERRED_RENDERED.set(false);
    if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) {
        STATE.set(BridgeState::Idle);
    }
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn request_load() {
    if STATE.get() != BridgeState::Idle { return; }
    STATE.set(BridgeState::Requested(LoadKind::Initial));
    if let Some(wake) = HOST_WAKE.get() { wake(); }
}

fn defer_load() {
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load();
}

fn request_retry() {
    if !matches!(STATE.get(), BridgeState::Failed { stale: false }) { return; }
    set_state(BridgeState::Requested(LoadKind::Retry));
    if let Some(wake) = HOST_WAKE.get() { wake(); }
}

fn chips_hook<S: ComposerHost>(host: &dyn Any, p: &Pal) -> Option<El> {
    super::chips_impl(host.downcast_ref::<S>()?, p)
}

fn timeline_view_hook<S: TimelineHost>(host: &dyn Any, p: &Pal, id: &str) -> Option<El> {
    crate::timeline::attachments::view_impl(host.downcast_ref::<S>()?, p, id)
}

/// Installs the split-chunk composer and timeline attachment hooks once
/// `#[rune::split("attachment_chips")]` loads.
pub fn install_split_hooks<S: ComposerHost>() {
    HOOKS.set(Some(AttachmentChipsHooks {
        chips: chips_hook::<S>,
        timeline_view: timeline_view_hook::<S>,
    }));
}

fn placeholder_bar<S: 'static>(p: &Pal, state: AttachmentChipsLoadState) -> El {
    let base = row()
        .w_full().h(ROW_H).px(8.0).center_y().gap(8.0)
        .radius(6.0).fill(p.layer2).box_shadow(Pal::ring_in(p.border))
        .child(text(t!("ui.promptInput.attachments")).key("title").font(UI).color(p.muted));
    let AttachmentChipsLoadState::Failed { stale } = state else {
        let loading = t!("common.loading");
        return base.role("status").label_static(loading)
            .child(text(loading).key("status").font(UI).color(p.faint));
    };
    let label = if stale { t!("rune.plugins.reload") } else { t!("common.retry") };
    let action = row()
        .key("action").role("button").label_static(label)
        .h(20.0).px(6.0).center().radius(4.0)
        .hover(p.hover).press(p.pressed).focus_default(p)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            if !stale { request_retry(); return; }
            if let Some(reload) = HOST_RELOAD.get() { reload(s); }
        })
        .child(text(label).font(UI).color(p.text));
    base.child(spacer()).child(action)
}

fn chips_unloaded<S: 'static>(p: &Pal, quotes: Vec<El>, has_files: bool) -> El {
    let state = STATE.get().visible();
    let has_quotes = !quotes.is_empty();
    let strip = has_quotes.then(|| {
        let strip = el().key("attachments-scroll").w_full().scroll_x().scroll_x_wheel(true);
        let strip = if opencode_ui::glass::is_active() {
            strip.scroll_fade(rune::ScrollFade::feather(24.0))
        } else {
            strip
        };
        strip.child(
            row().key("attachments-strip").px(8.0).pt(8.0).pb(4.0).gap(8.0).children(quotes),
        )
    });
    let bar = (has_files || matches!(state, AttachmentChipsLoadState::Failed { .. })).then(|| {
        el().key("attachments-bar")
            .w_full()
            .px(8.0)
            .pt(if has_quotes { 4.0 } else { 8.0 })
            .pb(4.0)
            .child(placeholder_bar::<S>(p, state).key("attachments-loading"))
    });
    col().key("attachments").w_full().clip_corners([10.0, 10.0, 0.0, 0.0]).children(strip).children(bar)
}

pub(super) fn chips<S: ComposerHost>(s: &S, p: &Pal) -> Option<El> {
    if let Some(h) = HOOKS.get() { return (h.chips)(s, p); }
    let has_files = !s.composer_attachments().is_empty()
        || !s.composer_path_attachments().is_empty()
        || !s.composer_uploading().is_empty();
    let quotes = s.composer_quote_chips(p);
    if !has_files && quotes.is_empty() {
        super::reset_fades();
        return None;
    }
    defer_load();
    Some(chips_unloaded::<S>(p, quotes, has_files))
}

pub(crate) fn timeline_view<S: TimelineHost>(s: &S, p: &Pal, id: &str) -> Option<El> {
    if let Some(h) = HOOKS.get() { return (h.timeline_view)(s, p, id); }
    if !crate::timeline::attachments::any(id) { return None; }
    defer_load();
    let bar = placeholder_bar::<S>(p, STATE.get().visible());
    let slot = with_prefixed_key("attachments-loading-", id, |k| {
        row().key(k).w_frac(0.82).max_w(bubble_max()).child(bar)
    });
    Some(row().w_full().justify_end().child(slot))
}
