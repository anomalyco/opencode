//! CDP session attachment, service worker / extension page shim injection, SW restart handling,
//! default-world & off-origin binding enforcement, bounded probe/timeout handling, and
//! deterministic Chromium `tabId` probing.

#![forbid(unsafe_code)]

mod bindings;
mod replies;

use std::time::Instant;

use serde_json::{Value, json};

use super::manifest::{extension_id_from_target_url, extension_id_from_url};
use super::{AttachedSession, ExecutionContextMeta, ExpectedTarget, ExtEffect, ExtensionHost, SessionKind, shim_source};

const MAX_METRIC_SAMPLES: usize = 256;

impl ExtensionHost {
    pub fn on_cdp_message(&mut self, msg: Value) -> Vec<ExtEffect> {
        let mut effects = Vec::new();
        if let Some(id) = msg.get("id").and_then(Value::as_i64) {
            return self.handle_cdp_reply(id, &msg);
        }
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            return effects;
        };
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let session_id = msg.get("sessionId").and_then(Value::as_str).map(str::to_owned);

        match method {
            "Target.attachedToTarget" => effects.extend(self.handle_attached(&params)),
            "Target.detachedFromTarget" => {
                if let Some(sid) = params.get("sessionId").and_then(Value::as_str) {
                    self.cleanup_detached_session(sid);
                }
            }
            "Runtime.exceptionThrown" => {
                if let Some(sid) = session_id
                    && let Some(ext_id) = self
                        .sessions
                        .get(&sid)
                        .filter(|s| s.kind == SessionKind::ServiceWorker)
                        .map(|s| s.ext_id.clone())
                {
                    self.metrics.sw_uncaught_exceptions += 1;
                    if self.metrics.sw_exception_samples.len() < 16 {
                        let details = params.get("exceptionDetails");
                        let desc = details
                            .and_then(|d| d.pointer("/exception/description").or_else(|| d.get("text")))
                            .and_then(Value::as_str)
                            .unwrap_or("uncaught exception");
                        let sample: String = format!("{ext_id}: {desc}").chars().take(200).collect();
                        self.metrics.sw_exception_samples.push(sample);
                    }
                }
            }
            "Fetch.requestPaused" => {
                if let Some(sid) = session_id
                    && let Some(req_id) = params.get("requestId").and_then(Value::as_str)
                {
                    // Any request matching our `file://*` / `blob:file://*` Fetch patterns from
                    // an extension service worker, offscreen document, or extension page fails
                    // closed immediately (`review-rd274.md` §2).
                    let _ = self.send_cdp(
                        "Fetch.failRequest",
                        json!({ "requestId": req_id, "errorReason": "BlockedByClient" }),
                        Some(&sid),
                    );
                }
            }
            "Page.frameNavigated" => {
                if let Some(sid) = session_id
                    && let Some(frame) = params.get("frame")
                    && frame.get("parentId").is_none()
                    && let Some(url) = frame.get("url").and_then(Value::as_str)
                {
                    let frame_id = frame.get("id").and_then(Value::as_str).map(str::to_owned);
                    let should_detach = match self.sessions.get_mut(&sid) {
                        Some(sess) if sess.kind != SessionKind::ServiceWorker => {
                            if extension_id_from_url(url) == Some(sess.ext_id.as_str()) {
                                sess.main_frame_id = frame_id;
                                sess.url = url.to_owned();
                                false
                            } else {
                                // Main frame left `chrome-extension://<ext_id>/` (or an initially
                                // blank target turned out to be a web/isolated tab): detach NOW.
                                true
                            }
                        }
                        _ => false,
                    };
                    if should_detach {
                        self.detach_session(&sid);
                    }
                }
            }
            "Runtime.executionContextCreated" => {
                if let Some(sid) = session_id
                    && let Some(ctx) = params.get("context")
                    && let Some(ctx_id) = ctx.get("id").and_then(Value::as_i64)
                    && let Some(sess) = self.sessions.get_mut(&sid)
                {
                    let origin = ctx.get("origin").and_then(Value::as_str).unwrap_or("").trim_end_matches('/').to_owned();
                    let aux = ctx.get("auxData");
                    let (is_default, ctx_type, frame_id) = if sess.kind == SessionKind::ServiceWorker {
                        (true, "default".to_owned(), None)
                    } else {
                        let def = aux.and_then(|a| a.get("isDefault")).and_then(Value::as_bool).unwrap_or(false);
                        let ty = aux.and_then(|a| a.get("type")).and_then(Value::as_str).unwrap_or("").to_owned();
                        let fid = aux.and_then(|a| a.get("frameId")).and_then(Value::as_str).map(str::to_owned);
                        if def
                            && ty == "default"
                            && sess.main_frame_id.is_none()
                            && extension_id_from_url(&origin) == Some(sess.ext_id.as_str())
                        {
                            sess.main_frame_id = fid.clone();
                        }
                        (def, ty, fid)
                    };
                    self.execution_contexts.insert(
                        (sid, ctx_id),
                        ExecutionContextMeta { origin, is_default, ctx_type, frame_id },
                    );
                }
            }
            "Runtime.executionContextDestroyed" => {
                if let Some(sid) = session_id
                    && let Some(ctx_id) = params.get("executionContextId").and_then(Value::as_i64)
                {
                    self.execution_contexts.remove(&(sid.clone(), ctx_id));
                    if self.sessions.get(&sid).is_some_and(|s| s.kind == SessionKind::ServiceWorker)
                        && !self.execution_contexts.keys().any(|(s, _)| s == &sid)
                    {
                        self.remove_session_subscribers(&sid);
                    }
                }
            }
            "Runtime.executionContextsCleared" => {
                if let Some(sid) = session_id {
                    self.execution_contexts.retain(|(s, _), _| s != &sid);
                    if self.sessions.get(&sid).is_some_and(|s| s.kind == SessionKind::ServiceWorker) {
                        self.remove_session_subscribers(&sid);
                    }
                }
            }
            "Inspector.targetCrashed" => {
                if let Some(sid) = session_id
                    && let Some(sess) = self.sessions.get_mut(&sid)
                {
                    sess.reset_setup();
                    self.clear_session_tracking(&sid);
                }
            }
            "Inspector.targetReloadedAfterCrash" => {
                if let Some(sid) = session_id
                    && let Some((kind, is_iframe)) = self.sessions.get_mut(&sid).map(|sess| {
                        sess.attach_started = Instant::now();
                        sess.pause_started = None;
                        sess.was_paused = true;
                        sess.reset_setup();
                        (sess.kind, sess.is_iframe)
                    })
                {
                    self.clear_session_tracking(&sid);
                    // `Runtime.runIfWaitingForDebugger` is deferred until BOTH `fetch_id` AND every
                    // setup command in the batch reply cleanly (READER-7 #592 R1).
                    self.send_session_setup_batch(&sid, kind, is_iframe, true);
                }
            }
            "Debugger.paused" => {
                if let Some(sid) = session_id
                    && let Some((kind, ext_id)) = self.sessions.get(&sid).map(|s| (s.kind, s.ext_id.clone()))
                {
                    let perms = self.extensions.get(&ext_id).map(|e| e.manifest.permissions.as_slice()).unwrap_or(&[]);
                    let code = shim_source(kind == SessionKind::PopupPage, perms);
                    let pause_now = Instant::now();
                    let eval_id = self.send_cdp(
                        "Runtime.evaluate",
                        json!({ "expression": code, "returnByValue": true }),
                        Some(&sid),
                    );
                    if let Some(s) = self.sessions.get_mut(&sid) {
                        s.pause_started = Some(pause_now);
                        s.pending_shim_eval_id = Some(eval_id);
                    }
                }
            }
            "Runtime.bindingCalled" => {
                if let Some(sid) = session_id {
                    effects.extend(self.handle_binding_event(&sid, &params));
                }
            }
            "Page.loadEventFired" => {
                if let Some(sid) = session_id
                    && self.sessions.get(&sid).is_some_and(|s| s.kind == SessionKind::SeedProbe)
                    && self.seed_eval_id.is_none()
                {
                    let eval_id = self.send_cdp(
                        "Runtime.evaluate",
                        json!({
                            "expression": "new Promise(r => chrome.tabs.getCurrent(t => r(t ? t.id : -1)))",
                            "awaitPromise": true,
                            "returnByValue": true
                        }),
                        Some(&sid),
                    );
                    self.seed_eval_id = Some(eval_id);
                }
            }
            _ => {}
        }
        effects
    }

    fn send_session_setup_batch(&mut self, sid: &str, kind: SessionKind, is_iframe: bool, send_resume: bool) {
        let fetch_id = self.alloc_id();
        self.pending_fetch_resume.insert(fetch_id, (sid.to_owned(), send_resume));
        let batch = match kind {
            SessionKind::ServiceWorker => vec![
                self.setup_cmd(sid, "Runtime.enable", json!({})),
                auto_attach_cmd(self.alloc_setup_id(sid), sid),
                self.setup_cmd(sid, "Runtime.addBinding", json!({ "name": "__ocExtCall" })),
                self.setup_cmd(sid, "Debugger.enable", json!({})),
                self.setup_cmd(sid, "EventBreakpoints.setInstrumentationBreakpoint", json!({ "eventName": "scriptFirstStatement" })),
                fetch_enable_cmd(fetch_id, sid),
            ],
            SessionKind::FileGuardOnly => {
                let mut cmds = vec![auto_attach_cmd(self.alloc_setup_id(sid), sid)];
                if is_iframe {
                    // Neutralize native `chrome.tabs`/`windows`/etc. inside extension iframes while
                    // keeping `chrome.runtime` native (never installs `__ocExtCall`, READER-12 C2 / #592 R2).
                    cmds.push(self.setup_cmd(sid, "Page.enable", json!({})));
                    cmds.push(self.setup_cmd(sid, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": IFRAME_LOCKDOWN_JS })));
                }
                cmds.push(fetch_enable_cmd(fetch_id, sid));
                cmds
            }
            SessionKind::ExtensionPage | SessionKind::PopupPage | SessionKind::SeedProbe => {
                let mut cmds = vec![
                    self.setup_cmd(sid, "Runtime.enable", json!({})),
                    self.setup_cmd(sid, "Page.enable", json!({})),
                    auto_attach_cmd(self.alloc_setup_id(sid), sid),
                ];
                if kind != SessionKind::SeedProbe {
                    let ext_id = self.sessions.get(sid).map(|s| s.ext_id.clone()).unwrap_or_default();
                    let perms = self.extensions.get(&ext_id).map(|e| e.manifest.permissions.as_slice()).unwrap_or(&[]);
                    let code = shim_source(kind == SessionKind::PopupPage, perms);
                    cmds.push(self.setup_cmd(sid, "Runtime.addBinding", json!({ "name": "__ocExtCall" })));
                    cmds.push(self.setup_cmd(sid, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": code })));
                }
                cmds.push(fetch_enable_cmd(fetch_id, sid));
                cmds
            }
        };
        // Resume happens strictly in `handle_cdp_reply` after all setup commands + `fetch_id` confirm.
        self.pipe.send_batch(&batch);
    }

    fn consume_expected_for_ext(&mut self, ext_id: &str, url: &str) -> Option<SessionKind> {
        let is_manifest = url.ends_with("/manifest.json") && self.seed_session_id.is_none();
        let pos = self.expected_targets.iter().position(|t| match t {
            ExpectedTarget::SeedProbe { ext_id: id } => is_manifest && id == ext_id,
            ExpectedTarget::Popup { ext_id: id } | ExpectedTarget::ExtensionPage { ext_id: id } => !is_manifest && id == ext_id,
            _ => false,
        });
        pos.and_then(|i| match self.expected_targets.remove(i)? {
            ExpectedTarget::SeedProbe { .. } => Some(SessionKind::SeedProbe),
            ExpectedTarget::Popup { .. } => Some(SessionKind::PopupPage),
            ExpectedTarget::ExtensionPage { .. } => Some(SessionKind::ExtensionPage),
            _ => None,
        })
    }

    fn handle_attached(&mut self, params: &Value) -> Vec<ExtEffect> {
        let mut effects = Vec::new();
        let Some(sid) = params.get("sessionId").and_then(Value::as_str) else {
            return effects;
        };
        let waiting = params.get("waitingForDebugger").and_then(Value::as_bool).unwrap_or(false);
        let tinfo = params.get("targetInfo").unwrap_or(&Value::Null);
        let ttype = tinfo.get("type").and_then(Value::as_str).unwrap_or("");
        let target_id = tinfo.get("targetId").and_then(Value::as_str).unwrap_or("").to_owned();
        let url = tinfo.get("url").and_then(Value::as_str).unwrap_or("");

        // 1. Extension service worker: match strictly by verified extension ID.
        if ttype == "service_worker"
            && let Some(ext_id) = extension_id_from_url(url)
            && self.extensions.contains_key(ext_id)
        {
            // Never attach a second concurrent CDP session to the same service-worker target
            // (e.g. from a child page's `Target.setAutoAttach` when the browser target already
            // attached it), which causes competing `Debugger`/`Runtime.evaluate` races.
            // Until BOTH the primary session's `Fetch.enable` confirms (`fetch_confirmed == true`)
            // AND post-load `verify_extension_file_access_disabled` passes (`ext.loaded == true`),
            // hold this duplicate quiet (never resuming it); if either fails or never confirms,
            // the worker stays paused forever (fail closed).
            if !target_id.is_empty()
                && let Some(primary_fetch_confirmed) = self
                    .sessions
                    .values()
                    .find(|s| s.kind == SessionKind::ServiceWorker && s.target_id == target_id)
                    .map(|s| s.fetch_confirmed)
            {
                let ext_loaded = self.extensions.get(ext_id).is_some_and(|e| e.loaded);
                if !primary_fetch_confirmed || !ext_loaded {
                    let list = self.deferred_dup_sw_detaches.entry(target_id).or_default();
                    if list.len() < 64 {
                        list.push((sid.to_owned(), waiting));
                    }
                } else {
                    self.resume_and_detach(sid, waiting);
                }
                return effects;
            }
            let ext_id = ext_id.to_owned();
            self.sessions.insert(
                sid.to_owned(),
                AttachedSession::new(ext_id.clone(), target_id, SessionKind::ServiceWorker, url.to_owned(), waiting, false),
            );
            if waiting {
                // Track every pre-resume setup command + `Fetch.enable` so resume fires strictly
                // after all confirm cleanly (fail-closed on any setup error, READER-7 #592 R1).
                self.send_session_setup_batch(sid, SessionKind::ServiceWorker, false, true);
            } else {
                let fetch_id = self.alloc_id();
                self.pending_fetch_resume.insert(fetch_id, (sid.to_owned(), false));
                let eval_id = self.alloc_id();
                if let Some(s) = self.sessions.get_mut(sid) {
                    s.pause_started = Some(Instant::now());
                    s.pending_shim_eval_id = Some(eval_id);
                }
                let perms = self.extensions.get(&ext_id).map(|e| e.manifest.permissions.as_slice()).unwrap_or(&[]);
                let code = shim_source(false, perms);
                let batch = vec![
                    self.setup_cmd(sid, "Runtime.enable", json!({})),
                    auto_attach_cmd(self.alloc_setup_id(sid), sid),
                    fetch_enable_cmd(fetch_id, sid),
                    self.setup_cmd(sid, "Runtime.addBinding", json!({ "name": "__ocExtCall" })),
                    json!({ "id": eval_id, "sessionId": sid, "method": "Runtime.evaluate", "params": { "expression": code, "returnByValue": true } }),
                ];
                self.pipe.send_batch(&batch);
            }
            effects.extend(self.maybe_start_seed_probe());
            return effects;
        }

        // Extension dedicated/shared workers (including `blob:chrome-extension://<id>/...` workers)
        // and extension iframes: attach ONLY `Target.setAutoAttach` + `Fetch.enable`
        // (never install `__ocExtCall` or `shim.js`), and await `Fetch.enable`'s reply before
        // resuming (`review-rd274.md` Round-2 §1a-c & Round-3 §1).
        if matches!(ttype, "worker" | "shared_worker" | "iframe")
            && let Some(ext_id) = extension_id_from_target_url(url)
            && self.extensions.contains_key(ext_id)
        {
            let is_iframe = ttype == "iframe";
            self.sessions.insert(
                sid.to_owned(),
                AttachedSession::new(ext_id.to_owned(), target_id, SessionKind::FileGuardOnly, url.to_owned(), false, is_iframe),
            );
            self.send_session_setup_batch(sid, SessionKind::FileGuardOnly, is_iframe, waiting);
            return effects;
        }

        // Never attach shims to iframes, dedicated/shared workers, or non-page targets;
        // include MV2 `background_page` so it is never detached unshimmed (READER-12 #441).
        let is_page_like = matches!(ttype, "page" | "other" | "background_page");
        let ext_target = if is_page_like
            && let Some(ext_id) = extension_id_from_target_url(url)
            && self.extensions.contains_key(ext_id)
        {
            // Identity match: also consume any matching queued expected target so it is never stranded.
            let kind = self.consume_expected_for_ext(ext_id, url).unwrap_or_else(|| {
                if url.ends_with("/manifest.json") && self.seed_session_id.is_none() {
                    SessionKind::SeedProbe
                } else {
                    SessionKind::ExtensionPage
                }
            });
            Some((ext_id.to_owned(), kind))
        } else if is_page_like && (url.is_empty() || url == "about:blank") {
            match self.expected_targets.pop_front() {
                Some(ExpectedTarget::Popup { ext_id }) if self.extensions.contains_key(&ext_id) => Some((ext_id, SessionKind::PopupPage)),
                Some(ExpectedTarget::ExtensionPage { ext_id }) if self.extensions.contains_key(&ext_id) => Some((ext_id, SessionKind::ExtensionPage)),
                Some(ExpectedTarget::SeedProbe { ext_id }) if self.extensions.contains_key(&ext_id) => Some((ext_id, SessionKind::SeedProbe)),
                _ => None,
            }
        } else {
            None
        };

        if let Some((ext_id, kind)) = ext_target {
            self.sessions.insert(
                sid.to_owned(),
                AttachedSession::new(ext_id, target_id, kind, url.to_owned(), false, false),
            );
            if kind != SessionKind::SeedProbe
                && let Some(s) = self.sessions.get(sid)
            {
                self.metrics.page_boots += 1;
                push_bounded(&mut self.metrics.page_attach_to_resume_us, s.attach_started.elapsed().as_micros() as u64);
            }
            self.send_session_setup_batch(sid, kind, false, waiting);
            return effects;
        }

        // Regular web tabs, isolated tabs, iframes, site workers: resume & detach immediately.
        // Consume one matching queued `WebTab`/`IsolatedTab` when a page-like non-empty web tab
        // attaches so stale web expectations never desync a later pre-commit extension page.
        if is_page_like
            && !url.is_empty()
            && url != "about:blank"
            && let Some(pos) = self
                .expected_targets
                .iter()
                .position(|t| matches!(t, ExpectedTarget::WebTab | ExpectedTarget::IsolatedTab))
        {
            self.expected_targets.remove(pos);
        }
        self.resume_and_detach(sid, waiting);
        effects
    }

    pub(super) fn on_pipe_closed(&mut self) -> Vec<ExtEffect> {
        let mut effects = Vec::new();
        self.probe_in_flight.clear();
        self.pending_rpcs.clear();
        for (ext_id, ids) in std::mem::take(&mut self.notifications) {
            effects.extend(ids.into_iter().map(|notif_id| ExtEffect::NotificationClear { ext_id: ext_id.clone(), notif_id }));
        }
        if !self.filters_ready_emitted {
            self.filters_ready_emitted = true;
            effects.push(ExtEffect::FiltersReady);
        }
        for ext_id in std::mem::take(&mut self.pending_uninstall_cmd)
            .into_values()
            .chain(std::mem::take(&mut self.pending_uninstall_upgrade).into_values())
        {
            effects.push(ExtEffect::uninstall_err(ext_id, "Extension CDP pipe closed."));
        }
        for ext_id in std::mem::take(&mut self.pending_reload_cmd).into_values() {
            self.extensions.remove(&ext_id);
            effects.push(ExtEffect::reload_err(ext_id, "Extension CDP pipe closed."));
        }
        effects
    }

    fn detach_session(&mut self, sid: &str) {
        self.cleanup_detached_session(sid);
        let _ = self.send_cdp("Target.detachFromTarget", json!({ "sessionId": sid }), None);
    }

    fn clear_session_tracking(&mut self, sid: &str) {
        self.execution_contexts.retain(|(s, _), _| s != sid);
        self.pending_setup_cmds.retain(|_, s| s != sid);
        self.pending_fetch_resume.retain(|_, (s, _)| s != sid);
        self.pending_loaded_resume.retain(|(s, _)| s != sid);
        self.remove_session_subscribers(sid);
    }

    fn cleanup_detached_session(&mut self, sid: &str) {
        if let Some(removed) = self.sessions.remove(sid)
            && removed.kind == SessionKind::ServiceWorker
            && !removed.target_id.is_empty()
            && let Some(dups) = self.deferred_dup_sw_detaches.remove(&removed.target_id)
        {
            // Primary SW detached before `Fetch.enable` confirmed: detach any queued duplicate
            // sessions WITHOUT sending `Runtime.runIfWaitingForDebugger` (fail closed).
            for (dup_sid, _) in dups {
                let _ = self.send_cdp("Target.detachFromTarget", json!({ "sessionId": dup_sid }), None);
            }
        }
        self.deferred_dup_sw_detaches.retain(|_, list| {
            list.retain(|(dup_sid, _)| dup_sid != sid);
            !list.is_empty()
        });
        self.clear_session_tracking(sid);
        self.failed_probe_sessions.remove(sid);
        if let Some(ext_id) = self.probe_in_flight.iter().find(|(_, p)| p.sid == sid).map(|(id, _)| id.clone()) {
            self.probe_in_flight.remove(&ext_id);
            self.trigger_tab_id_probe_for(&ext_id);
        }
    }

    fn remove_session_subscribers(&mut self, sid: &str) {
        self.subscribers.retain(|_, by_ext| {
            by_ext.retain(|_, set| {
                set.remove(sid);
                !set.is_empty()
            });
            !by_ext.is_empty()
        });
    }

    fn alloc_setup_id(&mut self, sid: &str) -> i64 {
        let id = self.alloc_id();
        self.pending_setup_cmds.insert(id, sid.to_owned());
        if let Some(sess) = self.sessions.get_mut(sid) {
            sess.setup_pending = sess.setup_pending.saturating_add(1);
        }
        id
    }

    fn session_cmd(&mut self, sid: &str, method: &str, params: Value) -> Value {
        json!({ "id": self.alloc_id(), "sessionId": sid, "method": method, "params": params })
    }

    fn setup_cmd(&mut self, sid: &str, method: &str, params: Value) -> Value {
        json!({ "id": self.alloc_setup_id(sid), "sessionId": sid, "method": method, "params": params })
    }

    fn push_resume_and_detach(&mut self, batch: &mut Vec<Value>, sid: &str, waiting: bool) {
        if waiting {
            batch.push(self.session_cmd(sid, "Runtime.runIfWaitingForDebugger", json!({})));
        }
        batch.push(json!({ "id": self.alloc_id(), "method": "Target.detachFromTarget", "params": { "sessionId": sid } }));
    }

    fn resume_and_detach(&mut self, sid: &str, waiting: bool) {
        let mut batch = Vec::new();
        self.push_resume_and_detach(&mut batch, sid, waiting);
        self.pipe.send_batch(&batch);
    }

    fn try_complete_session_setup(&mut self, sid: &str) {
        let ready = self.sessions.get_mut(sid).and_then(|sess| {
            if sess.setup_failed || sess.setup_pending > 0 {
                return None;
            }
            let should_resume = sess.resume_when_ready.take()?;
            sess.fetch_confirmed = true;
            Some((sess.ext_id.clone(), should_resume))
        });
        if let Some((ext_id, should_resume)) = ready {
            if self.extensions.get(&ext_id).is_some_and(|e| e.loaded) {
                self.resume_confirmed_session(sid, should_resume);
            } else if !self.pending_loaded_resume.iter().any(|(s, _)| s == sid) {
                self.pending_loaded_resume.push((sid.to_owned(), should_resume));
            }
        }
    }

    fn resume_confirmed_session(&mut self, sid: &str, should_resume: bool) {
        let sw_tid = self
            .sessions
            .get(sid)
            .filter(|s| s.kind == SessionKind::ServiceWorker && !s.target_id.is_empty())
            .map(|s| s.target_id.clone());
        if should_resume {
            let _ = self.send_cdp("Runtime.runIfWaitingForDebugger", json!({}), Some(sid));
        }
        // Now that BOTH `Fetch.enable` + `scriptFirstStatement` AND post-load verification
        // (`ext.loaded == true`) have confirmed, safely release and detach any duplicate SW
        // sessions held for this target so Chromium's waitForDebugger throttle never deadlocks.
        if let Some(tid) = sw_tid
            && let Some(dups) = self.deferred_dup_sw_detaches.remove(&tid)
        {
            let mut batch = Vec::new();
            for (dup_sid, dup_waiting) in dups {
                self.push_resume_and_detach(&mut batch, &dup_sid, dup_waiting);
            }
            self.pipe.send_batch(&batch);
        }
    }

    fn resume_sessions_loaded_for(&mut self, ext_id: &str) {
        let mut remaining = Vec::new();
        let mut to_resume = Vec::new();
        for (sid, should_resume) in std::mem::take(&mut self.pending_loaded_resume) {
            if self.sessions.get(&sid).is_some_and(|s| s.ext_id == ext_id) {
                to_resume.push((sid, should_resume));
            } else if self.sessions.contains_key(&sid) {
                remaining.push((sid, should_resume));
            }
        }
        self.pending_loaded_resume = remaining;
        for (sid, should_resume) in to_resume {
            self.resume_confirmed_session(&sid, should_resume);
        }
    }

    fn drop_loaded_resumes_for(&mut self, ext_id: &str) {
        self.pending_loaded_resume
            .retain(|(sid, _)| self.sessions.get(sid).is_some_and(|s| s.ext_id != ext_id));
    }
}

const IFRAME_LOCKDOWN_JS: &str = r#"(() => {
  const allowed = new Set(["runtime", "i18n", "storage", "dom"]);
  const alwaysLock = [
    "tabs", "windows", "action", "browserAction", "pageAction", "contextMenus", "webNavigation",
    "downloads", "management", "notifications", "permissions", "history", "bookmarks", "sessions",
    "privacy", "fontSettings", "identity", "sidePanel", "search", "contentSettings",
    "desktopCapture", "tabCapture", "pageCapture", "webAuthenticationProxy", "browsingData",
    "system", "userScripts", "tts", "ttsEngine", "debugger", "proxy", "topSites", "readingList",
    "tabGroups", "omnibox", "devtools", "extension", "commands", "webRequest",
    "declarativeNetRequest", "scripting", "offscreen", "cookies", "alarms", "idle", "power",
    "app", "csi", "loadTimes", "gcm", "instanceID", "declarativeContent"
  ];
  const lockProp = (obj, prop) => {
    try { Object.defineProperty(obj, prop, { value: undefined, configurable: false, enumerable: false, writable: false }); } catch {}
  };
  for (const rootName of ["chrome", "browser"]) {
    let root;
    try { root = globalThis[rootName]; } catch { continue; }
    if (!root || typeof root !== "object") continue;
    let keys = [];
    try { keys = Object.getOwnPropertyNames(root); } catch {}
    for (const k of keys) {
      if (!allowed.has(k)) lockProp(root, k);
    }
    for (const api of alwaysLock) lockProp(root, api);
    try {
      const rt = root.runtime;
      if (rt && typeof rt === "object") {
        lockProp(rt, "connectNative");
        lockProp(rt, "sendNativeMessage");
      }
    } catch {}
  }
})();"#;

fn push_bounded(vec: &mut Vec<u64>, val: u64) {
    if vec.len() < MAX_METRIC_SAMPLES {
        vec.push(val);
    }
}

fn valid_chromium_id(id: i64) -> Option<i32> {
    (id > 0 && id < (i32::MAX - 1024) as i64).then_some(id as i32)
}

fn fetch_enable_cmd(id: i64, sid: &str) -> Value {
    json!({
        "id": id,
        "sessionId": sid,
        "method": "Fetch.enable",
        "params": {
            "patterns": [
                { "urlPattern": "file://*" },
                { "urlPattern": "blob:file://*" },
                { "urlPattern": "filesystem:file://*" }
            ]
        }
    })
}

fn auto_attach_cmd(id: i64, sid: &str) -> Value {
    json!({
        "id": id,
        "sessionId": sid,
        "method": "Target.setAutoAttach",
        "params": { "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true }
    })
}