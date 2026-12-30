//! Server-scoped deferred line-comment operation buffer, wake gate, and pending loading/retry/
//! stale-build overlay for the `annotations` Wasm split chunk
//! (`all(target_arch = "wasm32", rune_wasm_split)`).
//!
//! Background/plugin line-comment mutations are keyed by each server's resolved checkout
//! [`ServerKey`], `App::server_jobs_token` (`Weak<()>`), and normalized endpoint base rather than
//! the foreground route, matching `subagents::split::sync`.

#![deny(unsafe_code)]

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Weak};

use opencode_code_view::notes::Handoff;
use opencode_feature_annotations::line_comments::{LineComments, Range, Spot, machine, saved, selection};
use opencode_i18n::t;
use opencode_kernel::AppEnv;
use opencode_kit::model::{CommentOrigin, DiffSide, FileComment, PromptComment};
use opencode_kit::servers::ServerKey;
use opencode_ui::popover::{self, MENU};
use rune::lazy::{LazyError, LazyView};
use rune::split::{SplitError, SplitSlot};
use rune::{Align, Cx, El, Key, KeyEvent, Tracked, Transition, Tx, Waker, col, el, row, text};
use rune_kit::ButtonVariant;
use rune_kit::diff::Side;
use session_view::dialog::DialogSize;
use session_view::palette::Pal;

use super::super::LINE_COMMENTS;
use super::lazy::{
    OpenKind, SURFACE_NAME, cancel_card_if, composer_dock_visible, dismiss_pending, is_slot_stale,
    request_load, request_open, restore_unstarted_phase, retry_load, schedule_poll_now,
};
use super::vtable::{AddCommentArgs, AnnotationsModule, Notes};
use super::{ANNOTATIONS_SPLIT, is_pending_modal_open};
use crate::palette::kit;
use crate::surfaces::split::{
    ActionOrigin, LoadPhase, MAX_PENDING_ACTIONS, arm_deadline, reload_browser_page, skeleton_bar,
    slot_failed_stale, toast_load_failure,
};
use crate::widgets::{self, DialogKind, Fit};
pub(super) use crate::surfaces::split::WakeGate;
use crate::{App, Route, Source};

const MAX_PENDING_SERVERS: usize = 16;

fn capture_deferred_origin(s: &mut App) -> (ActionOrigin, Option<String>) {
    s.sync_history();
    let _paused = rune::tracked::Paused::new();
    let draft_dir = matches!(&*s.route, Route::Draft(_)).then(|| s.draft_dir().to_owned());
    (ActionOrigin::capture(s), draft_dir)
}

fn matches_deferred(s: &App, origin: &ActionOrigin, draft_dir: Option<&str>, server: &ServerKey, tracked: bool) -> bool {
    let check = || origin.matches_foreground(s)
        && matches!(&*s.route, Route::Draft(_)).then(|| s.draft_dir()) == draft_dir
        && s.is_active_comment_server(server);
    if tracked { check() } else { let _paused = rune::tracked::Paused::new(); check() }
}

pub(super) struct PendingLcSelection {
    pub(super) origin: ActionOrigin,
    draft_dir: Option<String>,
    pub(super) offer: selection::Offer,
}
impl PendingLcSelection {
    pub(super) fn is_valid(&self, s: &App, tracked: bool) -> bool {
        matches_deferred(s, &self.origin, self.draft_dir.as_deref(), &self.offer.spot.server, tracked)
    }
}

pub(super) struct PendingLcHandoff {
    pub(super) origin: ActionOrigin,
    draft_dir: Option<String>,
    pub(super) spot: Spot,
    pub(super) handoff: Handoff,
}
impl PendingLcHandoff {
    pub(super) fn is_valid(&self, s: &App, tracked: bool) -> bool {
        matches_deferred(s, &self.origin, self.draft_dir.as_deref(), &self.spot.server, tracked)
    }
}

pub(super) struct ServerLcOps {
    server: ServerKey,
    token: Weak<()>,
    base: Option<String>,
    adds: Vec<AddCommentArgs>,
    /// Per-session explicit focus override: `Some(id)` focuses `id`, `None` explicitly clears
    /// focus so a replayed `Add` does not restore focus the caller dismissed.
    focused: Vec<(String, Option<String>)>,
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

    fn find(&self, server: &ServerKey, token: &Weak<()>, base: Option<&str>) -> Option<&ServerLcOps> {
        let same = crate::servers::runtime::same_peer_key;
        self.servers.iter().find(|e| same(&e.server, server) && e.matches_identity(token, base))
    }

    fn find_mut(&mut self, server: &ServerKey, token: &Weak<()>, base: Option<&str>) -> Option<&mut ServerLcOps> {
        let same = crate::servers::runtime::same_peer_key;
        self.servers.iter_mut().find(|e| same(&e.server, server) && e.matches_identity(token, base))
    }

    fn entry_mut(&mut self, server: ServerKey, token: Weak<()>, base: Option<String>) -> (&mut ServerLcOps, Option<ServerLcOps>) {
        let _dropped = self.prune_dead();
        let same = crate::servers::runtime::same_peer_key;
        if let Some(i) = self.servers.iter().position(|e| same(&e.server, &server) && e.matches_identity(&token, base.as_deref())) {
            return (&mut self.servers[i], None);
        }
        let evicted = (self.servers.len() >= MAX_PENDING_SERVERS).then(|| self.servers.remove(0));
        self.servers.push(ServerLcOps { server, token, base, adds: Vec::new(), focused: Vec::new() });
        let last = self.servers.len() - 1;
        (&mut self.servers[last], evicted)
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

fn maybe_has_saved_rows(s: &App) -> bool {
    if !s.persists()
        || s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).is_some_and(|st| st.lazy.saved_checked_empty)
    {
        return false;
    }
    if !crate::storage::is_ready() {
        return true;
    }
    crate::storage::keys(saved::NAMESPACE).is_none_or(|keys| keys.iter().any(|k| k.starts_with(saved::KEY_PREFIX)))
}

fn active_entry<'a>(s: &'a App, server: &ServerKey, token: &Weak<()>, base: Option<&str>) -> Option<&'a ServerLcOps> {
    let st = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT)?;
    if st.phase == LoadPhase::Initialized { return None; }
    st.lazy.pending_lc_ops.find(server, token, base)
}

pub(super) fn has_pending_comment(s: &App, server: &ServerKey, sid: &str, id: &str) -> bool {
    let (token, base) = (s.server_jobs_token(), current_base(s).map(str::to_owned));
    active_entry(s, server, &token, base.as_deref())
        .is_some_and(|e| e.adds.iter().any(|a| a.sid == sid && a.id == id))
}

pub(super) fn pending_focused_comment(s: &App, server: &ServerKey, sid: &str) -> Option<Option<String>> {
    let (token, base) = (s.server_jobs_token(), current_base(s).map(str::to_owned));
    let entry = active_entry(s, server, &token, base.as_deref())?;
    if let Some((_, opt)) = entry.focused.iter().find(|(esid, _)| esid == sid) {
        return Some(opt.clone());
    }
    entry.adds.iter().rev().find(|a| a.sid == sid).map(|a| Some(a.id.clone()))
}

pub(super) fn pending_comments_for(s: &App, server: &ServerKey, sid: &str) -> Vec<(String, String, Range, String)> {
    let (token, base) = (s.server_jobs_token(), current_base(s).map(str::to_owned));
    let Some(entry) = active_entry(s, server, &token, base.as_deref()) else { return Vec::new() };
    entry.adds.iter().filter(|a| a.sid == sid)
        .map(|a| (a.id.clone(), a.file.clone(), a.selection, a.comment.clone()))
        .collect()
}

pub(super) fn pending_comments_version(s: &App, server: &ServerKey, sid: &str) -> u64 {
    let Some(st) = s.kernel.slots.try_get(&ANNOTATIONS_SPLIT) else { return 0 };
    if st.phase == LoadPhase::Initialized { return 0; }
    let (token, base) = (s.server_jobs_token(), current_base(s));
    let Some(entry) = st.lazy.pending_lc_ops.find(server, &token, base) else { return 0 };
    let has_add = entry.adds.iter().any(|a| a.sid == sid);
    let focus = entry.focused.iter().find(|(esid, _)| esid == sid).map(|(_, opt)| opt.as_deref());
    if !has_add && focus.is_none() { return 0; }
    let mut h = DefaultHasher::new();
    for a in entry.adds.iter().filter(|a| a.sid == sid) {
        (&a.id, &a.file, a.selection, &a.comment).hash(&mut h);
    }
    focus.hash(&mut h);
    h.finish().max(1)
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

fn ordered_selection(selection: Range) -> ((u32, u32), Option<DiffSide>, Option<DiffSide>) {
    let to_side = |s| match s { Side::Old => DiffSide::Deletions, Side::New => DiffSide::Additions };
    let (mut start, mut end) = (selection.start, selection.end);
    let (mut side, mut end_side) = (selection.side.map(to_side), selection.end_side.map(to_side).or_else(|| selection.side.map(to_side)));
    if start > end { std::mem::swap(&mut start, &mut end); std::mem::swap(&mut side, &mut end_side); }
    ((start, end), side, end_side.filter(|&s| Some(s) != side))
}

#[derive(Clone, Copy)]
enum CardSync<'a> {
    Update { id: &'a str, comment: &'a str },
    Upsert(&'a AddCommentArgs),
    Remove(&'a str),
    Clear,
}

fn apply_comment_args(f: &mut FileComment, args: &AddCommentArgs) {
    let (lines, side, end_side) = ordered_selection(args.selection);
    f.path.clone_from(&args.file); f.lines = Some(lines); f.side = side; f.end_side = end_side;
    f.comment.clone_from(&args.comment); f.origin = args.origin.or(Some(CommentOrigin::File));
}

fn composer_holds_for_server(s: &App, server: &ServerKey, sid: &str) -> bool {
    let same = crate::servers::runtime::same_peer_key;
    if let Some(r) = s.kernel.slots.try_untracked(&crate::restore::RESTORE)
        && let Some(shown) = r.shown.as_deref()
    {
        return shown == sid
            && r.shown_server().map_or_else(|| s.is_active_comment_server(server), |ss| same(ss, server));
    }
    s.active_session_id() == Some(sid) && s.is_active_comment_server(server)
}

fn sync_parked_quote_cards(s: &mut App, server: &ServerKey, sid: &str, op: CardSync<'_>) {
    let same = crate::servers::runtime::same_peer_key;
    if s.checkout.resolve_server(server).is_none() { return; }
    let needs_write = s.kernel.slots.try_untracked(&crate::restore::RESTORE).is_some_and(|r| {
        let Some(parked) = r.parked.get(sid) else { return false };
        let owner_ok = r.draft_owner(sid).map_or_else(|| same(s.checkout.active_untracked(), server), |o| same(o, server));
        if !owner_ok { return false; }
        match op {
            CardSync::Update { id, .. } | CardSync::Remove(id) => {
                parked.quotes.iter().any(|c| c.file().is_some_and(|f| f.id.as_deref() == Some(id)))
            }
            CardSync::Upsert(a) => {
                parked.quotes.iter().any(|c| c.file().is_some_and(|f| f.id.as_deref() == Some(a.id.as_str())))
            }
            CardSync::Clear => parked.quotes.iter().any(|c| c.file().is_some_and(|f| f.id.is_some())),
        }
    });
    if !needs_write { return; }
    let drop_parked = {
        let r = s.kernel.slots.get_mut(&crate::restore::RESTORE);
        let Some(parked) = r.parked.get_mut(sid) else { return };
        let mut changed = false;
        match op {
            CardSync::Update { id, comment } => {
                for q in &mut parked.quotes {
                    if let PromptComment::File(f) = q && f.id.as_deref() == Some(id) {
                        comment.clone_into(&mut f.comment);
                        changed = true;
                    }
                }
            }
            CardSync::Upsert(a) => {
                for q in &mut parked.quotes {
                    if let PromptComment::File(f) = q && f.id.as_deref() == Some(a.id.as_str()) {
                        apply_comment_args(f, a);
                        changed = true;
                    }
                }
            }
            CardSync::Remove(id) => {
                let before = parked.quotes.len();
                parked.quotes.retain(|c| c.file().is_none_or(|f| f.id.as_deref() != Some(id)));
                changed = parked.quotes.len() != before;
            }
            CardSync::Clear => {
                let before = parked.quotes.len();
                parked.quotes.retain(|c| c.file().is_none_or(|f| f.id.is_none()));
                changed = parked.quotes.len() != before;
            }
        }
        if !changed { return; }
        let drop_blank = if parked.is_empty() {
            let text = r.draft_text_owned(sid).unwrap_or_default();
            if r.parked.get(sid).is_some_and(|p| !p.worth_keeping(&text)) {
                let rem = r.parked.remove(sid).unwrap_or_default();
                text.trim().is_empty().then_some((text, rem))
            } else { None }
        } else { None };
        if drop_blank.is_none() { r.note_parked_drafts_changed(); }
        drop_blank
    };
    if let Some((text, remaining)) = drop_parked { s.park_draft(sid.to_owned(), text, remaining); }
}

fn upsert_pending_quote_card(s: &mut App, args: &AddCommentArgs) {
    if !composer_holds_for_server(s, &args.server, &args.sid) {
        sync_parked_quote_cards(s, &args.server, &args.sid, CardSync::Upsert(args));
        return;
    }
    let q = s.kernel.slots.get_mut(&crate::quote::QUOTE);
    for item in &mut q.items {
        if let PromptComment::File(f) = &mut item.comment && f.id.as_deref() == Some(args.id.as_str()) {
            apply_comment_args(f, args);
            return;
        }
    }
    let (lines, side, end_side) = ordered_selection(args.selection);
    q.push(FileComment {
        path: args.file.clone(), lines: Some(lines), side, end_side,
        comment: args.comment.clone(), preview: None, origin: args.origin.or(Some(CommentOrigin::File)),
        id: Some(args.id.clone()),
    });
}

fn remove_quote_card(s: &mut App, server: &ServerKey, sid: &str, id: &str) {
    if !composer_holds_for_server(s, server, sid) {
        sync_parked_quote_cards(s, server, sid, CardSync::Remove(id));
        return;
    }
    let removed_key = s.kernel.slots.get(&crate::quote::QUOTE).items.iter()
        .find(|q| q.comment.file().is_some_and(|f| f.id.as_deref() == Some(id))).map(|q| q.key);
    if let Some(key) = removed_key {
        if s.kernel.slots.untracked(&LINE_COMMENTS).active_card_for(server, crate::servers::runtime::same_peer_key) == Some(key) {
            s.kernel.slots.get_mut(&LINE_COMMENTS).active_card = None;
        }
        s.kernel.slots.get_mut(&crate::quote::QUOTE).items.retain(|q| q.comment.file().is_none_or(|f| f.id.as_deref() != Some(id)));
        cancel_card_if(s, key);
    }
}

pub(super) fn add_comment_unloaded(s: &mut App, args: AddCommentArgs, tx: &mut Tx) {
    if s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).is_some_and(is_slot_stale) { return; }
    let (token, base) = (s.server_jobs_token(), current_base(s).map(str::to_owned));
    let resolved = s.checkout.resolve_server(&args.server).unwrap_or_else(|| args.server.clone());
    if s.kernel.slots.try_untracked(&LINE_COMMENTS).is_some_and(LineComments::has_deleted_comment_tombstones) {
        s.kernel.slots.get_mut(&LINE_COMMENTS).unrecord_deleted_comment(
            &args.server, &args.sid, &args.id, crate::servers::runtime::same_peer_key,
        );
    }
    upsert_pending_quote_card(s, &args);
    let (ev_srv, evicted, should_load) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
        let (entry, ev_srv) = st.lazy.pending_lc_ops.entry_mut(resolved, token, base);
        let sid = args.sid.clone();
        let mut evicted_out = None;
        if let Some(pos) = entry.adds.iter().position(|a| a.sid == args.sid && a.id == args.id) {
            entry.adds[pos] = args;
        } else {
            if entry.adds.len() >= MAX_PENDING_ACTIONS {
                let ev = entry.adds.remove(0);
                let still_has = entry.adds.iter().any(|a| a.sid == ev.sid);
                entry.focused.retain(|(esid, eid)| {
                    *esid != ev.sid || match eid { Some(fid) => *fid != ev.id, None => still_has }
                });
                evicted_out = Some((ev.server, ev.sid, ev.id));
            }
            entry.adds.push(args);
        }
        entry.focused.retain(|(esid, _)| *esid != sid);
        (ev_srv, evicted_out, st.phase == LoadPhase::Idle && st.slot.is_idle())
    };
    if let Some(srv) = ev_srv && srv.token.strong_count() > 0 {
        for a in srv.adds { remove_quote_card(s, &a.server, &a.sid, &a.id); }
    }
    if let Some((esrv, esid, eid)) = evicted { remove_quote_card(s, &esrv, &esid, &eid); }
    s.kernel.slots.touch(&ANNOTATIONS_SPLIT);
    if should_load { request_load(s, false, false, Some(tx)); }
}

pub(super) fn update_comment_unloaded(s: &mut App, server: &ServerKey, sid: &str, id: &str, comment: String) -> bool {
    let (token, base) = (s.server_jobs_token(), current_base(s).map(str::to_owned));
    let updated = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT) else { return false };
        let Some(entry) = st.lazy.pending_lc_ops.find_mut(server, &token, base.as_deref()) else { return false };
        if let Some(item) = entry.adds.iter_mut().find(|a| a.sid == sid && a.id == id) {
            item.comment.clone_from(&comment);
            true
        } else {
            false
        }
    };
    if updated {
        if composer_holds_for_server(s, server, sid) {
            for item in &mut s.kernel.slots.get_mut(&crate::quote::QUOTE).items {
                if let PromptComment::File(f) = &mut item.comment && f.id.as_deref() == Some(id) {
                    f.comment.clone_from(&comment);
                }
            }
        } else {
            sync_parked_quote_cards(s, server, sid, CardSync::Update { id, comment: &comment });
        }
        s.kernel.slots.touch(&ANNOTATIONS_SPLIT);
    }
    updated
}

pub(super) fn set_focused_unloaded(s: &mut App, server: &ServerKey, sid: &str, id: Option<&str>, tx: &mut Tx) {
    let (token, base) = (s.server_jobs_token(), current_base(s).map(str::to_owned));
    let (changed, should_load) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT) else { return };
        if is_slot_stale(st) { return; }
        let may_have_saved = !st.lazy.saved_checked_empty;
        let Some(entry) = st.lazy.pending_lc_ops.find_mut(server, &token, base.as_deref()) else { return };
        match id {
            None => {
                let has_adds = entry.adds.iter().any(|a| a.sid == sid);
                let has_focus = entry.focused.iter().any(|(esid, _)| esid == sid);
                if !has_adds && !has_focus { return; }
                entry.focused.retain(|(esid, _)| esid != sid);
                if has_adds { entry.focused.push((sid.to_owned(), None)); }
                let _dropped = st.lazy.pending_lc_ops.prune_dead();
                (true, false)
            }
            Some(id) => {
                if !entry.adds.iter().any(|a| a.sid == sid && a.id == id) && !may_have_saved {
                    return;
                }
                entry.focused.retain(|(esid, _)| esid != sid);
                entry.focused.push((sid.to_owned(), Some(id.to_owned())));
                (true, st.phase == LoadPhase::Idle && st.slot.is_idle())
            }
        }
    };
    if changed { s.kernel.slots.touch(&ANNOTATIONS_SPLIT); }
    if should_load { request_load(s, false, false, Some(tx)); }
}

fn prune_lc_ops(s: &mut App, server: &ServerKey, sid: &str, id: Option<&str>) -> bool {
    let same = crate::servers::runtime::same_peer_key;
    let Some(st) = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT) else { return false };
    let mut changed = false;
    for e in &mut st.lazy.pending_lc_ops.servers {
        if !same(&e.server, server) { continue; }
        let before_a = e.adds.len();
        e.adds.retain(|a| a.sid != sid || id.is_some_and(|want| a.id != want));
        let still_has = e.adds.iter().any(|a| a.sid == sid);
        let before_f = e.focused.len();
        e.focused.retain(|(esid, eid)| {
            esid != sid || match (id, eid) {
                (None, _) => false,
                (Some(want), Some(fid)) => fid != want,
                (Some(_), None) => still_has,
            }
        });
        changed |= e.adds.len() != before_a || e.focused.len() != before_f;
    }
    changed |= st.lazy.pending_lc_ops.prune_dead();
    changed
}

pub(super) fn remove_comment_unloaded(s: &mut App, server: &ServerKey, sid: &str, id: &str) {
    if prune_lc_ops(s, server, sid, Some(id)) {
        s.kernel.slots.touch(&ANNOTATIONS_SPLIT);
    }
    let mut need_load = false;
    if maybe_has_saved_rows(s) {
        s.kernel.slots.get_mut(&LINE_COMMENTS).record_deleted_comment(
            server, sid, id, crate::servers::runtime::same_peer_key,
        );
        let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
        st.lazy.saved_load_requested = true;
        need_load = st.phase == LoadPhase::Idle && st.slot.is_idle();
    }
    remove_quote_card(s, server, sid, id);
    if need_load { request_load(s, false, false, None); }
}

pub(super) fn clear_comments_unloaded(s: &mut App, server: &ServerKey, sid: &str) {
    if prune_lc_ops(s, server, sid, None) {
        s.kernel.slots.touch(&ANNOTATIONS_SPLIT);
    }
    if !composer_holds_for_server(s, server, sid) {
        sync_parked_quote_cards(s, server, sid, CardSync::Clear);
    }
    if maybe_has_saved_rows(s) {
        s.kernel.slots.get_mut(&LINE_COMMENTS).record_cleared_session(
            server, sid, crate::servers::runtime::same_peer_key,
        );
        let start = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
            st.lazy.saved_load_requested = true;
            st.phase == LoadPhase::Idle && st.slot.is_idle()
        };
        if start { request_load(s, false, false, None); }
    }
}

pub(super) fn remove_card_unloaded(s: &mut App, key: u64) {
    let server = crate::servers::runtime::active(s).clone();
    let file_id = s.kernel.slots.get(&crate::quote::QUOTE).items.iter()
        .find(|q| q.key == key).and_then(|q| q.comment.file()).and_then(|f| f.id.clone());
    if let Some(id) = file_id && let Some(sid) = s.active_session_id().map(str::to_owned) {
        if !s.is_active_comment_server(&server) { return; }
        remove_comment_unloaded(s, &server, &sid, &id);
    } else {
        s.kernel.slots.get_mut(&crate::quote::QUOTE).remove(key);
    }
    if s.kernel.slots.untracked(&LINE_COMMENTS).active_card_for(&server, crate::servers::runtime::same_peer_key) == Some(key) {
        s.kernel.slots.get_mut(&LINE_COMMENTS).active_card = None;
    }
    cancel_card_if(s, key);
}

pub(super) fn replay_lc_ops(s: &mut App, module: AnnotationsModule, entries: Vec<ServerLcOps>, tx: &mut Tx) -> bool {
    let mut replayed = false;
    for entry in entries {
        if entry.token.strong_count() == 0 { continue; }
        let Some(target) = s.checkout.resolve_server(&entry.server) else { continue };
        let did = crate::servers::runtime::with_server(s, &target, |s| {
            let tok = s.server_jobs_token();
            if !entry.matches_identity(&tok, current_base(s)) { return false; }
            let mut applied = false;
            for add in entry.adds {
                (module.lc_add_with_id)(s, add, tx);
                applied = true;
            }
            for (sid, id) in entry.focused {
                (module.lc_set_focused)(s, &target, &sid, id.as_deref(), tx);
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
            tx.instant();
            request_open(s, OpenKind::LineCommentEvent { spot: Box::new(spot.clone()), event }, Some(tx));
        }
        machine::Event::DraftSubmitted { .. } | machine::Event::EditSubmitted { .. }
        | machine::Event::CommentHovered(_) | machine::Event::CommentDeleted { .. } => {}
    }
}

fn can_start_or_retry<T>(phase: LoadPhase, slot: &SplitSlot<T>) -> bool {
    (phase == LoadPhase::Idle && slot.is_idle())
        || (matches!(phase, LoadPhase::Failed { stale: false }) && slot_failed_stale(slot) == Some(false) && !slot.is_waiting_retry())
}

pub(super) fn record_lc_selection(s: &mut App, offer: selection::Offer, tx: &mut Tx) {
    if s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).is_some_and(super::ui_split::is_any_stale) { return; }
    let (origin, draft_dir) = capture_deferred_origin(s);
    let (load_ann, load_ui) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
        st.lazy.pending_lc_selection = Some(PendingLcSelection { origin, draft_dir, offer });
        (can_start_or_retry(st.phase, &st.slot), can_start_or_retry(st.ui.phase, &st.ui.slot))
    };
    s.kernel.slots.touch(&ANNOTATIONS_SPLIT);
    start_deferred_loads(s, load_ann, load_ui, tx);
}

fn start_deferred_loads(s: &mut App, load_ann: bool, load_ui: bool, tx: &mut Tx) {
    if load_ann { request_load(s, true, false, Some(&mut *tx)); }
    if load_ui && !s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).is_some_and(super::ui_split::is_any_stale) {
        super::ui_split::request_load(s, true, false, Some(tx));
    }
}

pub(super) fn clear_pending_lc_selection(s: &mut App) {
    if s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT).is_some_and(|st| {
        let had = st.lazy.pending_lc_selection.take().is_some();
        if had && st.lazy.active_modal().is_none() { restore_unstarted_phase(st); super::ui_split::restore_unstarted_phase(st); }
        had
    }) {
        s.kernel.slots.touch(&ANNOTATIONS_SPLIT);
    }
}

pub(super) fn record_lc_handoff(s: &mut App, spot: Spot, handoff: Handoff, tx: &mut Tx) {
    if s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).is_some_and(super::ui_split::is_any_stale) { return; }
    let (origin, draft_dir) = capture_deferred_origin(s);
    let (load_ann, load_ui) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
        st.lazy.pending_lc_handoff = Some(PendingLcHandoff { origin, draft_dir, spot, handoff });
        (can_start_or_retry(st.phase, &st.slot), can_start_or_retry(st.ui.phase, &st.ui.slot))
    };
    s.kernel.slots.touch(&ANNOTATIONS_SPLIT);
    start_deferred_loads(s, load_ann, load_ui, tx);
}

pub(super) fn clear_pending_lc_handoff(s: &mut App) {
    if s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT).is_some_and(|st| {
        let had = st.lazy.pending_lc_handoff.take().is_some();
        if had && st.lazy.active_modal().is_none() { restore_unstarted_phase(st); super::ui_split::restore_unstarted_phase(st); }
        had
    }) {
        s.kernel.slots.touch(&ANNOTATIONS_SPLIT);
    }
}

pub(super) fn selection_dispatch_unloaded(s: &mut App, event: selection::Event, tx: &mut Tx) -> bool {
    match event {
        selection::Event::Clear | selection::Event::Press => {
            let clear_handoff = matches!(event, selection::Event::Clear);
            let had = {
                let Some(st) = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT) else { return false };
                let a = st.lazy.pending_lc_selection.take().is_some();
                let b = clear_handoff && st.lazy.pending_lc_handoff.take().is_some();
                if (a || b) && st.lazy.active_modal().is_none() { restore_unstarted_phase(st); super::ui_split::restore_unstarted_phase(st); }
                a || b
            };
            if had { s.kernel.slots.touch(&ANNOTATIONS_SPLIT); }
            had
        }
        selection::Event::Release(offer, _) => { record_lc_selection(s, offer, tx); true }
        selection::Event::Tick(_) | selection::Event::Add => false,
    }
}

pub(super) fn replay_open(s: &mut App, m: AnnotationsModule, kind: OpenKind, tx: &mut Tx) -> bool {
    match kind {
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

fn dismiss_scrim() -> El {
    el().key("annotations-split-dismiss").a11y_hidden().absolute(0.0, 0.0).w_full().h_full()
        .transition(Transition::none())
        .on_background_press(|s: &mut App, tx: &mut Tx| { tx.instant(); let _cancelled = dismiss_pending(s, false, Some(tx)); })
}

fn skeleton(p: &Pal) -> El {
    col().key("annotations-split-skeleton").w_full().padding(14.0).gap(10.0)
        .child(skeleton_bar(p, 140.0, 12.0, 0.8))
        .child(skeleton_bar(p, 210.0, 10.0, 0.5))
        .child(skeleton_bar(p, 160.0, 10.0, 0.4))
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
        .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); let _cancelled = dismiss_pending(s, true, Some(tx)); })
        .build(k).key("annotations-split-close");
    col().key("annotations-split-failed").w_full().padding(14.0).gap(10.0)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(2.0).child(primary).child(close))
}

fn lazy_body<T>(p: &Pal, slot: &SplitSlot<T>, title: &str) -> El {
    LazyView::new(slot).region("annotations-split-region", title).region_role("group")
        .placeholder(|| skeleton(p)).failed(|err| failed(p, err)).ready(|_| skeleton(p)).finish().w_full()
}

pub(super) fn render_pending_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
    let split = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
    let Some(ctx) = split.lazy.active_modal() else { return Vec::new() };
    if !ctx.origin_valid(s, true) || !split.lazy.active_modal_item_exists(s, true) {
        schedule_poll_now(s);
        return Vec::new();
    }
    let Route::Session { server, .. } = &*s.route else { schedule_poll_now(s); return Vec::new(); };
    if !crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s)) {
        schedule_poll_now(s);
        return Vec::new();
    }
    if (split.phase != LoadPhase::Initialized && split.slot.value().is_some())
        || (split.ui.phase != LoadPhase::Initialized && split.ui.slot.value().is_some())
    {
        schedule_poll_now(s);
    }
    let hud = crate::shell::focus_mode::enter_overlay_palette(s, cx);
    let p = &*hud;
    let title = t!("session.quote.addComment");
    let body = if is_slot_stale(split) { lazy_body(p, &split.slot, title) }
        else if super::ui_split::is_stale(split) { lazy_body(p, &split.ui.slot, title) }
        else if split.slot.is_failed() { lazy_body(p, &split.slot, title) }
        else if split.ui.slot.is_failed() { lazy_body(p, &split.ui.slot, title) }
        else if split.phase != LoadPhase::Initialized { lazy_body(p, &split.slot, title) }
        else { lazy_body(p, &split.ui.slot, title) };
    let anchor = if composer_dock_visible(s, true) {
        let preferred = split.lazy.active_anchor();
        if cx.window_layout(&preferred).is_some() { Some(preferred) }
        else { cx.window_layout("composer-dock").map(|_| "composer-dock".to_owned()) }
    } else {
        None
    };
    if let Some(anchor) = anchor {
        let surface = popover::surface::<App>(p, MENU, "annotations-split-surface", title).w(280.0).child(body);
        return vec![dismiss_scrim(), popover::place(&s.diag.knobs, surface, &anchor, rune::Side::Top, Align::Start, 8.0)];
    }
    // Narrow Changes/Files views, `location_missing`, and unmounted anchors omit `composer-dock`;
    // center the fallback dialog so its card is always visible whenever the scrim is active.
    let win = widgets::dialog_window(cx, AppEnv::zoom(s));
    let card = widgets::dialog_card(p, DialogKind::Form)
        .key("annotations-split-card")
        .child(body)
        .modal_tx(true, |s: &mut App, tx: &mut Tx| { tx.instant(); let _cancelled = dismiss_pending(s, true, Some(tx)); });
    widgets::sized_modal("annotations-split-modal", p, DialogSize::Normal, Fit::Content, win, card)
}

pub(super) fn arm_wake_timer(gate: &Arc<WakeGate>, schedule: Waker, due: f64, now: f64) {
    arm_deadline(gate, &schedule, Some(due), now);
}

pub(super) fn swallow_pending_key(s: &App, ev: &KeyEvent, tx: &Tx) -> bool {
    if ev.key == Key::Escape || !is_pending_modal_open(s) { return false; }
    let focused = tx.focused();
    if matches!(focused, Some("annotations-split-retry" | "annotations-split-reload" | "annotations-split-close")) {
        return false;
    }
    let plain_mods = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo);
    let swallow_enter = ev.key == Key::Enter && !(ev.mods.alt || ev.mods.logo);
    let swallow_text = plain_mods
        && matches!(&ev.key, Key::Text(t) if !t.is_empty() && !t.chars().any(char::is_control));
    let swallow_edit = matches!(ev.key, Key::Backspace | Key::Delete) && !(ev.mods.alt || ev.mods.logo);
    (swallow_enter || swallow_text || swallow_edit)
        && focused.is_none_or(|k| matches!(k, "prompt" | "annotations-split-surface" | "annotations-split-card"))
}
