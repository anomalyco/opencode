//! Lazy Wasm split boundary (`#[rune::split("subagents")]`) for `opencode-feature-subagents`
//! (activity popover, shell/job polling and wire requests, failure marks, and reply status bar).
//!
//! Lightweight state slots (`SHELLS`, `WORKING_JOBS`, `ACTIVITY_CLOCK`, `SUBAGENT_FAILURES`),
//! `CAPSULE_FILL`/`CAPSULE_RING`, `activity::summary`/`Panel`, `chip` (via `chip_with_knobs`),
//! and trivial synchronous `App` predicates stay in `main.wasm` with zero `dyn SubagentsHost`
//! vtable references. On native desktop and unsplit `-Dev` web builds, [`ready_module`] returns
//! the eagerly built `Copy` vtable synchronously in zero frames.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

use opencode_feature_subagents::shells::PollChange;
use opencode_feature_subagents::{Running, jobs, marks, reply, shells};
use opencode_kernel::Slot;
use opencode_kit::model::Message;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, Transition, Tx, Waker, el};
use serde_json::Value;
use session_view::activity::events::SubagentTarget;
use session_view::palette::Pal;

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use super::SHELLS;
use crate::surfaces::split::LoadPhase;
use crate::{App, Route};

/// Per-window split slot and deferred hydration/open state (`0` new `App` fields).
pub(super) static SUBAGENTS_SPLIT: Slot<SubagentsSplit> = Slot::new_untracked_mut();

/// `Copy` vtable of plain function pointers returned across `#[rune::split("subagents")]`.
#[derive(Clone, Copy)]
pub(super) struct SubagentsModule {
    pub(super) running_subagents: fn(&App, &str) -> Vec<Running>,
    pub(super) resolve_target: for<'a> fn(&'a App, &str, SubagentTarget<'a>) -> Option<&'a str>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    toggle_activity: fn(&mut App, &mut Tx),
    pub(super) has_capsule: fn(&App, &str) -> bool,
    pub(super) counts: fn(&App, &str) -> (usize, usize, usize),
    pub(super) capsule: fn(&App, &Pal, &str) -> Option<El>,
    panel: fn(&App, &Pal, &str) -> Option<El>,
    pub(super) shells_set_open: fn(&mut App, bool),
    pub(super) shells_list: fn(&mut App, &str),
    pub(super) shells_forget_lists: fn(&mut App),
    pub(super) shells_event: fn(&mut App, &str, &Value) -> bool,
    pub(super) shells_poll: fn(&mut App, &mut Tx) -> PollChange,
    pub(super) shells_sync_capsule: fn(&App, Option<&str>) -> bool,
    pub(super) jobs_list_all: fn(&mut App),
    pub(super) jobs_list: fn(&mut App, &str),
    pub(super) jobs_reset: fn(&mut App),
    pub(super) jobs_event: fn(&mut App, &str, &Value) -> bool,
    pub(super) marks_event: fn(&mut App, &str, &Value, &str, &[String]) -> bool,
    pub(super) marks_reset: fn(&mut App),
    pub(super) marks_note_messages: fn(&mut App, &str, &[Message]) -> bool,
    pub(super) marks_note_transcript: fn(&mut App, &str) -> bool,
    pub(super) reply_status_line: fn(&App, &Pal, &str) -> Option<El>,
}

/// Per-window loader slot and lazy state stored in [`SUBAGENTS_SPLIT`].
pub(super) struct SubagentsSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    slot: SplitSlot<SubagentsModule>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy: lazy::State,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    phase: LoadPhase,
}

impl Default for SubagentsSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_subagents_module),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            lazy: lazy::State::default(),
            phase: LoadPhase::Idle,
        }
    }
}

// `#[rune::split]` splices the body block into `async move { $block }` for both the native wrapper
// and the generated `const _: ()` wasm32 export (without forwarding outer `fn` attributes there).
#[allow(unused_braces)]
mod loader {
    use super::{SubagentsModule, build_module};

    #[rune::split("subagents")]
    pub(super) async fn load_subagents_module() -> SubagentsModule { build_module() }
}

fn resolve_target_impl<'a>(s: &'a App, parent: &str, target: SubagentTarget<'a>) -> Option<&'a str> {
    opencode_feature_subagents::resolve_target(s, parent, target)
}

fn build_module() -> SubagentsModule {
    SubagentsModule {
        running_subagents: |s, id| opencode_feature_subagents::running_subagents(s, id),
        resolve_target: resolve_target_impl,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        toggle_activity: |s, tx| opencode_feature_subagents::toggle_activity(s, tx),
        has_capsule: |s, id| opencode_feature_subagents::has_capsule(s, id),
        counts: |s, id| opencode_feature_subagents::counts(s, id),
        capsule: opencode_feature_subagents::capsule::<App>,
        panel: opencode_feature_subagents::panel::<App>,
        shells_set_open: |s, open| shells::set_open(s, open),
        shells_list: |s, dir| shells::list(s, dir),
        shells_forget_lists: |s| shells::forget_lists(s),
        shells_event: |s, ty, data| shells::event(s, ty, data),
        shells_poll: |s, tx| shells::poll(s, tx),
        shells_sync_capsule: |s, active| shells::sync_capsule(s, active),
        jobs_list_all: |s| jobs::list_all(s),
        jobs_list: |s, sid| jobs::list(s, sid),
        jobs_reset: |s| jobs::reset(s),
        jobs_event: |s, ty, data| jobs::event(s, ty, data),
        marks_event: |s, ty, data, sid, deleted| marks::event(s, ty, data, sid, deleted),
        marks_reset: |s| marks::reset(s),
        marks_note_messages: |s, id, messages| marks::note_messages(s, id, messages),
        marks_note_transcript: |s, id| marks::note_transcript(s, id),
        reply_status_line: reply::status_line::<App>,
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(super) fn eager_module() -> SubagentsModule {
    static MOD: OnceLock<SubagentsModule> = OnceLock::new();
    *MOD.get_or_init(build_module)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(super) fn ready_module(s: &App) -> Option<SubagentsModule> {
    let st = s.kernel.slots.try_untracked(&SUBAGENTS_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(super) fn ready_module(_s: &App) -> Option<SubagentsModule> { Some(eager_module()) }

/// Wires the window waker (and, on split `wasm32`, a `jobs.poll`-backed `App::deliverer` wake so
/// chunk completion and deadlines run even when `subagents.shells` is gated by `SKIP_TIMELINE_QUIET`).
pub(super) fn setup_waker(s: &mut App, w: Waker) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { rune::split::set_stale_build_waker(w); lazy::setup_waker(s); }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        rune::split::set_stale_build_waker(w.clone());
        let st = s.kernel.slots.get_or_default_mut_untracked(&SUBAGENTS_SPLIT);
        st.slot.set_waker(w);
        st.phase = LoadPhase::Initialized;
    }
}

fn dismiss_scrim() -> El {
    el().key("activity-dismiss").a11y_hidden().absolute(0.0, 0.0).w_full().h_full()
        .transition(Transition::none())
        .on_background_press(|s: &mut App, tx: &mut Tx| { tx.instant(); dismiss(s, false, tx); })
}

fn render_ready_overlay(s: &App, cx: &Cx<App>, m: SubagentsModule) -> Vec<El> {
    let p = &crate::palette::pal(s.dark(cx));
    if let Route::Session { id, server } = &*s.route
        && crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s))
        && let Some(panel) = (m.panel)(s, p, id)
    {
        vec![dismiss_scrim(), panel]
    } else {
        Vec::new()
    }
}

pub(super) fn is_open(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { s.kernel.slots.get(&SHELLS).activity.is_open() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy::is_open(s)
}

pub(super) fn render_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { render_ready_overlay(s, cx, eager_module()) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = lazy::ready_tracked(s) { render_ready_overlay(s, cx, m) } else { lazy::render_pending_overlay(s, cx) }
}

pub(super) fn dismiss(s: &mut App, restore_focus: bool, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _ = (restore_focus, tx); (eager_module().shells_set_open)(s, false); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { let _ = (restore_focus, tx); (m.shells_set_open)(s, false); }
    else { lazy::cancel_pending(s, restore_focus, Some(tx)); }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) mod lazy {
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}};

    use opencode_feature_subagents::activity::{self, MediaCount};
    use opencode_i18n::t;
    use opencode_kit::model::is_job_event;
    use opencode_kit::servers::ServerKey;
    use opencode_ui::popover::{self, MENU};
    use rune::lazy::{LazyError, LazyView};
    use rune::split::SplitError;
    use rune::{Align, Cx, El, Side, Tracked, Tx, Waker, col, row, text};
    use rune_kit::ButtonVariant;
    use serde_json::Value;
    use session_view::palette::Pal;
    use session_view::style::{UI, activity_ring_sized, activity_ring_static};

    use super::{SUBAGENTS_SPLIT, SubagentsModule, dismiss, dismiss_scrim, ready_module};
    use crate::jobs::Apply;
    use crate::palette::kit;
    use crate::pill_menu::PillMenu;
    use crate::surfaces::split::{
        ActionOrigin, LoadPhase, MAX_PENDING_ACTIONS, push_bounded, reload_browser_page,
        skeleton_bar, slot_failed_stale, toast_load_failure, wake_app,
    };
    use crate::{App, Route, Source, widgets};

    const SURFACE_NAME: &str = "Activity";

    pub(in super::super) enum SyncOp<'a> {
        ListAllJobs,
        ListJob(&'a str),
        ListShell(&'a str),
        ShellEvent(&'a str, &'a Value),
        JobEvent(&'a str, &'a Value),
        ForgetShells,
        ResetJobs,
    }

    #[derive(Default)]
    struct WakeGate { next_gen: AtomicU64, armed_gen: AtomicU64, bits: AtomicU64 }

    impl WakeGate {
        fn arm(&self, bits: u64) -> Option<u64> {
            if self.armed_gen.load(Ordering::Acquire) != 0 && self.bits.load(Ordering::Acquire) == bits { return None; }
            let mut id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            if id == 0 { id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1); }
            self.bits.store(bits, Ordering::Release);
            self.armed_gen.store(id, Ordering::Release);
            Some(id)
        }
        fn disarm(&self) { self.armed_gen.store(0, Ordering::Release); }
        fn take_fired(&self, id: u64) -> bool { self.armed_gen.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() }
    }

    struct ModalOrigin {
        origin: ActionOrigin, route: Route, nav_index: usize, settings_open: bool,
        restore_composer: bool, restore_focus: Option<String>,
    }

    impl ModalOrigin {
        fn origin_valid(&self, s: &App, tracked: bool) -> bool {
            let same_route = if tracked { *s.route == self.route } else { *Tracked::untracked(&s.route) == self.route };
            let nav_index = if tracked { s.nav.index() } else { Tracked::untracked(&s.nav).index() };
            let settings_open = if tracked { s.settings_open() }
                else { s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open()) };
            if !self.origin.matches_server(s) || !same_route || nav_index != self.nav_index || settings_open != self.settings_open { return false; }
            if let Some(sid) = self.origin.session.as_deref() && !self.origin.matches_target_session(s, sid) { return false; }
            if !tracked { return true; }
            matches!(&*s.source, Source::Live { .. }) == self.origin.server.is_some()
                && self.origin.server.as_ref().is_none_or(|k| crate::servers::runtime::same_peer_key(k, crate::servers::runtime::active(s)))
        }
    }

    struct PendingOpen { ctx: Box<ModalOrigin> }
    struct StaleModal { ctx: Box<ModalOrigin> }
    enum BufferedEvent { Shell { ty: String, data: Value }, Job { ty: String, data: Value } }

    #[derive(Default)]
    struct PendingSync {
        origin: Option<ActionOrigin>, list_all_jobs: bool, list_job_sessions: Vec<String>,
        list_shell_dirs: Vec<String>, events: VecDeque<BufferedEvent>,
    }

    impl PendingSync {
        fn is_empty(&self) -> bool {
            !self.list_all_jobs && self.list_job_sessions.is_empty() && self.list_shell_dirs.is_empty() && self.events.is_empty()
        }
        fn clear(&mut self) {
            self.origin = None; self.list_all_jobs = false;
            self.list_job_sessions.clear(); self.list_shell_dirs.clear(); self.events.clear();
        }
    }

    #[derive(Default)]
    pub(super) struct State {
        schedule_poll: Option<Waker>, wake_gate: Arc<WakeGate>, pending_open: Option<PendingOpen>,
        stale_modal: Option<StaleModal>, pending_sync: PendingSync, explicit_request: bool,
        failure_toast_shown: bool, queued_bg_load: Cell<bool>,
    }

    impl State {
        fn active_modal(&self) -> Option<&ModalOrigin> {
            self.pending_open.as_ref().map(|p| &*p.ctx).or_else(|| self.stale_modal.as_ref().map(|m| &*m.ctx))
        }
        fn has_active_modal(&self) -> bool { self.pending_open.is_some() || self.stale_modal.is_some() }
        fn take_modal(&mut self) -> Option<Box<ModalOrigin>> {
            self.pending_open.take().map(|p| p.ctx).or_else(|| self.stale_modal.take().map(|m| m.ctx))
        }
    }

    #[derive(Clone, Copy)]
    enum Outcome {
        Pending { dropped: bool, loading: bool },
        Failed { stale: bool, dropped: bool, show_toast: bool },
        Ready { became_ready: bool, dropped_stale: bool },
    }

    // Keep `SubagentsModule` and `PendingSync` outside `Outcome` to avoid `large_enum_variant`.
    struct PollStep {
        changed: bool, outcome: Outcome, module: Option<SubagentsModule>,
        pending_open: Option<PendingOpen>, pending_sync: Option<PendingSync>,
    }

    pub(in super::super) fn ready_tracked(s: &App) -> Option<SubagentsModule> {
        let st = s.kernel.slots.get(&SUBAGENTS_SPLIT);
        (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
    }

    pub(super) fn is_open(s: &App) -> bool {
        let st = s.kernel.slots.get(&SUBAGENTS_SPLIT);
        if st.phase == LoadPhase::Initialized { s.kernel.slots.get(&super::super::SHELLS).activity.is_open() }
        else { st.lazy.active_modal().is_some_and(|ctx| ctx.origin_valid(s, true)) }
    }

    pub(super) fn setup_waker(s: &mut App) {
        let queued = Arc::new(AtomicBool::new(false));
        let deliver = Mutex::new(s.deliverer());
        let schedule: Waker = Arc::new(move || {
            if queued.swap(true, Ordering::AcqRel) { return; }
            let clear = Arc::clone(&queued);
            let job: Apply = Box::new(move |app: &mut App, tx: &mut Tx| { clear.store(false, Ordering::Release); let _polled = poll(app, tx); });
            match deliver.lock() { Ok(send) => send(job), Err(poisoned) => (poisoned.into_inner())(job) }
        });
        let st = s.kernel.slots.get_or_default_mut_untracked(&SUBAGENTS_SPLIT);
        st.lazy.schedule_poll = Some(Arc::clone(&schedule));
        st.slot.set_waker(schedule);
    }

    fn schedule_poll_now(s: &App) {
        if let Some(schedule) = s.kernel.slots.try_untracked(&SUBAGENTS_SPLIT).and_then(|st| st.lazy.schedule_poll.clone()) {
            schedule();
        } else {
            s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll(app, tx); }));
        }
    }

    fn sync_wake_timer(s: &App, now: f64) {
        let Some(st) = s.kernel.slots.try_untracked(&SUBAGENTS_SPLIT) else { return };
        let Some(due) = st.slot.next_wake_at().filter(|d| d.is_finite()) else { st.lazy.wake_gate.disarm(); return };
        let (Some(window), Some(schedule)) = (web_sys::window(), st.lazy.schedule_poll.clone()) else { return };
        let Some(id) = st.lazy.wake_gate.arm(due.to_bits()) else { return };
        let gate = Arc::clone(&st.lazy.wake_gate);
        let delay_ms = ((due - now).max(0.0) * 1000.0).ceil().clamp(1.0, 300_000.0);
        let mut scheduled = false;
        let promise = js_sys::Promise::new(&mut |resolve, _| {
            if let Ok(val) = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("setTimeout"))
                && let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(val)
                && func.call2(&window, &resolve, &wasm_bindgen::JsValue::from_f64(delay_ms)).is_ok()
            {
                scheduled = true;
                return;
            }
            drop(resolve.call0(&wasm_bindgen::JsValue::UNDEFINED));
        });
        if !scheduled { return; }
        wasm_bindgen_futures::spawn_local(async move {
            drop(wasm_bindgen_futures::JsFuture::from(promise).await);
            if gate.take_fired(id) { schedule(); }
        });
    }

    pub(in super::super) fn request_load(s: &mut App, allow_retry: bool, explicit: bool, mut tx: Option<&mut Tx>) {
        let (changed, settled, need_later) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&SUBAGENTS_SPLIT);
            let slot_stale = slot_failed_stale(&st.slot) == Some(true);
            let is_stale = matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_stale;
            if !is_stale { st.lazy.explicit_request |= explicit; }
            let mut changed = false;
            match st.phase {
                LoadPhase::Idle => { st.phase = LoadPhase::Requested { retry: false }; changed = true; }
                LoadPhase::Failed { stale: false } if allow_retry && !slot_stale => {
                    st.lazy.failure_toast_shown = false; st.lazy.wake_gate.disarm();
                    st.phase = LoadPhase::Requested { retry: true }; changed = true;
                }
                _ => {}
            }
            let mut need_later = false;
            if let LoadPhase::Requested { retry } = st.phase {
                match tx.as_deref_mut() {
                    Some(tx) if st.slot.is_idle() => changed |= st.slot.load(tx),
                    Some(tx) if retry && slot_failed_stale(&st.slot) == Some(false) => {
                        st.phase = LoadPhase::Requested { retry: false }; changed |= st.slot.retry(tx);
                    }
                    Some(_) => {}
                    None => need_later = true,
                }
            }
            (changed, st.slot.value().is_some() || st.slot.is_failed(), need_later)
        };
        if changed { s.kernel.slots.touch(&SUBAGENTS_SPLIT); }
        if need_later { schedule_poll_now(s); }
        else if let Some(tx) = tx {
            if settled { let _polled = poll(s, tx); } else { sync_wake_timer(s, tx.clock()); if changed { wake_app(s); } }
        }
    }

    fn maybe_schedule_background_load(s: &App) {
        let Some(st) = s.kernel.slots.try_untracked(&SUBAGENTS_SPLIT) else { return };
        if st.phase == LoadPhase::Idle && st.slot.is_idle() && !st.lazy.queued_bg_load.replace(true) {
            s.later(Box::new(|app: &mut App, tx: &mut Tx| {
                if let Some(slot) = app.kernel.slots.try_untracked(&SUBAGENTS_SPLIT) { slot.lazy.queued_bg_load.set(false); }
                if ready_module(app).is_none() { request_load(app, false, false, Some(tx)); }
            }));
        }
    }

    fn push_unique_capped(list: &mut Vec<String>, item: &str) {
        if list.iter().any(|x| x == item) { return; }
        if list.len() >= MAX_PENDING_ACTIONS { list.remove(0); }
        list.push(item.to_owned());
    }

    pub(in super::super) fn sync(s: &mut App, op: SyncOp<'_>) {
        match op {
            SyncOp::ForgetShells => {
                if let Some(st) = s.kernel.slots.try_get_mut_untracked(&SUBAGENTS_SPLIT) {
                    st.lazy.pending_sync.list_shell_dirs.clear();
                    st.lazy.pending_sync.events.retain(|e| !matches!(e, BufferedEvent::Shell { .. }));
                }
                return;
            }
            SyncOp::ResetJobs => {
                if let Some(st) = s.kernel.slots.try_get_mut_untracked(&SUBAGENTS_SPLIT) {
                    st.lazy.pending_sync.list_all_jobs = false;
                    st.lazy.pending_sync.list_job_sessions.clear();
                    st.lazy.pending_sync.events.retain(|e| !matches!(e, BufferedEvent::Job { .. }));
                }
                return;
            }
            SyncOp::ListAllJobs if !s.live() => return,
            SyncOp::ListJob(id) | SyncOp::ListShell(id) if id.is_empty() || !s.live() => return,
            SyncOp::ShellEvent(ty, _) if !matches!(ty, "shell.created" | "shell.exited" | "shell.deleted") => return,
            SyncOp::JobEvent(ty, _) if !is_job_event(ty) => return,
            _ => {}
        }
        let state = s.kernel.slots.try_untracked(&SUBAGENTS_SPLIT).map(|st| {
            let stale = matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true);
            (stale, !stale && st.lazy.pending_sync.origin.as_ref().is_some_and(|o| o.matches_server(s)))
        });
        if state.is_some_and(|(stale, _)| stale) { return; }
        let fresh_origin = state.is_none_or(|(_, ok)| !ok).then(|| ActionOrigin::capture(s));
        let fallback_dir = matches!(op, SyncOp::ShellEvent(..)).then(|| match Tracked::untracked(&s.route) {
            Route::Session { id, .. } => s.session_untracked(id).map(|i| i.directory.as_str().to_owned()).filter(|d| !d.is_empty()),
            _ => None,
        }).flatten();
        let should_load = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&SUBAGENTS_SPLIT);
            let ps = &mut st.lazy.pending_sync;
            if let Some(origin) = fresh_origin { ps.clear(); ps.origin = Some(origin); }
            let evicted = match op {
                SyncOp::ListAllJobs => { ps.list_all_jobs = true; ps.list_job_sessions.clear(); None }
                SyncOp::ListJob(id) if !ps.list_all_jobs && !ps.list_job_sessions.iter().any(|x| x == id) => {
                    if ps.list_job_sessions.len() >= MAX_PENDING_ACTIONS { ps.list_job_sessions.clear(); ps.list_all_jobs = true; }
                    else { ps.list_job_sessions.push(id.to_owned()); }
                    None
                }
                SyncOp::ListShell(dir) => { push_unique_capped(&mut ps.list_shell_dirs, dir); None }
                SyncOp::ShellEvent(ty, data) => push_bounded(&mut ps.events, BufferedEvent::Shell { ty: ty.to_owned(), data: data.clone() }),
                SyncOp::JobEvent(ty, data) => push_bounded(&mut ps.events, BufferedEvent::Job { ty: ty.to_owned(), data: data.clone() }),
                SyncOp::ListJob(_) | SyncOp::ForgetShells | SyncOp::ResetJobs => None,
            };
            match evicted {
                Some(BufferedEvent::Job { .. }) => ps.list_all_jobs = true,
                Some(BufferedEvent::Shell { .. }) => if let Some(dir) = fallback_dir { push_unique_capped(&mut ps.list_shell_dirs, &dir); },
                None => {}
            }
            st.phase == LoadPhase::Idle && st.slot.is_idle()
        };
        if should_load { request_load(s, false, false, None); }
    }

    pub(in super::super) fn forget_server(s: &mut App, key: &ServerKey) {
        let closed_modal = {
            let Some(st) = s.kernel.slots.try_get_mut_untracked(&SUBAGENTS_SPLIT) else { return };
            if st.lazy.pending_sync.origin.as_ref().is_some_and(|o| o.belongs_to_server(key)) { st.lazy.pending_sync.clear(); }
            if st.lazy.active_modal().is_some_and(|c| c.origin.belongs_to_server(key)) {
                st.lazy.explicit_request = false;
                st.lazy.take_modal().is_some()
            } else { false }
        };
        if closed_modal { s.kernel.slots.touch(&SUBAGENTS_SPLIT); crate::pill_menu::close(s, PillMenu::Activity); }
    }

    pub(in super::super) fn fallback_counts(s: &App, id: &str) -> (usize, usize, usize) {
        if Tracked::untracked(&s.settings).background_activity == crate::settings::BackgroundActivity::Off { return (0, 0, 0); }
        let running = Tracked::untracked(&s.running);
        if running.is_empty() { return (0, 0, 0); }
        let subs = Tracked::untracked(&s.sessions).iter()
            .filter(|info| info.parent.as_deref() == Some(id) && running.iter().any(|r| s.descends(r, info.id.as_str())))
            .count();
        if subs > 0 { maybe_schedule_background_load(s); }
        (subs, 0, 0)
    }

    pub(in super::super) fn fallback_capsule(s: &App, p: &Pal, id: &str) -> Option<El> {
        let (subs, scr, sh) = fallback_counts(s, id);
        if subs + scr + sh == 0 { return None; }
        let summary = activity::summary(subs, scr, MediaCount::default(), sh);
        let glyph = if session_view::TimelineHost::software_decorative_reduced(s) { activity_ring_static(p, 16.0) } else { activity_ring_sized(p, 16.0) };
        let open = s.kernel.slots.try_untracked(&SUBAGENTS_SPLIT).is_some_and(|st| st.lazy.has_active_modal());
        Some(
            super::super::chip(s, p, &format!("activity-chip-{id}"), summary.label.clone(), open)
                .pl(8.0).gap(6.0).child(glyph).child(text(summary.label).font(UI).color(p.text))
                .on_press(|app: &mut App, tx: &mut Tx| toggle_activity(app, tx)),
        )
    }

    pub(in super::super) fn status_line_unloaded(s: &App, id: &str) -> Option<El> {
        if s.session_untracked(id).is_some_and(|i| i.parent.is_some()) { maybe_schedule_background_load(s); }
        None
    }

    fn toggle_activity(s: &mut App, tx: &mut Tx) {
        if let Some(m) = ready_module(s) { (m.toggle_activity)(s, tx); return; }
        let open = s.kernel.slots.try_untracked(&SUBAGENTS_SPLIT).is_some_and(|st| st.lazy.has_active_modal());
        tx.instant();
        if open { cancel_pending(s, true, Some(tx)); } else { request_open(s, Some(tx)); }
    }

    pub(in super::super) fn request_open(s: &mut App, tx: Option<&mut Tx>) {
        if !matches!(Tracked::untracked(&s.route), Route::Session { .. }) { return; }
        let return_focus = tx.as_deref().and_then(|t| t.focused()).map(str::to_owned)
            .filter(|k| !matches!(k.as_str(), "subagents-split-retry" | "subagents-split-reload" | "subagents-split-close"));
        let composer_focused = Tracked::untracked(&s.composer).focused;
        // Flush any same-tick route move before capturing `ActionOrigin::nav_index`.
        s.sync_history();
        let origin = ActionOrigin::capture(s);
        let (route, nav_index) = (Tracked::untracked(&s.route).clone(), Tracked::untracked(&s.nav).index());
        let settings_open = s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open());
        let prev_valid = s.kernel.slots.try_untracked(&SUBAGENTS_SPLIT)
            .and_then(|st| st.lazy.active_modal()).is_some_and(|c| c.origin_valid(s, false));
        let (is_stale, was_open) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&SUBAGENTS_SPLIT);
            let is_stale = matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true);
            let prev = st.lazy.take_modal();
            let was_open = prev_valid && prev.is_some();
            let prev_ctx = prev.filter(|_| prev_valid).map(|c| *c);
            let restore_composer = composer_focused || prev_ctx.as_ref().is_some_and(|c| c.restore_composer);
            let restore_focus = prev_ctx.and_then(|c| c.restore_focus).or(return_focus);
            let ctx = Box::new(ModalOrigin { origin, route, nav_index, settings_open, restore_composer, restore_focus });
            if is_stale {
                st.phase = LoadPhase::Failed { stale: true }; st.lazy.explicit_request = false;
                st.lazy.wake_gate.disarm(); st.lazy.stale_modal = Some(StaleModal { ctx });
            } else {
                st.lazy.pending_open = Some(PendingOpen { ctx });
            }
            (is_stale, was_open)
        };
        s.kernel.slots.touch(&SUBAGENTS_SPLIT);
        crate::pill_menu::set(s, PillMenu::Activity, true);
        if is_stale {
            if !was_open { toast_load_failure(s, SURFACE_NAME, true); }
            return;
        }
        request_load(s, true, true, tx);
    }

    fn retry_load(s: &mut App, tx: &mut Tx) {
        let valid = s.kernel.slots.try_untracked(&SUBAGENTS_SPLIT)
            .and_then(|st| st.lazy.pending_open.as_ref()).is_some_and(|p| p.ctx.origin_valid(s, false));
        if valid { request_load(s, true, true, Some(tx)); } else { cancel_pending(s, false, Some(tx)); }
    }

    pub(in super::super) fn cancel_pending(s: &mut App, restore: bool, tx: Option<&mut Tx>) {
        let removed = {
            let Some(st) = s.kernel.slots.try_get_mut_untracked(&SUBAGENTS_SPLIT) else { return };
            let Some(ctx) = st.lazy.take_modal() else { return };
            st.lazy.explicit_request = false;
            if st.phase.is_requested() && !st.slot.is_loading() && st.lazy.pending_sync.is_empty() {
                st.phase = slot_failed_stale(&st.slot).map_or(LoadPhase::Idle, |stale| LoadPhase::Failed { stale });
            }
            ctx
        };
        s.kernel.slots.touch(&SUBAGENTS_SPLIT);
        crate::pill_menu::close(s, PillMenu::Activity);
        let ctx = *removed;
        if !restore || !ctx.origin_valid(s, false) { return; }
        if ctx.restore_composer && s.has_composer() && !crate::location_missing::replaces_composer(s) && s.fixture_run.stage.is_none() {
            s.composer.focused = true;
        } else if let Some(key) = ctx.restore_focus && let Some(tx) = tx {
            tx.return_focus(key, tx.focus_visible());
        }
    }

    fn replay_sync(s: &mut App, m: SubagentsModule, sync: PendingSync) -> bool {
        if sync.origin.as_ref().is_none_or(|o| !o.matches_server(s)) { return false; }
        let mut replayed = false;
        if sync.list_all_jobs { (m.jobs_list_all)(s); replayed = true; }
        for sid in &sync.list_job_sessions { (m.jobs_list)(s, sid); replayed = true; }
        for dir in &sync.list_shell_dirs { (m.shells_list)(s, dir); replayed = true; }
        for ev in sync.events {
            match ev {
                BufferedEvent::Shell { ty, data } => replayed |= (m.shells_event)(s, &ty, &data),
                BufferedEvent::Job { ty, data } => replayed |= (m.jobs_event)(s, &ty, &data),
            }
        }
        replayed
    }

    pub(in super::super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
        let (needs_step, drop_modal, drop_sync) = match s.kernel.slots.try_untracked(&SUBAGENTS_SPLIT) {
            Some(st) => (
                st.slot.is_loading() || st.phase.is_requested(),
                st.lazy.active_modal().is_some_and(|c| !c.origin_valid(s, false)),
                st.lazy.pending_sync.origin.as_ref().is_some_and(|o| !o.matches_server(s)),
            ),
            None => (false, false, false),
        };
        if !needs_step {
            let mut closed_modal = false;
            if (drop_modal || drop_sync) && let Some(st) = s.kernel.slots.try_get_mut_untracked(&SUBAGENTS_SPLIT) {
                if drop_modal { st.lazy.explicit_request = false; closed_modal = st.lazy.take_modal().is_some(); }
                if drop_sync { st.lazy.pending_sync.clear(); }
            }
            if closed_modal { s.kernel.slots.touch(&SUBAGENTS_SPLIT); crate::pill_menu::close(s, PillMenu::Activity); return true; }
            return false;
        }
        let step = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&SUBAGENTS_SPLIT);
            let mut changed = false;
            if let LoadPhase::Requested { retry } = st.phase {
                if st.slot.is_idle() { changed |= st.slot.load(tx); }
                else if retry && slot_failed_stale(&st.slot) == Some(false) {
                    st.phase = LoadPhase::Requested { retry: false }; changed |= st.slot.retry(tx);
                }
            }
            changed |= st.slot.poll(tx);
            if let Some(module) = st.slot.value().copied() {
                let became_ready = st.phase != LoadPhase::Initialized;
                if became_ready {
                    st.phase = LoadPhase::Initialized; st.lazy.explicit_request = false;
                    st.lazy.failure_toast_shown = false; st.lazy.queued_bg_load.set(false); st.lazy.wake_gate.disarm();
                }
                let pending_open = st.lazy.pending_open.take();
                let dropped_stale = st.lazy.stale_modal.take().is_some();
                let sync = std::mem::take(&mut st.lazy.pending_sync);
                PollStep {
                    changed: changed || became_ready || pending_open.is_some() || dropped_stale,
                    outcome: Outcome::Ready { became_ready, dropped_stale }, module: Some(module),
                    pending_open, pending_sync: (!sync.is_empty()).then_some(sync),
                }
            } else if let Some(stale) = slot_failed_stale(&st.slot) {
                st.lazy.wake_gate.disarm(); st.lazy.queued_bg_load.set(false);
                if stale || drop_sync { st.lazy.pending_sync.clear(); }
                let (dropped, moved_stale) = if drop_modal {
                    st.lazy.explicit_request = false; (st.lazy.take_modal().is_some(), false)
                } else if stale && let Some(p) = st.lazy.pending_open.take() {
                    st.lazy.stale_modal = Some(StaleModal { ctx: p.ctx }); (false, true)
                } else { (false, false) };
                let same_failure = st.phase == LoadPhase::Failed { stale };
                let transitioned = !same_failure;
                let show_toast = transitioned && st.lazy.has_active_modal() && !drop_modal
                    && st.lazy.explicit_request && !st.lazy.failure_toast_shown;
                if transitioned {
                    st.phase = LoadPhase::Failed { stale }; st.lazy.failure_toast_shown |= show_toast; st.lazy.explicit_request = false;
                }
                PollStep { changed: changed || dropped || moved_stale || transitioned, outcome: Outcome::Failed { stale, dropped, show_toast }, module: None, pending_open: None, pending_sync: None }
            } else {
                if drop_sync { st.lazy.pending_sync.clear(); }
                let dropped = if drop_modal { st.lazy.explicit_request = false; st.lazy.take_modal().is_some() } else { false };
                PollStep { changed: changed || dropped, outcome: Outcome::Pending { dropped, loading: st.slot.is_loading() }, module: None, pending_open: None, pending_sync: None }
            }
        };
        if step.changed { s.kernel.slots.touch(&SUBAGENTS_SPLIT); }
        match step.outcome {
            Outcome::Pending { dropped, loading } => {
                if dropped { crate::pill_menu::close(s, PillMenu::Activity); }
                if loading { sync_wake_timer(s, tx.clock()); }
                step.changed
            }
            Outcome::Failed { stale, dropped, show_toast } => {
                if dropped { crate::pill_menu::close(s, PillMenu::Activity); }
                if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
                step.changed
            }
            Outcome::Ready { became_ready, dropped_stale } => {
                let Some(module) = step.module else { return step.changed };
                if became_ready {
                    if let Some(cell) = s.kernel.slots.try_untracked(&super::super::POLL_STAMP) { cell.0.set(None); }
                    if s.kernel.slots.contains(&super::super::SHELLS) { s.kernel.slots.touch(&super::super::SHELLS); }
                }
                if dropped_stale { crate::pill_menu::close(s, PillMenu::Activity); }
                let mut replayed = false;
                if let Some(sync) = step.pending_sync { replayed |= replay_sync(s, module, sync); }
                if became_ready {
                    let child_ids: Vec<String> = Tracked::untracked(&s.transcripts).keys()
                        .filter(|id| s.session_untracked(id.as_str()).is_some_and(|i| i.parent.is_some())).cloned().collect();
                    for sid in &child_ids { replayed |= (module.marks_note_transcript)(s, sid); }
                }
                if let Some(open) = step.pending_open {
                    if open.ctx.origin_valid(s, false) {
                        (module.shells_set_open)(s, true);
                        if s.kernel.slots.try_untracked(&super::super::SHELLS).is_none_or(|sh| !sh.activity.is_open()) {
                            crate::pill_menu::close(s, PillMenu::Activity);
                        }
                        replayed = true;
                    } else {
                        crate::pill_menu::close(s, PillMenu::Activity);
                    }
                }
                step.changed || became_ready || replayed
            }
        }
    }

    fn skeleton(p: &Pal) -> El {
        col().key("subagents-split-skeleton").w_full().padding(14.0).gap(10.0)
            .child(skeleton_bar(p, 150.0, 12.0, 0.8)).child(skeleton_bar(p, 210.0, 10.0, 0.5)).child(skeleton_bar(p, 170.0, 10.0, 0.4))
    }

    fn failed(p: &Pal, err: &LazyError<SplitError>) -> El {
        let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
        let title = if stale { "A new version is available" } else { "Couldn't load background activity" };
        let detail = if stale { "Reload the page to open background activity with the latest build." }
            else if matches!(err, LazyError::TimedOut) { "Loading timed out. Check your connection and try again." }
            else { "Check your connection and try again." };
        let k = &kit(p);
        let primary = if stale {
            widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
                .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); if !reload_browser_page() { toast_load_failure(s, SURFACE_NAME, true); } })
                .build(k).key("subagents-split-reload")
        } else {
            widgets::button(t!("common.retry"), ButtonVariant::Contrast)
                .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); retry_load(s, tx); })
                .build(k).key("subagents-split-retry")
        };
        let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); dismiss(s, true, tx); })
            .build(k).key("subagents-split-close");
        col().key("subagents-split-failed").w_full().padding(14.0).gap(10.0)
            .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
            .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
            .child(row().gap(8.0).pt(2.0).child(primary).child(close))
    }

    pub(super) fn render_pending_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
        let split = s.kernel.slots.get(&SUBAGENTS_SPLIT);
        let Some(ctx) = split.lazy.active_modal() else { return Vec::new() };
        if !ctx.origin_valid(s, true) { schedule_poll_now(s); return Vec::new(); }
        let Route::Session { id, server } = &*s.route else { schedule_poll_now(s); return Vec::new() };
        if !crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s)) {
            schedule_poll_now(s);
            return Vec::new();
        }
        if split.slot.value().is_some() { schedule_poll_now(s); }
        let p = &crate::palette::pal(s.dark(cx));
        let title = t!("session.activity.section.subagents");
        let body = LazyView::new(&split.slot).region("subagents-split-region", title).region_role("group")
            .placeholder(|| skeleton(p)).failed(|err| failed(p, err)).ready(|_| skeleton(p)).finish().w_full();
        let surface = popover::surface::<App>(p, MENU, "subagents-split-surface", title).w(280.0).child(body);
        let anchor = format!("activity-chip-{id}");
        vec![dismiss_scrim(), popover::place(&s.diag.knobs, surface, &anchor, Side::Top, Align::Start, 8.0)]
    }
}
