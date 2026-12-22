//! Lazy Wasm split boundary (`#[rune::split("mentions")]`) for `opencode-feature-mentions`
//! (`@` context popover, bare-`@` empty-query rows, wire/badge encoding, and session chip context
//! menu). Live search, the session index, `fuzzysort`/`query`, `/cd` directory completion, and
//! `search_unicode` live behind `#[rune::split("mentions_search")]` in [`search_split`].
//!
//! Lightweight state slots (`MENTIONS`, `SESSION_REFS`), `query`/`active`, `mention_title`,
//! `bubble_text`, `session_ref_of`, `open_mentioned`, `echo_wire_mentions`, and the unloaded
//! `mention_wire`/`echo_mentions`/`resolve_skill_id` fallbacks stay in `main.wasm` with zero
//! `dyn MentionsHost` vtable references. On native desktop and unsplit web builds, [`ready_module`]
//! returns the eagerly built `Copy` vtable synchronously in zero frames.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod search_split;

use std::rc::Rc;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use opencode_feature_mentions::{Item, Wire, directory};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_mentions::{Item, Wire};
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
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    search: search_split::SearchSplit,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    phase: LoadPhase,
}

impl Default for MentionsSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_mentions_module),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            lazy: lazy::State::default(),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            search: search_split::SearchSplit::default(),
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
    pub(super) async fn load_mentions_module() -> MentionsModule {
        build_module()
    }
}

fn resolve_skill_id_for_impl<'a>(s: &'a App, server: &ServerKey, dir: &str, name_or_id: &str) -> Option<&'a str> {
    opencode_feature_mentions::resolve_skill_id_for(s, server, dir, name_or_id)
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
fn build_module() -> MentionsModule {
    MentionsModule {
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

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn build_module() -> MentionsModule {
    MentionsModule {
        setup: |s, w| opencode_feature_mentions::setup(s, w),
        resolve_skill_id_for: resolve_skill_id_for_impl,
        mention_items_shared: |s| match search_split::ready_module(s) {
            Some(sm) => (sm.mention_items_shared)(s),
            None => opencode_feature_mentions::index::empty_items_shared(s),
        },
        mention_items: |s| match search_split::ready_module(s) {
            Some(sm) => (sm.mention_items)(s),
            None => opencode_feature_mentions::index::empty_items_shared(s).to_vec(),
        },
        pick: |s, key| match search_split::ready_module(s) { Some(sm) => (sm.pick)(s, key), None => search_split::pick_empty(s, key) },
        sync_search: |s, tx| match search_split::ready_module(s) { Some(sm) => (sm.sync_search)(s, tx), None => search_split::sync_unloaded(s, tx) },
        poll: |s, tx| match search_split::ready_module(s) { Some(sm) => (sm.poll)(s, tx), None => false },
        mention_wire: |s| opencode_feature_mentions::mention_wire(s),
        echo_mentions: |s, id| opencode_feature_mentions::echo_mentions(s, id),
        open_session_chip_menu: |s, id, press, tx| opencode_feature_mentions::open_session_chip_menu(s, id, press, tx),
        view: opencode_feature_mentions::view::<App>,
        directory_sync: |s, query, tx| match search_split::ready_module(s) { Some(sm) => (sm.directory_sync)(s, query, tx), None => search_split::directory_sync_unloaded(s, query, tx) },
        directory_poll: |s, tx| match search_split::ready_module(s) { Some(sm) => (sm.directory_poll)(s, tx), None => false },
        directory_paths: |s| match search_split::ready_module(s) { Some(sm) => (sm.directory_paths)(s), None => Vec::new() },
        directory_stale: |s, query| match search_split::ready_module(s) { Some(sm) => (sm.directory_stale)(s, query), None => true },
        directory_close: |s| match search_split::ready_module(s) { Some(sm) => (sm.directory_close)(s), None => search_split::directory_close_unloaded(s) },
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
        #[cfg(target_arch = "wasm32")]
        opencode_feature_mentions::index::install_items_hook(opencode_feature_mentions::mention_items_shared);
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
    match lazy::ready_tracked(s) {
        Some(_) if search_split::ready_tracked(s).is_none() && lazy::context_query_non_empty(s, true) => {
            search_split::render_pending_overlay(s, cx)
        }
        Some(m) => render_ready_overlay(s, cx, m),
        None => lazy::render_pending_overlay(s, cx),
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) mod lazy {
    use std::sync::Arc;

    use opencode_kit::servers::ServerKey;
    use rune::tracked::Paused;
    use rune::{Cx, El, Key, KeyEvent, PointerPress, Tracked, Tx, Waker};

    use super::super::{composer_visible, timeline_chip_present, timeline_visible};
    use super::{MENTIONS_SPLIT, MentionsModule, MentionsSplit, ready_module, search_split};
    use crate::suggestions::{SUGGEST, machine};
    use crate::surfaces::split::{
        ActionOrigin, LoadPhase, WakeGate, arm_deadline, build_poll_waker, slot_failed_stale,
        toast_load_failure, wake_app,
    };
    use crate::{App, Route, Source};

    pub(super) const SURFACE_NAME: &str = "Mentions";

    fn source_matches_origin(s: &App, origin: &ActionOrigin) -> bool {
        matches!(&*s.source, Source::Live { .. }) == origin.server.is_some()
            && origin.server.as_ref().is_none_or(|k| crate::servers::runtime::same_peer_key(k, crate::servers::runtime::active(s)))
    }
    pub(super) fn directory_open(s: &App, tracked: bool) -> bool {
        let open = if tracked { s.kernel.slots.get(&SUGGEST).state.directory().is_some() } else { has_directory_open(s) };
        open && composer_visible(s, tracked)
    }
    pub(super) fn context_query_non_empty(s: &App, tracked: bool) -> bool {
        if tracked {
            s.kernel.slots.get(&SUGGEST).state.context().is_some_and(|l| !l.query.is_empty())
        } else {
            s.kernel.slots.try_untracked(&SUGGEST).and_then(|sg| sg.state.context()).is_some_and(|l| !l.query.is_empty())
        }
    }
    pub(super) fn capture_origin(s: &mut App) -> ActionOrigin {
        // Flush any same-tick route move before capturing `ActionOrigin::nav_index`.
        s.sync_history();
        let _paused = Paused::new();
        ActionOrigin::capture(s)
    }
    pub(super) fn capture_context_origin(s: &mut App) -> Box<ModalOrigin> {
        let origin = capture_origin(s);
        let _paused = Paused::new();
        let (route, nav_index) = (Tracked::untracked(&s.route).clone(), Tracked::untracked(&s.nav).index());
        let settings_open = s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open());
        Box::new(ModalOrigin { origin, route, nav_index, settings_open })
    }

    pub(super) struct ModalOrigin { pub(super) origin: ActionOrigin, route: Route, nav_index: usize, settings_open: bool }

    impl ModalOrigin {
        pub(super) fn origin_valid(&self, s: &App, tracked: bool) -> bool {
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
        pub(super) schedule_poll: Option<Waker>, app_waker: Option<Waker>, wake_gate: Arc<WakeGate>,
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
    pub(super) fn close_suggest(s: &mut App, want_ctx: bool, want_dir: bool, tx: Option<&mut Tx>) {
        let close_ctx = want_ctx && s.kernel.slots.try_untracked(&SUGGEST).is_some_and(|sg| sg.state.context().is_some());
        let close_dir = want_dir && has_directory_open(s);
        if !close_ctx && !close_dir { return; }
        if let Some(tx) = tx { s.suggest(machine::Event::Close, tx); }
        else if s.kernel.slots.contains(&SUGGEST) { machine::step(&mut s.kernel.slots.get_mut(&SUGGEST).state, machine::Event::Close); }
    }
    fn close_suggest_if_dropped(s: &mut App, dropped: DropFlags, tx: Option<&mut Tx>) {
        close_suggest(s, dropped.has_context(), dropped.has_directory(), tx);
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
        s.kernel.slots.try_untracked(&MENTIONS_SPLIT).is_some_and(|st| {
            st.phase.is_requested() || st.slot.is_loading() || st.slot.is_waiting_retry() || st.search.is_loading_or_pending()
        })
    }

    pub(super) fn is_open(s: &App) -> bool {
        let st = s.kernel.slots.get(&MENTIONS_SPLIT);
        if st.phase == LoadPhase::Initialized {
            let open = s.kernel.slots.get(&SUGGEST).state.context().is_some();
            if search_split::has_invalid_pending(s, st, true) { schedule_poll_now(s); }
            return open;
        }
        let ctx_valid = st.lazy.active_context().is_some_and(|ctx| ctx.origin_valid(s, true));
        let chip_valid = st.lazy.pending_chip_menu.as_ref().is_some_and(|m| m.is_valid(s, true));
        let dir_invalid = st.lazy.active_directory().is_some_and(|o| !directory_open(s, true) || !o.matches_foreground(s));
        if ctx_valid || chip_valid {
            if dir_invalid { schedule_poll_now(s); }
            return true;
        }
        if st.lazy.active_context().is_some() || st.lazy.pending_chip_menu.is_some() || dir_invalid { schedule_poll_now(s); }
        false
    }

    pub(super) fn setup_waker(s: &mut App, w: Waker) {
        let schedule = build_poll_waker(s, poll);
        let st = s.kernel.slots.get_or_default_mut_untracked(&MENTIONS_SPLIT);
        st.lazy.app_waker = Some(w);
        st.lazy.schedule_poll = Some(Arc::clone(&schedule));
        st.slot.set_waker(Arc::clone(&schedule));
        st.search.slot.set_waker(schedule);
    }

    pub(super) fn ensure_waker(s: &mut App) {
        if s.kernel.slots.try_untracked(&MENTIONS_SPLIT).is_some_and(|st| st.lazy.schedule_poll.is_some()) { return; }
        let schedule = build_poll_waker(s, poll);
        let waker = Tracked::untracked(&s.waker).clone();
        let st = s.kernel.slots.get_or_default_mut_untracked(&MENTIONS_SPLIT);
        if st.lazy.app_waker.is_none() { st.lazy.app_waker = waker; }
        st.lazy.schedule_poll = Some(Arc::clone(&schedule));
        st.slot.set_waker(Arc::clone(&schedule));
        st.search.slot.set_waker(schedule);
    }

    pub(super) fn schedule_poll_now(s: &App) {
        if let Some(schedule) = s.kernel.slots.try_untracked(&MENTIONS_SPLIT).and_then(|st| st.lazy.schedule_poll.clone()) {
            schedule();
        } else {
            s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll(app, tx); }));
        }
    }

    fn sync_wake_timer(s: &App, now: f64) {
        let Some(st) = s.kernel.slots.try_untracked(&MENTIONS_SPLIT) else { return };
        let Some(due) = st.slot.next_wake_at().filter(|d| d.is_finite()) else { st.lazy.wake_gate.disarm(); return };
        if let Some(schedule) = st.lazy.schedule_poll.as_ref() {
            arm_deadline(&st.lazy.wake_gate, schedule, Some(due), now);
        }
    }

    fn request_load(s: &mut App, tx: &mut Tx) {
        ensure_waker(s);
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
        let non_empty = context_query_non_empty(s, false);
        let (already_valid, prev_stale) = s.kernel.slots.try_untracked(&MENTIONS_SPLIT).map_or((false, false), |st| {
            (st.lazy.active_context().is_some_and(|ctx| ctx.origin_valid(s, false)), is_slot_stale(st))
        });
        if already_valid {
            if non_empty && !prev_stale { search_split::on_context_open(s, tx); } else if !non_empty { search_split::cancel_context(s); }
            return;
        }
        let ctx = capture_context_origin(s);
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
        if non_empty && !is_stale { search_split::on_context_open(s, tx); }
    }

    fn clear_flags(s: &mut App, flags: DropFlags) {
        if s.kernel.slots.try_get_mut_untracked(&MENTIONS_SPLIT).is_some_and(|st| drop_invalid(st, flags).any()) {
            s.kernel.slots.touch(&MENTIONS_SPLIT);
        }
    }
    pub(in super::super) fn cancel_context(s: &mut App) {
        clear_flags(s, DropFlags { pending_context: true, stale_context: true, ..Default::default() });
        search_split::cancel_context(s);
    }

    pub(in super::super) fn on_directory_open(s: &mut App, tx: &mut Tx) {
        if !composer_visible(s, false) {
            close_suggest_if_dropped(s, DropFlags { pending_directory: true, ..Default::default() }, Some(tx));
            cancel_directory(s);
            return;
        }
        let (already_valid, prev_stale) = s.kernel.slots.try_untracked(&MENTIONS_SPLIT).map_or((false, false), |st| {
            let _paused = Paused::new();
            (st.lazy.active_directory().is_some_and(|origin| origin.matches_foreground(s)), is_slot_stale(st))
        });
        if already_valid {
            if !prev_stale { search_split::on_directory_open(s, tx); }
            return;
        }
        let origin = Box::new(capture_origin(s));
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
        if !is_stale { search_split::on_directory_open(s, tx); }
    }

    pub(in super::super) fn cancel_directory(s: &mut App) {
        clear_flags(s, DropFlags { pending_directory: true, stale_directory: true, ..Default::default() });
        search_split::cancel_directory(s);
    }

    pub(in super::super) fn request_chip_menu(s: &mut App, id: &str, press: PointerPress, tx: &mut Tx, from_composer: bool) {
        let visible = if from_composer { composer_visible(s, false) } else { timeline_visible(s, false) };
        if !visible { return; }
        let origin = Box::new(capture_origin(s));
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
        search_split::forget_server(s, key);
    }

    pub(in super::super) fn dismiss_overlay(s: &mut App, tx: &mut Tx) {
        let all = DropFlags { pending_context: true, stale_context: true, pending_directory: true, stale_directory: true, pending_chip_menu: true };
        let dropped = s.kernel.slots.try_get_mut_untracked(&MENTIONS_SPLIT).map_or_else(DropFlags::default, |st| drop_invalid(st, all));
        if dropped.any() { s.kernel.slots.touch(&MENTIONS_SPLIT); }
        close_suggest_if_dropped(s, dropped, Some(tx));
        search_split::dismiss_overlay(s, tx);
    }

    pub(in super::super) fn overlay_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if ev.key != Key::Escape { return false; }
        if ready_module(s).is_some() { return search_split::overlay_key(s, tx); }
        let (any_pending, any_valid) = s.kernel.slots.try_untracked(&MENTIONS_SPLIT).map_or((false, false), |st| {
            let pending = st.lazy.active_context().is_some() || st.lazy.active_directory().is_some() || st.lazy.pending_chip_menu.is_some();
            let valid = st.lazy.active_context().is_some_and(|c| c.origin_valid(s, false))
                || st.lazy.active_directory().is_some_and(|o| directory_open(s, false) && o.matches_foreground(s))
                || st.lazy.pending_chip_menu.as_ref().is_some_and(|m| m.is_valid(s, false));
            (pending, valid)
        });
        if !any_pending { return false; }
        let consume = any_valid && !s.popup.is_open() && s.kernel.overlays.top().is_none();
        if consume { tx.instant(); }
        dismiss_overlay(s, tx);
        consume
    }

    pub(super) fn dismiss_context(s: &mut App, tx: &mut Tx) { s.suggest(machine::Event::Close, tx); cancel_context(s); }
    fn retry_context(s: &mut App, tx: &mut Tx) {
        let valid = s.kernel.slots.try_untracked(&MENTIONS_SPLIT)
            .and_then(|st| st.lazy.pending_context.as_ref()).is_some_and(|p| p.ctx.origin_valid(s, false));
        if valid { request_load(s, tx); } else { dismiss_context(s, tx); }
    }

    fn compute_drop_flags(s: &App, st: &MentionsSplit) -> DropFlags {
        let dir_open = directory_open(s, false);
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
        let search_changed = search_split::poll(s, tx);
        let mentions_changed = poll_mentions(s, tx);
        search_changed || mentions_changed
    }

    fn poll_mentions(s: &mut App, tx: &mut Tx) -> bool {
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
                    if origin.matches_foreground(s) && directory_open(s, false) { need_refresh = true; }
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

    pub(super) fn render_pending_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
        let split = s.kernel.slots.get(&MENTIONS_SPLIT);
        let (has_ctx, has_chip) = (split.lazy.active_context().is_some(), split.lazy.pending_chip_menu.is_some());
        if !has_ctx && !has_chip { return Vec::new(); }
        let ctx_valid = split.lazy.active_context().is_some_and(|ctx| ctx.origin_valid(s, true));
        let chip_valid = split.lazy.pending_chip_menu.as_ref().is_some_and(|m| m.is_valid(s, true));
        let dir_invalid = split.lazy.active_directory().is_some_and(|o| !directory_open(s, true) || !o.matches_foreground(s));
        if (has_ctx && !ctx_valid) || (has_chip && !chip_valid) || dir_invalid || split.slot.value().is_some() { schedule_poll_now(s); }
        if !ctx_valid && !chip_valid { return Vec::new(); }
        if !ctx_valid { return vec![search_split::dismiss_scrim("mentions-chip-menu-dismiss")]; }
        search_split::render_slot_overlay(s, cx, &split.slot, "mentions-split-region", "mentions-split-dismiss", retry_context)
    }
}
