//! Lazy Wasm split boundary (`#[rune::split("switcher")]`) for `opencode-feature-switcher`
//! (Search / Command Palette, session search index driver, and Project / Worktree switcher).
//!
//! `SessionSearch` (invalidation/version), `encode`, `parse_session_id`, `snippet_line_parts`,
//! overlay/command IDs, and mode/pick types stay in `main.wasm`. `SWITCHER` and `PROJECT_SWITCHER`
//! stay registered at startup (like `CONNECT` / `SETTINGS_*`) for existing direct `StateSlots::get`
//! readers; `PALETTE_COMMANDS_CACHE` and `REMOTE_SEEDS_CACHE` insert lazily on chunk init, and no
//! `dyn SwitcherHost` / `dyn ProjectSwitcherHost` vtable is referenced from `main.wasm`. Native and
//! unsplit `-Dev` web builds return the eager `Copy` vtable synchronously in zero frames.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `link_section` / `extern "C"` glue under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

use opencode_feature_switcher::{Scope, SwitcherMode, project};
use opencode_kernel::Slot;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, KeyEvent, Tx, Waker};
use session_view::palette::Pal;

use super::project_switcher::PROJECT_SWITCHER;
use super::switcher::SWITCHER;
use crate::App;
use crate::surfaces::split::LoadPhase;

/// Per-window split slot and pending open state for the `switcher` Wasm chunk (`0` new `App` fields).
pub(crate) static SWITCHER_SPLIT: Slot<SwitcherSplit> = Slot::new_untracked_mut();

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target { Switcher, Project }

pub(crate) enum ProjectAction<'a> {
    Toggle, Worktrees(&'a str), WorktreeDialog { project: &'a str, omit: String }, DrillWorktrees(&'a str), GitLocation(bool),
}

type FindSessionsFn = fn(&App, Scope, &str, usize) -> Vec<(i32, i64, Box<str>)>;

/// `Copy` vtable of plain function pointers returned across `#[rune::split("switcher")]`.
#[derive(Clone, Copy)]
pub(crate) struct SwitcherModule {
    init_state: fn(&mut App),
    open_now: fn(&mut App, Target),
    open_mode: fn(&mut App, SwitcherMode, &mut Tx),
    close: fn(&mut App, bool, Target),
    close_with_tx: fn(&mut App, bool, &mut Tx, Target),
    key: fn(&mut App, &KeyEvent, &mut Tx, Target) -> bool,
    render: fn(&App, &Pal, &Cx<App>, Target) -> [El; 2],
    project_action: fn(&mut App, ProjectAction<'_>, &mut Tx),
    restore_replied: fn(&mut App, String, bool, &str, &mut Tx),
    poll: fn(&mut App, &mut Tx, bool) -> bool,
    poll_project: fn(&mut App) -> bool,
    poll_session_search: fn(&mut App, f64, &mut Tx) -> bool,
    rest_session_search: fn(&mut App),
    find_sessions: FindSessionsFn,
    session_search_building: fn(&App) -> bool,
    #[cfg(target_arch = "wasm32")]
    blur: fn(&mut App, Target) -> bool,
}

/// Per-window loader slot, deferred open request, and wake state stored in [`SWITCHER_SPLIT`].
pub(crate) struct SwitcherSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    slot: SplitSlot<SwitcherModule>,
    waker: Option<Waker>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy: lazy::State,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    phase: LoadPhase,
}

impl Default for SwitcherSplit {
    fn default() -> Self {
        Self {
            slot: slot(load_switcher_module), waker: None, phase: LoadPhase::Idle,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))] lazy: lazy::State::default(),
        }
    }
}

#[rune::split("switcher")]
pub(crate) async fn load_switcher_module() -> SwitcherModule { build_module() }

fn open_mode_impl(s: &mut App, mode: SwitcherMode, tx: &mut Tx) {
    match mode {
        SwitcherMode::All => opencode_feature_switcher::open_file_search(s, tx),
        SwitcherMode::Sessions => opencode_feature_switcher::open_session_search(s, tx),
        SwitcherMode::Commands => opencode_feature_switcher::open_command_search(s, tx),
        SwitcherMode::QuickOpen => opencode_feature_switcher::open_quick_open(s, tx),
        SwitcherMode::Archived => opencode_feature_switcher::open_archived_search(s, tx),
    }
}

fn project_action_impl(s: &mut App, action: ProjectAction<'_>, tx: &mut Tx) {
    match action {
        ProjectAction::Toggle => project::toggle(s, tx),
        ProjectAction::Worktrees(id) => project::open_worktrees(s, id, tx),
        ProjectAction::WorktreeDialog { project: id, omit } => project::open_worktree_dialog(s, id, omit, tx),
        ProjectAction::DrillWorktrees(id) => project::drill_worktrees(s, id, tx),
        ProjectAction::GitLocation(base) => project::open_git_location(s, base, tx),
    }
}

fn build_module() -> SwitcherModule {
    SwitcherModule {
        init_state: init_state_impl,
        open_now: |s, t| match t { Target::Switcher => opencode_feature_switcher::open(s), Target::Project => project::open(s) },
        open_mode: open_mode_impl,
        close: |s, r, t| match t { Target::Switcher => opencode_feature_switcher::close(s, r), Target::Project => project::close(s, r) },
        close_with_tx: |s, r, tx, t| match t { Target::Switcher => opencode_feature_switcher::close_with_tx(s, r, tx), Target::Project => project::close_with_tx(s, r, tx) },
        key: |s, ev, tx, t| match t { Target::Switcher => opencode_feature_switcher::key(s, ev, tx), Target::Project => project::key(s, ev, tx) },
        render: |s, p, cx, t| match t { Target::Switcher => opencode_feature_switcher::view(s, p, cx), Target::Project => project::view(s, p, cx) },
        project_action: project_action_impl,
        restore_replied: |s, id, ok, why, tx| opencode_feature_switcher::restore_replied(s, id, ok, why, tx),
        poll: |s, tx, local| opencode_feature_switcher::poll(s, tx, local),
        poll_project: |s| project::poll(s),
        poll_session_search: |s, now, tx| opencode_feature_switcher::poll_session_search(s, now, tx),
        rest_session_search: |s| opencode_feature_switcher::rest_session_search(s),
        find_sessions: |s, scope, q, limit| opencode_feature_switcher::find_sessions(s, scope, q, limit),
        session_search_building: |s| opencode_feature_switcher::session_search_building(s),
        #[cfg(target_arch = "wasm32")]
        blur: blur_impl,
    }
}

fn init_state_impl(s: &mut App) {
    super::switcher::init_caches(s);
    if let Some(waker) = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).and_then(|st| st.waker.clone()) {
        s.kernel.slots.get_mut(&SWITCHER).set_waker(waker);
    }
}

#[cfg(target_arch = "wasm32")]
fn blur_impl(s: &mut App, target: Target) -> bool {
    match target {
        Target::Switcher if s.kernel.slots.try_untracked(&SWITCHER).is_some_and(|sw| sw.search.focused) => {
            s.kernel.slots.try_get_mut(&SWITCHER).is_some_and(|sw| { sw.search.focused = false; true })
        }
        Target::Project if s.kernel.slots.try_untracked(&PROJECT_SWITCHER).is_some_and(|ps| ps.search.focused) => {
            s.kernel.slots.try_get_mut(&PROJECT_SWITCHER).is_some_and(|ps| { ps.search.focused = false; true })
        }
        Target::Switcher | Target::Project => false,
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
fn eager_module() -> SwitcherModule { static MOD: OnceLock<SwitcherModule> = OnceLock::new(); *MOD.get_or_init(build_module) }

/// Wires the window waker (and, on split `wasm32`, a `jobs.poll`-backed poll wake so chunk
/// completion and deadlines run even when `switcher.poll` is gated by `SKIP_SWITCHER_IDLE`).
pub(crate) fn setup_waker(s: &mut App, w: Waker) {
    rune::split::set_stale_build_waker(w.clone());
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy::setup_waker(s, w);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
        st.waker = Some(w.clone());
        st.slot.set_waker(w);
        (eager_module().init_state)(s);
        s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).phase = LoadPhase::Initialized;
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn ready_module(s: &App) -> Option<SwitcherModule> {
    let st = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn ready_module(_s: &App) -> Option<SwitcherModule> { Some(eager_module()) }

fn direct_open(s: &App, target: Target) -> bool {
    match target { Target::Switcher => s.kernel.slots.get(&SWITCHER).is_open(), Target::Project => s.kernel.slots.get(&PROJECT_SWITCHER).is_open() }
}

pub(crate) fn is_open(s: &App, target: Target) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { direct_open(s, target) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let split = s.kernel.slots.get(&SWITCHER_SPLIT);
        if split.phase == LoadPhase::Initialized { direct_open(s, target) } else { split.lazy.pending_target() == Some(target) }
    }
}

pub(crate) fn render(s: &App, cx: &mut Cx<App>, target: Target) -> Vec<El> {
    if let Some(m) = ready_module(s) {
        return if direct_open(s, target) { (m.render)(s, &crate::palette::pal(s.dark(cx)), cx, target).into() } else { Vec::new() };
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { lazy::render_pending_modal(s, cx, target) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { Vec::new() }
}

pub(crate) fn dismiss(s: &mut App, tx: &mut Tx, target: Target) {
    tx.instant();
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().close_with_tx)(s, true, tx, target);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.close_with_tx)(s, true, tx, target); } else { lazy::cancel_pending(s, target, true, Some(tx)); }
}

pub(crate) fn open_now(s: &mut App, target: Target) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().open_now)(s, target);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.open_now)(s, target); } else { lazy::request_open(s, lazy::PendingKind::OpenNow(target), None); }
}

pub(crate) fn open_mode(s: &mut App, mode: SwitcherMode, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().open_mode)(s, mode, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.open_mode)(s, mode, tx); } else { tx.instant(); lazy::request_open(s, lazy::PendingKind::Switcher(mode), Some(tx)); }
}

pub(crate) fn close(s: &mut App, restore: bool, target: Target) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().close)(s, restore, target);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.close)(s, restore, target); } else { lazy::cancel_pending(s, target, restore, None); }
}

pub(crate) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx, target: Target) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().key)(s, ev, tx, target) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.key)(s, ev, tx, target) } else { lazy::key(s, ev, tx, target) }
}

pub(crate) fn project_action(s: &mut App, action: ProjectAction<'_>, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().project_action)(s, action, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.project_action)(s, action, tx); } else { lazy::project_action(s, action, tx); }
}

pub(crate) fn switcher_restore_replied(s: &mut App, id: String, ok: bool, why: &str, tx: &mut Tx) { if let Some(m) = ready_module(s) { (m.restore_replied)(s, id, ok, why, tx); } }

pub(crate) fn poll_switcher(s: &mut App, tx: &mut Tx, local_answers: bool) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().poll)(s, tx, local_answers) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let mut changed = lazy::poll(s, tx) | local_answers;
        if let Some(m) = ready_module(s) { changed |= (m.poll)(s, tx, local_answers); }
        changed
    }
}

pub(crate) fn poll_session_search(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().poll_session_search)(s, now, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let mut changed = lazy::poll(s, tx);
        if let Some(m) = ready_module(s) { changed |= (m.poll_session_search)(s, now, tx); }
        else if super::switcher::is_search_open(s) || s.session_search.has_pending_work() { lazy::ensure_loaded(s, tx); }
        changed
    }
}

pub(crate) fn rest_session_search(s: &mut App) { if let Some(m) = ready_module(s) { (m.rest_session_search)(s); } }

pub(crate) fn find_sessions(s: &App, scope: Scope, q: &str, limit: usize) -> Vec<(i32, i64, Box<str>)> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().find_sessions)(s, scope, q, limit) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.find_sessions)(s, scope, q, limit) } else { lazy::maybe_schedule_home_query(s, q); Vec::new() }
}

pub(crate) fn session_search_building(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().session_search_building)(s) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { ready_module(s).map_or_else(|| lazy::home_search_loading(s), |m| (m.session_search_building)(s)) }
}

pub(crate) fn poll_project_switcher(s: &mut App) -> bool { ready_module(s).is_some_and(|m| (m.poll_project)(s)) }
#[cfg(target_arch = "wasm32")]
pub(crate) fn blur(s: &mut App, target: Target) -> bool { ready_module(s).is_some_and(|m| (m.blur)(s, target)) }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod lazy {
    use std::cell::Cell;
    use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}};
    use opencode_feature_switcher::{OVERLAY_ID, PROJECT_OVERLAY_ID, SwitcherMode, SwitcherPhase};
    use opencode_i18n::t;
    use opencode_kernel::{AppEnv, AppOverlays};
    use rune::{Cx, El, Key, KeyEvent, Tracked, Tx, Waker, col, row, text, lazy::{LazyError, LazyView}, split::SplitError};
    use rune_kit::ButtonVariant;
    use session_view::{dialog::DialogSize, palette::Pal};
    use super::{ProjectAction, SWITCHER, SWITCHER_SPLIT, SwitcherModule, Target, dismiss, open_mode, ready_module};
    use crate::{App, Route, jobs::Apply, keymap::Bind, palette::kit, widgets::{self, DialogKind, Fit}};
    use crate::surfaces::split::{ActionOrigin, LoadPhase, reload_browser_page, skeleton_bar, slot_failed_stale, toast_load_failure, wake_app};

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

    #[derive(Default)]
    pub(super) struct State {
        schedule_poll: Option<Waker>, wake_gate: Arc<WakeGate>, pending_open: Option<PendingOpen>,
        stale_modal: Option<StaleModal>, explicit_request: bool, failure_toast_shown: bool,
        last_home_hash: Option<u64>, queued_home_hash: Cell<Option<u64>>,
    }

    impl State {
        fn active_modal(&self) -> Option<(Target, &ModalOrigin)> {
            self.pending_open.as_ref().map(|p| (p.kind.target(), &*p.ctx))
                .or_else(|| self.stale_modal.as_ref().map(|m| (m.target, &*m.ctx)))
        }
        pub(super) fn pending_target(&self) -> Option<Target> { self.active_modal().map(|(t, _)| t) }
        fn take_modal(&mut self) -> Option<(Target, Box<ModalOrigin>)> {
            let pending = self.pending_open.take().map(|p| (p.kind.target(), p.ctx));
            let stale = self.stale_modal.take().map(|m| (m.target, m.ctx));
            pending.or(stale)
        }
    }

    pub(super) enum PendingKind {
        OpenNow(Target), Switcher(SwitcherMode), ToggleProject, Worktrees(String), WorktreeDialog { project: String, omit: String }, GitLocation(bool),
    }

    impl PendingKind {
        const fn target(&self) -> Target {
            match self {
                Self::OpenNow(target) => *target,
                Self::Switcher(_) => Target::Switcher,
                Self::ToggleProject | Self::Worktrees(_) | Self::WorktreeDialog { .. } | Self::GitLocation(_) => Target::Project,
            }
        }

        const fn switcher_mode(&self) -> Option<SwitcherMode> {
            match self { Self::OpenNow(Target::Switcher) => Some(SwitcherMode::All), Self::Switcher(mode) => Some(*mode), _ => None }
        }
    }

    struct ModalOrigin { origin: ActionOrigin, route: Route, nav_index: usize, settings_open: bool, restore_composer: bool, restore_focus: Option<String> }
    struct PendingOpen { kind: PendingKind, ctx: Box<ModalOrigin> }
    struct StaleModal { target: Target, ctx: Box<ModalOrigin> }

    impl ModalOrigin {
        fn origin_valid(&self, s: &App, tracked: bool) -> bool {
            let same_route = if tracked { *s.route == self.route } else { *Tracked::untracked(&s.route) == self.route };
            let nav_index = if tracked { s.nav.index() } else { Tracked::untracked(&s.nav).index() };
            let settings_open = if tracked {
                s.settings_open()
            } else {
                s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open())
            };
            if !self.origin.matches_server(s) || !same_route || nav_index != self.nav_index || settings_open != self.settings_open {
                return false;
            }
            if !tracked { return true; }
            matches!(&*s.source, crate::Source::Live { .. }) == self.origin.server.is_some()
                && self.origin.server.as_ref().is_none_or(|k| crate::servers::runtime::same_peer_key(k, crate::servers::runtime::active(s)))
        }
    }

    const fn overlay_id(target: Target) -> &'static str {
        match target { Target::Switcher => OVERLAY_ID, Target::Project => PROJECT_OVERLAY_ID }
    }

    fn meta(target: Target) -> (&'static str, &'static str, &'static str, &'static str, &'static str) {
        match target {
            Target::Switcher => ("switcher", "switcher-split-dialog", "switcher-split-region", t!("command.session.search"), "Search"),
            Target::Project => ("project-switcher", "project-switcher-split-dialog", "project-switcher-split-region", t!("session.new.project.search"), "Project switcher"),
        }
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

    fn pending_target(s: &App) -> Option<Target> {
        s.kernel.slots.try_untracked(&SWITCHER_SPLIT).and_then(|st| st.lazy.pending_target())
    }

    fn schedule_poll_now(s: &App) {
        if let Some(schedule) = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).and_then(|st| st.lazy.schedule_poll.clone()) {
            schedule();
        } else {
            s.later(Box::new(|app: &mut App, tx: &mut Tx| { poll(app, tx); }));
        }
    }

    fn sync_wake_timer(s: &App, now: f64) {
        let Some(st) = s.kernel.slots.try_untracked(&SWITCHER_SPLIT) else { return };
        let Some(due) = st.slot.next_wake_at().filter(|d| d.is_finite()) else { st.lazy.wake_gate.disarm(); return };
        let (Some(window), Some(schedule)) = (web_sys::window(), st.lazy.schedule_poll.clone()) else { return };
        let Some(id) = st.lazy.wake_gate.arm(due.to_bits()) else { return };
        let gate = Arc::clone(&st.lazy.wake_gate);
        let delay_ms = ((due - now).max(0.0) * 1000.0).ceil().clamp(1.0, 300_000.0);
        let mut scheduled = false;
        let promise = js_sys::Promise::new(&mut |resolve, _| {
            if let Ok(st) = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("setTimeout"))
                && let Ok(f) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(st)
                && f.call2(&window, &resolve, &wasm_bindgen::JsValue::from_f64(delay_ms)).is_ok()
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

    fn request_load(s: &mut App, allow_retry: bool, explicit: bool, mut tx: Option<&mut Tx>) {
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
            if settled { poll(s, tx); } else { sync_wake_timer(s, tx.clock()); if changed { wake_app(s); } }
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

    pub(super) fn request_open(s: &mut App, kind: PendingKind, tx: Option<&mut Tx>) {
        let target = kind.target();
        let return_focus = tx.as_deref().and_then(|t| t.focused()).map(str::to_owned)
            .filter(|k| !matches!(k.as_str(), "switcher-input" | "project-switcher-input" | "switcher-split-retry" | "switcher-split-reload" | "switcher-split-close"));
        let (composer_focused, search_focused) = (Tracked::untracked(&s.composer).focused, Tracked::untracked(&s.search).focused);
        let picker_open = target == Target::Project && s.composer_ext.pickers.open().is_some();
        s.sync_history();
        let (origin, route, nav_index) = (ActionOrigin::capture(s), Tracked::untracked(&s.route).clone(), Tracked::untracked(&s.nav).index());
        let settings_open = s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open());
        let prev_valid = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
            .and_then(|st| st.lazy.active_modal()).is_some_and(|(_, c)| c.origin_valid(s, false));
        let (is_stale, prev_target, overlay_focus) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
            let is_stale = st.phase == LoadPhase::Failed { stale: true } || slot_failed_stale(&st.slot) == Some(true);
            let prev = st.lazy.take_modal();
            let prev_target = prev.as_ref().map(|(t, _)| *t);
            let prev_ctx = prev.filter(|_| prev_valid).map(|(_, c)| *c);
            let restore_composer = composer_focused || picker_open || prev_ctx.as_ref().is_some_and(|c| c.restore_composer);
            let restore_focus = prev_ctx.and_then(|c| c.restore_focus).or(return_focus);
            let overlay_focus = restore_focus.clone();
            let ctx = Box::new(ModalOrigin { origin, route, nav_index, settings_open, restore_composer, restore_focus });
            if is_stale {
                st.phase = LoadPhase::Failed { stale: true };
                st.lazy.explicit_request = false;
                st.lazy.wake_gate.disarm();
                st.lazy.stale_modal = Some(StaleModal { target, ctx });
            } else {
                st.lazy.pending_open = Some(PendingOpen { kind, ctx });
            }
            (is_stale, prev_target, overlay_focus)
        };
        if composer_focused { s.composer.focused = false; }
        if search_focused { s.search.focused = false; }
        s.kernel.slots.touch(&SWITCHER_SPLIT);
        if let Some(prev) = prev_target && prev != target { AppOverlays::on_overlay_closed(s, overlay_id(prev)); }
        if prev_target != Some(target) {
            AppOverlays::on_overlay_opened(s, overlay_id(target), overlay_focus);
            if is_stale { toast_load_failure(s, meta(target).4, true); }
        }
        if !is_stale { request_load(s, true, true, tx); }
    }

    fn restore_after_cancel(s: &mut App, target: Target, ctx: ModalOrigin, restore: bool, tx: Option<&mut Tx>) {
        if !restore { return; }
        let can_composer = ctx.restore_composer && s.has_composer()
            && (target == Target::Switcher || (!crate::location_missing::replaces_composer(s) && s.fixture_run.stage.is_none()));
        if can_composer { s.composer.focused = true; }
        else if !ctx.restore_composer && let Some(key) = ctx.restore_focus && let Some(tx) = tx { tx.return_focus(key, tx.focus_visible()); }
    }

    pub(super) fn cancel_pending(s: &mut App, target: Target, restore: bool, tx: Option<&mut Tx>) {
        let removed = {
            let Some(st) = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT) else { return };
            if st.lazy.pending_target() != Some(target) { return; }
            st.lazy.explicit_request = false;
            if st.phase.is_requested() && !st.slot.is_loading() { st.phase = LoadPhase::Idle; }
            st.lazy.take_modal()
        };
        s.kernel.slots.touch(&SWITCHER_SPLIT);
        AppOverlays::on_overlay_closed(s, overlay_id(target));
        if let Some((t, ctx)) = removed { restore_after_cancel(s, t, *ctx, restore, tx); }
    }

    fn consumes_pending_key(ev: &KeyEvent, tx: &Tx) -> bool {
        let on_btn = matches!(tx.focused(), Some("switcher-split-retry" | "switcher-split-reload" | "switcher-split-close"));
        let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo);
        match &ev.key {
            Key::Enter => !(ev.mods.alt || ev.mods.logo) && !(on_btn && plain && !ev.mods.shift),
            Key::Text(txt) => plain && !(on_btn && txt == " ") && txt.chars().any(|c| !c.is_control()),
            _ => false,
        }
    }

    pub(super) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx, target: Target) -> bool {
        if target == Target::Project {
            if pending_target(s) != Some(Target::Project) { return false; }
            if ev.key == Key::Escape { dismiss(s, tx, Target::Project); return true; }
            return consumes_pending_key(ev, tx);
        }
        let mode = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).and_then(|st| st.lazy.pending_open.as_ref()).and_then(|p| p.kind.switcher_mode());
        let toggle = |app: &mut App, tx: &mut Tx, want: SwitcherMode| {
            if mode == Some(want) { dismiss(app, tx, Target::Switcher); } else { open_mode(app, want, tx); }
            true
        };
        let open = mode.is_some() || pending_target(s) == Some(Target::Switcher);
        if ev.key == Key::Escape && open { dismiss(s, tx, Target::Switcher); return true; }
        if Bind::CommandSearch.matches_tx(ev, tx) { return toggle(s, tx, SwitcherMode::Commands); }
        if Bind::FileOpen.matches_tx(ev, tx) && s.active_session_id().is_some() && !s.settings_open() { return toggle(s, tx, SwitcherMode::All); }
        if mode.is_some() && Bind::QuickOpen.matches_tx(ev, tx) { return toggle(s, tx, SwitcherMode::QuickOpen); }
        if Bind::Palette.matches_tx(ev, tx) { return toggle(s, tx, SwitcherMode::All); }
        if Bind::SessionSearch.matches_tx(ev, tx) { return toggle(s, tx, SwitcherMode::Sessions); }
        open && consumes_pending_key(ev, tx)
    }

    pub(super) fn project_action(s: &mut App, action: ProjectAction<'_>, tx: &mut Tx) {
        let kind = match action {
            ProjectAction::Toggle if pending_target(s) == Some(Target::Project) => { dismiss(s, tx, Target::Project); return; }
            ProjectAction::Toggle => PendingKind::ToggleProject,
            ProjectAction::Worktrees(id) => PendingKind::Worktrees(id.to_owned()),
            ProjectAction::WorktreeDialog { project, omit } => PendingKind::WorktreeDialog { project: project.to_owned(), omit },
            ProjectAction::DrillWorktrees(id) if pending_target(s) == Some(Target::Project) => PendingKind::Worktrees(id.to_owned()),
            ProjectAction::DrillWorktrees(_) => return,
            ProjectAction::GitLocation(true) if s.draft_creates() => { s.open_branch_picker(tx); return; }
            ProjectAction::GitLocation(base) if s.draft_project().is_some_and(|p| opencode_kit::project::project_git(&p.id)) => PendingKind::GitLocation(base),
            ProjectAction::GitLocation(_) => return,
        };
        tx.instant();
        request_open(s, kind, Some(tx));
    }

    fn replay(s: &mut App, m: SwitcherModule, kind: PendingKind, tx: &mut Tx) {
        match kind {
            PendingKind::OpenNow(target) => (m.open_now)(s, target),
            PendingKind::Switcher(mode) => (m.open_mode)(s, mode, tx),
            PendingKind::ToggleProject => (m.project_action)(s, ProjectAction::Toggle, tx),
            PendingKind::Worktrees(project) => (m.project_action)(s, ProjectAction::Worktrees(&project), tx),
            PendingKind::WorktreeDialog { project, omit } => (m.project_action)(s, ProjectAction::WorktreeDialog { project: &project, omit }, tx),
            PendingKind::GitLocation(base) => (m.project_action)(s, ProjectAction::GitLocation(base), tx),
        }
    }

    pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
        let (needs_step, drop_modal) = match s.kernel.slots.try_untracked(&SWITCHER_SPLIT) {
            Some(st) => (st.slot.is_loading() || st.phase.is_requested(), st.lazy.active_modal().is_some_and(|(_, c)| !c.origin_valid(s, false))),
            None => (false, false),
        };
        if !needs_step {
            if drop_modal && let Some((target, _)) = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT).and_then(|st| {
                st.lazy.explicit_request = false;
                st.lazy.take_modal()
            }) {
                s.kernel.slots.touch(&SWITCHER_SPLIT);
                AppOverlays::on_overlay_closed(s, overlay_id(target));
                return true;
            }
            return false;
        }
        enum Outcome {
            Pending { dropped: Option<Target>, loading: bool },
            Failed { stale: bool, dropped: Option<Target>, toast: Option<&'static str> },
            Ready { became_ready: bool, module: SwitcherModule, pending: Option<PendingOpen>, dropped_stale: Option<Target> },
        }
        let (changed, outcome) = {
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
                let dropped_stale = st.lazy.stale_modal.take().map(|m| m.target);
                (changed || became_ready || pending.is_some() || dropped_stale.is_some(), Outcome::Ready { became_ready, module, pending, dropped_stale })
            } else if let Some(stale) = slot_failed_stale(&st.slot) {
                st.lazy.wake_gate.disarm();
                let surface = st.lazy.pending_target().map_or("Search", |t| meta(t).4);
                let (dropped, moved_stale) = if drop_modal {
                    st.lazy.explicit_request = false;
                    (st.lazy.take_modal().map(|(t, _)| t), false)
                } else if stale && let Some(p) = st.lazy.pending_open.take() {
                    st.lazy.stale_modal = Some(StaleModal { target: p.kind.target(), ctx: p.ctx });
                    (None, true)
                } else { (None, false) };
                let transitioned = st.phase != LoadPhase::Failed { stale };
                let toast = (transitioned && st.lazy.pending_target().is_some()
                    && !drop_modal && st.lazy.explicit_request && !st.lazy.failure_toast_shown).then_some(surface);
                if transitioned {
                    st.phase = LoadPhase::Failed { stale };
                    st.lazy.failure_toast_shown |= toast.is_some();
                    st.lazy.explicit_request = false;
                }
                (changed || dropped.is_some() || moved_stale || transitioned, Outcome::Failed { stale, dropped, toast })
            } else {
                let dropped = drop_modal.then(|| { st.lazy.explicit_request = false; st.lazy.take_modal().map(|(t, _)| t) }).flatten();
                (changed || dropped.is_some(), Outcome::Pending { dropped, loading: st.slot.is_loading() })
            }
        };
        if changed { s.kernel.slots.touch(&SWITCHER_SPLIT); }
        match outcome {
            Outcome::Pending { dropped, loading } => {
                if let Some(t) = dropped { AppOverlays::on_overlay_closed(s, overlay_id(t)); }
                if loading { sync_wake_timer(s, tx.clock()); }
                changed
            }
            Outcome::Failed { stale, dropped, toast } => {
                if let Some(t) = dropped { AppOverlays::on_overlay_closed(s, overlay_id(t)); }
                if let Some(surface) = toast { toast_load_failure(s, surface, stale); }
                changed
            }
            Outcome::Ready { became_ready, module, pending, dropped_stale } => {
                if became_ready { (module.init_state)(s); s.session_search.invalidate(); }
                if let Some(t) = dropped_stale { AppOverlays::on_overlay_closed(s, overlay_id(t)); }
                let replayed = pending.is_some_and(|p| {
                    AppOverlays::on_overlay_closed(s, overlay_id(p.kind.target()));
                    let ctx = *p.ctx;
                    if !ctx.origin_valid(s, false) { return false; }
                    s.kernel.slots.get_mut(&SWITCHER).phase = SwitcherPhase::Dispatching { restore_composer: ctx.restore_composer, restore_focus: ctx.restore_focus };
                    replay(s, module, p.kind, tx);
                    if matches!(s.kernel.slots.untracked(&SWITCHER).phase, SwitcherPhase::Dispatching { .. }) { s.kernel.slots.get_mut(&SWITCHER).phase = SwitcherPhase::Closed; }
                    true
                });
                changed || became_ready || replayed
            }
        }
    }

    fn skeleton(p: &Pal) -> El {
        col().key("switcher-split-skeleton").w_full().padding(20.0).gap(12.0)
            .child(skeleton_bar(p, 220.0, 14.0, 0.85)).child(skeleton_bar(p, 280.0, 12.0, 0.6))
            .child(skeleton_bar(p, 240.0, 12.0, 0.5)).child(skeleton_bar(p, 260.0, 12.0, 0.45))
            .child(skeleton_bar(p, 190.0, 12.0, 0.4))
    }

    fn failed(p: &Pal, target: Target, noun: &'static str, err: &LazyError<SplitError>) -> El {
        let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
        let title = if stale { "A new version is available".to_owned() } else { format!("Couldn't load {noun}") };
        let detail = if stale { format!("Reload the page to open {noun} with the latest build.") }
            else if matches!(err, LazyError::TimedOut) { "Loading timed out. Check your connection and try again.".to_owned() }
            else { "Check your connection and try again.".to_owned() };
        let k = &kit(p);
        let primary = if stale {
            widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
                .on_press(move |s: &mut App, tx: &mut Tx| { tx.instant(); if !reload_browser_page() { toast_load_failure(s, noun, true); } })
                .build(k).key("switcher-split-reload")
        } else {
            widgets::button(t!("common.retry"), ButtonVariant::Contrast)
                .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); request_load(s, true, true, Some(tx)); })
                .build(k).key("switcher-split-retry")
        };
        let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
            .on_press(move |s: &mut App, tx: &mut Tx| dismiss(s, tx, target))
            .build(k).key("switcher-split-close");
        col().key("switcher-split-failed").w_full().padding(20.0).gap(12.0)
            .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
            .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
            .child(row().gap(8.0).pt(4.0).child(primary).child(close))
    }

    pub(super) fn render_pending_modal(s: &App, cx: &Cx<App>, target: Target) -> Vec<El> {
        let split = s.kernel.slots.get(&SWITCHER_SPLIT);
        let Some((_, ctx)) = split.lazy.active_modal().filter(|(t, _)| *t == target) else { return Vec::new() };
        if !ctx.origin_valid(s, true) { schedule_poll_now(s); return Vec::new(); }
        if split.slot.value().is_some() { schedule_poll_now(s); }
        let p = &crate::palette::pal(s.dark(cx));
        let (modal_key, card_key, region_key, title, noun) = meta(target);
        let win = widgets::dialog_window(cx, AppEnv::zoom(s));
        let body = LazyView::new(&split.slot).region(region_key, title)
            .placeholder(|| skeleton(p)).failed(|err| failed(p, target, noun, err)).ready(|_| skeleton(p)).finish().w_full();
        let card = widgets::dialog_card(p, DialogKind::List).key(card_key).child(body)
            .modal_tx(true, move |s: &mut App, tx| dismiss(s, tx, target));
        widgets::sized_modal(modal_key, p, DialogSize::Large, Fit::Content, win, card)
    }
}
