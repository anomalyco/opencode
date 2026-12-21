//! Lazy Wasm split boundary (`#[rune::split("annotations")]`) for `opencode-feature-annotations`
//! (timeline/Markdown/terminal quote toolbar, composer comment cards, floating quote-comment
//! editor, and code/diff line comments).
//!
//! `QUOTE`, `LINE_COMMENTS`, and lightweight synchronous predicates/types stay in `main.wasm`
//! with zero `dyn QuoteHost` or `dyn LineCommentsHost` vtable references. On native desktop and
//! unsplit web builds, [`eager_module`] returns the initialized `Copy` vtable synchronously in
//! zero frames.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod pending;
pub(crate) mod vtable;

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

use opencode_feature_annotations::line_comments::{Discarded, Range, Spot, machine, selection};
use opencode_feature_annotations::quote::comment::{Config, FieldEvent};
use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, KeyEvent, Mods, Tx, Waker};

use super::LINE_COMMENTS;
use crate::App;
use crate::surfaces::split::LoadPhase;
use vtable::{AddCommentArgs, AnnotationsModule};

/// Per-window split slot and lazy state for the `annotations` Wasm chunk (`0` new `App` fields).
pub(crate) static ANNOTATIONS_SPLIT: Slot<AnnotationsSplit> = Slot::new_untracked_mut();

/// Per-window loader slot and lazy state stored in [`ANNOTATIONS_SPLIT`].
pub(crate) struct AnnotationsSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    pub(crate) slot: SplitSlot<AnnotationsModule>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) lazy: lazy::State,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    pub(crate) phase: LoadPhase,
}

impl Default for AnnotationsSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_annotations_module),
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
    use super::vtable::{AnnotationsModule, build_module};

    #[rune::split("annotations")]
    pub(super) async fn load_annotations_module() -> AnnotationsModule { build_module() }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn eager_module() -> AnnotationsModule {
    static MOD: OnceLock<AnnotationsModule> = OnceLock::new();
    *MOD.get_or_init(vtable::build_module)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn ready_module(s: &App) -> Option<AnnotationsModule> {
    let st = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

/// Wires the window waker (and, on split `wasm32`, a `jobs.poll`-backed `App::deliverer` wake so
/// chunk completion and deadlines run even while `quote.poll` is gated by `SKIP_QUIET`).
pub(super) fn setup_waker(s: &mut App, w: Waker) {
    rune::split::set_stale_build_waker(w.clone());
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy::setup_waker(s, w);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT).slot.set_waker(w.clone());
        (eager_module().init_state)(s, Some(w));
        s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT).phase = LoadPhase::Initialized;
    }
}

pub(super) fn is_quote_editor_open(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { s.kernel.slots.get(&crate::quote::QUOTE).comment.key().is_some() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy::is_open(s)
}

/// Returns `true` on split `wasm32` while an explicit loading, retry, or stale-build popover is
/// shown so type-to-compose and focus restoration do not route keys into the composer behind it.
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn is_pending_modal_open(_s: &App) -> bool { false }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn is_pending_modal_open(s: &App) -> bool {
    s.kernel.slots.try_get(&ANNOTATIONS_SPLIT).is_some_and(|st| {
        st.phase != LoadPhase::Initialized
            && st.lazy.active_modal().is_some_and(|ctx| ctx.origin_valid(s, true))
            && st.lazy.active_modal_item_exists(s, true)
    })
}

/// Consumes `Enter`, plain printable text, `Backspace`, and `Delete` while the pending annotations
/// loading/retry/reload popover is open so keys cannot edit or submit the composer behind it.
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn swallow_pending_key(_s: &App, _ev: &KeyEvent, _tx: &Tx) -> bool { false }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn swallow_pending_key(s: &App, ev: &KeyEvent, tx: &Tx) -> bool {
    pending::swallow_pending_key(s, ev, tx)
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) fn has_pending_comment(_s: &App, _srv: &ServerKey, _sid: &str, _id: &str) -> bool { false }
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn has_pending_comment(s: &App, srv: &ServerKey, sid: &str, id: &str) -> bool { pending::has_pending_comment(s, srv, sid, id) }
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) fn pending_focused_comment(_s: &App, _srv: &ServerKey, _sid: &str) -> Option<Option<String>> { None }
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn pending_focused_comment(s: &App, srv: &ServerKey, sid: &str) -> Option<Option<String>> { pending::pending_focused_comment(s, srv, sid) }
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) fn pending_comments_for(_s: &App, _srv: &ServerKey, _sid: &str) -> Vec<(String, String, Range, String)> { Vec::new() }
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn pending_comments_for(s: &App, srv: &ServerKey, sid: &str) -> Vec<(String, String, Range, String)> { pending::pending_comments_for(s, srv, sid) }
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) fn pending_comments_version(_s: &App, _srv: &ServerKey, _sid: &str) -> u64 { 0 }
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn pending_comments_version(s: &App, srv: &ServerKey, sid: &str) -> u64 { pending::pending_comments_version(s, srv, sid) }

pub(super) fn render_quote_editor_overlay(s: &App, cx: &mut Cx<App>) -> Vec<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().quote_editor_view)(s, &crate::palette::pal(s.dark(cx)), cx).into_iter().collect() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_editor_view)(s, &crate::palette::pal(s.dark(cx)), cx).into_iter().collect() }
    else { pending::render_pending_overlay(s, cx) }
}

pub(super) fn is_quote_toolbar_open(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { s.kernel.slots.get(&crate::quote::QUOTE).offered() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { s.kernel.slots.get(&ANNOTATIONS_SPLIT).phase == LoadPhase::Initialized && s.kernel.slots.get(&crate::quote::QUOTE).offered() }
}

pub(super) fn is_line_comment_toolbar_open(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { matches!(s.kernel.slots.get(&LINE_COMMENTS).selection, selection::State::Shown(_)) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { s.kernel.slots.get(&ANNOTATIONS_SPLIT).phase == LoadPhase::Initialized && matches!(s.kernel.slots.get(&LINE_COMMENTS).selection, selection::State::Shown(_)) }
}

pub(super) fn render_quote_toolbar_overlay(s: &App, cx: &mut Cx<App>) -> Vec<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().quote_toolbar)(s, &crate::palette::pal(s.dark(cx)), cx).into_iter().collect() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_toolbar)(s, &crate::palette::pal(s.dark(cx)), cx).into_iter().collect() }
    else { let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT); Vec::new() }
}

pub(super) fn render_line_comment_toolbar_overlay(s: &App, cx: &mut Cx<App>) -> Vec<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().lc_selection_toolbar)(s, &crate::palette::pal(s.dark(cx)), cx).into_iter().collect() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.lc_selection_toolbar)(s, &crate::palette::pal(s.dark(cx)), cx).into_iter().collect() }
    else { let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT); Vec::new() }
}

pub(super) fn is_quote_escape_open(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { s.kernel.slots.get(&crate::quote::QUOTE).offered() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if ready_module(s).is_some() { s.kernel.slots.get(&crate::quote::QUOTE).offered() }
    else { lazy::is_open(s) || lazy::has_pending_quote_selection(s) }
}

pub(super) fn is_comment_selection_escape_open(s: &App) -> bool {
    let loaded = || matches!(s.kernel.slots.get(&LINE_COMMENTS).selection, selection::State::Settling { .. } | selection::State::Shown(_));
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { loaded() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if ready_module(s).is_some() { loaded() } else { !lazy::is_open(s) && lazy::has_pending_lc_selection(s) }
}

#[inline]
pub(super) fn saved_checked_empty(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _unused = s; false }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).is_some_and(|st| st.lazy.saved_checked_empty)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn forget_server(s: &mut App, key: &ServerKey, permanent: bool) { lazy::forget_server(s, key, permanent); }

pub(super) fn add_comment_with_id(s: &mut App, args: AddCommentArgs, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().lc_add_with_id)(s, args, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.lc_add_with_id)(s, args, tx); } else { pending::add_comment_unloaded(s, args, tx); }
}
pub(super) fn update_comment_by_id(s: &mut App, srv: &ServerKey, sid: &str, id: &str, c: String) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().lc_update_by_id)(s, srv, sid, id, c) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.lc_update_by_id)(s, srv, sid, id, c) } else { pending::update_comment_unloaded(s, srv, sid, id, c) }
}
pub(super) fn set_focused_comment(s: &mut App, srv: &ServerKey, sid: &str, id: Option<&str>, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().lc_set_focused)(s, srv, sid, id, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.lc_set_focused)(s, srv, sid, id, tx); } else { pending::set_focused_unloaded(s, srv, sid, id, tx); }
}
pub(super) fn remove_line_comment(s: &mut App, srv: &ServerKey, sid: &str, id: &str) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().lc_remove)(s, srv, sid, id);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.lc_remove)(s, srv, sid, id); } else { pending::remove_comment_unloaded(s, srv, sid, id); }
}
pub(super) fn clear_line_comments(s: &mut App, srv: &ServerKey, sid: &str) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().lc_clear)(s, srv, sid);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.lc_clear)(s, srv, sid); } else { pending::clear_comments_unloaded(s, srv, sid); }
}
pub(super) fn open_line_comment_card(s: &mut App, key: u64, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().lc_open_card)(s, key, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.lc_open_card)(s, key, tx); }
    else { tx.instant(); lazy::request_open(s, lazy::OpenKind::LineCommentCard { key }, Some(tx)); }
}
pub(super) fn remove_line_comment_card(s: &mut App, key: u64) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().lc_remove_card)(s, key);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.lc_remove_card)(s, key); } else { pending::remove_card_unloaded(s, key); }
}
pub(super) fn restore_discarded_comment(s: &mut App, d: Discarded, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().lc_restore_discarded)(s, d, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.lc_restore_discarded)(s, d, tx); }
    else if s.is_active_comment_server(d.server()) {
        lazy::request_open(s, lazy::OpenKind::RestoreDiscarded { discarded: Box::new(d) }, Some(tx));
    }
}
pub(super) fn line_comment(s: &mut App, spot: &Spot, event: machine::Event, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().lc_event)(s, spot, event, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.lc_event)(s, spot, event, tx); } else { pending::line_comment_unloaded(s, spot, event, tx); }
}
pub(super) fn line_comment_field(s: &mut App, spot: &Spot, event: FieldEvent, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().lc_field)(s, spot, event, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.lc_field)(s, spot, event, tx) } else { false }
}
pub(super) fn line_comment_config(s: &App, spot: &Spot) -> Config {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().lc_config)(s, spot) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.lc_config)(s, spot) }
    else { Config { alternate: Some(!opencode_feature_annotations::quote::QuoteHost::can_send_comment(s)), submitting: false, allow_empty: false, blank: true } }
}
pub(super) fn line_comments_modifiers(s: &mut App, mods: Mods, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().lc_modifiers)(s, mods, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    ready_module(s).is_some_and(|m| (m.lc_modifiers)(s, mods, tx))
}
pub(super) fn poll_line_comments(s: &mut App, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().lc_poll)(s, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    ready_module(s).is_some_and(|m| (m.lc_poll)(s, tx))
}
pub(super) fn poll_saved(s: &mut App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().lc_poll_saved)(s) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.lc_poll_saved)(s) } else { pending::poll_saved_unloaded(s); false }
}
pub(super) fn selection_dispatch(s: &mut App, event: selection::Event, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().lc_selection_dispatch)(s, event, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.lc_selection_dispatch)(s, event, tx) } else { pending::selection_dispatch_unloaded(s, event, tx) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod lazy {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use opencode_feature_annotations::line_comments::{Discarded, Spot, machine, selection};
    use opencode_feature_annotations::quote::comment::Anchor;
    use opencode_kit::servers::ServerKey;
    use rune::{Tracked, Tx, Waker};
    use rune_kit::diff::Side;

    use super::pending::{PendingLcHandoff, PendingLcOps, PendingLcSelection, ServerLcOps, WakeGate, arm_wake_timer, replay_lc_ops, replay_open};
    use super::vtable::{AnnotationsModule, Notes};
    use super::{ANNOTATIONS_SPLIT, AnnotationsSplit, LINE_COMMENTS, ready_module};
    use crate::jobs::Apply;
    use crate::quote::split::lazy::{PendingSelection, QuoteLazy, replay_selection};
    use crate::surfaces::split::{ActionOrigin, LoadPhase, slot_failed_stale, toast_load_failure, wake_app};
    use crate::{App, Route, Source};

    pub(super) const SURFACE_NAME: &str = "Comments";

    pub(crate) enum OpenKind {
        QuoteEditor { key: u64, anchor: Option<Anchor> },
        LineCommentCard { key: u64 },
        LineCommentPlus { spot: Box<Spot>, side: Option<Side>, line: u32 },
        LineCommentEvent { spot: Box<Spot>, event: machine::Event },
        RestoreDiscarded { discarded: Box<Discarded> },
    }

    impl OpenKind {
        fn required_quote_key(&self) -> Option<(u64, bool)> {
            match self {
                Self::QuoteEditor { key, .. } => Some((*key, true)),
                Self::LineCommentCard { key } => Some((*key, false)),
                Self::LineCommentPlus { .. } | Self::LineCommentEvent { .. } | Self::RestoreDiscarded { .. } => None,
            }
        }
        fn requires_composer(&self) -> bool { self.required_quote_key().is_some() }
    }

    pub(super) struct ModalOrigin {
        origin: ActionOrigin, route: Route, nav_index: usize, settings_open: bool,
        requires_composer: bool, narrow_view: Option<String>,
        restore_composer: bool, restore_focus: Option<String>,
    }

    impl ModalOrigin {
        pub(super) fn origin_valid(&self, s: &App, tracked: bool) -> bool {
            let same_route = if tracked { *s.route == self.route } else { *Tracked::untracked(&s.route) == self.route };
            let nav_index = if tracked { s.nav.index() } else { Tracked::untracked(&s.nav).index() };
            let settings_open = if tracked { s.settings_open() }
                else { s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open()) };
            if !self.origin.matches_server(s) || !same_route || nav_index != self.nav_index || settings_open != self.settings_open { return false; }
            if let Some(sid) = self.origin.session.as_deref() && !self.origin.matches_target_session(s, sid) { return false; }
            let check_narrow = || match &self.narrow_view {
                Some(v) => s.narrow() && s.narrow_view() == v,
                None => !s.narrow(),
            };
            let same_narrow = if tracked { check_narrow() } else { let _paused = rune::tracked::Paused::new(); check_narrow() };
            if !same_narrow { return false; }
            if self.requires_composer {
                let ok = if tracked { !crate::location_missing::replaces_composer(s) }
                    else { let _paused = rune::tracked::Paused::new(); !crate::location_missing::replaces_composer(s) };
                if !ok { return false; }
            }
            if !tracked { return true; }
            matches!(&*s.source, Source::Live { .. }) == self.origin.server.is_some()
                && self.origin.server.as_ref().is_none_or(|k| crate::servers::runtime::same_peer_key(k, crate::servers::runtime::active(s)))
        }
    }

    struct PendingOpen { ctx: Box<ModalOrigin>, kind: OpenKind }
    struct StaleModal { ctx: Box<ModalOrigin>, required_quote_key: Option<(u64, bool)> }

    #[derive(Default)]
    pub(crate) struct State {
        schedule_poll: Option<Waker>, window_waker: Option<Waker>, wake_gate: Arc<WakeGate>,
        pending_open: Option<Box<PendingOpen>>, stale_modal: Option<StaleModal>,
        pub(super) pending_lc_ops: PendingLcOps, pub(super) pending_lc_selection: Option<PendingLcSelection>,
        pub(super) pending_lc_handoff: Option<PendingLcHandoff>, pub(crate) quote: QuoteLazy,
        explicit_request: bool, failure_toast_shown: bool, queued_bg_load: Cell<bool>,
        pub(super) saved_checked: bool, pub(super) saved_checked_empty: bool, pub(super) saved_load_requested: bool,
    }

    impl State {
        pub(super) fn active_modal(&self) -> Option<&ModalOrigin> {
            self.pending_open.as_deref().map(|p| &*p.ctx).or_else(|| self.stale_modal.as_ref().map(|m| &*m.ctx))
        }
        fn required_quote_key(&self) -> Option<(u64, bool)> {
            self.pending_open.as_deref().and_then(|p| p.kind.required_quote_key())
                .or_else(|| self.stale_modal.as_ref().and_then(|m| m.required_quote_key))
        }
        pub(super) fn active_modal_item_exists(&self, s: &App, tracked: bool) -> bool {
            let Some((key, must_be_quote)) = self.required_quote_key() else { return true };
            let q = if tracked { Some(s.kernel.slots.get(&crate::quote::QUOTE)) } else { s.kernel.slots.try_untracked(&crate::quote::QUOTE) };
            q.is_some_and(|q| q.items.iter().any(|it| it.key == key && (!must_be_quote || it.comment.quote().is_some())))
        }
        pub(super) fn active_anchor(&self) -> String {
            self.required_quote_key().map_or_else(|| "composer-dock".to_owned(), |(k, _)| crate::quote::cards::chip_key(k))
        }
        fn take_modal(&mut self) -> Option<Box<ModalOrigin>> {
            self.pending_open.take().map(|p| p.ctx).or_else(|| self.stale_modal.take().map(|m| m.ctx))
        }
        fn has_background_work(&self) -> bool {
            self.pending_lc_ops.has_replayable() || self.quote.selection.is_some()
                || self.pending_lc_selection.is_some() || self.pending_lc_handoff.is_some() || self.saved_load_requested
        }
    }

    #[derive(Clone, Copy)]
    enum Outcome { Pending { loading: bool }, Failed { stale: bool, show_toast: bool }, Ready { became_ready: bool } }

    // Keep `AnnotationsModule` and owned replay queues outside `Outcome` to avoid `large_enum_variant`.
    struct PollStep {
        changed: bool, outcome: Outcome, module: Option<AnnotationsModule>, waker: Option<Waker>,
        pending_open: Option<Box<PendingOpen>>, pending_lc_ops: Vec<ServerLcOps>,
        pending_lc_selection: Option<PendingLcSelection>, pending_lc_handoff: Option<PendingLcHandoff>,
        pending_selection: Option<PendingSelection>,
    }

    struct DropFlags { modal: bool, qsel: bool, lcsel: bool, handoff: bool }

    pub(super) fn composer_dock_visible(s: &App, tracked: bool) -> bool {
        let check = || s.composer_mounted() && (!s.narrow() || s.narrow_view() == crate::narrow::CONVERSATION);
        if tracked { check() } else { let _paused = rune::tracked::Paused::new(); check() }
    }
    fn active_comment_server_untracked(s: &App, server: &ServerKey) -> bool {
        let _paused = rune::tracked::Paused::new(); s.is_active_comment_server(server)
    }
    fn touch_annotations(s: &App) {
        if s.kernel.slots.contains(&crate::quote::QUOTE) { s.kernel.slots.touch(&crate::quote::QUOTE); }
        if s.kernel.slots.contains(&LINE_COMMENTS) { s.kernel.slots.touch(&LINE_COMMENTS); }
    }
    pub(super) fn is_slot_stale(st: &AnnotationsSplit) -> bool {
        matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true)
    }
    pub(super) fn restore_unstarted_phase(st: &mut AnnotationsSplit) {
        if st.phase.is_requested() && !st.slot.is_loading() {
            if let Some(stale) = slot_failed_stale(&st.slot) { st.phase = LoadPhase::Failed { stale }; }
            else if !st.lazy.has_background_work() { st.phase = LoadPhase::Idle; }
        }
    }

    pub(super) fn is_open(s: &App) -> bool {
        let st = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        if st.phase == LoadPhase::Initialized { s.kernel.slots.get(&crate::quote::QUOTE).comment.key().is_some() }
        else { st.lazy.active_modal().is_some_and(|ctx| ctx.origin_valid(s, true)) && st.lazy.active_modal_item_exists(s, true) }
    }
    pub(super) fn has_pending_quote_selection(s: &App) -> bool {
        s.kernel.slots.get(&ANNOTATIONS_SPLIT).lazy.quote.selection.as_ref().is_some_and(|sel| sel.is_valid(s))
    }
    pub(super) fn has_pending_lc_selection(s: &App) -> bool {
        let st = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        st.lazy.pending_lc_selection.as_ref()
            .is_some_and(|sel| sel.origin.matches_foreground(s) && s.is_active_comment_server(&sel.offer.spot.server))
            || st.lazy.pending_lc_handoff.as_ref()
                .is_some_and(|h| h.origin.matches_foreground(s) && s.is_active_comment_server(&h.spot.server))
    }
    pub(crate) fn pending_card_key(s: &App, want_quote: bool) -> Option<u64> {
        let st = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT)?;
        let (key, is_quote) = st.lazy.required_quote_key()?;
        (is_quote == want_quote && st.lazy.active_modal().is_some_and(|c| c.origin_valid(s, false))).then_some(key)
    }
    pub(crate) fn cancel_card_if(s: &mut App, key: u64, want_quote: bool) {
        if s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).and_then(|st| st.lazy.required_quote_key()) == Some((key, want_quote)) {
            let _cancelled = cancel_pending(s, false, None);
        }
    }

    pub(super) fn setup_waker(s: &mut App, w: Waker) {
        let queued = Arc::new(AtomicBool::new(false));
        let deliver = Mutex::new(s.deliverer());
        let schedule: Waker = Arc::new(move || {
            if queued.swap(true, Ordering::AcqRel) { return; }
            let clear = Arc::clone(&queued);
            let job: Apply = Box::new(move |app: &mut App, tx: &mut Tx| { clear.store(false, Ordering::Release); let _polled = poll(app, tx); });
            match deliver.lock() { Ok(send) => send(job), Err(poisoned) => (poisoned.into_inner())(job) }
        });
        let ready = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
            st.lazy.schedule_poll = Some(Arc::clone(&schedule));
            st.slot.set_waker(schedule);
            if st.phase == LoadPhase::Initialized { st.slot.value().copied() } else { st.lazy.window_waker = Some(w.clone()); None }
        };
        if let Some(m) = ready { (m.init_state)(s, Some(w)); }
    }

    pub(super) fn schedule_poll_now(s: &App) {
        if let Some(schedule) = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).and_then(|st| st.lazy.schedule_poll.clone()) { schedule(); }
        else { s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll(app, tx); })); }
    }

    fn sync_wake_timer(s: &App, now: f64) {
        let Some(st) = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT) else { return };
        let Some(due) = st.slot.next_wake_at().filter(|d| d.is_finite()) else { st.lazy.wake_gate.disarm(); return };
        if let Some(schedule) = st.lazy.schedule_poll.clone() {
            arm_wake_timer(&st.lazy.wake_gate, schedule, due, now);
        }
    }

    pub(crate) fn request_load(s: &mut App, allow_retry: bool, explicit: bool, mut tx: Option<&mut Tx>) {
        let (changed, settled, need_later) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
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
        if changed { s.kernel.slots.touch(&ANNOTATIONS_SPLIT); }
        if need_later { schedule_poll_now(s); }
        else if let Some(tx) = tx {
            if settled { let _polled = poll(s, tx); } else { sync_wake_timer(s, tx.clock()); if changed { wake_app(s); } }
        }
    }

    pub(crate) fn maybe_schedule_background_load(s: &App) {
        let Some(st) = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT) else { return };
        if st.phase == LoadPhase::Idle && st.slot.is_idle() && !st.lazy.queued_bg_load.replace(true) {
            s.later(Box::new(|app: &mut App, tx: &mut Tx| {
                if let Some(slot) = app.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT) { slot.lazy.queued_bg_load.set(false); }
                if ready_module(app).is_none() { request_load(app, false, false, Some(tx)); }
            }));
        }
    }

    pub(crate) fn request_open(s: &mut App, kind: OpenKind, mut tx: Option<&mut Tx>) {
        if !matches!(Tracked::untracked(&s.route), Route::Session { .. }) { return; }
        let requires_composer = kind.requires_composer();
        if requires_composer && crate::location_missing::replaces_composer(s) { return; }
        let return_focus = tx.as_deref().and_then(|t| t.focused()).map(str::to_owned)
            .filter(|k| !matches!(k.as_str(), "annotations-split-retry" | "annotations-split-reload" | "annotations-split-close"));
        let composer_focused = Tracked::untracked(&s.composer).focused;
        if Tracked::untracked(&s.composer).is_composing() { s.composer.cancel_composition(); }
        if composer_focused { s.composer.focused = false; }
        if let Some(t) = tx.as_deref_mut() && t.focused() == Some("prompt") { t.blur(); }
        // Flush any same-tick route move before capturing `ActionOrigin::nav_index`.
        s.sync_history();
        let origin = ActionOrigin::capture(s);
        let (route, nav_index) = (Tracked::untracked(&s.route).clone(), Tracked::untracked(&s.nav).index());
        let settings_open = s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open());
        let narrow_view = { let _paused = rune::tracked::Paused::new(); s.narrow().then(|| s.narrow_view().to_owned()) };
        let prev_valid = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT)
            .and_then(|st| st.lazy.active_modal()).is_some_and(|c| c.origin_valid(s, false));
        let (is_stale, was_open) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
            let is_stale = is_slot_stale(st);
            let prev = st.lazy.take_modal();
            let was_open = prev_valid && prev.is_some();
            let prev_ctx = prev.filter(|_| prev_valid).map(|c| *c);
            let restore_composer = composer_focused || prev_ctx.as_ref().is_some_and(|c| c.restore_composer);
            let restore_focus = prev_ctx.and_then(|c| c.restore_focus).or(return_focus);
            let ctx = Box::new(ModalOrigin {
                origin, route, nav_index, settings_open, requires_composer, narrow_view, restore_composer, restore_focus,
            });
            if is_stale {
                st.phase = LoadPhase::Failed { stale: true }; st.lazy.explicit_request = false;
                st.lazy.wake_gate.disarm();
                st.lazy.stale_modal = Some(StaleModal { ctx, required_quote_key: kind.required_quote_key() });
            } else { st.lazy.pending_open = Some(Box::new(PendingOpen { ctx, kind })); }
            (is_stale, was_open)
        };
        s.kernel.slots.touch(&ANNOTATIONS_SPLIT);
        touch_annotations(s);
        if is_stale { if !was_open { toast_load_failure(s, SURFACE_NAME, true); } return; }
        request_load(s, true, true, tx);
    }

    pub(super) fn retry_load(s: &mut App, tx: &mut Tx) {
        let valid = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).is_some_and(|st| {
            st.lazy.pending_open.as_deref().is_some_and(|p| p.ctx.origin_valid(s, false)) && st.lazy.active_modal_item_exists(s, false)
        });
        if valid { request_load(s, true, true, Some(tx)); } else { let _cancelled = dismiss_pending(s, false, Some(tx)); }
    }

    fn restore_modal_focus(s: &mut App, ctx: ModalOrigin, restore: bool, tx: Option<&mut Tx>) {
        if !restore || !ctx.origin_valid(s, false) { return; }
        if ctx.restore_composer && composer_dock_visible(s, false) && s.fixture_run.stage.is_none() {
            s.composer.focused = true;
            if let Some(tx) = tx { tx.focus("prompt", false); }
        } else if let Some(key) = ctx.restore_focus && let Some(tx) = tx {
            tx.return_focus(key, tx.focus_visible());
        }
    }

    pub(crate) fn cancel_pending(s: &mut App, restore: bool, tx: Option<&mut Tx>) -> bool {
        let removed = {
            let Some(st) = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT) else { return false };
            let Some(ctx) = st.lazy.take_modal() else { return false };
            st.lazy.explicit_request = false;
            restore_unstarted_phase(st);
            ctx
        };
        s.kernel.slots.touch(&ANNOTATIONS_SPLIT);
        touch_annotations(s);
        restore_modal_focus(s, *removed, restore, tx);
        true
    }

    /// Cancels any active pending/stale modal and clears all deferred UI state (buffered quote
    /// selection, line-comment selection, and handoff), preserving `LoadPhase::Failed { stale }`
    /// when cancelling an unstarted retry.
    pub(crate) fn dismiss_pending(s: &mut App, restore: bool, tx: Option<&mut Tx>) -> bool {
        let (had_any, removed) = {
            let Some(st) = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT) else { return false };
            let removed = st.lazy.take_modal();
            let had_qsel = st.lazy.quote.selection.take().is_some();
            let had_lcsel = st.lazy.pending_lc_selection.take().is_some();
            let had_handoff = st.lazy.pending_lc_handoff.take().is_some();
            if removed.is_some() { st.lazy.explicit_request = false; }
            if st.lazy.active_modal().is_none() { restore_unstarted_phase(st); }
            (removed.is_some() || had_qsel || had_lcsel || had_handoff, removed)
        };
        if !had_any { return false; }
        s.kernel.slots.touch(&ANNOTATIONS_SPLIT);
        touch_annotations(s);
        if let Some(removed) = removed { restore_modal_focus(s, *removed, restore, tx); }
        true
    }

    pub(super) fn forget_server(s: &mut App, key: &ServerKey, permanent: bool) {
        let changed = {
            let Some(st) = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT) else { return };
            let mut changed = if permanent { st.lazy.pending_lc_ops.forget_server(key) } else { st.lazy.pending_lc_ops.prune_dead() };
            if st.lazy.active_modal().is_some_and(|c| c.origin.belongs_to_server(key)) {
                st.lazy.explicit_request = false; changed |= st.lazy.take_modal().is_some();
            }
            if st.lazy.quote.forget_server(key) { changed = true; }
            if st.lazy.pending_lc_selection.as_ref().is_some_and(|sel| sel.origin.belongs_to_server(key)) { st.lazy.pending_lc_selection = None; changed = true; }
            if st.lazy.pending_lc_handoff.as_ref().is_some_and(|h| h.origin.belongs_to_server(key)) { st.lazy.pending_lc_handoff = None; changed = true; }
            if st.lazy.active_modal().is_none() { restore_unstarted_phase(st); }
            changed
        };
        if changed { s.kernel.slots.touch(&ANNOTATIONS_SPLIT); touch_annotations(s); }
    }

    pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
        let Some((needs_step, drops, has_ops)) = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).map(|st| (
            st.slot.is_loading() || st.phase.is_requested(),
            DropFlags {
                modal: st.lazy.active_modal().is_some_and(|c| !c.origin_valid(s, false)) || !st.lazy.active_modal_item_exists(s, false),
                qsel: st.lazy.quote.selection.as_ref().is_some_and(|sel| !sel.is_valid(s)),
                lcsel: st.lazy.pending_lc_selection.as_ref().is_some_and(|sel| !sel.origin.matches_foreground(s) || !active_comment_server_untracked(s, &sel.offer.spot.server)),
                handoff: st.lazy.pending_lc_handoff.as_ref().is_some_and(|h| !h.origin.matches_foreground(s) || !active_comment_server_untracked(s, &h.spot.server)),
            },
            !st.lazy.pending_lc_ops.servers.is_empty(),
        )) else { return false };
        if !needs_step {
            let mut touched = false;
            if (drops.modal || drops.qsel || drops.lcsel || drops.handoff || has_ops)
                && let Some(st) = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT)
            {
                if drops.modal { st.lazy.explicit_request = false; touched |= st.lazy.take_modal().is_some(); }
                if drops.qsel { touched |= st.lazy.quote.selection.take().is_some(); }
                if drops.lcsel { touched |= st.lazy.pending_lc_selection.take().is_some(); }
                if drops.handoff { touched |= st.lazy.pending_lc_handoff.take().is_some(); }
                if has_ops { touched |= st.lazy.pending_lc_ops.prune_dead(); }
            }
            if touched { s.kernel.slots.touch(&ANNOTATIONS_SPLIT); touch_annotations(s); return true; }
            return false;
        }
        let step = step_slot(s, tx, drops);
        if step.changed { s.kernel.slots.touch(&ANNOTATIONS_SPLIT); }
        apply_step(s, step, tx)
    }

    fn step_slot(s: &mut App, tx: &mut Tx, drops: DropFlags) -> PollStep {
        let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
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
            let waker = became_ready.then(|| st.lazy.window_waker.take()).flatten();
            let pending_open = st.lazy.pending_open.take();
            let dropped_stale = st.lazy.stale_modal.take().is_some();
            st.lazy.saved_load_requested = false;
            return PollStep {
                changed: changed || became_ready || pending_open.is_some() || dropped_stale,
                outcome: Outcome::Ready { became_ready }, module: Some(module), waker, pending_open,
                pending_lc_ops: std::mem::take(&mut st.lazy.pending_lc_ops.servers),
                pending_lc_selection: st.lazy.pending_lc_selection.take(),
                pending_lc_handoff: st.lazy.pending_lc_handoff.take(),
                pending_selection: st.lazy.quote.selection.take(),
            };
        }
        let empty = |c, outcome| PollStep {
            changed: c, outcome, module: None, waker: None, pending_open: None,
            pending_lc_ops: Vec::new(), pending_lc_selection: None, pending_lc_handoff: None, pending_selection: None,
        };
        if let Some(stale) = slot_failed_stale(&st.slot) {
            st.lazy.wake_gate.disarm(); st.lazy.queued_bg_load.set(false);
            if stale {
                st.lazy.pending_lc_ops.clear_replayable(); st.lazy.pending_lc_selection = None;
                st.lazy.pending_lc_handoff = None; st.lazy.saved_load_requested = false;
            } else {
                let _dropped = st.lazy.pending_lc_ops.prune_dead();
                if drops.lcsel { st.lazy.pending_lc_selection = None; }
                if drops.handoff { st.lazy.pending_lc_handoff = None; }
            }
            if drops.qsel { st.lazy.quote.selection = None; }
            let (dropped, moved_stale) = if drops.modal { st.lazy.explicit_request = false; (st.lazy.take_modal().is_some(), false) }
            else if stale && let Some(p) = st.lazy.pending_open.take() {
                st.lazy.stale_modal = Some(StaleModal { ctx: p.ctx, required_quote_key: p.kind.required_quote_key() }); (false, true)
            } else { (false, false) };
            let next_phase = LoadPhase::Failed { stale };
            let transitioned = st.phase != next_phase;
            let show_toast = transitioned && !drops.modal && st.lazy.explicit_request && !st.lazy.failure_toast_shown;
            if transitioned { st.phase = next_phase; st.lazy.failure_toast_shown |= show_toast; st.lazy.explicit_request = false; }
            return empty(changed || dropped || moved_stale || transitioned, Outcome::Failed { stale, show_toast });
        }
        let _dropped = st.lazy.pending_lc_ops.prune_dead();
        if drops.qsel { st.lazy.quote.selection = None; }
        if drops.lcsel { st.lazy.pending_lc_selection = None; }
        if drops.handoff { st.lazy.pending_lc_handoff = None; }
        let dropped = if drops.modal { st.lazy.explicit_request = false; st.lazy.take_modal().is_some() } else { false };
        empty(changed || dropped, Outcome::Pending { loading: st.slot.is_loading() })
    }

    fn apply_step(s: &mut App, step: PollStep, tx: &mut Tx) -> bool {
        match step.outcome {
            Outcome::Pending { loading } => { if loading { sync_wake_timer(s, tx.clock()); } step.changed }
            Outcome::Failed { stale, show_toast } => {
                if step.changed { touch_annotations(s); }
                if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
                step.changed
            }
            Outcome::Ready { became_ready } => {
                let Some(module) = step.module else { return step.changed };
                let mut replayed = false;
                if became_ready {
                    (module.init_state)(s, step.waker);
                    touch_annotations(s);
                    if s.persists() { replayed |= (module.lc_poll_saved)(s); }
                }
                replayed |= replay_lc_ops(s, module, step.pending_lc_ops, tx);
                if let Some(sel) = step.pending_selection { replayed |= replay_selection(s, module, sel, tx); }
                if let Some(lc_sel) = step.pending_lc_selection
                    && lc_sel.origin.matches_foreground(s) && s.is_active_comment_server(&lc_sel.offer.spot.server)
                {
                    let now = tx.clock();
                    replayed |= (module.lc_selection_dispatch)(s, selection::Event::Release(lc_sel.offer, now), tx);
                }
                if let Some(h) = step.pending_lc_handoff
                    && h.origin.matches_foreground(s) && s.is_active_comment_server(&h.spot.server)
                {
                    let n = Notes::from_spot(&h.spot);
                    (module.notes.handoff)(&n, s, &h.spot.path, h.handoff, tx);
                    replayed = true;
                }
                if let Some(open) = step.pending_open && open.ctx.origin_valid(s, false) {
                    replayed |= replay_open(s, module, open.kind, tx);
                }
                step.changed || became_ready || replayed
            }
        }
    }
}
