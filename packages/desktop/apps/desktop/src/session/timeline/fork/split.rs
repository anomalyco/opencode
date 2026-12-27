//! Lazy WebAssembly code-splitting boundary (`#[rune::split("history")]`) for
//! `opencode-feature-history` (`Fork`, `Jump to message`, `Rewind`, and `MessageNav`).
//!
//! Lightweight state slots (`FORK`, `JUMP`, `MESSAGE_NAV`, `REWIND`), overlay ID constants,
//! `SavedDraft` / `UndoRewind`, and the synchronous user-bubble hover trigger / message context
//! menu stay in `main.wasm` (matching `CONNECT` and `SETTINGS_SCREEN`/`SETTINGS_PAGES` so existing
//! `StateSlots::get` / `untracked` / `version` readers across `shell/view`, `find`, `plugin_host`,
//! `type_to_compose`, and `slash` stay valid without cross-file churn). Modal views, keyboard
//! navigation, history loading, fork execution, and rewind rollback machines sit behind
//! `#[rune::split("history")]`. On native desktop and unsplit `-Dev` web builds, [`ready_module`]
//! returns the eagerly built `Copy` vtable synchronously in zero frames.

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_history::fork::FORK_OVERLAY_ID;
use opencode_feature_history::fork::{self, ForkState};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_history::message_nav::JUMP_OVERLAY_ID;
use opencode_feature_history::message_nav::{self, JumpState, MessageNav};
use opencode_feature_history::rewind::{self, RewindState, UndoRewind};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_i18n::t;
use opencode_kernel::Slot;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_kernel::{AppEnv, AppOverlays};
use opencode_kit::model::SessionInfo;
use opencode_kit::wire_error::WireError;
use opencode_ui::popup::Menu;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::lazy::{LazyError, LazyView};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::split::SplitError;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, KeyEvent, Tx, Waker};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::{col, el, row, text};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune_kit::ButtonVariant;
use serde_json::Value;
use session_view::palette::Pal;

use super::FORK;
use crate::App;
use crate::message_nav::{JUMP, MESSAGE_NAV};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::palette::kit;
use crate::rewind::REWIND;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::rewind::RewindGuard;
use crate::surfaces::split::LoadPhase;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::surfaces::split::{ActionOrigin, reload_browser_page, skeleton_bar, slot_failed_stale, toast_load_failure, wake_app};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::widgets::{self, DialogKind, DialogSize, Fit};

/// Per-window split slot and pending-request state for the `history` Wasm chunk (`0` new `App` fields).
pub(crate) static HISTORY_SPLIT: Slot<HistorySplit> = Slot::new_untracked_mut();

/// Modal dialog overlays hosted inside the `history` split chunk.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryOverlay { Fork, Jump }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
struct OverlayMeta {
    id: &'static str, modal: &'static str, card: &'static str, region: &'static str,
    skeleton: &'static str, failed: &'static str, retry: &'static str, reload: &'static str,
    close: &'static str, noun: &'static str,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
const FORK_META: OverlayMeta = OverlayMeta {
    id: FORK_OVERLAY_ID, modal: "fork-split-modal", card: "fork-split-card", region: "fork-split-region",
    skeleton: "fork-split-skeleton", failed: "fork-split-failed", retry: "fork-split-retry",
    reload: "fork-split-reload", close: "fork-split-close", noun: "fork dialog",
};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
const JUMP_META: OverlayMeta = OverlayMeta {
    id: JUMP_OVERLAY_ID, modal: "jump-split-modal", card: "jump-split-card", region: "jump-split-region",
    skeleton: "jump-split-skeleton", failed: "jump-split-failed", retry: "jump-split-retry",
    reload: "jump-split-reload", close: "jump-split-close", noun: "jump dialog",
};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl HistoryOverlay {
    const fn meta(self) -> &'static OverlayMeta {
        match self { Self::Fork => &FORK_META, Self::Jump => &JUMP_META }
    }
    fn title(self) -> &'static str {
        match self { Self::Fork => t!("command.session.fork"), Self::Jump => t!("dialog.jump.title") }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) enum PendingAction {
    OpenFork { restore_composer: bool },
    ForkFrom { session: String, message_id: String },
    CloneSession { session: String },
    OpenJump { restore_composer: bool },
    NavigateMessage { offset: i32 },
    UndoLast,
    RedoRevert,
    UndoRewind(UndoRewind),
    RewindTo { session: String, message_id: String },
    ToggleMessageMenu { session: String, message_id: String },
    RecallOnLimit { session: String, data: Value },
    RecallRecentLimit { session: String },
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl PendingAction {
    const fn modal(&self) -> Option<HistoryOverlay> {
        match self {
            Self::OpenFork { .. } => Some(HistoryOverlay::Fork),
            Self::OpenJump { .. } => Some(HistoryOverlay::Jump),
            _ => None,
        }
    }
    const fn restore_composer(&self) -> bool {
        match self {
            Self::OpenFork { restore_composer } | Self::OpenJump { restore_composer } => *restore_composer,
            _ => false,
        }
    }
    const fn is_background(&self) -> bool {
        matches!(self, Self::RecallOnLimit { .. } | Self::RecallRecentLimit { .. })
    }
    fn target_session(&self) -> Option<&str> {
        match self {
            Self::ForkFrom { session, .. } | Self::CloneSession { session }
            | Self::RewindTo { session, .. } | Self::ToggleMessageMenu { session, .. }
            | Self::RecallOnLimit { session, .. } | Self::RecallRecentLimit { session } => Some(session.as_str()),
            Self::UndoRewind(undo) => Some(undo.session.as_str()),
            _ => None,
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
struct PendingRequest { origin: ActionOrigin, action: PendingAction }

/// Keeps a Fork/Jump modal open on the Reload/Close card after `SplitError::Stale` clears `pending`.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
struct StaleModal { overlay: HistoryOverlay, origin: ActionOrigin }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl PendingRequest {
    fn is_still_valid(&self, s: &App) -> bool {
        let same_origin = if matches!(self.action, PendingAction::CloneSession { .. }) {
            // A clone from a session menu may finish loading after the route moved on; only the
            // server and the session it copies need to still be valid.
            self.origin.matches_server(s)
        } else {
            self.origin.matches_foreground(s)
        };
        same_origin && self.action.target_session().is_none_or(|sid| self.origin.matches_target_session(s, sid))
    }
}

/// `Copy` vtable of plain function pointers returned across `#[rune::split("history")]`.
#[derive(Clone, Copy)]
pub(crate) struct HistoryModule {
    pub(crate) init_state: fn(&mut App),
    pub(crate) fork_can_session: fn(&App) -> bool,
    pub(crate) fork_from: fn(&mut App, &str, &str, &mut Tx) -> bool,
    pub(crate) fork_clone: fn(&mut App, &str, &mut Tx) -> bool,
    pub(crate) fork_open: fn(&mut App, &mut Tx) -> bool,
    pub(crate) fork_close: fn(&mut App, bool),
    pub(crate) fork_key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) fork_settled: fn(&mut App, u32, Result<Option<SessionInfo>, WireError>, &mut Tx),
    pub(crate) fork_poll: fn(&mut App, &mut Tx) -> bool,
    pub(crate) fork_view: fn(&App, &Pal, &Cx<App>) -> [El; 2],
    pub(crate) nav_navigate: fn(&mut App, i32, &mut Tx),
    pub(crate) nav_jump_to: fn(&mut App, &str, &str, &mut Tx) -> bool,
    pub(crate) nav_poll: fn(&mut App, &mut Tx) -> bool,
    pub(crate) jump_open: fn(&mut App, &mut Tx) -> bool,
    pub(crate) jump_close: fn(&mut App, bool),
    pub(crate) jump_key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) jump_poll: fn(&mut App, &mut Tx) -> bool,
    pub(crate) jump_view: fn(&App, &Pal, &Cx<App>) -> [El; 2],
    pub(crate) rewind_visible_user_ids: fn(&App, &str) -> Vec<String>,
    pub(crate) rewind_can_undo: fn(&App) -> bool,
    pub(crate) rewind_can_redo: fn(&App) -> bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) rewind_to: fn(&mut App, &str, &str, &mut Tx),
    pub(crate) rewind_undo_last: fn(&mut App, &mut Tx) -> bool,
    pub(crate) rewind_redo_revert: fn(&mut App, &mut Tx) -> bool,
    pub(crate) rewind_undo_rewind: fn(&mut App, UndoRewind, &mut Tx),
    pub(crate) rewind_revert_settled: fn(&mut App, &str, u32, Result<(), WireError>),
    pub(crate) rewind_revert_timeouts: fn(&mut App, &mut Tx) -> bool,
    #[cfg(feature = "stories")]
    pub(crate) rewind_set_session_revert: fn(&mut App, &str, Option<String>),
    pub(crate) rewind_commit_staged: fn(&mut App, &str) -> bool,
    pub(crate) rewind_toggle_menu: fn(&mut App, &str, &str, &mut Tx),
    pub(crate) rewind_close_menu: fn(&mut App),
    pub(crate) rewind_landed: fn(&mut App, &str, &Value, &str) -> Option<Option<String>>,
    pub(crate) rewind_read_sessions: fn(&mut App),
    pub(crate) rewind_inbox_changed: fn(&mut App, &str),
    pub(crate) rewind_user_actions: fn(&App, &Pal, &str, &str) -> Option<El>,
    pub(crate) rewind_user_actions_version: fn(&App, &str, &str) -> u64,
    pub(crate) rewind_message_items: fn(&App, &str, &str, Menu) -> Option<Menu>,
    pub(crate) rewind_run_message_item: fn(&mut App, &str, &str, &str, &mut Tx),
    pub(crate) rewind_recall_on_limit: fn(&mut App, &str, &Value) -> bool,
    pub(crate) rewind_recall_recent_limit: fn(&mut App, &str) -> bool,
}

/// Per-window loader slot and pending request stored in [`HISTORY_SPLIT`].
pub(crate) struct HistorySplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    slot: SplitSlot<HistoryModule>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pending: Option<PendingRequest>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    rewind_guard: Option<RewindGuard>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    stale_modal: Option<StaleModal>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    explicit_request: bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    failure_toast_shown: bool,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    phase: LoadPhase,
}

impl Default for HistorySplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_history_module),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            pending: None,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            rewind_guard: None,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            stale_modal: None,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            explicit_request: false,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            failure_toast_shown: false,
            phase: LoadPhase::Idle,
        }
    }
}

impl HistorySplit {
    pub(crate) fn set_waker(&mut self, waker: Waker) { self.slot.set_waker(waker); }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    fn needs_poll(&self) -> bool { self.slot.is_loading() || self.phase.is_requested() }
}

// `#[rune::split]` splices the body block into `async move { $block }` for both the native wrapper
// and the generated `const _: ()` wasm32 export (without forwarding outer `fn` attributes there).
#[allow(unused_braces)]
mod loader {
    use super::{HistoryModule, build_module};

    #[rune::split("history")]
    pub(super) async fn load_history_module() -> HistoryModule {
        build_module()
    }
}

fn build_module() -> HistoryModule {
    HistoryModule {
        init_state: init_state_impl,
        fork_can_session: |s| fork::can_fork_session(s),
        fork_from: |s, sid, mid, tx| fork::fork_from(s, sid, mid, tx),
        fork_clone: |s, sid, tx| fork::clone_session(s, sid, tx),
        fork_open: |s, tx| fork::open(s, tx),
        fork_close: |s, restore| fork::close(s, restore),
        fork_key: |s, ev, tx| fork::key(s, ev, tx),
        fork_settled: |s, attempt, res, tx| fork::settled(s, attempt, res, tx),
        fork_poll: |s, tx| fork::poll(s, tx),
        fork_view: fork::view::<App>,
        nav_navigate: message_nav::navigate::<App>,
        nav_jump_to: |s, sid, prompt, tx| message_nav::jump_to(s, sid, prompt, tx),
        nav_poll: |s, tx| message_nav::poll(s, tx),
        jump_open: |s, tx| message_nav::jump::open(s, tx),
        jump_close: |s, restore| message_nav::jump::close(s, restore),
        jump_key: |s, ev, tx| message_nav::jump::key(s, ev, tx),
        jump_poll: |s, tx| message_nav::jump::poll(s, tx),
        jump_view: message_nav::jump::view::<App>,
        rewind_visible_user_ids: |s, sid| rewind::visible_user_ids(s, sid),
        rewind_can_undo: |s| rewind::can_undo_session(s),
        rewind_can_redo: |s| rewind::can_redo_session(s),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        rewind_to: |s, sid, mid, tx| rewind::rewind_to(s, sid, mid, tx),
        rewind_undo_last: |s, tx| rewind::undo_last(s, tx),
        rewind_redo_revert: |s, tx| rewind::redo_revert(s, tx),
        rewind_undo_rewind: |s, undo, tx| rewind::undo_rewind(s, undo, tx),
        rewind_revert_settled: |s, sid, attempt, res| rewind::revert_settled(s, sid, attempt, res),
        rewind_revert_timeouts: |s, tx| rewind::revert_timeouts(s, tx),
        #[cfg(feature = "stories")]
        rewind_set_session_revert: |s, sid, rev| rewind::set_session_revert(s, sid, rev),
        rewind_commit_staged: |s, sid| rewind::commit_staged_revert(s, sid),
        rewind_toggle_menu: |s, sid, mid, tx| rewind::toggle_message_menu(s, sid, mid, tx),
        rewind_close_menu: |s| rewind::close_message_menu(s),
        rewind_landed: |s, ty, data, sid| rewind::landed(s, ty, data, sid),
        rewind_read_sessions: |s| rewind::read_sessions(s),
        rewind_inbox_changed: |s, sid| rewind::inbox_changed(s, sid),
        rewind_user_actions: rewind::user_actions::<App>,
        rewind_user_actions_version: |s, sid, id| rewind::user_actions_version(s, sid, id),
        rewind_message_items: |s, sid, mid, menu| rewind::message_items(s, sid, mid, menu),
        rewind_run_message_item: |s, sid, mid, id, tx| rewind::run_message_item(s, sid, mid, id, tx),
        rewind_recall_on_limit: |s, sid, data| rewind::limit_recall::recall_on_limit(s, sid, data),
        rewind_recall_recent_limit: |s, sid| rewind::limit_recall::recall_recent_limit(s, sid),
    }
}

fn ensure_slot<T: Default + 'static>(s: &mut App, handle: &'static Slot<T>) {
    if s.kernel.slots.try_untracked(handle).is_none() { s.kernel.slots.insert(handle, T::default()); }
}

fn init_state_impl(s: &mut App) {
    ensure_slot::<MessageNav>(s, &MESSAGE_NAV);
    ensure_slot::<JumpState>(s, &JUMP);
    ensure_slot::<ForkState>(s, &FORK);
    ensure_slot::<RewindState>(s, &REWIND);
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
fn eager_module() -> HistoryModule {
    static MOD: OnceLock<HistoryModule> = OnceLock::new();
    *MOD.get_or_init(build_module)
}

/// Synchronously initializes history slots on native desktop and unsplit `-Dev` builds.
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) fn init_eager(s: &mut App) {
    (eager_module().init_state)(s);
    s.kernel.slots.get_or_default_mut_untracked(&HISTORY_SPLIT).phase = LoadPhase::Initialized;
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn ready_module(s: &App) -> Option<HistoryModule> {
    let st = s.kernel.slots.try_untracked(&HISTORY_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn ready_module(_s: &App) -> Option<HistoryModule> { Some(eager_module()) }

pub(crate) fn unpack_if(s: &mut App, id: Option<String>) {
    if let Some(id) = id { s.unpack_all_cold(&id); }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn drive_slot(st: &mut HistorySplit, tx: &mut Tx) -> bool {
    if let LoadPhase::Requested { retry } = st.phase {
        if st.slot.is_idle() { return st.slot.load(tx); }
        if retry && st.slot.is_failed() {
            st.phase = LoadPhase::Requested { retry: false };
            return st.slot.retry(tx);
        }
    }
    false
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn close_overlays(s: &mut App, first: Option<HistoryOverlay>, second: Option<HistoryOverlay>) {
    if let Some(ov) = first { AppOverlays::on_overlay_closed(s, ov.meta().id); }
    if let Some(ov) = second && second != first { AppOverlays::on_overlay_closed(s, ov.meta().id); }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn request_load_inner(s: &mut App, next_request: Option<PendingRequest>, guard: Option<RewindGuard>, tx: &mut Tx) {
    let keep_existing = next_request.is_none()
        && s.kernel.slots.try_untracked(&HISTORY_SPLIT)
            .and_then(|st| st.pending.as_ref())
            .is_some_and(|req| req.is_still_valid(s));
    let (changed, replaced_pending, replaced_stale, proceed) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&HISTORY_SPLIT);
        let mut changed = false;
        let (replaced_pending, replaced_stale) = if let Some(req) = next_request {
            let next_modal = req.action.modal();
            changed = true;
            st.rewind_guard = guard;
            let prev = st.pending.replace(req).and_then(|p| p.action.modal()).filter(|p| Some(*p) != next_modal);
            let stale = st.stale_modal.take().map(|m| m.overlay).filter(|p| Some(*p) != next_modal);
            (prev, stale)
        } else if !keep_existing {
            let prev = drop_stale_pending(st, &mut changed);
            if st.phase.is_requested() && !st.slot.is_loading() { st.phase = LoadPhase::Idle; changed = true; }
            (prev, None)
        } else { (None, None) };
        if st.pending.is_none() {
            (changed, replaced_pending, replaced_stale, false)
        } else {
            st.explicit_request = true;
            match st.phase {
                LoadPhase::Idle => { st.phase = LoadPhase::Requested { retry: false }; changed = true; }
                LoadPhase::Failed { .. } => { st.failure_toast_shown = false; st.phase = LoadPhase::Requested { retry: true }; changed = true; }
                LoadPhase::Requested { .. } | LoadPhase::Initialized => {}
            }
            changed |= drive_slot(st, tx);
            (changed, replaced_pending, replaced_stale, true)
        }
    };
    close_overlays(s, replaced_pending, replaced_stale);
    if changed { s.kernel.slots.touch(&HISTORY_SPLIT); }
    if !proceed { return; }
    let settled = s.kernel.slots.try_untracked(&HISTORY_SPLIT)
        .is_some_and(|st| st.slot.value().is_some() || st.slot.is_failed());
    if settled { let _polled = poll(s, tx); } else if changed { wake_app(s); }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn enqueue_explicit_guarded(s: &mut App, target_sid: Option<&str>, action: PendingAction, guard: Option<RewindGuard>, tx: &mut Tx) {
    // Flush any same-tick route move before capturing `ActionOrigin::nav_index`.
    s.sync_history();
    let req = PendingRequest { origin: ActionOrigin::capture_for_session(s, target_sid), action };
    request_load_inner(s, Some(req), guard, tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn enqueue_explicit(s: &mut App, target_sid: Option<&str>, action: PendingAction, tx: &mut Tx) {
    enqueue_explicit_guarded(s, target_sid, action, None, tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn enqueue_background(s: &mut App, target_sid: &str, action: PendingAction) {
    s.sync_history();
    let origin = ActionOrigin::capture_for_session(s, Some(target_sid));
    let should_schedule = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&HISTORY_SPLIT);
        if st.stale_modal.is_some() || st.pending.as_ref().is_some_and(|req| !req.action.is_background()) { return; }
        st.pending = Some(PendingRequest { origin, action });
        st.rewind_guard = None;
        st.explicit_request = false;
        if st.phase == LoadPhase::Idle && st.slot.is_idle() { st.phase = LoadPhase::Requested { retry: false }; true } else { false }
    };
    if should_schedule { s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll(app, tx); })); }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn retry_load(s: &mut App, tx: &mut Tx) {
    // Pass `None` so `request_load_inner` preserves a still-valid `pending` request across retry.
    request_load_inner(s, None, None, tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn open_pending_modal(s: &mut App, which: HistoryOverlay, tx: &mut Tx) {
    tx.instant();
    let return_focus = tx.focused().map(str::to_owned);
    let (existing, already_pushed) = s.kernel.slots.try_untracked(&HISTORY_SPLIT).map_or((None, false), |st| {
        let prev = st.pending.as_ref().filter(|req| req.action.modal() == Some(which)).map(|req| req.action.restore_composer());
        let stale = st.stale_modal.as_ref().is_some_and(|m| m.overlay == which);
        (prev, prev.is_some() || stale)
    });
    let shell_restore = match which {
        HistoryOverlay::Fork => super::before_fork_open_app(s),
        HistoryOverlay::Jump => crate::message_nav::before_jump_open_app(s),
    };
    let restore_composer = existing.unwrap_or(shell_restore);
    if !already_pushed { AppOverlays::on_overlay_opened(s, which.meta().id, return_focus); }
    let action = match which {
        HistoryOverlay::Fork => PendingAction::OpenFork { restore_composer },
        HistoryOverlay::Jump => PendingAction::OpenJump { restore_composer },
    };
    enqueue_explicit(s, None, action, tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn cancel_pending_modal(s: &mut App, which: HistoryOverlay, restore_focus: bool) -> bool {
    let restore = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&HISTORY_SPLIT) else { return false };
        let cleared_pending = (st.pending.as_ref().and_then(|r| r.action.modal()) == Some(which)).then(|| {
            st.rewind_guard = None;
            st.explicit_request = false;
            st.pending.take().is_some_and(|r| r.action.restore_composer())
        });
        let cleared_stale = st.stale_modal.as_ref().is_some_and(|m| m.overlay == which);
        if cleared_stale { st.stale_modal = None; st.explicit_request = false; }
        if cleared_pending.is_none() && !cleared_stale { return false; }
        if st.pending.is_none() && st.phase.is_requested() && !st.slot.is_loading() { st.phase = LoadPhase::Idle; }
        cleared_pending.unwrap_or(false)
    };
    s.kernel.slots.touch(&HISTORY_SPLIT);
    AppOverlays::on_overlay_closed(s, which.meta().id);
    if restore_focus && restore && s.has_composer() { s.composer.focused = true; }
    true
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn cancel_pending_message_menu(s: &mut App) {
    let Some(st) = s.kernel.slots.try_get_mut_untracked(&HISTORY_SPLIT) else { return };
    if matches!(st.pending.as_ref().map(|r| &r.action), Some(PendingAction::ToggleMessageMenu { .. })) {
        st.pending = None;
        st.rewind_guard = None;
        st.explicit_request = false;
        if st.phase.is_requested() && !st.slot.is_loading() { st.phase = LoadPhase::Idle; }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn replay_pending(s: &mut App, m: HistoryModule, action: PendingAction, tx: &mut Tx) {
    match action {
        PendingAction::OpenFork { restore_composer } => {
            if restore_composer && s.has_composer() { s.composer.focused = true; }
            let id = s.active_session_id().map(str::to_owned);
            unpack_if(s, id);
            let _opened = (m.fork_open)(s, tx);
        }
        PendingAction::ForkFrom { session, message_id } => { s.unpack_all_cold(&session); let _started = (m.fork_from)(s, &session, &message_id, tx); }
        PendingAction::CloneSession { session } => { s.unpack_all_cold(&session); let _started = (m.fork_clone)(s, &session, tx); }
        PendingAction::OpenJump { restore_composer } => {
            if restore_composer && s.has_composer() { s.composer.focused = true; }
            let id = crate::message_nav::displayed_session_id(s).map(str::to_owned);
            unpack_if(s, id);
            let _opened = (m.jump_open)(s, tx);
        }
        PendingAction::NavigateMessage { offset } => {
            if offset < 0 {
                let id = crate::message_nav::displayed_session_id(s).map(str::to_owned);
                unpack_if(s, id);
            }
            (m.nav_navigate)(s, offset, tx);
        }
        PendingAction::UndoLast => { let id = s.active_session_id().map(str::to_owned); unpack_if(s, id); let _undone = (m.rewind_undo_last)(s, tx); }
        PendingAction::RedoRevert => { let id = s.active_session_id().map(str::to_owned); unpack_if(s, id); let _redone = (m.rewind_redo_revert)(s, tx); }
        PendingAction::UndoRewind(undo) => (m.rewind_undo_rewind)(s, undo, tx),
        PendingAction::RewindTo { session, message_id } => { tx.animated(); (m.rewind_to)(s, &session, &message_id, tx); }
        PendingAction::ToggleMessageMenu { session, message_id } => (m.rewind_toggle_menu)(s, &session, &message_id, tx),
        PendingAction::RecallOnLimit { session, data } => { let _recalled = (m.rewind_recall_on_limit)(s, &session, &data); }
        PendingAction::RecallRecentLimit { session } => { let _recalled = (m.rewind_recall_recent_limit)(s, &session); }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn drop_stale_pending(st: &mut HistorySplit, changed: &mut bool) -> Option<HistoryOverlay> {
    st.rewind_guard = None;
    let prev = st.pending.take()?;
    *changed = true;
    st.explicit_request = false;
    prev.action.modal()
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn drop_stale_modal(st: &mut HistorySplit, changed: &mut bool) -> Option<HistoryOverlay> {
    let prev = st.stale_modal.take()?.overlay;
    *changed = true;
    st.explicit_request = false;
    Some(prev)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let (needs_step, drop_pending, drop_modal) = match s.kernel.slots.try_untracked(&HISTORY_SPLIT) {
        Some(st) => (
            st.needs_poll(),
            st.pending.as_ref().is_some_and(|req| !req.is_still_valid(s)),
            st.stale_modal.as_ref().is_some_and(|m| !m.origin.matches_foreground(s)),
        ),
        None => (false, false, false),
    };
    if !needs_step {
        if (drop_pending || drop_modal) && let Some(st) = s.kernel.slots.try_get_mut_untracked(&HISTORY_SPLIT) {
            let mut touched = false;
            let ov1 = if drop_pending { drop_stale_pending(st, &mut touched) } else { None };
            let ov2 = if drop_modal { drop_stale_modal(st, &mut touched) } else { None };
            if ov1.is_some() || ov2.is_some() { s.kernel.slots.touch(&HISTORY_SPLIT); close_overlays(s, ov1, ov2); return true; }
        }
        return false;
    }
    enum Outcome { Pending, Failed { stale: bool, show_toast: bool }, Ready { became_ready: bool } }
    // Keep `HistoryModule` and `PendingRequest` outside `Outcome` to avoid `large_enum_variant`.
    struct PollStep {
        changed: bool, dropped_a: Option<HistoryOverlay>, dropped_b: Option<HistoryOverlay>,
        outcome: Outcome, module: Option<HistoryModule>, pending: Option<PendingRequest>, guard: Option<RewindGuard>,
    }
    let step = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&HISTORY_SPLIT);
        let mut changed = drive_slot(st, tx) | st.slot.poll(tx);
        if let Some(module) = st.slot.value().copied() {
            let became_ready = st.phase != LoadPhase::Initialized;
            if became_ready { st.phase = LoadPhase::Initialized; st.failure_toast_shown = false; }
            st.explicit_request = false;
            let (pending, guard) = (st.pending.take(), st.rewind_guard.take());
            let stale_ov = st.stale_modal.take().map(|m| m.overlay);
            PollStep { changed: changed || became_ready || stale_ov.is_some(), dropped_a: stale_ov, dropped_b: None, outcome: Outcome::Ready { became_ready }, module: Some(module), pending, guard }
        } else if let Some(stale) = slot_failed_stale(&st.slot) {
            let (dropped_a, dropped_b) = if stale {
                st.rewind_guard = None;
                let prior_stale = if drop_modal { drop_stale_modal(st, &mut changed) } else { None };
                let mut kept = None;
                let replaced = if let Some(req) = st.pending.take() {
                    changed = true;
                    if !drop_pending && let Some(overlay) = req.action.modal() {
                        // Clear `pending` so stale loads never replay, while keeping the Reload/Close card visible.
                        kept = Some(overlay);
                        st.stale_modal.replace(StaleModal { overlay, origin: req.origin })
                            .map(|m| m.overlay).filter(|prev| *prev != overlay)
                    } else {
                        req.action.modal()
                    }
                } else {
                    None
                };
                (replaced, prior_stale.filter(|prev| Some(*prev) != kept))
            } else {
                // Preserve `pending` across retryable failures while the user stays on the originating
                // route/server/session so clicking Retry still runs the requested action.
                let dropped = if drop_pending { drop_stale_pending(st, &mut changed) } else { None };
                let stale_ov = if drop_modal { drop_stale_modal(st, &mut changed) } else { None };
                (dropped, stale_ov)
            };
            if stale && drop_pending { st.explicit_request = false; }
            let same_failure = st.phase == LoadPhase::Failed { stale };
            let outcome = if same_failure {
                st.explicit_request = false;
                Outcome::Pending
            } else {
                st.phase = LoadPhase::Failed { stale };
                let show_toast = st.explicit_request && !st.failure_toast_shown;
                st.failure_toast_shown |= show_toast;
                st.explicit_request = false;
                changed = true;
                Outcome::Failed { stale, show_toast }
            };
            PollStep { changed, dropped_a, dropped_b, outcome, module: None, pending: None, guard: None }
        } else {
            let dropped_a = if drop_pending { drop_stale_pending(st, &mut changed) } else { None };
            let dropped_b = if drop_modal { drop_stale_modal(st, &mut changed) } else { None };
            PollStep { changed, dropped_a, dropped_b, outcome: Outcome::Pending, module: None, pending: None, guard: None }
        }
    };
    let pending_modal = step.pending.as_ref().and_then(|req| req.action.modal());
    let is_ready = matches!(step.outcome, Outcome::Ready { .. });
    close_overlays(s, step.dropped_a.filter(|ov| !is_ready || Some(*ov) != pending_modal), step.dropped_b);
    if step.changed { s.kernel.slots.touch(&HISTORY_SPLIT); }
    match step.outcome {
        Outcome::Pending => step.changed,
        Outcome::Failed { stale, show_toast } => {
            if show_toast { toast_load_failure(s, "History", stale); }
            true
        }
        Outcome::Ready { became_ready } => {
            let Some(module) = step.module else { return step.changed };
            if became_ready { (module.init_state)(s); }
            let mut replayed = false;
            if let Some(req) = step.pending {
                if let Some(ov) = req.action.modal() { AppOverlays::on_overlay_closed(s, ov.meta().id); }
                if req.is_still_valid(s) && step.guard.as_ref().is_none_or(|g| g.still_matches(s)) {
                    replay_pending(s, module, req.action, tx);
                    replayed = true;
                }
            }
            step.changed || became_ready || replayed
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn dismiss_overlay(s: &mut App, which: HistoryOverlay, tx: &mut Tx) {
    match which { HistoryOverlay::Fork => s.close_fork_dialog(true), HistoryOverlay::Jump => s.close_jump_dialog(true) }
    tx.instant();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn dialog_skeleton(p: &Pal, meta: &'static OverlayMeta) -> El {
    col().key(meta.skeleton).w_full().padding(20.0).gap(12.0)
        .child(skeleton_bar(p, 180.0, 14.0, 0.85))
        .child(skeleton_bar(p, 280.0, 12.0, 0.6))
        .child(skeleton_bar(p, 220.0, 12.0, 0.5))
        .child(skeleton_bar(p, 250.0, 12.0, 0.45))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn dialog_failed(p: &Pal, which: HistoryOverlay, err: &LazyError<SplitError>) -> El {
    let meta = which.meta();
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let title = if stale { "A new version is available".to_owned() } else { format!("Couldn't load the {}", meta.noun) };
    let detail = if stale {
        format!("Reload the page to open the {} with the latest build.", meta.noun)
    } else if matches!(err, LazyError::TimedOut) {
        "Loading timed out. Check your connection and try again.".to_owned()
    } else {
        "Check your connection and try again.".to_owned()
    };
    let k = &kit(p);
    let primary = if stale {
        widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); if !reload_browser_page() { retry_load(s, tx); } })
            .build(k).key(meta.reload)
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); retry_load(s, tx); })
            .build(k).key(meta.retry)
    };
    let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(move |s: &mut App, tx: &mut Tx| dismiss_overlay(s, which, tx))
        .build(k).key(meta.close);
    col().key(meta.failed).w_full().padding(20.0).gap(12.0)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(4.0).child(primary).child(close))
}

fn render_ready_overlay(s: &App, cx: &Cx<App>, m: HistoryModule, which: HistoryOverlay) -> Vec<El> {
    match which {
        HistoryOverlay::Fork if s.kernel.slots.get(&FORK).is_open() => (m.fork_view)(s, &crate::palette::pal(s.dark(cx)), cx).into(),
        HistoryOverlay::Jump if s.kernel.slots.get(&JUMP).open() => (m.jump_view)(s, &crate::palette::pal(s.dark(cx)), cx).into(),
        HistoryOverlay::Fork | HistoryOverlay::Jump => Vec::new(),
    }
}

/// Renders the Fork or Jump dialog directly when loaded, or through [`LazyView`] on split web.
pub(crate) fn render_overlay(s: &App, cx: &Cx<App>, which: HistoryOverlay) -> Vec<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { render_ready_overlay(s, cx, eager_module(), which) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let split = s.kernel.slots.get(&HISTORY_SPLIT);
        if split.phase == LoadPhase::Initialized && let Some(m) = split.slot.value().copied() {
            return render_ready_overlay(s, cx, m, which);
        }
        let show_pending = split.pending.as_ref().and_then(|r| r.action.modal()) == Some(which);
        let show_stale = split.stale_modal.as_ref().is_some_and(|m| m.overlay == which);
        if !show_pending && !show_stale { return Vec::new(); }
        let meta = which.meta();
        let p = &crate::palette::pal(s.dark(cx));
        let win = widgets::dialog_window(cx, AppEnv::zoom(s));
        let body = LazyView::new(&split.slot)
            .region(meta.region, which.title())
            .placeholder(|| dialog_skeleton(p, meta))
            .failed(|err| dialog_failed(p, which, err))
            .ready(|_| el())
            .finish().w_full();
        let card = widgets::dialog_card(p, DialogKind::Form)
            .key(meta.card).child(body)
            .modal_tx(true, move |s: &mut App, tx| dismiss_overlay(s, which, tx));
        widgets::sized_modal(meta.modal, p, DialogSize::Large, Fit::Content, win, card)
    }
}

/// Polls the lazy `history` loader slot on split `wasm32` before checking revert timeouts.
///
/// Reuses the existing `"history.rewind"` schedule entry (`SKIP_QUIET`, not `SKIP_HISTORY_QUIET`)
/// so `tick::poll`'s `FAST_EXIT_KNOWN_UNFLAGGED` certification stays valid without new system IDs.
pub(crate) fn poll_rewind(s: &mut App, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().rewind_revert_timeouts)(s, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let mut changed = poll(s, tx);
        if let Some(m) = ready_module(s) { changed |= (m.rewind_revert_timeouts)(s, tx); }
        changed
    }
}
