//! Dedicated lazy WebAssembly code-splitting boundary (`#[rune::split("mentions_search")]`) for
//! live mention search, the deduplicated session index, `fuzzysort`/`query`, streaming catalog
//! decoders, `/cd` directory completion, and `search_unicode` (`request_unicode_ops`).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit `-Dev` web builds bind `opencode_feature_mentions` directly inside `super::build_module`
//! and install `index::install_items_hook` eagerly before Frame 0 on unsplit `wasm32`.
//! Per-window state lives inside [`MENTIONS_SPLIT`] and reuses its `App::deliverer()`-backed poll
//! waker (`0` new `App` fields, `0` extra `StateSlots`, `0` explicitly declared `WakeKey`s).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::rc::Rc;
use std::sync::Arc;

use opencode_feature_mentions::{Item, Kind, MentionsHost, directory};
use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use rune::lazy::{LazyError, LazyView};
use rune::split::{SplitError, SplitSlot, slot};
use rune::tracked::Paused;
use rune::{Cx, El, PointerPress, Tracked, Transition, Tx, col, el, row, text};
use rune_kit::ButtonVariant;

use super::lazy::{SURFACE_NAME, close_suggest, dismiss_pending, ensure_waker, schedule_poll_now};
use super::super::composer_visible;
use super::{MENTIONS_SPLIT, MentionsSplit};
use crate::palette::{Elevate as _, Pal, kit};
use crate::suggestions::SUGGEST;
use crate::surfaces::split::{
    ActionOrigin, LoadPhase, WakeGate, arm_deadline, reload_browser_page, skeleton_bar,
    slot_failed_stale, toast_load_failure, wake_app,
};
use crate::{App, Route, Source, widgets};

pub(super) fn source_matches_origin(s: &App, origin: &ActionOrigin) -> bool {
    matches!(&*s.source, Source::Live { .. }) == origin.server.is_some()
        && origin.server.as_ref().is_none_or(|k| crate::servers::runtime::same_peer_key(k, crate::servers::runtime::active(s)))
}

fn draft_dir_matches(s: &App, expected: Option<&str>) -> bool {
    matches!(&*s.route, Route::Draft(_)).then(|| s.draft_dir()) == expected
}

pub(super) fn has_directory_open(s: &App) -> bool {
    s.kernel.slots.try_untracked(&SUGGEST).is_some_and(|sg| sg.state.directory().is_some())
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

pub(super) fn context_needs_search(s: &App) -> bool {
    let _paused = Paused::new();
    let Some(list) = s.kernel.slots.try_untracked(&SUGGEST).and_then(|sg| sg.state.context()) else { return false };
    if !list.query.is_empty() { return true; }
    if !matches!(&*s.source, Source::Live { .. }) { return false; }
    let Some(m) = s.kernel.slots.try_untracked(&super::super::MENTIONS) else { return true };
    let server = crate::servers::runtime::active(s);
    let dir = super::super::composer_dir(s).unwrap_or("");
    opencode_feature_mentions::search::needs_empty_discovery(m, server, dir, crate::servers::runtime::same_peer_key)
}

pub(super) fn capture_origin(s: &mut App) -> ActionOrigin {
    // Flush any same-tick route move before capturing `ActionOrigin::nav_index`.
    s.sync_history();
    let _paused = Paused::new();
    ActionOrigin::capture(s)
}

/// Captures [`ActionOrigin`] alongside the active draft's folder (`Route::Draft` only) because
/// changing the draft directory leaves `Route` and `nav` unchanged.
pub(super) struct DirOrigin { pub(super) origin: ActionOrigin, draft_dir: Option<String> }

impl DirOrigin {
    pub(super) fn is_valid(&self, s: &App, tracked: bool) -> bool {
        let check = || {
            self.origin.token_alive()
                && directory_open(s, tracked)
                && self.origin.matches_foreground(s)
                && source_matches_origin(s, &self.origin)
                && draft_dir_matches(s, self.draft_dir.as_deref())
        };
        if tracked { check() } else { let _paused = Paused::new(); check() }
    }
}

pub(super) fn capture_dir_origin(s: &mut App) -> Box<DirOrigin> {
    let origin = capture_origin(s);
    let _paused = Paused::new();
    let draft_dir = matches!(&*s.route, Route::Draft(_)).then(|| s.draft_dir().to_owned());
    Box::new(DirOrigin { origin, draft_dir })
}

pub(super) struct ModalOrigin { pub(super) origin: ActionOrigin, route: Route, nav_index: usize, settings_open: bool, draft_dir: Option<String> }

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
        let draft_ok = if tracked { draft_dir_matches(s, self.draft_dir.as_deref()) } else { let _paused = Paused::new(); draft_dir_matches(s, self.draft_dir.as_deref()) };
        draft_ok && composer_visible(s, tracked) && (!tracked || source_matches_origin(s, &self.origin))
    }
}

pub(super) fn capture_context_origin(s: &mut App) -> Box<ModalOrigin> {
    let origin = capture_origin(s);
    let _paused = Paused::new();
    let (route, nav_index) = (Tracked::untracked(&s.route).clone(), Tracked::untracked(&s.nav).index());
    let settings_open = s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open());
    let draft_dir = matches!(&route, Route::Draft(_)).then(|| s.draft_dir().to_owned());
    Box::new(ModalOrigin { origin, route, nav_index, settings_open, draft_dir })
}

#[derive(Clone, Copy)]
pub(super) enum OverlayKind { Mentions, Directory }

/// `Copy` vtable of bare `&dyn MentionsHost` function pointers returned across
/// `#[rune::split("mentions_search")]`, keeping the sole `<App as MentionsHost>` vtable inside
/// `mentions.wasm`.
#[derive(Clone, Copy)]
pub(super) struct MentionsSearchModule {
    pub(super) mention_items_shared: fn(&dyn MentionsHost) -> Rc<[Item]>,
    pub(super) mention_items: fn(&dyn MentionsHost) -> Vec<Item>,
    pub(super) pick: fn(&mut dyn MentionsHost, &str),
    pub(super) sync_search: fn(&mut dyn MentionsHost, &mut Tx),
    pub(super) poll: fn(&mut dyn MentionsHost, &mut Tx) -> bool,
    pub(super) directory_sync: fn(&mut dyn MentionsHost, Option<&str>, &mut Tx),
    pub(super) directory_poll: fn(&mut dyn MentionsHost, &mut Tx) -> bool,
    pub(super) directory_paths: fn(&dyn MentionsHost) -> Vec<String>,
    pub(super) directory_stale: fn(&dyn MentionsHost, &str) -> bool,
    pub(super) directory_close: fn(&mut dyn MentionsHost),
}

fn build_module() -> MentionsSearchModule {
    MentionsSearchModule {
        mention_items_shared: opencode_feature_mentions::mention_items_shared,
        mention_items: opencode_feature_mentions::mention_items,
        pick: opencode_feature_mentions::pick,
        sync_search: opencode_feature_mentions::sync_search,
        poll: opencode_feature_mentions::poll,
        directory_sync: directory::sync,
        directory_poll: directory::poll,
        directory_paths: directory::paths,
        directory_stale: directory::stale,
        directory_close: directory::close,
    }
}

// `#[rune::split]` splices the body block into `async move { $block }` for both the native wrapper
// and the generated `const _: ()` wasm32 export (without forwarding outer `fn` attributes there).
#[allow(unused_braces)]
mod loader {
    use super::{MentionsSearchModule, build_module};

    #[rune::split("mentions_search")]
    pub(super) async fn load_mentions_search_module() -> MentionsSearchModule {
        crate::workspace::search::unicode_split::request_unicode_ops();
        build_module()
    }
}

/// Inserts a picked bare-`@` mention before `mentions_search` loads. Referenced solely from
/// `super::build_module` so it stays in `mentions.wasm` without pulling in `mention_items_shared`.
pub(super) fn pick_empty(s: &mut App, key: &str) {
    let item = opencode_feature_mentions::index::empty_items_shared(s)
        .iter()
        .find(|i| i.key == key)
        .cloned();
    let item = match item {
        Some(found) => found,
        None => match opencode_feature_mentions::shown_mention(s, key) {
            Some(found) => found,
            None => return,
        },
    };
    let composer = <App as MentionsHost>::composer_mut(s);
    let caret = composer.focus.min(composer.text.len());
    let pills: Vec<_> = composer.pills().map(|(r, _)| r).collect();
    let at = composer.text[..caret]
        .rmatch_indices('@')
        .map(|(i, _)| i)
        .find(|i| !pills.iter().any(|r| r.start <= *i && *i < r.end))
        .unwrap_or(caret);
    if item.kind == Kind::Attachment
        && let Some(att_id) = item.key.strip_prefix("attachment:")
    {
        opencode_feature_mentions::insert_attachment_mention(composer, att_id, &item.label, Some(at..caret));
    } else if item.key.starts_with("plugin:") {
        composer.set_selection(at, caret);
        composer.insert(&item.content);
        composer.insert(" ");
    } else {
        composer.replace_with_pill(at..caret, item.key.clone(), &item.content);
        composer.insert(" ");
    }
    <App as MentionsHost>::on_mention_inserted(s, &item);
}

/// Per-window loader slot and deferred search state stored inside [`MENTIONS_SPLIT`].
pub(super) struct SearchSplit {
    pub(super) slot: SplitSlot<MentionsSearchModule>,
    phase: LoadPhase,
    wake_gate: Arc<WakeGate>,
    pending_context: Option<Box<ModalOrigin>>,
    stale_context: Option<Box<ModalOrigin>>,
    pending_directory: Option<Box<DirOrigin>>,
    stale_directory: Option<Box<DirOrigin>>,
    explicit_request: bool,
    failure_toast_shown: bool,
}

impl Default for SearchSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_mentions_search_module),
            phase: LoadPhase::Idle,
            wake_gate: Arc::default(),
            pending_context: None,
            stale_context: None,
            pending_directory: None,
            stale_directory: None,
            explicit_request: false,
            failure_toast_shown: false,
        }
    }
}

// `apps/web` never calls `scheduler.run_close`; disarm deadline timers and detach the slot waker.
impl Drop for SearchSplit {
    fn drop(&mut self) {
        self.wake_gate.disarm();
        self.slot.clear_waker();
    }
}

impl SearchSplit {
    #[inline]
    pub(super) fn is_loading_or_pending(&self) -> bool {
        self.phase.is_requested() || self.slot.is_loading() || self.slot.is_waiting_retry()
    }
    fn active_context(&self) -> Option<&ModalOrigin> {
        self.pending_context.as_deref().or(self.stale_context.as_deref())
    }
    fn active_directory(&self) -> Option<&DirOrigin> {
        self.pending_directory.as_deref().or(self.stale_directory.as_deref())
    }
    fn has_replayable_pending(&self) -> bool {
        self.pending_context.is_some() || self.pending_directory.is_some()
    }
    fn is_stale(&self) -> bool {
        matches!(self.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&self.slot) == Some(true)
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Pending { loading: bool },
    Failed { stale: bool, show_toast: bool },
    Ready { became_ready: bool },
}

#[derive(Clone, Copy, Default)]
struct Drops {
    pending_ctx: bool,
    stale_ctx: bool,
    pending_dir: bool,
    stale_dir: bool,
}

impl Drops {
    fn any(self) -> bool { self.pending_ctx || self.stale_ctx || self.pending_dir || self.stale_dir }
    fn has_ctx(self) -> bool { self.pending_ctx || self.stale_ctx }
    fn has_dir(self) -> bool { self.pending_dir || self.stale_dir }
}

// Keep `MentionsSearchModule` and pending payloads outside `Outcome` to avoid `large_enum_variant`.
struct PollStep {
    changed: bool,
    dropped: Drops,
    outcome: Outcome,
    module: Option<MentionsSearchModule>,
    pending_context: Option<Box<ModalOrigin>>,
    pending_directory: Option<Box<DirOrigin>>,
}

fn empty_step(changed: bool, dropped: Drops, outcome: Outcome) -> PollStep {
    PollStep { changed, dropped, outcome, module: None, pending_context: None, pending_directory: None }
}

fn restore_phase_if_idle(sr: &mut SearchSplit) {
    if sr.has_replayable_pending() { return; }
    sr.explicit_request = false;
    if sr.phase.is_requested() && !sr.slot.is_loading() && !sr.slot.is_waiting_retry() {
        sr.phase = match slot_failed_stale(&sr.slot) {
            Some(stale) => LoadPhase::Failed { stale },
            None => LoadPhase::Idle,
        };
    }
}

fn drive_requested(sr: &mut SearchSplit, tx: &mut Tx) -> bool {
    let LoadPhase::Requested { retry } = sr.phase else { return false };
    if sr.slot.is_idle() {
        sr.phase = LoadPhase::Requested { retry: false };
        return sr.slot.load(tx);
    }
    if retry && slot_failed_stale(&sr.slot) == Some(false) {
        sr.phase = LoadPhase::Requested { retry: false };
        return sr.slot.retry(tx);
    }
    false
}

fn mark_stale(sr: &mut SearchSplit) -> bool {
    let was_stale = matches!(sr.phase, LoadPhase::Failed { stale: true });
    sr.phase = LoadPhase::Failed { stale: true };
    sr.explicit_request = false;
    sr.wake_gate.disarm();
    let moved_ctx = match sr.pending_context.take() {
        Some(ctx) => { sr.stale_context = Some(ctx); true }
        None => false,
    };
    let moved_dir = match sr.pending_directory.take() {
        Some(dir) => { sr.stale_directory = Some(dir); true }
        None => false,
    };
    !was_stale || moved_ctx || moved_dir
}

fn drop_invalid(sr: &mut SearchSplit, flags: Drops) -> Drops {
    let dropped = Drops {
        pending_ctx: flags.pending_ctx && sr.pending_context.take().is_some(),
        stale_ctx: flags.stale_ctx && sr.stale_context.take().is_some(),
        pending_dir: flags.pending_dir && sr.pending_directory.take().is_some(),
        stale_dir: flags.stale_dir && sr.stale_directory.take().is_some(),
    };
    if dropped.any() { restore_phase_if_idle(sr); }
    dropped
}

fn clear_flags(s: &mut App, flags: Drops) {
    if s.kernel.slots.try_get_mut_untracked(&MENTIONS_SPLIT).is_some_and(|st| drop_invalid(&mut st.search, flags).any()) {
        s.kernel.slots.touch(&MENTIONS_SPLIT);
    }
}

fn sync_wake_timer(s: &App, now: f64) {
    let Some(st) = s.kernel.slots.try_untracked(&MENTIONS_SPLIT) else { return };
    let Some(due) = st.search.slot.next_wake_at().filter(|d| d.is_finite()) else {
        st.search.wake_gate.disarm();
        return;
    };
    if let Some(schedule) = st.lazy.schedule_poll.as_ref() {
        arm_deadline(&st.search.wake_gate, schedule, Some(due), now);
    }
}

fn finish_open(s: &mut App, is_stale: bool, tx: &mut Tx) {
    s.kernel.slots.touch(&MENTIONS_SPLIT);
    if is_stale { toast_load_failure(s, SURFACE_NAME, true); } else { request_load(s, tx); }
}

fn request_load(s: &mut App, tx: &mut Tx) {
    if ready_module(s).is_some() { return; }
    ensure_waker(s);
    let (changed, settled, became_stale) = {
        let sr = &mut s.kernel.slots.get_or_default_mut_untracked(&MENTIONS_SPLIT).search;
        let (mut changed, mut became_stale) = (false, false);
        if sr.is_stale() {
            became_stale = mark_stale(sr);
            changed |= became_stale;
        } else {
            sr.explicit_request = true;
            match sr.phase {
                LoadPhase::Idle => { sr.phase = LoadPhase::Requested { retry: false }; changed = true; }
                LoadPhase::Failed { stale: false } => {
                    sr.failure_toast_shown = false;
                    sr.wake_gate.disarm();
                    sr.phase = LoadPhase::Requested { retry: true };
                    changed = true;
                }
                LoadPhase::Requested { .. } | LoadPhase::Initialized | LoadPhase::Failed { stale: true } => {}
            }
            changed |= drive_requested(sr, tx);
        }
        (changed, sr.slot.value().is_some() || sr.slot.is_failed(), became_stale)
    };
    if changed { s.kernel.slots.touch(&MENTIONS_SPLIT); }
    if became_stale { toast_load_failure(s, SURFACE_NAME, true); return; }
    if settled {
        let _polled = poll(s, tx);
    } else {
        sync_wake_timer(s, tx.clock());
        if changed { wake_app(s); }
    }
}

#[inline]
pub(super) fn ready_module(s: &App) -> Option<MentionsSearchModule> {
    let st = s.kernel.slots.try_untracked(&MENTIONS_SPLIT)?;
    (st.search.phase == LoadPhase::Initialized).then(|| st.search.slot.value().copied()).flatten()
}

#[inline]
pub(super) fn ready_tracked(s: &App) -> Option<MentionsSearchModule> {
    let st = s.kernel.slots.get(&MENTIONS_SPLIT);
    (st.search.phase == LoadPhase::Initialized).then(|| st.search.slot.value().copied()).flatten()
}

/// Returns `(has_valid_directory_pending, needs_poll)` while `mentions_search` is unloaded.
pub(super) fn pending_status(s: &App, st: &MentionsSplit, tracked: bool) -> (bool, bool) {
    if st.search.phase == LoadPhase::Initialized { return (false, false); }
    let ctx_invalid = st.search.active_context().is_some_and(|ctx| !ctx.origin_valid(s, tracked));
    let dir_active = st.search.active_directory().is_some();
    let dir_valid = st.search.active_directory().is_some_and(|o| o.is_valid(s, tracked));
    (dir_valid, ctx_invalid || (dir_active && !dir_valid) || st.search.slot.value().is_some())
}

pub(super) fn sync_unloaded(s: &mut App, tx: &mut Tx) {
    if context_needs_search(s) { on_context_open(s, tx); } else { cancel_context(s); }
}

pub(super) fn directory_sync_unloaded(s: &mut App, query: Option<&str>, tx: &mut Tx) {
    match query {
        Some(_) => on_directory_open(s, tx),
        None => cancel_directory(s),
    }
}

pub(super) fn directory_close_unloaded(s: &mut App) {
    cancel_directory(s);
    if s.kernel.slots.try_untracked(&SUGGEST).is_none_or(|sg| sg.state.context().is_none()) {
        cancel_context(s);
    }
}

pub(super) fn on_context_open(s: &mut App, tx: &mut Tx) {
    if ready_module(s).is_some() { return; }
    if !composer_visible(s, false) {
        close_suggest(s, true, false, Some(tx));
        cancel_context(s);
        return;
    }
    let already_valid = s.kernel.slots.try_untracked(&MENTIONS_SPLIT)
        .and_then(|st| st.search.active_context())
        .is_some_and(|ctx| ctx.origin_valid(s, false));
    if already_valid { return; }
    let ctx = capture_context_origin(s);
    let is_stale = {
        let sr = &mut s.kernel.slots.get_or_default_mut_untracked(&MENTIONS_SPLIT).search;
        let stale = sr.is_stale();
        sr.pending_context = None;
        sr.stale_context = None;
        if stale { sr.stale_context = Some(ctx); mark_stale(sr); } else { sr.pending_context = Some(ctx); }
        stale
    };
    finish_open(s, is_stale, tx);
}

pub(super) fn cancel_context(s: &mut App) {
    clear_flags(s, Drops { pending_ctx: true, stale_ctx: true, ..Default::default() });
}

pub(super) fn on_directory_open(s: &mut App, tx: &mut Tx) {
    if ready_module(s).is_some() { return; }
    if !composer_visible(s, false) {
        close_suggest(s, false, true, Some(tx));
        cancel_directory(s);
        return;
    }
    let (already_valid, retryable) = match s.kernel.slots.try_untracked(&MENTIONS_SPLIT) {
        None => (false, false),
        Some(st) => (
            st.search.active_directory().is_some_and(|origin| origin.is_valid(s, false)),
            matches!(st.search.phase, LoadPhase::Failed { stale: false }),
        ),
    };
    if already_valid {
        if retryable { request_load(s, tx); }
        return;
    }
    let origin = capture_dir_origin(s);
    let is_stale = {
        let sr = &mut s.kernel.slots.get_or_default_mut_untracked(&MENTIONS_SPLIT).search;
        let stale = sr.is_stale();
        sr.pending_directory = None;
        sr.stale_directory = None;
        if stale { sr.stale_directory = Some(origin); mark_stale(sr); } else { sr.pending_directory = Some(origin); }
        stale
    };
    finish_open(s, is_stale, tx);
}

pub(super) fn cancel_directory(s: &mut App) {
    clear_flags(s, Drops { pending_dir: true, stale_dir: true, ..Default::default() });
}

pub(super) fn forget_server(s: &mut App, key: &ServerKey) {
    let dropped = match s.kernel.slots.try_get_mut_untracked(&MENTIONS_SPLIT) {
        None => return,
        Some(st) => {
            let sr = &mut st.search;
            let flags = Drops {
                pending_ctx: sr.pending_context.as_ref().is_some_and(|c| c.origin.belongs_to_server(key)),
                stale_ctx: sr.stale_context.as_ref().is_some_and(|c| c.origin.belongs_to_server(key)),
                pending_dir: sr.pending_directory.as_deref().is_some_and(|o| o.origin.belongs_to_server(key)),
                stale_dir: sr.stale_directory.as_deref().is_some_and(|o| o.origin.belongs_to_server(key)),
            };
            drop_invalid(sr, flags)
        }
    };
    if dropped.any() { s.kernel.slots.touch(&MENTIONS_SPLIT); }
    close_suggest(s, dropped.has_ctx(), dropped.has_dir(), None);
}

pub(super) fn dismiss_overlay(s: &mut App, tx: &mut Tx) {
    let all = Drops { pending_ctx: true, stale_ctx: true, pending_dir: true, stale_dir: true };
    let dropped = match s.kernel.slots.try_get_mut_untracked(&MENTIONS_SPLIT) {
        Some(st) => drop_invalid(&mut st.search, all),
        None => Drops::default(),
    };
    if dropped.any() { s.kernel.slots.touch(&MENTIONS_SPLIT); }
    close_suggest(s, dropped.has_ctx(), dropped.has_dir(), Some(tx));
}

pub(super) fn overlay_key(s: &mut App, tx: &mut Tx) -> bool {
    let (any_pending, any_valid) = match s.kernel.slots.try_untracked(&MENTIONS_SPLIT) {
        None => (false, false),
        Some(st) => {
            if st.search.phase == LoadPhase::Initialized { return false; }
            let pending = st.search.active_context().is_some() || st.search.active_directory().is_some();
            let valid = st.search.active_context().is_some_and(|c| c.origin_valid(s, false))
                || st.search.active_directory().is_some_and(|o| o.is_valid(s, false));
            (pending, valid)
        }
    };
    if !any_pending { return false; }
    let consume = any_valid && !s.popup.is_open() && s.kernel.overlays.top().is_none();
    if consume { tx.instant(); }
    dismiss_overlay(s, tx);
    consume
}

fn retry_pending(s: &mut App, tx: &mut Tx) {
    let valid = s.kernel.slots.try_untracked(&MENTIONS_SPLIT).is_some_and(|st| {
        st.search.pending_context.as_ref().is_some_and(|ctx| ctx.origin_valid(s, false) && context_needs_search(s))
            || st.search.pending_directory.as_deref().is_some_and(|o| o.is_valid(s, false))
    });
    if valid { request_load(s, tx); } else { dismiss_pending(s, tx); }
}

fn compute_drop_flags(s: &App, sr: &SearchSplit) -> Drops {
    Drops {
        pending_ctx: sr.pending_context.as_ref().is_some_and(|c| !c.origin_valid(s, false)),
        stale_ctx: sr.stale_context.as_ref().is_some_and(|c| !c.origin_valid(s, false)),
        pending_dir: sr.pending_directory.as_deref().is_some_and(|o| !o.is_valid(s, false)),
        stale_dir: sr.stale_directory.as_deref().is_some_and(|o| !o.is_valid(s, false)),
    }
}

fn step_slot(s: &mut App, drops: Drops, tx: &mut Tx) -> PollStep {
    let sr = &mut s.kernel.slots.get_or_default_mut_untracked(&MENTIONS_SPLIT).search;
    let dropped = drop_invalid(sr, drops);
    let mut changed = dropped.any();
    if !sr.has_replayable_pending() && sr.slot.is_waiting_retry() {
        sr.wake_gate.disarm();
        changed |= sr.slot.reset(tx);
        restore_phase_if_idle(sr);
        return empty_step(changed, dropped, Outcome::Pending { loading: false });
    }
    changed |= drive_requested(sr, tx);
    changed |= sr.slot.poll(tx);
    if let Some(module) = sr.slot.value().copied() {
        let became_ready = sr.phase != LoadPhase::Initialized;
        if became_ready {
            sr.phase = LoadPhase::Initialized;
            sr.explicit_request = false;
            sr.failure_toast_shown = false;
            sr.wake_gate.disarm();
        }
        let pending_context = sr.pending_context.take();
        let pending_directory = sr.pending_directory.take();
        let dropped_stale = sr.stale_context.take().is_some() | sr.stale_directory.take().is_some();
        return PollStep {
            changed: changed || became_ready || pending_context.is_some() || pending_directory.is_some() || dropped_stale,
            dropped,
            outcome: Outcome::Ready { became_ready },
            module: Some(module),
            pending_context,
            pending_directory,
        };
    }
    if let Some(stale) = slot_failed_stale(&sr.slot) {
        sr.wake_gate.disarm();
        let had_valid_intent = sr.has_replayable_pending();
        let transitioned = !matches!(sr.phase, LoadPhase::Failed { stale: prev } if prev == stale);
        let show_toast = transitioned && had_valid_intent && sr.explicit_request && !sr.failure_toast_shown;
        let moved_stale = if stale { mark_stale(sr) } else { sr.phase = LoadPhase::Failed { stale: false }; false };
        sr.explicit_request = false;
        if transitioned { sr.failure_toast_shown |= show_toast; }
        return empty_step(changed || moved_stale || transitioned, dropped, Outcome::Failed { stale, show_toast });
    }
    let loading = sr.slot.is_loading() || sr.slot.is_waiting_retry() || sr.slot.next_wake_at().is_some();
    empty_step(changed, dropped, Outcome::Pending { loading })
}

pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let Some((needs_step, drops)) = s.kernel.slots.try_untracked(&MENTIONS_SPLIT).map(|st| {
        let sr = &st.search;
        let needs = sr.is_loading_or_pending() || (sr.phase != LoadPhase::Initialized && sr.slot.value().is_some());
        (needs, compute_drop_flags(s, sr))
    }) else {
        return false;
    };
    if !needs_step {
        if !drops.any() { return false; }
        let dropped = match s.kernel.slots.try_get_mut_untracked(&MENTIONS_SPLIT) {
            Some(st) => drop_invalid(&mut st.search, drops),
            None => Drops::default(),
        };
        if dropped.any() { s.kernel.slots.touch(&MENTIONS_SPLIT); }
        close_suggest(s, dropped.has_ctx(), dropped.has_dir(), Some(tx));
        return dropped.any();
    }
    let step = step_slot(s, drops, tx);
    if step.changed { s.kernel.slots.touch(&MENTIONS_SPLIT); }
    close_suggest(s, step.dropped.has_ctx(), step.dropped.has_dir(), Some(tx));
    match step.outcome {
        Outcome::Pending { loading } => {
            if loading {
                sync_wake_timer(s, tx.clock());
            } else if let Some(st) = s.kernel.slots.try_untracked(&MENTIONS_SPLIT) {
                st.search.wake_gate.disarm();
            }
            step.changed
        }
        Outcome::Failed { stale, show_toast } => {
            if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
            step.changed
        }
        Outcome::Ready { became_ready } => {
            if became_ready {
                if let Some(module) = step.module {
                    opencode_feature_mentions::index::install_items_hook(module.mention_items_shared);
                }
                if s.kernel.slots.contains(&super::super::MENTIONS) {
                    s.kernel.slots.get_mut(&super::super::MENTIONS).invalidate_cache();
                }
            }
            if super::ready_module(s).is_none() { return step.changed || became_ready; }
            let (mut replayed, mut need_refresh, mut close_ctx, mut close_dir) = (false, false, false, false);
            if let Some(ctx) = step.pending_context {
                if ctx.origin_valid(s, false) {
                    if context_needs_search(s) { need_refresh = true; }
                } else {
                    close_ctx = true;
                }
            }
            if let Some(origin) = step.pending_directory {
                if origin.is_valid(s, false) { need_refresh = true; } else { close_dir = true; }
            }
            if close_ctx || close_dir {
                close_suggest(s, close_ctx, close_dir, Some(tx));
                replayed = true;
            }
            if need_refresh {
                s.refresh_suggestions(tx);
                replayed = true;
            }
            step.changed || became_ready || replayed
        }
    }
}

pub(super) fn dismiss_scrim(key: &'static str) -> El {
    el().key(key).a11y_hidden().absolute(0.0, 0.0).w_full().h_full()
        .focusable(false).press_focuses_below().hover_passes_below().transition(Transition::none())
        .on_background_press(|s: &mut App, tx: &mut Tx| { tx.instant(); super::lazy::dismiss_overlay(s, tx); })
        .on_secondary_press(|s: &mut App, _: PointerPress, tx: &mut Tx| { tx.instant(); super::lazy::dismiss_overlay(s, tx); })
}

fn skeleton(p: &Pal) -> El {
    col().key("mentions-split-skeleton").w_full().padding(10.0).gap(8.0)
        .child(skeleton_bar(p, 140.0, 12.0, 0.75)).child(skeleton_bar(p, 200.0, 10.0, 0.45)).child(skeleton_bar(p, 160.0, 10.0, 0.35))
}

fn failed(p: &Pal, err: &LazyError<SplitError>, kind: OverlayKind, on_retry: fn(&mut App, &mut Tx)) -> El {
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let (fail_title, stale_detail, surface) = match kind {
        OverlayKind::Mentions => ("Couldn't load mentions", "Reload the page to open mentions with the latest build.", SURFACE_NAME),
        OverlayKind::Directory => ("Couldn't load directories", "Reload the page to open directories with the latest build.", "Directories"),
    };
    let title = if stale { "A new version is available" } else { fail_title };
    let detail = if stale { stale_detail }
        else if matches!(err, LazyError::TimedOut) { "Loading timed out. Check your connection and try again." }
        else { "Check your connection and try again." };
    let k = &kit(p);
    let primary = if stale {
        widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(move |s: &mut App, tx: &mut Tx| { tx.instant(); if !reload_browser_page() { toast_load_failure(s, surface, true); } })
            .build(k).key("mentions-split-reload")
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(move |s: &mut App, tx: &mut Tx| { tx.instant(); on_retry(s, tx); })
            .build(k).key("mentions-split-retry")
    };
    let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); dismiss_pending(s, tx); })
        .build(k).key("mentions-split-close");
    col().key("mentions-split-failed").w_full().padding(12.0).gap(8.0)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(2.0).child(primary).child(close))
}

pub(super) fn render_slot_overlay<T>(
    s: &App, cx: &Cx<App>, slot_ref: &SplitSlot<T>, kind: OverlayKind, is_search: bool, on_retry: fn(&mut App, &mut Tx),
) -> Vec<El> {
    let (title, frame_key, region_key, scrim_key) = match (kind, is_search) {
        (OverlayKind::Mentions, false) => (t!("rune.composer.mentions"), "mentions", "mentions-split-region", "mentions-split-dismiss"),
        (OverlayKind::Mentions, true) => (t!("rune.composer.mentions"), "mentions", "mentions-search-split-region", "mentions-search-split-dismiss"),
        (OverlayKind::Directory, false) => (t!("rune.composer.directories"), "directory", "directory-split-region", "directory-split-dismiss"),
        (OverlayKind::Directory, true) => (t!("rune.composer.directories"), "directory", "directory-search-split-region", "directory-search-split-dismiss"),
    };
    let width = cx
        .layout_with("composer", |r| if r[2].is_finite() && r[2] > 0.0 { r[2].round().to_bits() } else { 0 })
        .map_or(0.0, f32::from_bits);
    let p = &crate::palette::pal(s.dark(cx));
    let body = LazyView::new(slot_ref)
        .region(region_key, title).region_role("group")
        .placeholder(|| skeleton(p)).failed(|err| failed(p, err, kind, on_retry)).ready(|_| skeleton(p))
        .finish().w_full();
    let frame = col()
        .elevate(p.raised).key(frame_key).radius(10.0).fill(opencode_ui::style::composer_fill(p))
        .role("listbox").label(title).above("composer", 8.0)
        .w(if width > 0.0 { width } else { 280.0 }).clip_soft(0.0).transition(Transition::none())
        .preserve_focus_on_press(true).on_press(|_: &mut App| {}).child(body);
    vec![dismiss_scrim(scrim_key), frame]
}

pub(super) fn render_pending_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
    let split = s.kernel.slots.get(&MENTIONS_SPLIT);
    let (has_ctx, has_dir) = (split.search.active_context().is_some(), split.search.active_directory().is_some());
    let ctx_valid = split.search.active_context().is_some_and(|ctx| ctx.origin_valid(s, true));
    let dir_valid = split.search.active_directory().is_some_and(|o| o.is_valid(s, true));
    if (has_ctx && !ctx_valid) || (has_dir && !dir_valid) || split.search.slot.value().is_some() { schedule_poll_now(s); }
    if ctx_valid && context_query_non_empty(s, true) { return render_slot_overlay(s, cx, &split.search.slot, OverlayKind::Mentions, true, retry_pending); }
    if dir_valid { return render_slot_overlay(s, cx, &split.search.slot, OverlayKind::Directory, true, retry_pending); }
    Vec::new()
}
