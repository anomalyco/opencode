//! Lazy Wasm split boundary (`#[rune::split("mentions")]`) for `opencode-feature-mentions`
//! (`@` context popover, ranking index, live/fixture search runtime, `/cd` directory search,
//! streaming catalog decoders, and session chip context menu).
//!
//! Lightweight state slots (`MENTIONS`, `SESSION_REFS`), `query`/`active`, `mention_title`,
//! `bubble_text`, `session_ref_of`, `open_mentioned`, `echo_wire_mentions`, and the unloaded
//! `mention_wire`/`echo_mentions`/`resolve_skill_id` fallbacks stay in `main.wasm` with zero
//! `dyn MentionsHost` vtable references. On native desktop and unsplit web builds, [`ready_module`]
//! returns the eagerly built `Copy` vtable synchronously in zero frames.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::rc::Rc;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

use opencode_feature_mentions::{Item, Wire, directory};
use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, PointerPress, Tx, Waker};

use crate::App;
use crate::palette::Pal;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use crate::suggestions::SUGGEST;
use crate::surfaces::split::LoadPhase;

/// Per-window split slot and deferred open state (`0` new `App` fields).
pub(super) static MENTIONS_SPLIT: Slot<MentionsSplit> = Slot::new_untracked_mut();

/// `Copy` vtable of plain function pointers returned across `#[rune::split("mentions")]`.
#[derive(Clone, Copy)]
pub(super) struct MentionsModule {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    setup: fn(&mut App, Waker),
    pub(super) resolve_skill_id_for: for<'a> fn(&'a App, &ServerKey, &str, &str) -> Option<&'a str>,
    pub(super) mention_items_shared: fn(&App) -> Rc<[Item]>,
    pub(super) mention_items: fn(&App) -> Vec<Item>,
    pub(super) pick: fn(&mut App, &str),
    pub(super) sync_search: fn(&mut App, &mut Tx),
    pub(super) poll: fn(&mut App, &mut Tx) -> bool,
    pub(super) mention_wire: fn(&App) -> Wire,
    pub(super) echo_mentions: fn(&App, &str),
    pub(super) open_session_chip_menu: fn(&mut App, &str, PointerPress, &mut Tx),
    view: fn(&App, &Pal, &Cx<App>) -> Option<El>,
    pub(super) directory_sync: fn(&mut App, Option<&str>, &mut Tx),
    pub(super) directory_poll: fn(&mut App, &mut Tx) -> bool,
    pub(super) directory_paths: fn(&App) -> Vec<String>,
    pub(super) directory_stale: fn(&App, &str) -> bool,
    pub(super) directory_close: fn(&mut App),
}

/// Per-window loader slot and lazy coordination state stored in [`MENTIONS_SPLIT`].
pub(super) struct MentionsSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    slot: SplitSlot<MentionsModule>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy: lazy::State,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    phase: LoadPhase,
}

impl Default for MentionsSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_mentions_module),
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
    use super::{MentionsModule, build_module};

    #[rune::split("mentions")]
    pub(super) async fn load_mentions_module() -> MentionsModule { build_module() }
}

fn resolve_skill_id_for_impl<'a>(s: &'a App, server: &ServerKey, dir: &str, name_or_id: &str) -> Option<&'a str> {
    opencode_feature_mentions::resolve_skill_id_for(s, server, dir, name_or_id)
}

fn build_module() -> MentionsModule {
    MentionsModule {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        setup: |s, w| opencode_feature_mentions::setup(s, w),
        resolve_skill_id_for: resolve_skill_id_for_impl,
        mention_items_shared: |s| opencode_feature_mentions::mention_items_shared(s),
        mention_items: |s| opencode_feature_mentions::mention_items(s),
        pick: |s, key| opencode_feature_mentions::pick(s, key),
        sync_search: |s, tx| opencode_feature_mentions::sync_search(s, tx),
        poll: |s, tx| opencode_feature_mentions::poll(s, tx),
        mention_wire: |s| opencode_feature_mentions::mention_wire(s),
        echo_mentions: |s, id| opencode_feature_mentions::echo_mentions(s, id),
        open_session_chip_menu: |s, id, press, tx| opencode_feature_mentions::open_session_chip_menu(s, id, press, tx),
        view: opencode_feature_mentions::view::<App>,
        directory_sync: |s, query, tx| directory::sync(s, query, tx),
        directory_poll: |s, tx| directory::poll(s, tx),
        directory_paths: |s| directory::paths(s),
        directory_stale: |s, query| directory::stale(s, query),
        directory_close: |s| directory::close(s),
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(super) fn eager_module() -> MentionsModule {
    static MOD: OnceLock<MentionsModule> = OnceLock::new();
    *MOD.get_or_init(build_module)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(super) fn ready_module(s: &App) -> Option<MentionsModule> {
    let st = s.kernel.slots.try_untracked(&MENTIONS_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(super) fn ready_module(_s: &App) -> Option<MentionsModule> { Some(eager_module()) }

/// Wires the window waker (and, on split `wasm32`, a `jobs.poll`-backed `App::deliverer` wake so
/// chunk completion and deadlines run even when `mentions.poll` is gated by `SKIP_MENTIONS_IDLE`,
/// `SKIP_TIMELINE_QUIET`, or `SKIP_DRAG`).
pub(super) fn setup_waker(s: &mut App, w: Waker) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { rune::split::set_stale_build_waker(w.clone()); lazy::setup_waker(s, w); }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        rune::split::set_stale_build_waker(w.clone());
        s.kernel.slots.get_mut(&super::MENTIONS).set_waker(w.clone());
        let st = s.kernel.slots.get_or_default_mut_untracked(&MENTIONS_SPLIT);
        st.slot.set_waker(w);
        st.phase = LoadPhase::Initialized;
    }
}

fn render_ready_overlay(s: &App, cx: &Cx<App>, m: MentionsModule) -> Vec<El> {
    let p = &crate::palette::pal(s.dark(cx));
    (m.view)(s, p, cx).into_iter().collect()
}

pub(super) fn is_open(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { s.kernel.slots.get(&SUGGEST).state.context().is_some() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy::is_open(s)
}

pub(super) fn render_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { render_ready_overlay(s, cx, eager_module()) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = lazy::ready_tracked(s) { render_ready_overlay(s, cx, m) } else { lazy::render_pending_overlay(s, cx) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) mod lazy {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use opencode_i18n::t;
    use opencode_kit::model::{Assistant, Message, Notice, NoticeKind, Part};
    use opencode_kit::servers::ServerKey;
    use rune::lazy::{LazyError, LazyView};
    use rune::split::SplitError;
    use rune::{Cx, El, Key, KeyEvent, PointerPress, Tracked, Transition, Tx, Waker, col, el, row, text};
    use rune_kit::ButtonVariant;

    use super::{MENTIONS_SPLIT, MentionsModule, MentionsSplit, ready_module};
    use crate::jobs::Apply;
    use crate::palette::{Pal, kit};
    use crate::suggestions::{SUGGEST, machine};
    use crate::surfaces::split::{
        ActionOrigin, LoadPhase, reload_browser_page, skeleton_bar, slot_failed_stale,
        toast_load_failure, wake_app,
    };
    use crate::{App, Route, Source, widgets};

    const SURFACE_NAME: &str = "Mentions";

    #[derive(Default)]
    struct WakeGate { next_gen: AtomicU64, armed_gen: AtomicU64, bits: AtomicU64, failed: AtomicBool }

    impl WakeGate {
        fn arm(&self, bits: u64, now_past_due: bool) -> Option<u64> {
            let same = self.bits.load(Ordering::Acquire) == bits;
            if same && (self.armed_gen.load(Ordering::Acquire) != 0 || (self.failed.load(Ordering::Acquire) && !now_past_due)) { return None; }
            let mut id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            if id == 0 { id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1); }
            self.bits.store(bits, Ordering::Release); self.failed.store(false, Ordering::Release); self.armed_gen.store(id, Ordering::Release);
            Some(id)
        }
        fn mark_failed(&self, id: u64) { if self.take_fired(id) { self.failed.store(true, Ordering::Release); } }
        fn disarm(&self) { self.armed_gen.store(0, Ordering::Release); self.failed.store(false, Ordering::Release); }
        fn take_fired(&self, id: u64) -> bool { self.armed_gen.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() }
    }

    fn composer_visible(s: &App, tracked: bool) -> bool {
        if tracked { !crate::location_missing::replaces_composer(s) }
        else { let _paused = rune::tracked::Paused::new(); !crate::location_missing::replaces_composer(s) }
    }
    fn source_matches_origin(s: &App, origin: &ActionOrigin) -> bool {
        matches!(&*s.source, Source::Live { .. }) == origin.server.is_some()
            && origin.server.as_ref().is_none_or(|k| crate::servers::runtime::same_peer_key(k, crate::servers::runtime::active(s)))
    }
    fn notice_contains_id(n: &Notice, id: &str) -> bool { matches!(&n.kind, NoticeKind::Finished(f) if f.child.as_deref() == Some(id)) }
    fn assistant_contains_id(a: &Assistant, id: &str) -> bool {
        a.parts.iter().any(|part| match part {
            Part::Text { text } => text.may_have_session_id() && text.as_cow().contains(id),
            Part::Reasoning { text, .. } => text.may_have_session_id() && text.as_cow().contains(id),
            Part::Tool(tool) => {
                let sum = tool.payload.summary();
                sum.subagent_session() == Some(id) || sum.error().is_some_and(|e| e.contains(id))
            }
        })
    }

    fn timeline_chip_present(s: &App, id: &str, tracked: bool) -> bool {
        let route = if tracked { &*s.route } else { Tracked::untracked(&s.route) };
        let Route::Session { id: sid, .. } = route else { return s.session_untracked(id).is_some() };
        if s.session_untracked(sid).is_some_and(|i| i.fork_source() == Some(id) || i.parent.as_deref() == Some(id)) {
            return true;
        }
        let transcripts = if tracked { &*s.transcripts } else { Tracked::untracked(&s.transcripts) };
        let in_transcript = transcripts.get(sid.as_str()).is_some_and(|t| {
            t.messages.iter().any(|msg| match msg {
                Message::User { text, .. } => text.may_have_session_id() && text.as_cow().contains(id),
                Message::Assistant(a) => assistant_contains_id(a, id),
                Message::Note { text, step, .. } => text.contains(id) || assistant_contains_id(step, id),
                Message::Notice(n) => notice_contains_id(n, id),
                Message::Compaction(_) => false,
            })
        });
        if in_transcript { return true; }
        let inboxes = if tracked { &*s.inboxes } else { Tracked::untracked(&s.inboxes) };
        inboxes.get(sid.as_str()).is_some_and(|ib| {
            ib.items.iter().any(|item| item.text.contains(id)) || ib.waiting_notices().any(|n| notice_contains_id(n, id))
        })
    }

    struct ModalOrigin { origin: ActionOrigin, route: Route, nav_index: usize, settings_open: bool }

    impl ModalOrigin {
        fn origin_valid(&self, s: &App, tracked: bool) -> bool {
            let same_route = if tracked { *s.route == self.route } else { *Tracked::untracked(&s.route) == self.route };
            let nav_index = if tracked { s.nav.index() } else { Tracked::untracked(&s.nav).index() };
            let settings_open = if tracked { s.settings_open() }
                else { s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open()) };
            let context_open = if tracked { s.kernel.slots.get(&SUGGEST).state.context().is_some() }
                else { s.kernel.slots.try_untracked(&SUGGEST).is_some_and(|sg| sg.state.context().is_some()) };
            if !context_open || !self.origin.matches_server(s) || !same_route || nav_index != self.nav_index || settings_open != self.settings_open {
                return false;
            }
            if let Some(sid) = self.origin.session.as_deref() && !self.origin.matches_target_session(s, sid) { return false; }
            composer_visible(s, tracked) && (!tracked || source_matches_origin(s, &self.origin))
        }
    }

    struct PendingOpen { ctx: Box<ModalOrigin> }
    struct StaleModal { ctx: Box<ModalOrigin> }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ChipSource { ComposerPill, Timeline }

    struct PendingChipMenu { id: String, press: PointerPress, origin: Box<ActionOrigin>, source: ChipSource }

    impl PendingChipMenu {
        fn is_valid(&self, s: &App, tracked: bool) -> bool {
            let popup_open = if tracked { s.popup.is_open() } else { Tracked::untracked(&s.popup).is_open() };
            if popup_open || !self.origin.matches_foreground(s) { return false; }
            let target_ok = match self.source {
                ChipSource::ComposerPill => {
                    if tracked { let _route = &*s.route; }
                    let composer = if tracked { &*s.composer } else { Tracked::untracked(&s.composer) };
                    composer.pills().any(|(_, pid)| pid.strip_prefix("session:") == Some(self.id.as_str()))
                        && composer_visible(s, tracked)
                }
                ChipSource::Timeline => timeline_chip_present(s, &self.id, tracked),
            };
            target_ok && (!tracked || source_matches_origin(s, &self.origin))
        }
    }

    #[derive(Default)]
    pub(super) struct State {
        schedule_poll: Option<Waker>, app_waker: Option<Waker>, wake_gate: Arc<WakeGate>,
        pending_context: Option<PendingOpen>, stale_context: Option<StaleModal>,
        pending_directory: Option<Box<ActionOrigin>>, stale_directory: Option<Box<ActionOrigin>>,
        pending_chip_menu: Option<PendingChipMenu>, explicit_request: bool, failure_toast_shown: bool,
    }

    impl State {
        fn active_context(&self) -> Option<&ModalOrigin> {
            self.pending_context.as_ref().map(|p| &*p.ctx).or_else(|| self.stale_context.as_ref().map(|m| &*m.ctx))
        }
        fn active_directory(&self) -> Option<&ActionOrigin> {
            self.pending_directory.as_deref().or(self.stale_directory.as_deref())
        }
        fn has_replayable_pending(&self) -> bool {
            self.pending_context.is_some() || self.pending_directory.is_some() || self.pending_chip_menu.is_some()
        }
    }

    #[derive(Clone, Copy)]
    enum Outcome {
        Pending { loading: bool },
        Failed { stale: bool, show_toast: bool },
        Ready { became_ready: bool },
    }

    #[derive(Clone, Copy, Default)]
    struct DropFlags {
        pending_context: bool, stale_context: bool, pending_directory: bool,
        stale_directory: bool, pending_chip_menu: bool,
    }

    impl DropFlags {
        fn any(self) -> bool {
            self.pending_context || self.stale_context || self.pending_directory || self.stale_directory || self.pending_chip_menu
        }
        fn has_context(self) -> bool { self.pending_context || self.stale_context }
        fn has_directory(self) -> bool { self.pending_directory || self.stale_directory }
    }

    // Keep `MentionsModule` and pending payloads outside `Outcome` to avoid `large_enum_variant`.
    struct PollStep {
        changed: bool, dropped: DropFlags, outcome: Outcome, module: Option<MentionsModule>,
        app_waker: Option<Waker>, pending_context: Option<PendingOpen>,
        pending_directory: Option<Box<ActionOrigin>>, pending_chip_menu: Option<PendingChipMenu>,
    }

    fn empty_step(changed: bool, dropped: DropFlags, outcome: Outcome) -> PollStep {
        PollStep { changed, dropped, outcome, module: None, app_waker: None, pending_context: None, pending_directory: None, pending_chip_menu: None }
    }
    fn is_slot_stale(st: &MentionsSplit) -> bool {
        matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true)
    }
    fn has_directory_open(s: &App) -> bool {
        s.kernel.slots.try_untracked(&SUGGEST).is_some_and(|sg| sg.state.directory().is_some())
    }
    fn finish_open(s: &mut App, is_stale: bool, tx: &mut Tx) {
        s.kernel.slots.touch(&MENTIONS_SPLIT);
        if is_stale { toast_load_failure(s, SURFACE_NAME, true); } else { request_load(s, tx); }
    }
    fn close_suggest_if_dropped(s: &mut App, dropped: DropFlags, tx: Option<&mut Tx>) {
        let close_ctx = dropped.has_context() && s.kernel.slots.try_untracked(&SUGGEST).is_some_and(|sg| sg.state.context().is_some());
        let close_dir = dropped.has_directory() && has_directory_open(s);
        if !close_ctx && !close_dir { return; }
        if let Some(tx) = tx { s.suggest(machine::Event::Close, tx); }
        else if s.kernel.slots.contains(&SUGGEST) { machine::step(&mut s.kernel.slots.get_mut(&SUGGEST).state, machine::Event::Close); }
    }

    fn restore_phase_if_idle(st: &mut MentionsSplit) {
        if st.lazy.has_replayable_pending() { return; }
        st.lazy.explicit_request = false;
        if st.phase.is_requested() && !st.slot.is_loading() && !st.slot.is_waiting_retry() {
            st.phase = slot_failed_stale(&st.slot).map_or(LoadPhase::Idle, |stale| LoadPhase::Failed { stale });
        }
    }

    fn drive_requested(st: &mut MentionsSplit, tx: &mut Tx) -> bool {
        let LoadPhase::Requested { retry } = st.phase else { return false };
        if st.slot.is_idle() { st.phase = LoadPhase::Requested { retry: false }; return st.slot.load(tx); }
        if retry && slot_failed_stale(&st.slot) == Some(false) {
            st.phase = LoadPhase::Requested { retry: false };
            return st.slot.retry(tx);
        }
        false
    }

    fn mark_stale(st: &mut MentionsSplit) -> bool {
        let was_stale = matches!(st.phase, LoadPhase::Failed { stale: true });
        st.phase = LoadPhase::Failed { stale: true };
        st.lazy.explicit_request = false;
        st.lazy.wake_gate.disarm();
        let had_chip = st.lazy.pending_chip_menu.take().is_some();
        let moved_ctx = if let Some(p) = st.lazy.pending_context.take() {
            st.lazy.stale_context = Some(StaleModal { ctx: p.ctx }); true
        } else { false };
        let moved_dir = if let Some(d) = st.lazy.pending_directory.take() {
            st.lazy.stale_directory = Some(d); true
        } else { false };
        !was_stale || had_chip || moved_ctx || moved_dir
    }

    fn drop_invalid(st: &mut MentionsSplit, flags: DropFlags) -> DropFlags {
        let dropped = DropFlags {
            pending_context: flags.pending_context && st.lazy.pending_context.take().is_some(),
            stale_context: flags.stale_context && st.lazy.stale_context.take().is_some(),
            pending_directory: flags.pending_directory && st.lazy.pending_directory.take().is_some(),
            stale_directory: flags.stale_directory && st.lazy.stale_directory.take().is_some(),
            pending_chip_menu: flags.pending_chip_menu && st.lazy.pending_chip_menu.take().is_some(),
        };
        if dropped.any() { restore_phase_if_idle(st); }
        dropped
    }

    pub(super) fn ready_tracked(s: &App) -> Option<MentionsModule> {
        let st = s.kernel.slots.get(&MENTIONS_SPLIT);
        (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
    }

    pub(in super::super) fn is_loading_or_pending(s: &App) -> bool {
        s.kernel.slots.try_untracked(&MENTIONS_SPLIT)
            .is_some_and(|st| st.phase.is_requested() || st.slot.is_loading() || st.slot.is_waiting_retry())
    }

    pub(super) fn is_open(s: &App) -> bool {
        let st = s.kernel.slots.get(&MENTIONS_SPLIT);
        if st.phase == LoadPhase::Initialized { return s.kernel.slots.get(&SUGGEST).state.context().is_some(); }
        let ctx_valid = st.lazy.active_context().is_some_and(|ctx| ctx.origin_valid(s, true));
        let chip_valid = st.lazy.pending_chip_menu.as_ref().is_some_and(|m| m.is_valid(s, true));
        if ctx_valid || chip_valid { return true; }
        if st.lazy.active_context().is_some() || st.lazy.pending_chip_menu.is_some() { schedule_poll_now(s); }
        false
    }

    pub(super) fn setup_waker(s: &mut App, w: Waker) {
        let queued = Arc::new(AtomicBool::new(false));
        let deliver = Mutex::new(s.deliverer());
        let schedule: Waker = Arc::new(move || {
            if queued.swap(true, Ordering::AcqRel) { return; }
            let clear = Arc::clone(&queued);
            let job: Apply = Box::new(move |app: &mut App, tx: &mut Tx| {
                clear.store(false, Ordering::Release);
                let _polled = poll(app, tx);
            });
            match deliver.lock() { Ok(send) => send(job), Err(poisoned) => (poisoned.into_inner())(job) }
        });
        let st = s.kernel.slots.get_or_default_mut_untracked(&MENTIONS_SPLIT);
        st.lazy.app_waker = Some(w);
        st.lazy.schedule_poll = Some(Arc::clone(&schedule));
        st.slot.set_waker(schedule);
    }

    fn schedule_poll_now(s: &App) {
        if let Some(schedule) = s.kernel.slots.try_untracked(&MENTIONS_SPLIT).and_then(|st| st.lazy.schedule_poll.clone()) {
            schedule();
        } else {
            s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll(app, tx); }));
        }
    }

    fn sync_wake_timer(s: &App, now: f64) {
        let Some(st) = s.kernel.slots.try_untracked(&MENTIONS_SPLIT) else { return };
        let Some(due) = st.slot.next_wake_at().filter(|d| d.is_finite()) else { st.lazy.wake_gate.disarm(); return };
        let (Some(window), Some(schedule)) = (web_sys::window(), st.lazy.schedule_poll.clone()) else { return };
        let Some(id) = st.lazy.wake_gate.arm(due.to_bits(), now >= due) else { return };
        let gate = Arc::clone(&st.lazy.wake_gate);
        let delay_ms = ((due - now).max(0.0) * 1000.0).ceil().clamp(1.0, 300_000.0);
        let mut scheduled = false;
        let promise = js_sys::Promise::new(&mut |resolve, _| {
            if let Ok(val) = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("setTimeout"))
                && let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(val)
                && func.call2(&window, &resolve, &wasm_bindgen::JsValue::from_f64(delay_ms)).is_ok()
            { scheduled = true; return; }
            drop(resolve.call0(&wasm_bindgen::JsValue::UNDEFINED));
        });
        if !scheduled { gate.mark_failed(id); return; }
        wasm_bindgen_futures::spawn_local(async move {
            drop(wasm_bindgen_futures::JsFuture::from(promise).await);
            if gate.take_fired(id) { schedule(); }
        });
    }

    fn request_load(s: &mut App, tx: &mut Tx) {
        let needs_waker = s.kernel.slots.try_untracked(&MENTIONS_SPLIT).is_none_or(|st| st.lazy.schedule_poll.is_none());
        if needs_waker && let Some(w) = Tracked::untracked(&s.waker).clone() { setup_waker(s, w); }
        let (changed, settled, became_stale) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&MENTIONS_SPLIT);
            let (mut changed, mut became_stale) = (false, false);
            if is_slot_stale(st) {
                became_stale = mark_stale(st); changed |= became_stale;
            } else {
                st.lazy.explicit_request = true;
                match st.phase {
                    LoadPhase::Idle => { st.phase = LoadPhase::Requested { retry: false }; changed = true; }
                    LoadPhase::Failed { stale: false } => {
                        st.lazy.failure_toast_shown = false; st.lazy.wake_gate.disarm();
                        st.phase = LoadPhase::Requested { retry: true }; changed = true;
                    }
                    LoadPhase::Requested { .. } | LoadPhase::Initialized | LoadPhase::Failed { stale: true } => {}
                }
                changed |= drive_requested(st, tx);
            }
            (changed, st.slot.value().is_some() || st.slot.is_failed(), became_stale)
        };
        if changed { s.kernel.slots.touch(&MENTIONS_SPLIT); }
        if became_stale { toast_load_failure(s, SURFACE_NAME, true); return; }
        if settled { let _polled = poll(s, tx); } else { sync_wake_timer(s, tx.clock()); if changed { wake_app(s); } }
    }

    pub(in super::super) fn on_context_open(s: &mut App, tx: &mut Tx) {
        if !composer_visible(s, false) {
            close_suggest_if_dropped(s, DropFlags { pending_context: true, ..Default::default() }, Some(tx));
            cancel_context(s);
            return;
        }
        let already_valid = s.kernel.slots.try_untracked(&MENTIONS_SPLIT)
            .and_then(|st| st.lazy.active_context()).is_some_and(|ctx| ctx.origin_valid(s, false));
        if already_valid { return; }
        // Flush any same-tick route move before capturing `ActionOrigin::nav_index`.
        s.sync_history();
        let origin = ActionOrigin::capture(s);
        let (route, nav_index) = (Tracked::untracked(&s.route).clone(), Tracked::untracked(&s.nav).index());
        let settings_open = s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open());
        let ctx = Box::new(ModalOrigin { origin, route, nav_index, settings_open });
        let is_stale = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&MENTIONS_SPLIT);
            let stale = is_slot_stale(st);
            st.lazy.pending_context = None;
            st.lazy.stale_context = None;
            if stale { st.lazy.stale_context = Some(StaleModal { ctx }); mark_stale(st); }
            else { st.lazy.pending_context = Some(PendingOpen { ctx }); }
            stale
        };
        finish_open(s, is_stale, tx);
    }

    fn clear_flags(s: &mut App, flags: DropFlags) {
        if s.kernel.slots.try_get_mut_untracked(&MENTIONS_SPLIT).is_some_and(|st| drop_invalid(st, flags).any()) {
            s.kernel.slots.touch(&MENTIONS_SPLIT);
        }
    }
    pub(in super::super) fn cancel_context(s: &mut App) {
        clear_flags(s, DropFlags { pending_context: true, stale_context: true, ..Default::default() });
    }

    pub(in super::super) fn on_directory_open(s: &mut App, tx: &mut Tx) {
        let already_valid = s.kernel.slots.try_untracked(&MENTIONS_SPLIT)
            .and_then(|st| st.lazy.active_directory()).is_some_and(|origin| origin.matches_foreground(s));
        if already_valid { return; }
        // Flush any same-tick route move before capturing `ActionOrigin::nav_index`.
        s.sync_history();
        let origin = Box::new(ActionOrigin::capture(s));
        let is_stale = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&MENTIONS_SPLIT);
            let stale = is_slot_stale(st);
            st.lazy.pending_directory = None;
            st.lazy.stale_directory = None;
            if stale { st.lazy.stale_directory = Some(origin); mark_stale(st); }
            else { st.lazy.pending_directory = Some(origin); }
            stale
        };
        finish_open(s, is_stale, tx);
    }

    pub(in super::super) fn cancel_directory(s: &mut App) {
        clear_flags(s, DropFlags { pending_directory: true, stale_directory: true, ..Default::default() });
    }

    pub(in super::super) fn request_chip_menu(s: &mut App, id: &str, press: PointerPress, tx: &mut Tx, from_composer: bool) {
        // Flush any same-tick route move before capturing `ActionOrigin::nav_index`.
        s.sync_history();
        let origin = Box::new(ActionOrigin::capture(s));
        let source = if from_composer { ChipSource::ComposerPill } else { ChipSource::Timeline };
        let is_stale = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&MENTIONS_SPLIT);
            let stale = is_slot_stale(st);
            if stale { mark_stale(st); }
            else { st.lazy.pending_chip_menu = Some(PendingChipMenu { id: id.to_owned(), press, origin, source }); }
            stale
        };
        finish_open(s, is_stale, tx);
    }

    pub(in super::super) fn forget_server(s: &mut App, key: &ServerKey) {
        let dropped = {
            let Some(st) = s.kernel.slots.try_get_mut_untracked(&MENTIONS_SPLIT) else { return };
            let flags = DropFlags {
                pending_context: st.lazy.pending_context.as_ref().is_some_and(|p| p.ctx.origin.belongs_to_server(key)),
                stale_context: st.lazy.stale_context.as_ref().is_some_and(|m| m.ctx.origin.belongs_to_server(key)),
                pending_directory: st.lazy.pending_directory.as_deref().is_some_and(|o| o.belongs_to_server(key)),
                stale_directory: st.lazy.stale_directory.as_deref().is_some_and(|o| o.belongs_to_server(key)),
                pending_chip_menu: st.lazy.pending_chip_menu.as_ref().is_some_and(|m| m.origin.belongs_to_server(key)),
            };
            drop_invalid(st, flags)
        };
        if dropped.any() { s.kernel.slots.touch(&MENTIONS_SPLIT); }
        close_suggest_if_dropped(s, dropped, None);
    }

    pub(in super::super) fn dismiss_overlay(s: &mut App, tx: &mut Tx) {
        let all = DropFlags { pending_context: true, stale_context: true, pending_directory: true, stale_directory: true, pending_chip_menu: true };
        let dropped = s.kernel.slots.try_get_mut_untracked(&MENTIONS_SPLIT).map_or_else(DropFlags::default, |st| drop_invalid(st, all));
        if dropped.any() { s.kernel.slots.touch(&MENTIONS_SPLIT); }
        close_suggest_if_dropped(s, dropped, Some(tx));
    }

    pub(in super::super) fn overlay_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if ev.key != Key::Escape || ready_module(s).is_some() { return false; }
        let (any_pending, any_valid) = s.kernel.slots.try_untracked(&MENTIONS_SPLIT).map_or((false, false), |st| {
            let pending = st.lazy.active_context().is_some() || st.lazy.active_directory().is_some() || st.lazy.pending_chip_menu.is_some();
            let valid = st.lazy.active_context().is_some_and(|c| c.origin_valid(s, false))
                || st.lazy.active_directory().is_some_and(|o| has_directory_open(s) && o.matches_foreground(s))
                || st.lazy.pending_chip_menu.as_ref().is_some_and(|m| m.is_valid(s, false));
            (pending, valid)
        });
        if !any_pending { return false; }
        let consume = any_valid && !s.popup.is_open() && s.kernel.overlays.top().is_none();
        if consume { tx.instant(); }
        dismiss_overlay(s, tx);
        consume
    }

    fn dismiss_context(s: &mut App, tx: &mut Tx) { s.suggest(machine::Event::Close, tx); cancel_context(s); }
    fn retry_context(s: &mut App, tx: &mut Tx) {
        let valid = s.kernel.slots.try_untracked(&MENTIONS_SPLIT)
            .and_then(|st| st.lazy.pending_context.as_ref()).is_some_and(|p| p.ctx.origin_valid(s, false));
        if valid { request_load(s, tx); } else { dismiss_context(s, tx); }
    }

    fn compute_drop_flags(s: &App, st: &MentionsSplit) -> DropFlags {
        let dir_open = has_directory_open(s);
        DropFlags {
            pending_context: st.lazy.pending_context.as_ref().is_some_and(|p| !p.ctx.origin_valid(s, false)),
            stale_context: st.lazy.stale_context.as_ref().is_some_and(|m| !m.ctx.origin_valid(s, false)),
            pending_directory: st.lazy.pending_directory.as_deref().is_some_and(|o| !dir_open || !o.matches_foreground(s)),
            stale_directory: st.lazy.stale_directory.as_deref().is_some_and(|o| !dir_open || !o.matches_foreground(s)),
            pending_chip_menu: st.lazy.pending_chip_menu.as_ref().is_some_and(|m| !m.is_valid(s, false)),
        }
    }

    fn step_slot(s: &mut App, drops: DropFlags, tx: &mut Tx) -> PollStep {
        let st = s.kernel.slots.get_or_default_mut_untracked(&MENTIONS_SPLIT);
        let dropped = drop_invalid(st, drops);
        let mut changed = dropped.any();
        changed |= drive_requested(st, tx);
        changed |= st.slot.poll(tx);
        if let Some(module) = st.slot.value().copied() {
            let became_ready = st.phase != LoadPhase::Initialized;
            if became_ready {
                st.phase = LoadPhase::Initialized; st.lazy.explicit_request = false;
                st.lazy.failure_toast_shown = false; st.lazy.wake_gate.disarm();
            }
            let (app_waker, pending_context, pending_directory, pending_chip_menu) = (
                st.lazy.app_waker.take(), st.lazy.pending_context.take(),
                st.lazy.pending_directory.take(), st.lazy.pending_chip_menu.take(),
            );
            let dropped_stale = st.lazy.stale_context.take().is_some() | st.lazy.stale_directory.take().is_some();
            return PollStep {
                changed: changed || became_ready || pending_context.is_some() || pending_directory.is_some() || pending_chip_menu.is_some() || dropped_stale,
                dropped, outcome: Outcome::Ready { became_ready }, module: Some(module), app_waker,
                pending_context, pending_directory, pending_chip_menu,
            };
        }
        if let Some(stale) = slot_failed_stale(&st.slot) {
            st.lazy.wake_gate.disarm();
            let had_valid_intent = st.lazy.has_replayable_pending();
            let transitioned = !matches!(st.phase, LoadPhase::Failed { stale: prev } if prev == stale);
            let show_toast = transitioned && had_valid_intent && st.lazy.explicit_request && !st.lazy.failure_toast_shown;
            let had_chip = st.lazy.pending_chip_menu.take().is_some();
            let moved_stale = if stale { mark_stale(st) } else { st.phase = LoadPhase::Failed { stale: false }; false };
            st.lazy.explicit_request = false;
            if transitioned { st.lazy.failure_toast_shown |= show_toast; }
            return empty_step(changed || had_chip || moved_stale || transitioned, dropped, Outcome::Failed { stale, show_toast });
        }
        let loading = st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.next_wake_at().is_some();
        empty_step(changed, dropped, Outcome::Pending { loading })
    }

    pub(in super::super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
        let Some((needs_step, drops)) = s.kernel.slots.try_untracked(&MENTIONS_SPLIT).map(|st| {
            let needs_step = st.phase.is_requested() || st.slot.is_loading() || st.slot.is_waiting_retry()
                || (st.phase != LoadPhase::Initialized && st.slot.value().is_some());
            (needs_step, compute_drop_flags(s, st))
        }) else { return false };
        if !needs_step {
            if !drops.any() { return false; }
            let dropped = s.kernel.slots.try_get_mut_untracked(&MENTIONS_SPLIT)
                .map_or_else(DropFlags::default, |st| drop_invalid(st, drops));
            if dropped.any() { s.kernel.slots.touch(&MENTIONS_SPLIT); }
            close_suggest_if_dropped(s, dropped, Some(tx));
            return dropped.any();
        }
        let step = step_slot(s, drops, tx);
        if step.changed { s.kernel.slots.touch(&MENTIONS_SPLIT); }
        close_suggest_if_dropped(s, step.dropped, Some(tx));
        match step.outcome {
            Outcome::Pending { loading } => { if loading { sync_wake_timer(s, tx.clock()); } step.changed }
            Outcome::Failed { stale, show_toast } => { if show_toast { toast_load_failure(s, SURFACE_NAME, stale); } step.changed }
            Outcome::Ready { became_ready } => {
                let Some(module) = step.module else { return step.changed };
                if became_ready {
                    if let Some(waker) = step.app_waker.or_else(|| Tracked::untracked(&s.waker).clone()) {
                        (module.setup)(s, waker);
                    }
                    if s.kernel.slots.contains(&super::super::MENTIONS) { s.kernel.slots.touch(&super::super::MENTIONS); }
                }
                let (mut replayed, mut need_refresh, mut close_flags) = (false, false, DropFlags::default());
                if let Some(open) = step.pending_context {
                    if open.ctx.origin_valid(s, false) { need_refresh = true; } else { close_flags.pending_context = true; }
                }
                if let Some(origin) = step.pending_directory {
                    if origin.matches_foreground(s) && has_directory_open(s) { need_refresh = true; }
                    else { close_flags.pending_directory = true; }
                }
                if close_flags.any() { close_suggest_if_dropped(s, close_flags, Some(tx)); replayed = true; }
                if need_refresh { s.refresh_suggestions(tx); replayed = true; }
                if let Some(menu) = step.pending_chip_menu && menu.is_valid(s, false) {
                    (module.open_session_chip_menu)(s, &menu.id, menu.press, tx);
                    replayed = true;
                }
                step.changed || became_ready || replayed
            }
        }
    }

    fn dismiss_scrim(key: &'static str) -> El {
        el().key(key).a11y_hidden().absolute(0.0, 0.0).w_full().h_full()
            .focusable(false).press_focuses_below().hover_passes_below().transition(Transition::none())
            .on_background_press(|s: &mut App, tx: &mut Tx| { tx.instant(); dismiss_overlay(s, tx); })
            .on_secondary_press(|s: &mut App, _: PointerPress, tx: &mut Tx| { tx.instant(); dismiss_overlay(s, tx); })
    }

    fn skeleton(p: &Pal) -> El {
        col().key("mentions-split-skeleton").w_full().padding(10.0).gap(8.0)
            .child(skeleton_bar(p, 140.0, 12.0, 0.75)).child(skeleton_bar(p, 200.0, 10.0, 0.45)).child(skeleton_bar(p, 160.0, 10.0, 0.35))
    }

    fn failed(p: &Pal, err: &LazyError<SplitError>) -> El {
        let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
        let title = if stale { "A new version is available" } else { "Couldn't load mentions" };
        let detail = if stale { "Reload the page to open mentions with the latest build." }
            else if matches!(err, LazyError::TimedOut) { "Loading timed out. Check your connection and try again." }
            else { "Check your connection and try again." };
        let k = &kit(p);
        let primary = if stale {
            widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
                .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); if !reload_browser_page() { toast_load_failure(s, SURFACE_NAME, true); } })
                .build(k).key("mentions-split-reload")
        } else {
            widgets::button(t!("common.retry"), ButtonVariant::Contrast)
                .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); retry_context(s, tx); })
                .build(k).key("mentions-split-retry")
        };
        let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); dismiss_context(s, tx); })
            .build(k).key("mentions-split-close");
        col().key("mentions-split-failed").w_full().padding(12.0).gap(8.0)
            .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
            .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
            .child(row().gap(8.0).pt(2.0).child(primary).child(close))
    }

    pub(super) fn render_pending_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
        let split = s.kernel.slots.get(&MENTIONS_SPLIT);
        let (has_ctx, has_chip) = (split.lazy.active_context().is_some(), split.lazy.pending_chip_menu.is_some());
        if !has_ctx && !has_chip { return Vec::new(); }
        let ctx_valid = split.lazy.active_context().is_some_and(|ctx| ctx.origin_valid(s, true));
        let chip_valid = split.lazy.pending_chip_menu.as_ref().is_some_and(|m| m.is_valid(s, true));
        if (has_ctx && !ctx_valid) || (has_chip && !chip_valid) || split.slot.value().is_some() { schedule_poll_now(s); }
        if !ctx_valid && !chip_valid { return Vec::new(); }
        if !ctx_valid { return vec![dismiss_scrim("mentions-chip-menu-dismiss")]; }
        let width = cx
            .layout_with("composer", |r| if r[2].is_finite() && r[2] > 0.0 { r[2].round().to_bits() } else { 0 })
            .map_or(0.0, f32::from_bits);
        let p = &crate::palette::pal(s.dark(cx));
        let title = t!("rune.composer.mentions");
        let body = LazyView::new(&split.slot)
            .region("mentions-split-region", title).region_role("group")
            .placeholder(|| skeleton(p)).failed(|err| failed(p, err)).ready(|_| skeleton(p))
            .finish().w_full();
        let frame = col()
            .elevate(p.raised).key("mentions").radius(10.0).fill(opencode_ui::style::composer_fill(p))
            .role("listbox").label(title).above("composer", 8.0)
            .w(if width > 0.0 { width } else { 280.0 }).clip_soft(0.0).transition(Transition::none())
            .preserve_focus_on_press(true).on_press(|_: &mut App| {}).child(body);
        vec![dismiss_scrim("mentions-split-dismiss"), frame]
    }
}
