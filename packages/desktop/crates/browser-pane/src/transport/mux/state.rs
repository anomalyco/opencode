//! Pure explicit state machine for [`super::MuxSession`]: `step(&mut MuxState, MuxEvent) -> MuxEffects`.
//!
//! No I/O, no external locks, no waker calls, and no socket unlinks occur inside `step`. All side
//! effects are returned in [`MuxEffects`] so [`super::MuxSession`] enqueues ordered wire/replay
//! messages before dropping its state mutex and runs deliveries, surface locks, and teardown after.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::Waker;
use rune::time::Instant;

use super::super::{Link, Route, SharedCpuSlots, SidecarId, Surfaces, classify_engine_msg, host_request_id};
use crate::installer::Ended;
use crate::machine::{SharedEngine, TxDone};
use crate::protocol::{EngineMsg, ExtensionActionSnapshot, HostMsg, TabSnapshot};

/// Maximum age of an extension toolbar click considered the cause of `ExtensionPopupRequested`.
const EXT_CLICK_WINDOW: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::transport) enum AttachOutcome {
    Attached,
    Stale,
    Closed,
}

#[derive(Clone)]
pub(super) struct LostClient {
    pub(super) generation: u64,
    pub(super) shared: Arc<Mutex<SharedEngine>>,
    pub(super) preview_chunk_budget: Arc<crate::preview::PreviewChunkBudget>,
    pub(super) waker: Option<Waker>,
    pub(super) profile: Option<PathBuf>,
}

#[derive(Clone)]
pub(super) struct ClientTarget {
    pub(super) generation: u64,
    pub(super) inbox_tx: Sender<(u64, EngineMsg)>,
    pub(super) waker: Option<Waker>,
}

impl ClientTarget {
    pub(super) fn deliver(&self, msg: EngineMsg) {
        if self.inbox_tx.send((self.generation, msg)).is_ok()
            && let Some(w) = &self.waker
        {
            w();
        }
    }
}

pub(super) struct ClientEntry {
    pub(super) id: u64,
    pub(super) generation: u64,
    pub(super) shared: Arc<Mutex<SharedEngine>>,
    pub(super) inbox_tx: Sender<(u64, EngineMsg)>,
    pub(super) surfaces: Surfaces,
    pub(super) waker: Option<Waker>,
    pub(super) profile: Option<PathBuf>,
    pub(super) preview_chunk_budget: Arc<crate::preview::PreviewChunkBudget>,
    pub(super) cpu_pixels_mode: Arc<AtomicBool>,
    #[cfg(target_os = "linux")]
    pub(super) dmabuf_pools: Arc<Mutex<Option<Arc<crate::dmabuf::SharedPools>>>>,
    pub(super) cpu_slots: Arc<Mutex<Option<Arc<SharedCpuSlots>>>>,
    pub(super) tx_done: TxDone,
    pub(super) owned_tabs: HashSet<u64>,
    pub(super) visible_tabs: Vec<u64>,
}

impl ClientEntry {
    pub(super) fn from_link(id: u64, link: &Link, tx_done: TxDone, owned_tabs: HashSet<u64>) -> Self {
        Self {
            id,
            generation: link.generation,
            shared: link.shared.clone(),
            inbox_tx: link.inbox_tx.clone(),
            surfaces: link.surfaces.clone(),
            waker: link.waker.clone(),
            profile: link.profile.clone(),
            preview_chunk_budget: link.preview_chunk_budget.clone(),
            cpu_pixels_mode: link.cpu_pixels_mode.clone(),
            #[cfg(target_os = "linux")]
            dmabuf_pools: link.dmabuf_pools.clone(),
            cpu_slots: link.cpu_slots.clone(),
            tx_done,
            owned_tabs,
            visible_tabs: Vec::new(),
        }
    }

    pub(super) fn target(&self) -> ClientTarget {
        ClientTarget { generation: self.generation, inbox_tx: self.inbox_tx.clone(), waker: self.waker.clone() }
    }

    pub(super) fn to_lost(&self) -> LostClient {
        LostClient {
            generation: self.generation,
            shared: self.shared.clone(),
            preview_chunk_budget: self.preview_chunk_budget.clone(),
            waker: self.waker.clone(),
            profile: self.profile.clone(),
        }
    }
}

pub(super) struct DetachedClientCleanup {
    pub(super) generation: u64,
    pub(super) preview_chunk_budget: Arc<crate::preview::PreviewChunkBudget>,
    #[cfg(target_os = "linux")]
    pub(super) dmabuf_pools: Arc<Mutex<Option<Arc<crate::dmabuf::SharedPools>>>>,
    pub(super) cpu_slots: Arc<Mutex<Option<Arc<SharedCpuSlots>>>>,
    pub(super) tx_done: Option<TxDone>,
    pub(super) shutdown_sent: bool,
}

impl DetachedClientCleanup {
    fn from_entry(c: ClientEntry, signal: Option<bool>) -> Self {
        Self {
            generation: c.generation,
            preview_chunk_budget: c.preview_chunk_budget,
            #[cfg(target_os = "linux")]
            dmabuf_pools: c.dmabuf_pools,
            cpu_slots: c.cpu_slots,
            tx_done: signal.map(|_| c.tx_done),
            shutdown_sent: signal.unwrap_or(false),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DetachMode { Shutdown, Unprepare, PreserveForRelaunch }

pub(super) enum LastClientTeardown {
    Shutdown { raw_tx: Sender<HostMsg>, sidecar: Option<SidecarId>, wait_shutdown: bool, tx_done: TxDone },
    Preserve { raw_tx: Sender<HostMsg>, close_tabs: Vec<u64>, had_preserve_closes: bool, tx_done: TxDone },
}

pub(super) struct KillSidecarEffect {
    pub(super) raw_tx: Sender<HostMsg>,
    pub(super) sidecar: Option<SidecarId>,
    pub(super) graceful: bool,
}

/// Per-tab ownership state distinguishing context reopens (`CloseTab` -> `OpenTab`) from
/// hibernation wakes (`HibernateTab` -> `OpenTab`), which never emit a `TabClosed` ack.
#[derive(Clone, Copy)]
pub(super) struct TabSlot {
    pub(super) client_id: u64,
    pending_reopen_closes: u32,
    closing: bool,
}

#[derive(Default)]
pub(super) struct RoutingTables {
    pub(super) tab_owners: HashMap<u64, TabSlot>,
    /// Tab IDs from a detached host whose `CloseTab` is still in flight; suppresses trailing
    /// snapshots/frames until the engine emits `TabClosed` so siblings never inherit them.
    pub(super) retired_tabs: HashSet<u64>,
    pub(super) req_owners: HashMap<u64, u64>,
    pub(super) preview_req_owners: HashMap<u64, u64>,
    /// Latest toolbar click per extension ID (overwritten on each click; no stale FIFO queue).
    pub(super) last_ext_click: HashMap<String, (u64, Instant)>,
    pub(super) ext_popup_owner: HashMap<String, u64>,
}

impl RoutingTables {
    pub(super) fn record_open(&mut self, tab_id: u64, client_id: u64) {
        self.retired_tabs.remove(&tab_id);
        self.tab_owners
            .entry(tab_id)
            .and_modify(|slot| {
                slot.client_id = client_id;
                if slot.closing {
                    slot.pending_reopen_closes = slot.pending_reopen_closes.saturating_add(1);
                    slot.closing = false;
                }
            })
            .or_insert(TabSlot { client_id, pending_reopen_closes: 0, closing: false });
    }

    fn record_close(&mut self, tab_id: u64, client_id: u64) {
        if let Some(slot) = self.tab_owners.get_mut(&tab_id)
            && slot.client_id == client_id
        {
            slot.closing = true;
        }
    }

    fn remove_client(&mut self, client_id: u64, owned_tabs: &[u64], retire_tabs: bool) {
        for &tab_id in owned_tabs {
            if self.tab_owners.get(&tab_id).is_some_and(|s| s.client_id == client_id) {
                self.tab_owners.remove(&tab_id);
                if retire_tabs {
                    self.retired_tabs.insert(tab_id);
                }
            }
        }
        self.req_owners.retain(|_, owner| *owner != client_id);
        self.preview_req_owners.retain(|_, owner| *owner != client_id);
        self.ext_popup_owner.retain(|_, owner| *owner != client_id);
        self.last_ext_click.retain(|_, (owner, _)| *owner != client_id);
    }
}

#[derive(Default)]
pub(super) struct CachedHandshake {
    pub(super) ready: Option<Box<EngineMsg>>,
    pub(super) tab_lifecycle: bool,
    pub(super) preview_credit: bool,
    pub(super) software_frames: Option<bool>,
    pub(super) extensions: Option<Vec<ExtensionActionSnapshot>>,
    pub(super) filters_ready: bool,
}

pub(super) enum MuxPhase {
    Live {
        raw_tx: Sender<HostMsg>,
        sidecar: Option<SidecarId>,
        handshake: Box<CachedHandshake>,
    },
    Lost {
        lost_clients: Vec<LostClient>,
    },
    Closed,
}

pub(super) struct MuxState {
    pub(super) phase: MuxPhase,
    pub(super) clients: Vec<ClientEntry>,
    pub(super) active_client: Option<u64>,
    /// Sticky once any host starts an update relaunch preserve so no sibling detach or hold timer
    /// can subsequently emit `HostMsg::Shutdown`, kill the sidecar, or unlink its socket.
    pub(super) preserved: bool,
    /// True when an earlier sibling already queued `CloseTab` messages during relaunch preserve.
    pub(super) had_preserve_closes: bool,
    pub(super) routes: RoutingTables,
}

impl MuxState {
    pub(super) fn new(raw_tx: Sender<HostMsg>, sidecar: Option<SidecarId>) -> Self {
        Self {
            phase: MuxPhase::Live { raw_tx, sidecar, handshake: Box::default() },
            clients: Vec::new(),
            active_client: None,
            preserved: false,
            had_preserve_closes: false,
            routes: RoutingTables::default(),
        }
    }

    pub(super) fn client(&self, cid: u64) -> Option<&ClientEntry> {
        self.clients.iter().find(|c| c.id == cid)
    }

    pub(super) fn target(&self, cid: u64) -> Option<ClientTarget> {
        self.client(cid).map(ClientEntry::target)
    }

    fn all_targets(&self) -> Vec<ClientTarget> {
        self.clients.iter().map(ClientEntry::target).collect()
    }

    fn active_id(&self) -> Option<u64> {
        self.active_client
            .filter(|id| self.client(*id).is_some())
            .or_else(|| self.clients.last().map(|c| c.id))
    }

    fn visible_union(&self) -> Vec<u64> {
        let mut union = Vec::new();
        for c in &self.clients {
            for &id in &c.visible_tabs {
                if !union.contains(&id) {
                    union.push(id);
                }
            }
        }
        union
    }
}

pub(super) enum MuxEvent<'a> {
    AttachClient { entry: Box<ClientEntry>, opens: Vec<(u64, HostMsg)> },
    ClientBatch { client_id: u64, msgs: &'a mut Vec<HostMsg>, now: Instant },
    MarkPreserved,
    DetachClient { client_id: u64, mode: DetachMode },
    EngineMsg { msg: Box<EngineMsg>, now: Instant },
    PreviewCredit { req_id: u64, bytes: usize, cancel: bool },
    RxExit,
    ProcessExited { ended: Option<Ended> },
    EndHung { caller_client_id: u64 },
    ForceRestart,
}

#[derive(Default)]
pub(super) struct MuxEffects {
    /// Ordered messages enqueued onto `raw_tx` before releasing the `MuxState` mutex.
    pub(super) wire_out: Vec<HostMsg>,
    /// Ordered replay frames enqueued onto a late joiner's `inbox_tx` before releasing `MuxState`.
    pub(super) replay_inbox: Option<(ClientTarget, Vec<EngineMsg>)>,
    /// Live deliveries run strictly after releasing `MuxState`.
    pub(super) deliveries: Vec<(ClientTarget, EngineMsg)>,
    pub(super) wakes: Vec<Waker>,
    pub(super) credit_enabled: Vec<(u64, Arc<crate::preview::PreviewChunkBudget>, bool)>,
    pub(super) credit_fetch: Option<(u64, Arc<crate::preview::PreviewChunkBudget>, u64, u64)>,
    pub(super) credit_grant: Option<(u64, Arc<crate::preview::PreviewChunkBudget>, u64, usize, bool)>,
    pub(super) credit_cancel_tab: Option<(Arc<crate::preview::PreviewChunkBudget>, u64)>,
    pub(super) mirror_tabs: Option<(Surfaces, Vec<u64>)>,
    pub(super) remove_shared_surfaces: Vec<u64>,
    pub(super) clear_all_shared_surfaces: bool,
    pub(super) sync_tab_surfaces: bool,
    pub(super) ensure_tab_list_surfaces: Vec<(Surfaces, Arc<AtomicBool>, Vec<u64>)>,
    pub(super) release_tabs: Vec<u64>,
    pub(super) detached_clients: Vec<DetachedClientCleanup>,
    pub(super) teardown_last: Option<LastClientTeardown>,
    pub(super) kill_sidecar: Option<KillSidecarEffect>,
    pub(super) fanout_lost: Option<(Vec<LostClient>, Option<Ended>)>,
    pub(super) evict_and_unlink: Option<bool>,
    pub(super) attach_closed: bool,
    pub(super) log_ready: Option<(bool, u32)>,
    pub(super) bump_tab_id: Option<u64>,
}

pub(super) fn step(st: &mut MuxState, event: MuxEvent<'_>) -> MuxEffects {
    let mut fx = MuxEffects::default();
    match event {
        MuxEvent::AttachClient { entry, opens } => step_attach(st, *entry, opens, &mut fx),
        MuxEvent::ClientBatch { client_id, msgs, now } => step_client_batch(st, client_id, msgs, now, &mut fx),
        MuxEvent::MarkPreserved => {
            st.preserved = true;
        }
        MuxEvent::DetachClient { client_id, mode } => step_detach(st, client_id, mode, &mut fx),
        MuxEvent::EngineMsg { msg, now } => step_engine_msg(st, *msg, now, &mut fx),
        MuxEvent::PreviewCredit { req_id, bytes, cancel } => {
            let owner = if cancel {
                st.routes.preview_req_owners.remove(&req_id)
            } else {
                st.routes.preview_req_owners.get(&req_id).copied()
            };
            if let Some(c) = owner.and_then(|id| st.client(id)) {
                fx.credit_grant = Some((c.generation, c.preview_chunk_budget.clone(), req_id, bytes, cancel));
            }
        }
        MuxEvent::RxExit => step_rx_exit(st, &mut fx),
        MuxEvent::ProcessExited { ended } => step_process_exited(st, ended, &mut fx),
        MuxEvent::EndHung { caller_client_id } => step_terminate_all(st, Some(caller_client_id), false, &mut fx),
        MuxEvent::ForceRestart => step_terminate_all(st, None, true, &mut fx),
    }
    fx
}

fn step_attach(st: &mut MuxState, mut entry: ClientEntry, opens: Vec<(u64, HostMsg)>, fx: &mut MuxEffects) {
    if st.preserved {
        fx.attach_closed = true;
        return;
    }
    let MuxPhase::Live { handshake, .. } = &st.phase else {
        fx.attach_closed = true;
        return;
    };
    let client_id = entry.id;
    let mut replay_msgs = Vec::new();
    if let Some(ready) = &handshake.ready {
        fx.credit_enabled.push((entry.generation, entry.preview_chunk_budget.clone(), handshake.preview_credit));
        replay_msgs.push((**ready).clone());
        if let Some(extensions) = &handshake.extensions {
            replay_msgs.push(EngineMsg::ExtensionsState { request_id: None, extensions: extensions.clone() });
        }
        if handshake.filters_ready {
            replay_msgs.push(EngineMsg::ExtensionFiltersReady);
        }
    }
    for (id, open) in opens {
        entry.owned_tabs.insert(id);
        st.routes.record_open(id, client_id);
        fx.sync_tab_surfaces = true;
        let is_agent = matches!(open, HostMsg::OpenTab { agent_driven: true, .. });
        fx.wire_out.push(open);
        if is_agent {
            fx.wire_out.push(HostMsg::SetAgentDriven { tab_id: id, agent_driven: true });
        }
    }
    if !replay_msgs.is_empty() {
        fx.replay_inbox = Some((entry.target(), replay_msgs));
    }
    if let Some(w) = &entry.waker {
        fx.wakes.push(w.clone());
    }
    st.active_client = Some(client_id);
    st.clients.push(entry);
}

fn step_client_batch(st: &mut MuxState, client_id: u64, msgs: &mut Vec<HostMsg>, now: Instant, fx: &mut MuxEffects) {
    if !matches!(st.phase, MuxPhase::Live { .. }) {
        msgs.clear();
        return;
    }
    let Some(pos) = st.clients.iter().position(|c| c.id == client_id) else {
        msgs.clear();
        return;
    };
    let mut out = std::mem::take(msgs);
    out.retain_mut(|msg| transform_client_msg(st, pos, client_id, msg, now, fx));
    fx.wire_out = out;
}

fn transform_client_msg(st: &mut MuxState, pos: usize, client_id: u64, msg: &mut HostMsg, now: Instant, fx: &mut MuxEffects) -> bool {
    if matches!(msg, HostMsg::Hello { .. }) {
        return false;
    }
    if let Some(req_id) = host_request_id(msg) {
        st.routes.req_owners.insert(req_id, client_id);
    }
    match msg {
        HostMsg::SetVisibleTabs { tab_ids } => {
            st.clients[pos].visible_tabs = std::mem::take(tab_ids);
            *tab_ids = st.visible_union();
        }
        HostMsg::OpenTab { tab_id, .. } => {
            st.active_client = Some(client_id);
            st.clients[pos].owned_tabs.insert(*tab_id);
            match &mut fx.mirror_tabs {
                Some((_, ids)) => ids.push(*tab_id),
                None => fx.mirror_tabs = Some((st.clients[pos].surfaces.clone(), vec![*tab_id])),
            }
            st.routes.record_open(*tab_id, client_id);
            fx.sync_tab_surfaces = true;
        }
        HostMsg::CloseTab { tab_id } => {
            st.clients[pos].visible_tabs.retain(|&id| id != *tab_id);
            st.routes.record_close(*tab_id, client_id);
        }
        HostMsg::HibernateTab { tab_id } => st.clients[pos].visible_tabs.retain(|&id| id != *tab_id),
        HostMsg::FocusTab { .. } => st.active_client = Some(client_id),
        HostMsg::ClickExtension { ext_id } => {
            st.active_client = Some(client_id);
            st.routes.last_ext_click.insert(ext_id.clone(), (client_id, now));
        }
        HostMsg::PreviewResponseEnd { req_id, .. } => {
            let req_id = *req_id;
            st.routes.preview_req_owners.remove(&req_id);
        }
        _ => {}
    }
    true
}

fn step_detach(st: &mut MuxState, client_id: u64, mode: DetachMode, fx: &mut MuxEffects) {
    let Some(pos) = st.clients.iter().position(|c| c.id == client_id) else {
        return;
    };
    let removed = st.clients.swap_remove(pos);
    let owned_tabs: Vec<u64> = removed.owned_tabs.iter().copied().collect();
    let siblings_remain = !st.clients.is_empty();
    if mode == DetachMode::PreserveForRelaunch {
        st.preserved = true;
    }
    let preserve = st.preserved;
    st.routes.remove_client(client_id, &owned_tabs, siblings_remain);
    fx.sync_tab_surfaces = true;
    if st.active_client == Some(client_id) {
        st.active_client = st.clients.last().map(|c| c.id);
    }
    if !siblings_remain {
        let tx_done = removed.tx_done.clone();
        if let MuxPhase::Live { raw_tx, sidecar, .. } = std::mem::replace(&mut st.phase, MuxPhase::Closed) {
            fx.detached_clients.push(DetachedClientCleanup::from_entry(removed, None));
            fx.evict_and_unlink = Some(!preserve);
            fx.clear_all_shared_surfaces = true;
            fx.teardown_last = Some(if preserve {
                LastClientTeardown::Preserve {
                    raw_tx,
                    close_tabs: owned_tabs,
                    had_preserve_closes: st.had_preserve_closes,
                    tx_done,
                }
            } else {
                LastClientTeardown::Shutdown { raw_tx, sidecar, wait_shutdown: mode == DetachMode::Shutdown, tx_done }
            });
        } else {
            fx.detached_clients.push(DetachedClientCleanup::from_entry(removed, Some(false)));
        }
        return;
    }
    let tab_lifecycle = match &st.phase {
        MuxPhase::Live { handshake, .. } => handshake.tab_lifecycle,
        MuxPhase::Lost { .. } | MuxPhase::Closed => {
            fx.detached_clients.push(DetachedClientCleanup::from_entry(removed, Some(false)));
            return;
        }
    };
    fx.detached_clients.push(DetachedClientCleanup::from_entry(removed, Some(!preserve)));
    fx.remove_shared_surfaces.extend(&owned_tabs);
    fx.release_tabs.extend(&owned_tabs);
    if preserve && !owned_tabs.is_empty() {
        st.had_preserve_closes = true;
    }
    for tab_id in owned_tabs {
        fx.wire_out.push(HostMsg::CloseTab { tab_id });
    }
    if !preserve && tab_lifecycle {
        fx.wire_out.push(HostMsg::SetVisibleTabs { tab_ids: st.visible_union() });
    }
}

fn step_engine_msg(st: &mut MuxState, msg: EngineMsg, now: Instant, fx: &mut MuxEffects) {
    match msg {
        msg @ EngineMsg::Ready { .. } => {
            let EngineMsg::Ready { preview_credit, os_sandbox, cpu_shm_version, tab_lifecycle, software_frames, .. } = &msg
            else {
                return;
            };
            let (preview_credit, os_sandbox, cpu_shm_version, tab_lifecycle, software_frames) =
                (*preview_credit, *os_sandbox, *cpu_shm_version, *tab_lifecycle, *software_frames);
            fx.log_ready = Some((os_sandbox, cpu_shm_version));
            if let MuxPhase::Live { handshake, .. } = &mut st.phase {
                handshake.ready = Some(Box::new(msg.clone()));
                handshake.tab_lifecycle = tab_lifecycle;
                handshake.preview_credit = preview_credit;
                handshake.software_frames = Some(software_frames);
            }
            for c in &st.clients {
                fx.credit_enabled.push((c.generation, c.preview_chunk_budget.clone(), preview_credit));
                fx.deliveries.push((c.target(), msg.clone()));
            }
        }
        EngineMsg::TabList { tabs } => step_tab_list(st, tabs, fx),
        EngineMsg::TabUpdate { tab } => step_tab_update(st, tab, fx),
        EngineMsg::TabClosed { tab_id } => step_tab_closed(st, tab_id, fx),
        EngineMsg::PreviewFetch { req_id, tab_id, kind, path, method, range } => {
            if let Some(cid) = st.routes.tab_owners.get(&tab_id).map(|s| s.client_id)
                && let Some(c) = st.client(cid)
            {
                let (target, budget) = (c.target(), c.preview_chunk_budget.clone());
                st.routes.preview_req_owners.insert(req_id, cid);
                fx.credit_fetch = Some((target.generation, budget, req_id, tab_id));
                fx.deliveries.push((target, EngineMsg::PreviewFetch { req_id, tab_id, kind, path, method, range }));
            }
        }
        EngineMsg::ExtensionsState { request_id, extensions } => {
            if let MuxPhase::Live { handshake, .. } = &mut st.phase {
                handshake.extensions = Some(extensions.clone());
            }
            let owner_id = request_id.and_then(|rid| st.routes.req_owners.remove(&rid));
            let owner = owner_id.and_then(|cid| st.target(cid));
            if let Some(target) = owner {
                let sibling_copy = EngineMsg::ExtensionsState { request_id: None, extensions: extensions.clone() };
                fx.deliveries.push((target, EngineMsg::ExtensionsState { request_id, extensions }));
                for c in st.clients.iter().filter(|c| Some(c.id) != owner_id) {
                    fx.deliveries.push((c.target(), sibling_copy.clone()));
                }
            } else {
                for t in st.all_targets() {
                    fx.deliveries.push((t, EngineMsg::ExtensionsState { request_id, extensions: extensions.clone() }));
                }
            }
        }
        EngineMsg::ExtensionAction { action } => {
            if let MuxPhase::Live { handshake, .. } = &mut st.phase {
                let exts = handshake.extensions.get_or_insert_with(Vec::new);
                if let Some(slot) = exts.iter_mut().find(|a| a.ext_id == action.ext_id) {
                    *slot = action.clone();
                } else {
                    exts.push(action.clone());
                }
            }
            let out = EngineMsg::ExtensionAction { action };
            for t in st.all_targets() {
                fx.deliveries.push((t, out.clone()));
            }
        }
        EngineMsg::ExtensionFiltersReady => {
            if let MuxPhase::Live { handshake, .. } = &mut st.phase {
                handshake.filters_ready = true;
            }
            for t in st.all_targets() {
                fx.deliveries.push((t, EngineMsg::ExtensionFiltersReady));
            }
        }
        EngineMsg::ExtensionUninstalled { ext_id, ok, error } => {
            if ok && let MuxPhase::Live { handshake, .. } = &mut st.phase
                && let Some(exts) = &mut handshake.extensions
            {
                exts.retain(|a| a.ext_id != ext_id);
            }
            let out = EngineMsg::ExtensionUninstalled { ext_id, ok, error };
            for t in st.all_targets() {
                fx.deliveries.push((t, out.clone()));
            }
        }
        EngineMsg::ExtensionPopupRequested { ext_id, url } => {
            let recent_clicker = st
                .routes
                .last_ext_click
                .remove(&ext_id)
                .filter(|(cid, at)| now.saturating_duration_since(*at) <= EXT_CLICK_WINDOW && st.client(*cid).is_some())
                .map(|(cid, _)| cid);
            if let Some(cid) = recent_clicker.or_else(|| st.active_id())
                && let Some(target) = st.target(cid)
            {
                st.routes.ext_popup_owner.insert(ext_id.clone(), cid);
                fx.deliveries.push((target, EngineMsg::ExtensionPopupRequested { ext_id, url }));
            }
        }
        EngineMsg::ExtensionPopupResized { ext_id, width, height } => {
            let cid = st
                .routes
                .ext_popup_owner
                .get(&ext_id)
                .copied()
                .filter(|id| st.client(*id).is_some())
                .or_else(|| st.active_id());
            if let Some(target) = cid.and_then(|id| st.target(id)) {
                fx.deliveries.push((target, EngineMsg::ExtensionPopupResized { ext_id, width, height }));
            }
        }
        other => match classify_engine_msg(&other) {
            Route::Broadcast => {
                for t in st.all_targets() {
                    fx.deliveries.push((t, other.clone()));
                }
            }
            Route::Tab(tab_id) => {
                if let Some(t) = st.routes.tab_owners.get(&tab_id).and_then(|s| st.target(s.client_id)) {
                    fx.deliveries.push((t, other));
                }
            }
            Route::Request(req_id, fallback_tab) => {
                let cid = st
                    .routes
                    .req_owners
                    .remove(&req_id)
                    .or_else(|| fallback_tab.and_then(|tid| st.routes.tab_owners.get(&tid).map(|s| s.client_id)));
                if let Some(t) = cid.and_then(|id| st.target(id)) {
                    fx.deliveries.push((t, other));
                }
            }
            Route::SingleActive => {
                if let Some(t) = st.active_id().and_then(|id| st.target(id)) {
                    fx.deliveries.push((t, other));
                }
            }
            Route::Ignore => {}
        },
    }
}

fn step_tab_list(st: &mut MuxState, tabs: Vec<TabSnapshot>, fx: &mut MuxEffects) {
    if let Some(max_id) = tabs.iter().map(|t| t.tab_id).max() {
        fx.bump_tab_id = Some(max_id.saturating_add(1));
    }
    let mut by_client: HashMap<u64, Vec<TabSnapshot>> = HashMap::new();
    for snap in tabs {
        if st.routes.retired_tabs.contains(&snap.tab_id) {
            continue;
        }
        if let Some(owner_id) = st.routes.tab_owners.get(&snap.tab_id).map(|s| s.client_id) {
            by_client.entry(owner_id).or_default().push(snap);
        } else {
            // Reused sidecar still holds an unclaimed tab from a prior process: retire and close
            // it so stale pre-relaunch tabs never leak into an arbitrary window or linger in CEF.
            st.routes.retired_tabs.insert(snap.tab_id);
            fx.wire_out.push(HostMsg::CloseTab { tab_id: snap.tab_id });
        }
    }
    for (cid, client_tabs) in by_client {
        if let Some(c) = st.client(cid) {
            let ids: Vec<u64> = client_tabs.iter().map(|t| t.tab_id).collect();
            fx.ensure_tab_list_surfaces.push((c.surfaces.clone(), c.cpu_pixels_mode.clone(), ids));
            fx.deliveries.push((c.target(), EngineMsg::TabList { tabs: client_tabs }));
        }
    }
}

fn step_tab_update(st: &mut MuxState, tab: TabSnapshot, fx: &mut MuxEffects) {
    let tab_id = tab.tab_id;
    fx.bump_tab_id = Some(tab_id.saturating_add(1));
    if st.routes.retired_tabs.contains(&tab_id) {
        return;
    }
    let owner_id = st.routes.tab_owners.get(&tab_id).map(|s| s.client_id);
    if let Some(c) = owner_id.and_then(|id| st.client(id)) {
        fx.mirror_tabs = Some((c.surfaces.clone(), vec![tab_id]));
        fx.deliveries.push((c.target(), EngineMsg::TabUpdate { tab }));
    }
}

fn step_tab_closed(st: &mut MuxState, tab_id: u64, fx: &mut MuxEffects) {
    if st.routes.retired_tabs.remove(&tab_id) {
        fx.remove_shared_surfaces.push(tab_id);
        return;
    }
    let mut remove_owner = false;
    let owner_id = st.routes.tab_owners.get_mut(&tab_id).map(|slot| {
        if slot.pending_reopen_closes > 0 {
            slot.pending_reopen_closes -= 1;
        } else {
            remove_owner = true;
        }
        slot.client_id
    });
    if remove_owner {
        st.routes.tab_owners.remove(&tab_id);
        fx.sync_tab_surfaces = true;
        fx.remove_shared_surfaces.push(tab_id);
        if let Some(cid) = owner_id
            && let Some(c) = st.clients.iter_mut().find(|c| c.id == cid)
        {
            c.owned_tabs.remove(&tab_id);
            c.visible_tabs.retain(|&id| id != tab_id);
        }
    }
    if let Some(c) = owner_id.and_then(|id| st.client(id)) {
        fx.credit_cancel_tab = Some((c.preview_chunk_budget.clone(), tab_id));
        fx.deliveries.push((c.target(), EngineMsg::TabClosed { tab_id }));
    }
}

fn step_rx_exit(st: &mut MuxState, fx: &mut MuxEffects) {
    fx.evict_and_unlink = Some(false);
    fx.clear_all_shared_surfaces = true;
    let taken = std::mem::take(&mut st.clients);
    st.routes = RoutingTables::default();
    fx.sync_tab_surfaces = true;
    st.active_client = None;
    let lost: Vec<LostClient> = if matches!(st.phase, MuxPhase::Live { .. }) {
        let lost: Vec<_> = taken.iter().map(ClientEntry::to_lost).collect();
        st.phase = MuxPhase::Lost { lost_clients: lost.clone() };
        lost
    } else {
        Vec::new()
    };
    for c in taken {
        fx.detached_clients.push(DetachedClientCleanup::from_entry(c, Some(false)));
    }
    if !lost.is_empty() {
        fx.fanout_lost = Some((lost, None));
    }
}

fn step_process_exited(st: &mut MuxState, ended: Option<Ended>, fx: &mut MuxEffects) {
    fx.evict_and_unlink = Some(false);
    let targets = match &mut st.phase {
        MuxPhase::Live { sidecar, .. } => {
            *sidecar = None;
            st.clients.iter().map(ClientEntry::to_lost).collect()
        }
        MuxPhase::Lost { lost_clients } => std::mem::take(lost_clients),
        MuxPhase::Closed => return,
    };
    if !targets.is_empty() {
        fx.fanout_lost = Some((targets, ended));
    }
}

fn step_terminate_all(st: &mut MuxState, caller_client_id: Option<u64>, graceful: bool, fx: &mut MuxEffects) {
    if st.preserved {
        return;
    }
    fx.evict_and_unlink = Some(true);
    fx.clear_all_shared_surfaces = true;
    let prev = std::mem::replace(&mut st.phase, MuxPhase::Closed);
    let taken = std::mem::take(&mut st.clients);
    st.routes = RoutingTables::default();
    fx.sync_tab_surfaces = true;
    st.active_client = None;
    if let MuxPhase::Live { raw_tx, sidecar, .. } = prev {
        fx.kill_sidecar = Some(KillSidecarEffect { raw_tx, sidecar, graceful });
    }
    let mut sibling_lost = Vec::new();
    for c in taken {
        if Some(c.id) != caller_client_id {
            sibling_lost.push(c.to_lost());
        }
        fx.detached_clients.push(DetachedClientCleanup::from_entry(c, Some(false)));
    }
    if !sibling_lost.is_empty() {
        fx.fanout_lost = Some((sibling_lost, None));
    }
}