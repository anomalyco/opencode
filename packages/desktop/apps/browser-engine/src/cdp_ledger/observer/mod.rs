//! CEF `DevToolsMessageObserver` wrapper, reply routing, size gates, and copy pipelines.

mod events;

use std::collections::HashMap;
use std::os::raw::c_int;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use cef::rc::Rc as _;
use cef::{
    Browser, DevToolsMessageObserver, ImplDevToolsMessageObserver, WrapDevToolsMessageObserver,
    wrap_dev_tools_message_observer,
};
use serde_json::{Value, json};

use crate::frame_authority::{Post, Reach};
use crate::output::Output;
use crate::wire::{EngineMsg, TabSnapshot};

use super::{
    CdpPending, EXTENSION_SURFACE, EngineCdpLedger, MAX_CDP_EVAL_RESPONSE_BYTES,
    MAX_CDP_RESPONSE_BYTES, PendingClear, scan_top_level_cdp, send_cdp_err, send_cdp_reply,
};

fn parse_reply_val(result: Option<&[u8]>) -> Value {
    result.and_then(|b| serde_json::from_slice::<Value>(b).ok()).unwrap_or(Value::Null)
}

fn emit_deferred_initial_failure(
    tab_id: u64,
    prompts: &crate::prompts::TabPrompts,
    deferred_initial: &std::sync::atomic::AtomicBool,
    snap: &Mutex<TabSnapshot>,
    out_tx: &Output,
    events: &std::sync::mpsc::Sender<crate::Event>,
    reason: &str,
) {
    deferred_initial.store(false, Ordering::Release);
    prompts.set_pending_top_url(None);
    let update = {
        let mut s = snap.lock().unwrap();
        let changed = s.loading || s.load_error.is_none();
        s.loading = false;
        if s.load_error.is_none() {
            s.load_error = Some(reason.to_owned());
        }
        changed.then(|| s.clone())
    };
    if let Some(tab) = update {
        let _ = out_tx.send(EngineMsg::TabUpdate { tab });
        let _ = events.send(crate::Event::TabMeta {
            tab_id,
            url: None,
            title: None,
            loading: Some(false),
            audible: None,
        });
    }
}

/// Dispatches any settled pending `first_load` URL on `browser`'s main frame, retrying once on
/// CEF's UI thread when `main_frame()` is temporarily absent and emitting an explicit load error
/// if scheduling fails or the main frame remains unavailable.
#[allow(clippy::too_many_arguments)]
pub(crate) fn dispatch_ready_first_load(
    tab_id: u64,
    browser: Option<&Browser>,
    clipboard_gate: &Arc<crate::clipboard_gate::TabClipboardGate>,
    prompts: &Arc<crate::prompts::TabPrompts>,
    deferred_initial: &Arc<std::sync::atomic::AtomicBool>,
    snap: &Arc<Mutex<TabSnapshot>>,
    out_tx: &Output,
    events: &std::sync::mpsc::Sender<crate::Event>,
) {
    if !clipboard_gate.has_ready_first_load() {
        return;
    }
    if let Some(frame) = browser.and_then(cef::ImplBrowser::main_frame) {
        if let Some(url) = clipboard_gate.take_first_load() {
            prompts.set_pending_top_url(Some(url.clone()));
            let deferred = deferred_initial.clone();
            let load_url = url.clone();
            if !crate::cef_runtime::post_ui_task(move || {
                deferred.store(false, Ordering::Release);
                cef::ImplFrame::load_url(&frame, Some(&cef::CefString::from(load_url.as_str())));
            }) {
                clipboard_gate.restore_first_load(url);
                emit_deferred_initial_failure(
                    tab_id, prompts, deferred_initial, snap, out_tx, events,
                    "Initial navigation could not be scheduled.",
                );
            }
        }
        return;
    }
    if let Some(retry_browser) = browser.cloned() {
        let (clipboard_gate, prompts, deferred, snap, out_tx, events) = (
            clipboard_gate.clone(), prompts.clone(), deferred_initial.clone(),
            snap.clone(), out_tx.clone(), events.clone(),
        );
        if crate::cef_runtime::post_ui_task(move || {
            if !clipboard_gate.has_ready_first_load() {
                return;
            }
            if let Some(frame) = cef::ImplBrowser::main_frame(&retry_browser) {
                if let Some(url) = clipboard_gate.take_first_load() {
                    prompts.set_pending_top_url(Some(url.clone()));
                    deferred.store(false, Ordering::Release);
                    cef::ImplFrame::load_url(&frame, Some(&cef::CefString::from(url.as_str())));
                }
            } else {
                emit_deferred_initial_failure(
                    tab_id, &prompts, &deferred, &snap, &out_tx, &events,
                    "Initial navigation failed: main frame unavailable.",
                );
            }
        }) {
            return;
        }
    }
    emit_deferred_initial_failure(
        tab_id, prompts, deferred_initial, snap, out_tx, events,
        "Initial navigation failed: main frame unavailable.",
    );
}

/// Retries loading a released initial `url` on CEF's UI thread when `browser.main_frame()` is
/// temporarily absent, emitting an explicit load error if the frame remains unavailable or
/// scheduling fails so the navigation is never silently discarded.
#[allow(clippy::too_many_arguments)]
pub(crate) fn dispatch_released_url_retry(
    tab_id: u64,
    browser: &Browser,
    url: String,
    prompts: &Arc<crate::prompts::TabPrompts>,
    deferred_initial: &Arc<std::sync::atomic::AtomicBool>,
    snap: &Arc<Mutex<TabSnapshot>>,
    out_tx: &Output,
    events: &std::sync::mpsc::Sender<crate::Event>,
) {
    deferred_initial.store(true, Ordering::Release);
    let retry_browser = browser.clone();
    let (prompts_c, deferred_c, snap_c, out_tx_c, events_c) = (
        prompts.clone(), deferred_initial.clone(), snap.clone(), out_tx.clone(), events.clone(),
    );
    if !crate::cef_runtime::post_ui_task(move || {
        if let Some(frame) = cef::ImplBrowser::main_frame(&retry_browser) {
            prompts_c.set_pending_top_url(Some(url.clone()));
            deferred_c.store(false, Ordering::Release);
            cef::ImplFrame::load_url(&frame, Some(&cef::CefString::from(url.as_str())));
        } else {
            emit_deferred_initial_failure(
                tab_id, &prompts_c, &deferred_c, &snap_c, &out_tx_c, &events_c,
                "Initial navigation failed: main frame unavailable.",
            );
        }
    }) {
        emit_deferred_initial_failure(
            tab_id, prompts, deferred_initial, snap, out_tx, events,
            "Initial navigation could not be scheduled.",
        );
    }
}

wrap_dev_tools_message_observer! {
    pub struct TabCdpObserver {
        tab_id: u64,
        is_popup: bool,
        isolated: bool,
        is_preview: bool,
        preview: Option<Arc<crate::preview::PreviewGrant>>,
        snap: Arc<Mutex<TabSnapshot>>,
        id_map: Arc<Mutex<HashMap<i32, CdpPending>>>,
        internal_picked: Arc<Mutex<Vec<i64>>>,
        pending_clears: Arc<Mutex<Vec<PendingClear>>>,
        cdp_ledger: Arc<Mutex<EngineCdpLedger>>,
        passkeys: Arc<crate::passkeys::TabPasskeyGate>,
        media_gate: Arc<crate::media_gate::TabMediaGate>,
        clipboard_gate: Arc<crate::clipboard_gate::TabClipboardGate>,
        allowed_ext_ids: Arc<Mutex<Vec<String>>>,
        context_ready: Arc<std::sync::atomic::AtomicBool>,
        deferred_initial: Arc<std::sync::atomic::AtomicBool>,
        prompt_shared: crate::prompts::PromptShared,
        input_guard: Arc<Mutex<crate::input_guard::InputGuard>>,
        emulation_scale: Arc<std::sync::atomic::AtomicU32>,
        next_cdp_id: Arc<std::sync::atomic::AtomicI32>,
        prompts: Arc<crate::prompts::TabPrompts>,
        permissions: Arc<crate::permissions::PermissionTracker>,
        extensions_active: bool,
        events: std::sync::mpsc::Sender<crate::Event>,
        out_tx: Output,
    }

    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(
            &self,
            browser: Option<&mut Browser>,
            message_id: i32,
            success: i32,
            result: Option<&[u8]>,
        ) {
            let ok = success != 0;
            if message_id >= crate::frame_authority::INTERNAL_ID_BASE {
                let body = result.and_then(|b| serde_json::from_slice::<Value>(b).ok());
                let send = self.cdp_ledger.lock().unwrap().on_internal_reply(message_id, ok, body.as_ref());
                self.send_all(browser.as_deref(), send.unwrap_or_default());
                return;
            }
            if message_id >= crate::extensions::sw_wake::SW_WAKE_ID_BASE {
                return;
            }
            if message_id >= crate::passkeys::PASSKEY_ID_BASE {
                if message_id >= crate::clipboard_gate::CLIPBOARD_GATE_ID_BASE {
                    let body = result.and_then(|b| serde_json::from_slice::<Value>(b).ok());
                    if let Some(rm) = self.clipboard_gate.on_reply(message_id, ok, body.as_ref()) {
                        self.send_all(browser.as_deref(), vec![rm]);
                    }
                    self.dispatch_ready_first_load(browser.as_deref());
                    return;
                }
                if self.passkeys.on_reply(message_id, ok) {
                    let _ = self.out_tx.send(EngineMsg::Refused {
                        tab_id: self.tab_id,
                        reason: "browser.passkeys.unrestricted".to_owned(),
                    });
                }
                // Agent commands held for this reply run (or are refused) on the loop's next turn
                // (`EngineManager::release_passkey_held`).
                let _ = self.events.send(crate::Event::Pump(0));
                return;
            }
            let Some(pending) = self.id_map.lock().unwrap().remove(&message_id) else {
                return;
            };
            match pending {
                CdpPending::InputGuard => {
                    self.handle_input_guard_reply(browser.as_deref(), message_id, ok, || parse_reply_val(result));
                }
                step @ (CdpPending::CopyImageContent { .. }
                | CdpPending::CopyImageWorld { .. }
                | CdpPending::CopyImageEncode { .. }) => {
                    // A reply larger than any image the engine sends on is rejected before it is parsed.
                    let fits = result.is_none_or(|b| b.len() <= crate::menu_extras::MAX_COPIED_IMAGE_B64 + 65_536);
                    let val = fits.then(|| result.and_then(|b| serde_json::from_slice::<Value>(b).ok())).flatten();
                    self.copy_image_step(browser.as_deref(), step, ok, fits, val.as_ref());
                }
                step @ (CdpPending::CopySelectionWorld { .. } | CdpPending::CopySelectionRead { .. }) => {
                    let fits = result.is_some_and(|b| b.len() <= crate::menu_extras::MAX_COPIED_TEXT_BYTES + 65_536);
                    self.handle_copy_selection(browser.as_deref(), step, ok, fits, || parse_reply_val(result));
                }
                // Guard 1b (reply-side choke point): re-check committed origin uniformly before ANY
                // `CdpPending` variant (`Raw`, `CookieCount`, `ClearSite`) leaves the engine.
                CdpPending::Raw { request_id, max_bytes, typed, reach, is_tracing_start } => {
                    self.complete_raw_reply(
                        browser.as_deref(), request_id, max_bytes, typed, reach, is_tracing_start,
                        ok, result.map_or(0, <[u8]>::len), || parse_reply_val(result),
                    );
                }
                CdpPending::CookieCount(request_id) => {
                    if !self.refuse_reply(browser.as_deref(), request_id, None) {
                        let count = parse_reply_val(result).get("cookies").and_then(Value::as_array).map_or(0, Vec::len);
                        send_cdp_reply(&self.out_tx, self.tab_id, request_id, ok, json!({ "cookies": count }));
                    }
                }
                CdpPending::ClearSite { request_id, origin } => {
                    if self.refuse_reply(browser.as_deref(), request_id, None) {
                        return;
                    }
                    let val = parse_reply_val(result);
                    if !ok {
                        send_cdp_reply(&self.out_tx, self.tab_id, request_id, false, val);
                        return;
                    }
                    let cookies = val
                        .get("cookies")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|c| {
                                    Some((
                                        c.get("name")?.as_str()?.to_owned(),
                                        c.get("domain")?.as_str()?.to_owned(),
                                        c.get("path")?.as_str().unwrap_or("/").to_owned(),
                                    ))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    self.pending_clears.lock().unwrap().push(PendingClear {
                        tab_id: self.tab_id,
                        request_id,
                        origin,
                        cookies,
                    });
                }
            }
        }

        fn on_dev_tools_message(
            &self,
            browser: Option<&mut Browser>,
            message: Option<&[u8]>,
        ) -> c_int {
            let Some(raw) = message else { return 0 };
            if let Some(handled) = self.pre_parse_size_gate(raw) {
                return handled;
            }
            let Ok(mut val) = serde_json::from_slice::<Value>(raw) else { return 0 };
            // Flattened OOPIF responses carry both `"id"` and `"sessionId"`; CEF's
            // `on_dev_tools_method_result` omits them, so handle them directly here.
            if let Some(msg_id) = val.get("id").and_then(Value::as_i64) {
                if val.get("sessionId").is_none() {
                    return 0;
                }
                let (ok, payload) = match val.get_mut("error") {
                    Some(err) => (false, err.take()),
                    None => (true, val.get_mut("result").map(Value::take).unwrap_or(Value::Null)),
                };
                let msg_id = msg_id as i32;
                if msg_id >= crate::frame_authority::INTERNAL_ID_BASE {
                    let send = self.cdp_ledger.lock().unwrap().on_internal_reply(msg_id, ok, Some(&payload));
                    self.send_all(browser.as_deref(), send.unwrap_or_default());
                    return 1;
                }
                if msg_id >= crate::extensions::sw_wake::SW_WAKE_ID_BASE {
                    return 1;
                }
                if msg_id >= crate::clipboard_gate::CLIPBOARD_GATE_ID_BASE {
                    if let Some(rm) = self.clipboard_gate.on_reply(msg_id, ok, Some(&payload)) {
                        self.send_all(browser.as_deref(), vec![rm]);
                    }
                    return 1;
                }
                if msg_id >= crate::passkeys::PASSKEY_ID_BASE {
                    return 1;
                }
                let pending = self.id_map.lock().unwrap().remove(&msg_id);
                match pending {
                    Some(CdpPending::InputGuard) => {
                        self.handle_input_guard_reply(browser.as_deref(), msg_id, ok, || payload);
                    }
                    Some(step @ (CdpPending::CopySelectionWorld { .. } | CdpPending::CopySelectionRead { .. })) => {
                        let fits = raw.len() <= crate::menu_extras::MAX_COPIED_TEXT_BYTES + 65_536;
                        self.handle_copy_selection(browser.as_deref(), step, ok, fits, || payload);
                    }
                    Some(CdpPending::Raw { request_id, max_bytes, typed, reach, .. }) => {
                        self.complete_raw_reply(
                            browser.as_deref(), request_id, max_bytes, typed, reach, false,
                            ok, raw.len(), || payload,
                        );
                    }
                    _ => return 0,
                }
                return 1;
            }
            let Some(method) = val.get("method").and_then(Value::as_str).map(str::to_owned) else {
                return 0;
            };
            let session_id = val.get("sessionId").and_then(Value::as_str).map(str::to_owned);
            let params = val.as_object_mut().and_then(|o| o.remove("params")).unwrap_or(Value::Null);
            self.handle_cdp_event(browser.as_deref(), method, session_id, params);
            1
        }
    }
}

impl TabCdpObserver {
    /// Pre-parse size gate using strict depth-1 top-level JSON scanning (zero AST allocation):
    /// - Events (`method` at depth 1) over `MAX_CDP_RESPONSE_BYTES` (16 MiB) are dropped
    ///   UNPARSED before `serde_json::from_slice` so `console.log("A".repeat(100e6))` never
    ///   allocates a giant JSON AST (all bookkeeping events stay well below 16 MiB; a
    ///   `Target.attachedToTarget` carries a URL Chromium caps at 2 MiB, so its resume below
    ///   is never skipped).
    /// - Top-level replies (`id`, no `method`, no `sessionId`) return `Some(0)` immediately so
    ///   CEF delivers them ONCE to `on_dev_tools_method_result` (pre-parse cap check).
    /// - Flattened OOPIF replies (`id` + `sessionId`) over `max_bytes` reject BEFORE parse.
    fn pre_parse_size_gate(&self, raw: &[u8]) -> Option<c_int> {
        if raw.len() <= MAX_CDP_EVAL_RESPONSE_BYTES {
            return None;
        }
        let top = scan_top_level_cdp(raw);
        if top.has_method {
            return (raw.len() > MAX_CDP_RESPONSE_BYTES).then_some(1);
        }
        let Some(msg_id) = top.id else {
            return (raw.len() > MAX_CDP_RESPONSE_BYTES).then_some(1);
        };
        if !top.has_session_id {
            return Some(0);
        }
        let over = {
            let mut map = self.id_map.lock().unwrap();
            match map.get(&msg_id) {
                Some(CdpPending::Raw { max_bytes, .. }) if raw.len() > *max_bytes => map.remove(&msg_id),
                Some(CdpPending::InputGuard) if raw.len() > MAX_CDP_RESPONSE_BYTES => map.remove(&msg_id),
                _ => None,
            }
        };
        if let Some(CdpPending::Raw { request_id, max_bytes, .. }) = over {
            self.too_big(request_id, max_bytes);
            return Some(1);
        }
        if matches!(over, Some(CdpPending::InputGuard)) {
            let (evict, wake) = self.input_guard.lock().unwrap().abort_msg_id(
                self.tab_id,
                msg_id,
                &self.out_tx,
                Some("Input probe response exceeded size limit."),
            );
            self.evict_and_wake(evict, wake);
            return Some(1);
        }
        (raw.len() > MAX_CDP_RESPONSE_BYTES).then_some(1)
    }

    #[allow(clippy::too_many_arguments)]
    fn complete_raw_reply(
        &self,
        browser: Option<&Browser>,
        request_id: u64,
        max_bytes: usize,
        typed: Option<(Post, Option<String>)>,
        reach: Option<Reach>,
        is_tracing_start: bool,
        ok: bool,
        raw_len: usize,
        val: impl FnOnce() -> Value,
    ) {
        if self.refuse_reply(browser, request_id, reach.as_ref()) {
            if is_tracing_start {
                self.release_trace_start(browser, ok);
            }
            return;
        }
        // Enforce hard byte cap BEFORE parsing JSON or forwarding across IPC.
        if raw_len > max_bytes {
            if is_tracing_start {
                self.release_trace_start(browser, ok);
            }
            return self.too_big(request_id, max_bytes);
        }
        self.finish_reply(browser, request_id, typed, reach.is_some(), is_tracing_start, ok, val());
    }

    fn evict_and_wake(&self, evict: Vec<i32>, wake: bool) {
        if !evict.is_empty() {
            let mut map = self.id_map.lock().unwrap();
            for mid in evict {
                map.remove(&mid);
            }
        }
        if wake {
            let _ = self.events.send(crate::Event::Pump(0));
        }
    }

    fn handle_input_guard_reply(
        &self,
        browser: Option<&Browser>,
        message_id: i32,
        ok: bool,
        val: impl FnOnce() -> Value,
    ) {
        let active_req = self.input_guard.lock().unwrap().active_request_id(message_id);
        if let Some(req_id) = active_req
            && self.refuse_reply(browser, req_id, Some(&Reach::WholeTab))
        {
            let (evict, wake) = self.input_guard.lock().unwrap().abort_msg_id(
                self.tab_id,
                message_id,
                &self.out_tx,
                None,
            );
            self.evict_and_wake(evict, wake);
            return;
        }
        let wake = self.input_guard.lock().unwrap().on_reply(
            self.tab_id, message_id, ok, val(), browser, self.is_popup, self.isolated,
            self.is_preview, &self.snap, &self.prompts, &self.permissions, &self.cdp_ledger,
            &self.emulation_scale, &self.next_cdp_id, &self.out_tx,
        );
        if wake {
            let _ = self.events.send(crate::Event::Pump(0));
        }
    }

    fn handle_copy_selection(
        &self,
        browser: Option<&Browser>,
        step: CdpPending,
        ok: bool,
        fits: bool,
        val: impl FnOnce() -> Value,
    ) {
        if !ok || !fits {
            return;
        }
        let reply = val();
        match step {
            CdpPending::CopySelectionWorld { cut, session_id } => {
                let id = self.next_cdp_id.fetch_add(1, Ordering::Relaxed);
                if let Some(msg) = crate::menu_extras::copy_selection_eval_request(id, &reply, session_id.as_deref()) {
                    self.id_map.lock().unwrap().insert(id, CdpPending::CopySelectionRead { cut });
                    self.send_all(browser, vec![msg]);
                }
            }
            CdpPending::CopySelectionRead { cut } => {
                if let Some((text, can_cut)) = crate::menu_extras::copy_selection_result(&reply)
                    && !text.is_empty()
                    && (!cut || can_cut)
                {
                    let _ = self.out_tx.send(EngineMsg::CopiedText { tab_id: self.tab_id, text });
                    if cut
                        && let Some(frame) = browser.and_then(|b| {
                            cef::ImplBrowser::focused_frame(b).or_else(|| cef::ImplBrowser::main_frame(b))
                        })
                    {
                        let _ = crate::cef_runtime::post_ui_task(move || {
                            cef::ImplFrame::del(&frame);
                        });
                    }
                }
            }
            _ => {}
        }
    }

    /// The live main frame URL, falling back to `self.snap` when empty (the snapshot can lag a
    /// navigation that just committed).
    fn live_top_url(&self, browser: Option<&Browser>) -> String {
        browser
            .and_then(cef::ImplBrowser::main_frame)
            .map(|f| cef::CefString::from(&cef::ImplFrame::url(&f)).to_string())
            .filter(|u| !u.trim().is_empty())
            .unwrap_or_else(|| self.snap.lock().unwrap().url.clone())
    }

    fn surface(&self, browser: Option<&Browser>) -> crate::engine::Surface {
        crate::engine::classify_surface(browser, self.is_popup, &self.snap, &self.prompts, &self.cdp_ledger)
    }

    /// Guard 1b: the tab's committed origin holds an inherited `Default` grant (controlled tabs only).
    fn blocked_url(&self, browser: Option<&Browser>) -> Option<Option<String>> {
        self.permissions
            .tab_blocked_url(browser, self.isolated, self.is_preview, &self.snap, &self.prompts)
    }

    /// Advances the person's Copy image pipeline (`menu_extras.rs`): resource bytes -> isolated
    /// world -> PNG re-encode, with isolated-world DOM `<img>` fallback (for CSP `sandbox`
    /// documents such as GitHub attachments) and `BrowserHost::download_image` fallback. Any
    /// terminal failure logs a privacy-safe diagnostic and emits `EngineMsg::CopyImageFailed`.
    fn copy_image_step(&self, browser: Option<&Browser>, step: CdpPending, ok: bool, fits: bool, reply: Option<&Value>) {
        use crate::menu_extras::{
            CopyImageSource, EncodeOutcome, ResourceContent, encode_dom_image_request,
            encode_request, parse_encode_outcome, report_copy_image_failure, resource_content,
            start_download_image_fallback, world_request,
        };
        let report_fail = |url: &str, stage: &str, reason: &str| {
            report_copy_image_failure(self.tab_id, url, stage, reason, &self.out_tx);
        };
        let try_download = |url: &str, stage: &str, reason: &str| {
            if self.is_preview {
                return report_fail(url, stage, reason);
            }
            let Some(host) = browser.and_then(cef::ImplBrowser::host) else {
                return report_fail(url, stage, reason);
            };
            let tab_id = self.tab_id;
            let url_owned = url.to_owned();
            let stage_owned = stage.to_owned();
            let reason_owned = reason.to_owned();
            let out_tx = self.out_tx.clone();
            if !crate::cef_runtime::post_ui_task(move || {
                if !start_download_image_fallback(tab_id, &host, &url_owned, &out_tx) {
                    report_copy_image_failure(tab_id, &url_owned, &stage_owned, &reason_owned, &out_tx);
                }
            }) {
                report_fail(url, stage, reason);
            }
        };
        let send_next = |id: i32, pending: CdpPending, msg: String| {
            self.id_map.lock().unwrap().insert(id, pending);
            self.send_all(browser, vec![msg]);
        };
        match step {
            CdpPending::CopyImageContent { frame_id, url } => {
                if !fits {
                    return report_fail(&url, "resource", "too_large");
                }
                let source = if ok && let Some(val) = reply {
                    match resource_content(val) {
                        ResourceContent::Bytes(b64) => CopyImageSource::Bytes { b64, url },
                        ResourceContent::TooLarge => return report_fail(&url, "resource", "too_large"),
                        ResourceContent::Missing => CopyImageSource::Dom { url },
                    }
                } else {
                    // `Page.getResourceContent` fails with "No resource with given URL found" on
                    // CSP-sandboxed top-level images (e.g. GitHub attachments); fall back to
                    // drawing the frame's own `<img>` in an isolated world (#1805).
                    CopyImageSource::Dom { url }
                };
                let id = self.next_cdp_id.fetch_add(1, Ordering::Relaxed);
                send_next(id, CdpPending::CopyImageWorld { source }, world_request(id, &frame_id));
            }
            CdpPending::CopyImageWorld { source } => {
                if !fits {
                    return report_fail(source.url(), "isolated_world", "too_large");
                }
                let id = self.next_cdp_id.fetch_add(1, Ordering::Relaxed);
                let encoded = if ok && let Some(val) = reply {
                    match &source {
                        CopyImageSource::Bytes { b64, .. } => encode_request(id, val, b64),
                        CopyImageSource::Dom { url } => encode_dom_image_request(id, val, url),
                    }
                } else {
                    None
                };
                let url = source.url().to_owned();
                if let Some(msg) = encoded {
                    send_next(id, CdpPending::CopyImageEncode { url }, msg);
                } else {
                    try_download(&url, "isolated_world", "world_failed");
                }
            }
            CdpPending::CopyImageEncode { url } => {
                if !fits {
                    return report_fail(&url, "encode", "too_large");
                }
                match if ok && let Some(val) = reply { parse_encode_outcome(val) } else { EncodeOutcome::Retryable("eval_failed") } {
                    EncodeOutcome::Png(png_b64) => {
                        let _ = self.out_tx.send(EngineMsg::CopiedImage { tab_id: self.tab_id, png_b64 });
                    }
                    EncodeOutcome::TooLarge => report_fail(&url, "encode", "too_large"),
                    EncodeOutcome::Retryable(reason) => try_download(&url, "encode", reason),
                }
            }
            _ => {}
        }
    }

    /// The granted origin an agent call's `reach` touches now, on a tab Guard 1 covers.
    fn reach_granted(&self, reach: &Reach) -> Option<Option<String>> {
        if self.isolated || self.is_preview || !self.prompts.agent_driven.load(Ordering::Acquire) {
            return None;
        }
        let ledger = self.cdp_ledger.lock().unwrap();
        ledger.granted_origin(reach, &|o| self.permissions.has_inherited_default_grant(o))
    }

    /// Replaces a reply with the generic refusal when Guard 1b holds, or when a frame the call
    /// reached holds an inherited grant by the time it answers (a grant or navigation mid-flight);
    /// `true` when refused.
    fn refuse_reply(&self, browser: Option<&Browser>, request_id: u64, reach: Option<&Reach>) -> bool {
        let url = match self.blocked_url(browser) {
            Some(url) => url,
            None => match reach.and_then(|r| self.reach_granted(r)) {
                Some(origin) => origin,
                None => return false,
            },
        };
        let _ = self.out_tx.send(EngineMsg::ControlledPermissionRefused { tab_id: self.tab_id, url });
        send_cdp_err(&self.out_tx, self.tab_id, request_id, crate::permissions::INHERITED_PERMISSION_MSG);
        true
    }

    /// CEF's DevTools observer list forbids re-entrancy, so nothing is sent from a callback: the
    /// messages wait in the ledger's outbox for [`crate::cdp_ledger::flush_outbox`] after this loop
    /// turn, and an immediate `Event::Pump(0)` wakes the loop outside busy windows (e.g. macOS idle).
    fn release_trace_start(&self, browser: Option<&Browser>, end_chromium: bool) {
        self.prompts.trace_pid.store(0, Ordering::Release);
        self.prompt_shared.release_trace(self.tab_id);
        if end_chromium {
            let id = self.next_cdp_id.fetch_add(1, Ordering::Relaxed);
            let msg = json!({ "id": id, "method": "Tracing.end", "params": {} }).to_string();
            self.send_all(browser, vec![msg]);
        }
    }

    fn dispatch_ready_first_load(&self, browser: Option<&Browser>) {
        dispatch_ready_first_load(
            self.tab_id,
            browser,
            &self.clipboard_gate,
            &self.prompts,
            &self.deferred_initial,
            &self.snap,
            &self.out_tx,
            &self.events,
        );
    }

    fn send_all(&self, _browser: Option<&Browser>, messages: Vec<String>) {
        if !messages.is_empty() {
            self.cdp_ledger.lock().unwrap().outbox.extend(messages);
            let _ = self.events.send(crate::Event::Pump(0));
        }
    }

    fn too_big(&self, request_id: u64, max_bytes: usize) {
        send_cdp_err(
            &self.out_tx,
            self.tab_id,
            request_id,
            format!("CDP response exceeded maximum allowed size ({max_bytes} bytes)."),
        );
    }

    /// Re-checks the tab at reply time so an extension frame appearing mid-flight never leaks into
    /// a response (`review-rd274.md` Round-5 §2): a raw call is refused on any extension frame, a
    /// typed call on a whole extension tab or when the ledger's after-check fails.
    #[allow(clippy::too_many_arguments)]
    fn finish_reply(
        &self,
        browser: Option<&Browser>,
        request_id: u64,
        typed: Option<(Post, Option<String>)>,
        grants_checked: bool,
        is_tracing_start: bool,
        ok: bool,
        mut val: Value,
    ) {
        // A hit test answers with the frame under the point, which the call itself never named.
        if grants_checked
            && let Some((Post::Hit, _)) = &typed
            && let Some(fid) = val.get("frameId").and_then(Value::as_str)
            && self.refuse_reply(browser, request_id, Some(&Reach::Frames(vec![fid.to_owned()])))
        {
            return;
        }
        let surface = self.surface(browser);
        let refused = match &typed {
            None => surface != crate::engine::Surface::Clean,
            Some(_) => surface == crate::engine::Surface::WholeTab,
        };
        let (checked, wake) = if refused {
            (Err(EXTENSION_SURFACE.to_owned()), false)
        } else if let (Some((post, sid)), true) = (&typed, ok) {
            let mut ledger = self.cdp_ledger.lock().unwrap();
            let before = ledger.outbox.len();
            let res = ledger.finish_typed(post, sid.as_deref(), &mut val);
            (res, ledger.outbox.len() > before)
        } else {
            (Ok(()), false)
        };
        if wake {
            let _ = self.events.send(crate::Event::Pump(0));
        }
        if is_tracing_start && (!ok || checked.is_err()) {
            self.release_trace_start(browser, ok);
        }
        let (ok, result) = match checked {
            Ok(()) => (ok, val),
            Err(message) => (false, json!({ "message": message })),
        };
        send_cdp_reply(&self.out_tx, self.tab_id, request_id, ok, result);
    }
}