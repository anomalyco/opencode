//! A page's notifications reach the person through the app's own system notifications, as
//! official's Electron shows them (its `Notification` is the system's, under the app's name).
//!
//! The engine's own Chromium shows nothing a person sees: it has no Start-menu identity on
//! Windows and no notification rights on macOS, so `new Notification()` fired `show` and vanished.
//! The page's `Notification` and `ServiceWorkerRegistration.showNotification` therefore go through
//! CEF's native renderer V8 bridge (`helper.rs` + `SidecarTabClient::on_process_message_received`)
//! once Chromium's own permission for the site is `granted`; the engine sends them to the app as
//! extension-style toasts under `page:<tab id>`, and a toast's click or close comes back via a
//! targeted `CefProcessMessage` to the originating frame.
//!
//! Using CEF's native renderer bridge instead of CDP keeps ordinary human tabs free of always-on
//! `Runtime.enable`, `Target.setAutoAttach`, and `globalThis` bindings (#2430).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use cef::{
    Browser, CefString, CefStringUserfree, ImplBrowser, ImplFrame, ImplListValue,
    ImplProcessMessage, sys,
};

use crate::output::Output;
use crate::wire::EngineMsg;

const MAX_TRACKED: usize = 64;
const MAX_SANDBOXED_FRAMES: usize = 32;
pub(crate) const MAX_TITLE: usize = 256;
pub(crate) const MAX_BODY: usize = 1024;

/// Decodes at most `max_chars` Unicode scalar values directly from a `CefStringUserfree` without
/// copying the full underlying UTF-16 buffer (bounding IPC allocations before they happen).
pub(crate) fn decode_bounded_cef_string(raw: &CefStringUserfree, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let Some(raw_ref) = Option::<&sys::_cef_string_utf16_t>::from(raw) else {
        return String::new();
    };
    let borrowed = CefString::from(std::ptr::from_ref(raw_ref));
    let Some(units) = borrowed.as_slice() else {
        return String::new();
    };
    let prefix = &units[..units.len().min(max_chars.saturating_mul(2))];
    let mut out = String::with_capacity(prefix.len().min(max_chars));
    for ch in char::decode_utf16(prefix.iter().copied()).take(max_chars) {
        out.push(ch.unwrap_or(char::REPLACEMENT_CHARACTER));
    }
    out
}

/// Compares a `CefStringUserfree` against a short ASCII literal without heap allocation,
/// failing immediately in O(1) when the UTF-16 code-unit length does not match.
pub(crate) fn cef_string_eq_ascii(raw: &CefStringUserfree, expected: &str) -> bool {
    let Some(raw_ref) = Option::<&sys::_cef_string_utf16_t>::from(raw) else {
        return false;
    };
    let borrowed = CefString::from(std::ptr::from_ref(raw_ref));
    let Some(units) = borrowed.as_slice() else {
        return false;
    };
    units.len() == expected.len()
        && units.iter().copied().zip(expected.bytes()).all(|(u, b)| u == u16::from(b))
}

/// Returns `true` when any policy in a `Content-Security-Policy` header value enforces a
/// `sandbox` directive without `allow-same-origin` (giving the document an opaque `"null"`
/// origin even when its URL is `https://...`).
pub(crate) fn csp_sandboxes_origin(header_value: &str) -> bool {
    for policy in header_value.split(',') {
        for directive in policy.split(';') {
            let mut tokens = directive.split_ascii_whitespace();
            let Some(name) = tokens.next() else { continue };
            if name.eq_ignore_ascii_case("sandbox") {
                if !tokens.any(|t| t.eq_ignore_ascii_case("allow-same-origin")) {
                    return true;
                }
                break;
            }
        }
    }
    false
}

fn normalize_doc_url(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

fn truncate_chars(mut s: String, max_chars: usize) -> String {
    if let Some((idx, _)) = s.char_indices().nth(max_chars) {
        s.truncate(idx);
    }
    s
}

pub(crate) const MSG_NOTIF: &str = "opencode.notif";
pub(crate) const MSG_NOTIF_EVENT: &str = "opencode.notif_event";
pub(crate) const NOTIF_OP_SHOW: i32 = 0;
pub(crate) const NOTIF_OP_CLOSE: i32 = 1;

#[derive(Clone, PartialEq, Eq)]
struct PageNotifKey {
    frame_id: String,
    ctx_gen: i32,
    page_id: i32,
}

struct CommittedDoc {
    frame_id: String,
    origin: String,
    url: String,
    unsandboxed: bool,
}

struct PendingResponse {
    nav_gen: u64,
    frame_id: String,
    url: String,
    unsandboxed: bool,
}

#[derive(Default)]
struct State {
    shown: Vec<(String, PageNotifKey)>,
    nav_gen: u64,
    active_request_id: Option<u64>,
    pending: Option<PendingResponse>,
    committed: Option<CommittedDoc>,
    sandboxed_frames: Vec<String>,
}

pub struct TabNotificationGate {
    next_notif: AtomicU64,
    state: Mutex<State>,
}

impl TabNotificationGate {
    pub fn new() -> Self {
        Self {
            next_notif: AtomicU64::new(0),
            state: Mutex::new(State::default()),
        }
    }

    fn take_pending(state: &mut State, frame_id: &str, key: &str) -> Option<bool> {
        let pending = state.pending.take()?;
        if frame_id.is_empty() || key.is_empty() {
            return None;
        }
        (pending.nav_gen == state.nav_gen
            && pending.frame_id == frame_id
            && pending.url == key)
            .then_some(pending.unsandboxed)
    }

    pub fn on_main_before_browse(&self, is_redirect: bool) {
        let mut state = self.state.lock().unwrap();
        state.pending = None;
        if !is_redirect {
            state.active_request_id = None;
            state.nav_gen = state.nav_gen.wrapping_add(1);
        }
    }

    pub fn on_main_resource_request(&self, request_id: u64) -> u64 {
        let mut state = self.state.lock().unwrap();
        if request_id == 0 || state.active_request_id != Some(request_id) {
            state.pending = None;
            state.nav_gen = state.nav_gen.wrapping_add(1);
            state.active_request_id = (request_id != 0).then_some(request_id);
        }
        state.nav_gen
    }

    pub fn record_main_response(
        &self,
        nav_gen: u64,
        request_id: u64,
        frame_id: &str,
        url: &str,
        unsandboxed: bool,
    ) {
        if frame_id.is_empty() {
            return;
        }
        let Some(origin) = browser_policy::destination_origin(url) else {
            return;
        };
        if !crate::prompts::is_secure_origin(&origin) {
            return;
        }
        let key = normalize_doc_url(url);
        if key.is_empty() {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if nav_gen != state.nav_gen
            || request_id == 0
            || state.active_request_id != Some(request_id)
        {
            return;
        }
        state.pending = Some(PendingResponse {
            nav_gen,
            frame_id: frame_id.to_owned(),
            url: key.to_owned(),
            unsandboxed,
        });
    }

    /// Confirms the committed main-frame navigation and promotes the matching pending CSP sandbox
    /// decision from `on_resource_response`. Fails closed when no matching response was recorded.
    pub fn on_main_load_start(&self, frame_id: &str, url: &str) {
        let key = normalize_doc_url(url);
        let origin = browser_policy::destination_origin(url)
            .filter(|o| crate::prompts::is_secure_origin(o));
        let mut state = self.state.lock().unwrap();
        let pending = Self::take_pending(&mut state, frame_id, key);
        state.active_request_id = None;
        state.nav_gen = state.nav_gen.wrapping_add(1);
        if !frame_id.is_empty() {
            match pending {
                Some(false) => {
                    if !state.sandboxed_frames.iter().any(|id| id == frame_id) {
                        if state.sandboxed_frames.len() >= MAX_SANDBOXED_FRAMES {
                            state.sandboxed_frames.remove(0);
                        }
                        state.sandboxed_frames.push(frame_id.to_owned());
                    }
                }
                Some(true) => state.sandboxed_frames.retain(|id| id != frame_id),
                None => {}
            }
        }
        state.committed = match (origin, pending) {
            (Some(origin), Some(unsandboxed)) if !frame_id.is_empty() => Some(CommittedDoc {
                frame_id: frame_id.to_owned(),
                origin,
                url: key.to_owned(),
                unsandboxed,
            }),
            _ => None,
        };
    }

    pub fn on_main_load_end(&self) {
        self.state.lock().unwrap().pending = None;
    }

    /// Tracks same-document URL changes (`history.pushState` / `replaceState`) on an already
    /// committed document without ever promoting a pending CSP response before `on_main_load_start`
    /// confirms commit. Clears committed state on any pending cross-document response for `url` or
    /// frame/origin mismatch.
    pub fn on_main_address_change(&self, frame_id: &str, url: &str) {
        let key = normalize_doc_url(url);
        let origin = browser_policy::destination_origin(url)
            .filter(|o| crate::prompts::is_secure_origin(o));
        let mut state = self.state.lock().unwrap();
        if state.pending.as_ref().is_some_and(|p| p.url == key) {
            state.committed = None;
            return;
        }
        if let Some(origin) = origin
            && !frame_id.is_empty()
            && let Some(doc) = state.committed.as_mut()
            && doc.unsandboxed
            && doc.frame_id == frame_id
            && doc.origin == origin
        {
            doc.url = key.to_owned();
        } else {
            state.committed = None;
        }
    }

    pub fn on_main_load_error(&self, aborted: bool) {
        let mut state = self.state.lock().unwrap();
        state.pending = None;
        state.active_request_id = None;
        state.nav_gen = state.nav_gen.wrapping_add(1);
        if !aborted {
            state.committed = None;
        }
    }

    pub fn on_main_frame_changed(&self, old_frame_id: Option<&str>, new_frame_id: Option<&str>) {
        let mut state = self.state.lock().unwrap();
        if state.pending.as_ref().is_some_and(|p| {
            Some(p.frame_id.as_str()) != new_frame_id
                || old_frame_id.is_some_and(|old| p.frame_id == old)
        }) {
            state.pending = None;
        }
        if state
            .committed
            .as_ref()
            .is_some_and(|doc| Some(doc.frame_id.as_str()) != new_frame_id)
        {
            state.committed = None;
        }
    }

    pub fn clear_committed(&self) {
        let mut state = self.state.lock().unwrap();
        state.committed = None;
        state.pending = None;
        state.active_request_id = None;
        state.nav_gen = state.nav_gen.wrapping_add(1);
    }

    /// Fails closed unless an affirmative unsandboxed main-frame HTTP(S) response decision has been
    /// recorded for the current committed document.
    pub fn is_committed_unsandboxed(&self, frame_id: &str, url: &str, origin: &str) -> bool {
        if frame_id.is_empty() || origin.is_empty() {
            return false;
        }
        let key = normalize_doc_url(url);
        self.state.lock().unwrap().committed.as_ref().is_some_and(|doc| {
            doc.unsandboxed
                && doc.frame_id == frame_id
                && doc.origin == origin
                && doc.url == key
        })
    }

    /// Returns `true` when `frame_id` is known to have committed a main-frame response carrying
    /// a `Content-Security-Policy: sandbox` directive without `allow-same-origin` (preserved
    /// across BFCache restores until the frame is destroyed).
    pub fn is_known_sandboxed(&self, frame_id: &str) -> bool {
        if frame_id.is_empty() {
            return false;
        }
        let state = self.state.lock().unwrap();
        state.sandboxed_frames.iter().any(|id| id == frame_id)
            || state
                .committed
                .as_ref()
                .is_some_and(|doc| doc.frame_id == frame_id && !doc.unsandboxed)
    }

    pub fn on_frame_destroyed(&self, frame_id: &str) {
        let mut state = self.state.lock().unwrap();
        state.shown.retain(|(_, k)| k.frame_id != frame_id);
        state.sandboxed_frames.retain(|id| id != frame_id);
        if state.pending.as_ref().is_some_and(|p| p.frame_id == frame_id) {
            state.pending = None;
        }
        if state.committed.as_ref().is_some_and(|doc| doc.frame_id == frame_id) {
            state.committed = None;
        }
    }

    pub fn send_event(&self, browser: &Browser, notif_id: &str, clicked: bool) -> bool {
        let key = {
            let mut state = self.state.lock().unwrap();
            let Some(at) = state.shown.iter().position(|(id, _)| id == notif_id) else {
                return false;
            };
            if clicked { state.shown[at].1.clone() } else { state.shown.remove(at).1 }
        };
        let Some(frame) = browser.frame_by_identifier(Some(&CefString::from(key.frame_id.as_str()))) else {
            return false;
        };
        let Some(mut msg) = cef::process_message_create(Some(&MSG_NOTIF_EVENT.into())) else {
            return false;
        };
        let Some(args) = msg.argument_list() else {
            return false;
        };
        args.set_int(0, key.ctx_gen);
        args.set_int(1, key.page_id);
        args.set_bool(2, i32::from(clicked));
        frame.send_process_message(sys::cef_process_id_t::PID_RENDERER.into(), Some(&mut msg));
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_renderer_msg(
        &self,
        tab_id: u64,
        frame_id: String,
        origin: String,
        op: i32,
        permission_granted: bool,
        ctx_gen: i32,
        page_id: i32,
        title: String,
        body: String,
        out_tx: &Output,
    ) {
        if page_id <= 0 || ctx_gen <= 0 || frame_id.is_empty() {
            return;
        }
        let key = PageNotifKey { frame_id, ctx_gen, page_id };
        match op {
            NOTIF_OP_SHOW => {
                if !permission_granted {
                    return;
                }
                let notif_id = (self.next_notif.fetch_add(1, Ordering::Relaxed) + 1).to_string();
                {
                    let mut state = self.state.lock().unwrap();
                    if state.shown.len() >= MAX_TRACKED {
                        state.shown.remove(0);
                    }
                    state.shown.push((notif_id.clone(), key));
                }
                let title = truncate_chars(title, MAX_TITLE);
                let body = truncate_chars(body, MAX_BODY);
                // `page:<tab>` keeps them apart from extensions' own; the origin goes under the
                // page's text, so a page can't pass for the app or another site.
                let host = url::Url::parse(&origin)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .unwrap_or(origin);
                let _ = out_tx.send(EngineMsg::ExtensionNotificationShow {
                    ext_id: format!("page:{tab_id}"),
                    ext_name: title,
                    notif_id,
                    body: if body.is_empty() { host } else { format!("{body}\n{host}") },
                });
            }
            NOTIF_OP_CLOSE => {
                let removed = {
                    let mut state = self.state.lock().unwrap();
                    state.shown.iter().position(|(_, k)| *k == key).map(|at| state.shown.remove(at).0)
                };
                if let Some(notif_id) = removed {
                    let _ = out_tx.send(EngineMsg::ExtensionNotificationClear {
                        ext_id: format!("page:{tab_id}"),
                        notif_id,
                    });
                }
            }
            _ => {}
        }
    }
}
