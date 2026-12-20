//! Server-scoped deferred line-comment operation buffer and wake gate for the `annotations` Wasm
//! split chunk (`all(target_arch = "wasm32", rune_wasm_split)`).
//!
//! Background/plugin line-comment mutations are keyed by each server's [`ServerKey`],
//! `App::server_jobs_token` (`Weak<()>`), and normalized endpoint base rather than the foreground
//! route, matching `subagents::split::sync`.

#![deny(unsafe_code)]

use std::sync::Weak;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use opencode_code_view::notes::Handoff;
use opencode_feature_annotations::line_comments::{Spot, machine, saved, selection};
use opencode_kit::servers::ServerKey;
use rune::{Tracked, Tx};

use super::super::LINE_COMMENTS;
use super::lazy::{OpenKind, cancel_card_if, is_slot_stale, request_load, request_open};
use super::vtable::{AddCommentArgs, AnnotationsModule, Notes};
use super::ANNOTATIONS_SPLIT;
use crate::surfaces::split::{ActionOrigin, LoadPhase, MAX_PENDING_ACTIONS};
use crate::{App, Source};

const MAX_PENDING_SERVERS: usize = 16;

#[derive(Default)]
pub(super) struct WakeGate {
    next_gen: AtomicU64,
    armed_gen: AtomicU64,
    bits: AtomicU64,
    failed: AtomicBool,
}

impl WakeGate {
    pub(super) fn arm(&self, bits: u64, now_past_due: bool) -> Option<u64> {
        let same = self.bits.load(Ordering::Acquire) == bits;
        if (self.armed_gen.load(Ordering::Acquire) != 0 || (self.failed.load(Ordering::Acquire) && !now_past_due)) && same {
            return None;
        }
        let mut id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if id == 0 {
            id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        }
        self.bits.store(bits, Ordering::Release);
        self.failed.store(false, Ordering::Release);
        self.armed_gen.store(id, Ordering::Release);
        Some(id)
    }

    pub(super) fn mark_failed(&self, id: u64) {
        if self.take_fired(id) {
            self.failed.store(true, Ordering::Release);
        }
    }

    pub(super) fn disarm(&self) {
        self.armed_gen.store(0, Ordering::Release);
        self.failed.store(false, Ordering::Release);
    }

    pub(super) fn take_fired(&self, id: u64) -> bool {
        self.armed_gen.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

pub(super) struct PendingLcSelection {
    pub(super) origin: ActionOrigin,
    pub(super) offer: selection::Offer,
}

pub(super) struct PendingLcHandoff {
    pub(super) origin: ActionOrigin,
    pub(super) spot: Spot,
    pub(super) handoff: Handoff,
}

pub(super) struct ServerLcOps {
    server: ServerKey,
    token: Weak<()>,
    base: Option<String>,
    adds: Vec<AddCommentArgs>,
    focused: Vec<(String, String)>,
}

impl ServerLcOps {
    fn matches_identity(&self, token: &Weak<()>, base: Option<&str>) -> bool {
        self.token.strong_count() > 0 && Weak::ptr_eq(&self.token, token) && self.base.as_deref() == base
    }

    fn has_replayable(&self) -> bool {
        !self.adds.is_empty() || !self.focused.is_empty()
    }
}

#[derive(Default)]
pub(super) struct PendingLcOps {
    pub(super) servers: Vec<ServerLcOps>,
}

impl PendingLcOps {
    pub(super) fn has_replayable(&self) -> bool {
        self.servers.iter().any(|e| e.token.strong_count() > 0 && e.has_replayable())
    }

    pub(super) fn clear_replayable(&mut self) {
        self.servers.clear();
    }

    pub(super) fn prune_dead(&mut self) -> bool {
        let before = self.servers.len();
        self.servers.retain(|e| e.token.strong_count() > 0 && e.has_replayable());
        self.servers.len() != before
    }

    fn find_mut(&mut self, server: &ServerKey, token: &Weak<()>, base: Option<&str>) -> Option<&mut ServerLcOps> {
        let same = crate::servers::runtime::same_peer_key;
        self.servers.iter_mut().find(|e| same(&e.server, server) && e.matches_identity(token, base))
    }

    fn entry_mut(&mut self, server: ServerKey, token: Weak<()>, base: Option<String>) -> &mut ServerLcOps {
        let _dropped = self.prune_dead();
        let same = crate::servers::runtime::same_peer_key;
        if let Some(i) = self.servers.iter().position(|e| same(&e.server, &server) && e.matches_identity(&token, base.as_deref())) {
            return &mut self.servers[i];
        }
        if self.servers.len() >= MAX_PENDING_SERVERS {
            self.servers.remove(0);
        }
        self.servers.push(ServerLcOps { server, token, base, adds: Vec::new(), focused: Vec::new() });
        let last = self.servers.len() - 1;
        &mut self.servers[last]
    }

    pub(super) fn forget_server(&mut self, key: &ServerKey) -> bool {
        let before = self.servers.len();
        let same = crate::servers::runtime::same_peer_key;
        self.servers.retain(|e| e.token.strong_count() > 0 && !same(&e.server, key));
        self.servers.len() != before
    }
}

fn current_base(s: &App) -> Option<&str> {
    match Tracked::untracked(&s.source) {
        Source::Live { server, .. } => Some(server.base.trim_end_matches('/')),
        Source::Fixture => None,
    }
}

pub(super) fn poll_saved_unloaded(s: &mut App) {
    if s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).is_some_and(|st| st.lazy.saved_checked) || !crate::storage::is_ready() {
        return;
    }
    let has_rows = crate::storage::keys(saved::NAMESPACE).is_none_or(|keys| keys.iter().any(|k| k.starts_with(saved::KEY_PREFIX)));
    let start = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
        st.lazy.saved_checked = true;
        st.lazy.saved_checked_empty = !has_rows;
        st.lazy.saved_load_requested = has_rows;
        has_rows && st.phase == LoadPhase::Idle && st.slot.is_idle()
    };
    if start {
        request_load(s, false, false, None);
    }
}

pub(super) fn add_comment_unloaded(s: &mut App, args: AddCommentArgs, tx: &mut Tx) {
    let (token, base) = (s.server_jobs_token(), current_base(s).map(str::to_owned));
    let should_load = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
        if is_slot_stale(st) {
            return;
        }
        let entry = st.lazy.pending_lc_ops.entry_mut(args.server.clone(), token, base);
        if let Some(pos) = entry.adds.iter().position(|a| a.sid == args.sid && a.id == args.id) {
            entry.adds[pos] = args;
        } else {
            if entry.adds.len() >= MAX_PENDING_ACTIONS {
                let evicted = entry.adds.remove(0);
                entry.focused.retain(|(esid, eid)| *esid != evicted.sid || *eid != evicted.id);
            }
            entry.adds.push(args);
        }
        st.phase == LoadPhase::Idle && st.slot.is_idle()
    };
    if should_load {
        request_load(s, false, false, Some(tx));
    }
}

pub(super) fn update_comment_unloaded(s: &mut App, server: &ServerKey, sid: &str, id: &str, comment: String) -> bool {
    let (token, base) = (s.server_jobs_token(), current_base(s).map(str::to_owned));
    let Some(st) = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT) else { return false };
    let Some(entry) = st.lazy.pending_lc_ops.find_mut(server, &token, base.as_deref()) else { return false };
    if let Some(item) = entry.adds.iter_mut().find(|a| a.sid == sid && a.id == id) {
        item.comment = comment;
        return true;
    }
    false
}

pub(super) fn set_focused_unloaded(s: &mut App, server: &ServerKey, sid: &str, id: Option<&str>, tx: &mut Tx) {
    let (token, base) = (s.server_jobs_token(), current_base(s).map(str::to_owned));
    let should_load = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT) else { return };
        if is_slot_stale(st) {
            return;
        }
        let Some(entry) = st.lazy.pending_lc_ops.find_mut(server, &token, base.as_deref()) else { return };
        entry.focused.retain(|(esid, _)| esid != sid);
        if let Some(id) = id && entry.adds.iter().any(|a| a.sid == sid && a.id == id) {
            entry.focused.push((sid.to_owned(), id.to_owned()));
            st.phase == LoadPhase::Idle && st.slot.is_idle()
        } else {
            false
        }
    };
    if should_load {
        request_load(s, false, false, Some(tx));
    }
}

fn prune_lc_ops(s: &mut App, server: &ServerKey, sid: &str, id: Option<&str>) {
    let same = crate::servers::runtime::same_peer_key;
    let Some(st) = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT) else { return };
    for e in &mut st.lazy.pending_lc_ops.servers {
        if !same(&e.server, server) {
            continue;
        }
        e.adds.retain(|a| a.sid != sid || id.is_some_and(|want| a.id != want));
        e.focused.retain(|(esid, eid)| esid != sid || id.is_some_and(|want| eid != want));
    }
    let _dropped = st.lazy.pending_lc_ops.prune_dead();
}

pub(super) fn remove_comment_unloaded(s: &mut App, server: &ServerKey, sid: &str, id: &str) {
    prune_lc_ops(s, server, sid, Some(id));
    if s.active_session_id() == Some(sid) && s.is_active_comment_server(server) {
        let removed_key = s.kernel.slots.get(&crate::quote::QUOTE).items.iter()
            .find(|q| q.comment.file().is_some_and(|f| f.id.as_deref() == Some(id))).map(|q| q.key);
        if let Some(key) = removed_key {
            if s.kernel.slots.untracked(&LINE_COMMENTS).active_card_for(server, crate::servers::runtime::same_peer_key) == Some(key) {
                s.kernel.slots.get_mut(&LINE_COMMENTS).active_card = None;
            }
            s.kernel.slots.get_mut(&crate::quote::QUOTE).items.retain(|q| q.comment.file().is_none_or(|f| f.id.as_deref() != Some(id)));
            cancel_card_if(s, key, false);
        }
    }
}

pub(super) fn clear_comments_unloaded(s: &mut App, server: &ServerKey, sid: &str) {
    prune_lc_ops(s, server, sid, None);
}

pub(super) fn remove_card_unloaded(s: &mut App, key: u64) {
    let server = crate::servers::runtime::active(s).clone();
    let file_id = s.kernel.slots.get(&crate::quote::QUOTE).items.iter()
        .find(|q| q.key == key).and_then(|q| q.comment.file()).and_then(|f| f.id.clone());
    if let Some(id) = file_id && let Some(sid) = s.active_session_id().map(str::to_owned) {
        if !s.is_active_comment_server(&server) {
            return;
        }
        remove_comment_unloaded(s, &server, &sid, &id);
    } else {
        s.kernel.slots.get_mut(&crate::quote::QUOTE).remove(key);
    }
    if s.kernel.slots.untracked(&LINE_COMMENTS).active_card_for(&server, crate::servers::runtime::same_peer_key) == Some(key) {
        s.kernel.slots.get_mut(&LINE_COMMENTS).active_card = None;
    }
    cancel_card_if(s, key, false);
}

pub(super) fn replay_lc_ops(s: &mut App, module: AnnotationsModule, entries: Vec<ServerLcOps>, tx: &mut Tx) -> bool {
    let mut replayed = false;
    for entry in entries {
        if entry.token.strong_count() == 0 {
            continue;
        }
        let srv = entry.server.clone();
        let did = crate::servers::runtime::with_server(s, &srv, |s| {
            let tok = s.server_jobs_token();
            if !entry.matches_identity(&tok, current_base(s)) {
                return false;
            }
            let mut applied = false;
            for add in entry.adds {
                (module.lc_add_with_id)(s, add, tx);
                applied = true;
            }
            for (sid, id) in entry.focused {
                (module.lc_set_focused)(s, &srv, &sid, Some(&id), tx);
                applied = true;
            }
            applied
        })
        .unwrap_or(false);
        replayed |= did;
    }
    replayed
}

pub(super) fn line_comment_unloaded(s: &mut App, spot: &Spot, event: machine::Event, tx: &mut Tx) {
    if !s.is_active_comment_server(&spot.server) { return; }
    match event {
        machine::Event::LineSelected(None) | machine::Event::SelectionEnded(None) | machine::Event::DraftCancelled
        | machine::Event::EditCancelled | machine::Event::PassiveCleared | machine::Event::Reset => clear_pending_lc_handoff(s),
        machine::Event::LineSelected(Some(r)) => record_lc_handoff(s, spot.clone(), Handoff::Selected(Some(r)), tx),
        machine::Event::SelectionEnded(Some(r)) => record_lc_handoff(s, spot.clone(), Handoff::Ended(Some(r)), tx),
        machine::Event::DraftOpened(_) | machine::Event::CommentToggled { .. }
        | machine::Event::CommentFocused { .. } | machine::Event::EditOpened { .. } => {
            tx.instant(); request_open(s, OpenKind::LineCommentEvent { spot: Box::new(spot.clone()), event }, Some(tx));
        }
        machine::Event::DraftSubmitted { .. } | machine::Event::EditSubmitted { .. }
        | machine::Event::CommentHovered(_) | machine::Event::CommentDeleted { .. } => {}
    }
}

pub(super) fn record_lc_selection(s: &mut App, offer: selection::Offer, tx: &mut Tx) {
    if s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).is_some_and(is_slot_stale) { return; }
    s.sync_history();
    let origin = ActionOrigin::capture(s);
    let idle = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
        st.lazy.pending_lc_selection = Some(PendingLcSelection { origin, offer });
        st.phase == LoadPhase::Idle && st.slot.is_idle()
    };
    s.kernel.slots.touch(&ANNOTATIONS_SPLIT);
    if idle { request_load(s, false, false, Some(tx)); }
}
pub(super) fn clear_pending_lc_selection(s: &mut App) {
    if s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT).is_some_and(|st| st.lazy.pending_lc_selection.take().is_some()) {
        s.kernel.slots.touch(&ANNOTATIONS_SPLIT);
    }
}
pub(super) fn record_lc_handoff(s: &mut App, spot: Spot, handoff: Handoff, tx: &mut Tx) {
    if s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).is_some_and(is_slot_stale) { return; }
    s.sync_history();
    let origin = ActionOrigin::capture(s);
    let idle = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
        st.lazy.pending_lc_handoff = Some(PendingLcHandoff { origin, spot, handoff });
        st.phase == LoadPhase::Idle && st.slot.is_idle()
    };
    if idle { request_load(s, false, false, Some(tx)); }
}
pub(super) fn clear_pending_lc_handoff(s: &mut App) {
    if let Some(st) = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT) { st.lazy.pending_lc_handoff = None; }
}
pub(super) fn selection_dispatch_unloaded(s: &mut App, event: selection::Event, tx: &mut Tx) -> bool {
    match event {
        selection::Event::Clear | selection::Event::Press => {
            let had = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).is_some_and(|st| st.lazy.pending_lc_selection.is_some());
            clear_pending_lc_selection(s); had
        }
        selection::Event::Release(offer, _) => { record_lc_selection(s, offer, tx); true }
        selection::Event::Tick(_) | selection::Event::Add => false,
    }
}

pub(super) fn replay_open(s: &mut App, m: AnnotationsModule, kind: OpenKind, tx: &mut Tx) -> bool {
    match kind {
        OpenKind::QuoteEditor { key, anchor } => {
            let ok = s.kernel.slots.try_untracked(&crate::quote::QUOTE)
                .is_some_and(|q| q.items.iter().any(|it| it.key == key && it.comment.quote().is_some()));
            if ok { (m.quote_editor_open)(s, key, anchor); }
            ok
        }
        OpenKind::LineCommentCard { key } => {
            let ok = s.kernel.slots.try_untracked(&crate::quote::QUOTE).is_some_and(|q| q.items.iter().any(|it| it.key == key));
            if ok { (m.lc_open_card)(s, key, tx); }
            ok
        }
        OpenKind::LineCommentPlus { spot, side, line } => {
            if !s.is_active_comment_server(&spot.server) { return false; }
            let n = Notes::from_spot(&spot);
            (m.notes.plus)(&n, s, &spot.path, side, line, tx);
            true
        }
        OpenKind::LineCommentEvent { spot, event } => {
            if !s.is_active_comment_server(&spot.server) { return false; }
            (m.lc_event)(s, &spot, event, tx);
            true
        }
        OpenKind::RestoreDiscarded { discarded } => {
            if !s.is_active_comment_server(discarded.server()) { return false; }
            (m.lc_restore_discarded)(s, *discarded, tx);
            true
        }
    }
}
