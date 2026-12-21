//! App-side `oc-preview://` tab orchestration and async remote/artifact proxy queue on
//! [`BrowserHost`], with fail-closed fallback for older engines lacking `Ready.preview`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use crate::client::{BrowserHost, BrowserTab};
use crate::frame::TabSurface;
use crate::machine::SharedEngine;
use crate::protocol::{ContextKind, CursorKind, HostMsg, PreviewKindTag, PreviewSpec};

/// Initial end-to-end byte credit per in-flight `PreviewFetch` (`1 MiB` max in flight per proxy
/// across host outbox + AF_UNIX socket + engine `PreviewRegistry`; replenished strictly when CEF
/// consumes bytes via `EngineMsg::PreviewCredit`).
const INITIAL_PREVIEW_CREDIT_BYTES: usize = 1024 * 1024;
/// Upper ceiling on accumulated credit per proxy (defensive against malformed peer messages).
const MAX_PREVIEW_CREDIT_BYTES: usize = 2 * 1024 * 1024;

type CancelHook = Box<dyn FnOnce() + Send>;
type ProxyKey = (u64, u64);

enum FlowEntry {
    Active { tab_id: u64, credit: usize, on_cancel: Option<CancelHook> },
    Canceled,
}

#[derive(Default)]
struct BudgetState {
    credit_gen: u64,
    credit_enabled: bool,
    entries: HashMap<ProxyKey, FlowEntry>,
}

/// End-to-end per-proxy byte-credit flow control between host `PreviewFetchPool` workers and
/// engine `ProxyResourceHandler::read`, strictly isolated by `(engine_gen, req_id)` across
/// engine restarts. Control messages NEVER wait on this budget.
#[derive(Default)]
pub(crate) struct PreviewChunkBudget {
    state: Mutex<BudgetState>,
    ready: Condvar,
}

impl PreviewChunkBudget {
    #[cfg_attr(not(feature = "engine"), allow(dead_code))]
    pub(crate) fn set_credit_enabled(&self, engine_gen: u64, enabled: bool) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if engine_gen >= st.credit_gen {
            st.credit_gen = engine_gen;
            st.credit_enabled = enabled;
            self.ready.notify_all();
        }
    }

    #[cfg_attr(not(feature = "engine"), allow(dead_code))]
    pub(crate) fn on_fetch(&self, engine_gen: u64, req_id: u64, tab_id: u64) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.entries.insert(
            (engine_gen, req_id),
            FlowEntry::Active { tab_id, credit: INITIAL_PREVIEW_CREDIT_BYTES, on_cancel: None },
        );
    }

    pub(crate) fn set_cancel_hook(&self, engine_gen: u64, req_id: u64, hook: CancelHook) {
        let immediate = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            match st.entries.get_mut(&(engine_gen, req_id)) {
                Some(FlowEntry::Active { on_cancel, .. }) => {
                    *on_cancel = Some(hook);
                    None
                }
                _ => Some(hook),
            }
        };
        if let Some(cb) = immediate {
            cb();
        }
    }

    pub(crate) fn on_credit(&self, engine_gen: u64, req_id: u64, bytes: usize, cancel: bool) {
        let hook = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let mut taken = None;
            if let Some(entry) = st.entries.get_mut(&(engine_gen, req_id)) {
                if cancel {
                    if let FlowEntry::Active { on_cancel, .. } = std::mem::replace(entry, FlowEntry::Canceled) {
                        taken = on_cancel;
                    }
                    self.ready.notify_all();
                } else if let FlowEntry::Active { credit, .. } = entry {
                    *credit = credit.saturating_add(bytes).min(MAX_PREVIEW_CREDIT_BYTES);
                    self.ready.notify_all();
                }
            }
            taken
        };
        if let Some(cb) = hook {
            cb();
        }
    }

    pub(crate) fn cancel_tab(&self, tab_id: u64) {
        let hooks = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let mut hooks = Vec::new();
            let mut woke = false;
            for entry in st.entries.values_mut() {
                if matches!(entry, FlowEntry::Active { tab_id: id, .. } if *id == tab_id) {
                    if let FlowEntry::Active { on_cancel: Some(cb), .. } =
                        std::mem::replace(entry, FlowEntry::Canceled)
                    {
                        hooks.push(cb);
                    }
                    woke = true;
                }
            }
            if woke {
                self.ready.notify_all();
            }
            hooks
        };
        for cb in hooks {
            cb();
        }
    }

    pub(crate) fn finish(&self, engine_gen: u64, req_id: u64) {
        let removed = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let removed = st.entries.remove(&(engine_gen, req_id));
            if removed.is_some() {
                self.ready.notify_all();
            }
            removed
        };
        drop(removed);
    }

    pub(crate) fn acquire(
        &self,
        engine_gen: u64,
        req_id: u64,
        raw_len: usize,
        alive: &PreviewAlive,
        shared: &Mutex<SharedEngine>,
    ) -> bool {
        let need = raw_len.max(1);
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let live_engine = {
                let g = shared.lock().unwrap_or_else(PoisonError::into_inner);
                g.is_connected() && g.is_current(engine_gen)
            };
            if !alive.is_alive() || !live_engine {
                return false;
            }
            let credit_enabled = st.credit_gen == engine_gen && st.credit_enabled;
            let Some(entry) = st.entries.get_mut(&(engine_gen, req_id)) else {
                return false;
            };
            let FlowEntry::Active { tab_id, credit, .. } = entry else {
                return false;
            };
            if *tab_id != alive.inner.tab_id {
                return false;
            }
            // Pre-credit `#281`-era engines (`Ready.preview == true, preview_credit == false`) do
            // not emit `EngineMsg::PreviewCredit`: skip credit blocking so >1 MiB previews never
            // deadlock (engine's own queue cap + pool caps still bound in-flight data).
            if !credit_enabled {
                return true;
            }
            if *credit >= need {
                *credit -= need;
                return true;
            }
            // Wait for credit, cancellation, tab close, or engine disconnect/generation change
            // without a wall-clock cutoff so long paused or buffered video streams never abort
            // or poll. Every transition that flips `alive` or `live_engine` false notifies
            // `ready` under `state` after publishing the change (`state -> shared` order).
            st = self.ready.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
    }

    #[cfg_attr(not(feature = "engine"), allow(dead_code))]
    pub(crate) fn reset_generation(&self, engine_gen: u64) {
        let hooks: Vec<CancelHook> = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if st.credit_gen == engine_gen {
                st.credit_enabled = false;
            }
            let keys: Vec<ProxyKey> = st.entries.keys().copied().filter(|&(g, _)| g == engine_gen).collect();
            let mut hooks = Vec::new();
            for key in keys {
                if let Some(FlowEntry::Active { on_cancel: Some(cb), .. }) = st.entries.remove(&key) {
                    hooks.push(cb);
                }
            }
            self.ready.notify_all();
            hooks
        };
        for cb in hooks {
            cb();
        }
    }

    pub(crate) fn reset_all(&self) {
        let hooks: Vec<CancelHook> = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            st.credit_enabled = false;
            let hooks = st
                .entries
                .drain()
                .filter_map(|(_, entry)| match entry {
                    FlowEntry::Active { on_cancel, .. } => on_cancel,
                    FlowEntry::Canceled => None,
                })
                .collect();
            self.ready.notify_all();
            hooks
        };
        for cb in hooks {
            cb();
        }
    }
}

struct PreviewAliveInner {
    alive: AtomicBool,
    budget: Arc<PreviewChunkBudget>,
    tab_id: u64,
}

/// Tab-scoped liveness token bound to its owning `PreviewChunkBudget`.
///
/// External callers can only transition this token to `false` through [`Self::cancel`], which
/// publishes `false` with `Ordering::Release` before calling `cancel_tab` on the owning budget so
/// a worker parked in [`PreviewResponder::send_chunk`] cannot miss a cancellation wakeup.
#[derive(Clone)]
pub struct PreviewAlive {
    inner: Arc<PreviewAliveInner>,
}

impl PreviewAlive {
    /// Returns `true` until [`Self::cancel`] is called.
    pub fn is_alive(&self) -> bool {
        self.inner.alive.load(Ordering::Acquire)
    }

    /// Marks the tab binding dead and wakes any worker waiting on its preview budget.
    pub fn cancel(&self) {
        self.inner.alive.store(false, Ordering::Release);
        self.inner.budget.cancel_tab(self.inner.tab_id);
    }
}

/// Thread-safe handle allowing background remote/artifact preview HTTP readers to stream
/// response headers and 64 KiB chunks directly to the engine sidecar with end-to-end byte-credit
/// back-pressure, bound strictly to one `engine_gen` so stale workers from a prior engine can
/// never touch a replacement engine's requests or outbox.
#[derive(Clone)]
pub struct PreviewResponder {
    shared: Arc<Mutex<SharedEngine>>,
    budget: Arc<PreviewChunkBudget>,
    engine_gen: u64,
}

impl PreviewResponder {
    /// Returns a responder pinned to `engine_gen` (from `PreviewFetchRequest::engine_gen`).
    pub fn for_generation(&self, engine_gen: u64) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            budget: Arc::clone(&self.budget),
            engine_gen,
        }
    }

    fn send(&self, msg: HostMsg) -> bool {
        let guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        guard.is_current(self.engine_gen)
            && guard.outbox().is_some_and(|tx| tx.send(msg).is_ok())
    }

    pub fn send_head(
        &self,
        req_id: u64,
        ok: bool,
        status: u16,
        mime: String,
        content_length: Option<u64>,
        content_range: Option<String>,
    ) -> bool {
        if !ok {
            self.budget.finish(self.engine_gen, req_id);
        }
        self.send(HostMsg::PreviewResponseHead {
            req_id,
            ok,
            status,
            mime,
            content_length,
            content_range,
        })
    }

    /// Streams one base64 chunk gated by per-proxy engine byte credits; returns `false`
    /// immediately if `alive` is canceled (or bound to a different host or tab), the engine cancels
    /// the proxy, or it disconnects.
    pub fn send_chunk(&self, req_id: u64, raw_len: usize, data_b64: String, alive: &PreviewAlive) -> bool {
        if !Arc::ptr_eq(&self.budget, &alive.inner.budget)
            || !self.budget.acquire(self.engine_gen, req_id, raw_len, alive, &self.shared)
        {
            return false;
        }
        if !self.send(HostMsg::PreviewResponseChunk { req_id, data_b64 }) {
            self.budget.finish(self.engine_gen, req_id);
            return false;
        }
        true
    }

    pub fn send_end(&self, req_id: u64, ok: bool) -> bool {
        self.budget.finish(self.engine_gen, req_id);
        self.send(HostMsg::PreviewResponseEnd { req_id, ok })
    }

    /// Registers a one-shot callback invoked immediately when `(engine_gen, req_id)` is canceled
    /// by the engine (`EngineMsg::PreviewCredit { cancel: true }`), its tab closes, or the engine
    /// disconnects/restarts. Invokes `hook` immediately if already canceled or unknown.
    pub fn on_cancel(&self, req_id: u64, hook: impl FnOnce() + Send + 'static) {
        self.budget.set_cancel_hook(self.engine_gen, req_id, Box::new(hook));
    }

    pub fn finish_request(&self, req_id: u64) {
        self.budget.finish(self.engine_gen, req_id);
    }
}

/// Pending remote workspace or artifact fetch emitted by the engine (`EngineMsg::PreviewFetch`),
/// answered by the desktop app host using strictly the owning session's server credentials.
#[derive(Clone, Debug)]
pub struct PreviewFetchRequest {
    pub engine_gen: u64,
    pub req_id: u64,
    pub tab_id: u64,
    pub kind: PreviewKindTag,
    pub path: String,
    pub method: String,
    pub range: Option<String>,
}

impl PreviewSpec {
    pub fn tag(&self) -> PreviewKindTag {
        match self {
            Self::Local { .. } => PreviewKindTag::Local,
            Self::Remote { .. } => PreviewKindTag::Remote,
            Self::Artifact { .. } => PreviewKindTag::Artifact,
        }
    }

    /// App-side isolated [`ContextKind`] tag matching the engine's isolated preview/artifact scope
    /// so `t.context.is_isolated()` is always `true` for preview and artifact tabs.
    pub fn context_kind(&self, tab_id: u64) -> ContextKind {
        match self {
            Self::Local { root, .. } => ContextKind::Preview {
                workspace: root.clone(),
                grant: format!("tab-{tab_id}"),
            },
            Self::Remote { root, session_prefix, .. } => ContextKind::Preview {
                workspace: [session_prefix.as_str(), root.as_str()].concat(),
                grant: format!("tab-{tab_id}"),
            },
            Self::Artifact { artifact_id, .. } => ContextKind::Artifact {
                artifact_id: format!("{artifact_id}:tab-{tab_id}"),
            },
        }
    }
}

impl BrowserHost {
    /// Opens a new isolated preview tab (`local`, `remote`, or `artifact`).
    ///
    /// Fail-closed capability gating (`notes/review-rd281.md` §9):
    /// - While the engine is not yet `Ready`, the tab waits in `pending_opens` until `Ready` arrives.
    /// - When `Ready.preview == true`, the engine opens an isolated `oc-preview://` context.
    /// - When connected to an older engine (`Ready.preview == false`), NEVER falls back to `file://`;
    ///   refuses cleanly with `"browser.preview.unsupported"`.
    pub fn open_preview_tab(&mut self, display_url: &str, spec: PreviewSpec, agent_driven: bool) -> u64 {
        rune::marks::mark("browser.tab.open");
        let (id, surface) = self.alloc_tab_surface(TabSurface::new());
        let ((width_pt, height_pt), scale) = self.last_viewport;
        self.clear_stale_fault_if_empty();
        let connected = self.is_connected();
        let ready = !matches!(self.caps, crate::machine::EngineCaps::Unknown);
        let can_send = connected && ready;
        let tag = spec.tag();
        let ctx_kind = spec.context_kind(id);

        let (initial_url, loading, refusal, send_open) = if can_send {
            if self.engine_preview() {
                (display_url.to_owned(), true, None, true)
            } else {
                ("about:blank".into(), false, Some("browser.preview.unsupported".to_owned()), false)
            }
        } else {
            (display_url.to_owned(), true, None, false)
        };

        let mut prompts = crate::prompts::TabPromptState::default();
        if agent_driven {
            prompts.agent_driven = true;
            prompts.driver = Some(crate::prompts::TabDriver::Agent);
        }
        let residency = self.initial_residency(id);
        let mut tab = new_tab(id, initial_url, surface, (width_pt, height_pt), scale, ctx_kind.clone());
        tab.loading = loading;
        tab.preview = Some(tag);
        tab.preview_spec = Some(spec.clone());
        tab.rejected = u64::from(refusal.is_some());
        tab.refusal = refusal;
        tab.prompts = prompts;
        tab.sent_resize = can_send.then_some((width_pt, height_pt, scale));
        tab.has_engine_tab = send_open || !can_send;
        tab.residency = residency;
        self.tabs.push(tab);
        self.sync_has_tabs();
        self.focused_tab = Some(id);

        if can_send {
            if send_open {
                self.send_open_tab(
                    id,
                    "about:blank".into(),
                    width_pt,
                    height_pt,
                    scale,
                    true,
                    Vec::new(),
                    ctx_kind,
                    Some(spec),
                    agent_driven,
                );
            }
        } else {
            self.pending_opens.push((id, display_url.to_owned()));
            self.ensure_connected();
        }
        id
    }

    fn reset_tab_for_reopen(
        &mut self,
        tab_id: u64,
        context: ContextKind,
        preview: Option<(PreviewKindTag, PreviewSpec)>,
        dest: Result<&str, &str>,
    ) -> Option<((f32, f32), f32, bool, bool)> {
        self.preview_chunk_budget.cancel_tab(tab_id);
        self.cancel_download_save_requests(tab_id);
        let awake = self.visible_tabs.contains(&tab_id) || self.unthrottled_tabs.contains(&tab_id);
        let t = self.tabs.iter_mut().find(|t| t.id == tab_id)?;
        let had = t.has_engine_tab;
        (t.preview, t.preview_spec) = match preview {
            Some((tag, spec)) => (Some(tag), Some(spec)),
            None => (None, None),
        };
        t.context = context;
        t.file_roots.clear();
        t.files.clear();
        t.load_error = None;
        t.engine_confirmed = false;
        t.prompts.reset_for_context_switch();
        match dest {
            Ok(url) => {
                url.clone_into(&mut t.url);
                trim_tab_buf(&mut t.url);
                t.loading = true;
                t.refusal = None;
                t.has_engine_tab = true;
            }
            Err(code) => t.abort_pending_open(code),
        }
        step_reopen_residency(&mut t.residency, t.has_engine_tab, awake);
        Some((t.viewport_pt, t.scale, had, t.prompts.agent_driven))
    }

    /// Replaces the CEF browser behind `tab_id` when navigating between a preview tab and a normal
    /// web tab (or vice versa), so web pages always run in the user's normal signed-in context and
    /// previews always run in a fresh isolated preview context.
    pub fn reopen_tab_as_web(&mut self, tab_id: u64, url: &str, mut context: ContextKind) {
        let focused = self.focused_tab == Some(tab_id);
        let ready = self.engine_caps_known();
        let proxy_err = self.resolve_remote_context(&mut context);
        let ctx_ok = !ready || context.is_supported(self.engine_partitions(), self.engine_remote_proxy());
        let dest = match proxy_err {
            Some(err) => Err(err),
            None if !ctx_ok => Err("browser.partitions.unsupported"),
            None => Ok(url),
        };
        let Some(((width_pt, height_pt), scale, had_engine_tab, agent_driven)) =
            self.reset_tab_for_reopen(tab_id, context.clone(), None, dest)
        else {
            return;
        };
        if dest.is_ok() && !had_engine_tab && self.tabs.iter().filter(|t| t.has_engine_tab).count() == 1 {
            self.clear_stale_fault();
        }
        let connected = self.is_connected();
        self.begin_reopen(tab_id, connected, had_engine_tab);
        if dest.is_err() {
            return;
        }
        if connected && (context.is_default() || ready) {
            self.send_open_tab(tab_id, url.to_owned(), width_pt, height_pt, scale, focused, Vec::new(), context, None, agent_driven);
            self.replay_tab_lifecycle(tab_id);
        } else {
            self.pending_opens.push((tab_id, url.to_owned()));
            self.ensure_connected();
        }
    }

    /// Replaces the CEF browser behind `tab_id` with a fresh isolated preview context.
    pub fn reopen_tab_as_preview(&mut self, tab_id: u64, display_url: &str, spec: PreviewSpec) {
        let focused = self.focused_tab == Some(tab_id);
        self.clear_stale_fault_if_empty();
        let connected = self.is_connected();
        let ready = self.engine_caps_known();
        let engine_preview = self.engine_preview();
        let ctx_kind = spec.context_kind(tab_id);
        let dest = if connected && ready && !engine_preview {
            Err("browser.preview.unsupported")
        } else {
            Ok(display_url)
        };
        let Some(((width_pt, height_pt), scale, had_engine_tab, agent_driven)) =
            self.reset_tab_for_reopen(tab_id, ctx_kind.clone(), Some((spec.tag(), spec.clone())), dest)
        else {
            return;
        };
        self.begin_reopen(tab_id, connected, had_engine_tab);
        if connected && ready {
            if engine_preview {
                self.send_open_tab(tab_id, "about:blank".into(), width_pt, height_pt, scale, focused, Vec::new(), ctx_kind, Some(spec), agent_driven);
                self.replay_tab_lifecycle(tab_id);
            }
        } else {
            self.pending_opens.push((tab_id, display_url.to_owned()));
            self.ensure_connected();
        }
    }

    pub fn has_preview_fetches(&self) -> bool {
        !self.preview_fetches.is_empty()
    }

    /// Drains pending remote/artifact preview fetch requests queued by the engine.
    pub fn drain_preview_fetches(&mut self) -> Vec<PreviewFetchRequest> {
        std::mem::take(&mut self.preview_fetches)
    }

    /// True when at least one unsupported local preview fallback is queued.
    pub fn has_unsupported_local_previews(&self) -> bool {
        !self.unsupported_local_previews.is_empty()
    }

    /// Drains `(tab_id, document)` pairs for local preview tabs that waited for an older engine
    /// lacking `Ready.preview` so the app can switch them to the Files source viewer instead of
    /// ever falling back to `file://`.
    pub fn drain_unsupported_local_previews(&mut self) -> Vec<(u64, String)> {
        std::mem::take(&mut self.unsupported_local_previews)
    }

    /// Inserts a locally refused tab (e.g., `browser.preview.unsupported` or policy refusal)
    /// WITHOUT sending any `HostMsg::OpenTab` to the engine (`notes/review-rd281.md` PR 2 Blocker #4).
    pub fn open_refused_tab(&mut self, code: &str, context: ContextKind) -> u64 {
        let (id, surface) = self.alloc_tab_surface(TabSurface::new());
        let (viewport_pt, scale) = self.last_viewport;
        let mut tab = new_tab(id, "about:blank".into(), surface, viewport_pt, scale, context);
        tab.fail_refusal(code);
        self.tabs.push(tab);
        self.focused_tab = Some(id);
        id
    }

    /// Returns a cloneable tab-scoped liveness token bound to this host's preview chunk budget.
    pub fn preview_alive(&self, tab_id: u64) -> PreviewAlive {
        PreviewAlive {
            inner: Arc::new(PreviewAliveInner {
                alive: AtomicBool::new(true),
                budget: Arc::clone(&self.preview_chunk_budget),
                tab_id,
            }),
        }
    }

    /// Returns a cloneable responder that streams preview responses directly to the engine outbox
    /// with bounded chunk back-pressure.
    pub fn preview_responder(&self) -> PreviewResponder {
        let engine_gen = self.shared.lock().unwrap_or_else(PoisonError::into_inner).generation;
        PreviewResponder {
            shared: Arc::clone(&self.shared),
            budget: Arc::clone(&self.preview_chunk_budget),
            engine_gen,
        }
    }

    /// Sets an explicit load error on a tab (for example `browser.artifact.missing`).
    pub fn set_tab_load_error(&mut self, id: u64, error: Option<String>) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            t.load_error = error;
            t.loading = false;
        }
    }

    pub fn set_mock_preview_clear(&mut self, id: u64) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            t.preview = None;
            t.preview_spec = None;
        }
    }

    /// Marks a mock tab as a preview (stories and fixture tests).
    pub fn set_mock_preview(&mut self, id: u64, kind: PreviewKindTag, spec: PreviewSpec) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            t.preview = Some(kind);
            t.preview_spec = Some(spec);
        }
    }

    /// Creates a synthetic preview tab without spawning CEF, used by deterministic Storybook stages.
    pub fn insert_mock_tab(&mut self, url: &str, title: &str, status: crate::installer::EngineStatus) -> u64 {
        let (id, surface) = self.alloc_tab_surface(crate::frame::preview_with_mode(self.cpu_pixels_mode.clone()));
        let mut tab = new_tab(id, url.to_owned(), surface, (800.0, 600.0), 2.0, ContextKind::Default);
        tab.title = title.to_owned();
        tab.can_go_back = true;
        self.tabs.push(tab);
        if let Some(prev_id) = self.focused_tab.filter(|&prev| prev != id)
            && !self.visible_tabs.contains(&prev_id)
            && !self.unthrottled_tabs.contains(&prev_id)
            && let Some(prev) = self.tabs.iter_mut().find(|t| t.id == prev_id && !t.has_engine_tab)
        {
            // Skip eager `prev.surface.release_cpu_frame()`: neither `focus_tab` nor
            // `set_visible_tabs` regenerates the synthetic 640x360 preview frame when focus
            // immediately returns (e.g. MCP apps / PDF tabs) or a second pane shows both mock tabs
            // before `visible_tabs` syncs. Stepping to `Hidden { snapshot: Dropped }` matches
            // `set_visible_tabs` so `release_inactive_cpu_frames` reclaims resting mock tabs.
            crate::residency::step(
                &mut prev.residency,
                crate::residency::ResidencyEvent::BecameHidden {
                    now: rune::time::Instant::now(),
                    retain_snapshot: false,
                },
            );
        }
        self.focused_tab = Some(id);
        self.set_mock_status(status);
        id
    }

    /// Shows `url` titled `title` in mock tab `id`, loaded at once, as an engine would report a
    /// finished navigation (stories and captures have no engine).
    pub fn set_mock_page(&mut self, id: u64, url: &str, title: &str) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            t.can_go_back |= !t.url.is_empty() && t.url != "about:blank";
            url.clone_into(&mut t.url);
            trim_tab_buf(&mut t.url);
            title.clone_into(&mut t.title);
            trim_tab_buf(&mut t.title);
            t.loading = false;
            t.refusal = None;
        }
    }

    pub fn set_mock_refusal(&mut self, id: u64, reason: &str) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            t.fail_refusal(reason);
        }
    }

    pub fn clear_refusal(&mut self, id: u64) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            t.refusal = None;
        }
    }

    /// Sets whether mock tab `id` has an earlier and a later page.
    pub fn set_mock_history(&mut self, id: u64, back: bool, forward: bool) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            t.can_go_back = back;
            t.can_go_forward = forward;
        }
    }

    pub fn set_mock_status(&mut self, status: crate::installer::EngineStatus) {
        self.last_polled_status.clone_from(&status);
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .step(crate::machine::EngineEvent::MockStatus(status));
    }

    fn begin_reopen(&mut self, tab_id: u64, connected: bool, had_engine_tab: bool) {
        self.sync_has_tabs();
        self.retained_hidden.retain(|&x| x != tab_id);
        self.forget_dmabuf_pool(tab_id);
        let had_live_engine = had_engine_tab && !self.pending_opens.iter().any(|(id, _)| *id == tab_id);
        self.pending_opens.retain(|(id, _)| *id != tab_id);
        if connected && had_live_engine {
            *self.reopening_tabs.entry(tab_id).or_default() += 1;
            self.send(HostMsg::CloseTab { tab_id });
        }
    }
}

fn trim_tab_buf(buf: &mut String) {
    if buf.capacity() > 4096 && buf.len() < 512 {
        buf.shrink_to(512);
    }
}

fn step_reopen_residency(residency: &mut crate::residency::TabResidency, has_engine_tab: bool, awake: bool) {
    if residency.is_hibernated() {
        if has_engine_tab {
            crate::residency::step(residency, crate::residency::ResidencyEvent::BeginWake);
        }
    } else {
        crate::residency::step(
            residency,
            crate::residency::ResidencyEvent::ContextReopened { has_engine_tab, awake, now: rune::time::Instant::now() },
        );
    }
}

pub(crate) fn new_tab(id: u64, url: String, surface: TabSurface, viewport_pt: (f32, f32), scale: f32, context: ContextKind) -> BrowserTab {
    BrowserTab {
        id,
        url,
        title: String::new(),
        loading: false,
        audible: false,
        audio: Default::default(),
        can_go_back: false,
        can_go_forward: false,
        zoom: 1.0,
        cursor: CursorKind::Default,
        scroll_cursor: Default::default(),
        load_error: None,
        favicon: None,
        preview: None,
        preview_spec: None,
        refusal: None,
        rejected: 0,
        inspecting: false,
        files: Vec::new(),
        prompts: Default::default(),
        find: Default::default(),
        surface,
        surface_origin: (0.0, 0.0),
        view_zoom: 1.0,
        context,
        allow_extension_pages: false,
        file_roots: Vec::new(),
        viewport_pt,
        device: None,
        scale,
        sent_resize: None,
        has_engine_tab: false,
        engine_confirmed: false,
        residency: crate::residency::TabResidency::Active,
    }
}
