//! Desktop host adapter implementing [`ColdPackHost`], native deferral slot ownership,
//! `ParkedReadiness` conversion, and concrete `App` entrypoints for `opencode-feature-cold-pack`.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;
use std::time::Duration;

use opencode_feature_cold_pack::cold_pack as core_pack;
use opencode_feature_cold_pack::driver::Driver;
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_cold_pack::host::NativePackGate;
use opencode_feature_cold_pack::host::{
    ColdPackHost, ColdPackReadiness, Fingerprint, PackGuard, PackRefs, PageAction,
    ParkedFingerprint, RoutedSession, RunningWork, SessionGuard, UnpackSync,
};
#[cfg(feature = "perf-monitor")]
use opencode_feature_cold_pack::inspect::ColdPackInspector;
#[cfg(not(target_arch = "wasm32"))]
use opencode_kernel::Slot;
use opencode_kit::model::{JobKind, Message, SessionInfo, Transcript};
use opencode_kit::servers::ServerKey;
use rune::time::Instant;
use rune::{Tracked, Tx, Waker};

use super::super::machines::{History, HistoryEvent};
use crate::tick::ParkedReadiness;
use crate::{App, Route};

/// Per-window untracked bounded deferral gate for native desktop cold-pack candidate scans.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct NativePackGateSlot(Cell<NativePackGate>);

#[cfg(not(target_arch = "wasm32"))]
pub(crate) static NATIVE_PACK_GATE: Slot<NativePackGateSlot> = Slot::new();

/// Non-swapping tri-state readiness probe mapped onto `crate::tick::ParkedReadiness` for
/// `session::pages` callers without leaking desktop tick types into `opencode-feature-cold-pack`
/// (free function because `Driver` lives in the foreign feature crate, E0116).
pub(in super::super) fn parked_readiness(
    driver: &Driver,
    pfp: ParkedFingerprint,
    now_inst: Instant,
) -> ParkedReadiness {
    match driver.readiness(pfp, now_inst) {
        ColdPackReadiness::Idle => ParkedReadiness::Idle,
        ColdPackReadiness::ReadyNow => ParkedReadiness::ReadyNow,
        ColdPackReadiness::DueAt(due) => ParkedReadiness::DueAt(due),
    }
}

impl ColdPackHost for App {
    fn refs(&self) -> PackRefs<'_> {
        let pages = Tracked::untracked(&self.pages);
        let active_server = self.checkout.active_untracked();
        let active_session = match Tracked::untracked(&self.route) {
            Route::Session { server, id } if server == active_server => Some(id.as_str()),
            _ => None,
        };
        PackRefs {
            driver: &pages.cold_pack,
            near_top: pages.near_top.as_ref(),
            transcripts: Tracked::untracked(&self.transcripts),
            sessions: Tracked::untracked(&self.sessions),
            running: Tracked::untracked(&self.running),
            ends: Tracked::untracked(&self.timeline_fx.ends),
            line_hold: Tracked::untracked(&self.timeline_fx.line_hold),
            active_session,
        }
    }

    fn parent_of(&self, id: &str) -> Option<&str> {
        self.session_untracked(id).and_then(|s| s.parent.as_deref())
    }

    fn active_server(&self) -> &ServerKey {
        crate::servers::runtime::active(self)
    }

    fn routed_session(&self) -> Option<RoutedSession<'_>> {
        let Route::Session { id, .. } = &*self.route else {
            return None;
        };
        Some(RoutedSession {
            id: id.as_str(),
            revert: self.session(id).and_then(SessionInfo::revert),
        })
    }

    fn reconcile_near_top(
        &self,
        id: &str,
        at_end_or_due: bool,
        landed_this_poll: bool,
        rect_near: Option<bool>,
    ) -> bool {
        let (is_near, touched) = self.pages.near_top.borrow_mut().reconcile_poll(
            id,
            at_end_or_due,
            landed_this_poll,
            rect_near,
        );
        if touched {
            Tracked::touch(self.pages.near_top_track.as_ref());
        }
        is_near
    }

    fn fingerprint(&self) -> Fingerprint {
        let slots = &self.kernel.slots;
        // Omit `transcripts` and `line_hold` versions so streaming deltas never trigger scans;
        // `turn_or_tool_settled_seq` advances only on turn appends and tool/step settlements.
        Fingerprint {
            route_ver: Tracked::version(&self.route),
            ends_ver: Tracked::version(&self.timeline_fx.ends),
            running_ver: Tracked::version(&self.running),
            starts_ver: Tracked::version(&self.queue.starts),
            sessions_ver: crate::session_cost::sessions_structural_version(self),
            find_ver: slots.try_tracked(&crate::find::FIND).map_or(0, Tracked::version),
            fork_ver: slots.try_tracked(&crate::fork::FORK).map_or(0, Tracked::version),
            jump_ver: slots.try_tracked(&crate::message_nav::JUMP).map_or(0, Tracked::version),
            rewind_ver: slots.try_tracked(&crate::rewind::REWIND).map_or(0, Tracked::version),
            transcripts_len: Tracked::untracked(&self.transcripts).len(),
            unpack_seq: self.transcript_edits.unpack_seq(),
            turn_or_tool_settled_seq: self.transcript_edits.turn_or_tool_settled_seq(),
            active_server_ver: self.checkout.version(),
        }
    }

    fn guard(&self, kind: PackGuard) -> bool {
        match kind {
            PackGuard::OpeningOrTraceHeld => {
                Tracked::untracked(&self.opening).is_some()
                    || crate::launch::trace::held().is_some()
            }
            PackGuard::ResizeOrScrollActive => {
                crate::tick::is_resize_dragging(self) || crate::tick::is_scroll_or_drag_active()
            }
            PackGuard::ModalOpen => {
                let slots = &self.kernel.slots;
                slots.try_untracked(&crate::find::FIND).is_some_and(|f| f.is_open())
                    || slots.try_untracked(&crate::fork::FORK).is_some_and(|f| f.is_open())
                    || slots.try_untracked(&crate::message_nav::JUMP).is_some_and(|j| j.open())
                    || slots
                        .try_untracked(&crate::rewind::REWIND)
                        .is_some_and(|r| r.menu.is_some())
            }
            PackGuard::AnyOtherLiveWindow => {
                crate::windows::any_other_live_window(&Tracked::untracked(&self.window).id)
            }
            PackGuard::SessionTimelineVisible => crate::view::session_timeline_visible(self),
        }
    }

    fn session_guard(&self, id: &str, kind: SessionGuard) -> bool {
        match kind {
            SessionGuard::HasPendingStart => Tracked::untracked(&self.queue.starts).has(id),
            SessionGuard::BlockedStructural => {
                let pages = Tracked::untracked(&self.pages);
                let starts = Tracked::untracked(&self.queue.starts);
                let server = pages.server();
                let rewind = self.kernel.slots.try_untracked(&crate::rewind::REWIND);
                let forking = self
                    .kernel
                    .slots
                    .try_untracked(&crate::fork::FORK)
                    .and_then(|f| f.forking_session());

                starts.has(id)
                    || pages.gap(id)
                    || pages.bridges.contains_key(id)
                    || matches!(
                        pages.histories.get(server, id),
                        Some(
                            History::Expanding { .. }
                                | History::Filling { .. }
                                | History::Loading { .. }
                        )
                    )
                    || self.session_untracked(id).is_some_and(SessionInfo::has_revert)
                    || self.composer_ext.attach.echoes.iter().any(|(s, _, _)| s.as_str() == id)
                    || rewind.is_some_and(|r| r.busy(id))
                    || forking == Some(id)
            }
            SessionGuard::CanFillHistory => {
                let pages = Tracked::untracked(&self.pages);
                pages.pool.is_some()
                    && matches!(
                        pages.histories.get(pages.server(), id),
                        Some(History::Idle { .. } | History::Failed { .. })
                    )
            }
            SessionGuard::ReturnHistoryExhausted => {
                self.pages.sync.live(id)
                    && matches!(
                        self.pages.histories.get(self.pages.server(), id),
                        Some(History::Exhausted)
                    )
                    && !self.pages.bridges.contains_key(id)
                    && !self.pages.is_fetching_newest(id)
                    && !self.pages.gap(id)
                    && !self
                        .pages
                        .pool
                        .as_ref()
                        .is_some_and(super::super::Pages::has_pending_results)
            }
        }
    }

    fn other_windows_shown(&self) -> Vec<String> {
        let server = self.checkout.active_untracked();
        let mut shown = crate::windows::other_windows_shown(&Tracked::untracked(&self.window).id, server);
        shown.extend(crate::view::splits::previews(self, server).map(str::to_owned));
        shown
    }

    fn any_running_work(&self, id: &str, visit: &mut dyn FnMut(RunningWork<'_>) -> bool) -> bool {
        let Some(shells) = self.kernel.slots.try_untracked(&crate::subagents::SHELLS) else {
            return false;
        };
        for r in shells.running().iter().filter(|r| r.session.as_str() == id) {
            if visit(RunningWork::Shell { id: r.id.as_str(), call: r.call.as_str() }) {
                return true;
            }
        }
        let active_server = self.checkout.active_untracked();
        if let Some(tr) = shells.jobs.get(active_server.as_str()) {
            for j in tr.running().filter(|j| j.owner() == id) {
                let shell_id = match &j.kind {
                    JobKind::Shell { shell_id, .. } if !shell_id.is_empty() => {
                        Some(shell_id.as_str())
                    }
                    _ => None,
                };
                if visit(RunningWork::Job { id: j.id.as_str(), shell_id }) {
                    return true;
                }
            }
        }
        false
    }

    fn unpacked_at(&self, id: &str) -> Option<Instant> {
        self.transcript_edits.unpacked_at(id)
    }

    fn transcript_own_version(&self, id: &str) -> u64 {
        self.transcript_edits.own_version(
            Tracked::id(&self.transcripts),
            Tracked::version(&self.transcripts),
            id,
            true,
        )
    }

    fn transcript_changed_from(&self, id: &str, since: u64) -> Option<usize> {
        self.transcript_edits.changed_from(
            Tracked::id(&self.transcripts),
            Tracked::version(&self.transcripts),
            id,
            Tracked::untracked(&self.transcripts).contains_key(id),
            since,
        )
    }

    fn sync_unpacked(
        &mut self,
        now: Instant,
        max_age: Duration,
        mode: UnpackSync,
    ) -> Vec<(String, Instant)> {
        let transcripts = Tracked::untracked(&self.transcripts);
        match mode {
            UnpackSync::Prune => {
                self.transcript_edits.prune_unpacked(transcripts, now, max_age);
                Vec::new()
            }
            UnpackSync::Collect => self.transcript_edits.sync_unpacked(transcripts, now, max_age),
        }
    }

    fn edit_transcript(
        &mut self,
        id: &str,
        edit: &mut dyn FnMut(&mut Transcript) -> Option<usize>,
    ) {
        self.transcript_edits.edit(&mut self.transcripts, id, |t| (edit(t), ()));
    }

    fn drop_messages_off_ui(&self, messages: Vec<Message>) {
        if !messages.is_empty() {
            opencode_ui::drop_off_ui(messages);
        }
    }

    fn async_waker(&self) -> Option<Waker> {
        (!crate::headless() || crate::harness_writes())
            .then(|| {
                Tracked::untracked(&self.waker)
                    .clone()
                    .or_else(|| Tracked::untracked(&self.pages).wake.borrow().clone())
            })
            .flatten()
    }

    fn page_action(&mut self, id: &str, action: PageAction, tx: &mut Tx) -> bool {
        match action {
            PageAction::NoteLanded => {
                self.pages.note_page_landed(id, tx);
                false
            }
            PageAction::LandOrProgress => {
                self.pages.note_page_landed(id, tx);
                if self.land_place(id, tx) {
                    return true;
                }
                self.timeline_fx.ends.progress(id);
                false
            }
            PageAction::NoteLandedAndProgress => {
                self.pages.note_page_landed(id, tx);
                self.timeline_fx.ends.progress(id);
                false
            }
            PageAction::ForgetReturn => {
                self.timeline_fx.ends.forget(id);
                false
            }
            PageAction::RequestOlder => {
                self.pages.pool.is_some()
                    && self.step_history(id, HistoryEvent::NearTop { now: Instant::now() }, tx)
            }
        }
    }

    fn touch_pages(&self) {
        Tracked::touch(&self.pages);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn native_pack_gate(&self) -> &Cell<NativePackGate> {
        &self.kernel.slots.untracked(&NATIVE_PACK_GATE).0
    }
}

impl App {
    /// Unpacks every cold chunk for `id` (used for Ctrl+F, Jump to message, Fork, Rewind, nav).
    pub(crate) fn unpack_all_cold(&mut self, id: &str) -> bool {
        core_pack::unpack_all_cold(self, id)
    }

    /// Unpacks the cold suffix needed for a staged/committed revert `boundary`.
    pub(crate) fn unpack_cold_for_revert(&mut self, id: &str, boundary: &str) -> bool {
        core_pack::unpack_cold_for_revert(self, id, boundary)
    }

    /// Unpacks local cold chunks within a 4 ms frame budget toward a saved scroll place, then
    /// reads older HTTP history a page at a time.
    pub(crate) fn read_toward_place(&mut self, id: &str, tx: &mut Tx) -> bool {
        core_pack::read_toward_place(self, id, tx)
    }

    /// Unpack one cold chunk first, then use the same older-page request for Find and scrolling.
    pub(crate) fn read_older(&mut self, id: &str, tx: &mut Tx) -> bool {
        core_pack::read_older(self, id, tx)
    }

    /// A pinned page with nowhere to scroll still needs history.
    pub(in super::super) fn needs_history_fill(&self, id: &str, landed: bool) -> bool {
        core_pack::needs_history_fill(self, id, landed)
    }

    /// Unpacks one local cold chunk first before sending an older HTTP history request when the
    /// open session's timeline nears the top (`NearTopState`).
    pub(in super::super) fn load_older(&mut self, tx: &mut Tx, landed_this_poll: bool) -> bool {
        core_pack::load_older(self, tx, landed_this_poll)
    }

    /// Calm-tick incremental driver: packs at most one `~64 KiB` chunk of complete turns per poll.
    pub(in super::super) fn poll_cold_pack(&mut self, tx: &mut Tx) -> bool {
        core_pack::poll_cold_pack(self, tx)
    }

    /// Read-only cold-pack classification context for export-time transcript attribution.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn cold_pack_inspector(&self) -> ColdPackInspector<'_> {
        ColdPackInspector::capture(self)
    }
}
