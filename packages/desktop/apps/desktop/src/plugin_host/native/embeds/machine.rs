//! Explicit state machine, strict URL policy, and kernel-slot storage for plugin-owned
//! embedded web surfaces (`Embeds` service and `ui.embed`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use base64::Engine as _;
use rune::time::Instant;
use opencode_plugin_runtime::js::map;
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

/// Explicit lifecycle phase for one plugin-owned embedded web surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmbedPhase {
    /// Host build/platform has no live web embed engine (e.g. non-engine build or `wasm32`).
    Unavailable { url: String, title: String, reason: String },
    /// Navigation or inline HTML injection in progress.
    Loading {
        tab_id: u64,
        url: String,
        title: String,
        pending_html: Option<String>,
        html_injected: bool,
        can_go_back: bool,
        can_go_forward: bool,
    },
    /// Document loaded and interactive.
    Ready {
        tab_id: u64,
        url: String,
        title: String,
        inline_html: Option<String>,
        can_go_back: bool,
        can_go_forward: bool,
    },
    /// Last navigation was refused by URL policy or failed to load.
    Error {
        tab_id: Option<u64>,
        url: String,
        title: String,
        error: String,
        can_go_back: bool,
        can_go_forward: bool,
    },
    /// Closed by the plugin, engine teardown, or plugin dispose/reload.
    Closed,
}

impl EmbedPhase {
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
        match self {
            Self::Unavailable { url, .. }
            | Self::Loading { url, .. }
            | Self::Ready { url, .. }
            | Self::Error { url, .. } => url,
            Self::Closed => "",
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Self::Unavailable { title, .. }
            | Self::Loading { title, .. }
            | Self::Ready { title, .. }
            | Self::Error { title, .. } => title,
            Self::Closed => "",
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
            Self::Loading { tab_id, pending_html: Some(html), html_injected: false, .. } => {
                Some((*tab_id, html.as_str()))
            }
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
            Self::Loading { url: u, title: t, pending_html, can_go_back: b, can_go_forward: f, .. } => {
                error.is_none()
                    && *b == can_go_back
                    && *f == can_go_forward
                    && title_same(t)
                    && if pending_html.is_some() { url.eq_ignore_ascii_case("about:blank") } else { loading && u == url }
            }
            Self::Ready { url: u, title: t, inline_html, can_go_back: b, can_go_forward: f, .. } => {
                let is_inline = inline_html.is_some() && url.eq_ignore_ascii_case("about:blank");
                error.is_none()
                    && !loading
                    && *b == can_go_back
                    && *f == can_go_forward
                    && title_same(t)
                    && (is_inline || u == url)
            }
            Self::Error { url: cur_url, title: t, error: cur_err, .. } => {
                title_same(t)
                    && (error == Some(cur_err.as_str())
                        || loading
                        || url.eq_ignore_ascii_case("about:blank")
                        || cur_url == url)
            }
            Self::Unavailable { .. } | Self::Closed => true,
        }
    }

    pub fn to_data(&self) -> Data {
        let (loading, back, fwd, err) = match self {
            Self::Unavailable { reason, .. } => (false, false, false, Some(reason.as_str())),
            Self::Loading { can_go_back, can_go_forward, .. } => (true, *can_go_back, *can_go_forward, None),
            Self::Ready { can_go_back, can_go_forward, .. } => (false, *can_go_back, *can_go_forward, None),
            Self::Error { error, can_go_back, can_go_forward, .. } => {
                (false, *can_go_back, *can_go_forward, Some(error.as_str()))
            }
            Self::Closed => (false, false, false, None),
        };
        map([
            ("status", Data::String(self.status().to_owned())),
            ("url", Data::String(self.url().to_owned())),
            ("title", Data::String(self.title().to_owned())),
            ("loading", Data::Bool(loading)),
            ("canGoBack", Data::Bool(back)),
            ("canGoForward", Data::Bool(fwd)),
            ("error", err.map_or(Data::Nil, |e| Data::String(e.to_owned()))),
        ])
    }

    pub fn version_hash(&self) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        self.status().hash(&mut h);
        self.url().hash(&mut h);
        self.title().hash(&mut h);
        self.error().hash(&mut h);
        match self {
            Self::Loading { can_go_back, can_go_forward, html_injected, .. } => {
                (*can_go_back, *can_go_forward, *html_injected).hash(&mut h);
            }
            Self::Ready { can_go_back, can_go_forward, .. }
            | Self::Error { can_go_back, can_go_forward, .. } => {
                (*can_go_back, *can_go_forward).hash(&mut h);
            }
            Self::Unavailable { .. } | Self::Closed => {}
        }
        h.finish()
    }
}

/// Inputs driving [`step`].
#[derive(Clone, Debug)]
pub enum EmbedEvent {
    Navigate(EmbedTarget),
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
    EngineSync {
        url: String,
        title: String,
        loading: bool,
        can_go_back: bool,
        can_go_forward: bool,
        error: Option<String>,
    },
    Close,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    EngineClosed,
}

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
            let prev_title = phase.title().to_owned();
            let (back, fwd) = history_flags(phase);
            match target {
                EmbedTarget::Url(url) => {
                    *phase = EmbedPhase::Loading {
                        tab_id,
                        url: url.clone(),
                        title: prev_title,
                        pending_html: None,
                        html_injected: false,
                        can_go_back: back,
                        can_go_forward: fwd,
                    };
                    effects.push(EmbedEffect::NavigateTab { tab_id, url });
                    effects.push(EmbedEffect::EmitChanged);
                }
                EmbedTarget::Html { display_url, html } => {
                    *phase = EmbedPhase::Loading {
                        tab_id,
                        url: display_url,
                        title: prev_title,
                        pending_html: Some(html),
                        html_injected: false,
                        can_go_back: back,
                        can_go_forward: fwd,
                    };
                    effects.push(EmbedEffect::NavigateTab { tab_id, url: "about:blank".to_owned() });
                    effects.push(EmbedEffect::EmitChanged);
                }
            }
        }
        EmbedEvent::NavigateRefused { url, error } => {
            if matches!(phase, EmbedPhase::Closed | EmbedPhase::Unavailable { .. }) {
                return effects;
            }
            let tab_id = phase.tab_id();
            let title = phase.title().to_owned();
            let (back, fwd) = history_flags(phase);
            *phase = EmbedPhase::Error {
                tab_id,
                url,
                title,
                error,
                can_go_back: back,
                can_go_forward: fwd,
            };
            if let Some(tab_id) = tab_id {
                effects.push(EmbedEffect::NavigateTab { tab_id, url: "about:blank".to_owned() });
            }
            effects.push(EmbedEffect::EmitChanged);
        }
        EmbedEvent::Reload => match phase {
            EmbedPhase::Ready { tab_id, url, title, inline_html, can_go_back, can_go_forward } => {
                let tid = *tab_id;
                if let Some(html) = inline_html.clone() {
                    // Navigate back to a fresh `about:blank` realm before re-injecting inline HTML
                    // so top-level `let`/`const` declarations never collide and disconnected
                    // sidecars wait cleanly for readiness.
                    *phase = EmbedPhase::Loading {
                        tab_id: tid,
                        url: url.clone(),
                        title: title.clone(),
                        pending_html: Some(html),
                        html_injected: false,
                        can_go_back: *can_go_back,
                        can_go_forward: *can_go_forward,
                    };
                    effects.push(EmbedEffect::NavigateTab { tab_id: tid, url: "about:blank".to_owned() });
                } else {
                    *phase = EmbedPhase::Loading {
                        tab_id: tid,
                        url: url.clone(),
                        title: title.clone(),
                        pending_html: None,
                        html_injected: false,
                        can_go_back: *can_go_back,
                        can_go_forward: *can_go_forward,
                    };
                    effects.push(EmbedEffect::ReloadTab(tid));
                }
                effects.push(EmbedEffect::EmitChanged);
            }
            EmbedPhase::Loading { tab_id, .. } => {
                effects.push(EmbedEffect::ReloadTab(*tab_id));
            }
            EmbedPhase::Error { tab_id: Some(tid), .. } => {
                effects.push(EmbedEffect::ReloadTab(*tid));
            }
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
            if let EmbedPhase::Loading { html_injected, .. } = phase {
                *html_injected = true;
            }
        }
        EmbedEvent::HtmlInjected => {
            if let EmbedPhase::Loading {
                tab_id,
                url,
                title,
                pending_html,
                can_go_back,
                can_go_forward,
                ..
            } = phase
            {
                *phase = EmbedPhase::Ready {
                    tab_id: *tab_id,
                    url: url.clone(),
                    title: title.clone(),
                    inline_html: pending_html.clone(),
                    can_go_back: *can_go_back,
                    can_go_forward: *can_go_forward,
                };
                effects.push(EmbedEffect::EmitChanged);
            }
        }
        EmbedEvent::HtmlInjectFailed(error) => {
            let tab_id = phase.tab_id();
            let url = phase.url().to_owned();
            let title = phase.title().to_owned();
            let (back, fwd) = history_flags(phase);
            *phase = EmbedPhase::Error { tab_id, url, title, error, can_go_back: back, can_go_forward: fwd };
            effects.push(EmbedEffect::EmitChanged);
        }
        EmbedEvent::EngineSync { url, title, loading, can_go_back, can_go_forward, error } => {
            // Enforce embed URL policy on engine-reported navigations too (redirects, meta
            // refresh, `location.href`, or link clicks to disallowed non-loopback http:// or
            // banned schemes are reset to `about:blank` and reported as `Error`).
            let is_inline_blank = matches!(
                phase,
                EmbedPhase::Loading { pending_html: Some(_), .. } | EmbedPhase::Ready { inline_html: Some(_), .. }
            ) && url.eq_ignore_ascii_case("about:blank");
            let already_errored_url = matches!(phase, EmbedPhase::Error { url: cur_url, .. } if *cur_url == url);
            if !already_errored_url && !is_inline_blank && !url.is_empty() && !url.eq_ignore_ascii_case("about:blank") {
                let disallowed = match validate_embed_url(&url) {
                    Ok(EmbedTarget::Url(_)) => None,
                    Ok(EmbedTarget::Html { .. }) => Some("Embedded page cannot redirect to data: URLs.".to_owned()),
                    Err(reason) => Some(reason),
                };
                if let Some(reason) = disallowed
                    && let Some(tid) = phase.tab_id()
                {
                    let cur_title = pick_title(phase.title(), &title);
                    *phase = EmbedPhase::Error {
                        tab_id: Some(tid),
                        url,
                        title: cur_title,
                        error: reason,
                        can_go_back,
                        can_go_forward,
                    };
                    effects.push(EmbedEffect::NavigateTab { tab_id: tid, url: "about:blank".to_owned() });
                    effects.push(EmbedEffect::EmitChanged);
                    return effects;
                }
            }
            let before = phase.version_hash();
            match phase {
                EmbedPhase::Loading {
                    tab_id,
                    url: cur_url,
                    title: cur_title,
                    pending_html,
                    can_go_back: b,
                    can_go_forward: f,
                    ..
                } => {
                    let tid = *tab_id;
                    let is_inline = pending_html.is_some();
                    if let Some(err) = error {
                        *phase = EmbedPhase::Error {
                            tab_id: Some(tid),
                            url: if is_inline { cur_url.clone() } else { url },
                            title: pick_title(cur_title, &title),
                            error: err,
                            can_go_back,
                            can_go_forward,
                        };
                    } else if is_inline {
                        *cur_title = pick_title(cur_title, &title);
                        *b = can_go_back;
                        *f = can_go_forward;
                    } else if !loading {
                        *phase = EmbedPhase::Ready {
                            tab_id: tid,
                            url,
                            title: pick_title(cur_title, &title),
                            inline_html: None,
                            can_go_back,
                            can_go_forward,
                        };
                    } else {
                        *cur_url = url;
                        *cur_title = pick_title(cur_title, &title);
                        *b = can_go_back;
                        *f = can_go_forward;
                    }
                }
                EmbedPhase::Ready {
                    tab_id,
                    url: cur_url,
                    title: cur_title,
                    inline_html,
                    can_go_back: b,
                    can_go_forward: f,
                } => {
                    let tid = *tab_id;
                    let is_inline = inline_html.is_some() && url.eq_ignore_ascii_case("about:blank");
                    if let Some(err) = error {
                        *phase = EmbedPhase::Error {
                            tab_id: Some(tid),
                            url: if is_inline { cur_url.clone() } else { url },
                            title: pick_title(cur_title, &title),
                            error: err,
                            can_go_back,
                            can_go_forward,
                        };
                    } else if loading && !is_inline {
                        *phase = EmbedPhase::Loading {
                            tab_id: tid,
                            url,
                            title: pick_title(cur_title, &title),
                            pending_html: None,
                            html_injected: false,
                            can_go_back,
                            can_go_forward,
                        };
                    } else {
                        if !is_inline {
                            *cur_url = url;
                            *inline_html = None;
                        }
                        *cur_title = pick_title(cur_title, &title);
                        *b = can_go_back;
                        *f = can_go_forward;
                    }
                }
                EmbedPhase::Error { tab_id: Some(tid), url: cur_url, title: cur_title, .. } => {
                    if error.is_none() && !loading && !url.eq_ignore_ascii_case("about:blank") && *cur_url != url {
                        *phase = EmbedPhase::Ready {
                            tab_id: *tid,
                            url,
                            title: pick_title(cur_title, &title),
                            inline_html: None,
                            can_go_back,
                            can_go_forward,
                        };
                    } else if !title.is_empty() && title != "New tab" {
                        *cur_title = title;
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

fn history_flags(phase: &EmbedPhase) -> (bool, bool) {
    match phase {
        EmbedPhase::Loading { can_go_back, can_go_forward, .. }
        | EmbedPhase::Ready { can_go_back, can_go_forward, .. }
        | EmbedPhase::Error { can_go_back, can_go_forward, .. } => (*can_go_back, *can_go_forward),
        EmbedPhase::Unavailable { .. } | EmbedPhase::Closed => (false, false),
    }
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
    let is_html = parts.first().is_some_and(|mime| mime.eq_ignore_ascii_case("text/html"));
    if !is_html {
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
    pub pending_messages: Vec<String>,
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
    pub tab_to_embed: HashMap<u64, String>,
    pub pending_cdp: HashMap<u64, PendingEmbedCdp>,
    pub inbound_messages: Vec<InboundEmbedMessage>,
    /// Active `Embeds.Message` listener counts per `(plugin_id, vm_id)` (zero when disconnected).
    pub message_listeners: RefCell<HashMap<(Rc<str>, u64), usize>>,
    /// Embed `tab_id`s rendered by each plugin surface (`"{plugin}:{surface}" -> tab_ids`),
    /// updated only when the render script executes (not on memo hits).
    pub surface_embeds: RefCell<HashMap<(Rc<str>, String), Vec<u64>>>,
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
