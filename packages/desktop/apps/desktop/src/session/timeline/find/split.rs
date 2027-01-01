//! Lazy WebAssembly code-splitting boundary (`#[rune::split("find")]`) for `opencode-feature-find`.
//!
//! `FIND: Slot<Find>` remains eagerly registered in `main.wasm` at `State::Closed` so existing
//! direct `StateSlots` readers and per-row highlight accessors stay untouched and `O(1)` while
//! Find is closed. All interactive Find logic, indexing/matching workers, `bar`,
//! `preview_overlay`, and `impl FindHost for App` stay behind `#[rune::split("find")]`. On native
//! desktop and unsplit `-Dev` web builds, [`ready_module`] returns the eagerly initialized `Copy`
//! vtable synchronously in zero frames.

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

use opencode_feature_find::Find;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_i18n::t;
use opencode_kernel::Slot;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_ui::focus::FocusExt;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_ui::style::UI_SMALL;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, KeyEvent, Tx, Waker};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::{Key, Transition, icon, row, text};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune_theme_opencode::icons::{MAGNIFYING_GLASS, XMARK_SMALL};
use session_view::palette::Pal;

use super::FIND;
use crate::App;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::Route;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::keymap::Bind;
use crate::surfaces::split::LoadPhase;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::surfaces::split::{
    ActionOrigin, reload_browser_page, skeleton_bar, slot_failed_stale, toast_load_failure,
    wake_app,
};

/// Per-window split slot and load state for the `find` Wasm chunk (`0` new `App` fields).
pub(crate) static FIND_SPLIT: Slot<FindSplit> = Slot::new_untracked_mut();

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
struct PendingTarget {
    query: String,
    message: String,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
struct PendingOpen {
    origin: ActionOrigin,
    target: Option<PendingTarget>,
}

/// `Copy` vtable of plain function pointers returned across `#[rune::split("find")]`.
#[derive(Clone, Copy)]
pub(crate) struct FindModule {
    init_state: fn(&mut App, Option<Waker>),
    is_focused: fn(&App) -> bool,
    is_open: fn(&App) -> bool,
    open: fn(&mut App, &mut Tx),
    open_at: fn(&mut App, &str, &str, &mut Tx),
    #[cfg(not(target_arch = "wasm32"))]
    open_from_menu: fn(&mut App, &mut Tx),
    close: fn(&mut App, &mut Tx),
    step: fn(&mut App, i32, &mut Tx),
    poll: fn(&mut App, &mut Tx) -> bool,
    shortcut: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    dismiss_key: fn(&mut App, &KeyEvent, &mut Tx),
    bar: fn(&App, &Pal) -> Option<El>,
    preview_overlay: fn(&App, &Pal) -> Option<El>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(super) markdown_find: opencode_feature_files::markdown::split_bridge::MarkdownFindFn,
}

/// Per-window loader slot and pending Find open stored in [`FIND_SPLIT`].
pub(crate) struct FindSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    slot: SplitSlot<FindModule>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    waker: Option<Waker>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pending: Option<PendingOpen>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    stale_origin: Option<ActionOrigin>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    failure_toast_shown: bool,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    pub(super) phase: LoadPhase,
}

impl Default for FindSplit {
    fn default() -> Self {
        Self {
            slot: slot(load_find_module),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            waker: None,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            pending: None,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            stale_origin: None,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            failure_toast_shown: false,
            phase: LoadPhase::Idle,
        }
    }
}

impl FindSplit {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    fn needs_poll(&self) -> bool {
        self.slot.is_loading() || self.phase.is_requested()
    }
}

#[rune::split("find")]
pub(crate) async fn load_find_module() -> FindModule {
    #[cfg(target_arch = "wasm32")]
    crate::workspace::search::unicode_split::request_unicode_ops();
    build_module()
}

fn build_module() -> FindModule {
    FindModule {
        init_state: init_state_impl,
        is_focused: |s| opencode_feature_find::is_focused(s),
        is_open: |s| s.kernel.slots.get(&FIND).is_open(),
        open: |s, tx| opencode_feature_find::open(s, tx),
        open_at: |s, query, message, tx| opencode_feature_find::open_at(s, query, message, tx),
        #[cfg(not(target_arch = "wasm32"))]
        open_from_menu: |s, tx| opencode_feature_find::open_from_menu(s, tx),
        close: |s, tx| opencode_feature_find::close(s, tx),
        step: |s, delta, tx| opencode_feature_find::step(s, delta, tx),
        poll: |s, tx| opencode_feature_find::poll(s, tx),
        shortcut: |s, ev, tx| opencode_feature_find::shortcut(s, ev, tx),
        dismiss_key: |s, ev, tx| {
            opencode_feature_find::dismiss_key(s, ev, tx);
        },
        bar: opencode_feature_find::bar::<App>,
        preview_overlay: opencode_feature_find::preview_overlay::<App>,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        markdown_find: rune_kit::markdown::find_with,
    }
}

fn init_state_impl(s: &mut App, waker: Option<Waker>) {
    if s.kernel.slots.try_untracked(&FIND).is_none() {
        s.kernel.slots.insert(&FIND, Find::default());
    }
    if let Some(w) = waker {
        opencode_feature_find::setup(s, w);
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
fn eager_module() -> FindModule {
    static MOD: OnceLock<FindModule> = OnceLock::new();
    *MOD.get_or_init(build_module)
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
fn init_eager(s: &mut App, waker: Waker) {
    (eager_module().init_state)(s, Some(waker));
    s.kernel.slots.get_or_default_mut_untracked(&FIND_SPLIT).phase = LoadPhase::Initialized;
}

/// Attaches the window waker to the split loader (and immediately to `FIND` when already ready).
pub(crate) fn set_waker(s: &mut App, waker: Waker) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        s.kernel.slots.get_or_default_mut_untracked(&FIND_SPLIT).slot.set_waker(waker.clone());
        init_eager(s, waker);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let ready = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&FIND_SPLIT);
            st.slot.set_waker(waker.clone());
            if st.phase == LoadPhase::Initialized {
                st.slot.value().copied()
            } else {
                st.waker = Some(waker.clone());
                None
            }
        };
        if let Some(module) = ready {
            (module.init_state)(s, Some(waker));
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(super) fn ready_module(s: &App) -> Option<FindModule> {
    let st = s.kernel.slots.try_untracked(&FIND_SPLIT)?;
    (st.phase == LoadPhase::Initialized)
        .then(|| st.slot.value().copied())
        .flatten()
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
fn ready_module(_s: &App) -> Option<FindModule> {
    Some(eager_module())
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
fn origin_active(origin: &ActionOrigin, s: &App) -> bool {
    origin.matches_foreground(s) && super::timeline_visible(s)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn has_active_banner(st: &FindSplit, s: &App) -> bool {
    match st.phase {
        LoadPhase::Requested { .. } | LoadPhase::Failed { stale: false } => {
            st.pending.as_ref().is_some_and(|req| origin_active(&req.origin, s))
        }
        LoadPhase::Failed { stale: true } => {
            st.stale_origin.as_ref().is_some_and(|orig| origin_active(orig, s))
        }
        LoadPhase::Idle | LoadPhase::Initialized => false,
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn has_active_banner_in(s: &App) -> bool {
    s.kernel.slots.try_untracked(&FIND_SPLIT).is_some_and(|st| has_active_banner(st, s))
}

/// Returns `true` when `find.split` has no active load, retry timer, or pending/stale origin.
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn is_idle(_s: &App) -> bool { true }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn is_idle(s: &App) -> bool {
    s.kernel.slots.try_untracked(&FIND_SPLIT)
        .is_none_or(|st| !st.needs_poll() && st.pending.is_none() && st.stale_origin.is_none())
}

/// Returns `true` on split web while a foreground Find open is actively waiting on chunk load.
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn is_loading_pending(_s: &App) -> bool { false }

/// Returns `true` on split web while a foreground Find open is actively waiting on chunk load.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn is_loading_pending(s: &App) -> bool {
    s.kernel.slots.try_get(&FIND_SPLIT).is_some_and(|st| {
        st.phase.is_requested() && st.pending.as_ref().is_some_and(|req| origin_active(&req.origin, s))
    })
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn blur_composer(s: &mut App, tx: &mut Tx) {
    crate::panels::blur_side_focus(s);
    if rune::Tracked::untracked(&s.composer).is_composing() {
        s.composer.cancel_composition();
    }
    if rune::Tracked::untracked(&s.composer).focused {
        s.composer.focused = false;
    }
    tx.blur();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn park_pending_focus(s: &App, tx: &mut Tx) {
    let key = s.kernel.slots.try_untracked(&FIND_SPLIT).and_then(|st| {
        if !has_active_banner(st, s) {
            return None;
        }
        match st.phase {
            LoadPhase::Requested { .. } => Some("find-split-loading"),
            LoadPhase::Failed { .. } => Some("find-split-failed"),
            LoadPhase::Idle | LoadPhase::Initialized => None,
        }
    });
    if let Some(key) = key {
        // Override any earlier `Tx::focus("prompt", ...)` issued in the same transaction (e.g.
        // `App::open` right before `open_find_at` from switcher / Home search), because Rune
        // latches `cold.focus_to` after `tx.blur`.
        tx.focus(key, false);
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn preload(s: &mut App, tx: &mut Tx) { request_load_inner(s, None, tx); }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn request_load_inner(s: &mut App, pending: Option<PendingOpen>, tx: &mut Tx) {
    let keep_existing = pending.is_none()
        && s.kernel
            .slots
            .try_untracked(&FIND_SPLIT)
            .and_then(|st| st.pending.as_ref())
            .is_some_and(|req| origin_active(&req.origin, s));
    let changed = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&FIND_SPLIT);
        let had_pending = st.pending.is_some();
        let had_stale = st.stale_origin.take().is_some();
        if let Some(req) = pending {
            st.pending = Some(req);
        } else if !keep_existing {
            st.pending = None;
        }
        let mut changed = had_stale || st.pending.is_some() != had_pending;
        match st.phase {
            LoadPhase::Idle => {
                st.phase = LoadPhase::Requested { retry: false };
                changed = true;
            }
            LoadPhase::Failed { .. } => {
                st.failure_toast_shown = false;
                st.phase = LoadPhase::Requested { retry: true };
                changed = true;
            }
            LoadPhase::Requested { .. } | LoadPhase::Initialized => {}
        }
        if let LoadPhase::Requested { retry } = st.phase {
            crate::workspace::search::unicode_split::request_unicode_ops();
            if st.slot.is_idle() {
                changed |= st.slot.load(tx);
            } else if retry && st.slot.is_failed() {
                st.phase = LoadPhase::Requested { retry: false };
                changed |= st.slot.retry(tx);
            }
        }
        changed
    };
    if changed {
        s.kernel.slots.touch(&FIND_SPLIT);
    }
    let settled = s
        .kernel
        .slots
        .try_untracked(&FIND_SPLIT)
        .is_some_and(|st| st.slot.value().is_some() || st.slot.is_failed());
    if settled {
        poll_load(s, tx);
    } else if changed {
        wake_app(s);
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn open_inner(s: &mut App, target: Option<PendingTarget>, tx: &mut Tx) {
    let Some(id) = s.active_session_id().map(str::to_owned) else {
        return;
    };
    super::reveal_timeline(s, &id, tx);
    super::close_picker(s);
    // Sync history before capturing `ActionOrigin` so a preceding `App::open` in the same event
    // (switcher / Home search calling `open` then `open_find_at`) does not advance `nav.index()`
    // on the next tick and discard the queued open.
    s.sync_history();
    blur_composer(s, tx);
    tx.instant();
    let pending = PendingOpen { origin: ActionOrigin::capture(s), target };
    request_load_inner(s, Some(pending), tx);
    park_pending_focus(s, tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn retry_load(s: &mut App, tx: &mut Tx) {
    blur_composer(s, tx);
    // Pass `None` so `request_load_inner` preserves a still-valid pending open across retry.
    request_load_inner(s, None, tx);
    park_pending_focus(s, tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn cancel_pending(s: &mut App, tx: &mut Tx) {
    let changed = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&FIND_SPLIT) else {
            return;
        };
        let had_pending = st.pending.take().is_some();
        let had_stale = st.stale_origin.take().is_some();
        let reset_phase = st.phase.is_requested() && !st.slot.is_loading();
        if reset_phase {
            st.phase = LoadPhase::Idle;
        }
        had_pending || had_stale || reset_phase
    };
    if changed {
        s.kernel.slots.touch(&FIND_SPLIT);
        if tx.focused() != Some("prompt") {
            tx.blur();
        }
        tx.instant();
    }
}

/// Drives the `find` split chunk loader, replaying a still-valid pending open on `Ready` and
/// pruning stale pending/banner state on navigation, server switch, or Settings open.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn poll_load(s: &mut App, tx: &mut Tx) -> bool {
    let (needs_step, drop_pending, drop_stale) = match s.kernel.slots.try_untracked(&FIND_SPLIT) {
        Some(st) => {
            let drop_pending = st.pending.as_ref().is_some_and(|req| !origin_active(&req.origin, s));
            let drop_stale = st.stale_origin.as_ref().is_some_and(|orig| !origin_active(orig, s));
            (st.needs_poll(), drop_pending, drop_stale)
        }
        None => (false, false, false),
    };
    if !needs_step {
        if !drop_pending && !drop_stale {
            return false;
        }
        let cleared = if let Some(st) = s.kernel.slots.try_get_mut_untracked(&FIND_SPLIT) {
            if drop_pending {
                st.pending = None;
            }
            if drop_stale {
                st.stale_origin = None;
            }
            true
        } else {
            false
        };
        if cleared {
            s.kernel.slots.touch(&FIND_SPLIT);
        }
        return cleared;
    }
    enum Outcome {
        Pending,
        Failed {
            stale: bool,
            show_toast: bool,
        },
        Ready {
            became_ready: bool,
            module: FindModule,
            waker: Option<Waker>,
            pending: Option<PendingOpen>,
        },
    }
    let (changed, outcome) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&FIND_SPLIT);
        let mut changed = false;
        if let LoadPhase::Requested { retry } = st.phase {
            if st.slot.is_idle() {
                changed |= st.slot.load(tx);
            } else if retry && st.slot.is_failed() {
                st.phase = LoadPhase::Requested { retry: false };
                changed |= st.slot.retry(tx);
            }
        }
        changed |= st.slot.poll(tx);
        if let Some(module) = st.slot.value().copied() && crate::workspace::search::unicode_split::wait_settled(wake_app) {
            let became_ready = st.phase != LoadPhase::Initialized;
            if became_ready {
                st.phase = LoadPhase::Initialized;
                st.failure_toast_shown = false;
            }
            let waker = became_ready.then(|| st.waker.take()).flatten();
            let pending = st.pending.take();
            let had_stale = st.stale_origin.take().is_some();
            (
                changed || became_ready || had_stale,
                Outcome::Ready { became_ready, module, waker, pending },
            )
        } else if let Some(stale) = slot_failed_stale(&st.slot) {
            if drop_stale {
                st.stale_origin = None;
            }
            // Preserve `pending` across retryable failures (`stale == false`) while the user stays
            // on the originating foreground session so clicking retry still opens it (with query/
            // message target). Clear `pending` immediately on permanent `SplitError::Stale`.
            let fresh_stale = if stale {
                st.pending.take().map(|req| req.origin).filter(|_| !drop_pending)
            } else {
                if drop_pending {
                    st.pending = None;
                }
                None
            };
            if let Some(orig) = fresh_stale {
                st.stale_origin = Some(orig);
            }
            let same_failure = st.phase == LoadPhase::Failed { stale };
            if same_failure {
                (changed || drop_pending || drop_stale, Outcome::Pending)
            } else {
                st.phase = LoadPhase::Failed { stale };
                let show_toast = !st.failure_toast_shown
                    && (st.pending.is_some() || st.stale_origin.is_some());
                if show_toast {
                    st.failure_toast_shown = true;
                }
                (true, Outcome::Failed { stale, show_toast })
            }
        } else {
            if drop_pending {
                st.pending = None;
            }
            if drop_stale {
                st.stale_origin = None;
            }
            (changed || drop_pending || drop_stale, Outcome::Pending)
        }
    };
    if changed {
        s.kernel.slots.touch(&FIND_SPLIT);
    }
    match outcome {
        Outcome::Pending => {
            if is_loading_pending(s)
                && (rune::Tracked::untracked(&s.composer).focused || tx.focused() == Some("prompt"))
            {
                blur_composer(s, tx);
                tx.focus("find-split-loading", false);
                true
            } else {
                changed
            }
        }
        Outcome::Failed { stale, show_toast } => {
            super::markdown_find_bridge::on_failed(stale);
            if has_active_banner_in(s) {
                blur_composer(s, tx);
                park_pending_focus(s, tx);
            }
            if show_toast {
                toast_load_failure(s, "Find", stale);
            }
            true
        }
        Outcome::Ready { became_ready, module, waker, pending } => {
            if became_ready {
                (module.init_state)(s, waker);
                super::markdown_find_bridge::on_ready(s, module.markdown_find, tx);
            }
            let opened = if let Some(req) = pending && origin_active(&req.origin, s) {
                match req.target {
                    Some(target) => (module.open_at)(s, &target.query, &target.message, tx),
                    None => (module.open)(s, tx),
                }
                true
            } else {
                false
            };
            changed || became_ready || opened
        }
    }
}

/// Tick handler for `"find.poll"` (`O(1)` `false` until the `find` chunk is initialized).
pub(crate) fn poll_find(s: &mut App, tx: &mut Tx) -> bool {
    ready_module(s).is_some_and(|m| (m.poll)(s, tx))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn bar_shell(p: &Pal, key: &'static str, role: &'static str, label: &'static str) -> El {
    row()
        .key(key)
        .role(role)
        .label_static(label)
        .focusable(true)
        .tab_index(-1)
        .no_focus_ring()
        .transition(Transition::none())
        .h(28.0)
        .w(240.0)
        .pl(8.0)
        .pr(4.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(p.bg_base)
        .box_shadow(Pal::ring_out(p.border))
        .child(icon(&MAGNIFYING_GLASS, 16.0).color(p.icon_muted))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn close_button(p: &Pal) -> El {
    let label = t!("ui.common.close");
    row()
        .key("find-split-close")
        .role("button")
        .label_static(label)
        .help(label)
        .size(20.0, 20.0)
        .center()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .on_press(cancel_pending)
        .child(icon(&XMARK_SMALL, 16.0).color(p.icon_muted))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn loading_bar(p: &Pal) -> El {
    bar_shell(p, "find-split-loading", "status", t!("common.loading"))
        .child(skeleton_bar(p, 96.0, 10.0, 0.55).grow(1.0).shrink().min_w(24.0))
        .child(close_button(p))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn failed_bar(p: &Pal, stale: bool) -> El {
    let (status, action_key, action_label) = if stale {
        ("Update ready", "find-split-reload", t!("rune.plugins.reload"))
    } else {
        ("Couldn't load", "find-split-retry", t!("common.retry"))
    };
    let action_btn = row()
        .key(action_key)
        .role("button")
        .label_static(action_label)
        .h(20.0)
        .px(6.0)
        .center()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            if !stale || !reload_browser_page() {
                retry_load(s, tx);
            }
        })
        .child(text(action_label).font(UI_SMALL).color(p.text));
    bar_shell(p, "find-split-failed", "group", t!("session.search.placeholder"))
        .child(text(status).font(UI_SMALL).color(p.muted).grow(1.0).shrink().min_w(0.0).truncate_fade())
        .child(action_btn)
        .child(close_button(p))
}

pub(crate) fn bar(s: &App, p: &Pal) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().bar)(s, p)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let st = s.kernel.slots.try_get(&FIND_SPLIT)?;
        if st.phase == LoadPhase::Initialized {
            return (st.slot.value().copied()?.bar)(s, p);
        }
        if !has_active_banner(st, s) {
            return None;
        }
        match st.phase {
            LoadPhase::Requested { .. } => Some(loading_bar(p)),
            LoadPhase::Failed { stale } => Some(failed_bar(p, stale)),
            LoadPhase::Idle | LoadPhase::Initialized => None,
        }
    }
}

pub(crate) fn preview_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
    ready_module(s)
        .and_then(|m| (m.preview_overlay)(s, &crate::palette::pal(s.dark(cx))))
        .into_iter()
        .collect()
}

pub(crate) fn is_open(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().is_open)(s)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let Some(st) = s.kernel.slots.try_get(&FIND_SPLIT) else {
            return false;
        };
        if st.phase == LoadPhase::Initialized {
            return st.slot.value().copied().is_some_and(|m| (m.is_open)(s));
        }
        has_active_banner(st, s)
    }
}

pub(crate) fn is_input_focused(s: &App) -> bool {
    ready_module(s).is_some_and(|m| (m.is_focused)(s))
}

pub(crate) fn open(s: &mut App, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().open)(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.open)(s, tx);
    } else {
        open_inner(s, None, tx);
    }
}

pub(crate) fn open_at(s: &mut App, query: &str, message: &str, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().open_at)(s, query, message, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.open_at)(s, query, message, tx);
    } else {
        open_inner(
            s,
            Some(PendingTarget { query: query.to_owned(), message: message.to_owned() }),
            tx,
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn open_from_menu(s: &mut App, tx: &mut Tx) {
    (eager_module().open_from_menu)(s, tx);
}

pub(crate) fn close(s: &mut App, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().close)(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.close)(s, tx);
    } else {
        cancel_pending(s, tx);
    }
}

pub(crate) fn step(s: &mut App, delta: i32, tx: &mut Tx) {
    if let Some(m) = ready_module(s) {
        (m.step)(s, delta, tx);
    }
}

/// Consumes `Enter` (outside `Alt`/`Logo`) and plain printable text while a pending Find load is
/// in flight so keys cannot edit or submit the composer before `find-input` mounts.
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn swallow_loading_key(_s: &App, _ev: &KeyEvent, _tx: &Tx) -> bool { false }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn swallow_loading_key(s: &App, ev: &KeyEvent, tx: &Tx) -> bool {
    if ev.key == Key::Escape || (s.opening.is_none() && Bind::Find.matches_tx(ev, tx)) {
        return false;
    }
    let plain_mods = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo);
    let swallow_enter = ev.key == Key::Enter && !(ev.mods.alt || ev.mods.logo);
    let swallow_text = plain_mods
        && matches!(&ev.key, Key::Text(t) if !t.is_empty() && !t.chars().any(char::is_control));
    (swallow_enter || swallow_text)
        && is_loading_pending(s)
        && tx.focused().is_none_or(|k| k == "find-split-loading" || k == "prompt")
}

pub(crate) fn shortcut(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().shortcut)(s, ev, tx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = ready_module(s) {
            return (m.shortcut)(s, ev, tx);
        }
        if App::settings_open(s) {
            return false;
        }
        if s.opening.is_none() && Bind::Find.matches_tx(ev, tx) {
            if s.active_session_id().is_some() {
                open_inner(s, None, tx);
                return true;
            }
            if matches!(*s.route, Route::Home) {
                App::focus_home_search(s, tx);
                return true;
            }
            return false;
        }
        swallow_loading_key(s, ev, tx)
    }
}

pub(crate) fn dismiss_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().dismiss_key)(s, ev, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.dismiss_key)(s, ev, tx);
    } else if ev.key == Key::Escape
        && s.active_session_id().is_some()
        && super::timeline_visible(s)
        && has_active_banner_in(s)
    {
        cancel_pending(s, tx);
    }
}
