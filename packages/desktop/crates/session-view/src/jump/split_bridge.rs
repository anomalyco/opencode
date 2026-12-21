//! Safe function-pointer hook table, readiness bridge, and unloaded fallbacks for the
//! `#[rune::split("timeline_jump")]` WebAssembly chunk (`jump::{controls, glide, styles}` and
//! active `copied` tick transitions).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Inherits
//! `#![forbid(unsafe_code)]` from `session-view`'s crate root. Idle Frame-0 sessions at the
//! bottom of the timeline (`!ends.is_far_untracked(id)`, `pill_count == 0`, `!ends.has_gliding()`,
//! `copied.is_empty()`) return in O(1) without requesting a chunk load or retaining static edges
//! into the 9 Jump-to-latest styles, `controls_counted_inner`, `glide::{watch_glide, poll_glide}`,
//! `styles::older_loading_pill`, or active `copied` spring-tick rendering.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Color, El, LiveRegion, Tracked, Tx, col, el, row, spacer, text};
use rune_knobs::Knobs;

use super::{Align, GAP, chip_height, lane};
use crate::TimelineHost;
use crate::copied::Copied;
use crate::diagram::DetailsSplitBridge;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{DOCK_SIDE, UI};

const MAX_PENDING_COPIES: usize = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

struct PendingCopy {
    key: String,
    session: Option<String>,
    until: f64,
}

type ControlsCountedFn = fn(&dyn Any, &Pal, &str, usize, Vec<El>) -> (El, Option<El>);

#[derive(Clone, Copy)]
struct TimelineJumpHooks {
    controls_counted: ControlsCountedFn,
    face: fn(&Pal, &Knobs) -> El,
    older_loading_pill: fn(&Pal, bool) -> El,
    watch_glide: fn(&dyn Any, &str, &mut Tx),
    poll_glide: fn(&dyn Any, f64, &mut Tx),
    copied_mark: fn(&mut dyn Any, Option<&str>, &str, &mut Tx),
    copied_poll: fn(&mut dyn Any, f64, &mut Tx) -> bool,
    copied_tick_glyph: fn(f32, Color) -> El,
    copied_session_stamp: fn(&Copied, &str) -> u64,
    copied_stamp_containing: fn(&Copied, &str) -> u64,
    copied_is_copied_prefixed: fn(&Copied, &str, &str) -> bool,
    copied_current: fn(&Copied) -> Vec<String>,
}

thread_local! {
    static HOOKS: Cell<Option<TimelineJumpHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static HAS_PENDING_GLIDE: Cell<bool> = const { Cell::new(false) };
    static PENDING_GLIDE: RefCell<Option<String>> = const { RefCell::new(None) };
    static PENDING_COPIES: RefCell<Vec<PendingCopy>> = const { RefCell::new(Vec::new()) };
}

fn set_load_state(next: LoadState) {
    if LOAD_STATE.replace(next) != next {
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
    }
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn request_load() {
    if LOAD_STATE.get() == LoadState::Idle
        && !LOAD_REQ.replace(true)
        && let Some(wake) = HOST_WAKE.get()
    {
        wake();
    }
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) {
        return;
    }
    RETRY_REQ.set(true);
    LOAD_REQ.set(true);
    set_load_state(LoadState::Loading);
    if let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

fn request_load_or_retry() {
    match LOAD_STATE.get() {
        LoadState::Idle => request_load(),
        LoadState::Failed { stale: false } => request_retry(),
        LoadState::Loading | LoadState::Ready | LoadState::Failed { stale: true } => {}
    }
}

fn defer_load() {
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load();
}

fn clear_all_pending() {
    if HAS_PENDING_GLIDE.replace(false) {
        PENDING_GLIDE.with(|cell| *cell.borrow_mut() = None);
    }
    PENDING_COPIES.with(|cell| cell.borrow_mut().clear());
}

fn controls_counted_hook<S: TimelineHost>(
    host: &dyn Any,
    p: &Pal,
    id: &str,
    pill_count: usize,
    pills: Vec<El>,
) -> (El, Option<El>) {
    match host.downcast_ref::<S>() {
        Some(s) => super::controls_counted_impl(s, p, id, pill_count, pills),
        None => (col(), None),
    }
}

fn watch_glide_hook<S: TimelineHost>(host: &dyn Any, session: &str, tx: &mut Tx) {
    if let Some(s) = host.downcast_ref::<S>() {
        super::glide::watch_glide(s, session, tx);
    }
}

fn poll_glide_hook<S: TimelineHost>(host: &dyn Any, now: f64, tx: &mut Tx) {
    if let Some(s) = host.downcast_ref::<S>() {
        super::glide::poll_glide(s, now, tx);
    }
}

/// Route feedback for `session` and `key` to the installed `host` in transaction `tx`.
fn copied_mark_hook<S: TimelineHost>(host: &mut dyn Any, session: Option<&str>, key: &str, tx: &mut Tx) {
    if let Some(s) = host.downcast_mut::<S>() {
        crate::copied::mark_copied_split(s, session, key, tx);
    }
}

fn copied_poll_hook<S: TimelineHost>(host: &mut dyn Any, now: f64, tx: &mut Tx) -> bool {
    match host.downcast_mut::<S>() {
        Some(s) => crate::copied::poll_split(s, now, tx),
        None => false,
    }
}

// Anchored on `DetailsSplitBridge` with the `timeline_jump_` prefix so `jump::split_bridge` stays
// `pub(crate)` and `session-view/src/lib.rs` stays untouched.
impl DetailsSplitBridge {
    #[doc(hidden)]
    pub fn timeline_jump_register_host(wake: fn(), reload: fn(&mut dyn Any)) {
        HOST_WAKE.set(Some(wake));
        HOST_RELOAD.set(Some(reload));
    }

    #[doc(hidden)]
    pub fn timeline_jump_set_loading() {
        set_load_state(LoadState::Loading);
    }

    #[doc(hidden)]
    pub fn timeline_jump_set_ready() {
        set_load_state(LoadState::Ready);
    }

    #[doc(hidden)]
    pub fn timeline_jump_set_failed(stale: bool) {
        if stale {
            clear_all_pending();
        }
        set_load_state(LoadState::Failed { stale });
    }

    #[doc(hidden)]
    pub fn timeline_jump_has_request() -> bool {
        LOAD_REQ.get() || RETRY_REQ.get()
    }

    #[doc(hidden)]
    pub fn timeline_jump_take_requests() -> (bool, bool) {
        (LOAD_REQ.replace(false), RETRY_REQ.replace(false))
    }

    #[doc(hidden)]
    pub fn timeline_jump_has_deferred() -> bool {
        DEFERRED_RENDERED.get()
    }

    /// Installs the `timeline_jump` hook table and replays any still-relevant glide watch or
    /// unexpired copy tick queued while unloaded. Returns `(needs_repaint, started_glide)`.
    #[doc(hidden)]
    pub fn timeline_jump_install<S: TimelineHost>(s: &mut S, tx: &mut Tx) -> (bool, bool) {
        HOOKS.set(Some(TimelineJumpHooks {
            controls_counted: controls_counted_hook::<S>,
            face: super::styles::face_today,
            older_loading_pill: super::styles::older_loading_pill,
            watch_glide: watch_glide_hook::<S>,
            poll_glide: poll_glide_hook::<S>,
            copied_mark: copied_mark_hook::<S>,
            copied_poll: copied_poll_hook::<S>,
            copied_tick_glyph: crate::copied::tick_glyph_split,
            copied_session_stamp: Copied::session_stamp_impl,
            copied_stamp_containing: crate::copied::stamp_containing_split,
            copied_is_copied_prefixed: crate::copied::is_copied_prefixed_split,
            copied_current: crate::copied::current_split,
        }));
        let mut started_glide = false;
        if HAS_PENDING_GLIDE.replace(false)
            && let Some(session) = PENDING_GLIDE.with(|cell| cell.borrow_mut().take())
            && s.displayed_session_id() == Some(session.as_str())
            && s.ends().at_end(&session)
        {
            super::glide::watch_glide(s, &session, tx);
            started_glide = true;
        }
        let mut applied_copies = false;
        let pending = PENDING_COPIES.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
        for entry in pending {
            applied_copies |= crate::copied::apply_pending_copy(
                s,
                &entry.key,
                entry.session.as_deref(),
                entry.until,
                tx,
            );
        }
        (DEFERRED_RENDERED.replace(false) || applied_copies, started_glide)
    }
}

fn unloaded_jump_failed<S: TimelineHost>(p: &Pal, id: &str, stale: bool, has_pills: bool) -> El {
    let label = if stale {
        opencode_i18n::t!("rune.plugins.reload")
    } else {
        opencode_i18n::t!("common.retry")
    };
    let lift = if has_pills { lane(true) + 8.0 } else { 32.0 };
    let session = id.to_owned();
    let btn = row()
        .key("jump-latest")
        .role("button")
        .label_static(label)
        .h(28.0)
        .px(10.0)
        .center()
        .radius(14.0)
        .fill(p.layer1)
        .border(0.5, p.border_muted)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            if stale {
                if let Some(reload) = HOST_RELOAD.get() {
                    reload(s);
                }
                return;
            }
            request_retry();
            let _refreshed = s.invalidate_jump_controls(&session);
        })
        .child(text(label).font(UI).color(p.muted));
    row()
        .key("jump-centre")
        .pin(Some(0.0), None, Some(0.0), Some(lift))
        .center()
        .child(btn)
}

pub(super) fn controls_counted<S: TimelineHost>(
    s: &S,
    p: &Pal,
    id: &str,
    pill_count: usize,
    pills: Vec<El>,
) -> (El, Option<El>) {
    if let Some(h) = HOOKS.get() {
        return (h.controls_counted)(s, p, id, pill_count, pills);
    }
    let ends = s.ends();
    let shown = ends.is_far_untracked(id);
    let has_pills = pill_count > 0 && !pills.is_empty();
    let dock_w = crate::style::dock_w();
    if let Some(look) = ends.looks.borrow().get(id) {
        let base = s.knobs().get(&crate::knobs::COMPOSER_FADE);
        let need = if has_pills { lane(true) + 8.0 } else { 0.0 };
        look.footer.sync(base.max(need), true);
    }
    let mut activity = row()
        .key("activity-lane")
        .w_full()
        .max_w(dock_w)
        .min_h(chip_height())
        .center_y();
    if has_pills {
        let grp = with_prefixed_key("activity-pills-", id, |k| {
            row().key(k).shrink().min_w(0.0).center_y().children(pills)
        });
        activity = match s.lane_align() {
            Align::Start => activity.child(grp).child(spacer()),
            Align::End => activity.child(spacer()).child(grp),
            Align::Center => activity.child(spacer()).child(
                row()
                    .key("activity-centre")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .center()
                    .child(grp),
            ),
        };
    }
    let jump_lane = row()
        .key("jump-lane")
        .pin(Some(0.0), None, Some(0.0), Some(GAP))
        .px(DOCK_SIDE)
        .center()
        .child(activity);
    if !shown && !has_pills {
        return (jump_lane, None);
    }
    defer_load();
    let overlay = match (shown, LOAD_STATE.get()) {
        (true, LoadState::Failed { stale }) => Some(unloaded_jump_failed::<S>(p, id, stale, has_pills)),
        _ => None,
    };
    (jump_lane, overlay)
}

pub(super) fn face(p: &Pal, knobs: &Knobs) -> El {
    if let Some(h) = HOOKS.get() {
        return (h.face)(p, knobs);
    }
    defer_load();
    el()
}

pub(super) fn older_loading_pill(p: &Pal, sw_quiet: bool) -> Option<El> {
    if let Some(h) = HOOKS.get() {
        return Some((h.older_loading_pill)(p, sw_quiet));
    }
    defer_load();
    None
}

pub(super) fn watch_glide<S: TimelineHost>(s: &S, session: &str, tx: &mut Tx) {
    if let Some(h) = HOOKS.get() {
        (h.watch_glide)(s, session, tx);
        return;
    }
    if matches!(LOAD_STATE.get(), LoadState::Failed { stale: true }) {
        return;
    }
    PENDING_GLIDE.with(|cell| *cell.borrow_mut() = Some(session.to_owned()));
    HAS_PENDING_GLIDE.set(true);
    request_load_or_retry();
}

pub(super) fn clear_pending_glide(id: &str) {
    if !HAS_PENDING_GLIDE.get() {
        return;
    }
    PENDING_GLIDE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_deref() == Some(id) {
            *slot = None;
            HAS_PENDING_GLIDE.set(false);
        }
    });
}

pub(super) fn retain_pending_glide(keep: &dyn Fn(&str) -> bool) {
    if !HAS_PENDING_GLIDE.get() {
        return;
    }
    PENDING_GLIDE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_deref().is_some_and(|id| !keep(id)) {
            *slot = None;
            HAS_PENDING_GLIDE.set(false);
        }
    });
}

pub(super) fn poll_glide<S: TimelineHost>(s: &S, now: f64, tx: &mut Tx) {
    if !s.ends().has_gliding() {
        return;
    }
    if let Some(h) = HOOKS.get() {
        (h.poll_glide)(s, now, tx);
    }
}

/// Announce a copy of `key` on host `s` through `tx`. Keep the originating
/// `session` even when the user switches tabs before the browser module loads.
pub(crate) fn copied_mark<S: TimelineHost>(s: &mut S, session: Option<&str>, key: &str, tx: &mut Tx) {
    if let Some(h) = HOOKS.get() {
        (h.copied_mark)(s, session, key, tx);
        return;
    }
    tx.announce(opencode_i18n::t!("ui.message.copied"), LiveRegion::Polite);
    if matches!(LOAD_STATE.get(), LoadState::Failed { stale: true }) {
        return;
    }
    let until = s.clock() + crate::copied::SHOW;
    let session = session.map(str::to_owned);
    PENDING_COPIES.with(|cell| {
        let mut list = cell.borrow_mut();
        if let Some(existing) = list.iter_mut().find(|entry| entry.key == key) {
            existing.session = session;
            existing.until = until;
            return;
        }
        if list.len() >= MAX_PENDING_COPIES {
            list.remove(0);
        }
        list.push(PendingCopy { key: key.to_owned(), session, until });
    });
    request_load_or_retry();
}

pub(crate) fn copied_poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    if let Some(h) = HOOKS.get() {
        return (h.copied_poll)(s, now, tx);
    }
    request_load();
    false
}

pub(crate) fn copied_tick_glyph(size: f32, color: Color) -> Option<El> {
    if let Some(h) = HOOKS.get() {
        return Some((h.copied_tick_glyph)(size, color));
    }
    defer_load();
    None
}

pub(crate) fn copied_session_stamp(copied: &Copied, session: &str) -> u64 {
    if let Some(h) = HOOKS.get() {
        return (h.copied_session_stamp)(copied, session);
    }
    defer_load();
    0
}

pub(crate) fn copied_stamp_containing(copied: &Copied, needle: &str) -> u64 {
    if let Some(h) = HOOKS.get() {
        return (h.copied_stamp_containing)(copied, needle);
    }
    defer_load();
    0
}

pub(crate) fn copied_is_copied_prefixed(copied: &Copied, prefix: &str, suffix: &str) -> bool {
    if let Some(h) = HOOKS.get() {
        return (h.copied_is_copied_prefixed)(copied, prefix, suffix);
    }
    defer_load();
    false
}

pub(crate) fn copied_current(copied: &Copied) -> Vec<String> {
    if let Some(h) = HOOKS.get() {
        return (h.copied_current)(copied);
    }
    defer_load();
    Vec::new()
}
