//! Agent navigation classification (`preview.rs` confinement) and context-switch `Page.navigate`
//! completion (entering or leaving an isolated `oc-preview://` tab).
//!
//! Reopening a tab across preview/web contexts recreates the underlying CEF browser, dropping
//! prior `Page.enable` / `Page.setLifecycleEventsEnabled` / `Runtime.enable` / `Log.enable` /
//! `Network.enable` state. [`ReopenNav`] waits for the new CEF browser to confirm, re-arms the
//! previously enabled root CDP domains, fetches `Page.getFrameTree` for the committed `frameId`,
//! `loaderId`, and `url`, emits `Page.frameNavigated` (plus synthetic load events if the page
//! already finished loading before `Page.enable` re-attached), and replies to `Page.navigate`.

use std::time::Duration;

use browser_pane::policy::preview::{
    is_preview_scheme, is_workspace_scheme, relative_to_root, root_is_windows,
};
use browser_pane::{BrowserHost, EngineStatus, PreviewSpec};
use opencode_kit::servers::ServerKey;
use rune::time::Instant;
use serde_json::{Value, json};

use super::BrowseHost;
use super::relay::global_hub;
use crate::host::BrowserSurfaceHost;
use crate::preview::{
    PreviewTarget, browser_session_directory_for, resolve_preview_target_for,
    resolve_workspace_file_target_with_suffix, session_server_is_local_for,
};

const REOPEN_PROBE_INTERVAL: Duration = Duration::from_millis(50);

pub(super) enum ClassifiedNav {
    Web(String),
    Preview { display_url: String, spec: PreviewSpec },
}

/// Root-session CDP domains enabled by `browse-cdp` on an owned tab, replayed after a
/// preview/web context switch recreates the CEF browser.
#[derive(Clone, Debug, Default)]
pub(super) struct EnabledDomains {
    pub page: bool,
    pub lifecycle: bool,
    pub runtime: bool,
    pub log: bool,
    pub network: Option<Value>,
    pub file_chooser: bool,
}

impl EnabledDomains {
    pub fn observe(&mut self, method: &str, params: &Value) {
        match method {
            "Page.enable" => self.page = true,
            "Page.setLifecycleEventsEnabled" => {
                self.lifecycle = params.get("enabled").and_then(Value::as_bool).unwrap_or(false);
            }
            "Runtime.enable" => self.runtime = true,
            "Log.enable" => self.log = true,
            "Log.disable" => self.log = false,
            "Network.enable" => self.network = Some(params.clone()),
            "Network.disable" => self.network = None,
            "Page.setInterceptFileChooserDialog"
                if params.get("enabled").and_then(Value::as_bool) == Some(true) =>
            {
                self.file_chooser = true;
            }
            _ => {}
        }
    }

    /// Re-sends every active domain enable other than `Page.enable` (already confirmed by
    /// [`ReopenStage::WaitEnable`]), discarding their responses so `cdp_responses` never leaks.
    fn replay_rest(&self, host: &mut BrowserHost, tab_id: u64) {
        let mut fire = |method: &str, params: Value| {
            if let Ok(req_id) = host.send_typed_cdp(tab_id, method, params, None) {
                host.cancel_cdp(req_id);
            }
        };
        if self.lifecycle {
            fire("Page.setLifecycleEventsEnabled", json!({ "enabled": true }));
        }
        if self.runtime {
            fire("Runtime.enable", json!({}));
        }
        if self.log {
            fire("Log.enable", json!({}));
        }
        if let Some(ref params) = self.network {
            fire("Network.enable", params.clone());
        }
        if self.file_chooser {
            fire("Page.setInterceptFileChooserDialog", json!({ "enabled": true }));
        }
    }
}

/// Explicit state machine completing a `Page.navigate` across a preview/web CEF browser reopen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReopenStage {
    WaitConfirm,
    WaitEnable { request_id: u64 },
    RetryEnable { at: Instant },
    WaitFrameTree { request_id: u64 },
    RetryFrameTree { at: Instant },
}

pub(super) struct ReopenNav {
    target_id: String,
    domains: EnabledDomains,
    expect_non_blank: bool,
    stage: ReopenStage,
}

impl ReopenNav {
    pub fn new(target_id: String, domains: EnabledDomains, expect_non_blank: bool) -> Self {
        Self {
            target_id,
            domains,
            expect_non_blank,
            stage: ReopenStage::WaitConfirm,
        }
    }

    pub fn in_flight_request_id(&self) -> Option<u64> {
        match self.stage {
            ReopenStage::WaitEnable { request_id } | ReopenStage::WaitFrameTree { request_id } => {
                Some(request_id)
            }
            ReopenStage::WaitConfirm
            | ReopenStage::RetryEnable { .. }
            | ReopenStage::RetryFrameTree { .. } => None,
        }
    }

    pub fn next_wake(&self, deadline: Instant) -> Instant {
        match self.stage {
            ReopenStage::RetryEnable { at } | ReopenStage::RetryFrameTree { at } => {
                at.min(deadline)
            }
            _ => deadline,
        }
    }

    /// Advances the reopen navigation. Returns `true` when finished (reply already sent).
    pub fn step(&mut self, app: &mut dyn BrowseHost, rpc_id: u64, tab_id: u64, deadline: Instant, now: Instant) -> bool {
        let hub = global_hub();
        let Some((confirmed, loading, refusal, load_error)) =
            app.browser_untracked().host.tab(tab_id).map(|t| {
                (
                    t.has_engine_tab() && t.engine_confirmed(),
                    t.loading,
                    t.refusal.clone(),
                    t.load_error.clone(),
                )
            })
        else {
            self.cancel_in_flight(app);
            hub.reply_err(rpc_id, "missing_tab", "In-app browser tab is no longer open.");
            return true;
        };

        if let Some(code) = refusal {
            self.cancel_in_flight(app);
            hub.reply_err(rpc_id, "refused", &format!("In-app browser refused navigation ({code})."));
            return true;
        }
        if let Some(err) = load_error {
            self.cancel_in_flight(app);
            if err == "page_crashed" {
                hub.reply_err(rpc_id, "crashed", "In-app browser tab crashed during navigation.");
            } else {
                hub.reply_ok(rpc_id, json!({ "frameId": "", "errorText": err }));
            }
            return true;
        }
        if now >= deadline {
            self.cancel_in_flight(app);
            hub.reply_err(rpc_id, "timeout", "Timed out waiting for reopened tab navigation.");
            return true;
        }

        let engine_ready = matches!(app.browser_untracked().host.status(), EngineStatus::Ready);
        match self.stage {
            ReopenStage::WaitConfirm => {
                if confirmed && engine_ready {
                    self.send_enable(app, tab_id, now);
                }
                false
            }
            ReopenStage::RetryEnable { at } => {
                if now >= at && confirmed && engine_ready {
                    self.send_enable(app, tab_id, now);
                }
                false
            }
            ReopenStage::WaitEnable { request_id } => {
                let Some(res) = app.browser_mut().host.take_cdp_response(request_id) else {
                    return false;
                };
                match res {
                    Ok(_) => {
                        self.domains.replay_rest(&mut app.browser_mut().host, tab_id);
                        self.send_frame_tree(app, tab_id, now);
                    }
                    Err(_) => {
                        // The recreated tab's CDP ledger may still be arming; retry shortly.
                        self.stage = ReopenStage::RetryEnable { at: now + REOPEN_PROBE_INTERVAL };
                    }
                }
                false
            }
            ReopenStage::RetryFrameTree { at } => {
                if now >= at && confirmed && engine_ready {
                    self.send_frame_tree(app, tab_id, now);
                }
                false
            }
            ReopenStage::WaitFrameTree { request_id } => {
                let Some(res) = app.browser_mut().host.take_cdp_response(request_id) else {
                    return false;
                };
                let Ok(val) = res else {
                    self.stage = ReopenStage::RetryFrameTree { at: now + REOPEN_PROBE_INTERVAL };
                    return false;
                };
                let Some(frame) = val.get("frameTree").and_then(|ft| ft.get("frame")).filter(|f| f.is_object()) else {
                    self.stage = ReopenStage::RetryFrameTree { at: now + REOPEN_PROBE_INTERVAL };
                    return false;
                };
                let frame_id = frame.get("id").and_then(Value::as_str).unwrap_or("");
                let loader_id = frame.get("loaderId").and_then(Value::as_str).unwrap_or("");
                let url = frame.get("url").and_then(Value::as_str).unwrap_or("");
                let still_blank = url.is_empty() || url.eq_ignore_ascii_case("about:blank");
                if frame_id.is_empty() || (self.expect_non_blank && still_blank) {
                    self.stage = ReopenStage::RetryFrameTree { at: now + REOPEN_PROBE_INTERVAL };
                    return false;
                }

                // Emit `Page.frameNavigated` before replying so `browse-cdp` replaces its cached
                // main frame, URL, and isolated worlds (matched by `loaderId` on `pre_nav_events`).
                emit_synthetic_cdp(&self.target_id, "Page.frameNavigated", json!({ "frame": frame }));
                let reply = if loader_id.is_empty() {
                    json!({ "frameId": frame_id })
                } else {
                    json!({ "frameId": frame_id, "loaderId": loader_id })
                };
                hub.reply_ok(rpc_id, reply);

                // If the page already finished loading before `Page.enable` re-attached, replay
                // the load lifecycle events so `browse` does not wait until timeout.
                if !loading {
                    emit_synthetic_cdp(
                        &self.target_id,
                        "Page.lifecycleEvent",
                        json!({ "frameId": frame_id, "loaderId": loader_id, "name": "DOMContentLoaded" }),
                    );
                    emit_synthetic_cdp(&self.target_id, "Page.domContentEventFired", json!({}));
                    emit_synthetic_cdp(
                        &self.target_id,
                        "Page.lifecycleEvent",
                        json!({ "frameId": frame_id, "loaderId": loader_id, "name": "load" }),
                    );
                    emit_synthetic_cdp(&self.target_id, "Page.loadEventFired", json!({}));
                }
                true
            }
        }
    }

    fn send_enable(&mut self, app: &mut dyn BrowseHost, tab_id: u64, now: Instant) {
        match app.browser_mut().host.send_typed_cdp(tab_id, "Page.enable", json!({}), None) {
            Ok(request_id) => self.stage = ReopenStage::WaitEnable { request_id },
            Err(_) => self.stage = ReopenStage::RetryEnable { at: now + REOPEN_PROBE_INTERVAL },
        }
    }

    fn send_frame_tree(&mut self, app: &mut dyn BrowseHost, tab_id: u64, now: Instant) {
        match app.browser_mut().host.send_typed_cdp(tab_id, "Page.getFrameTree", json!({}), None) {
            Ok(request_id) => self.stage = ReopenStage::WaitFrameTree { request_id },
            Err(_) => self.stage = ReopenStage::RetryFrameTree { at: now + REOPEN_PROBE_INTERVAL },
        }
    }

    fn cancel_in_flight(&self, app: &mut dyn BrowseHost) {
        if let Some(req_id) = self.in_flight_request_id() {
            app.browser_mut().host.cancel_cdp(req_id);
        }
    }
}

fn emit_synthetic_cdp(target_id: &str, method: &str, params: Value) {
    global_hub().emit_event(
        "cdp.event",
        json!({
            "targetId": target_id,
            "method": method,
            "params": params,
        }),
    );
}

/// Classifies an agent navigation URL (`tabs.open.url` or `Page.navigate`) with strict
/// `preview.rs` confinement. Never reads the local laptop's disk for remote sessions.
pub(super) fn classify_agent_nav(
    app: &dyn BrowserSurfaceHost,
    owner: &ServerKey,
    sid: &str,
    fallback_dir: &str,
    raw: &str,
) -> Result<ClassifiedNav, String> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(ClassifiedNav::Web("about:blank".into()));
    }
    if is_preview_scheme(trimmed) || is_workspace_scheme(trimmed) {
        return Err("Direct oc-preview:// and workspace:// URLs are not allowed.".into());
    }
    if browser_pane::policy::extension_origin(trimmed) {
        return Err(browser_pane::policy::extension_page_refusal(trimmed));
    }

    let is_local = session_server_is_local_for(app, Some(owner), Some(sid));
    let fb = (!fallback_dir.is_empty()).then_some(fallback_dir);

    if browser_pane::policy::is_file_scheme(trimmed) && !is_local {
        let root = browser_session_directory_for(app, Some(owner), sid, fb);
        let is_win = root_is_windows(&root);
        let Some(target_path) = parse_remote_file_url_path(trimmed, is_win) else {
            return Err("Invalid file:// URL for remote workspace preview.".into());
        };
        let Some(rel) = relative_to_root(&target_path, &root) else {
            return Err("file:// URL is outside the remote session's workspace.".into());
        };
        let suffix = trimmed.find(['?', '#']).map_or("", |i| &trimmed[i..]);
        return match resolve_workspace_file_target_with_suffix(app, Some(owner), sid, fb, &rel, suffix, true) {
            PreviewTarget::Preview { display_url, spec } => Ok(ClassifiedNav::Preview { display_url, spec }),
            PreviewTarget::Refused(code) => Err(refusal_message(app, owner, sid, fb, code)),
            PreviewTarget::NotPreview => Err("file:// URL is not allowed.".into()),
        };
    }

    let candidate = browser_pane::with_scheme(trimmed);
    match resolve_preview_target_for(app, Some(owner), Some(sid), fb, &candidate, true) {
        PreviewTarget::Preview { display_url, spec } => Ok(ClassifiedNav::Preview { display_url, spec }),
        PreviewTarget::Refused(code) => Err(refusal_message(app, owner, sid, fb, code)),
        PreviewTarget::NotPreview => {
            let normalized = browser_pane::normalize_url(&candidate, &[])?;
            Ok(ClassifiedNav::Web(normalized))
        }
    }
}

fn refusal_message(
    app: &dyn BrowserSurfaceHost,
    owner: &ServerKey,
    sid: &str,
    fb: Option<&str>,
    code: &str,
) -> String {
    let has_roots = !app.browser_file_roots_for(Some(owner), Some(sid), fb).is_empty();
    let why = match code {
        "browser.address.credentials" => browser_pane::policy::Refusal::Credentials,
        "browser.address.home" => browser_pane::policy::Refusal::HomeWorkspace,
        "browser.address.broad_workspace" => browser_pane::policy::Refusal::BroadWorkspace,
        "browser.address.workspace" => browser_pane::policy::Refusal::Workspace,
        _ => browser_pane::policy::Refusal::Web,
    };
    why.agent_message(has_roots).to_owned()
}

/// Pure-string `file:///<path>` decoder for remote workspaces (never touches the local filesystem).
fn parse_remote_file_url_path(input: &str, is_win: bool) -> Option<String> {
    if input.len() < 8 || !input.as_bytes()[..7].eq_ignore_ascii_case(b"file://") {
        return None;
    }
    let after = &input[7..];
    let raw_path = after.split(['?', '#']).next().unwrap_or(after);
    if !raw_path.starts_with('/') || raw_path.starts_with("//") {
        return None;
    }
    let bytes = raw_path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = (*bytes.get(i + 1)? as char).to_digit(16)?;
            let lo = (*bytes.get(i + 2)? as char).to_digit(16)?;
            let byte = ((hi << 4) | lo) as u8;
            // Reject encoded path separators and NUL to prevent traversal smuggling.
            if matches!(byte, 0 | b'/' | b'\\') {
                return None;
            }
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    if decoded.chars().any(char::is_control) {
        return None;
    }
    let norm = decoded.replace('\\', "/");
    if is_win
        && let Some(stripped) = norm.strip_prefix('/')
        && stripped.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && stripped.as_bytes().get(1) == Some(&b':')
    {
        return Some(stripped.to_owned());
    }
    Some(norm)
}
