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
    PreviewTarget, browser_session_directory_for, can_navigate_preview_in_place, home_dir_opt,
    resolve_preview_target_for, resolve_workspace_file_target_with_suffix,
    session_server_is_local_for,
};

const REOPEN_PROBE_INTERVAL: Duration = Duration::from_millis(50);

pub(super) enum ClassifiedNav {
    Web(String),
    Preview { display_url: String, spec: PreviewSpec },
}

/// Navigates an already-open, healthy preview tab in place when `spec` stays inside its current
/// grant, preserving back/forward history. Returns the engine `request_id` when dispatched.
pub(super) fn try_navigate_preview_in_place(
    app: &mut dyn BrowseHost,
    tab_id: u64,
    hibernated: bool,
    spec: &PreviewSpec,
) -> Option<u64> {
    if hibernated || app.use_mock_browser() {
        return None;
    }
    let home = home_dir_opt(app);
    let ok = app.browser_untracked().host.tab(tab_id).is_some_and(|t| {
        t.has_engine_tab()
            && t.engine_confirmed()
            && t.refusal.is_none()
            && t.load_error.is_none()
            && t.preview_spec.as_ref().is_some_and(|cur| can_navigate_preview_in_place(cur, spec, home))
    });
    if !ok {
        return None;
    }
    app.browser_mut().host.navigate_preview_in_place(tab_id, spec.clone()).ok()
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
    pub device_metrics: Option<Value>,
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
            "Emulation.setDeviceMetricsOverride" => self.device_metrics = Some(params.clone()),
            "Emulation.clearDeviceMetricsOverride" => self.device_metrics = None,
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

const RESTORE_TIMEOUT: Duration = Duration::from_secs(1);
const RESTORE_RETRY_AFTER: Duration = Duration::from_millis(200);
const RESTORE_POLL_INTERVAL: Duration = Duration::from_millis(30);
const RESTORE_SETTLE: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug)]
struct ViewportSig {
    css_w: f64,
    css_h: f64,
    dev_w: f64,
    scale: f64,
}

impl ViewportSig {
    fn parse(val: &Value) -> Option<Self> {
        let css = val.get("cssVisualViewport")?;
        let css_w = css.get("clientWidth").and_then(Value::as_f64)?;
        let css_h = css.get("clientHeight").and_then(Value::as_f64)?;
        let scale = css.get("scale").and_then(Value::as_f64).unwrap_or(1.0);
        let dev_w = val
            .get("visualViewport")
            .and_then(|v| v.get("clientWidth"))
            .and_then(Value::as_f64)
            .unwrap_or(css_w);
        Some(Self { css_w, css_h, dev_w, scale })
    }

    fn matches(self, other: Self) -> bool {
        (self.css_w - other.css_w).abs() < 0.5
            && (self.css_h - other.css_h).abs() < 0.5
            && (self.dev_w - other.dev_w).abs() < 1.0
            && (self.scale - other.scale).abs() < 0.01
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShotStage {
    PreMetrics { request_id: u64 },
    Capture { request_id: u64 },
    WaitReset { request_id: u64 },
    WaitClear { request_id: u64, retried: bool },
    WaitMetrics { request_id: u64, retried: bool, started: Instant, restore_deadline: Instant },
    RetryMetrics { at: Instant, retried: bool, started: Instant, restore_deadline: Instant },
    Settle { until: Instant },
}

/// Wraps a `Page.captureScreenshot` with `captureBeyondViewport: true` (or a non-null `clip`).
///
/// On fractional-DPI CEF OSR (e.g. Windows 150% DPI), Chromium applies `clip.scale` (`1 / dpr`)
/// via `DevToolsEmulator` and returns the screenshot before the restored `VisualProperties` and
/// scrollbar commit (leaving the next viewport capture at `1 / dpr` scale in the top-left corner).
/// This state machine snapshots `Page.getLayoutMetrics` beforehand, runs the capture, forces
/// `Emulation.setDeviceMetricsOverride(scale: 1)` -> `Emulation.clearDeviceMetricsOverride` (or
/// re-applies the tab's active `emulate` override), and waits for `Page.getLayoutMetrics` to
/// return to the pre-capture viewport plus a short compositor settle before replying.
pub(super) struct BeyondViewportShot {
    params: Value,
    device_metrics: Option<Value>,
    pre: Option<ViewportSig>,
    reply: Option<Result<Value, Value>>,
    stage: ShotStage,
}

impl BeyondViewportShot {
    pub fn start(
        app: &mut dyn BrowseHost,
        tab_id: u64,
        params: Value,
        device_metrics: Option<Value>,
    ) -> Result<Self, String> {
        let stage = match app.browser_mut().host.send_typed_cdp(tab_id, "Page.getLayoutMetrics", json!({}), None) {
            Ok(request_id) => ShotStage::PreMetrics { request_id },
            Err(_) => {
                let request_id = app.browser_mut().host.send_typed_cdp(
                    tab_id,
                    "Page.captureScreenshot",
                    params.clone(),
                    None,
                )?;
                ShotStage::Capture { request_id }
            }
        };
        Ok(Self { params, device_metrics, pre: None, reply: None, stage })
    }

    pub fn in_flight_request_id(&self) -> Option<u64> {
        match self.stage {
            ShotStage::PreMetrics { request_id }
            | ShotStage::Capture { request_id }
            | ShotStage::WaitReset { request_id }
            | ShotStage::WaitClear { request_id, .. }
            | ShotStage::WaitMetrics { request_id, .. } => Some(request_id),
            ShotStage::RetryMetrics { .. } | ShotStage::Settle { .. } => None,
        }
    }

    pub fn next_wake(&self, deadline: Instant) -> Instant {
        match self.stage {
            ShotStage::RetryMetrics { at, .. } => at.min(deadline),
            ShotStage::Settle { until } => until.min(deadline),
            ShotStage::WaitMetrics { restore_deadline, .. } => restore_deadline.min(deadline),
            _ => deadline,
        }
    }

    /// Advances the capture/restore machine. Returns `true` when finished (reply sent).
    pub fn step(&mut self, app: &mut dyn BrowseHost, rpc_id: u64, tab_id: u64, deadline: Instant, now: Instant) -> bool {
        if now >= deadline {
            self.cancel_in_flight(app);
            if !self.finish_with_reply(rpc_id) {
                global_hub().reply_err(rpc_id, "timeout", "CDP command timed out.");
            }
            return true;
        }
        match self.stage {
            ShotStage::PreMetrics { request_id } => {
                let Some(res) = app.browser_mut().host.take_cdp_response(request_id) else {
                    return false;
                };
                self.pre = res.ok().as_ref().and_then(ViewportSig::parse);
                let params = std::mem::take(&mut self.params);
                match app.browser_mut().host.send_typed_cdp(tab_id, "Page.captureScreenshot", params, None) {
                    Ok(req) => {
                        self.stage = ShotStage::Capture { request_id: req };
                        false
                    }
                    Err(msg) => {
                        global_hub().reply_err(rpc_id, "refused", &msg);
                        true
                    }
                }
            }
            ShotStage::Capture { request_id } => {
                let Some(res) = app.browser_mut().host.take_cdp_response(request_id) else {
                    return false;
                };
                self.reply = Some(res);
                if let Some(ref saved) = self.device_metrics {
                    match app.browser_mut().host.send_typed_cdp(
                        tab_id,
                        "Emulation.setDeviceMetricsOverride",
                        saved.clone(),
                        None,
                    ) {
                        Ok(req) => {
                            self.stage = ShotStage::WaitClear { request_id: req, retried: true };
                            false
                        }
                        Err(_) => self.finish_with_reply(rpc_id),
                    }
                } else {
                    // Nudge height by 1 px so Blink re-lays out the vertical scrollbar on an idle
                    // page before `clearDeviceMetricsOverride` restores the real view rect.
                    let (nudge_w, nudge_h) = self
                        .pre
                        .filter(|p| p.css_w.is_finite() && p.css_h.is_finite() && p.css_w >= 1.0 && p.css_h >= 2.0)
                        .map_or((0u32, 0u32), |p| {
                            (p.css_w.round().clamp(1.0, 10_000.0) as u32, (p.css_h.round() - 1.0).clamp(1.0, 10_000.0) as u32)
                        });
                    let reset = json!({
                        "width": nudge_w,
                        "height": nudge_h,
                        "deviceScaleFactor": 0,
                        "mobile": false,
                        "scale": 1,
                    });
                    match app.browser_mut().host.send_typed_cdp(
                        tab_id,
                        "Emulation.setDeviceMetricsOverride",
                        reset,
                        None,
                    ) {
                        Ok(req) => {
                            self.stage = ShotStage::WaitReset { request_id: req };
                            false
                        }
                        Err(_) => self.finish_with_reply(rpc_id),
                    }
                }
            }
            ShotStage::WaitReset { request_id } => {
                if app.browser_mut().host.take_cdp_response(request_id).is_none() {
                    return false;
                }
                self.send_clear_or_finish(app, rpc_id, tab_id, false)
            }
            ShotStage::WaitClear { request_id, retried } => {
                if app.browser_mut().host.take_cdp_response(request_id).is_none() {
                    return false;
                }
                if self.pre.is_none() {
                    self.stage = ShotStage::Settle { until: now + RESTORE_SETTLE };
                    return false;
                }
                self.send_metrics_or_settle(app, tab_id, retried, now, now + RESTORE_TIMEOUT, now);
                false
            }
            ShotStage::WaitMetrics { request_id, retried, started, restore_deadline } => {
                let Some(res) = app.browser_mut().host.take_cdp_response(request_id) else {
                    if now >= restore_deadline {
                        app.browser_mut().host.cancel_cdp(request_id);
                        return self.finish_with_reply(rpc_id);
                    }
                    return false;
                };
                let matched = self.pre.is_some_and(|pre| {
                    res.ok().as_ref().and_then(ViewportSig::parse).is_some_and(|cur| pre.matches(cur))
                });
                if matched {
                    self.stage = ShotStage::Settle { until: now + RESTORE_SETTLE };
                    return false;
                }
                if now >= restore_deadline {
                    return self.finish_with_reply(rpc_id);
                }
                if !retried
                    && self.device_metrics.is_none()
                    && now.saturating_duration_since(started) >= RESTORE_RETRY_AFTER
                {
                    return self.send_clear_or_finish(app, rpc_id, tab_id, true);
                }
                self.stage = ShotStage::RetryMetrics {
                    at: now + RESTORE_POLL_INTERVAL,
                    retried,
                    started,
                    restore_deadline,
                };
                false
            }
            ShotStage::RetryMetrics { at, retried, started, restore_deadline } => {
                if now >= restore_deadline {
                    return self.finish_with_reply(rpc_id);
                }
                if now >= at {
                    self.send_metrics_or_settle(app, tab_id, retried, started, restore_deadline, now);
                }
                false
            }
            ShotStage::Settle { until } => {
                if now < until {
                    return false;
                }
                self.finish_with_reply(rpc_id)
            }
        }
    }

    fn send_clear_or_finish(&mut self, app: &mut dyn BrowseHost, rpc_id: u64, tab_id: u64, retried: bool) -> bool {
        match app.browser_mut().host.send_typed_cdp(tab_id, "Emulation.clearDeviceMetricsOverride", json!({}), None) {
            Ok(req) => {
                self.stage = ShotStage::WaitClear { request_id: req, retried };
                false
            }
            Err(_) => self.finish_with_reply(rpc_id),
        }
    }

    fn send_metrics_or_settle(
        &mut self,
        app: &mut dyn BrowseHost,
        tab_id: u64,
        retried: bool,
        started: Instant,
        restore_deadline: Instant,
        now: Instant,
    ) {
        match app.browser_mut().host.send_typed_cdp(tab_id, "Page.getLayoutMetrics", json!({}), None) {
            Ok(req) => self.stage = ShotStage::WaitMetrics { request_id: req, retried, started, restore_deadline },
            Err(_) => self.stage = ShotStage::Settle { until: now + RESTORE_SETTLE },
        }
    }

    fn cancel_in_flight(&self, app: &mut dyn BrowseHost) {
        if let Some(req_id) = self.in_flight_request_id() {
            app.browser_mut().host.cancel_cdp(req_id);
        }
    }

    fn finish_with_reply(&mut self, rpc_id: u64) -> bool {
        let Some(res) = self.reply.take() else { return false };
        let hub = global_hub();
        match res {
            Ok(val) => hub.reply_ok(rpc_id, val),
            Err(err) => hub.reply_err(rpc_id, "protocol", &cdp_error_message(&err)),
        }
        true
    }
}

/// Extracts a CDP error message and maps `frame_authority`'s evicted-handle errors to Chromium's
/// standard stale CDP text so `browse-cdp` drops cached worlds/refs and retries after a reload.
pub(super) fn cdp_error_message(err: &Value) -> std::borrow::Cow<'_, str> {
    let raw = match err.get("message").and_then(Value::as_str).or_else(|| err.as_str()) {
        Some(s) => s,
        None => return std::borrow::Cow::Owned(err.to_string()),
    };
    let mapped = match raw {
        "TypedCdpCall objectId was not produced by an engine-verified call."
        | "TypedCdpCall objectId was not produced by an engine-verified DOM.resolveNode."
        | "TypedCdpCall argument objectId was not produced by an engine-verified call." => {
            "Could not find object with given id"
        }
        "TypedCdpCall contextId is not an engine-verified execution context."
        | "TypedCdpCall executionContextId is not an engine-verified execution context." => {
            "Cannot find context with specified id"
        }
        other => other,
    };
    std::borrow::Cow::Borrowed(mapped)
}
