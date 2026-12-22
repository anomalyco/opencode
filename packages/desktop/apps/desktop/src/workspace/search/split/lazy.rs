//! Split `wasm32` loader state machine and pending modal coordination for
//! `#[rune::split("switcher")]` (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use std::cell::Cell;
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
use opencode_feature_switcher::{OVERLAY_ID, SwitcherMode, SwitcherPhase};
use opencode_i18n::t;
use opencode_kernel::{AppEnv, AppOverlays};
use rune::lazy::LazyView;
use rune::tracked::Paused;
use rune::{Cx, El, Key, KeyEvent, Tracked, Tx, Waker};
use session_view::dialog::DialogSize;
use super::modal;
use super::origin::UiOrigin;
use super::{PROJECT_SWITCHER, SWITCHER, SWITCHER_SPLIT, SwitcherModule, Target, dismiss, open_mode, project_split, ready_module, remote_split};
use crate::surfaces::split::{LoadPhase, WakeGate, slot_failed_stale, toast_load_failure, wake_app};
use crate::widgets::{self, DialogKind, Fit};
use crate::{App, jobs::Apply, keymap::Bind};

const SURFACE_NAME: &str = "Search";

#[derive(Default)]
pub(super) struct State {
    pub(super) schedule_poll: Option<Waker>,
    pub(super) wake_gate: Arc<WakeGate>,
    pending_open: Option<PendingOpen>,
    stale_modal: Option<StaleModal>,
    explicit_request: bool,
    failure_toast_shown: bool,
    last_home_hash: Option<u64>,
    queued_home_hash: Cell<Option<u64>>,
}

impl State {
    fn active_modal(&self) -> Option<&ModalOrigin> {
        match &self.pending_open {
            Some(p) => Some(&p.ctx),
            None => self.stale_modal.as_ref().map(|m| &*m.ctx),
        }
    }
    pub(super) fn has_pending(&self) -> bool { self.active_modal().is_some() }
    fn take_modal(&mut self) -> Option<Box<ModalOrigin>> {
        match self.pending_open.take() {
            Some(p) => Some(p.ctx),
            None => self.stale_modal.take().map(|m| m.ctx),
        }
    }
}

pub(super) enum PendingKind {
    OpenNow,
    Switcher(SwitcherMode),
}

impl PendingKind {
    const fn switcher_mode(&self) -> SwitcherMode {
        match self { Self::OpenNow => SwitcherMode::All, Self::Switcher(mode) => *mode }
    }
}

struct ModalOrigin { origin: UiOrigin, restore_composer: bool, restore_focus: Option<String> }
struct PendingOpen { kind: PendingKind, ctx: Box<ModalOrigin> }
struct StaleModal { ctx: Box<ModalOrigin> }

enum Outcome {
    Pending { dropped: bool, loading: bool },
    Failed { stale: bool, dropped: bool, show_toast: bool },
    Ready { became_ready: bool, pending: Option<PendingOpen>, dropped_stale: bool },
}

// Keep `SwitcherModule` outside `Outcome` to avoid `clippy::large_enum_variant`.
struct PollStep {
    changed: bool,
    module: Option<SwitcherModule>,
    outcome: Outcome,
}

pub(super) fn setup_waker(s: &mut App, w: Waker) {
    let queued = Arc::new(AtomicBool::new(false));
    let deliver = Mutex::new(s.deliverer());
    let schedule: Waker = Arc::new(move || {
        if queued.swap(true, Ordering::AcqRel) { return; }
        let clear = Arc::clone(&queued);
        let job: Apply = Box::new(move |app: &mut App, tx: &mut Tx| { clear.store(false, Ordering::Release); poll(app, tx); });
        match deliver.lock() { Ok(send) => send(job), Err(poisoned) => (poisoned.into_inner())(job) }
    });
    let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
    st.waker = Some(w);
    st.lazy.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

#[inline]
pub(super) fn has_pending(s: &App) -> bool {
    s.kernel.slots.try_untracked(&SWITCHER_SPLIT).is_some_and(|st| st.lazy.has_pending())
}

fn schedule_poll_now(s: &App) {
    if let Some(schedule) = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).and_then(|st| st.lazy.schedule_poll.clone()) {
        schedule();
    } else {
        s.later(Box::new(|app: &mut App, tx: &mut Tx| { poll(app, tx); }));
    }
}

pub(super) fn request_load(s: &mut App, allow_retry: bool, explicit: bool, mut tx: Option<&mut Tx>) {
    let (changed, settled, need_later) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
        if !matches!(st.phase, LoadPhase::Failed { stale: true }) { st.lazy.explicit_request |= explicit; }
        let mut changed = false;
        match st.phase {
            LoadPhase::Idle => { st.phase = LoadPhase::Requested { retry: false }; changed = true; }
            LoadPhase::Failed { stale: false } if allow_retry => {
                st.lazy.failure_toast_shown = false;
                st.lazy.wake_gate.disarm();
                st.phase = LoadPhase::Requested { retry: true };
                changed = true;
            }
            _ => {}
        }
        let mut need_later = false;
        if let LoadPhase::Requested { retry } = st.phase {
            match tx.as_deref_mut() {
                Some(tx) if st.slot.is_idle() => changed |= st.slot.load(tx),
                Some(tx) if retry && st.slot.is_failed() => { st.phase = LoadPhase::Requested { retry: false }; changed |= st.slot.retry(tx); }
                Some(_) => {}
                None => need_later = true,
            }
        }
        (changed, st.slot.value().is_some() || st.slot.is_failed(), need_later)
    };
    if changed { s.kernel.slots.touch(&SWITCHER_SPLIT); }
    if need_later {
        schedule_poll_now(s);
    } else if let Some(tx) = tx {
        if settled { poll(s, tx); } else { modal::sync_wake_timer(s, tx.clock()); if changed { wake_app(s); } }
    }
}

fn hash_query(q: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for b in q.bytes() { h ^= u64::from(b); h = h.wrapping_mul(0x0100_0000_01b3); }
    h
}

pub(super) fn home_search_loading(s: &App) -> bool {
    let st = s.kernel.slots.get(&SWITCHER_SPLIT);
    !st.phase.is_failed() || (matches!(st.phase, LoadPhase::Failed { stale: false }) && st.lazy.queued_home_hash.get().is_some())
}

pub(super) fn maybe_schedule_home_query(s: &App, q: &str) {
    let st = s.kernel.slots.get(&SWITCHER_SPLIT);
    let trimmed = q.trim();
    if trimmed.is_empty() { return; }
    let h = hash_query(trimmed);
    let can_start = (st.phase == LoadPhase::Idle && st.slot.is_idle())
        || (matches!(st.phase, LoadPhase::Failed { stale: false }) && st.lazy.last_home_hash != Some(h));
    if can_start && st.lazy.queued_home_hash.get() != Some(h) {
        st.lazy.queued_home_hash.set(Some(h));
        s.later(Box::new(move |app, tx| ensure_home_loaded(app, h, tx)));
    }
}

fn ensure_home_loaded(s: &mut App, query_hash: u64, tx: &mut Tx) {
    if ready_module(s).is_some() { return; }
    let allow_retry = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
        if st.lazy.queued_home_hash.get() == Some(query_hash) { st.lazy.queued_home_hash.set(None); }
        match st.phase {
            LoadPhase::Failed { stale: false } if st.lazy.last_home_hash != Some(query_hash) => { st.lazy.last_home_hash = Some(query_hash); true }
            LoadPhase::Idle => { st.lazy.last_home_hash = Some(query_hash); false }
            _ => return,
        }
    };
    request_load(s, allow_retry, false, Some(tx));
}

pub(super) fn ensure_loaded(s: &mut App, tx: &mut Tx) {
    if ready_module(s).is_some() { return; }
    let q_hash = { let q = Tracked::untracked(&s.search).text.trim(); (!q.is_empty()).then(|| hash_query(q)) };
    if let Some(h) = q_hash { ensure_home_loaded(s, h, tx); return; }
    if let Some(st) = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT) { st.lazy.last_home_hash = None; }
    request_load(s, false, false, Some(tx));
}

pub(super) fn cancel_switcher_for_sibling(s: &mut App) -> Option<(bool, Option<String>)> {
    let valid = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
        .and_then(|st| st.lazy.active_modal()).is_some_and(|c| c.origin.is_valid(s, false));
    let removed = {
        let st = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT)?;
        let removed = st.lazy.take_modal()?;
        st.lazy.explicit_request = false;
        if st.phase.is_requested() && !st.slot.is_loading() {
            st.phase = LoadPhase::Idle;
        }
        removed
    };
    s.kernel.slots.touch(&SWITCHER_SPLIT);
    AppOverlays::on_overlay_closed(s, OVERLAY_ID);
    valid.then_some((removed.restore_composer, removed.restore_focus))
}

/// Cancels any pending `switcher` or `project_switcher` modal when `remote_picker` opens.
pub(super) fn cancel_pending_for_sibling(s: &mut App) -> Option<(bool, Option<String>)> {
    let switcher = cancel_switcher_for_sibling(s);
    let project = project_split::cancel_pending_for_sibling(s);
    switcher.or(project)
}

pub(super) fn request_open(s: &mut App, kind: PendingKind, mut tx: Option<&mut Tx>) {
    let origin = {
        let _paused = Paused::new();
        UiOrigin::capture(s, true)
    };
    let return_focus = tx.as_deref().and_then(|t| t.focused()).map(str::to_owned).filter(|k| {
        !matches!(
            k.as_str(),
            "switcher-input" | "project-switcher-input" | "directory-picker-input"
                | "switcher-split-retry" | "switcher-split-reload" | "switcher-split-close"
                | "remote-picker-split-retry" | "remote-picker-split-reload" | "remote-picker-split-close"
        )
    });
    let (composer_focused, search_focused) = (Tracked::untracked(&s.composer).focused, Tracked::untracked(&s.search).focused);
    let (project_origin, project_open) = match s.kernel.slots.try_untracked(&PROJECT_SWITCHER) {
        Some(ps) => (ps.restore_origin(), ps.is_open()),
        None => (None, false),
    };
    let prev_valid = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
        .and_then(|st| st.lazy.active_modal()).is_some_and(|c| c.origin.is_valid(s, false));
    let project_pending_focus = project_split::cancel_pending_for_sibling(s);
    let mut sibling = remote_split::take_pending_for_sibling(s);
    let remote_focus = sibling.as_mut().and_then(|sib| sib.restore.take());
    let (stale, was_open, overlay_focus) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
        let stale = st.phase == LoadPhase::Failed { stale: true } || slot_failed_stale(&st.slot) == Some(true);
        let (was_open, prev_ctx) = match st.lazy.take_modal() {
            Some(c) => (true, prev_valid.then_some(*c)),
            None => (false, None),
        };
        let (prev_restore_composer, prev_restore_focus) = match prev_ctx {
            Some(c) => (c.restore_composer, c.restore_focus),
            None => match project_origin.or(project_pending_focus).or(remote_focus) {
                Some((rc, rf)) => (rc, rf),
                None => (false, None),
            },
        };
        let restore_composer = composer_focused || prev_restore_composer;
        let restore_focus = prev_restore_focus.or(return_focus);
        let overlay_focus = restore_focus.clone();
        let ctx = Box::new(ModalOrigin { origin, restore_composer, restore_focus });
        if stale {
            st.phase = LoadPhase::Failed { stale: true };
            st.lazy.explicit_request = false;
            st.lazy.wake_gate.disarm();
            st.lazy.stale_modal = Some(StaleModal { ctx });
        } else {
            st.lazy.pending_open = Some(PendingOpen { kind, ctx });
        }
        (stale, was_open, overlay_focus)
    };
    if project_open { project_split::close(s, false); }
    if composer_focused { s.composer.focused = false; }
    if search_focused { s.search.focused = false; }
    s.kernel.slots.touch(&SWITCHER_SPLIT);
    if !was_open {
        AppOverlays::on_overlay_opened(s, OVERLAY_ID, overlay_focus);
        if stale { toast_load_failure(s, SURFACE_NAME, true); }
    }
    if let Some(sib) = sibling {
        remote_split::finish_sibling_cancel(s, sib, tx.as_deref_mut());
        if Tracked::untracked(&s.composer).focused { s.composer.focused = false; }
    }
    if !stale { request_load(s, true, true, tx); }
}

fn restore_after_cancel(s: &mut App, ctx: ModalOrigin, restore: bool, tx: Option<&mut Tx>) {
    if !restore { return; }
    if ctx.restore_composer && s.has_composer() { s.composer.focused = true; }
    else if !ctx.restore_composer && let Some(key) = ctx.restore_focus && let Some(tx) = tx { tx.return_focus(key, tx.focus_visible()); }
}

pub(super) fn cancel_pending(s: &mut App, restore: bool, tx: Option<&mut Tx>) {
    let removed = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT) else { return };
        let Some(removed) = st.lazy.take_modal() else { return };
        st.lazy.explicit_request = false;
        if st.phase.is_requested() && !st.slot.is_loading() {
            st.phase = LoadPhase::Idle;
        }
        removed
    };
    s.kernel.slots.touch(&SWITCHER_SPLIT);
    AppOverlays::on_overlay_closed(s, OVERLAY_ID);
    restore_after_cancel(s, *removed, restore, tx);
}

pub(super) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let mode = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).and_then(|st| st.lazy.pending_open.as_ref()).map(|p| p.kind.switcher_mode());
    let toggle = |app: &mut App, tx: &mut Tx, want: SwitcherMode| {
        if mode == Some(want) { dismiss(app, tx, Target::Switcher); } else { open_mode(app, want, tx); }
        true
    };
    let open = mode.is_some() || has_pending(s);
    if ev.key == Key::Escape && open { dismiss(s, tx, Target::Switcher); return true; }
    if Bind::CommandSearch.matches_tx(ev, tx) { return toggle(s, tx, SwitcherMode::Commands); }
    if Bind::FileOpen.matches_tx(ev, tx) && s.active_session_id().is_some() && !s.settings_open() { return toggle(s, tx, SwitcherMode::All); }
    if mode.is_some() && Bind::QuickOpen.matches_tx(ev, tx) { return toggle(s, tx, SwitcherMode::QuickOpen); }
    if Bind::Palette.matches_tx(ev, tx) { return toggle(s, tx, SwitcherMode::All); }
    if Bind::SessionSearch.matches_tx(ev, tx) { return toggle(s, tx, SwitcherMode::Sessions); }
    open && modal::consumes_pending_key(ev, tx)
}

fn replay(s: &mut App, m: SwitcherModule, kind: PendingKind, tx: &mut Tx) {
    match kind {
        PendingKind::OpenNow => (m.open_now)(s, Target::Switcher),
        PendingKind::Switcher(mode) => (m.open_mode)(s, mode, tx),
    }
}

pub(super) fn poll_if_pending(s: &mut App, tx: &mut Tx) -> bool {
    let active = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).is_some_and(|st| {
        st.slot.is_loading() || st.phase.is_requested() || st.lazy.has_pending()
    });
    active && poll(s, tx)
}

fn active_modal_invalid(s: &App) -> bool {
    s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
        .and_then(|st| st.lazy.active_modal())
        .is_some_and(|ctx| !ctx.origin.is_valid(s, false))
}

pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let drop_modal = active_modal_invalid(s);
    let needs_step = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
        .is_some_and(|st| st.slot.is_loading() || st.phase.is_requested());
    if !needs_step {
        if drop_modal && s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT).and_then(|st| {
            let removed = st.lazy.take_modal()?;
            st.lazy.explicit_request = false;
            Some(removed)
        }).is_some() {
            s.kernel.slots.touch(&SWITCHER_SPLIT);
            AppOverlays::on_overlay_closed(s, OVERLAY_ID);
            return true;
        }
        return false;
    }
    let step = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
        let mut changed = false;
        if let LoadPhase::Requested { retry } = st.phase {
            if st.slot.is_idle() { changed |= st.slot.load(tx); }
            else if retry && st.slot.is_failed() { st.phase = LoadPhase::Requested { retry: false }; changed |= st.slot.retry(tx); }
        }
        changed |= st.slot.poll(tx);
        if let Some(module) = st.slot.value().copied() {
            let became_ready = st.phase != LoadPhase::Initialized;
            if became_ready {
                st.phase = LoadPhase::Initialized;
                st.lazy.explicit_request = false;
                st.lazy.failure_toast_shown = false;
                st.lazy.wake_gate.disarm();
                st.lazy.last_home_hash = None;
                st.lazy.queued_home_hash.set(None);
            }
            let pending = st.lazy.pending_open.take();
            let dropped_stale = st.lazy.stale_modal.take().is_some();
            PollStep {
                changed: changed || became_ready || pending.is_some() || dropped_stale,
                module: Some(module),
                outcome: Outcome::Ready { became_ready, pending, dropped_stale },
            }
        } else if let Some(stale) = slot_failed_stale(&st.slot) {
            st.lazy.wake_gate.disarm();
            let (dropped, moved_stale) = if drop_modal {
                st.lazy.explicit_request = false;
                (st.lazy.take_modal().is_some(), false)
            } else if stale && let Some(p) = st.lazy.pending_open.take() {
                st.lazy.stale_modal = Some(StaleModal { ctx: p.ctx });
                (false, true)
            } else { (false, false) };
            let transitioned = st.phase != LoadPhase::Failed { stale };
            let show_toast = transitioned && st.lazy.has_pending() && !drop_modal && st.lazy.explicit_request && !st.lazy.failure_toast_shown;
            if transitioned {
                st.phase = LoadPhase::Failed { stale };
                st.lazy.failure_toast_shown |= show_toast;
                st.lazy.explicit_request = false;
            }
            PollStep {
                changed: changed || dropped || moved_stale || transitioned,
                module: None,
                outcome: Outcome::Failed { stale, dropped, show_toast },
            }
        } else {
            let dropped = drop_modal && {
                st.lazy.explicit_request = false;
                st.lazy.take_modal().is_some()
            };
            PollStep {
                changed: changed || dropped,
                module: None,
                outcome: Outcome::Pending { dropped, loading: st.slot.is_loading() },
            }
        }
    };
    if step.changed { s.kernel.slots.touch(&SWITCHER_SPLIT); }
    match step.outcome {
        Outcome::Pending { dropped, loading } => {
            if dropped { AppOverlays::on_overlay_closed(s, OVERLAY_ID); }
            if loading { modal::sync_wake_timer(s, tx.clock()); }
            step.changed
        }
        Outcome::Failed { stale, dropped, show_toast } => {
            if dropped { AppOverlays::on_overlay_closed(s, OVERLAY_ID); }
            if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
            step.changed
        }
        Outcome::Ready { became_ready, pending, dropped_stale } => {
            let Some(module) = step.module else { return step.changed };
            if became_ready { (module.init_state)(s); s.session_search.invalidate(); }
            if dropped_stale { AppOverlays::on_overlay_closed(s, OVERLAY_ID); }
            let mut replayed = false;
            if let Some(p) = pending {
                AppOverlays::on_overlay_closed(s, OVERLAY_ID);
                let ctx = *p.ctx;
                if ctx.origin.is_valid(s, false) {
                    s.kernel.slots.get_mut(&SWITCHER).phase = SwitcherPhase::Dispatching {
                        restore_composer: ctx.restore_composer, restore_focus: ctx.restore_focus,
                    };
                    replay(s, module, p.kind, tx);
                    if matches!(s.kernel.slots.untracked(&SWITCHER).phase, SwitcherPhase::Dispatching { .. }) {
                        s.kernel.slots.get_mut(&SWITCHER).phase = SwitcherPhase::Closed;
                    }
                    replayed = true;
                }
            }
            step.changed || became_ready || replayed
        }
    }
}

pub(super) fn render_pending_modal(s: &App, cx: &Cx<App>) -> Vec<El> {
    let split = s.kernel.slots.get(&SWITCHER_SPLIT);
    let Some(ctx) = split.lazy.active_modal() else { return Vec::new() };
    if !ctx.origin.is_valid(s, true) { schedule_poll_now(s); return Vec::new(); }
    if split.slot.value().is_some() { schedule_poll_now(s); }
    let p = &crate::palette::pal(s.dark(cx));
    let title = t!("command.session.search");
    let win = widgets::dialog_window(cx, AppEnv::zoom(s));
    let body = if split.phase.is_requested() && split.slot.is_failed() {
        modal::skeleton(p, None)
    } else {
        LazyView::new(&split.slot).region("switcher-split-region", title)
            .placeholder(|| modal::skeleton(p, None))
            .failed(|err| modal::failed(p, Target::Switcher, SURFACE_NAME, err))
            .ready(|_| modal::skeleton(p, None))
            .finish().w_full()
    };
    let card = widgets::dialog_card(p, DialogKind::List).key("switcher-split-dialog").child(body)
        .modal_tx(true, |s: &mut App, tx| dismiss(s, tx, Target::Switcher));
    widgets::sized_modal("switcher", p, DialogSize::Large, Fit::Content, win, card)
}
