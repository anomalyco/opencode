//! Per-session `experimental.browser` v4 attachment state, bijective `tab_<uuid> <-> host_id`
//! isolation, per-tab element refs (with OOPIF session tracking), diagnostics, bounded captures,
//! and shared-pool ordered FIFO outbound dispatch.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

use browser_pane::tools::diagnostics::TabDiagnostics;
use opencode_kit::browser_rpc::{
    AbortHandle, AttachMachine, BrowserState, LocationRef, Outcome, new_file_id,
};
use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use rune::time::Instant;
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;

use super::exec::ActiveCommand;
use super::frames::TabFrameState;
use super::super::host::BrowserRpcHost;

/// Per-session capture byte ceiling (16 MiB; fits two full `MAX_FILE_BYTES` = 5 MiB snapshots for `heap.compare` plus headroom).
const MAX_SESSION_CAPTURE_BYTES: usize = 16 * 1024 * 1024;

/// Process-wide monotonic identifier assigned to each [`SessionAttachment`] so a late
/// `WorkerMsg::AttachEnded` / `PluginsListed` from a disposed attachment cannot affect its
/// replacement's `attach_abort` handle or push it into `Backoff`.
static NEXT_ATTACHMENT_GEN: AtomicU64 = AtomicU64::new(1);

mod captures;
mod outbound;
mod refs;
mod tabs;
pub use captures::trim_cold_captures;
#[cfg(feature = "perf-monitor")]
pub(super) use captures::captures_estimated_bytes;
pub(super) use captures::{
    MAX_ACTIVE_DIAGNOSTICS_BYTES, MAX_GLOBAL_IDLE_CAPTURE_BYTES, PreservedSessionCaptures,
    diagnostics_bytes, drop_server_from_preserved, drop_tab_from_preserved, has_stale_preserved,
    is_diagnostics_evictable, is_idle_evictable, offload_all_preserved, offload_files,
    offload_preserved, payload_bytes, prune_idle_captures, prune_preserved, stash_preserved,
};
pub(super) use outbound::outbound_results_version;
use outbound::{OutboundMsg, OutboundWorker};
pub(super) use refs::TabRefs;


/// One desktop-owned capture artifact owned by a single tab inside a single session.
#[derive(Clone)]
pub(super) struct CapturedFile {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
    pub resources: Vec<String>,
}

/// Hard cap on distinct URLs accumulated into one active trace/CPU recording before failing closed.
const MAX_RECORDING_RESOURCES: usize = 256;

/// In-flight or auto-stopped Chromium performance trace for one tab (`profiling-machine.ts`).
pub(super) struct TraceRecording {
    pub host_id: u64,
    pub key: String,
    pub started_at: Instant,
    pub duration_ms: u64,
    pub stop_at: Option<Instant>,
    pub renderer_pid: Option<u64>,
    pub events: Vec<Value>,
    pub resources: Vec<String>,
    pub resources_overflow: bool,
    pub complete: bool,
    pub data_loss: bool,
    pub auto_stop_req: Option<u64>,
    pub auto_stop_ended: bool,
    pub auto_stop_deadline: Option<Instant>,
    pub auto_stopped: Option<Result<(String, f64, bool), String>>,
}

/// In-flight or auto-stopped V8 CPU profile for one tab (`CPU_MAX_DURATION_MS = 30 s`).
pub(super) struct CpuRecording {
    pub key: String,
    pub started_at: Instant,
    pub stop_at: Option<Instant>,
    pub resources: Vec<String>,
    pub resources_overflow: bool,
    pub auto_stop_req: Option<u64>,
    pub auto_stop_deadline: Option<Instant>,
    pub auto_stopped: Option<Result<(String, f64), String>>,
}

fn push_recording_url(resources: &mut Vec<String>, overflow: &mut bool, url: &str) {
    let trimmed = url.trim();
    if trimmed.is_empty() || resources.iter().any(|u| u == trimmed) {
        return;
    }
    if resources.len() >= MAX_RECORDING_RESOURCES {
        *overflow = true;
        return;
    }
    resources.push(trimmed.to_owned());
}

/// Complete per-session state for one `experimental.browser` v4 attachment.
pub(super) struct SessionAttachment {
    pub server_key: ServerKey,
    pub session_id: String,
    pub location: LocationRef,
    pub server: Server,
    pub generation: u64,
    pub attach: AttachMachine,
    pub attach_abort: Option<(u64, AbortHandle)>,
    pub outbound: Option<OutboundWorker>,
    pub waker: Option<rune::Waker>,
    pub fetch_aborts: HashMap<String, AbortHandle>,
    pub wire_to_host: BTreeMap<String, u64>,
    pub host_to_wire: BTreeMap<u64, String>,
    /// Preserved `host_id -> tab_<uuid>` IDs restored from `BrowserRpcState::preserved_wire_tabs`
    /// and consumed on the first `sync_tabs` pass so lazy re-attach keeps identical wire tab IDs.
    pub restored_wire_tabs: BTreeMap<u64, String>,
    pub generations: FxHashMap<u64, u64>,
    pub last_urls: FxHashMap<u64, String>,
    pub refs: FxHashMap<u64, TabRefs>,
    pub frames: FxHashMap<u64, TabFrameState>,
    pub cdp_bootstrapped: FxHashSet<u64>,
    pub bootstrap_frame_reqs: Vec<(u64, u64, Option<String>)>,
    pub diagnostics: FxHashMap<u64, TabDiagnostics>,
    pub captures: FxHashMap<u64, Vec<CapturedFile>>,
    pub capture_lru: VecDeque<(u64, String)>,
    pub last_activity: Instant,
    pub idle: std::cell::Cell<super::idle_prune::IdleResidency>,
    pub download_wire_ids: HashMap<(u64, String), String>,
    pub trace_recording: Option<TraceRecording>,
    pub cpu_started: FxHashMap<u64, CpuRecording>,
    pub heap_chunks: FxHashMap<u64, (String, bool)>,
    pub download_origins: HashMap<(u64, String), Vec<String>>,
    pub pending_close_tabs: Vec<super::agent_tabs::PendingCloseTab>,
    pub pending_previews: super::pending_previews::PendingPreviews,
    pub agent_tab_id: Option<String>,
    pub active_commands: Vec<ActiveCommand>,
    pub hold_touched: Vec<u64>,
    pub diag_scope_seed: u64,
    pub renderer_epoch: Option<u64>,
}

impl SessionAttachment {
    pub fn new(
        server_key: ServerKey,
        session_id: String,
        location: LocationRef,
        server: Server,
        diag_scope_seed: u64,
        waker: Option<rune::Waker>,
    ) -> Self {
        Self {
            server_key,
            session_id,
            location,
            server,
            generation: NEXT_ATTACHMENT_GEN.fetch_add(1, Ordering::Relaxed),
            attach: AttachMachine::new(),
            attach_abort: None,
            outbound: None,
            waker,
            fetch_aborts: HashMap::new(),
            wire_to_host: BTreeMap::new(),
            host_to_wire: BTreeMap::new(),
            restored_wire_tabs: BTreeMap::new(),
            generations: FxHashMap::default(),
            last_urls: FxHashMap::default(),
            refs: FxHashMap::default(),
            frames: FxHashMap::default(),
            cdp_bootstrapped: FxHashSet::default(),
            bootstrap_frame_reqs: Vec::new(),
            diagnostics: FxHashMap::default(),
            captures: FxHashMap::default(),
            capture_lru: VecDeque::new(),
            last_activity: Instant::now(),
            idle: std::cell::Cell::new(super::idle_prune::IdleResidency::Active),
            download_wire_ids: HashMap::new(),
            trace_recording: None,
            cpu_started: FxHashMap::default(),
            heap_chunks: FxHashMap::default(),
            download_origins: HashMap::new(),
            pending_close_tabs: Vec::new(),
            pending_previews: super::pending_previews::PendingPreviews::default(),
            agent_tab_id: None,
            active_commands: Vec::new(),
            hold_touched: Vec::new(),
            diag_scope_seed,
            renderer_epoch: None,
        }
    }

    pub(super) fn seed_preserved_wire_tabs(&mut self, preserved: BTreeMap<u64, String>) {
        self.restored_wire_tabs = preserved;
    }

    pub(super) fn seed_preserved_captures(&mut self, preserved: PreservedSessionCaptures) {
        self.captures = preserved.captures;
        self.capture_lru = preserved.capture_lru;
    }

    #[inline]
    pub(super) fn owner_token(&self) -> super::router::TabOwner {
        super::router::TabOwner {
            key: (self.server_key.clone(), self.session_id.clone()),
            generation: self.generation,
        }
    }

    pub fn stop_outbound(&mut self) {
        if let Some(worker) = self.outbound.take() {
            worker.stop();
        }
        for (_, abort) in self.fetch_aborts.drain() {
            abort.abort();
        }
    }

    /// Ends any active commands, traces, and CPU/heap profiling on session disposal so Chromium's
    /// browser-wide tracing controller never stays wedged.
    pub fn dispose_cleanup(&mut self, app: &mut dyn BrowserRpcHost) {
        let _ = self.pending_previews.step(super::pending_previews::PreviewEvent::Reset);
        let cmds = std::mem::take(&mut self.active_commands);
        for mut cmd in cmds {
            cmd.cancel_cleanup(self, app, None);
        }
        if !self.pending_close_tabs.is_empty() {
            let (server, sid) = (self.server_key.clone(), self.session_id.clone());
            for item in std::mem::take(&mut self.pending_close_tabs) {
                super::agent_tabs::close_failed_open_if_eligible(
                    app, &server, &sid, self.frames.get(&item.host_id), &item, Some("disposed"), None,
                );
            }
        }
        if let Some(rec) = self.trace_recording.take()
            && rec.auto_stopped.is_none()
        {
            super::exec::profile::abort_trace(app, rec.host_id);
        }
        for (hid, rec) in self.cpu_started.drain() {
            if rec.auto_stopped.is_none() && app.browser().host.tab_open_in_engine(hid) {
                let _ = app.browser_mut().host.send_typed_cdp(hid, "Profiler.stop", serde_json::json!({}), None);
                let _ = app.browser_mut().host.send_typed_cdp(hid, "Profiler.disable", serde_json::json!({}), None);
            }
        }
        for (hid, _) in self.heap_chunks.drain() {
            if app.browser().host.tab_open_in_engine(hid) {
                let _ = app.browser_mut().host.send_typed_cdp(hid, "HeapProfiler.disable", serde_json::json!({}), None);
            }
        }
        captures::offload_map(std::mem::take(&mut self.captures));
        self.capture_lru.clear();
        self.stop_outbound();
        if let Some((_, abort)) = self.attach_abort.take() {
            abort.abort();
        }
    }

    pub fn has_pending_outbound(&self) -> bool {
        self.outbound.as_ref().is_some_and(OutboundWorker::has_pending_results)
    }

    pub fn ensure_outbound(&mut self, connection_id: &str) {
        if self.outbound.as_ref().is_some_and(|w| w.connection_id() == connection_id && !w.is_stopped()) {
            return;
        }
        self.stop_outbound();
        self.outbound = Some(OutboundWorker::new(
            self.server.clone(),
            self.location.clone(),
            self.session_id.clone(),
            connection_id.to_owned(),
            self.waker.clone(),
        ));
    }

    /// FIFO-evicting cancellation tracker so a 256th cancel never clears the 255th entry.
    pub fn mark_cancelled(&mut self, request_id: &str) {
        if let Some(abort) = self.fetch_aborts.remove(request_id) {
            abort.abort();
        }
        if let Some(worker) = &self.outbound {
            worker.mark_cancelled(request_id);
        }
    }

    pub fn enqueue_state(&mut self, connection_id: &str, state: BrowserState, hash: u64) {
        self.ensure_outbound(connection_id);
        self.attach.mark_state_published(hash);
        if let Some(worker) = &self.outbound {
            worker.enqueue(OutboundMsg::State(state));
        }
    }

    pub fn enqueue_result(&mut self, connection_id: &str, request_id: String, outcome: Outcome) {
        self.ensure_outbound(connection_id);
        if let Some(worker) = &self.outbound {
            worker.enqueue(OutboundMsg::Result { request_id, outcome });
        }
    }

    pub fn bump_generation(&mut self, host_id: u64) {
        let entry = self.generations.entry(host_id).or_insert(1);
        *entry = entry.saturating_add(1);
        if let Some(r) = self.refs.get_mut(&host_id) {
            r.clear_on_nav();
        }
    }

    /// Resets renderer-ephemeral RPC state when the sidecar engine disconnects or respawns,
    /// preserving `diagnostics`, `captures`, `files`, and wire tab IDs for offline reads.
    pub(super) fn reset_for_engine_disconnect(&mut self, host: &browser_pane::BrowserHost) -> bool {
        let mut mutated = !self.cdp_bootstrapped.is_empty()
            || !self.frames.is_empty()
            || !self.refs.is_empty()
            || !self.bootstrap_frame_reqs.is_empty()
            || !self.heap_chunks.is_empty();
        self.cdp_bootstrapped.clear();
        self.frames.clear();
        self.refs.clear();
        self.bootstrap_frame_reqs.clear();
        if self.trace_recording.as_ref().is_some_and(|r| r.auto_stopped.is_none()) {
            self.trace_recording = None;
            mutated = true;
        }
        let before_cpu = self.cpu_started.len();
        self.cpu_started.retain(|_, r| r.auto_stopped.is_some());
        mutated |= self.cpu_started.len() != before_cpu;
        if !self.heap_chunks.is_empty() {
            self.heap_chunks.clear();
            self.heap_chunks.shrink_to_fit();
        }
        let surviving: Vec<u64> = self
            .host_to_wire
            .keys()
            .copied()
            .filter(|&hid| host.tab(hid).is_some())
            .collect();
        if !surviving.is_empty() {
            mutated = true;
            for hid in surviving {
                self.bump_generation(hid);
            }
        }
        mutated
    }

    /// Advances this attachment to `epoch`, clearing dead-renderer state and any active trace lock
    /// when `BrowserHost::renderer_epoch` moved since this session last observed the engine.
    pub(super) fn sync_renderer_epoch_to(&mut self, app: &mut dyn BrowserRpcHost, epoch: u64) -> bool {
        match self.renderer_epoch {
            None => {
                self.renderer_epoch = Some(epoch);
                false
            }
            Some(prev) if prev == epoch => false,
            Some(_) => {
                self.renderer_epoch = Some(epoch);
                if app.rpc_untracked().active_trace_host.is_some() {
                    let st = app.rpc_mut();
                    if let Some(hid) = st.active_trace_host.take() {
                        st.router.clear_trace_subscriber(hid);
                    }
                }
                let host = &app.browser_untracked().host;
                self.reset_for_engine_disconnect(host)
            }
        }
    }

    /// Accumulates a frame/navigation URL into any active (not yet stopped) trace or CPU
    /// recording on `host_id` so `trace.stop`/`cpu.stop` authorize against every visited URL
    /// (`packages/gui-plugins/src/browser/profiling.ts:295`).
    pub fn record_recording_url(&mut self, host_id: u64, url: &str) {
        if let Some(rec) = self.trace_recording.as_mut()
            && rec.host_id == host_id
            && rec.auto_stopped.is_none()
        {
            push_recording_url(&mut rec.resources, &mut rec.resources_overflow, url);
        }
        if let Some(rec) = self.cpu_started.get_mut(&host_id)
            && rec.auto_stopped.is_none()
        {
            push_recording_url(&mut rec.resources, &mut rec.resources_overflow, url);
        }
    }

    /// Bootstraps `Page.enable`, `Runtime.enable`, `Target.setAutoAttach({ flatten: true })`, AND
    /// an initial `Page.getFrameTree` once per tab so `main_frame_id` and pre-existing frames are
    /// populated immediately.
    pub fn ensure_tab_cdp(&mut self, app: &mut dyn BrowserRpcHost, host_id: u64) {
        if self.cdp_bootstrapped.contains(&host_id)
            || !app.browser().host.engine_agent_tools()
            || !app.browser().host.tab_open_in_engine(host_id)
        {
            return;
        }
        let host = &mut app.browser_mut().host;
        let _ = host.send_typed_cdp(host_id, "Page.enable", serde_json::json!({}), None);
        let _ = host.send_typed_cdp(host_id, "Runtime.enable", serde_json::json!({}), None);
        let _ = host.send_typed_cdp(host_id, "Log.enable", serde_json::json!({}), None);
        let _ = host.send_typed_cdp(
            host_id,
            "Network.enable",
            serde_json::json!({
                "maxTotalBufferSize": 5_242_880,
                "maxResourceBufferSize": 1_048_576,
                "maxPostDataSize": 20_000,
            }),
            None,
        );
        if !host.engine_frame_authority() {
            let _ = host.send_typed_cdp(
                host_id,
                "Target.setAutoAttach",
                serde_json::json!({
                    "autoAttach": true,
                    "waitForDebuggerOnStart": false,
                    "flatten": true,
                }),
                None,
            );
        }
        if let Ok(req_id) = host.send_typed_cdp(host_id, "Page.getFrameTree", serde_json::json!({}), None) {
            self.bootstrap_frame_reqs.push((host_id, req_id, None));
        }
        self.cdp_bootstrapped.insert(host_id);
    }

    /// Drains any completed bootstrap `Page.getFrameTree` responses (top-level and OOPIF) into `self.frames`.
    /// Returns `true` when an isolated context was still initializing and should retry bootstrap.
    pub fn drain_bootstrap_frames(&mut self, app: &mut dyn BrowserRpcHost) -> bool {
        let mut retry_needed = false;
        let pending = std::mem::take(&mut self.bootstrap_frame_reqs);
        let mut remaining = Vec::new();
        for (host_id, req_id, sid) in pending {
            if let Some(resp) = app.browser_mut().host.take_cdp_response(req_id) {
                match resp {
                    Ok(val) => {
                        if self.frames.entry(host_id).or_default().ingest_frame_tree(&val, sid.as_deref()) {
                            self.bump_generation(host_id);
                        }
                    }
                    Err(err)
                        if sid.is_none()
                            && matches!(
                                err.get("message").and_then(serde_json::Value::as_str),
                                Some("browser.context.initializing" | "browser.proxy.required")
                            ) =>
                    {
                        self.cdp_bootstrapped.remove(&host_id);
                        retry_needed = true;
                    }
                    Err(_) => {}
                }
            } else {
                remaining.push((host_id, req_id, sid));
            }
        }
        self.bootstrap_frame_reqs = remaining;
        retry_needed
    }

    /// Returns all known document URLs in `host_id` (main document + all in-process & OOPIF
    /// subframes). Fails closed if the 256-frame tracking cap overflowed.
    pub fn source_urls(&self, app: &dyn BrowserRpcHost, host_id: u64) -> Result<Vec<String>, String> {
        let main_url = app.browser().host
            .tab(host_id)
            .map(|t| t.url.as_str())
            .unwrap_or("");
        match self.frames.get(&host_id) {
            Some(f) => f.source_urls(main_url),
            None if !main_url.is_empty() => Ok(vec![main_url.to_owned()]),
            None => Ok(Vec::new()),
        }
    }

    pub fn wire_download_id(&mut self, host_id: u64, engine_id: &str) -> String {
        self.download_wire_ids
            .entry((host_id, engine_id.to_owned()))
            .or_insert_with(new_file_id)
            .clone()
    }

    pub fn resolve_download_engine_id(&self, host_id: u64, wire_id: &str) -> Option<String> {
        self.download_wire_ids
            .iter()
            .find(|((hid, _), wid)| *hid == host_id && wid.as_str() == wire_id)
            .map(|((_, eid), _)| eid.clone())
    }

    /// Returns the download's origin URL(s), preferring the engine-recorded `DownloadFile.source_url`
    /// captured in `on_before_download` before any post-download redirect.
    pub fn download_resources(&self, app: &dyn BrowserRpcHost, host_id: u64, wire_id: &str) -> Result<Vec<String>, String> {
        if let Some(eid) = self.resolve_download_engine_id(host_id, wire_id) {
            if let Some(src) = app.browser().host
                .tab(host_id)
                .and_then(|t| t.files.iter().find(|f| f.id == eid))
                .and_then(|f| f.source_url.as_ref())
                .filter(|u| !u.is_empty())
            {
                return Ok(vec![src.clone()]);
            }
            if let Some(urls) = self.download_origins.get(&(host_id, eid))
                && !urls.is_empty()
            {
                return Ok(urls.clone());
            }
        }
        self.source_urls(app, host_id)
    }

    pub fn generation_of(&self, host_id: u64) -> u64 {
        *self.generations.get(&host_id).unwrap_or(&1)
    }

    /// Stores a capture while bounding BOTH per-tab count (<= 16) and session-wide memory
    /// (<= 16 MiB) via FIFO/LRU eviction, never self-evicting the newly inserted capture.
    pub fn record_capture(&mut self, host_id: u64, mut file: CapturedFile) {
        self.last_activity = Instant::now();
        const SHRINK_CAPTURE_ABOVE: usize = 64 * 1024;
        if file.bytes.capacity() > SHRINK_CAPTURE_ABOVE
            && file.bytes.capacity() > file.bytes.len().saturating_add(file.bytes.len() / 8)
        {
            file.bytes.shrink_to_fit();
        }
        let keep_id = file.id.clone();
        self.capture_lru.push_back((host_id, keep_id.clone()));
        let list = self.captures.entry(host_id).or_default();
        list.push(file);
        let mut evicted_files = Vec::new();
        // One batched front drain (a single shift) instead of a `remove(0)` shift per capture.
        let excess = list.len().saturating_sub(16);
        for evicted in list.drain(..excess) {
            self.capture_lru.retain(|(h, id)| !(*h == host_id && id == &evicted.id));
            evicted_files.push(evicted);
        }
        let mut total = captures::payload_bytes(&self.captures);
        while total > MAX_SESSION_CAPTURE_BYTES {
            let Some(evicted) = captures::evict_oldest_capture_except(self, Some((host_id, &keep_id))) else {
                break;
            };
            total = total.saturating_sub(evicted.bytes.capacity());
            evicted_files.push(evicted);
        }
        captures::offload_files(evicted_files);
    }
}

/// Resets dead-renderer state across all live `BROWSER_RPC.sessions` in O(1) on unchanged frames.
pub(super) fn sync_all_renderer_epochs(app: &mut dyn BrowserRpcHost) -> bool {
    let epoch = app.browser_untracked().host.renderer_epoch();
    if app.rpc_untracked().last_renderer_epoch == epoch {
        return false;
    }
    let (browser, st) = app.browser_untracked_and_rpc_mut();
    let host = &browser.host;
    st.last_renderer_epoch = epoch;
    let mut mutated = false;
    if let Some(hid) = st.active_trace_host.take() {
        st.router.clear_trace_subscriber(hid);
        mutated = true;
    }
    let mut dirty = Vec::new();
    for (key, att) in &mut st.sessions {
        match att.renderer_epoch {
            None => att.renderer_epoch = Some(epoch),
            Some(prev) if prev != epoch => {
                att.renderer_epoch = Some(epoch);
                if att.reset_for_engine_disconnect(host) {
                    dirty.push(key.clone());
                    mutated = true;
                }
            }
            Some(_) => {}
        }
    }
    for key in dirty {
        st.router.mark_sync_dirty(key);
    }
    mutated
}

impl Drop for SessionAttachment {
    fn drop(&mut self) {
        self.stop_outbound();
        if let Some((_, abort)) = self.attach_abort.take() {
            abort.abort();
        }
    }
}
