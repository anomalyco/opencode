//! Explicit state machine, strict URL policy, and kernel-slot storage for plugin-owned
//! embedded web surfaces (`Embeds` service and `ui.embed`).

mod transition;
mod validation;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rustc_hash::FxHashMap;

use opencode_plugin_spec as spec;
use rune::time::Instant;
use rune_psychoscript::{Completer, Data};

pub use transition::step;
pub use validation::{validate_embed_url, validate_inline_html};

/// Upper bound for inline HTML or `data:text/html` payloads (4 MiB).
pub const MAX_INLINE_HTML_BYTES: usize = 4 * 1024 * 1024;
/// Maximum concurrent live embeds a single plugin may hold in one window.
pub const MAX_EMBEDS_PER_PLUGIN: usize = 16;

/// Validated embed navigation target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmbedTarget {
    /// Allowed web URL (`https://`, loopback `http://`, or `about:blank`).
    Url(String),
    /// Inline HTML document (from `opts.html` or `data:text/html`), rendered on an isolated
    /// `about:blank` document via `Runtime.evaluate`.
    Html { display_url: String, html: String },
}

impl EmbedTarget {
    pub fn display_url(&self) -> &str {
        match self {
            Self::Url(u) => u,
            Self::Html { display_url, .. } => display_url,
        }
    }

    pub fn inline_html(&self) -> Option<&str> {
        match self {
            Self::Url(_) => None,
            Self::Html { html, .. } => Some(html),
        }
    }
}

/// Document metadata shared across active embed phases (`Loading`, `Ready`, `Error`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EmbedDocMeta {
    pub url: String,
    pub title: String,
    pub can_go_back: bool,
    pub can_go_forward: bool,
}

impl EmbedDocMeta {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn new(url: String, title: String) -> Self {
        Self { url, title, can_go_back: false, can_go_forward: false }
    }

    fn update(&mut self, url: Option<String>, engine_title: &str, can_go_back: bool, can_go_forward: bool) {
        if let Some(u) = url {
            self.url = u;
        }
        self.title = pick_title(&self.title, engine_title);
        self.can_go_back = can_go_back;
        self.can_go_forward = can_go_forward;
    }
}

/// Explicit inline-HTML injection state during [`EmbedPhase::Loading`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HtmlInjection {
    None,
    Pending(String),
    Dispatched(String),
}

impl HtmlInjection {
    pub fn from_inline(html: Option<String>) -> Self {
        html.map_or(Self::None, Self::Pending)
    }

    pub fn is_inline(&self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn mark_dispatched(&mut self) {
        if matches!(self, Self::Pending(_))
            && let Self::Pending(src) = std::mem::replace(self, Self::None)
        {
            *self = Self::Dispatched(src);
        }
    }

    pub fn into_html(self) -> Option<String> {
        match self {
            Self::None => None,
            Self::Pending(h) | Self::Dispatched(h) => Some(h),
        }
    }
}

/// Explicit lifecycle phase for one plugin-owned embedded web surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmbedPhase {
    /// Host build/platform has no live web embed engine (e.g. non-engine build or `wasm32`).
    Unavailable { url: String, title: String, reason: String },
    /// Navigation or inline HTML injection in progress.
    Loading { tab_id: u64, doc: EmbedDocMeta, html: HtmlInjection },
    /// Document loaded and interactive.
    Ready { tab_id: u64, doc: EmbedDocMeta, inline_html: Option<String> },
    /// Last navigation was refused by URL policy or failed to load.
    Error { tab_id: Option<u64>, doc: EmbedDocMeta, error: String },
    /// Closed by the plugin, engine teardown, or plugin dispose/reload.
    Closed,
}

impl EmbedPhase {
    fn doc(&self) -> Option<&EmbedDocMeta> {
        match self {
            Self::Loading { doc, .. } | Self::Ready { doc, .. } | Self::Error { doc, .. } => Some(doc),
            Self::Unavailable { .. } | Self::Closed => None,
        }
    }

    fn history_flags(&self) -> (bool, bool) {
        self.doc().map_or((false, false), |d| (d.can_go_back, d.can_go_forward))
    }

    fn next_doc(&self, url: String) -> EmbedDocMeta {
        let (can_go_back, can_go_forward) = self.history_flags();
        EmbedDocMeta { url, title: self.title().to_owned(), can_go_back, can_go_forward }
    }

    pub fn status(&self) -> &'static str {
        match self {
            Self::Unavailable { .. } => "unavailable",
            Self::Loading { .. } => "loading",
            Self::Ready { .. } => "ready",
            Self::Error { .. } => "error",
            Self::Closed => "closed",
        }
    }

    pub fn tab_id(&self) -> Option<u64> {
        match self {
            Self::Loading { tab_id, .. } | Self::Ready { tab_id, .. } => Some(*tab_id),
            Self::Error { tab_id, .. } => *tab_id,
            Self::Unavailable { .. } | Self::Closed => None,
        }
    }

    pub fn url(&self) -> &str {
        if let Some(d) = self.doc() {
            return &d.url;
        }
        match self {
            Self::Unavailable { url, .. } => url,
            _ => "",
        }
    }

    pub fn title(&self) -> &str {
        if let Some(d) = self.doc() {
            return &d.title;
        }
        match self {
            Self::Unavailable { title, .. } => title,
            _ => "",
        }
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Unavailable { reason, .. } => Some(reason),
            Self::Error { error, .. } => Some(error),
            Self::Loading { .. } | Self::Ready { .. } | Self::Closed => None,
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn pending_html(&self) -> Option<(u64, &str)> {
        match self {
            Self::Loading { tab_id, html: HtmlInjection::Pending(html), .. } => Some((*tab_id, html.as_str())),
            _ => None,
        }
    }

    /// Fast read-only equality check against an engine tab snapshot to avoid per-poll clones.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn matches_engine(
        &self,
        url: &str,
        title: &str,
        loading: bool,
        can_go_back: bool,
        can_go_forward: bool,
        error: Option<&str>,
    ) -> bool {
        let title_same = |cur: &str| title.is_empty() || title == "New tab" || title == "about:blank" || cur == title;
        match self {
            Self::Loading { doc, html, .. } => {
                error.is_none()
                    && doc.can_go_back == can_go_back
                    && doc.can_go_forward == can_go_forward
                    && title_same(&doc.title)
                    && if html.is_inline() { url.eq_ignore_ascii_case("about:blank") } else { loading && doc.url == url }
            }
            Self::Ready { doc, inline_html, .. } => {
                let is_inline = inline_html.is_some() && url.eq_ignore_ascii_case("about:blank");
                error.is_none()
                    && !loading
                    && doc.can_go_back == can_go_back
                    && doc.can_go_forward == can_go_forward
                    && title_same(&doc.title)
                    && (is_inline || doc.url == url)
            }
            Self::Error { doc, error: cur_err, .. } => {
                title_same(&doc.title)
                    && (error == Some(cur_err.as_str())
                        || loading
                        || url.eq_ignore_ascii_case("about:blank")
                        || doc.url == url)
            }
            Self::Unavailable { .. } | Self::Closed => true,
        }
    }

    pub fn to_spec(&self) -> spec::EmbedState {
        let (can_go_back, can_go_forward) = self.history_flags();
        spec::EmbedState {
            status: self.status().to_owned(),
            url: self.url().to_owned(),
            title: self.title().to_owned(),
            loading: matches!(self, Self::Loading { .. }),
            can_go_back,
            can_go_forward,
            error: self.error().map(str::to_owned),
        }
    }

    pub fn version_hash(&self) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        self.status().hash(&mut h);
        self.url().hash(&mut h);
        self.title().hash(&mut h);
        self.error().hash(&mut h);
        match self {
            Self::Loading { doc, html, .. } => {
                (doc.can_go_back, doc.can_go_forward, matches!(html, HtmlInjection::Dispatched(_))).hash(&mut h);
            }
            Self::Ready { doc, .. } | Self::Error { doc, .. } => {
                (doc.can_go_back, doc.can_go_forward).hash(&mut h);
            }
            Self::Unavailable { .. } | Self::Closed => {}
        }
        h.finish()
    }
}

/// Engine tab snapshot synced into [`step`] via [`EmbedEvent::EngineSync`].
#[derive(Clone, Debug)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub struct EngineSyncPayload {
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub error: Option<String>,
}

/// Inputs driving [`step`].
#[derive(Clone, Debug)]
pub enum EmbedEvent {
    Navigate(Box<EmbedTarget>),
    NavigateRefused { url: String, error: String },
    Reload,
    Back,
    Forward,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    HtmlInjectionDispatched,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    HtmlInjected,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    HtmlInjectFailed(String),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    EngineSync(Box<EngineSyncPayload>),
    Close,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    EngineClosed,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<EmbedEvent>() <= 56);

/// Side effects emitted by [`step`] for the host to execute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmbedEffect {
    NavigateTab { tab_id: u64, url: String },
    ReloadTab(u64),
    BackTab(u64),
    ForwardTab(u64),
    CloseTab(u64),
    EmitChanged,
}

fn pick_title(existing: &str, engine_title: &str) -> String {
    if !engine_title.is_empty() && engine_title != "New tab" && engine_title != "about:blank" {
        engine_title.to_owned()
    } else {
        existing.to_owned()
    }
}

/// One plugin-owned embed entry.
pub struct EmbedEntry {
    pub plugin_id: Rc<str>,
    pub vm_id: Option<u64>,
    pub phase: EmbedPhase,
    pub background_color: Option<opencode_plugin_spec::ColorSpec>,
    pub injected_css: BTreeMap<String, String>,
    pub pending_messages: VecDeque<String>,
    #[cfg(not(target_arch = "wasm32"))]
    pub synced_ready: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub bridge_wait: BridgeWait,
    #[cfg(not(target_arch = "wasm32"))]
    pub pending_inbound: PendingInbound,
}

/// Maximum inbound `Embeds.Message` payloads retained per embed while unsubscribed (matches the
/// 64-item cap in `BRIDGE_INSTALL_JS`).
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_PENDING_INBOUND_MSGS: usize = 64;
/// Maximum cumulative serialized JSON UTF-8 bytes retained per embed while unsubscribed (1 MiB).
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_PENDING_INBOUND_BYTES: usize = 1024 * 1024;

/// Bounded FIFO buffer for inbound `Embeds.Message` payloads that arrived after the last listener
/// disconnected while a CDP wait was already in flight, evicting oldest entries past 64 messages
/// or 1 MiB.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct PendingInbound {
    items: VecDeque<(usize, Data)>,
    bytes: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl PendingInbound {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn push(&mut self, len: usize, payload: Data) {
        if len > MAX_PENDING_INBOUND_BYTES {
            return;
        }
        while self.items.len() >= MAX_PENDING_INBOUND_MSGS
            || self.bytes.saturating_add(len) > MAX_PENDING_INBOUND_BYTES
        {
            let Some((old_len, _)) = self.items.pop_front() else { break };
            self.bytes = self.bytes.saturating_sub(old_len);
        }
        self.bytes = self.bytes.saturating_add(len);
        self.items.push_back((len, payload));
    }

    pub fn drain_all(&mut self) -> impl Iterator<Item = Data> + '_ {
        self.bytes = 0;
        self.items.drain(..).map(|(_, d)| d)
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.bytes = 0;
    }
}

/// Base backoff delay before retrying a failed, missing, or unexpected empty message wait
/// (doubles per attempt: 250 ms, 500 ms, 1 s, 2 s, 4 s, 8 s, 16 s, capped at 30 s).
#[cfg(not(target_arch = "wasm32"))]
const BRIDGE_WAIT_RETRY_BASE_MS: u64 = 250;
/// Maximum backoff delay while retrying a message wait on a still-`Ready` embed.
#[cfg(not(target_arch = "wasm32"))]
const BRIDGE_WAIT_RETRY_MAX_SECS: u64 = 30;

/// Explicit arming and retry state for an embed's `awaitPromise` `Embeds.Message` CDP wait.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BridgeWait {
    /// Waiting for `sync_ready_embed` to install `window.__opencodeBridge` before arming.
    #[default]
    AwaitingSync,
    /// Eligible to arm `BRIDGE_WAIT_JS` immediately when mounted, `Ready`, and subscribed.
    Ready,
    /// Previous wait failed, missed the bridge, or returned empty while still `Ready`; retry after
    /// `until`.
    Backoff { until: Instant, attempts: u8 },
}

/// Input events driving [`BridgeWait::step`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BridgeWaitEvent {
    Synced,
    Unsynced,
    Messages,
    Failed { now: Instant, still_ready: bool },
}

/// Decision returned by [`BridgeWait::poll`] for a ready, mounted, subscribed embed with no
/// in-flight `PendingEmbedCdpKind::DrainMessages`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BridgeWaitPoll {
    /// Wait for `sync_ready_embed`; do not arm or schedule a timer.
    Idle,
    /// Arm `BRIDGE_WAIT_JS` now (re-installing the bridge first when `reinstall` is true).
    Arm { reinstall: bool },
    /// Retry backoff has not elapsed yet; wake at the given `Instant`.
    WakeAt(Instant),
}

#[cfg(not(target_arch = "wasm32"))]
impl BridgeWait {
    pub fn step(&mut self, event: BridgeWaitEvent) {
        match event {
            BridgeWaitEvent::Synced | BridgeWaitEvent::Messages => *self = Self::Ready,
            BridgeWaitEvent::Unsynced | BridgeWaitEvent::Failed { still_ready: false, .. } => {
                *self = Self::AwaitingSync;
            }
            BridgeWaitEvent::Failed { now, still_ready: true } => {
                let prev = match *self {
                    Self::Backoff { attempts, .. } => attempts,
                    Self::AwaitingSync | Self::Ready => 0,
                };
                let next = prev.saturating_add(1);
                let shift = next.saturating_sub(1).min(7);
                let delay = std::time::Duration::from_millis(BRIDGE_WAIT_RETRY_BASE_MS << shift)
                    .min(std::time::Duration::from_secs(BRIDGE_WAIT_RETRY_MAX_SECS));
                *self = Self::Backoff { until: now + delay, attempts: next };
            }
        }
    }

    pub fn poll(self, now: Instant) -> BridgeWaitPoll {
        match self {
            Self::AwaitingSync => BridgeWaitPoll::Idle,
            Self::Ready => BridgeWaitPoll::Arm { reinstall: false },
            Self::Backoff { until, .. } if now >= until => BridgeWaitPoll::Arm { reinstall: true },
            Self::Backoff { until, .. } => BridgeWaitPoll::WakeAt(until),
        }
    }
}

/// One in-flight `Embeds:EvalAsync`, `CaptureAsync`, HTML injection, or message-wait CDP request.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub struct PendingEmbedCdp {
    pub embed_id: String,
    pub tab_id: u64,
    pub deadline: Instant,
    pub kind: PendingEmbedCdpKind,
}

/// Lifecycle mode of an in-flight [`PendingEmbedCdpKind::DrainMessages`] CDP wait.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrainMode {
    /// Passively awaiting the next message from `window.__opencodeBridge.wait()` with a quiet
    /// 60 s safety deadline to recover from silent tab hibernation or renderer crashes.
    Awaiting,
    /// `BRIDGE_CANCEL_JS` was sent after unsubscribe or the 60 s safety deadline; draining the
    /// final reply (with `EVAL_TIMEOUT`) so any racing message is preserved instead of dropped.
    Cancelling,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub enum PendingEmbedCdpKind {
    Eval(Completer),
    HtmlInject,
    Capture { plugin_id: Rc<str>, vm_id: Option<u64>, done: Completer },
    DrainMessages(DrainMode),
}

/// One inbound `Embeds.Message` payload queued for delivery: `(plugin_id, vm_id, embed_id, payload)`.
pub type InboundEmbedMessage = (Rc<str>, Option<u64>, String, Data);

/// Explicit timer-arming state for embed CDP/bridge poll deadlines so each deadline is scheduled once.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EmbedWake {
    #[default]
    Idle,
    Armed(Instant),
}

#[cfg(not(target_arch = "wasm32"))]
impl EmbedWake {
    pub fn step(&mut self, now: Instant, want: Option<Instant>) -> Option<std::time::Duration> {
        match (*self, want) {
            (_, None) => {
                *self = Self::Idle;
                None
            }
            (Self::Armed(prev), Some(at)) if prev > now && prev <= at => None,
            (_, Some(at)) => {
                let delay = at.saturating_duration_since(now).max(std::time::Duration::from_millis(25));
                *self = Self::Armed(now + delay);
                Some(delay)
            }
        }
    }
}

/// Kernel slot holding every plugin-owned embed for one window (zero fields on `struct App`).
#[derive(Default)]
pub struct PluginEmbeds {
    pub next_id: u64,
    pub next_css_id: Cell<u64>,
    pub entries: BTreeMap<String, EmbedEntry>,
    pub tab_to_embed: FxHashMap<u64, String>,
    pub pending_cdp: FxHashMap<u64, PendingEmbedCdp>,
    pub inbound_messages: Vec<InboundEmbedMessage>,
    /// Active `Embeds.Message` listener counts per `(plugin_id, vm_id)` (zero when disconnected).
    pub message_listeners: RefCell<FxHashMap<(Rc<str>, u64), usize>>,
    /// Embed `tab_id`s rendered by each plugin surface (`"{plugin}:{surface}" -> tab_ids`).
    /// Updated by `EmbedSurfaceGuard` for `window:` auxiliary windows and on `0 <-> 1`
    /// `mounted_counts` transitions for main-window surfaces.
    pub surface_embeds: RefCell<FxHashMap<(Rc<str>, String), Vec<u64>>>,
    /// Active main-window mount refcounts per `(plugin_id, surface, tab_id)` (SipHash `HashMap`
    /// because `surface` is plugin-controlled).
    pub mounted_counts: RefCell<HashMap<(Rc<str>, String, u64), u32>>,
    /// Embed tab that most recently received a click in this window (for IME without clobbering
    /// `BrowserHost::focused_tab`).
    pub focused_embed_tab: Option<u64>,
    #[cfg(not(target_arch = "wasm32"))]
    pub poll_wake: Cell<EmbedWake>,
}

impl PluginEmbeds {
    pub fn alloc_id(&mut self) -> String {
        self.next_id += 1;
        format!("embed-{}", self.next_id)
    }

    pub fn alloc_css_key(&self) -> String {
        let next = self.next_css_id.get().wrapping_add(1).max(1);
        self.next_css_id.set(next);
        format!("css-{next}")
    }

    pub fn is_embed_tab(&self, tab_id: u64) -> bool {
        self.tab_to_embed.contains_key(&tab_id)
    }

    pub fn get_owned(&self, plugin_id: &str, embed_id: &str) -> Option<&EmbedEntry> {
        self.entries.get(embed_id).filter(|e| &*e.plugin_id == plugin_id)
    }

    pub fn get_owned_mut(&mut self, plugin_id: &str, embed_id: &str) -> Option<&mut EmbedEntry> {
        self.entries.get_mut(embed_id).filter(|e| &*e.plugin_id == plugin_id)
    }

    pub fn count_live_for(&self, plugin_id: &str) -> usize {
        self.entries
            .values()
            .filter(|e| &*e.plugin_id == plugin_id && !matches!(e.phase, EmbedPhase::Closed))
            .count()
    }

    /// Records a mounted main-window `ui.embed` instance, syncing `surface_embeds` on `0 -> 1`
    /// and returning `true` when `surface_embeds` changed.
    pub fn note_mounted(&self, plugin: Rc<str>, surface: String, tab_id: u64) -> bool {
        let mut counts = self.mounted_counts.borrow_mut();
        let count = counts.entry((Rc::clone(&plugin), surface.clone(), tab_id)).or_insert(0);
        let was_zero = *count == 0;
        *count = count.saturating_add(1);
        drop(counts);
        if !was_zero {
            return false;
        }
        let mut surfaces = self.surface_embeds.borrow_mut();
        let tabs = surfaces.entry((plugin, surface)).or_default();
        if tabs.contains(&tab_id) {
            return false;
        }
        tabs.push(tab_id);
        true
    }

    /// Releases a mounted main-window `ui.embed` instance, syncing `surface_embeds` on `1 -> 0`
    /// and returning `true` when `surface_embeds` changed.
    pub fn note_unmounted(&self, plugin: &Rc<str>, surface: &str, tab_id: u64) -> bool {
        let count_key = (Rc::clone(plugin), surface.to_owned(), tab_id);
        let removed_last = {
            let mut counts = self.mounted_counts.borrow_mut();
            let Some(count) = counts.get_mut(&count_key) else {
                return false;
            };
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&count_key);
                true
            } else {
                false
            }
        };
        if !removed_last {
            return false;
        }
        let surface_key = (count_key.0, count_key.1);
        let mut surfaces = self.surface_embeds.borrow_mut();
        let Some(tabs) = surfaces.get_mut(&surface_key) else {
            return false;
        };
        let before = tabs.len();
        tabs.retain(|&id| id != tab_id);
        let changed = tabs.len() != before;
        if tabs.is_empty() {
            surfaces.remove(&surface_key);
        }
        changed
    }

    /// Drops all mount refcounts referencing `tab_id`.
    pub fn remove_mounted_tab(&self, tab_id: u64) {
        self.mounted_counts.borrow_mut().retain(|k, _| k.2 != tab_id);
    }

    /// Drops all mount refcounts owned by `plugin`.
    pub fn remove_mounted_plugin(&self, plugin: &str) {
        self.mounted_counts.borrow_mut().retain(|k, _| &*k.0 != plugin);
    }

    /// Drops all mount refcounts for this window.
    pub fn clear_mounted(&self) {
        self.mounted_counts.borrow_mut().clear();
    }
}

/// Per-window kernel state slot for plugin-owned embeds.
pub static EMBEDS: opencode_kernel::Slot<PluginEmbeds> = opencode_kernel::Slot::new();
