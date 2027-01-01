//! Per-peer wake masking and pure-streaming-tick deferral for obstructed and sleeping windows.
//!
//! Tracks each window's obstruction bitmask (`OCCLUDED | HIDDEN | MINIMIZED`) and sleep state
//! (`PowerEvent::WillSleep` / `DidWake`) in an untracked `opencode_kernel::Slot`, mirroring
//! `opencode_runtime::machines::resync`. On native targets:
//! - Off-thread `EventHub::subscribe` wakes (`WakePolicy::VisibleOrLeader`) wake every visible
//!   member and skip obstructed/sleeping members, keeping one awake obstructed leader (preferring
//!   `Role::Main` over `Role::Settings`) whenever every awake member is obstructed so shared state
//!   (`apply_shared_for_peer`), live alerts, taskbar updates, and `keep_awake` continue advancing,
//!   while deferring pure coalescable `EventHub` wakes when no awake member is visible or wants
//!   them. When every member is sleeping, zero windows are woken (`before_poll` returns `SkipHeard`).
//! - Off-thread shared-index wakes (`WakePolicy::VisibleOnly`, `peer::waker`) wake visible members
//!   only and defer until a member resumes.
//! - UI-thread `fan_out_heard` skips enqueuing and waking obstructed/sleeping siblings for pure
//!   streaming ticks (`session.text.delta`, `session.reasoning.delta`, `session.step.streamed`,
//!   `session.tool.progress`, `session.usage.updated`) already applied to the shared vault when no
//!   plugin, fixture recorder, motion logger, assistive speech listener (for `session.text.delta`
//!   and `session.step.streamed`), pending session start, or degraded link wants them, marking
//!   those siblings `View::Stale` + deferred to avoid streaming-tick growth in `Member::heard`
//!   without triggering an HTTP resync on resume (retained non-streaming events remain FIFO).
//! - All `rune::Waker` calls run strictly outside the leaf `peer.wakers` mutex and all `RefCell`
//!   borrows, preventing lock inversion.
//!
//! On single-window `wasm32`, delivery stays unconditional while invoking wakers outside the lock.

#![forbid(unsafe_code)]

use std::sync::Arc;

/// Which members to wake when an off-thread signal fires on a [`WakeSet`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WakePolicy {
    /// Wake visible members, or one awake obstructed leader if none is visible (none if all sleep).
    VisibleOrLeader,
    /// Wake visible members only, deferring when none is visible until a member resumes.
    VisibleOnly,
}

/// Deduplicated wakers collected under a lock or `RefCell` borrow and invoked after releasing it
/// (inline for 0 or 1 distinct waker so the common path allocates nothing).
#[derive(Default)]
pub(super) enum Collected {
    #[default]
    None,
    One(rune::Waker),
    Many(Vec<rune::Waker>),
}

#[inline]
fn same_waker(a: &rune::Waker, b: &rune::Waker) -> bool {
    Arc::as_ptr(a).cast::<()>().addr() == Arc::as_ptr(b).cast::<()>().addr()
}

impl Collected {
    fn push(&mut self, wake: rune::Waker) {
        match std::mem::replace(self, Self::None) {
            Self::None => *self = Self::One(wake),
            Self::One(first) if same_waker(&first, &wake) => *self = Self::One(first),
            Self::One(first) => *self = Self::Many(vec![first, wake]),
            Self::Many(mut list) => {
                if !list.iter().any(|existing| same_waker(existing, &wake)) {
                    list.push(wake);
                }
                *self = Self::Many(list);
            }
        }
    }

    pub(super) fn wake_all(self) {
        match self {
            Self::None => {}
            Self::One(w) => w(),
            Self::Many(list) => list.into_iter().for_each(|w| w()),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex, PoisonError};

    use opencode_kit::servers::ServerKey;
    use opencode_kit::servers::link::Link;
    use rune::Tracked;

    use super::super::{Member, ServerPeer, View};
    use super::{Collected, WakePolicy};
    use crate::events::{Heard, PluginWantsStamp};
    use crate::{App, Source};

    const STREAM_TEXT_DELTA: u8 = 1 << 0;
    const STREAM_STEP: u8 = 1 << 1;
    const STREAM_TOOL_PROGRESS: u8 = 1 << 2;
    const STREAM_USAGE: u8 = 1 << 3;
    const STREAM_REASONING_DELTA: u8 = 1 << 4;
    const STREAM_DELTA: u8 = STREAM_TEXT_DELTA | STREAM_REASONING_DELTA;
    const STREAM_SPEECH: u8 = STREAM_TEXT_DELTA | STREAM_STEP;
    const STREAM_COALESCABLE: u8 = STREAM_DELTA | STREAM_TOOL_PROGRESS;
    const STREAM_ALL: u8 = STREAM_DELTA | STREAM_STEP | STREAM_TOOL_PROGRESS | STREAM_USAGE;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum Role { #[default] Main, Settings }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum Deferred { #[default] Quiet, Pending }

    /// Explicit window-level obstruction and sleep state.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum WindowMode {
        #[default]
        Visible,
        Obstructed { mask: u8 },
        Sleeping { obstruction_mask: u8 },
    }

    impl WindowMode {
        #[inline]
        const fn is_visible(self) -> bool { matches!(self, Self::Visible) }

        #[inline]
        const fn mask(self) -> u8 {
            match self {
                Self::Visible => 0,
                Self::Obstructed { mask } => mask,
                Self::Sleeping { obstruction_mask } => obstruction_mask,
            }
        }

        #[inline]
        const fn from_parts(sleeping: bool, mask: u8) -> Self {
            if sleeping { Self::Sleeping { obstruction_mask: mask } }
            else if mask == 0 { Self::Visible }
            else { Self::Obstructed { mask } }
        }

        #[inline]
        const fn with_obstruction(self, flag: u8, active: bool) -> Self {
            let next = if active { self.mask() | flag } else { self.mask() & !flag };
            Self::from_parts(matches!(self, Self::Sleeping { .. }), next)
        }

        #[inline]
        const fn with_sleeping(self, sleeping: bool) -> Self { Self::from_parts(sleeping, self.mask()) }

        #[inline]
        const fn into_state(self, deferred: Deferred) -> WakeState {
            match self {
                Self::Visible => WakeState::Visible,
                Self::Obstructed { .. } => WakeState::Obstructed(deferred),
                Self::Sleeping { .. } => WakeState::Sleeping(deferred),
            }
        }
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum WakeState {
        #[default]
        Visible,
        Obstructed(Deferred),
        Sleeping(Deferred),
    }

    impl WakeState {
        #[inline]
        const fn deferred(self) -> Deferred {
            match self {
                Self::Visible => Deferred::Quiet,
                Self::Obstructed(d) | Self::Sleeping(d) => d,
            }
        }
    }

    pub struct WakerEntry {
        token: u64,
        wake: rune::Waker,
        state: WakeState,
        role: Role,
    }

    pub type WakeSet = Arc<Mutex<Vec<WakerEntry>>>;

    /// UI-thread per-member wake state and pure-streaming-tick demand bitmask.
    pub struct MemberWake {
        mode: WindowMode,
        role: Role,
        stream_wants: u8,
        suppressed: Deferred,
    }

    impl MemberWake {
        const fn new(mode: WindowMode, role: Role) -> Self {
            // Conservative until the member's first `sync_checked_out` / `sync_parked`.
            Self { mode, role, stream_wants: STREAM_ALL, suppressed: Deferred::Quiet }
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct ParkedWakeStamp {
        plugins: PluginWantsStamp,
        runtime_ver: u64,
        checkout_ver: u64,
        starts_ver: u64,
        links_ver: u64,
        speech: bool,
        mode: WindowMode,
        role: Role,
    }

    #[derive(Default)]
    struct WindowWake {
        mode: Cell<WindowMode>,
        parked_stamp: Cell<Option<ParkedWakeStamp>>,
    }

    static WINDOW_WAKE: opencode_kernel::Slot<WindowWake> = opencode_kernel::Slot::new();

    #[inline]
    fn window_mode(s: &App) -> WindowMode {
        s.kernel.slots.try_untracked(&WINDOW_WAKE).map_or(WindowMode::Visible, |slot| slot.mode.get())
    }

    #[inline]
    fn window_role(s: &App) -> Role {
        if Tracked::untracked(&s.window).is_settings() { Role::Settings } else { Role::Main }
    }

    #[inline]
    fn has_shared_pending(peer: &ServerPeer) -> bool {
        peer.stream.events.has_pending() || !peer.stream.pending.try_borrow().is_ok_and(|p| p.is_empty())
    }

    #[inline]
    fn speech_listening(app: &App) -> bool {
        if app.kernel.slots.try_untracked(&crate::speech::SPEECH).is_none() { return false; }
        let _paused = rune::tracked::Paused::new();
        crate::speech::listening(app)
    }

    fn clear_member_suppressed(peer: &ServerPeer, token: u64) {
        if let Ok(mut members) = peer.members.try_borrow_mut()
            && let Some(m) = members.iter_mut().find(|m| m.token == token)
        {
            m.wake_state.suppressed = Deferred::Quiet;
        }
    }

    #[inline]
    fn any_visible(entries: &[WakerEntry]) -> bool {
        entries.iter().any(|e| matches!(e.state, WakeState::Visible))
    }

    #[inline]
    fn any_deferred(entries: &[WakerEntry]) -> bool {
        entries.iter().any(|e| e.state.deferred() == Deferred::Pending)
    }

    #[inline]
    fn leader_index(entries: &[WakerEntry]) -> Option<usize> {
        entries.iter().position(|e| matches!(e.state, WakeState::Obstructed(_)) && e.role == Role::Main)
            .or_else(|| entries.iter().position(|e| matches!(e.state, WakeState::Obstructed(_))))
    }

    /// Collects wakers matching `policy`, returning the elected obstructed leader's token (if any)
    /// so UI-thread callers can clear its `MemberWake.suppressed` flag after releasing the lock.
    fn collect_locked(entries: &mut [WakerEntry], policy: WakePolicy, out: &mut Collected) -> Option<u64> {
        if any_visible(entries) {
            for entry in entries {
                match &mut entry.state {
                    WakeState::Visible => out.push(entry.wake.clone()),
                    WakeState::Obstructed(d) | WakeState::Sleeping(d) => *d = Deferred::Pending,
                }
            }
            return None;
        }
        let leader = match policy {
            WakePolicy::VisibleOrLeader => leader_index(entries),
            WakePolicy::VisibleOnly => None,
        };
        let mut woken_leader = None;
        for (idx, entry) in entries.iter_mut().enumerate() {
            if leader == Some(idx) {
                entry.state = WakeState::Obstructed(Deferred::Quiet);
                out.push(entry.wake.clone());
                woken_leader = Some(entry.token);
            } else if let WakeState::Obstructed(d) | WakeState::Sleeping(d) = &mut entry.state {
                *d = Deferred::Pending;
            }
        }
        woken_leader
    }

    #[inline]
    fn stream_tick_bit(h: &Heard) -> u8 {
        let Heard::Event(e) = h else { return 0 };
        match e.ty.as_ref() {
            "session.text.delta" => STREAM_TEXT_DELTA,
            "session.reasoning.delta" => STREAM_REASONING_DELTA,
            "session.step.streamed" => STREAM_STEP,
            "session.tool.progress" => STREAM_TOOL_PROGRESS,
            "session.usage.updated" => STREAM_USAGE,
            _ => 0,
        }
    }

    fn stream_wants_checked_out(s: &mut App, speech: bool) -> u8 {
        let active = crate::servers::runtime::active(s).as_str();
        if matches!(Tracked::untracked(&s.source), Source::Fixture)
            || Tracked::untracked(&s.queue.starts).has_any_rollback()
            || Tracked::untracked(&s.services.server_links).state(active) != Link::Online
        {
            return STREAM_ALL;
        }
        let w = s.event_data_wants_cached();
        (if w.delta_data { STREAM_DELTA } else { 0 })
            | (if w.step_data { STREAM_STEP } else { 0 })
            | (if w.tool_progress_meta { STREAM_TOOL_PROGRESS } else { 0 })
            | (if w.usage_data { STREAM_USAGE } else { 0 })
            | (if speech { STREAM_SPEECH } else { 0 })
    }

    fn stream_wants_for_server(app: &App, server: &ServerKey, source: &Source, speech: bool) -> u8 {
        if matches!(source, Source::Fixture)
            || Tracked::untracked(&app.queue.starts).has_any_rollback()
            || Tracked::untracked(&app.services.server_links).state(server.as_str()) != Link::Online
        {
            return STREAM_ALL;
        }
        let wants = |ty| crate::plugin_host::wants_event_for_server(app, server, ty);
        (if wants("session.text.delta") { STREAM_TEXT_DELTA } else { 0 })
            | (if wants("session.reasoning.delta") { STREAM_REASONING_DELTA } else { 0 })
            | (if wants("session.step.streamed") { STREAM_STEP } else { 0 })
            | (if wants("session.tool.progress") { STREAM_TOOL_PROGRESS } else { 0 })
            | (if wants("session.usage.updated") { STREAM_USAGE } else { 0 })
            | (if speech { STREAM_SPEECH } else { 0 })
    }

    #[inline] fn member_wants_coalescable(m: &Member) -> bool {
        match m.wake_state.mode { WindowMode::Visible => true, WindowMode::Obstructed { .. } => (m.wake_state.stream_wants & STREAM_COALESCABLE) != 0, WindowMode::Sleeping { .. } => false }
    }
    #[inline] fn any_wants_coalescable(ms: &[Member]) -> bool { ms.iter().any(member_wants_coalescable) }

    fn sync_coalescable_wake(peer: &ServerPeer, next: bool, recheck: bool, wakes: &mut Collected) {
        peer.stream.events.set_wake_on_coalescable(next);
        if !recheck || !has_shared_pending(peer) { return; }
        let woken = { let mut e = peer.wakers.lock().unwrap_or_else(PoisonError::into_inner); collect_locked(&mut e, WakePolicy::VisibleOrLeader, wakes) };
        if let Some(token) = woken { clear_member_suppressed(peer, token); }
    }

    fn member_has_local_pending(m: &Member) -> bool {
        m.wake_state.suppressed == Deferred::Pending
            || m.view == View::Stale
            || !m.heard.is_empty()
            || m.resync_owed
    }

    fn apply_peer_mode(peer: &ServerPeer, token: u64, next: WindowMode, role: Role, prev_override: Option<bool>, wakes: &mut Collected) -> bool {
        let shared_pending = has_shared_pending(peer);
        let Ok(mut members) = peer.members.try_borrow_mut() else { return false };
        let prev_wake = prev_override.unwrap_or_else(|| any_wants_coalescable(&members));
        let (mut local_pending, mut changed, mut other_suppressed) = (false, false, false);
        for m in members.iter_mut() {
            if m.token == token {
                changed = m.wake_state.mode != next || m.wake_state.role != role;
                m.wake_state.mode = next;
                m.wake_state.role = role;
                local_pending = member_has_local_pending(m);
                if next.is_visible() && local_pending && m.wake.is_some() {
                    m.wake_state.suppressed = Deferred::Quiet;
                }
            } else if m.wake_state.suppressed == Deferred::Pending {
                other_suppressed = true;
            }
        }
        let next_wake = changed && any_wants_coalescable(&members);
        drop(members);
        if !changed { return true; }
        let mut clear_token = None;
        {
            let mut entries = peer.wakers.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(idx) = entries.iter().position(|e| e.token == token) {
                let prev = entries[idx].state;
                let prev_deferred = prev.deferred();
                entries[idx].role = role;
                entries[idx].state = next.into_state(prev_deferred);
                match next {
                    WindowMode::Visible if prev_deferred == Deferred::Pending || local_pending => {
                        wakes.push(entries[idx].wake.clone());
                    }
                    WindowMode::Obstructed { .. }
                        if matches!(prev, WakeState::Sleeping(_))
                            && !any_visible(&entries)
                            && (shared_pending || local_pending || other_suppressed || any_deferred(&entries))
                            && leader_index(&entries) == Some(idx) =>
                    {
                        entries[idx].state = WakeState::Obstructed(Deferred::Quiet);
                        wakes.push(entries[idx].wake.clone());
                        clear_token = Some(token);
                    }
                    WindowMode::Sleeping { .. }
                        if !matches!(prev, WakeState::Sleeping(_))
                            && !any_visible(&entries)
                            && (shared_pending || other_suppressed || any_deferred(&entries)) =>
                    {
                        clear_token = collect_locked(&mut entries, WakePolicy::VisibleOrLeader, wakes);
                    }
                    _ => {}
                }
            }
        }
        if let Some(woken) = clear_token { clear_member_suppressed(peer, woken); }
        sync_coalescable_wake(peer, next_wake, next_wake && !prev_wake, wakes);
        true
    }

    fn update_member(
        peer: &ServerPeer, token: u64, mode: WindowMode, role: Role, stream_wants: u8, wakes: &mut Collected,
    ) -> bool {
        let (mut mode_or_role_changed, mut wants_changed, mut prev_wake, mut next_wake) = (false, false, false, false);
        {
            let Ok(mut members) = peer.members.try_borrow_mut() else { return false };
            if let Some(idx) = members.iter().position(|m| m.token == token) {
                let prev = members[idx].wake_state.stream_wants;
                mode_or_role_changed = members[idx].wake_state.mode != mode || members[idx].wake_state.role != role;
                wants_changed = prev != stream_wants;
                if wants_changed || mode_or_role_changed { prev_wake = any_wants_coalescable(&members); }
                if wants_changed {
                    let m = &mut members[idx]; m.wake_state.stream_wants = stream_wants;
                    if (stream_wants & !prev) != 0
                        && !mode_or_role_changed
                        && matches!(m.wake_state.mode, WindowMode::Obstructed { .. })
                        && m.wake_state.suppressed == Deferred::Pending
                        && let Some(w) = &m.wake
                    {
                        m.wake_state.suppressed = Deferred::Quiet;
                        wakes.push(w.clone());
                    }
                    if !mode_or_role_changed { next_wake = any_wants_coalescable(&members); }
                }
            }
        }
        if mode_or_role_changed { return apply_peer_mode(peer, token, mode, role, Some(prev_wake), wakes); }
        if wants_changed { sync_coalescable_wake(peer, next_wake, next_wake && !prev_wake, wakes); }
        true
    }

    fn sync_parked_into(s: &mut App, mode: WindowMode, role: Role, speech: bool, wakes: &mut Collected) {
        let stamp = ParkedWakeStamp {
            plugins: PluginWantsStamp::capture(s),
            runtime_ver: crate::servers::runtime::version(),
            checkout_ver: s.checkout.version(),
            starts_ver: Tracked::version(&s.queue.starts),
            links_ver: Tracked::version(&s.services.server_links),
            speech,
            mode,
            role,
        };
        if s.kernel.slots.try_untracked(&WINDOW_WAKE).and_then(|slot| slot.parked_stamp.get()) == Some(stamp) {
            return;
        }
        let mut updates: Vec<(Rc<ServerPeer>, u64, u8)> = Vec::new();
        let app: &App = s;
        crate::servers::runtime::visit_parked_stores(app, |key, source, link| {
            if let Some(peer) = &link.peer {
                updates.push((Rc::clone(peer), link.token, stream_wants_for_server(app, key, source, speech)));
            }
        });
        let mut all_ok = true;
        for (peer, token, wants) in updates {
            all_ok &= update_member(&peer, token, mode, role, wants, wakes);
        }
        if all_ok {
            s.kernel.slots.get_or_default_untracked(&WINDOW_WAKE).parked_stamp.set(Some(stamp));
        }
    }

    fn apply_window_mode(s: &mut App, next: WindowMode) {
        if window_mode(s) == next { return; }
        s.kernel.slots.get_or_default_untracked(&WINDOW_WAKE).mode.set(next);
        let role = window_role(s);
        let mut targets: Vec<(Rc<ServerPeer>, u64)> = Vec::new();
        let app: &App = s;
        let link = Tracked::untracked(&app.store);
        if let Some(peer) = &link.peer { targets.push((Rc::clone(peer), link.token)); }
        crate::servers::runtime::visit_parked_stores(app, |_, _, parked| {
            if let Some(peer) = &parked.peer { targets.push((Rc::clone(peer), parked.token)); }
        });
        let mut wakes = Collected::None;
        for (peer, token) in targets {
            apply_peer_mode(&peer, token, next, role, None, &mut wakes);
        }
        wakes.wake_all();
    }

    pub fn make_waker(wakers: WakeSet, policy: WakePolicy) -> rune::Waker {
        Arc::new(move || {
            let mut out = Collected::None;
            collect_locked(&mut wakers.lock().unwrap_or_else(PoisonError::into_inner), policy, &mut out);
            out.wake_all();
        })
    }

    pub fn push_member_entry(peer: &ServerPeer, token: u64, wake: Option<&rune::Waker>, app: Option<&App>) -> MemberWake {
        let (mode, role) = app.map_or((WindowMode::Visible, Role::Main), |s| (window_mode(s), window_role(s)));
        let prev_wake = peer.members.try_borrow().map_or(true, |ms| any_wants_coalescable(&ms));
        if let Some(w) = wake {
            peer.wakers.lock().unwrap_or_else(PoisonError::into_inner).push(WakerEntry {
                token, wake: w.clone(), state: mode.into_state(Deferred::Quiet), role,
            });
        }
        let (next_wake, mut out) = (prev_wake || !matches!(mode, WindowMode::Sleeping { .. }), Collected::None); sync_coalescable_wake(peer, next_wake, next_wake && !prev_wake, &mut out); out.wake_all();
        MemberWake::new(mode, role)
    }

    pub fn set_waker(peer: &ServerPeer, token: u64, wake: rune::Waker, app: &App) {
        let (mode, role) = (window_mode(app), window_role(app));
        let shared_pending = has_shared_pending(peer);
        let (mut was_none, mut prev_visible, mut local_pending) = (false, true, false);
        let (prev_wake, next_wake) = {
            let mut members = peer.members.borrow_mut(); let prev = any_wants_coalescable(&members);
            if let Some(m) = members.iter_mut().find(|m| m.token == token) {
                was_none = m.wake.is_none();
                prev_visible = m.wake_state.mode.is_visible();
                m.wake = Some(wake.clone());
                m.wake_state.mode = mode;
                m.wake_state.role = role;
                local_pending = member_has_local_pending(m);
                if mode.is_visible() && local_pending && (was_none || !prev_visible) {
                    m.wake_state.suppressed = Deferred::Quiet;
                }
            }
            (prev, any_wants_coalescable(&members))
        };
        let mut out = Collected::None;
        let mut clear_suppressed = false;
        {
            let mut entries = peer.wakers.lock().unwrap_or_else(PoisonError::into_inner);
            let prev_deferred = entries.iter().position(|e| e.token == token)
                .map_or(Deferred::Quiet, |idx| entries.remove(idx).state.deferred());
            let initial = if mode.is_visible() {
                if prev_deferred == Deferred::Pending
                    || (local_pending && (was_none || !prev_visible))
                    || (was_none && shared_pending)
                {
                    out.push(wake.clone());
                }
                Deferred::Quiet
            } else if was_none && local_pending && matches!(mode, WindowMode::Obstructed { .. }) {
                out.push(wake.clone());
                clear_suppressed = true;
                Deferred::Quiet
            } else if prev_deferred == Deferred::Pending || (was_none && local_pending) {
                Deferred::Pending
            } else {
                Deferred::Quiet
            };
            entries.push(WakerEntry { token, wake, state: mode.into_state(initial), role });
            if was_none
                && matches!(mode, WindowMode::Obstructed { .. })
                && shared_pending
                && !any_visible(&entries)
                && leader_index(&entries) == Some(entries.len() - 1)
                && let Some(last) = entries.last_mut()
            {
                last.state = WakeState::Obstructed(Deferred::Quiet);
                out.push(last.wake.clone());
                clear_suppressed = true;
            }
        }
        if clear_suppressed { clear_member_suppressed(peer, token); }
        sync_coalescable_wake(peer, next_wake, (next_wake && !prev_wake) || was_none, &mut out); out.wake_all();
    }

    pub fn remove_member(peer: &ServerPeer, token: u64) -> Collected {
        let shared_pending = has_shared_pending(peer);
        let (member_suppressed, next_wake, borrow_failed) = match peer.members.try_borrow() {
            Ok(ms) => (ms.iter().any(|m| m.token != token && m.wake_state.suppressed == Deferred::Pending), ms.iter().any(|m| m.token != token && member_wants_coalescable(m)), false),
            Err(_) => (true, true, true),
        };
        let mut out = Collected::None;
        let woken_leader = {
            let mut entries = peer.wakers.lock().unwrap_or_else(PoisonError::into_inner);
            let mut removed_awake = false;
            entries.retain(|e| {
                if e.token == token {
                    removed_awake = !matches!(e.state, WakeState::Sleeping(_));
                    false
                } else {
                    true
                }
            });
            if removed_awake
                && !entries.is_empty()
                && !any_visible(&entries)
                && (shared_pending || member_suppressed || any_deferred(&entries))
            {
                collect_locked(&mut entries, WakePolicy::VisibleOrLeader, &mut out)
            } else {
                None
            }
        };
        if let Some(woken) = woken_leader { clear_member_suppressed(peer, woken); }
        sync_coalescable_wake(peer, next_wake, borrow_failed, &mut out); out
    }

    pub fn sync_checked_out(s: &mut App, peer: &ServerPeer, token: u64) {
        let (mode, role, speech) = (window_mode(s), window_role(s), speech_listening(s));
        let wants = stream_wants_checked_out(s, speech);
        let mut wakes = Collected::None;
        update_member(peer, token, mode, role, wants, &mut wakes);
        sync_parked_into(s, mode, role, speech, &mut wakes);
        wakes.wake_all();
    }

    pub fn sync_parked(s: &mut App) {
        let mut wakes = Collected::None;
        sync_parked_into(s, window_mode(s), window_role(s), speech_listening(s), &mut wakes);
        wakes.wake_all();
    }

    pub fn stale_others(peer: &ServerPeer, token: u64, wake_obstructed: bool) {
        let mut wakes = Collected::None;
        for m in peer.members.borrow_mut().iter_mut() {
            if m.token == token { continue; }
            m.view = View::Stale;
            let should_wake = match m.wake_state.mode {
                WindowMode::Visible => true,
                WindowMode::Obstructed { .. } => wake_obstructed,
                WindowMode::Sleeping { .. } => false,
            };
            if should_wake {
                m.wake_state.suppressed = Deferred::Quiet;
                if let Some(w) = &m.wake { wakes.push(w.clone()); }
            } else {
                m.wake_state.suppressed = Deferred::Pending;
            }
        }
        wakes.wake_all();
    }

    pub fn fan_out_heard(peer: &ServerPeer, token: u64, applied: &[Rc<Heard>]) {
        let mut wakes = Collected::None;
        {
            let mut members = peer.members.borrow_mut();
            let motion_wanted = members.len() > 1 && crate::motion_log::wanted();
            for m in members.iter_mut() {
                if m.token == token || m.wake_state.mode.is_visible() {
                    m.heard.extend(applied.iter().cloned());
                    if m.token != token {
                        m.unpolled_batches = m.unpolled_batches.saturating_add(1);
                        m.wake_state.suppressed = Deferred::Quiet;
                        if let Some(w) = &m.wake { wakes.push(w.clone()); }
                    }
                    continue;
                }
                let wants = if motion_wanted { STREAM_ALL } else { m.wake_state.stream_wants };
                let (mut pushed, mut skipped) = (false, false);
                if wants == STREAM_ALL {
                    m.heard.extend(applied.iter().cloned());
                    pushed = true;
                } else {
                    for h in applied {
                        let bit = stream_tick_bit(h);
                        if bit == 0 || (wants & bit) != 0 {
                            m.heard.push_back(Rc::clone(h));
                            pushed = true;
                        } else {
                            skipped = true;
                        }
                    }
                }
                if skipped { m.view = View::Stale; }
                if pushed {
                    m.unpolled_batches = m.unpolled_batches.saturating_add(1);
                    if matches!(m.wake_state.mode, WindowMode::Obstructed { .. }) {
                        m.wake_state.suppressed = Deferred::Quiet;
                        if let Some(w) = &m.wake { wakes.push(w.clone()); }
                    } else {
                        m.wake_state.suppressed = Deferred::Pending;
                    }
                } else if skipped {
                    m.wake_state.suppressed = Deferred::Pending;
                }
            }
        }
        wakes.wake_all();
    }

    pub fn take_resync_wake(m: &mut Member) -> Option<rune::Waker> {
        if m.wake_state.mode.is_visible() {
            m.wake_state.suppressed = Deferred::Quiet;
            m.wake.clone()
        } else {
            m.wake_state.suppressed = Deferred::Pending;
            None
        }
    }

    pub fn set_obstruction(s: &mut App, flag: u8, active: bool) {
        apply_window_mode(s, window_mode(s).with_obstruction(flag, active));
    }

    pub fn set_sleeping(s: &mut App, sleeping: bool) {
        apply_window_mode(s, window_mode(s).with_sleeping(sleeping));
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use std::rc::Rc;
    use std::sync::{Arc, Mutex, PoisonError};

    use super::super::{Member, ServerPeer, View};
    use super::{Collected, WakePolicy};
    use crate::App;
    use crate::events::Heard;

    pub type WakeSet = Arc<Mutex<Vec<(u64, rune::Waker)>>>;

    #[inline]
    pub fn make_waker(wakers: WakeSet, _policy: WakePolicy) -> rune::Waker {
        Arc::new(move || {
            let mut out = Collected::None;
            for (_, w) in wakers.lock().unwrap_or_else(PoisonError::into_inner).iter() {
                out.push(w.clone());
            }
            out.wake_all();
        })
    }

    #[inline]
    pub fn push_member_entry(peer: &ServerPeer, token: u64, wake: Option<&rune::Waker>, _app: Option<&App>) {
        if let Some(w) = wake {
            peer.wakers.lock().unwrap_or_else(PoisonError::into_inner).push((token, w.clone()));
        }
    }

    #[inline]
    pub fn set_waker(peer: &ServerPeer, token: u64, wake: rune::Waker, _app: &App) {
        if let Some(m) = peer.members.borrow_mut().iter_mut().find(|m| m.token == token) { m.wake = Some(wake.clone()); }
        let mut wakers = peer.wakers.lock().unwrap_or_else(PoisonError::into_inner);
        wakers.retain(|(t, _)| *t != token);
        wakers.push((token, wake));
    }

    #[inline]
    pub fn remove_member(peer: &ServerPeer, token: u64) -> Collected {
        peer.wakers.lock().unwrap_or_else(PoisonError::into_inner).retain(|(t, _)| *t != token);
        Collected::None
    }

    #[inline]
    pub fn stale_others(peer: &ServerPeer, token: u64, _wake_obstructed: bool) {
        let mut out = Collected::None;
        for m in peer.members.borrow_mut().iter_mut() {
            if m.token != token {
                m.view = View::Stale;
                if let Some(w) = &m.wake { out.push(w.clone()); }
            }
        }
        out.wake_all();
    }

    #[inline]
    pub fn fan_out_heard(peer: &ServerPeer, token: u64, applied: &[Rc<Heard>]) {
        let mut out = Collected::None;
        for m in peer.members.borrow_mut().iter_mut() {
            m.heard.extend(applied.iter().cloned());
            if m.token != token {
                m.unpolled_batches = m.unpolled_batches.saturating_add(1);
                if let Some(w) = &m.wake { out.push(w.clone()); }
            }
        }
        out.wake_all();
    }

    #[inline]
    pub fn take_resync_wake(m: &mut Member) -> Option<rune::Waker> { m.wake.clone() }
    #[inline]
    pub fn set_obstruction(_s: &mut App, _flag: u8, _active: bool) {}
    #[inline]
    pub fn set_sleeping(_s: &mut App, _sleeping: bool) {}
}

pub(super) use imp::{
    WakeSet, fan_out_heard, make_waker, push_member_entry, remove_member, set_waker, stale_others,
    take_resync_wake,
};
#[cfg(not(target_arch = "wasm32"))]
pub(super) use imp::{MemberWake, sync_checked_out, sync_parked};
pub(crate) use imp::{set_obstruction, set_sleeping};
