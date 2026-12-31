//! Sleep, lock, wall-clock freeze, and obstruction backlog discard + resync coordinator
//! (`anomalyco/opencode#70614`): executes pure [`machine`] effects without touching `s.inbox`,
//! reloads changed inactive resident tabs, lands open timelines settled, kicks candidate
//! `Request::Pending` reads once shared index resync completes, and reconciles alerts to at most
//! one notification per newly actionable unread session and one audio clip per tick.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use opencode_kit::model::{OptTimestamp, Pending, Project, SessionInfo};
use opencode_kit::servers::ServerKey;
pub(super) use opencode_runtime::machines::resync::PollAction;
use opencode_runtime::machines::resync::{
    self as machine, Effect, LockMask, Obstruction, PowerKind, ResumeProbe,
};
use rune::{Tracked, Tx, WakeKey};

use super::batch::{STREAM_BACKLOG, phase_stats, take_phase};
use crate::{App, Route, windows};

const MAX_BASELINE: usize = 256;
const RESYNC_TIMEOUT_WAKE_KEY: WakeKey = WakeKey::new(0x7265_7379_6e63_7430);

type Event = machine::Event<GapBaseline, crate::sounds::ResyncSoundPriority>;
pub(super) type ResidentMeta = (String, i64, OptTimestamp, OptTimestamp, Option<String>);
pub(super) type StreamCatchUp = machine::State<GapBaseline, crate::sounds::ResyncSoundPriority>;

#[derive(Clone, PartialEq, Eq)]
struct SessionSnap {
    idle: OptTimestamp,
    running: bool,
    failed: bool,
}

#[derive(Default)]
pub(super) struct GapBaseline {
    sessions: HashMap<String, SessionSnap>,
    request_ids: HashSet<String>,
    /// True when more than `MAX_BASELINE` pending requests existed at gap entry so omitted
    /// pre-existing requests never falsely alert as newly arrived.
    requests_truncated: bool,
    /// `RequestReads::current_epoch` when this baseline was captured (used when reconciling
    /// locked alerts without a full post-sleep `RequestReads::Reset`).
    captured_pending_epoch: u64,
    /// Max `idle` timestamp (ms) across ALL known sessions at gap entry (falling back to `wall_ms`),
    /// preventing ancient historical sessions omitted from the 256-entry map from alerting.
    watermark_ms: u64,
}

impl GapBaseline {
    fn insert_session(&mut self, i: &SessionInfo, running: &HashSet<String>) -> bool {
        if self.sessions.len() >= MAX_BASELINE {
            return false;
        }
        if !self.sessions.contains_key(i.id.as_str()) {
            self.sessions.insert(
                i.id.to_string(),
                SessionSnap {
                    idle: i.idle,
                    running: running.contains(i.id.as_str()),
                    failed: i.outcome_str() == Some("failed"),
                },
            );
        }
        true
    }

    fn capture(s: &App) -> Self {
        let mut out = Self {
            captured_pending_epoch: Tracked::untracked(&s.request_reads).current_epoch(),
            ..Self::default()
        };
        let (running, transcripts, sessions, tabs) = (
            Tracked::untracked(&s.running),
            Tracked::untracked(&s.transcripts),
            Tracked::untracked(&s.sessions),
            Tracked::untracked(&s.tabs),
        );
        let srv = crate::servers::runtime::active(s);
        out.watermark_ms = sessions
            .iter()
            .filter_map(|i| i.idle.get())
            .map(|ms| ms.max(0) as u64)
            .max()
            .unwrap_or_else(|| crate::wall_ms().max(0) as u64);
        let open_tabs: Option<HashSet<&str>> = (tabs.len() > 8 && sessions.len() > 8).then(|| {
            tabs.iter()
                .filter(|t| !t.is_draft() && t.server == *srv)
                .map(|t| t.id.as_str())
                .collect()
        });
        let has_tab = |sid: &str| match &open_tabs {
            Some(set) => set.contains(sid),
            None => tabs.iter().any(|t| !t.is_draft() && t.server == *srv && t.id == sid),
        };
        for i in sessions.iter() {
            let sid = i.id.as_str();
            if (running.contains(sid) || transcripts.contains_key(sid) || has_tab(sid))
                && !out.insert_session(i, running)
            {
                break;
            }
        }
        for i in sessions.iter() {
            if !out.insert_session(i, running) {
                break;
            }
        }
        for id in Tracked::untracked(&s.pending)
            .iter()
            .map(Pending::id)
            .chain(Tracked::untracked(&s.requests).iter().map(|(_, r)| r.as_str()))
        {
            if out.request_ids.contains(id) {
                continue;
            }
            if out.request_ids.len() >= MAX_BASELINE {
                out.requests_truncated = true;
                break;
            }
            out.request_ids.insert(id.to_owned());
        }
        out
    }

    fn clear_and_shrink(&mut self) {
        self.sessions.clear();
        self.sessions.shrink_to(0);
        self.request_ids.clear();
        self.request_ids.shrink_to(0);
        self.requests_truncated = false;
        self.captured_pending_epoch = 0;
        self.watermark_ms = 0;
    }
}

/// True while live motion animations, notifications, and sounds must be held back so alerts
/// reconcile once on unlock or after a post-gap resync settles.
pub(crate) fn alerts_held(s: &App) -> bool {
    let Some(slot) = s.kernel.slots.try_untracked(&STREAM_BACKLOG) else {
        return false;
    };
    let key = crate::servers::runtime::active(s);
    slot.catch_up.borrow().alerts_held(key)
}

/// Advances the idle frame clock anchor via [`machine::step`] when `!background`; returns `true`
/// iff a `>= 5 s` wall-clock jump occurred so the caller skips the fast exit and runs [`before_poll`].
pub(super) fn check_idle_frame_clock(s: &mut App) -> bool {
    let bounded = !crate::headless() || crate::harness_writes();
    if !s.live() || !bounded {
        return false;
    }
    let mono_secs = *s.clock;
    let needs_sample = s
        .kernel
        .slots
        .get_or_default_untracked(&STREAM_BACKLOG)
        .catch_up
        .borrow()
        .needs_clock_sample(mono_secs);
    if !needs_sample {
        return false;
    }
    let wall_ms = crate::wall_ms();
    let jumped = s
        .kernel
        .slots
        .get_or_default_untracked(&STREAM_BACKLOG)
        .catch_up
        .borrow()
        .clock_would_jump(mono_secs, wall_ms);
    if jumped {
        return true;
    }
    dispatch_event(s, None, Event::ClockSampled { mono_secs, wall_ms });
    false
}

fn with_target_server<R>(s: &mut App, key: &ServerKey, f: impl FnOnce(&mut App) -> R) -> Option<R> {
    crate::servers::runtime::with_server(s, key, f)
}

fn all_server_keys(s: &App) -> Vec<ServerKey> {
    let active = crate::servers::runtime::active(s).clone();
    let mut keys = vec![active.clone()];
    for key in s.checkout.keys_untracked_ref() {
        if *key != active {
            keys.push(key.clone());
        }
    }
    keys
}

fn boot_synced(s: &mut App, key: &ServerKey) -> bool {
    if !s.live() {
        return false;
    }
    if Tracked::untracked(&s.stops).active_sync.synced() {
        let already = s
            .kernel
            .slots
            .try_untracked(&STREAM_BACKLOG)
            .is_some_and(|slot| slot.catch_up.borrow().is_ever_synced(key));
        if !already {
            dispatch_event(s, None, Event::BootSynced { server: key.clone() });
        }
        return true;
    }
    s.kernel
        .slots
        .try_untracked(&STREAM_BACKLOG)
        .is_some_and(|slot| slot.catch_up.borrow().is_ever_synced(key))
}

fn has_server_entry(s: &App, key: &ServerKey) -> bool {
    s.kernel
        .slots
        .try_untracked(&STREAM_BACKLOG)
        .is_some_and(|slot| slot.catch_up.borrow().has_server_entry(key))
}

fn drop_phase(s: &App, key: &ServerKey) {
    drop(take_phase(s, key));
}

fn settle_and_wake(s: &mut App, key: &ServerKey, tx: Option<&mut Tx>) {
    if let Some(tx) = tx {
        if matches!(&*Tracked::untracked(&s.route), Route::Session { server, .. } if server == key) {
            session_view::line_reveal::settle(s, tx);
            session_view::jump::settle_in_place(s, tx);
        }
        tx.wake_after(Duration::ZERO);
    } else if let Some(w) = Tracked::untracked(&s.waker).as_ref() {
        w();
    }
}

fn wake_native_streams() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        opencode_kit::client::Server::wake_reconnects();
        opencode_kit::client::verify_streams();
    }
}

fn collect_resume_probes(s: &mut App) -> Vec<ResumeProbe> {
    let keys = all_server_keys(s);
    let mut probes = Vec::with_capacity(keys.len());
    for key in keys {
        let Some(probe) = with_target_server(s, &key, |s| {
            let (phase_busy, _) = phase_stats(s, &key);
            let stats = windows::peer::stream_gap_stats(s);
            ResumeProbe {
                server: key.clone(),
                shared_unpolled: stats.shared_unpolled,
                member_unpolled: stats.member_unpolled,
                phase_busy,
            }
        }) else {
            continue;
        };
        probes.push(probe);
    }
    probes
}

fn arm_all_baselines(s: &mut App, drop_phases: bool) {
    for key in all_server_keys(s) {
        let _ = with_target_server(s, &key, |s| {
            if drop_phases {
                drop_phase(s, &key);
            }
            if !boot_synced(s, &key) || has_server_entry(s, &key) {
                return;
            }
            let baseline = GapBaseline::capture(s);
            dispatch_event(s, None, Event::BaselineArmed { server: key.clone(), baseline });
        });
    }
}

fn discard_and_resync_server(s: &mut App, key: &ServerKey, mut tx: Option<&mut Tx>) {
    let started = with_target_server(s, key, |s| {
        if !boot_synced(s, key) {
            return None;
        }
        drop_phase(s, key);
        let fallback_baseline = (!has_server_entry(s, key)).then(|| GapBaseline::capture(s));
        let min_sync_epoch = Tracked::untracked(&s.stops).active_sync.current_epoch();
        windows::peer::discard_server_backlog(s);
        crate::reconnect::arm_stream_gaps(s);
        s.stream_lost();
        s.stream_back();
        s.resync_shared();
        s.resync_view();
        let pending_min_epoch = Tracked::untracked(&s.request_reads).reset_epoch();
        settle_and_wake(s, key, tx.as_deref_mut());
        Some((fallback_baseline, min_sync_epoch, pending_min_epoch))
    })
    .flatten();
    if let Some((fallback_baseline, min_sync_epoch, pending_min_epoch)) = started {
        dispatch_event(
            s,
            tx,
            Event::ResyncStarted {
                server: key.clone(),
                fallback_baseline,
                min_sync_epoch,
                pending_min_epoch,
                now: rune::time::Instant::now(),
            },
        );
    }
}

fn discard_and_resync_member(s: &mut App, key: &ServerKey, mut tx: Option<&mut Tx>) {
    let _ = with_target_server(s, key, |s| {
        if !boot_synced(s, key) {
            return;
        }
        drop_phase(s, key);
        windows::peer::discard_member_backlog(s);
        s.stream_back();
        s.resync_view();
        s.note_tab_titles();
        settle_and_wake(s, key, tx.as_deref_mut());
    });
}

fn kick_candidate_pending_reads(s: &mut App, server: &ServerKey) -> bool {
    with_target_server(s, server, |s| {
        let mut sids: Vec<String> = Vec::new();
        let mut global_dirs: Vec<Option<String>> = Vec::new();
        let push_sid = |sids: &mut Vec<String>, sid: &str| {
            if !sid.is_empty() && sid != "global" && !sids.iter().any(|x| x == sid) {
                sids.push(sid.to_owned());
            }
        };
        for sid in Tracked::untracked(&s.running).iter() {
            push_sid(&mut sids, sid);
        }
        for (sid, _) in Tracked::untracked(&s.requests).iter() {
            push_sid(&mut sids, sid);
        }
        for p in Tracked::untracked(&s.pending).iter() {
            if p.session() == "global" {
                let dir = p.directory().filter(|d| !d.is_empty()).map(str::to_owned);
                if !global_dirs.contains(&dir) {
                    global_dirs.push(dir);
                }
            } else {
                push_sid(&mut sids, p.session());
            }
        }
        let open_id = match &*Tracked::untracked(&s.route) {
            Route::Session { id, server: route_srv }
                if route_srv == server && !Tracked::untracked(&s.queue.starts).has(id) =>
            {
                Some(id.clone())
            }
            _ => None,
        };
        if let Some(id) = &open_id {
            s.read_open_requests(id);
        }
        for sid in &sids {
            s.read_requests(sid);
        }
        for dir in &global_dirs {
            s.read_global_forms(dir.as_deref());
        }
        Tracked::untracked(&s.request_reads).has_active_reads()
    })
    .unwrap_or(false)
}

fn reconcile_alerts(s: &mut App, server: &ServerKey, mut baseline: GapBaseline, pending_min_epoch: Option<u64>) {
    let pending_epoch = pending_min_epoch.unwrap_or(baseline.captured_pending_epoch);
    let sound = with_target_server(s, server, |s| {
        let srv = crate::servers::runtime::active(s).clone();
        let new_reqs: Vec<Pending> = {
            let reads = Tracked::untracked(&s.request_reads);
            Tracked::untracked(&s.pending)
                .iter()
                .filter(|p| {
                    !baseline.request_ids.contains(p.id())
                        && (!baseline.requests_truncated || reads.arrived_after(p.id(), pending_epoch))
                })
                .cloned()
                .collect()
        };
        let new_sessions: Vec<(String, bool, i64)> = {
            let (sessions, running) = (Tracked::untracked(&s.sessions), Tracked::untracked(&s.running));
            let running_parents: Option<HashSet<&str>> = (sessions.len() > 16 && !running.is_empty()).then(|| {
                sessions
                    .iter()
                    .filter_map(|c| c.parent.as_deref().filter(|_| running.contains(c.id.as_str())))
                    .collect()
            });
            sessions
                .iter()
                .filter_map(|info| {
                    if info.parent.is_some()
                        || running.contains(info.id.as_str())
                        || (!running.is_empty()
                            && running_parents.as_ref().map_or_else(
                                || sessions.iter().any(|c| c.parent.as_deref() == Some(info.id.as_str()) && running.contains(c.id.as_str())),
                                |parents| parents.contains(info.id.as_str()),
                            ))
                    {
                        return None;
                    }
                    let failed = info.outcome_str() == Some("failed");
                    let unread = info.unread() || crate::session_menu::unread::manual(s, &srv, &info.id);
                    let done = match baseline.sessions.get(info.id.as_str()) {
                        Some(b) => b.running || b.idle != info.idle || (!b.failed && failed),
                        None => info.idle.get().is_some_and(|ms| (ms.max(0) as u64) > baseline.watermark_ms),
                    };
                    if !done
                        || !unread
                        || crate::session_menu::preferences::silenced(s, &srv, &info.id)
                        || s.session_alert_title(&info.id).is_none()
                    {
                        return None;
                    }
                    Some((info.id.to_string(), failed, info.idle.get().unwrap_or(info.updated)))
                })
                .collect()
        };
        let mut notified: HashSet<String> = HashSet::new();
        for p in &new_reqs {
            let target = s.root_of(p.session()).to_owned();
            if !notified.contains(&target) && crate::notifications::notify_resync_request(s, p) {
                notified.insert(target);
            }
        }
        for (sid, failed, _) in &new_sessions {
            if !notified.contains(sid) && crate::notifications::notify_resync_session(s, sid, *failed) {
                notified.insert(sid.clone());
            }
        }
        let mut cands: Vec<crate::sounds::ResyncSoundKind<'_>> =
            Vec::with_capacity(new_reqs.len() + new_sessions.len());
        cands.extend(new_reqs.iter().map(crate::sounds::ResyncSoundKind::Pending));
        cands.extend(new_sessions.iter().map(|(sid, failed, stamp)| {
            crate::sounds::ResyncSoundKind::Session { sid, failed: *failed, stamp: *stamp }
        }));
        crate::sounds::pick_resync_alert(s, &cands).map(|(p, c)| (p, c.to_owned()))
    })
    .flatten();
    if let Some((prio, clip)) = sound {
        dispatch_event(s, None, Event::SoundQueued { prio, clip });
    }
    baseline.clear_and_shrink();
}

fn execute_effects(s: &mut App, mut tx: Option<&mut Tx>, effects: Vec<Effect<GapBaseline>>) {
    for effect in effects {
        match effect {
            Effect::ArmAllBaselines => arm_all_baselines(s, false),
            Effect::SuspendAllForSleep => arm_all_baselines(s, true),
            Effect::WakeNativeStreams => wake_native_streams(),
            Effect::DiscardAndResyncAllServers => {
                for key in all_server_keys(s) {
                    discard_and_resync_server(s, &key, tx.as_deref_mut());
                }
            }
            Effect::DiscardAndResyncServer(server) => discard_and_resync_server(s, &server, tx.as_deref_mut()),
            Effect::DiscardAndResyncMember(server) => discard_and_resync_member(s, &server, tx.as_deref_mut()),
            Effect::ResyncOwedView(server) => {
                drop_phase(s, &server);
                s.stream_back();
                s.resync_view();
                s.note_tab_titles();
                settle_and_wake(s, &server, tx.as_deref_mut());
            }
            Effect::DropArmedBaseline(mut baseline) => baseline.clear_and_shrink(),
            Effect::SettleView(server) => settle_and_wake(s, &server, tx.as_deref_mut()),
            Effect::KickCandidatePendingReads(server) => {
                let has_active = kick_candidate_pending_reads(s, &server);
                dispatch_event(
                    s,
                    tx.as_deref_mut(),
                    Event::PendingReadsChecked { server, has_active, now: rune::time::Instant::now() },
                );
            }
            Effect::ReconcileAlerts { server, baseline, pending_min_epoch } => {
                reconcile_alerts(s, &server, baseline, pending_min_epoch);
            }
            Effect::PlaySound(clip) => crate::sounds::play(&clip),
            Effect::ArmTimeoutWake { delay } => {
                if let Some(tx) = tx.as_deref_mut() {
                    tx.wake_after_key(RESYNC_TIMEOUT_WAKE_KEY, delay);
                } else {
                    dispatch_event(s, None, Event::TimeoutWakeDeferred);
                    if let Some(w) = Tracked::untracked(&s.waker).as_ref() {
                        w();
                    }
                }
            }
            Effect::CancelTimeoutWake => {
                if let Some(tx) = tx.as_deref_mut() {
                    tx.cancel_wake(RESYNC_TIMEOUT_WAKE_KEY);
                }
            }
            Effect::SkipHeard => {}
        }
    }
}

fn dispatch_event(s: &mut App, tx: Option<&mut Tx>, event: Event) {
    let effects = {
        let slot = s.kernel.slots.get_or_default_untracked(&STREAM_BACKLOG);
        let mut cu = slot.catch_up.borrow_mut();
        machine::step(&mut cu, event)
    };
    execute_effects(s, tx, effects);
}

/// System power, screen lock, and console session transitions across active and parked servers.
pub(crate) fn on_power(s: &mut App, event: rune::PowerEvent, tx: &mut Tx) {
    let kind = match event {
        rune::PowerEvent::WillSleep => PowerKind::WillSleep,
        rune::PowerEvent::DidWake { .. } => PowerKind::DidWake,
        rune::PowerEvent::ScreenLocked => PowerKind::Lock { flag: LockMask::SCREEN_LOCKED, active: true },
        rune::PowerEvent::ScreenUnlocked => PowerKind::Lock { flag: LockMask::SCREEN_LOCKED, active: false },
        rune::PowerEvent::SessionInactive => PowerKind::Lock { flag: LockMask::SESSION_INACTIVE, active: true },
        rune::PowerEvent::SessionActive => PowerKind::Lock { flag: LockMask::SESSION_INACTIVE, active: false },
        _ => return,
    };
    let probes = if s
        .kernel
        .slots
        .try_untracked(&STREAM_BACKLOG)
        .is_some_and(|slot| slot.catch_up.borrow().would_unlock(kind))
    {
        collect_resume_probes(s)
    } else {
        Vec::new()
    };
    let (mono_secs, wall_ms) = (*s.clock, crate::wall_ms());
    dispatch_event(
        s,
        Some(tx),
        Event::Power { kind, mono_secs, wall_ms, probes, now: rune::time::Instant::now() },
    );
    match kind {
        PowerKind::WillSleep => windows::peer::set_sleeping(s, true),
        PowerKind::DidWake => windows::peer::set_sleeping(s, false),
        PowerKind::Lock { .. } => {}
    }
}

fn on_obstruction(s: &mut App, flag: u8, active: bool, tx: Option<&mut Tx>) {
    let probes = if s
        .kernel
        .slots
        .try_untracked(&STREAM_BACKLOG)
        .is_some_and(|slot| slot.catch_up.borrow().would_resume_from_obstruction(flag, active))
    {
        collect_resume_probes(s)
    } else {
        Vec::new()
    };
    dispatch_event(s, tx, Event::Obstruction { flag, active, probes });
    windows::peer::set_obstruction(s, flag, active);
}

pub(crate) fn on_visibility(s: &mut App, shown: bool, tx: &mut Tx) {
    on_obstruction(s, Obstruction::OCCLUDED, !shown, Some(tx));
}

pub(crate) fn on_focus(_s: &mut App, _focused: bool, _tx: &mut Tx) {}

pub(crate) fn on_minimized(s: &mut App, minimized: bool, tx: &mut Tx) {
    on_obstruction(s, Obstruction::MINIMIZED, minimized, Some(tx));
}

pub(crate) fn on_hidden(s: &mut App, hidden: bool, tx: Option<&mut Tx>) {
    on_obstruction(s, Obstruction::HIDDEN, hidden, tx);
}

pub(super) fn before_poll(s: &mut App, key: &ServerKey, background: bool, tx: &mut Tx) -> PollAction {
    if s.kernel
        .slots
        .try_untracked(&STREAM_BACKLOG)
        .is_some_and(|slot| slot.catch_up.borrow().is_sleeping())
    {
        return PollAction::SkipHeard;
    }
    let peer_resync_owed = windows::peer::take_resync_owed(s);
    let bounded = !crate::headless() || crate::harness_writes();
    let clock_sample = (!background && s.live() && bounded).then(|| (*s.clock, crate::wall_ms()));
    let effects = {
        let slot = s.kernel.slots.get_or_default_untracked(&STREAM_BACKLOG);
        let mut cu = slot.catch_up.borrow_mut();
        machine::step(
            &mut cu,
            Event::BeforePoll {
                server: key.clone(),
                peer_resync_owed,
                clock_sample,
                now: rune::time::Instant::now(),
            },
        )
    };
    let action = if effects.iter().any(|e| matches!(e, Effect::SkipHeard)) {
        PollAction::SkipHeard
    } else {
        PollAction::Normal
    };
    execute_effects(s, Some(tx), effects);
    action
}

pub(super) fn snapshot_resident_meta(s: &App) -> Vec<ResidentMeta> {
    let key = crate::servers::runtime::active(s);
    if !s
        .kernel
        .slots
        .try_untracked(&STREAM_BACKLOG)
        .is_some_and(|slot| slot.catch_up.borrow().is_resyncing(key))
    {
        return Vec::new();
    }
    let open = match &*Tracked::untracked(&s.route) {
        Route::Session { id, server } if server == key => Some(id.as_str()),
        _ => None,
    };
    Tracked::untracked(&s.transcripts)
        .keys()
        .filter(|sid| open != Some(sid.as_str()))
        .filter_map(|sid| {
            let i = s.session_untracked(sid)?;
            Some((sid.clone(), i.updated, i.idle, i.busy, i.revert().map(str::to_owned)))
        })
        .collect()
}

pub(super) fn on_sessions_landed(s: &mut App, pre_list: &[ResidentMeta], epoch: u64, tx: &mut Tx) {
    let to_reload: Vec<String> = pre_list
        .iter()
        .filter_map(|(sid, updated, idle, busy, revert)| {
            let i = s.session_untracked(sid)?;
            (i.updated != *updated || i.idle != *idle || i.busy != *busy || i.revert() != revert.as_deref())
                .then(|| sid.clone())
        })
        .collect();
    for sid in to_reload {
        s.reload_session(&sid);
    }
    let server = crate::servers::runtime::active(s).clone();
    dispatch_event(s, Some(tx), Event::SessionsLanded { server, epoch });
}

pub(super) fn on_active_landed(s: &mut App, epoch: u64, tx: &mut Tx) {
    let server = crate::servers::runtime::active(s).clone();
    let synced_now = Tracked::untracked(&s.stops).active_sync.synced();
    dispatch_event(s, Some(tx), Event::ActiveLanded { server, epoch, synced_now });
}

pub(super) fn on_pending_landed(s: &mut App, epoch: u64, tx: &mut Tx) {
    let server = crate::servers::runtime::active(s).clone();
    let has_active = Tracked::untracked(&s.request_reads).has_active_reads();
    dispatch_event(
        s,
        Some(tx),
        Event::PendingLanded { server, epoch, has_active, now: rune::time::Instant::now() },
    );
}

/// Plays at most one highest-priority reconciled sound clip accumulated across all servers that
/// settled during the current poll tick.
pub(crate) fn flush_resync_sound(s: &mut App) {
    if s.kernel.slots.try_untracked(&STREAM_BACKLOG).is_none() {
        return;
    }
    dispatch_event(s, None, Event::FlushSound);
}

/// Applies one `/permission` (`is_form = false`) or `/form` (`is_form = true`) snapshot at `epoch`.
pub(super) fn apply_pending_kind(
    s: &mut App,
    session: &str,
    directory: Option<&str>,
    epoch: u64,
    is_form: bool,
    items: Vec<Pending>,
) -> bool {
    let matches_kind = |p: &Pending| matches!(p, Pending::Form { .. }) == is_form;
    let matches_dir = |p: &Pending| {
        session != "global"
            || match (p.directory(), directory.filter(|d| !d.is_empty())) {
                (Some(a), Some(b)) => {
                    opencode_kit::path::same(opencode_kit::path::trim(a), opencode_kit::path::trim(b))
                }
                (None, None) => true,
                _ => false,
            }
    };
    let item_ids: Option<HashSet<&str>> = (items.len() > 16).then(|| items.iter().map(Pending::id).collect());
    let in_items = |id: &str| item_ids.as_ref().map_or_else(|| items.iter().any(|i| i.id() == id), |set| set.contains(id));
    let mut to_drop: Vec<String> = {
        let (pending, mut by_id, mut hits) = (s.pending.as_slice(), None, 0usize);
        s.requests.iter().filter(|(sid, id)| {
            sid == session
                && !in_items(id)
                && !s.request_reads.arrived_after(id, epoch)
                && crate::session::meta::status::lookup_pending_indexed(
                    pending, id, &mut hits, &mut by_id, |p| matches_kind(p) && matches_dir(p),
                )
                .unwrap_or_else(|| session != "global" && (!id.starts_with("per")) == is_form)
        }).map(|(_, id)| id.clone()).collect()
    };
    let mut changed = false;
    let mut dropped: Vec<String> = s
        .pending
        .iter()
        .filter(|p| {
            p.session() == session
                && matches_kind(p)
                && matches_dir(p)
                && !in_items(p.id())
                && !s.request_reads.arrived_after(p.id(), epoch)
        })
        .map(|p| p.id().to_owned())
        .collect();
    if !dropped.is_empty() {
        let reads = &s.request_reads;
        s.pending.retain(|p| {
            p.session() != session
                || !matches_kind(p)
                || !matches_dir(p)
                || in_items(p.id())
                || reads.arrived_after(p.id(), epoch)
        });
        changed = true;
    }
    drop(item_ids);
    if !to_drop.is_empty() {
        {
            let drop_set: Option<HashSet<&str>> = (to_drop.len() > 16).then(|| to_drop.iter().map(String::as_str).collect());
            s.requests.retain(|(sid, id)| {
                sid != session || !drop_set.as_ref().map_or_else(|| to_drop.contains(id), |set| set.contains(id.as_str()))
            });
        }
        if dropped.len() > 16 || to_drop.len() > 16 {
            {
                let seen: HashSet<&str> = dropped.iter().map(String::as_str).collect();
                to_drop.retain(|id| !seen.contains(id.as_str()));
            }
            dropped.extend(to_drop);
        } else {
            for id in to_drop {
                if !dropped.contains(&id) { dropped.push(id); }
            }
        }
        changed = true;
    }
    for id in &dropped {
        s.request_reads.forget_sse(id);
        if s.kernel.slots.try_untracked(&crate::question::QUESTION).is_some_and(|d| d.has_request(id)) {
            s.kernel.slots.get_mut(&crate::question::QUESTION).forget(id);
        }
        s.remove_permission_sent(id);
        crate::notifications::answered(s, id);
    }
    let mut seen: Option<HashSet<String>> = (items.len() > 2 && s.pending.len() + items.len() > 16)
        .then(|| s.pending.iter().map(|p| p.id().to_owned()).collect());
    for p in items {
        if s.request_reads.replied_after(p.id(), epoch) { continue; }
        if let Some(set) = seen.as_mut() {
            if set.contains(p.id()) {
                if !s.kernel.slots.get(&crate::permission::PERMISSION_SENT).for_server(s.checkout.active_untracked()).replied(p.id()) {
                    changed |= s.requests.insert((p.session().to_owned(), p.id().to_owned()));
                }
                continue;
            }
            set.insert(p.id().to_owned());
        }
        changed |= s.add_pending(p);
    }
    changed
}

pub(super) fn projects_eq(a: &[Project], b: &[Project]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.id == y.id
                && x.name == y.name
                && x.directory == y.directory
                && x.active == y.active
                && x.icon == y.icon
        })
}