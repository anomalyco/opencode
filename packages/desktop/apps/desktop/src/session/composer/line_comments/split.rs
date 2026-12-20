//! Lazy Wasm split boundary (`#[rune::split("annotations")]`) for `opencode-feature-annotations`
//! (timeline/Markdown/terminal quote toolbar, composer comment cards, floating quote-comment
//! editor, and code/diff line comments).
//!
//! `QUOTE`, `QUOTE_MORE`, `LINE_COMMENTS`, and lightweight synchronous predicates/types stay in
//! `main.wasm` with zero `dyn QuoteHost` or `dyn LineCommentsHost` vtable references. On native
//! desktop and unsplit web builds, [`eager_module`] returns the initialized `Copy` vtable
//! synchronously in zero frames.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod pending;
pub(crate) mod vtable;

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

use opencode_feature_annotations::line_comments::{Discarded, Spot, machine, selection};
use opencode_feature_annotations::quote::comment::{Config, FieldEvent};
use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, Mods, Tx, Waker};
use session_view::palette::Pal;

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

pub(super) fn render_quote_editor_overlay(s: &App, cx: &mut Cx<App>) -> Vec<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().quote_editor_view)(s, &crate::palette::pal(s.dark(cx)), cx).into_iter().collect() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_editor_view)(s, &crate::palette::pal(s.dark(cx)), cx).into_iter().collect() }
    else { lazy::render_pending_overlay(s, cx) }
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
    if ready_module(s).is_some() { s.kernel.slots.get(&crate::quote::QUOTE).offered() } else { lazy::is_open(s) }
}

pub(super) fn is_comment_selection_escape_open(s: &App) -> bool {
    let loaded = || matches!(s.kernel.slots.get(&LINE_COMMENTS).selection, selection::State::Settling { .. } | selection::State::Shown(_));
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { loaded() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if ready_module(s).is_some() { loaded() } else { lazy::has_pending_lc_selection(s) }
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
pub(super) fn selection_toolbar(s: &App, p: &Pal, cx: &mut Cx<App>) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().lc_selection_toolbar)(s, p, cx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.lc_selection_toolbar)(s, p, cx) } else { let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT); None }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod lazy {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use opencode_feature_annotations::line_comments::{Discarded, Spot, machine, selection};
    use opencode_feature_annotations::quote::comment::Anchor;
    use opencode_i18n::t;
    use opencode_kit::servers::ServerKey;
    use opencode_ui::popover::{self, MENU};
    use rune::lazy::{LazyError, LazyView};
    use rune::split::SplitError;
    use rune::{Align, Cx, El, Tracked, Transition, Tx, Waker, col, el, row, text};
    use rune_kit::ButtonVariant;
    use rune_kit::diff::Side;
    use session_view::palette::Pal;

    use super::pending::{PendingLcHandoff, PendingLcOps, PendingLcSelection, ServerLcOps, WakeGate, replay_lc_ops, replay_open};
    use super::vtable::{AnnotationsModule, Notes};
    use super::{ANNOTATIONS_SPLIT, AnnotationsSplit, LINE_COMMENTS, ready_module};
    use crate::jobs::Apply;
    use crate::palette::kit;
    use crate::quote::split::lazy::{PendingSelection, QuoteLazy, replay_selection};
    use crate::surfaces::split::{
        ActionOrigin, LoadPhase, reload_browser_page, skeleton_bar, slot_failed_stale,
        toast_load_failure, wake_app,
    };
    use crate::{App, Route, Source, widgets};

    const SURFACE_NAME: &str = "Comments";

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
            let location_ok = if tracked { !crate::location_missing::replaces_composer(s) }
                else { let _paused = rune::tracked::Paused::new(); !crate::location_missing::replaces_composer(s) };
            if !location_ok { return false; }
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
        fn active_modal(&self) -> Option<&ModalOrigin> {
            self.pending_open.as_deref().map(|p| &*p.ctx).or_else(|| self.stale_modal.as_ref().map(|m| &*m.ctx))
        }
        fn required_quote_key(&self) -> Option<(u64, bool)> {
            self.pending_open.as_deref().and_then(|p| p.kind.required_quote_key())
                .or_else(|| self.stale_modal.as_ref().and_then(|m| m.required_quote_key))
        }
        fn active_modal_item_exists(&self, s: &App, tracked: bool) -> bool {
            let Some((key, must_be_quote)) = self.required_quote_key() else { return true };
            let q = if tracked { Some(s.kernel.slots.get(&crate::quote::QUOTE)) } else { s.kernel.slots.try_untracked(&crate::quote::QUOTE) };
            q.is_some_and(|q| q.items.iter().any(|it| it.key == key && (!must_be_quote || it.comment.quote().is_some())))
        }
        fn active_anchor(&self) -> String {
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
        pub(super) pending_lc_selection: Option<PendingLcSelection>, pub(super) pending_lc_handoff: Option<PendingLcHandoff>,
        pending_selection: Option<PendingSelection>,
    }

    struct DropFlags { modal: bool, qsel: bool, lcsel: bool, handoff: bool }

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
    fn restore_unstarted_phase(st: &mut AnnotationsSplit) {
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
    pub(super) fn has_pending_lc_selection(s: &App) -> bool {
        s.kernel.slots.get(&ANNOTATIONS_SPLIT).lazy.pending_lc_selection.as_ref()
            .is_some_and(|sel| sel.origin.matches_foreground(s) && s.is_active_comment_server(&sel.offer.spot.server))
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

    fn schedule_poll_now(s: &App) {
        if let Some(schedule) = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).and_then(|st| st.lazy.schedule_poll.clone()) { schedule(); }
        else { s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll(app, tx); })); }
    }

    fn sync_wake_timer(s: &App, now: f64) {
        let Some(st) = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT) else { return };
        let Some(due) = st.slot.next_wake_at().filter(|d| d.is_finite()) else { st.lazy.wake_gate.disarm(); return };
        let (Some(window), Some(schedule)) = (web_sys::window(), st.lazy.schedule_poll.clone()) else { return };
        let Some(id) = st.lazy.wake_gate.arm(due.to_bits(), now >= due) else { return };
        let gate = Arc::clone(&st.lazy.wake_gate);
        let delay_ms = ((due - now).max(0.0) * 1000.0).ceil().clamp(1.0, 300_000.0);
        let mut scheduled = false;
        let promise = js_sys::Promise::new(&mut |resolve, _| {
            if let Ok(val) = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("setTimeout"))
                && let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(val)
                && func.call2(&window, &resolve, &wasm_bindgen::JsValue::from_f64(delay_ms)).is_ok() { scheduled = true; return; }
            drop(resolve.call0(&wasm_bindgen::JsValue::UNDEFINED));
        });
        if !scheduled { gate.mark_failed(id); return; }
        wasm_bindgen_futures::spawn_local(async move { drop(wasm_bindgen_futures::JsFuture::from(promise).await); if gate.take_fired(id) { schedule(); } });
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

    pub(crate) fn request_open(s: &mut App, kind: OpenKind, tx: Option<&mut Tx>) {
        if !matches!(Tracked::untracked(&s.route), Route::Session { .. }) || crate::location_missing::replaces_composer(s) { return; }
        let return_focus = tx.as_deref().and_then(|t| t.focused()).map(str::to_owned)
            .filter(|k| !matches!(k.as_str(), "annotations-split-retry" | "annotations-split-reload" | "annotations-split-close"));
        let composer_focused = Tracked::untracked(&s.composer).focused;
        // Flush any same-tick route move before capturing `ActionOrigin::nav_index`.
        s.sync_history();
        let origin = ActionOrigin::capture(s);
        let (route, nav_index) = (Tracked::untracked(&s.route).clone(), Tracked::untracked(&s.nav).index());
        let settings_open = s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open());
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
            let ctx = Box::new(ModalOrigin { origin, route, nav_index, settings_open, restore_composer, restore_focus });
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

    fn retry_load(s: &mut App, tx: &mut Tx) {
        let valid = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).is_some_and(|st| {
            st.lazy.pending_open.as_deref().is_some_and(|p| p.ctx.origin_valid(s, false)) && st.lazy.active_modal_item_exists(s, false)
        });
        if valid { request_load(s, true, true, Some(tx)); } else { let _cancelled = cancel_pending(s, false, Some(tx)); }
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
        let ctx = *removed;
        if !restore || !ctx.origin_valid(s, false) { return true; }
        if ctx.restore_composer && s.has_composer() && !crate::location_missing::replaces_composer(s) && s.fixture_run.stage.is_none() { s.composer.focused = true; }
        else if let Some(key) = ctx.restore_focus && let Some(tx) = tx { tx.return_focus(key, tx.focus_visible()); }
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
                if drops.handoff { st.lazy.pending_lc_handoff = None; }
                if has_ops { let _dropped = st.lazy.pending_lc_ops.prune_dead(); }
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

    fn dismiss_scrim() -> El {
        el().key("annotations-split-dismiss").a11y_hidden().absolute(0.0, 0.0).w_full().h_full()
            .transition(Transition::none())
            .on_background_press(|s: &mut App, tx: &mut Tx| { tx.instant(); let _cancelled = cancel_pending(s, false, Some(tx)); })
    }
    fn skeleton(p: &Pal) -> El {
        col().key("annotations-split-skeleton").w_full().padding(14.0).gap(10.0)
            .child(skeleton_bar(p, 140.0, 12.0, 0.8)).child(skeleton_bar(p, 210.0, 10.0, 0.5)).child(skeleton_bar(p, 160.0, 10.0, 0.4))
    }
    fn failed(p: &Pal, err: &LazyError<SplitError>) -> El {
        let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
        let title = if stale { "A new version is available" } else { "Couldn't load comments" };
        let detail = if stale { "Reload the page to open comments with the latest build." }
            else if matches!(err, LazyError::TimedOut) { "Loading timed out. Check your connection and try again." }
            else { "Check your connection and try again." };
        let k = &kit(p);
        let primary = if stale {
            widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
                .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); if !reload_browser_page() { toast_load_failure(s, SURFACE_NAME, true); } })
                .build(k).key("annotations-split-reload")
        } else {
            widgets::button(t!("common.retry"), ButtonVariant::Contrast)
                .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); retry_load(s, tx); })
                .build(k).key("annotations-split-retry")
        };
        let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); let _cancelled = cancel_pending(s, true, Some(tx)); })
            .build(k).key("annotations-split-close");
        col().key("annotations-split-failed").w_full().padding(14.0).gap(10.0)
            .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
            .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
            .child(row().gap(8.0).pt(2.0).child(primary).child(close))
    }

    pub(super) fn render_pending_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
        let split = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        let Some(ctx) = split.lazy.active_modal() else { return Vec::new() };
        if !ctx.origin_valid(s, true) || !split.lazy.active_modal_item_exists(s, true) { schedule_poll_now(s); return Vec::new(); }
        let Route::Session { server, .. } = &*s.route else { schedule_poll_now(s); return Vec::new(); };
        if !crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s)) { schedule_poll_now(s); return Vec::new(); }
        if split.slot.value().is_some() { schedule_poll_now(s); }
        let p = &crate::palette::pal(s.dark(cx));
        let title = t!("session.quote.addComment");
        let body = LazyView::new(&split.slot).region("annotations-split-region", title).region_role("group")
            .placeholder(|| skeleton(p)).failed(|err| failed(p, err)).ready(|_| skeleton(p)).finish().w_full();
        let surface = popover::surface::<App>(p, MENU, "annotations-split-surface", title).w(280.0).child(body);
        let anchor = split.lazy.active_anchor();
        vec![dismiss_scrim(), popover::place(&s.diag.knobs, surface, &anchor, rune::Side::Top, Align::Start, 8.0)]
    }
}
