//! Sleep, lock, wall-clock freeze, and offscreen/unfocused backlog discard + resync coordinator
//! (`anomalyco/opencode#70614`): discards stale/overflowed stream queues without touching `s.inbox`,
//! reloads changed inactive resident tabs, lands open timelines settled, and reconciles alerts to
//! at most one notification per newly actionable unread session and one audio clip per settlement.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use opencode_kit::model::{OptTimestamp, Pending, Project};
use opencode_kit::servers::ServerKey;
use rune::{Tracked, Tx};

use super::batch::{MAX_HEARD, STREAM_BACKLOG, phase_stats, take_phase};
use crate::{App, Route, windows};

const MAX_BASELINE: usize = 256;
const WALL_JUMP_MS: i64 = 5_000;
const STALE_EVENT_AGE: Duration = Duration::from_secs(3);
const RESYNC_SETTLE_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) type ResidentMeta = (String, i64, OptTimestamp, OptTimestamp, Option<String>);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum WindowSight { #[default] VisibleFocused, VisibleUnfocused, Offscreen }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PollAction { Normal, SkipHeard }

#[derive(Clone, PartialEq, Eq)]
struct SessionSnap { idle: OptTimestamp, running: bool, failed: bool }

#[derive(Default)]
struct GapBaseline { sessions: HashMap<String, SessionSnap>, request_ids: HashSet<String> }

impl GapBaseline {
    fn capture(s: &App) -> Self {
        let mut out = Self::default();
        let (running, transcripts, sessions, tabs) = (Tracked::untracked(&s.running), Tracked::untracked(&s.transcripts), Tracked::untracked(&s.sessions), Tracked::untracked(&s.tabs));
        let srv = crate::servers::runtime::active(s);
        let mut add = |i: &opencode_kit::model::SessionInfo| {
            if out.sessions.len() >= MAX_BASELINE || out.sessions.contains_key(i.id.as_str()) { return; }
            out.sessions.insert(i.id.to_string(), SessionSnap { idle: i.idle, running: running.contains(i.id.as_str()), failed: i.outcome_str() == Some("failed") });
        };
        for i in sessions.iter() {
            if running.contains(i.id.as_str()) || transcripts.contains_key(i.id.as_str()) || tabs.iter().any(|t| !t.is_draft() && t.server == *srv && t.id == i.id) { add(i); }
        }
        for i in sessions.iter() { if out.sessions.len() >= MAX_BASELINE { break; } add(i); }
        for id in Tracked::untracked(&s.pending).iter().map(Pending::id).chain(Tracked::untracked(&s.requests).iter().map(|(_, r)| r.as_str())) {
            if out.request_ids.len() >= MAX_BASELINE { break; }
            out.request_ids.insert(id.to_owned());
        }
        out
    }

    fn clear_and_shrink(&mut self) {
        self.sessions.clear(); self.sessions.shrink_to(0);
        self.request_ids.clear(); self.request_ids.shrink_to(0);
    }
}

enum ServerCatchUp {
    Suspended { baseline: GapBaseline },
    Resyncing { baseline: GapBaseline, sessions_landed: bool, active_landed: bool, pending_landed: bool, await_pending: bool, started_at: rune::time::Instant },
}

pub(super) struct StreamCatchUp {
    visible: bool, focused: bool, hidden: bool, minimized: bool,
    suspended: bool, wall_jump_pending: bool,
    last_frame_clock: Option<f64>, last_frame_wall_ms: Option<i64>,
    ever_synced: HashSet<ServerKey>, servers: HashMap<ServerKey, ServerCatchUp>,
}

impl Default for StreamCatchUp {
    fn default() -> Self {
        Self {
            visible: true, focused: true, hidden: false, minimized: false, suspended: false,
            wall_jump_pending: false, last_frame_clock: None, last_frame_wall_ms: None,
            ever_synced: HashSet::new(), servers: HashMap::new(),
        }
    }
}

impl StreamCatchUp {
    fn sight(&self) -> WindowSight {
        if !self.visible || self.hidden || self.minimized { WindowSight::Offscreen }
        else if !self.focused { WindowSight::VisibleUnfocused }
        else { WindowSight::VisibleFocused }
    }

    #[inline]
    pub(super) fn needs_poll(&self) -> bool { self.wall_jump_pending || self.suspended || !self.servers.is_empty() }

    pub(super) fn note_frame_clock(&mut self, live: bool, bounded: bool, clock: f64, wall_ms: i64) {
        if live && bounded && !self.suspended
            && let (Some(prev_clock), Some(prev_wall)) = (self.last_frame_clock, self.last_frame_wall_ms)
        {
            let mono_ms = ((clock - prev_clock).max(0.0) * 1000.0) as i64;
            if wall_ms.saturating_sub(prev_wall).max(0).saturating_sub(mono_ms) >= WALL_JUMP_MS {
                self.wall_jump_pending = true;
            }
        }
        self.last_frame_clock = Some(clock);
        self.last_frame_wall_ms = Some(wall_ms);
    }

    fn take_baseline(&mut self, key: &ServerKey, s: &App) -> GapBaseline {
        match self.servers.remove(key) {
            Some(ServerCatchUp::Suspended { baseline } | ServerCatchUp::Resyncing { baseline, .. }) => baseline,
            None => GapBaseline::capture(s),
        }
    }
}

fn boot_synced(s: &App, key: &ServerKey) -> bool {
    if !s.live() { return false; }
    let mut cu = s.kernel.slots.get_or_default_untracked(&STREAM_BACKLOG).catch_up.borrow_mut();
    if Tracked::untracked(&s.stops).active_sync.synced() { cu.ever_synced.insert(key.clone()); return true; }
    cu.ever_synced.contains(key)
}

fn drop_phase(s: &App, key: &ServerKey) {
    drop(take_phase(s, key));
}

fn for_each_server(s: &mut App, mut f: impl FnMut(&mut App, &ServerKey)) {
    let active = crate::servers::runtime::active(s).clone();
    let keys: Vec<ServerKey> = s.checkout.keys_untracked_ref().cloned().collect();
    f(s, &active);
    for key in keys { if key != active { let _ = crate::servers::runtime::with_server(s, &key, |s| f(s, &key)); } }
}

fn settle_and_wake(s: &mut App, key: &ServerKey, tx: Option<&mut Tx>) {
    if let Some(tx) = tx {
        if matches!(&*Tracked::untracked(&s.route), Route::Session { server, .. } if server == key) {
            session_view::line_reveal::settle(s, tx);
            session_view::jump::settle(s, tx);
        }
        tx.wake_after(Duration::ZERO);
    } else if let Some(w) = Tracked::untracked(&s.waker).as_ref() { w(); }
}

fn wake_native_streams() {
    #[cfg(not(target_arch = "wasm32"))]
    { opencode_kit::client::Server::wake_reconnects(); opencode_kit::client::verify_streams(); }
}

fn discard_and_resync_server(s: &mut App, key: &ServerKey, tx: Option<&mut Tx>) {
    if !boot_synced(s, key) { return; }
    drop_phase(s, key);
    let baseline = s.kernel.slots.get_or_default_untracked(&STREAM_BACKLOG).catch_up.borrow_mut().take_baseline(key, s);
    windows::peer::discard_server_backlog(s);
    crate::reconnect::arm_stream_gaps(s);
    s.stream_lost();
    s.stream_back();
    s.resync_shared();
    s.resync_view();
    let await_pending = Tracked::untracked(&s.request_reads).has_in_flight();
    s.kernel.slots.get_or_default_untracked(&STREAM_BACKLOG).catch_up.borrow_mut().servers.insert(
        key.clone(),
        ServerCatchUp::Resyncing {
            baseline, sessions_landed: false, active_landed: false,
            pending_landed: false, await_pending, started_at: rune::time::Instant::now(),
        },
    );
    settle_and_wake(s, key, tx);
}

fn discard_and_resync_member(s: &mut App, key: &ServerKey, tx: Option<&mut Tx>) {
    if !boot_synced(s, key) { return; }
    drop_phase(s, key);
    windows::peer::discard_member_backlog(s);
    s.stream_back();
    s.resync_view();
    s.note_tab_titles();
    settle_and_wake(s, key, tx);
}

fn check_backlog_and_discard(s: &mut App, key: &ServerKey, tx: Option<&mut Tx>, on_resume: bool) -> bool {
    if !boot_synced(s, key) { return false; }
    let (phase_busy, phase_len) = phase_stats(s, key);
    let (raw_pending, member_heard, oldest) = windows::peer::pending_stream_stats(s);
    let total = raw_pending.saturating_add(member_heard).saturating_add(phase_len);
    let stale = oldest.is_some_and(|t| rune::time::Instant::now().saturating_duration_since(t) >= STALE_EVENT_AGE);
    let trigger = if on_resume { phase_busy || total > MAX_HEARD || (total > 0 && stale) } else { total > MAX_HEARD || (total > 1 && stale) };
    if !trigger { return false; }
    if raw_pending > MAX_HEARD || (raw_pending > 0 && (stale || !windows::peer::has_other_members(s))) {
        discard_and_resync_server(s, key, tx);
    } else {
        discard_and_resync_member(s, key, tx);
    }
    true
}

/// System power, screen lock, and console session transitions across active and parked servers.
pub(crate) fn on_power(s: &mut App, event: rune::PowerEvent, tx: &mut Tx) {
    match event {
        rune::PowerEvent::WillSleep | rune::PowerEvent::ScreenLocked | rune::PowerEvent::SessionInactive => {
            {
                let mut cu = s.kernel.slots.get_or_default_untracked(&STREAM_BACKLOG).catch_up.borrow_mut();
                cu.suspended = true;
                cu.wall_jump_pending = false;
            }
            for_each_server(s, |s, key| {
                if !boot_synced(s, key) { return; }
                drop_phase(s, key);
                let mut cu = s.kernel.slots.get_or_default_untracked(&STREAM_BACKLOG).catch_up.borrow_mut();
                let baseline = cu.take_baseline(key, s);
                cu.servers.insert(key.clone(), ServerCatchUp::Suspended { baseline });
            });
        }
        rune::PowerEvent::DidWake { .. } | rune::PowerEvent::ScreenUnlocked | rune::PowerEvent::SessionActive => {
            {
                let mut cu = s.kernel.slots.get_or_default_untracked(&STREAM_BACKLOG).catch_up.borrow_mut();
                cu.suspended = false;
                cu.wall_jump_pending = false;
                cu.last_frame_clock = Some(*s.clock);
                cu.last_frame_wall_ms = Some(crate::wall_ms());
            }
            wake_native_streams();
            for_each_server(s, |s, key| discard_and_resync_server(s, key, Some(&mut *tx)));
        }
    }
}

fn on_sight_change(s: &mut App, mut tx: Option<&mut Tx>, all_servers: bool, update: impl FnOnce(&mut StreamCatchUp)) {
    let resumed = {
        let mut cu = s.kernel.slots.get_or_default_untracked(&STREAM_BACKLOG).catch_up.borrow_mut();
        let before = cu.sight();
        update(&mut cu);
        let after = cu.sight();
        before != after && (after == WindowSight::VisibleFocused || (before == WindowSight::Offscreen && after == WindowSight::VisibleUnfocused))
    };
    if !resumed { return; }
    if all_servers { for_each_server(s, |s, key| { let _ = check_backlog_and_discard(s, key, tx.as_deref_mut(), true); }); }
    else { let key = crate::servers::runtime::active(s).clone(); let _ = check_backlog_and_discard(s, &key, tx, true); }
}

pub(crate) fn on_visibility(s: &mut App, shown: bool, tx: &mut Tx) { on_sight_change(s, Some(tx), shown, |cu| cu.visible = shown); }
pub(crate) fn on_focus(s: &mut App, focused: bool, tx: &mut Tx) { on_sight_change(s, Some(tx), false, |cu| cu.focused = focused); }
pub(crate) fn on_minimized(s: &mut App, minimized: bool, tx: &mut Tx) { on_sight_change(s, Some(tx), !minimized, |cu| cu.minimized = minimized); }
pub(crate) fn on_hidden(s: &mut App, hidden: bool, tx: Option<&mut Tx>) {
    on_sight_change(s, tx, !hidden, |cu| { cu.hidden = hidden; if hidden { cu.focused = false; } });
}

pub(super) fn before_poll(s: &mut App, key: &ServerKey, background: bool, tx: &mut Tx) -> PollAction {
    if windows::peer::take_resync_owed(s) {
        drop_phase(s, key);
        s.stream_back();
        s.resync_view();
        s.note_tab_titles();
        settle_and_wake(s, key, Some(tx));
        return PollAction::SkipHeard;
    }
    let wall_jumped = !background && std::mem::take(&mut s.kernel.slots.get_or_default_untracked(&STREAM_BACKLOG).catch_up.borrow_mut().wall_jump_pending);
    if wall_jumped {
        wake_native_streams();
        for_each_server(s, |s, k| discard_and_resync_server(s, k, Some(&mut *tx)));
        return PollAction::SkipHeard;
    }
    let (suspended, sight, timed_out) = {
        let cu = s.kernel.slots.get_or_default_untracked(&STREAM_BACKLOG).catch_up.borrow();
        let suspended = cu.suspended || matches!(cu.servers.get(key), Some(ServerCatchUp::Suspended { .. }));
        let timed_out = matches!(cu.servers.get(key), Some(ServerCatchUp::Resyncing { started_at, .. }) if rune::time::Instant::now().saturating_duration_since(*started_at) >= RESYNC_SETTLE_TIMEOUT);
        (suspended, cu.sight(), timed_out)
    };
    if suspended { return PollAction::SkipHeard; }
    if timed_out { settle_resync(s, key); }
    let away = !tx.window_visible() || !Tracked::untracked(&s.window).focused || sight != WindowSight::VisibleFocused;
    if away && check_backlog_and_discard(s, key, Some(tx), false) { return PollAction::SkipHeard; }
    PollAction::Normal
}

pub(super) fn snapshot_resident_meta(s: &App) -> Vec<ResidentMeta> {
    let key = crate::servers::runtime::active(s);
    if !s.kernel.slots.try_untracked(&STREAM_BACKLOG).is_some_and(|slot| matches!(slot.catch_up.borrow().servers.get(key), Some(ServerCatchUp::Resyncing { .. }))) { return Vec::new(); }
    let open = match &*Tracked::untracked(&s.route) { Route::Session { id, server } if server == key => Some(id.as_str()), _ => None };
    Tracked::untracked(&s.transcripts).keys().filter(|sid| open != Some(sid.as_str())).filter_map(|sid| {
        let i = s.session_untracked(sid)?;
        Some((sid.clone(), i.updated, i.idle, i.busy, i.revert().map(str::to_owned)))
    }).collect()
}

fn mark_resync_reply(s: &mut App, kind: u8) {
    let key = crate::servers::runtime::active(s).clone();
    let ready = {
        let Some(slot) = s.kernel.slots.try_untracked(&STREAM_BACKLOG) else { return };
        let mut cu = slot.catch_up.borrow_mut();
        if kind == 1 && Tracked::untracked(&s.stops).active_sync.synced() { cu.ever_synced.insert(key.clone()); }
        match cu.servers.get_mut(&key) {
            Some(ServerCatchUp::Resyncing { sessions_landed, active_landed, pending_landed, await_pending, .. }) => {
                match kind { 0 => *sessions_landed = true, 1 => *active_landed = true, _ => *pending_landed = true }
                *sessions_landed && *active_landed && (*pending_landed || !*await_pending || !Tracked::untracked(&s.request_reads).has_in_flight())
            }
            _ => false,
        }
    };
    if ready { settle_resync(s, &key); }
}

pub(super) fn on_sessions_landed(s: &mut App, pre_list: &[ResidentMeta]) {
    let to_reload: Vec<String> = pre_list.iter().filter_map(|(sid, updated, idle, busy, revert)| {
        let i = s.session_untracked(sid)?;
        (i.updated != *updated || i.idle != *idle || i.busy != *busy || i.revert() != revert.as_deref()).then(|| sid.clone())
    }).collect();
    for sid in to_reload { s.reload_session(&sid); }
    mark_resync_reply(s, 0);
}

pub(super) fn on_active_landed(s: &mut App) { mark_resync_reply(s, 1); }
pub(super) fn on_pending_landed(s: &mut App) { mark_resync_reply(s, 2); }

fn settle_resync(s: &mut App, key: &ServerKey) {
    let mut baseline = {
        let Some(slot) = s.kernel.slots.try_untracked(&STREAM_BACKLOG) else { return };
        let mut cu = slot.catch_up.borrow_mut();
        match cu.servers.remove(key) {
            Some(ServerCatchUp::Resyncing { baseline, .. }) => baseline,
            Some(other) => { cu.servers.insert(key.clone(), other); return; }
            None => return,
        }
    };
    let srv = crate::servers::runtime::active(s).clone();
    let new_reqs: Vec<Pending> = Tracked::untracked(&s.pending).iter().filter(|p| !baseline.request_ids.contains(p.id())).cloned().collect();
    let new_sessions: Vec<(String, bool, i64)> = {
        let (sessions, running) = (Tracked::untracked(&s.sessions), Tracked::untracked(&s.running));
        sessions.iter().filter_map(|info| {
            if info.parent.is_some() || running.contains(info.id.as_str())
                || sessions.iter().any(|c| c.parent.as_deref() == Some(info.id.as_str()) && running.contains(c.id.as_str()))
            { return None; }
            let failed = info.outcome_str() == Some("failed");
            let unread = info.unread() || crate::session_menu::unread::manual(s, &srv, &info.id);
            let done = match baseline.sessions.get(info.id.as_str()) {
                Some(b) => b.running || b.idle != info.idle || (!b.failed && failed),
                None => info.idle.get().is_some(),
            };
            if !done || (!unread && !failed) || crate::session_menu::preferences::silenced(s, &srv, &info.id) || s.session_alert_title(&info.id).is_none() { return None; }
            Some((info.id.to_string(), failed, info.idle.get().unwrap_or(info.updated)))
        }).collect()
    };
    let mut notified: HashSet<String> = HashSet::new();
    for p in &new_reqs { if notified.insert(s.root_of(p.session()).to_owned()) { crate::notifications::notify_resync_request(s, p); } }
    for (sid, failed, _) in &new_sessions { if notified.insert(sid.clone()) { crate::notifications::notify_resync_session(s, sid, *failed); } }
    let mut cands: Vec<crate::sounds::ResyncSoundKind<'_>> = Vec::with_capacity(new_reqs.len() + new_sessions.len());
    cands.extend(new_reqs.iter().map(crate::sounds::ResyncSoundKind::Pending));
    cands.extend(new_sessions.iter().map(|(sid, failed, stamp)| crate::sounds::ResyncSoundKind::Session { sid, failed: *failed, stamp: *stamp }));
    crate::sounds::play_resync_alert(s, &cands);
    baseline.clear_and_shrink();
}

/// Applies one `/permission` (`is_form = false`) or `/form` (`is_form = true`) snapshot at `epoch`.
pub(super) fn apply_pending_kind(s: &mut App, session: &str, directory: Option<&str>, epoch: u64, is_form: bool, items: Vec<Pending>) -> bool {
    let matches_kind = |p: &Pending| matches!(p, Pending::Form { .. }) == is_form;
    let matches_dir = |p: &Pending| session != "global" || match (p.directory(), directory.filter(|d| !d.is_empty())) {
        (Some(a), Some(b)) => opencode_kit::path::same(opencode_kit::path::trim(a), opencode_kit::path::trim(b)),
        (None, None) => true,
        _ => false,
    };
    let to_drop: Vec<String> = s.requests.iter().filter(|(sid, id)| {
        sid == session && !items.iter().any(|i| i.id() == id) && !s.request_reads.arrived_after(id, epoch)
            && match s.pending.iter().find(|p| p.id() == id) { Some(p) => matches_kind(p) && matches_dir(p), None => session != "global" && (!id.starts_with("per")) == is_form }
    }).map(|(_, id)| id.clone()).collect();
    let mut changed = false;
    let mut dropped: Vec<String> = s.pending.iter().filter(|p| {
        p.session() == session && matches_kind(p) && matches_dir(p) && !items.iter().any(|i| i.id() == p.id()) && !s.request_reads.arrived_after(p.id(), epoch)
    }).map(|p| p.id().to_owned()).collect();
    if !dropped.is_empty() {
        let reads = &s.request_reads;
        s.pending.retain(|p| p.session() != session || !matches_kind(p) || !matches_dir(p) || items.iter().any(|i| i.id() == p.id()) || reads.arrived_after(p.id(), epoch));
        changed = true;
    }
    if !to_drop.is_empty() {
        s.requests.retain(|(sid, id)| sid != session || !to_drop.iter().any(|d| d == id));
        for id in to_drop { if !dropped.iter().any(|d| d == &id) { dropped.push(id); } }
        changed = true;
    }
    for id in &dropped {
        s.request_reads.forget_sse(id);
        s.kernel.slots.get_mut(&crate::question::QUESTION).forget(id);
        s.kernel.slots.get_mut(&crate::permission::PERMISSION_SENT).0.remove(id);
        crate::notifications::answered(s, id);
    }
    for p in items { changed |= s.add_pending(p); }
    changed
}

pub(super) fn projects_eq(a: &[Project], b: &[Project]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.id == y.id && x.name == y.name && x.directory == y.directory && x.active == y.active && x.icon == y.icon)
}
