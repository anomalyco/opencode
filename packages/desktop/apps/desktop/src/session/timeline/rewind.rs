//! Desktop host adapter for `opencode-feature-history::rewind` (`features/history`).
//!
//! `SavedDraft`, `UndoRewind`, `Entry`, `RewindState`, and the synchronous user-bubble hover
//! trigger stay in `main.wasm`; rewind/undo/redo rollback logic and limit-recall sit behind
//! `#[rune::split("history")]` in `crate::fork::split`.

pub use opencode_feature_history::rewind::{Entry, RewindState, SavedDraft, UndoRewind};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use std::hash::{Hash, Hasher};

use opencode_feature_history::rewind::{self, RewindHost};
use opencode_kit::client::Write;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_kit::client::PathAttachment;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_kit::model::{self, Attachment, CommentOrigin, DiffSide, Message, NoticeKind, PromptComment};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_runtime::{ContextFile, DehydratedFile};
use opencode_kit::model::{Inbox, SessionInfo, Transcript};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_ui::popup::Item;
use opencode_ui::popup::Menu;
use rune::{El, Tx};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::{icon, row};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune_theme_opencode::icons as ic;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rustc_hash::FxHasher;
use serde_json::Value;
use session_view::palette::Pal;

use crate::fork::split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::fork::split::PendingAction;
use crate::{App, Source};

pub(crate) static REWIND: opencode_kernel::Slot<RewindState> = opencode_kernel::Slot::new();

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
const RECENT_FAILURE_MS: i64 = 60_000;

/// Split-aware limit-recall facade (defers to the `history` chunk only on matching refusals).
pub mod limit_recall {
    use serde_json::Value;
    use crate::App;
    use crate::fork::split;
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    use crate::fork::split::PendingAction;

    pub fn recall_on_limit(s: &mut App, session: &str, data: &Value) -> bool {
        if let Some(m) = split::ready_module(s) { return (m.rewind_recall_on_limit)(s, session, data); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if super::is_recallable_limit_event(data) {
            split::enqueue_background(s, session, PendingAction::RecallOnLimit { session: session.to_owned(), data: data.clone() });
        }
        false
    }

    pub fn recall_recent_limit(s: &mut App, session: &str) -> bool {
        if let Some(m) = split::ready_module(s) { return (m.rewind_recall_recent_limit)(s, session); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if super::has_recent_limit_failure(s, session) {
            split::enqueue_background(s, session, PendingAction::RecallRecentLimit { session: session.to_owned() });
        }
        false
    }
}

pub fn user_actions(s: &App, p: &Pal, session: &str, id: &str) -> Option<El> {
    if let Some(m) = split::ready_module(s) { return (m.rewind_user_actions)(s, p, session, id); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { unloaded_user_actions(s, p, session, id) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { None }
}

pub fn user_actions_version(s: &App, session: &str, id: &str) -> u64 {
    if let Some(m) = split::ready_module(s) { return (m.rewind_user_actions_version)(s, session, id); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { unloaded_user_actions_version(s, session, id) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { 0 }
}

pub fn message_items(s: &App, session: &str, mid: &str, menu: Menu) -> Option<Menu> {
    if let Some(m) = split::ready_module(s) { return (m.rewind_message_items)(s, session, mid, menu); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { unloaded_message_items(s, session, mid, menu) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { None }
}

pub fn run_message_item(s: &mut App, sid: &str, mid: &str, id: &str, tx: &mut Tx) {
    if let Some(m) = split::ready_module(s) { (m.rewind_run_message_item)(s, sid, mid, id, tx); return; }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    unloaded_run_message_item(s, sid, mid, id, tx);
}

pub fn inbox_changed(s: &mut App, sid: &str) {
    if let Some(m) = split::ready_module(s) { (m.rewind_inbox_changed)(s, sid); }
}

pub fn read_sessions(s: &mut App) {
    if let Some(m) = split::ready_module(s) { (m.rewind_read_sessions)(s); }
}

pub fn reported(ty: &str, data: &Value) -> Option<Option<String>> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { rewind::reported(ty, data) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        match ty {
            "session.revert.staged" => Some(data["revert"]["messageID"].as_str().map(str::to_owned)),
            "session.revert.cleared" | "session.revert.committed" => Some(None),
            _ => None,
        }
    }
}

pub fn landed(s: &mut App, ty: &str, data: &Value, sid: &str) -> Option<Option<String>> {
    split::ready_module(s).and_then(|m| (m.rewind_landed)(s, ty, data, sid))
}

impl RewindHost for App {
    fn assistive(&self) -> bool { crate::speech::listening(self) }
    fn rewind(&self) -> &RewindState { self.kernel.slots.get(&REWIND) }
    fn rewind_mut(&mut self) -> &mut RewindState { self.kernel.slots.get_mut(&REWIND) }
    fn revert_files_preference(&self) -> Option<bool> { self.settings.revert_files.files() }
    fn remember_revert_files(&mut self, files: bool) { self.change_settings(|s| s.revert_files = crate::settings::RevertFiles::of(files)); }
    fn session(&self, session: &str) -> Option<&SessionInfo> { App::session(self, session) }

    fn set_session_revert(&mut self, session: &str, revert: Option<String>) {
        if let Some(boundary) = revert.as_deref() { self.unpack_cold_for_revert(session, boundary); }
        if let Some(info) = self.sessions.iter_mut().find(|i| i.id == session) { info.set_revert(revert); }
    }

    fn set_session_revert_files(&mut self, session: &str, has_files: bool) {
        if let Some(info) = self.sessions.iter_mut().find(|i| i.id == session) { info.set_revert_files(has_files); }
    }

    fn transcript(&self, session: &str) -> Option<&Transcript> { self.transcripts.get(session) }
    fn truncate_transcript(&mut self, session: &str, keep: usize) { self.truncate_transcript_inner(session, keep); }
    fn inbox(&self, session: &str) -> Option<&Inbox> { self.inboxes.get(session) }
    fn inbox_mut(&mut self, session: &str) -> Option<&mut Inbox> { self.inboxes.get_mut(session) }
    fn is_unpromoted_prompt(&self, session: &str, message_id: &str) -> bool {
        rune::Tracked::untracked(&self.stops).has_idle_send(session, Some(message_id))
            && matches!(
                rune::Tracked::untracked(&self.unsent).state(message_id),
                Some(crate::send_failed::State::Sending | crate::send_failed::State::Accepted),
            )
    }
    fn rewind_server(&self) -> &str { crate::servers::runtime::active(self).as_str() }

    fn with_rewind_server(&mut self, server: &str, f: &mut dyn FnMut(&mut dyn RewindHost)) -> bool {
        let key = ServerKey::new(server);
        crate::servers::runtime::with_server(self, &key, |s| f(s)).is_some()
    }

    fn owns_draft(&self, session: &str) -> bool { self.owns_session_draft(session) }
    fn capture_draft(&self, session: &str) -> SavedDraft { App::capture_draft(self, session) }

    fn apply_draft(&mut self, session: &str, draft: SavedDraft) {
        if !self.owns_session_draft(session) { return; }
        // Leave any open queue edit first so `Queue` doesn't stay `Editing` over the rewound
        // prompt (which would also make `capture_draft` read `edit.stash` on rollback), without
        // letting a stashed shell mode undo `exit_shell`.
        if let Some(
            crate::queue::machine::State::Editing { edit }
            | crate::queue::machine::State::EditingWhileMutating { edit, .. },
        ) = crate::queue::QueueHost::queue_ops_mut(self).get_mut(session).map(|q| &mut q.state) {
            edit.stash.shell = false;
        }
        self.leave_session_queue_edit_local(session);
        App::apply_draft(self, session, draft);
    }

    fn exit_shell(&mut self) { App::exit_shell(self); }
    fn mention_title(&self, session_id: &str) -> Option<String> { App::mention_title(self, session_id) }
    fn resolve_skill_id(&self, name_or_id: &str) -> Option<&str> { crate::mentions::resolve_skill_id(self, name_or_id) }

    fn stop_running_family(&mut self, session: &str) -> Vec<String> {
        let root = self.root_of(session).to_owned();
        let stopped: Vec<String> = self.running.iter().filter(|s| self.root_of(s) == root).cloned().collect();
        for sid in &stopped { self.running.remove(sid); }
        stopped
    }

    fn restore_running(&mut self, sessions: Vec<String>) {
        for sid in sessions { self.running.insert(sid); }
    }

    fn is_simulated(&self) -> bool { self.fixture_run.stage.is_some() || matches!(*self.source, Source::Fixture) }
    fn clear_playback(&mut self, session: &str) { self.fixture_run.playback.retain(|(_, _, d)| d["sessionID"].as_str() != Some(session)); }
    fn send_write(&mut self, write: Write) -> bool {
        #[cfg(target_arch = "wasm32")]
        opencode_kit::client::install_rewind_write_hook();
        App::write(self, write)
    }
    fn status_text(&self) -> &str { &self.diag.status }
    fn format_wire_error(&self, err: &WireError) -> String { crate::errors::said(self, "", err) }
    fn touch_peer(&mut self) { crate::windows::peer::touch(self); }
    fn toast_rewound(&mut self, undo: UndoRewind) -> u64 { crate::status_toast::rewound(self, undo) }
    fn toast_rewind_failed(&mut self, title: String, description: String) -> u64 { crate::status_toast::fail_id(self, title, description) }
    fn toast_dismiss_id(&mut self, id: u64) { crate::status_toast::dismiss_id(self, id); }
    fn dismiss_rewound_toast(&mut self, session: &str) { self.dismiss_rewound_toast_inner(session); }
    fn popup_open_at(&self, anchor: &str) -> bool { self.popup.open_at(anchor) }
    fn dismiss_popup(&mut self, tx: &mut Tx) { crate::popup::dismiss(self, tx); }

    fn open_message_popup(&mut self, menu: Menu, anchor: String, session: String, message_id: String, tx: &mut Tx) {
        let menu = crate::popup::context::append_plugin_message_items(self, &session, &message_id, menu);
        let has_slot = crate::plugin_host::has_slot(self, opencode_plugin_spec::SlotName::SessionMessageMenu);
        if has_slot { crate::popup::context::snapshot_message_menu(self, &session, &message_id); }
        let on_pick = move |s: &mut App, picked: Option<&str>, tx: &mut Tx| {
            crate::popup::context::clear_message_menu_snapshot(s);
            if let Some(id) = picked && crate::popup::context::run_plugin_message_item(s, &session, &message_id, id, tx) {
                rewind::close_message_menu(s);
                return;
            }
            rewind::on_message_menu_picked(s, &session, &message_id, picked, tx);
        };
        if has_slot { crate::popup::open_drawn(self, menu, anchor, tx, on_pick); } else { crate::popup::open(self, menu, anchor, tx, on_pick); }
    }

    fn queue_pending(&mut self, session: &str, message_id: &str, tx: &mut Tx) { App::queue_pending(self, session, message_id, tx); }
    fn withdraw_pending(&mut self, session: &str, message_id: &str, tx: &mut Tx) { App::withdraw(self, session, message_id, tx); }
    fn fork_from_message(&mut self, session: &str, message_id: &str, tx: &mut Tx) { let _started = App::fork_from(self, session, message_id, tx); }
}

impl App {
    fn truncate_transcript_inner(&mut self, session: &str, keep: usize) {
        if rune::Tracked::untracked(&self.transcripts).get(session).is_none_or(|t| keep >= t.messages.len()) { return; }
        self.transcript_edits.edit(&mut self.transcripts, session, |t| {
            t.messages.truncate(keep);
            t.bump_structural_rev();
            // Match `session.revert.committed` (`transcript.rs`) and `bridge.rs` with `Some(0)`
            // so monotonic per-session caches (such as `stamps.rs`) cannot retain stale tail data
            // when a truncate and append land before the next read; sibling sessions stay warm.
            (Some(0), ())
        });
    }

    fn dismiss_rewound_toast_inner(&mut self, session: &str) {
        let server = crate::servers::runtime::active(self).as_str();
        if let Some(e) = self.toast.current()
            && matches!(
                &e.action,
                Some(crate::status_toast::ToastAction::Custom(crate::status_toast::DesktopToastAction::UndoRewind(u)))
                    if u.server == server && u.session == session
            )
        {
            crate::status_toast::dismiss(self);
        }
    }

    /// Whether `session`'s window-wide composer or parked draft slot belongs to the currently
    /// checked-out server, so same-ID sessions on another server cannot read or overwrite it.
    fn owns_session_draft(&self, session: &str) -> bool {
        use crate::servers::runtime::same_peer_key;
        if session.starts_with("draft_") { return true; }
        let active = crate::servers::runtime::active(self);
        let r = self.kernel.slots.get(&crate::restore::RESTORE);
        if self.composer_holds(session) {
            let shown_server = if r.shown.is_some() { r.shown_server() } else { None };
            return match shown_server {
                Some(sv) => same_peer_key(sv, active),
                None => matches!(&*self.route, crate::Route::Session { server, id } if id == session && same_peer_key(server, active)),
            };
        }
        match r.draft_owner(session) {
            Some(owner) => same_peer_key(owner, active),
            None => {
                !r.drafts.contains_key(session)
                    && !r.parked.get(session).is_some_and(|p| !p.is_empty())
                    && !r.has_any_draft_blobs(session)
                    && !self.tabs.iter().any(|t| !t.is_draft() && t.id == session && !same_peer_key(&t.server, active))
                    && !matches!(&*self.route, crate::Route::Session { server, id } if id == session && !same_peer_key(server, active))
            }
        }
    }

    /// Captures `session`'s current composer draft, attachments and quotes.
    pub fn capture_draft(&self, session: &str) -> SavedDraft {
        if !self.owns_session_draft(session) { return SavedDraft::default(); }
        if let Some((stash, context, _)) = self.active_queue_edit_stash(session) {
            let dehydrated = self.kernel.slots.get(&crate::restore::RESTORE).draft_stub_files(session);
            return SavedDraft {
                entry: Entry { text: stash.entry.text, pills: stash.entry.pills },
                caret: stash.caret, files: stash.files, dehydrated, paths: stash.paths, context, quotes: stash.quotes,
            };
        }
        if self.composer_holds(session) {
            let dehydrated = self.kernel.slots.get(&crate::restore::RESTORE).draft_stub_files(session);
            return SavedDraft {
                entry: Entry::of(&self.composer),
                caret: self.composer.range().1.min(self.composer.text.len()),
                files: self.composer_ext.attach.files.clone(), dehydrated,
                paths: self.composer_ext.attach.paths.clone(), context: self.composer_ext.attach.context.clone(),
                quotes: self.kernel.slots.get(&crate::quote::QUOTE).quotes(),
            };
        }
        let r = self.kernel.slots.get(&crate::restore::RESTORE);
        let text = r.draft_text_owned(session).unwrap_or_default();
        let parked = r.parked.get(session).cloned().unwrap_or_default();
        let caret = parked.caret.filter(|&c| text.is_char_boundary(c)).unwrap_or(text.len());
        let mut ordered = parked.files;
        for (slot, stub) in r.draft_stub_files(session) {
            let idx = slot.min(ordered.len());
            ordered.insert(idx, crate::restore::ParkedFile::Dehydrated(stub));
        }
        let mut files = Vec::new();
        let mut dehydrated = Vec::new();
        for (slot, pf) in ordered.into_iter().enumerate() {
            match pf {
                crate::restore::ParkedFile::Loaded { attachment, .. } => files.push(attachment),
                crate::restore::ParkedFile::Dehydrated(d) => dehydrated.push((slot, d)),
            }
        }
        SavedDraft { entry: Entry { text, pills: parked.pills }, caret, files, dehydrated, paths: parked.paths, context: parked.context, quotes: parked.quotes }
    }

    /// Replaces `session`'s composer draft, attachments and quotes (now if open, or for when it opens).
    pub fn apply_draft(&mut self, session: &str, draft: SavedDraft) {
        if !self.owns_session_draft(session) { return; }
        if self.composer_holds(session) { return self.write_composer_draft(session, draft); }
        self.cancel_draft_blobs(session);
        let parked = crate::restore::Parked::from_parts_with_dehydrated(
            draft.entry.pills, Some(draft.caret), draft.files, draft.dehydrated, draft.paths, draft.context, draft.quotes,
        );
        if !session.starts_with("draft_") {
            let server = crate::servers::runtime::active(self).clone();
            let r = self.kernel.slots.get_mut(&crate::restore::RESTORE);
            if r.draft_owner(session).is_none() { r.set_draft_owner(session.to_owned(), server); }
        }
        self.park_draft(session.to_owned(), draft.entry.text, parked);
    }

    fn write_composer_draft(&mut self, session: &str, draft: SavedDraft) {
        self.cancel_draft_blobs(session);
        let focused = self.composer.focused || (!self.fixture_run.stage.is_some_and(|st| st.watch()) && self.has_composer());
        draft.entry.put(&mut self.composer, draft.caret.min(draft.entry.text.len()));
        self.composer.focused = focused;
        self.composer_ext.attach.files = draft.files;
        self.composer_ext.attach.paths = draft.paths;
        self.composer_ext.attach.context = draft.context;
        let _cleared = self.kernel.slots.get_mut(&crate::quote::QUOTE).take();
        for q in draft.quotes { self.kernel.slots.get_mut(&crate::quote::QUOTE).push(q); }
        if !draft.dehydrated.is_empty() { crate::restore::hydrate_draft_files(self, session, draft.dehydrated); }
    }

    pub fn visible_user_ids(&self, session: &str) -> Vec<String> {
        split::ready_module(self).map_or_else(Vec::new, |m| (m.rewind_visible_user_ids)(self, session))
    }

    pub fn can_undo_session(&self) -> bool {
        if let Some(m) = split::ready_module(self) { return (m.rewind_can_undo)(self); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { self.active_session_id().is_some_and(|id| is_root_session(self, id) && undo_target_id(self, id).is_some()) }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { false }
    }

    pub fn can_redo_session(&self) -> bool {
        if let Some(m) = split::ready_module(self) { return (m.rewind_can_redo)(self); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { self.active_session_id().is_some_and(|id| is_root_session(self, id) && self.session(id).is_some_and(SessionInfo::has_revert)) }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { false }
    }

    pub fn undo_last(&mut self, tx: &mut Tx) -> bool {
        if let Some(m) = split::ready_module(self) {
            let id = self.active_session_id().map(str::to_owned);
            split::unpack_if(self, id);
            return (m.rewind_undo_last)(self, tx);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            let Some(sid) = self.active_session_id().map(str::to_owned) else { return false };
            if !is_root_session(self, &sid) { return false; }
            let Some(target) = undo_target_id(self, &sid).map(str::to_owned) else { return false };
            let guard = RewindGuard::capture(self, &sid, Some(&target), true);
            split::enqueue_explicit_guarded(self, Some(&sid), PendingAction::UndoLast, Some(guard), tx);
            true
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { false }
    }

    pub fn redo_revert(&mut self, tx: &mut Tx) -> bool {
        if let Some(m) = split::ready_module(self) {
            let id = self.active_session_id().map(str::to_owned);
            split::unpack_if(self, id);
            return (m.rewind_redo_revert)(self, tx);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            let Some(sid) = self.active_session_id().map(str::to_owned) else { return false };
            if !is_root_session(self, &sid) || !self.session(&sid).is_some_and(SessionInfo::has_revert) { return false; }
            let guard = RewindGuard::capture(self, &sid, None, false);
            split::enqueue_explicit_guarded(self, Some(&sid), PendingAction::RedoRevert, Some(guard), tx);
            true
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { false }
    }

    pub fn undo_rewind(&mut self, undo: UndoRewind, tx: &mut Tx) {
        if let Some(m) = split::ready_module(self) { (m.rewind_undo_rewind)(self, undo, tx); return; }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            let sid = undo.session.clone();
            let guard = RewindGuard::capture(self, &sid, None, false);
            split::enqueue_explicit_guarded(self, Some(&sid), PendingAction::UndoRewind(undo), Some(guard), tx);
        }
    }

    pub(crate) fn revert_settled(&mut self, session: &str, attempt: u32, result: Result<(), WireError>) {
        if let Some(m) = split::ready_module(self) { (m.rewind_revert_settled)(self, session, attempt, result); }
    }

    #[cfg(feature = "stories")]
    pub(crate) fn set_session_revert(&mut self, session: &str, revert: Option<String>) {
        if let Some(m) = split::ready_module(self) { (m.rewind_set_session_revert)(self, session, revert); }
    }

    pub(crate) fn commit_staged_revert(&mut self, session: &str) -> bool {
        let boundary = self.session(session).and_then(|i| i.revert().map(str::to_owned));
        if let Some(b) = boundary.as_deref() { self.unpack_cold_for_revert(session, b); }
        let committed = match split::ready_module(self) {
            Some(m) => (m.rewind_commit_staged)(self, session),
            None => commit_staged_unloaded(self, session, boundary.as_deref()),
        };
        if committed {
            self.pages.invalidate_cursors(session);
            if self.kernel.slots.untracked(&crate::fork::FORK).fixture_cut(session).is_some()
                && let Some(len) = self.transcripts.get(session).map(|t| t.messages.len())
            {
                self.kernel.slots.get_mut(&crate::fork::FORK).clamp_fixture_cut(session, len);
            }
        }
        committed
    }

    pub fn toggle_message_menu(&mut self, session: &str, message_id: &str, tx: &mut Tx) {
        if let Some(m) = split::ready_module(self) { (m.rewind_toggle_menu)(self, session, message_id, tx); return; }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        split::enqueue_explicit(self, Some(session), PendingAction::ToggleMessageMenu { session: session.to_owned(), message_id: message_id.to_owned() }, tx);
    }

    pub fn close_message_menu(&mut self) {
        if let Some(m) = split::ready_module(self) { (m.rewind_close_menu)(self); return; }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            split::cancel_pending_message_menu(self);
            if self.kernel.slots.try_untracked(&REWIND).is_some_and(|r| r.menu.is_some())
                && let Some(r) = self.kernel.slots.try_get_mut(&REWIND)
            {
                r.menu = None;
            }
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
fn commit_staged_unloaded(_s: &mut App, _session: &str, _boundary: Option<&str>) -> bool { false }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn commit_staged_unloaded(s: &mut App, session: &str, boundary: Option<&str>) -> bool {
    let Some(b) = boundary else { return false };
    if let Some(info) = s.sessions.iter_mut().find(|i| i.id == session) { info.set_revert(None); }
    if let Some(inbox) = s.inboxes.get_mut(session) { let _retained = inbox.retain_items(|i| i.id.as_str() < b); }
    if let Some(keep) = s.transcripts.get(session).map(|t| t.visible_len(Some(b))) { s.truncate_transcript_inner(session, keep); }
    s.dismiss_rewound_toast_inner(session);
    true
}

/// Snapshot captured when deferring a rewind/undo/redo/undo-rewind action across chunk load so
/// replay is skipped if the target prompt, revert boundary, transcript, inbox, running state, or
/// composer draft changed while the `history` chunk downloaded.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) struct RewindGuard {
    session: String,
    target_id: Option<String>,
    revert: Option<String>,
    state_hash: u64,
    draft_hash: u64,
    require_undo_target: bool,
    busy: bool,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl RewindGuard {
    fn capture(s: &App, session: &str, target_id: Option<&str>, require_undo_target: bool) -> Self {
        let revert = s.session(session).and_then(SessionInfo::revert);
        Self {
            session: session.to_owned(),
            target_id: target_id.map(str::to_owned),
            revert: revert.map(str::to_owned),
            state_hash: state_fingerprint(s, session, revert),
            draft_hash: draft_fingerprint(s, session),
            require_undo_target,
            busy: s.session_busy(session),
        }
    }

    pub(crate) fn still_matches(&self, s: &App) -> bool {
        let sid = self.session.as_str();
        let revert = s.session(sid).and_then(SessionInfo::revert);
        if revert != self.revert.as_deref() || s.session_busy(sid) != self.busy { return false; }
        if self.require_undo_target && undo_target_id(s, sid) != self.target_id.as_deref() { return false; }
        state_fingerprint(s, sid, revert) == self.state_hash && draft_fingerprint(s, sid) == self.draft_hash
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn state_fingerprint(s: &App, session: &str, revert: Option<&str>) -> u64 {
    let mut h = FxHasher::default();
    if let Some(t) = s.transcripts.get(session) {
        (true, t.structural_rev(), t.messages.len(), t.cold_chunks().len(), t.visible_len(revert), t.messages.last().map(Message::id)).hash(&mut h);
    } else {
        false.hash(&mut h);
    }
    if let Some(inbox) = s.inboxes.get(session) {
        inbox.items.len().hash(&mut h);
        for item in &inbox.items { (item.id.as_str(), item.text.len()).hash(&mut h); }
    } else {
        0usize.hash(&mut h);
    }
    let root = s.root_of(session);
    let (mut run_count, mut run_xor) = (0usize, 0u64);
    for sid in s.running.iter() {
        if s.root_of(sid) == root {
            run_count += 1;
            let mut sh = FxHasher::default();
            sid.hash(&mut sh);
            run_xor ^= sh.finish();
        }
    }
    (run_count, run_xor, s.run_expected(session)).hash(&mut h);
    h.finish()
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn hash_bytes_sample(h: &mut FxHasher, bytes: &[u8]) {
    bytes.len().hash(h);
    if bytes.len() <= 4096 {
        bytes.hash(h);
    } else {
        let mid = bytes.len() / 2;
        (&bytes[..1024], &bytes[mid - 512..mid + 512], &bytes[bytes.len() - 1024..], bytes.as_ptr() as usize).hash(h);
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn hash_draft_parts(
    h: &mut FxHasher,
    text: &str,
    pills: &[(std::ops::Range<usize>, String)],
    files: &[Attachment],
    paths: &[PathAttachment],
    context: &[ContextFile],
    quotes: &[PromptComment],
) {
    (text, pills.len()).hash(h);
    for (r, id) in pills { (r.start, r.end, id.as_str()).hash(h); }
    files.len().hash(h);
    for f in files {
        (f.mime.as_str(), f.name.as_str(), f.media.as_deref()).hash(h);
        hash_bytes_sample(h, f.bytes.as_ref());
    }
    paths.len().hash(h);
    for p in paths {
        (p.name.as_str(), p.mime.as_str(), p.path.as_str(), p.mentions.len()).hash(h);
        for m in &p.mentions { (m.start, m.end, m.text.as_str()).hash(h); }
    }
    context.len().hash(h);
    for c in context { (c.path.as_str(), c.start, c.end).hash(h); }
    quotes.len().hash(h);
    for q in quotes {
        match q {
            PromptComment::Quote(v) => (0u8, v.text.as_str(), v.comment.as_deref(), v.source.as_ref().map(Value::to_string)).hash(h),
            PromptComment::File(v) => {
                let side = v.side.map(|d| match d { DiffSide::Deletions => 0u8, DiffSide::Additions => 1u8 });
                let end_side = v.end_side.map(|d| match d { DiffSide::Deletions => 0u8, DiffSide::Additions => 1u8 });
                let origin = v.origin.map(|o| match o { CommentOrigin::Review => 0u8, CommentOrigin::File => 1u8 });
                (1u8, v.path.as_str(), v.lines, side, end_side, v.comment.as_str(), v.preview.as_deref(), origin, v.id.as_deref()).hash(h);
            }
            PromptComment::Note(v) => (
                2u8, v.origin.as_str(), v.label.as_str(), v.title.as_deref(), v.subtitle.as_deref(),
                v.icon.as_deref(), v.subject.as_str(), v.comment.as_str(), v.href.as_deref(),
                v.live_subject.as_deref(), v.live_href.as_deref(),
            ).hash(h),
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn hash_dehydrated(h: &mut FxHasher, dehydrated: &[(usize, DehydratedFile)]) {
    dehydrated.len().hash(h);
    for (slot, d) in dehydrated { (*slot, d.name.as_str(), d.mime.as_str(), d.size, d.blob_id.as_str()).hash(h); }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn draft_fingerprint(s: &App, session: &str) -> u64 {
    let mut h = FxHasher::default();
    let owns = s.owns_session_draft(session);
    let holds = s.composer_holds(session);
    let queue_edit = crate::queue::QueueHost::queue_ops(s).get(session).and_then(crate::queue::machine::Queue::edit);
    (owns, holds, queue_edit.is_some()).hash(&mut h);
    let draft = s.capture_draft(session);
    hash_draft_parts(&mut h, &draft.entry.text, &draft.entry.pills, &draft.files, &draft.paths, &draft.context, &draft.quotes);
    hash_dehydrated(&mut h, &draft.dehydrated);
    // Hash active queue-edit metadata and both `draft` and `stash` so typing into a queued-prompt
    // edit invalidates replay instead of being discarded by `leave_session_queue_edit_local`.
    if let Some(edit) = queue_edit {
        (edit.id.as_str(), edit.draft.shell, edit.stash.shell).hash(&mut h);
        hash_draft_parts(&mut h, &edit.draft.entry.text, &edit.draft.entry.pills, &edit.draft.files, &edit.draft.paths, &edit.draft.context, &edit.draft.quotes);
        hash_draft_parts(&mut h, &edit.stash.entry.text, &edit.stash.entry.pills, &edit.stash.files, &edit.stash.paths, &edit.stash.context, &edit.stash.quotes);
    }
    // Hash the live visible composer directly (including open quote-comment editor text) when held,
    // since `capture_draft` returns `edit.stash` rather than the visible buffer during queue editing.
    if owns && holds {
        let live = Entry::of(&s.composer);
        let quotes_slot = s.kernel.slots.get(&crate::quote::QUOTE);
        let live_quotes = quotes_slot.quotes();
        hash_draft_parts(&mut h, &live.text, &live.pills, &s.composer_ext.attach.files, &s.composer_ext.attach.paths, &s.composer_ext.attach.context, &live_quotes);
        (std::mem::discriminant(&quotes_slot.comment), quotes_slot.comment.key(), quotes_slot.comment.draft().map(|d| d.text.as_str())).hash(&mut h);
    }
    h.finish()
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn undo_target_id<'a>(s: &'a App, session: &str) -> Option<&'a str> {
    let boundary = s.session(session).and_then(SessionInfo::revert);
    let waiting = s.inboxes.get(session)
        .into_iter()
        .flat_map(|i| i.items.iter().map(|i| i.id.as_str()))
        .rfind(|id| boundary.is_none_or(|b| *id < b));
    waiting.or_else(|| latest_visible_user_id(s, session))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn is_root_session(s: &App, session: &str) -> bool { s.session(session).is_none_or(|i| i.parent.is_none()) }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn latest_visible_user_id<'a>(s: &'a App, session: &str) -> Option<&'a str> {
    let t = s.transcripts.get(session)?;
    let revert = s.session(session).and_then(SessionInfo::revert);
    match revert { None => Some(t.messages.len()), Some(b) => t.hot_index_of(b) }.map_or_else(
        || t.visible_user_message_ids(revert).last().copied(),
        |pos| pos.checked_sub(1)
            .and_then(|i| t.prev_user_at_or_before(i))
            .and_then(|i| match t.messages.get(i) { Some(Message::User { id, .. }) => Some(id.as_str()), _ => None })
            .or_else(|| t.cold_chunks().iter().rev().find_map(|c| c.user_ids().last()).map(Box::as_ref)),
    )
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn unloaded_user_actions(s: &App, p: &Pal, session: &str, id: &str) -> Option<El> {
    if session.is_empty() || !is_root_session(s, session) { return None; }
    let latest = latest_visible_user_id(s, session) == Some(id);
    let turn = crate::speech::listening(s)
        .then(|| s.transcripts.get(session).and_then(|t| t.hot_index_of(id).map(|i| session_view::timeline::turn_of(t, i).0)))
        .flatten();
    let button = |key: &str, label: &'static str, glyph: &'static rune::Icon, item: &'static str| {
        let (sid, mid) = (session.to_owned(), id.to_owned());
        let base = session_view::timeline::user_action_button(p, format!("{key}-{id}"), label);
        let labeled = match turn { Some(n) => base.label(format!("{label} ({n})")), None => base };
        labeled.child(icon(glyph, 14.0).color(p.icon_muted))
            .on_press(move |app: &mut App, tx: &mut Tx| run_message_item(app, &sid, &mid, item, tx))
    };
    let fork = button("fork", opencode_i18n::t!("ui.message.forkMessage"), &ic::FORK, "fork");
    let revert = if latest {
        button("revert", opencode_i18n::t!("ui.message.undoMessage"), &ic::OUTLINE_UNDO, "revert")
    } else {
        button("revert", opencode_i18n::t!("ui.message.revertMessage"), &ic::RESET, "revert")
    };
    Some(row().key(format!("user-menu-{id}")).gap(4.0).center_y().child(fork).child(revert))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn unloaded_user_actions_version(s: &App, session: &str, id: &str) -> u64 {
    if session.is_empty() || !is_root_session(s, session) { return 0; }
    1 | (u64::from(latest_visible_user_id(s, session) == Some(id)) << 1) | (u64::from(crate::speech::listening(s)) << 3)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn reply_body(s: &App, session: &str, mid: &str) -> Option<String> {
    s.transcripts.get(session)?.messages.iter().find_map(|m| match m {
        Message::Assistant(a) if a.id == mid => {
            let texts: Vec<String> = a.parts.iter().filter_map(|p| match p {
                model::Part::Text { text } if !text.is_blank() => Some(text.with_str(|v| v.trim().to_owned())),
                _ => None,
            }).collect();
            Some(texts.join("\n\n"))
        }
        _ => None,
    })
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn pending_body(s: &App, session: &str, mid: &str) -> Option<String> {
    s.inboxes.get(session)?.items.iter().find(|i| i.id == mid).map(|i| i.text.clone())
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn message_body(s: &App, session: &str, mid: &str) -> Option<String> {
    let revert = s.session(session).and_then(SessionInfo::revert);
    let t = s.transcripts.get(session)?;
    let shown = t.visible_len(revert);
    t.messages[..shown].iter().find_map(|m| match m {
        Message::User { id, text } if id == mid => Some(text.as_cow().into_owned()),
        _ => None,
    })
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn unloaded_message_items(s: &App, session: &str, mid: &str, mut menu: Menu) -> Option<Menu> {
    let now_ms = *s.now_ms;
    if let Some(reply) = reply_body(s, session, mid) {
        if let Some(when) = session_view::timeline::sent_label(mid, now_ms) { menu = menu.group(when).separator(); }
        return Some(menu.item(Item::new("copy", opencode_i18n::t!("ui.message.copyMessage")).icon(&ic::OUTLINE_COPY).enabled(!reply.trim().is_empty())));
    }
    let delivered = message_body(s, session, mid);
    let pending = delivered.is_none();
    let body = delivered.or_else(|| pending_body(s, session, mid))?;
    let root = is_root_session(s, session);
    let when = if pending { opencode_i18n::t!("ui.message.pending").to_owned() } else { session_view::timeline::sent_label(mid, now_ms).unwrap_or_default() };
    if !when.is_empty() { menu = menu.group(when).separator(); }
    if root && pending { menu = menu.item(Item::new("queue", opencode_i18n::t!("ui.message.moveToQueue")).icon(&ic::BULLET_LIST)); }
    menu = menu.item(Item::new("copy", opencode_i18n::t!("ui.message.copyMessage")).icon(&ic::OUTLINE_COPY).enabled(!body.trim().is_empty()));
    if !root { return Some(menu); }
    if pending { return Some(menu.separator().item(Item::new("delete", opencode_i18n::t!("ui.message.deletePending")).icon(&ic::OUTLINE_TRASH).danger(true))); }
    menu = menu.item(Item::new("fork", opencode_i18n::t!("ui.message.forkMessage")).icon(&ic::FORK));
    let (revert_label, keep_label, glyph) = if latest_visible_user_id(s, session) == Some(mid) {
        (opencode_i18n::t!("ui.message.undoMessage"), opencode_i18n::t!("rune.message.undoKeepFiles"), &ic::OUTLINE_UNDO)
    } else {
        (opencode_i18n::t!("ui.message.revertMessage"), opencode_i18n::t!("rune.message.revertKeepFiles"), &ic::RESET)
    };
    let mut keep = Item::new("revert-keep-files", keep_label).icon(glyph);
    if s.session(session).is_some_and(SessionInfo::revert_has_files) {
        keep = keep.note(opencode_i18n::t!("rune.message.fileRevertPending"));
    }
    Some(menu.separator().item(Item::new("revert", revert_label).icon(glyph)).item(keep))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn unloaded_run_message_item(s: &mut App, sid: &str, mid: &str, id: &str, tx: &mut Tx) {
    match id {
        "queue" => App::queue_pending(s, sid, mid, tx),
        "copy" => if let Some(body) = message_body(s, sid, mid).or_else(|| pending_body(s, sid, mid)).or_else(|| reply_body(s, sid, mid)) { tx.copy(body); },
        "fork" => { let _started = App::fork_from(s, sid, mid, tx); }
        "revert" | "revert-keep-files" if is_root_session(s, sid) => {
            tx.animated();
            let guard = RewindGuard::capture(s, sid, Some(mid), false);
            split::enqueue_explicit_guarded(s, Some(sid), PendingAction::RewindTo { session: sid.to_owned(), message_id: mid.to_owned(), files: (id == "revert-keep-files").then_some(false) }, Some(guard), tx);
        }
        "delete" => App::withdraw(s, sid, mid, tx),
        _ => {}
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn is_recallable_limit_type(ty: &str) -> bool {
    matches!(ty, "provider.free-limit" | "provider.go-limit" | "provider.go-access" | "provider.go-active")
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn is_recallable_limit_event(data: &Value) -> bool {
    data["error"]["type"].as_str().is_some_and(is_recallable_limit_type)
        && data["assistantMessageID"].as_str().is_some_and(|id| !id.is_empty())
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn has_recent_limit_failure(s: &App, session: &str) -> bool {
    let now_ms = *s.now_ms;
    s.transcripts.get(session).is_some_and(|t| {
        let Some(Message::Assistant(a)) = t.messages.iter().rfind(|m| !matches!(m, Message::Notice(n) if matches!(n.kind, NoticeKind::Idle(_)))) else { return false };
        let (Some(failure), Some(completed)) = (a.failure(), a.completed.get()) else { return false };
        is_recallable_limit_type(failure.kind.as_str()) && now_ms.saturating_sub(completed) <= RECENT_FAILURE_MS
    })
}
