//! Desktop host adapter for `opencode-feature-history::fork` (`features/history`).
//!
//! Lightweight metadata (`FORK_OVERLAY_ID`, `ForkState`) and the `FORK` slot stay in `main.wasm`
//! because unmodified callers read `FORK` via `StateSlots::get` / `untracked`; modal rendering,
//! keyboard handling, and fork execution sit behind `#[rune::split("history")]` in [`split`].

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

pub(crate) mod split;

pub use opencode_feature_history::fork::{FORK_OVERLAY_ID, ForkState};

use opencode_feature_history::fork::{ForkHost, history};
use opencode_feature_history::rewind::SavedDraft;
use opencode_kit::client::Write;
use opencode_kit::model::{SessionInfo, Transcript};
use opencode_kit::wire_error::WireError;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::Key;
use rune::{KeyEvent, Tx};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use split::{HistoryOverlay, PendingAction};
use crate::pickers::PickerHost as _;
use crate::{App, Route, Source};

pub(crate) static FORK: opencode_kernel::Slot<ForkState> = opencode_kernel::Slot::new();

/// Whether `session` still has older unloaded messages behind its history cursor or boot preview.
pub(crate) fn has_unloaded_history(s: &App, session: &str) -> bool {
    rune::Tracked::untracked(&s.pages).more_above(session)
        || rune::Tracked::untracked(&s.launch).cold_transcripts.get(session).copied().unwrap_or(false)
}

pub(crate) fn before_fork_open_app(s: &mut App) -> bool {
    // Replacing an open or dispatching palette inherits its focus-return origin
    // (`packages/ui/src/context/dialog-machine.ts:5-8,166-181`,
    // `packages/app/src/session/commands/use-session-commands.tsx:286-292`).
    let restore = s.composer.focused || s.kernel.slots.get(&crate::switcher::SWITCHER).restore_composer();
    s.close_jump_dialog(false);
    s.close_picker(false);
    s.close_switcher(false);
    s.close_project_switcher(false);
    s.close_message_menu();
    s.composer.focused = false;
    restore
}

/// Delivers a settled `TicketKind::Fork` response to the split `history` chunk when loaded.
pub fn settled(s: &mut App, attempt: u32, result: Result<Option<SessionInfo>, WireError>, tx: &mut Tx) {
    if let Some(m) = split::ready_module(s) {
        (m.fork_settled)(s, attempt, result, tx);
    }
}

impl ForkHost for App {
    fn fork(&self) -> &ForkState {
        self.kernel.slots.get(&FORK)
    }

    fn fork_mut(&mut self) -> &mut ForkState {
        self.kernel.slots.get_mut(&FORK)
    }

    fn is_session_open(&self, session: &str) -> bool {
        *self.route == Route::here(session.to_owned())
    }

    fn session(&self, session: &str) -> Option<&SessionInfo> {
        App::session(self, session)
    }

    fn upsert_session_front(&mut self, session: SessionInfo) {
        match self.sessions.iter_mut().find(|x| x.id == session.id) {
            Some(slot) => *slot = session,
            None => self.sessions.insert(0, session),
        }
    }

    fn transcript(&self, session: &str) -> Option<&Transcript> {
        self.transcripts.get(session)
    }

    fn transcript_summary_version(&self, session: &str) -> Option<u64> {
        Some(self.own_transcript_summary_version(session))
    }

    fn insert_transcript(&mut self, session: String, transcript: Transcript) {
        self.transcript_edits.edit_or_insert(&mut self.transcripts, &session, |t, _| {
            *t = transcript;
            (Some(0), ())
        });
    }

    fn open_session(&mut self, session: &str, tx: &mut Tx) {
        self.open(session, tx);
    }

    fn apply_draft(&mut self, session: &str, draft: SavedDraft) {
        App::apply_draft(self, session, draft);
    }

    fn mention_title(&self, session_id: &str) -> Option<String> {
        App::mention_title(self, session_id)
    }

    fn resolve_skill_id(&self, name_or_id: &str) -> Option<&str> {
        crate::mentions::resolve_skill_id(self, name_or_id)
    }

    fn is_simulated(&self) -> bool {
        self.fixture_run.stage.is_some() || matches!(*self.source, Source::Fixture)
    }

    fn send_write(&mut self, write: Write) -> bool {
        App::write(self, write)
    }

    fn status_text(&self) -> &str {
        &self.diag.status
    }

    fn format_wire_error(&self, err: &WireError) -> String {
        crate::errors::said(self, "", err)
    }

    fn before_fork_open(&mut self) -> bool {
        before_fork_open_app(self)
    }

    fn restore_composer_focus(&mut self, focused: bool) {
        self.composer.focused = focused && self.has_composer();
    }

    fn more_above(&self, session: &str) -> bool {
        has_unloaded_history(self, session)
    }

    fn all_pages_loaded(&self, session: &str) -> bool {
        self.pages.first_read_done(session)
            && !has_unloaded_history(self, session)
            && !self.transcripts.get(session).is_some_and(Transcript::has_cold)
    }

    fn active_server(&self) -> opencode_kit::servers::ServerKey {
        crate::servers::runtime::active(self).clone()
    }

    fn spawn_history_load(&mut self, request: history::HistoryRequest) -> bool {
        let Source::Live { server, .. } = &*self.source else { return false };
        let server = server.clone();
        let expected_server = request.server.clone();
        let expected_base = server.base.clone();
        let deliver = self.deliverer();
        opencode_kit::async_task::spawn_async("fork-history", async move {
            let reply = history::fetch(&server, &request).await;
            deliver(Box::new(move |s: &mut App, _tx: &mut Tx| {
                let same_source = matches!(&*s.source, Source::Live { server, .. } if server.base == expected_base);
                if same_source && crate::servers::runtime::same_peer_key(crate::servers::runtime::active(s), &expected_server) {
                    history::apply_reply(s, reply);
                }
            }));
        })
        .is_ok()
    }

    fn handle_shortcut(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        self.shortcut(ev, tx)
    }
}

impl App {
    pub fn can_fork_session(&self) -> bool {
        if let Some(m) = split::ready_module(self) {
            return (m.fork_can_session)(self);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            let Some(id) = self.active_session_id() else { return false };
            if self.session(id).is_some_and(|i| i.parent.is_some()) {
                return false;
            }
            if has_unloaded_history(self, id) {
                return true;
            }
            let Some(t) = self.transcripts.get(id) else { return false };
            match self.session(id).and_then(SessionInfo::revert) {
                None => t.has_user_message(),
                Some(b) => !t.visible_user_message_ids(Some(b)).is_empty(),
            }
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        false
    }

    pub fn fork_from(&mut self, session: &str, message_id: &str, tx: &mut Tx) -> bool {
        if let Some(m) = split::ready_module(self) {
            self.unpack_all_cold(session);
            return (m.fork_from)(self, session, message_id, tx);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if self.session(session).is_some_and(|i| i.parent.is_some()) {
                return false;
            }
            split::enqueue_explicit(
                self,
                Some(session),
                PendingAction::ForkFrom { session: session.to_owned(), message_id: message_id.to_owned() },
                tx,
            );
            true
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        false
    }

    pub fn open_fork_dialog(&mut self, tx: &mut Tx) -> bool {
        if let Some(m) = split::ready_module(self) {
            let id = self.active_session_id().map(str::to_owned);
            split::unpack_if(self, id);
            return (m.fork_open)(self, tx);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if !self.can_fork_session() {
                return false;
            }
            split::open_pending_modal(self, HistoryOverlay::Fork, tx);
            true
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        false
    }

    pub fn close_fork_dialog(&mut self, restore_focus: bool) {
        if let Some(m) = split::ready_module(self) {
            (m.fork_close)(self, restore_focus);
            return;
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            let _closed = split::cancel_pending_modal(self, HistoryOverlay::Fork, restore_focus);
        }
    }

    pub fn fork_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if let Some(m) = split::ready_module(self) {
            return (m.fork_key)(self, ev, tx);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if ev.key == Key::Escape && split::cancel_pending_modal(self, HistoryOverlay::Fork, true) {
            tx.instant();
            return true;
        }
        false
    }
}
