//! In-process ref-counted multiplexer sharing one CEF sidecar socket across sibling `BrowserHost`s.
//!
//! `opencode-browser-engine` serves one active socket client at a time. Keying one shared
//! [`MuxSession`] per normalized `(socket_path, profile_dir)` lets multiple windows share a single
//! sidecar with linearizable state transitions (`state::step`), atomic registry/socket cleanup
//! under `connect_gate`, and zero-orphan `BrowserHost::Drop` semantics.

mod state;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use rune::time::Instant;

use super::{
    Link, MuxKey, SharedCpuSlots, SidecarId, Surfaces, apply_lost_effect, connect_gate,
    kill_sidecar, proc, shutdown_raw_tx, signal_tx_done, wait_exit_or_kill,
};
use crate::engine_log;
use crate::frame::TabSurface;
use crate::installer::{Ended, Fault};
use crate::machine::{ConnectOrigin, EarlyOpensMap, EngineEffect, EngineEvent, TxDone, TxState};
use crate::protocol::{EngineMsg, HostMsg};

use state::{
    ClientEntry, DetachedClientCleanup, KillSidecarEffect, LostClient, MuxEffects, MuxEvent,
    MuxPhase, MuxState, ShutdownLastEffect, step,
};
pub(super) use state::AttachOutcome;

static REGISTRY: OnceLock<Mutex<HashMap<MuxKey, Arc<MuxSession>>>> = OnceLock::new();
static NEXT_CLIENT_ID: AtomicU64 = AtomicU64::new(1);
#[cfg(target_os = "macos")]
static NEXT_RECEIVER_TAG: AtomicU64 = AtomicU64::new(1);

fn registry() -> &'static Mutex<HashMap<MuxKey, Arc<MuxSession>>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(target_os = "macos")]
pub(super) fn next_receiver_tag() -> u64 {
    NEXT_RECEIVER_TAG.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn has_live_session(key: &MuxKey) -> bool {
    registry().lock().unwrap_or_else(PoisonError::into_inner).get(key).cloned().is_some_and(|s| s.is_live())
}

pub(super) fn register_session(session: &Arc<MuxSession>) {
    registry().lock().unwrap_or_else(PoisonError::into_inner).insert(session.key.clone(), session.clone());
}

/// Evicts `session` from the global registry and unlinks its socket file while holding the
/// per-key `connect_gate` proof token, ensuring a dead session can never unlink a replacement
/// session's live socket.
fn evict_and_unlink_locked(session: &Arc<MuxSession>, unlink: bool, _gate: &MutexGuard<'_, ()>) {
    let mut reg = registry().lock().unwrap_or_else(PoisonError::into_inner);
    if reg.get(&session.key).is_some_and(|cur| Arc::ptr_eq(cur, session)) {
        reg.remove(&session.key);
    }
    let sock_in_use = reg
        .get(&session.key)
        .is_some_and(|cur| !Arc::ptr_eq(cur, session) && cur.active_sock == session.active_sock);
    drop(reg);
    if unlink && !sock_in_use {
        std::fs::remove_file(&session.active_sock).ok();
    }
}

fn evict_and_unlink(session: &Arc<MuxSession>, unlink: bool) {
    let gate = connect_gate(&session.key);
    let guard = gate.lock().unwrap_or_else(PoisonError::into_inner);
    evict_and_unlink_locked(session, unlink, &guard);
}

/// Attaches `link` to an existing live [`MuxSession`] while the caller holds `connect_gate`.
/// For `fresh == true` (`Start::FreshForPage`), refuses incompatible accelerated or reused
/// sessions and tears them down cleanly (notifying siblings) so a fresh sidecar can spawn.
pub(crate) fn try_attach_existing(link: &Link, fresh: bool, gate: &MutexGuard<'_, ()>) -> bool {
    let Some(session) = registry().lock().unwrap_or_else(PoisonError::into_inner).get(&link.mux_key).cloned() else {
        return false;
    };
    if fresh && !session.compatible_for_fresh(link.software_frames) {
        session.force_restart_locked(gate);
        return false;
    }
    match session.attach_client(link, ConnectOrigin::Reused) {
        AttachOutcome::Attached | AttachOutcome::Stale => true,
        AttachOutcome::Closed => {
            evict_and_unlink_locked(&session, false, gate);
            false
        }
    }
}

/// Live attachment of one [`crate::BrowserHost`] to a shared [`MuxSession`].
#[derive(Clone)]
pub(crate) struct MuxBinding {
    session: Arc<MuxSession>,
    client_id: u64,
}

impl MuxBinding {
    pub(crate) fn detach_shutdown(self) {
        self.session.detach_client(self.client_id, true);
    }

    pub(crate) fn detach_unprepare(self) {
        self.session.detach_client(self.client_id, false);
    }

    pub(crate) fn end_hung(self) {
        self.session.end_hung(self.client_id);
    }
}

/// Explicit slot state stored on `BrowserHost::mux_binding` so `Drop` atomically closes the slot
/// and rejects any concurrent connect worker attempting to publish an orphan attachment.
#[derive(Default)]
pub(crate) enum MuxBindingSlot {
    #[default]
    Empty,
    Bound(MuxBinding),
    Closed,
}

impl MuxBindingSlot {
    pub(crate) fn take_bound(&mut self) -> Option<MuxBinding> {
        match std::mem::replace(self, Self::Empty) {
            Self::Bound(b) => Some(b),
            Self::Closed => {
                *self = Self::Closed;
                None
            }
            Self::Empty => None,
        }
    }

    pub(crate) fn close_and_take(&mut self) -> Option<MuxBinding> {
        match std::mem::replace(self, Self::Closed) {
            Self::Bound(b) => Some(b),
            Self::Empty | Self::Closed => None,
        }
    }

    fn is_closed(&self) -> bool {
        matches!(self, Self::Closed)
    }

    fn install_if_open(&mut self, binding: MuxBinding) -> Result<Option<MuxBinding>, MuxBinding> {
        match self {
            Self::Closed => Err(binding),
            Self::Empty => {
                *self = Self::Bound(binding);
                Ok(None)
            }
            Self::Bound(_) => match std::mem::replace(self, Self::Bound(binding)) {
                Self::Bound(old) => Ok(Some(old)),
                _ => Ok(None),
            },
        }
    }
}

/// Shared ref-counted transport state for one live CEF sidecar socket connection.
pub(crate) struct MuxSession {
    key: MuxKey,
    active_sock: PathBuf,
    origin: ConnectOrigin,
    software_frames: bool,
    profile: Option<PathBuf>,
    stderr: Option<engine_log::StderrTail>,
    real_tx_done: TxDone,
    shared_surfaces: Surfaces,
    #[cfg(target_os = "linux")]
    dmabuf_pools: Arc<Mutex<Option<Arc<crate::dmabuf::SharedPools>>>>,
    cpu_slots: Arc<Mutex<Option<Arc<SharedCpuSlots>>>>,
    state: Mutex<MuxState>,
}

impl MuxSession {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        link: &Link,
        origin: ConnectOrigin,
        raw_tx: Sender<HostMsg>,
        real_tx_done: TxDone,
        sidecar: Option<SidecarId>,
        shared_surfaces: Surfaces,
        cpu_slots: Arc<SharedCpuSlots>,
        #[cfg(target_os = "linux")] dmabuf_pools: Arc<crate::dmabuf::SharedPools>,
    ) -> Arc<Self> {
        Arc::new(Self {
            key: link.mux_key.clone(),
            active_sock: link.sock.clone(),
            origin,
            software_frames: link.software_frames,
            profile: link.profile.clone(),
            stderr: link.stderr.clone(),
            real_tx_done,
            shared_surfaces,
            #[cfg(target_os = "linux")]
            dmabuf_pools: Arc::new(Mutex::new(Some(dmabuf_pools))),
            cpu_slots: Arc::new(Mutex::new(Some(cpu_slots))),
            state: Mutex::new(MuxState::new(raw_tx, sidecar)),
        })
    }

    fn lock(&self) -> MutexGuard<'_, MuxState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn is_live(&self) -> bool {
        matches!(self.lock().phase, MuxPhase::Live { .. })
    }

    fn compatible_for_fresh(&self, want_software: bool) -> bool {
        let st = self.lock();
        let MuxPhase::Live { handshake, .. } = &st.phase else {
            return false;
        };
        if self.origin == ConnectOrigin::Reused {
            return false;
        }
        let session_sw = handshake.software_frames.unwrap_or(self.software_frames);
        !want_software || session_sw
    }

    /// Runs one state transition and flushes ordered `wire_out` + `replay_inbox` before releasing
    /// `self.state`, then returns remaining side effects for lock-free execution.
    fn transition(&self, event: MuxEvent) -> MuxEffects {
        let mut st = self.lock();
        let mut fx = step(&mut st, event);
        if !fx.wire_out.is_empty()
            && let MuxPhase::Live { raw_tx, .. } = &st.phase
        {
            for msg in fx.wire_out.drain(..) {
                raw_tx.send(msg).ok();
            }
        }
        if let Some((target, replay)) = fx.replay_inbox.take() {
            for msg in replay {
                target.inbox_tx.send((target.generation, msg)).ok();
            }
        }
        fx
    }

    fn apply_effects(self: &Arc<Self>, fx: MuxEffects, held_gate: Option<&MutexGuard<'_, ()>>) -> bool {
        if let Some((os_sandbox, cpu_shm_version)) = fx.log_ready {
            engine_log::log(
                self.profile.as_deref(),
                &format!("mux ready os_sandbox={os_sandbox} cpu_shm_v={cpu_shm_version}"),
            );
        }
        if let Some(min_next) = fx.bump_tab_id {
            crate::client::bump_global_tab_id(min_next);
        }
        if let Some((src, ids)) = fx.mirror_tabs {
            mirror_surfaces(&src, &self.shared_surfaces, ids);
        }
        for (surfaces, cpu_pixels_mode, ids) in fx.ensure_tab_list_surfaces {
            let created: Vec<(u64, TabSurface)> = {
                let mut map = surfaces.lock().unwrap_or_else(PoisonError::into_inner);
                ids.into_iter()
                    .map(|id| {
                        let s = map
                            .entry(id)
                            .or_insert_with(|| TabSurface::with_cpu_pixels_mode(cpu_pixels_mode.clone()))
                            .clone();
                        (id, s)
                    })
                    .collect()
            };
            let mut shared = self.shared_surfaces.lock().unwrap_or_else(PoisonError::into_inner);
            for (id, surface) in created {
                shared.insert(id, surface);
            }
        }
        if fx.clear_all_shared_surfaces {
            self.shared_surfaces.lock().unwrap_or_else(PoisonError::into_inner).clear();
        } else if !fx.remove_shared_surfaces.is_empty() {
            let mut shared = self.shared_surfaces.lock().unwrap_or_else(PoisonError::into_inner);
            for id in fx.remove_shared_surfaces {
                shared.remove(&id);
            }
        }
        if !fx.release_tabs.is_empty() {
            if let Some(slots) = self.cpu_slots.lock().unwrap_or_else(PoisonError::into_inner).clone() {
                for &id in &fx.release_tabs {
                    slots.release_tab(id);
                }
            }
            #[cfg(target_os = "linux")]
            if let Some(pools) = self.dmabuf_pools.lock().unwrap_or_else(PoisonError::into_inner).clone() {
                for &id in &fx.release_tabs {
                    pools.request(id, crate::dmabuf::PoolOp::Close);
                }
            }
        }
        for (gen_id, budget, enabled) in fx.credit_enabled {
            budget.set_credit_enabled(gen_id, enabled);
        }
        if let Some((gen_id, budget, req_id, tab_id)) = fx.credit_fetch {
            budget.on_fetch(gen_id, req_id, tab_id);
        }
        if let Some((gen_id, budget, req_id, bytes, cancel)) = fx.credit_grant {
            budget.on_credit(gen_id, req_id, bytes, cancel);
        }
        if let Some((budget, tab_id)) = fx.credit_cancel_tab {
            budget.cancel_tab(tab_id);
        }
        for (target, msg) in fx.deliveries {
            target.deliver(msg);
        }
        for wake in fx.wakes {
            wake();
        }
        self.cleanup_detached(fx.detached_clients);
        if let Some(unlink) = fx.evict_and_unlink {
            if let Some(gate) = held_gate {
                evict_and_unlink_locked(self, unlink, gate);
            } else {
                evict_and_unlink(self, unlink);
            }
        }
        if let Some(ShutdownLastEffect { raw_tx, sidecar, wait_shutdown, tx_done }) = fx.shutdown_last {
            if wait_shutdown {
                shutdown_raw_tx(Some(raw_tx), Some(self.real_tx_done.clone()), sidecar);
            } else {
                raw_tx.send(HostMsg::Shutdown).ok();
                drop(raw_tx);
                if let Some(sidecar) = sidecar {
                    wait_exit_or_kill(sidecar, Duration::from_millis(200));
                }
            }
            signal_tx_done(&tx_done, TxState::ShutdownSent);
        }
        if let Some(KillSidecarEffect { raw_tx, sidecar, graceful }) = fx.kill_sidecar {
            if graceful {
                shutdown_raw_tx(Some(raw_tx), Some(self.real_tx_done.clone()), sidecar);
            } else if let Some(sidecar) = sidecar {
                drop(raw_tx);
                kill_sidecar(sidecar);
            } else {
                raw_tx.send(HostMsg::Shutdown).ok();
            }
        }
        if let Some((clients, ended)) = fx.fanout_lost {
            return self.fanout_lost(&clients, ended, held_gate);
        }
        false
    }

    fn cleanup_detached(&self, detached: Vec<DetachedClientCleanup>) {
        if detached.is_empty() {
            return;
        }
        let shared_slots = self.cpu_slots.lock().unwrap_or_else(PoisonError::into_inner).clone();
        #[cfg(target_os = "linux")]
        let shared_pools = self.dmabuf_pools.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for c in detached {
            #[cfg(target_os = "linux")]
            clear_slot_if_same(&c.dmabuf_pools, shared_pools.as_ref());
            clear_slot_if_same(&c.cpu_slots, shared_slots.as_ref());
            c.preview_chunk_budget.reset_generation(c.generation);
            if let Some(done) = &c.tx_done {
                signal_tx_done(done, if c.shutdown_sent { TxState::ShutdownSent } else { TxState::Ended });
            }
        }
    }

    pub(super) fn attach_client(self: &Arc<Self>, link: &Link, origin: ConnectOrigin) -> AttachOutcome {
        if link.mux_binding.lock().unwrap_or_else(PoisonError::into_inner).is_closed() {
            return AttachOutcome::Stale;
        }
        let client_id = NEXT_CLIENT_ID.fetch_add(1, Ordering::Relaxed);
        let (client_tx, client_rx) = mpsc::channel::<HostMsg>();
        let client_tx_done: TxDone = Arc::new((Mutex::new(TxState::Running), Condvar::new()));
        let early: EarlyOpensMap = link
            .opens
            .iter()
            .filter_map(|(id, open)| {
                let HostMsg::OpenTab { url, width_pt, height_pt, scale, .. } = open else { return None };
                Some((*id, (url.clone(), (*width_pt, *height_pt, *scale))))
            })
            .collect();
        let attached = link.shared.lock().unwrap_or_else(PoisonError::into_inner).step(EngineEvent::Attach {
            generation: link.generation,
            origin,
            sock: self.active_sock.clone(),
            outbox: client_tx,
            tx_done: client_tx_done.clone(),
            sidecar: None,
            early,
        });
        if matches!(attached, EngineEffect::Rejected) {
            return AttachOutcome::Stale;
        }

        // Mirror pre-allocated surfaces before enqueueing `OpenTab`s so macOS Mach frames always resolve.
        mirror_surfaces(&link.surfaces, &self.shared_surfaces, link.opens.iter().map(|(id, _)| *id));

        let entry = Box::new(ClientEntry::from_link(client_id, link, client_tx_done, HashSet::new()));
        let fx = self.transition(MuxEvent::AttachClient { entry, origin, opens: link.opens.clone() });
        if fx.attach_closed {
            return AttachOutcome::Closed;
        }

        #[cfg(target_os = "linux")]
        if let Some(pools) = self.dmabuf_pools.lock().unwrap_or_else(PoisonError::into_inner).clone() {
            replace_slot(&link.dmabuf_pools, Some(pools));
        }
        if let Some(slots) = self.cpu_slots.lock().unwrap_or_else(PoisonError::into_inner).clone() {
            replace_slot(&link.cpu_slots, Some(slots));
        }

        // Publish binding atomically against `BrowserHost::drop` / `shutdown_sidecar`.
        let publish = {
            let mut slot = link.mux_binding.lock().unwrap_or_else(PoisonError::into_inner);
            if !link.current() {
                Err(MuxBinding { session: self.clone(), client_id })
            } else {
                slot.install_if_open(MuxBinding { session: self.clone(), client_id })
            }
        };
        match publish {
            Ok(Some(old)) if !Arc::ptr_eq(&old.session, self) || old.client_id != client_id => {
                old.session.detach_client(old.client_id, false);
            }
            Ok(_) => {}
            Err(_) => {
                self.detach_client(client_id, false);
                return AttachOutcome::Stale;
            }
        }

        self.apply_effects(fx, None);
        let session = self.clone();
        if std::thread::Builder::new()
            .name("rune-browser-mux-tx".into())
            .spawn(move || session.run_client_forwarder(client_id, client_rx))
            .is_err()
        {
            self.detach_client(client_id, false);
            return AttachOutcome::Closed;
        }
        AttachOutcome::Attached
    }

    fn run_client_forwarder(self: Arc<Self>, client_id: u64, client_rx: Receiver<HostMsg>) {
        while let Ok(msg) = client_rx.recv() {
            if matches!(msg, HostMsg::Shutdown) {
                self.detach_client(client_id, true);
                return;
            }
            let fx = self.transition(MuxEvent::ClientMsg { client_id, msg: Box::new(msg), now: Instant::now() });
            self.apply_effects(fx, None);
        }
        self.detach_client(client_id, false);
    }

    pub(super) fn detach_client(self: &Arc<Self>, client_id: u64, wait_shutdown: bool) {
        let fx = self.transition(MuxEvent::DetachClient { client_id, wait_shutdown });
        self.apply_effects(fx, None);
    }

    pub(super) fn end_hung(self: &Arc<Self>, caller_client_id: u64) {
        let fx = self.transition(MuxEvent::EndHung { caller_client_id });
        self.apply_effects(fx, None);
    }

    fn force_restart_locked(self: &Arc<Self>, gate: &MutexGuard<'_, ()>) {
        let fx = self.transition(MuxEvent::ForceRestart);
        self.apply_effects(fx, Some(gate));
    }

    pub(super) fn mark_hung(&self) {
        self.step_all_clients(|generation| EngineEvent::Hung { generation });
    }

    pub(super) fn recover_hung(&self) {
        self.step_all_clients(|generation| EngineEvent::Recovered { generation });
    }

    fn step_all_clients(&self, make_event: impl Fn(u64) -> EngineEvent) {
        let targets: Vec<_> =
            self.lock().clients.iter().map(|c| (c.generation, c.shared.clone(), c.waker.clone())).collect();
        for (generation, shared, waker) in targets {
            let eff = shared.lock().unwrap_or_else(PoisonError::into_inner).step(make_event(generation));
            if matches!(eff, EngineEffect::Wake)
                && let Some(w) = waker
            {
                w();
            }
        }
    }

    pub(super) fn reset_all_preview_budgets(&self) {
        let budgets: Vec<_> =
            self.lock().clients.iter().map(|c| (c.generation, c.preview_chunk_budget.clone())).collect();
        for (generation, budget) in budgets {
            budget.reset_generation(generation);
        }
    }

    pub(super) fn surfaces_for_tab(&self, tab_id: u64) -> Surfaces {
        let st = self.lock();
        if let Some(slot) = st.routes.tab_owners.get(&tab_id)
            && let Some(c) = st.client(slot.client_id)
        {
            return c.surfaces.clone();
        }
        self.shared_surfaces.clone()
    }

    #[cfg(target_os = "linux")]
    pub(super) fn surface_for_tab(&self, tab_id: u64) -> Option<TabSurface> {
        self.surfaces_for_tab(tab_id).lock().unwrap_or_else(PoisonError::into_inner).get(&tab_id).cloned()
    }

    pub(super) fn on_preview_credit(self: &Arc<Self>, req_id: u64, bytes: usize, cancel: bool) {
        let fx = self.transition(MuxEvent::PreviewCredit { req_id, bytes, cancel });
        self.apply_effects(fx, None);
    }

    pub(super) fn dispatch_engine_msg(self: &Arc<Self>, msg: EngineMsg) {
        let fx = self.transition(MuxEvent::EngineMsg { msg: Box::new(msg), now: Instant::now() });
        self.apply_effects(fx, None);
    }

    pub(super) fn on_rx_exit(self: &Arc<Self>) {
        let fx = self.transition(MuxEvent::RxExit);
        self.apply_effects(fx, None);
        #[cfg(target_os = "linux")]
        replace_slot(&self.dmabuf_pools, None);
        replace_slot(&self.cpu_slots, None);
    }

    pub(super) fn on_process_exited(self: &Arc<Self>, ended: Option<Ended>) -> bool {
        let fx = self.transition(MuxEvent::ProcessExited { ended });
        self.apply_effects(fx, None)
    }

    fn fanout_lost(self: &Arc<Self>, clients: &[LostClient], ended: Option<Ended>, held_gate: Option<&MutexGuard<'_, ()>>) -> bool {
        let (mut any_applied, mut remove_sock, mut logged_ended) = (false, false, false);
        let fault = if matches!(ended, Some(Ended::Code(c)) if proc::out_of_memory(c)) {
            Fault::OutOfMemory
        } else {
            Fault::Stopped { ended, stderr: self.stderr.as_ref().and_then(engine_log::StderrTail::brief) }
        };
        let suffix = self
            .stderr
            .as_ref()
            .and_then(engine_log::StderrTail::snapshot)
            .filter(|t| !t.is_empty())
            .map(|t| format!(" stderr={t}"))
            .unwrap_or_default();
        let label = ended.map_or_else(|| "none".to_owned(), |e| e.to_string());
        for c in clients {
            let (applied, unlink) = apply_lost_effect(
                &c.shared,
                c.generation,
                c.profile.as_deref(),
                c.waker.as_ref(),
                &fault,
                ended,
                &label,
                &suffix,
                &mut logged_ended,
            );
            any_applied |= applied;
            remove_sock |= unlink;
        }
        if remove_sock {
            if let Some(gate) = held_gate {
                evict_and_unlink_locked(self, true, gate);
            } else {
                evict_and_unlink(self, true);
            }
        }
        any_applied
    }
}

fn mirror_surfaces(src: &Surfaces, dst: &Surfaces, ids: impl IntoIterator<Item = u64>) {
    let items: Vec<(u64, TabSurface)> = {
        let map = src.lock().unwrap_or_else(PoisonError::into_inner);
        ids.into_iter().filter_map(|id| map.get(&id).cloned().map(|s| (id, s))).collect()
    };
    if !items.is_empty() {
        let mut shared = dst.lock().unwrap_or_else(PoisonError::into_inner);
        for (id, surface) in items {
            shared.insert(id, surface);
        }
    }
}

fn replace_slot<T>(slot: &Mutex<Option<T>>, val: Option<T>) {
    let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    let prev = std::mem::replace(&mut *guard, val);
    drop(guard);
    drop(prev);
}

fn clear_slot_if_same<T>(slot: &Arc<Mutex<Option<Arc<T>>>>, target: Option<&Arc<T>>) {
    let Some(target) = target else { return };
    let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    let retired = if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, target)) { guard.take() } else { None };
    drop(guard);
    drop(retired);
}