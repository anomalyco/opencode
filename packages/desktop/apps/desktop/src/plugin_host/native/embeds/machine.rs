//! Explicit state machine, strict URL policy, and kernel-slot storage for plugin-owned
//! embedded web surfaces (`Embeds` service and `ui.embed`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rustc_hash::FxHashMap;

use base64::Engine as _;
use opencode_plugin_spec as spec;
use rune::time::Instant;
use rune_psychoscript::{Completer, Data};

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

/// Pure transition function for [`EmbedPhase`].
pub fn step(phase: &mut EmbedPhase, event: EmbedEvent) -> Vec<EmbedEffect> {
    let mut effects = Vec::new();
    match event {
        EmbedEvent::Navigate(target) => {
            let Some(tab_id) = phase.tab_id() else {
                if let EmbedPhase::Unavailable { url, .. } = phase {
                    *url = target.display_url().to_owned();
                    effects.push(EmbedEffect::EmitChanged);
                }
                return effects;
            };
            let (doc, html, nav_url) = match *target {
                EmbedTarget::Url(url) => (phase.next_doc(url.clone()), HtmlInjection::None, url),
                EmbedTarget::Html { display_url, html } => {
                    (phase.next_doc(display_url), HtmlInjection::Pending(html), "about:blank".to_owned())
                }
            };
            *phase = EmbedPhase::Loading { tab_id, doc, html };
            effects.push(EmbedEffect::NavigateTab { tab_id, url: nav_url });
            effects.push(EmbedEffect::EmitChanged);
        }
        EmbedEvent::NavigateRefused { url, error } => {
            if matches!(phase, EmbedPhase::Closed | EmbedPhase::Unavailable { .. }) {
                return effects;
            }
            let tab_id = phase.tab_id();
            let doc = phase.next_doc(url);
            *phase = EmbedPhase::Error { tab_id, doc, error };
            if let Some(tab_id) = tab_id {
                effects.push(EmbedEffect::NavigateTab { tab_id, url: "about:blank".to_owned() });
            }
            effects.push(EmbedEffect::EmitChanged);
        }
        EmbedEvent::Reload => match phase {
            EmbedPhase::Ready { tab_id, doc, inline_html } => {
                // Navigate back to a fresh `about:blank` realm before re-injecting inline HTML
                // so top-level `let`/`const` declarations never collide and disconnected
                // sidecars wait cleanly for readiness.
                let (tid, doc, html) = (*tab_id, std::mem::take(doc), HtmlInjection::from_inline(inline_html.take()));
                effects.push(if html.is_inline() {
                    EmbedEffect::NavigateTab { tab_id: tid, url: "about:blank".to_owned() }
                } else {
                    EmbedEffect::ReloadTab(tid)
                });
                *phase = EmbedPhase::Loading { tab_id: tid, doc, html };
                effects.push(EmbedEffect::EmitChanged);
            }
            EmbedPhase::Loading { tab_id, .. } => effects.push(EmbedEffect::ReloadTab(*tab_id)),
            EmbedPhase::Error { tab_id: Some(tid), .. } => effects.push(EmbedEffect::ReloadTab(*tid)),
            EmbedPhase::Unavailable { .. } | EmbedPhase::Error { tab_id: None, .. } | EmbedPhase::Closed => {}
        },
        EmbedEvent::Back => {
            if let Some(tid) = phase.tab_id() {
                effects.push(EmbedEffect::BackTab(tid));
            }
        }
        EmbedEvent::Forward => {
            if let Some(tid) = phase.tab_id() {
                effects.push(EmbedEffect::ForwardTab(tid));
            }
        }
        EmbedEvent::HtmlInjectionDispatched => {
            if let EmbedPhase::Loading { html, .. } = phase {
                html.mark_dispatched();
            }
        }
        EmbedEvent::HtmlInjected => {
            if let EmbedPhase::Loading { tab_id, doc, html } = phase {
                let tid = *tab_id;
                let doc = std::mem::take(doc);
                let inline_html = std::mem::replace(html, HtmlInjection::None).into_html();
                *phase = EmbedPhase::Ready { tab_id: tid, doc, inline_html };
                effects.push(EmbedEffect::EmitChanged);
            }
        }
        EmbedEvent::HtmlInjectFailed(error) => {
            let tab_id = phase.tab_id();
            let doc = phase.next_doc(phase.url().to_owned());
            *phase = EmbedPhase::Error { tab_id, doc, error };
            effects.push(EmbedEffect::EmitChanged);
        }
        EmbedEvent::EngineSync(sync) => {
            let EngineSyncPayload { url, title, loading, can_go_back, can_go_forward, error } = *sync;
            // Enforce embed URL policy on engine-reported navigations too (redirects, meta
            // refresh, `location.href`, or link clicks to disallowed non-loopback http:// or
            // banned schemes are reset to `about:blank` and reported as `Error`).
            let is_inline_blank = (matches!(phase, EmbedPhase::Loading { html, .. } if html.is_inline())
                || matches!(phase, EmbedPhase::Ready { inline_html: Some(_), .. }))
                && url.eq_ignore_ascii_case("about:blank");
            let already_errored_url = matches!(phase, EmbedPhase::Error { doc, .. } if doc.url == url);
            if !already_errored_url && !is_inline_blank && !url.is_empty() && !url.eq_ignore_ascii_case("about:blank") {
                let disallowed = match validate_embed_url(&url) {
                    Ok(EmbedTarget::Url(_)) => None,
                    Ok(EmbedTarget::Html { .. }) => Some("Embedded page cannot redirect to data: URLs.".to_owned()),
                    Err(reason) => Some(reason),
                };
                if let Some(reason) = disallowed
                    && let Some(tid) = phase.tab_id()
                {
                    let doc = EmbedDocMeta {
                        url,
                        title: pick_title(phase.title(), &title),
                        can_go_back,
                        can_go_forward,
                    };
                    *phase = EmbedPhase::Error { tab_id: Some(tid), doc, error: reason };
                    effects.push(EmbedEffect::NavigateTab { tab_id: tid, url: "about:blank".to_owned() });
                    effects.push(EmbedEffect::EmitChanged);
                    return effects;
                }
            }
            let before = phase.version_hash();
            match phase {
                EmbedPhase::Loading { tab_id, doc, html } => {
                    let (tid, is_inline) = (*tab_id, html.is_inline());
                    if let Some(err) = error {
                        doc.update((!is_inline).then_some(url), &title, can_go_back, can_go_forward);
                        let doc = std::mem::take(doc);
                        *phase = EmbedPhase::Error { tab_id: Some(tid), doc, error: err };
                    } else if is_inline {
                        doc.update(None, &title, can_go_back, can_go_forward);
                    } else if !loading {
                        doc.update(Some(url), &title, can_go_back, can_go_forward);
                        let doc = std::mem::take(doc);
                        *phase = EmbedPhase::Ready { tab_id: tid, doc, inline_html: None };
                    } else {
                        doc.update(Some(url), &title, can_go_back, can_go_forward);
                    }
                }
                EmbedPhase::Ready { tab_id, doc, inline_html } => {
                    let tid = *tab_id;
                    let is_inline = inline_html.is_some() && url.eq_ignore_ascii_case("about:blank");
                    if let Some(err) = error {
                        doc.update((!is_inline).then_some(url), &title, can_go_back, can_go_forward);
                        let doc = std::mem::take(doc);
                        *phase = EmbedPhase::Error { tab_id: Some(tid), doc, error: err };
                    } else if loading && !is_inline {
                        doc.update(Some(url), &title, can_go_back, can_go_forward);
                        let doc = std::mem::take(doc);
                        *phase = EmbedPhase::Loading { tab_id: tid, doc, html: HtmlInjection::None };
                    } else {
                        if !is_inline {
                            *inline_html = None;
                        }
                        doc.update((!is_inline).then_some(url), &title, can_go_back, can_go_forward);
                    }
                }
                EmbedPhase::Error { tab_id: Some(tid), doc, .. } => {
                    let tid = *tid;
                    if error.is_none() && !loading && !url.eq_ignore_ascii_case("about:blank") && doc.url != url {
                        doc.update(Some(url), &title, can_go_back, can_go_forward);
                        let doc = std::mem::take(doc);
                        *phase = EmbedPhase::Ready { tab_id: tid, doc, inline_html: None };
                    } else if !title.is_empty() && title != "New tab" {
                        doc.title = title;
                    }
                }
                EmbedPhase::Unavailable { .. } | EmbedPhase::Error { tab_id: None, .. } | EmbedPhase::Closed => {}
            }
            if phase.version_hash() != before {
                effects.push(EmbedEffect::EmitChanged);
            }
        }
        EmbedEvent::Close => {
            if matches!(phase, EmbedPhase::Closed) {
                return effects;
            }
            if let Some(tid) = phase.tab_id() {
                effects.push(EmbedEffect::CloseTab(tid));
            }
            *phase = EmbedPhase::Closed;
            effects.push(EmbedEffect::EmitChanged);
        }
        EmbedEvent::EngineClosed => {
            if !matches!(phase, EmbedPhase::Closed) {
                *phase = EmbedPhase::Closed;
                effects.push(EmbedEffect::EmitChanged);
            }
        }
    }
    effects
}

fn pick_title(existing: &str, engine_title: &str) -> String {
    if !engine_title.is_empty() && engine_title != "New tab" && engine_title != "about:blank" {
        engine_title.to_owned()
    } else {
        existing.to_owned()
    }
}

/// Validates an inline HTML document for `Embeds:CreateAsync({ html = ... })`.
pub fn validate_inline_html(html: &str) -> Result<EmbedTarget, String> {
    if html.len() > MAX_INLINE_HTML_BYTES {
        return Err(format!("Inline HTML exceeds maximum size of {MAX_INLINE_HTML_BYTES} bytes"));
    }
    Ok(EmbedTarget::Html { display_url: "about:srcdoc".to_owned(), html: html.to_owned() })
}

/// Enforces `browser-policy` URL safety for plugin embeds.
pub fn validate_embed_url(raw: &str) -> Result<EmbedTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(EmbedTarget::Url("about:blank".to_owned()));
    }
    if let Some(html) = parse_data_html(trimmed)? {
        return Ok(EmbedTarget::Html { display_url: "data:text/html".to_owned(), html });
    }
    if browser_policy::is_file_scheme(trimmed) {
        return Err("Embeds cannot load file:// URLs.".to_owned());
    }
    if browser_policy::is_http_with_credentials(trimmed) {
        return Err("Embeds do not allow URLs with embedded credentials.".to_owned());
    }
    let Some(origin) = browser_policy::destination_origin(trimmed) else {
        return Err(
            "Embed URLs must use https://, loopback http:// (localhost / 127.0.0.1), about:blank, or data:text/html."
                .to_owned(),
        );
    };
    if origin.starts_with("https://") {
        return Ok(EmbedTarget::Url(trimmed.to_owned()));
    }
    if let Some(authority) = origin.strip_prefix("http://") {
        let host = if let Some(rest) = authority.strip_prefix('[') {
            rest.split(']').next().unwrap_or("")
        } else {
            authority.split(':').next().unwrap_or("")
        };
        if browser_policy::loopback_host(host) {
            return Ok(EmbedTarget::Url(trimmed.to_owned()));
        }
        return Err(
            "Plain http:// embed URLs are only permitted for localhost / 127.0.0.1 loopback hosts; use https://."
                .to_owned(),
        );
    }
    Err("Unsupported embed URL scheme.".to_owned())
}

fn parse_data_html(trimmed: &str) -> Result<Option<String>, String> {
    if trimmed.len() < 5 || !trimmed.as_bytes()[..5].eq_ignore_ascii_case(b"data:") {
        return Ok(None);
    }
    let Some((meta, payload)) = trimmed[5..].split_once(',') else {
        return Err("Malformed data:text/html URL.".to_owned());
    };
    let parts: Vec<&str> = meta.split(';').map(str::trim).filter(|p| !p.is_empty()).collect();
    if !parts.first().is_some_and(|mime| mime.eq_ignore_ascii_case("text/html")) {
        return Err("Only data:text/html data URLs are allowed in embeds.".to_owned());
    }
    let is_base64 = parts.iter().skip(1).any(|p| p.eq_ignore_ascii_case("base64"));
    let decoded = if is_base64 {
        let compact: String = payload.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        if compact.len() > MAX_INLINE_HTML_BYTES * 2 {
            return Err("data:text/html payload exceeds maximum size.".to_owned());
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(compact.as_bytes())
            .map_err(|e| format!("Invalid base64 in data:text/html URL: {e}"))?;
        String::from_utf8(bytes).map_err(|_| "data:text/html payload must be valid UTF-8.".to_owned())?
    } else {
        if payload.len() > MAX_INLINE_HTML_BYTES * 3 {
            return Err("data:text/html payload exceeds maximum size.".to_owned());
        }
        percent_decode_utf8(payload)?
    };
    if decoded.len() > MAX_INLINE_HTML_BYTES {
        return Err(format!("data:text/html payload exceeds maximum size of {MAX_INLINE_HTML_BYTES} bytes"));
    }
    Ok(Some(decoded))
}

fn percent_decode_utf8(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).map_err(|_| "data:text/html payload must be valid UTF-8.".to_owned())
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
    pub next_msg_poll: Option<Instant>,
}

/// One in-flight `Embeds:EvalAsync`, `CaptureAsync`, HTML injection, or message-drain CDP request.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub struct PendingEmbedCdp {
    pub embed_id: String,
    pub tab_id: u64,
    pub deadline: Instant,
    pub kind: PendingEmbedCdpKind,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub enum PendingEmbedCdpKind {
    Eval(Completer),
    HtmlInject,
    Capture { plugin_id: Rc<str>, vm_id: Option<u64>, done: Completer },
    DrainMessages,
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
    /// Embed `tab_id`s rendered by each plugin surface (`"{plugin}:{surface}" -> tab_ids`),
    /// updated only when the render script executes (not on memo hits).
    pub surface_embeds: RefCell<FxHashMap<(Rc<str>, String), Vec<u64>>>,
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
}

/// Per-window kernel state slot for plugin-owned embeds.
pub static EMBEDS: opencode_kernel::Slot<PluginEmbeds> = opencode_kernel::Slot::new();
