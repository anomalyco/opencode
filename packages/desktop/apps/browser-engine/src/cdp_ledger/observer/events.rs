//! Inbound CDP event filtering, gate observation, and permission/clipboard ask verdicts.

use std::sync::atomic::Ordering;

use cef::Browser;
use serde_json::{Value, json};

use crate::wire::EngineMsg;

use super::super::scanner::scrub_preview_urls;
use super::TabCdpObserver;

impl TabCdpObserver {
    fn emit_cdp_event(&self, method: impl Into<String>, params: Value, session_id: Option<String>) {
        let _ = self.out_tx.send(EngineMsg::CdpEvent {
            tab_id: self.tab_id,
            method: method.into(),
            params,
            session_id,
        });
    }

    pub(super) fn handle_cdp_event(
        &self,
        browser: Option<&Browser>,
        method: String,
        session_id: Option<String>,
        mut params: Value,
    ) {
        if method == "Overlay.inspectNodeRequested"
            && let Some(backend_id) = params["backendNodeId"].as_i64()
        {
            self.internal_picked.lock().unwrap().push(backend_id);
        }
        if method == "Target.detachedFromTarget"
            && let Some(detached_sid) = params.get("sessionId").and_then(Value::as_str)
        {
            let (evict, wake) = self
                .input_guard
                .lock()
                .unwrap()
                .abort_session(self.tab_id, detached_sid, &self.out_tx);
            self.evict_and_wake(evict, wake);
        }
        // The ledger sees every event first; a paused child's resume goes out from here,
        // before any filter below.
        let (mut obs, app_attached) = {
            let mut ledger = self.cdp_ledger.lock().unwrap();
            let obs = ledger.observe_event(&method, &params, session_id.as_deref());
            (obs, ledger.app_attached)
        };
        if let Some(child_sid) = obs.new_web_session.as_deref() {
            // Attach the passkey wrapper (and renderer file-chooser intercept when controlled
            // or preview) on the paused OOPIF BEFORE `Runtime.runIfWaitingForDebugger` (the
            // last message in `obs.send`), matching `chromium.ts:619`.
            let resume = obs.send.pop();
            obs.send.extend(self.passkeys.attach_messages(Some(child_sid)));
            obs.send.extend(self.media_gate.attach_messages(Some(child_sid)));
            obs.send.extend(self.notification_gate.attach_messages(Some(child_sid)));
            obs.send.extend(self.clipboard_gate.attach_messages(Some(child_sid)));
            if self.is_preview || self.prompts.agent_owns_dialogs() {
                obs.send.push(self.passkeys.file_chooser_intercept_msg(true, Some(child_sid)));
            }
            if let Some(r) = resume {
                obs.send.push(r);
            }
        }
        // Only a picker the intercept cancelled is reported (official `file-choosers.ts:9-11`).
        if method == "Page.fileChooserOpened" && (self.is_preview || self.prompts.agent_owns_dialogs()) {
            let _ = self.out_tx.send(EngineMsg::FileChooserBlocked { tab_id: self.tab_id });
        }
        let (pk_send, pk_consumed) =
            self.passkeys.observe_event(&method, &params, session_id.as_deref(), &self.snap, &self.out_tx);
        obs.send.extend(pk_send);
        let mg = self.media_gate.observe_event(&method, &params, session_id.as_deref());
        if let Some(audible) = mg.snap_audible_changed {
            let mut s = self.snap.lock().unwrap();
            if s.audible != audible {
                s.audible = audible;
                let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
            }
        }
        if let Some(audible) = mg.playback_audible_changed {
            let _ = self.events.send(crate::Event::TabMeta {
                tab_id: self.tab_id, url: None, title: None, loading: None, audible: Some(audible),
            });
        }
        if let Some(ask) = mg.ask
            && let Some(deny) = self.hold_media_ask(browser, ask)
        {
            obs.send.push(deny);
        }
        let (ng_consumed, ng_effect) = self.notification_gate.observe_event(&method, &params, session_id.as_deref());
        match ng_effect {
            // `page:<tab>` keeps them apart from extensions' own; the origin goes under the
            // page's text, so a page can't pass for the app or another site.
            Some(crate::notification_gate::NotificationEffect::Show { notif_id, origin, title, body }) => {
                let host = url::Url::parse(&origin)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .unwrap_or(origin);
                let _ = self.out_tx.send(EngineMsg::ExtensionNotificationShow {
                    ext_id: format!("page:{}", self.tab_id),
                    ext_name: title,
                    notif_id,
                    body: if body.is_empty() { host } else { format!("{body}\n{host}") },
                });
            }
            Some(crate::notification_gate::NotificationEffect::Close { notif_id }) => {
                let _ = self.out_tx.send(EngineMsg::ExtensionNotificationClear {
                    ext_id: format!("page:{}", self.tab_id),
                    notif_id,
                });
            }
            None => {}
        }
        let (cb_consumed, cb_sync, cb_ask) =
            self.clipboard_gate.observe_event(&method, &params, session_id.as_deref());
        obs.send.extend(cb_sync);
        if let Some(ask) = cb_ask {
            obs.send.push(self.answer_clipboard_ask(browser, ask));
        }
        self.send_all(browser, obs.send);
        if pk_consumed || mg.consumed || ng_consumed || cb_consumed || !app_attached {
            return;
        }
        for (frame_id, sid) in obs.excluded {
            self.emit_cdp_event("Rune.frameExcluded", json!({ "frameId": frame_id, "sessionId": sid }), None);
        }
        let whole_tab = self.surface(browser) == crate::engine::Surface::WholeTab;
        let blocked = self.blocked_url(browser).is_some();
        if !whole_tab && !blocked {
            for (attach, parent_sid) in obs.announce {
                self.emit_cdp_event("Target.attachedToTarget", attach, parent_sid);
            }
        }
        // `#274` Round-5 §4: with extensions active, `Page.*` events stay in the engine (frames
        // reach the app through pruned `Page.getFrameTree` replies), and pop-up/navigation
        // requests are never forwarded.
        if !obs.forward
            || method.starts_with("ServiceWorker.")
            || (self.extensions_active && method.starts_with("Page."))
            || matches!(method.as_str(), "Page.frameRequestedNavigation" | "Page.windowOpen")
            || whole_tab
            || blocked
        {
            return;
        }
        // Browser-wide CDP trace isolation (official `packages/gui-plugins/src/browser/profiling.ts:221-240`):
        // filter `Tracing.dataCollected` strictly to this tab's renderer OS PID before events
        // ever cross IPC (zero browser/GPU/other-tab/remote/preview events).
        if method == "Tracing.dataCollected" {
            let target_pid = self.prompts.trace_pid.load(Ordering::Acquire);
            if target_pid == 0 {
                return;
            }
            let want = u64::from(target_pid);
            let kept = params.get_mut("value").and_then(Value::as_array_mut).is_some_and(|arr| {
                arr.retain(|ev| ev.get("pid").and_then(Value::as_u64) == Some(want));
                !arr.is_empty()
            });
            if !kept {
                return;
            }
            if let Some(obj) = params.as_object_mut() {
                obj.insert("rendererPid".into(), json!(target_pid));
            }
        } else if method == "Tracing.tracingComplete" {
            let start_pid = self.prompts.trace_pid.swap(0, Ordering::AcqRel);
            self.prompt_shared.release_trace(self.tab_id);
            if start_pid == 0 {
                return;
            }
            let cur_pid = self.prompts.committed_main_renderer_pid(browser);
            if let Some(obj) = params.as_object_mut() {
                if cur_pid != start_pid {
                    obj.insert("dataLossOccurred".into(), json!(true));
                }
                obj.insert("rendererPid".into(), json!(start_pid));
            }
        }
        if let Some(grant) = &self.preview {
            scrub_preview_urls(grant, &mut params);
        }
        self.emit_cdp_event(method, params, session_id);
    }

    /// Holds a gated `getUserMedia` for the bar, or returns the deny answer to send at once: a
    /// preview tab, prompts off, an unknown or insecure context, or an embedded frame of another
    /// origin (the same rules as `TabPermissionHandler::on_request_media_access_permission`).
    fn hold_media_ask(&self, browser: Option<&Browser>, ask: crate::media_gate::MediaAsk) -> Option<String> {
        let top = crate::prompts::origin_of(&self.live_top_url(browser));
        let origin = ask.origin.as_deref().and_then(crate::prompts::origin_of);
        let ok = !self.is_preview
            && self.context_ready.load(Ordering::Acquire)
            && self.prompt_shared.enabled.load(Ordering::Relaxed)
            && origin.is_some()
            && origin == top
            && origin.as_deref().is_some_and(crate::prompts::is_secure_origin);
        let (Some(origin), Some(top), true) = (origin, top, ok) else {
            return Some(ask.deny_msg);
        };
        let prompt = crate::wire::PermissionPrompt {
            id: self.prompt_shared.next_id(),
            origin,
            top_origin: top,
            kinds: ask.kinds,
            is_media: true,
        };
        self.prompts.hold_media_gate(self.tab_id, prompt, ask.allow_msg, ask.deny_msg, &self.out_tx)
    }

    /// Authoritative browser-process verdict for `navigator.clipboard.write{Text}` matching
    /// official `site-permissions.ts:152-157`, `page-prompts.ts:453,468`, and
    /// `policy.ts:95,111,132-135` (READER-7 N5).
    fn answer_clipboard_ask(&self, browser: Option<&Browser>, ask: crate::clipboard_gate::ClipboardAsk) -> String {
        // Gate on `agent_driven` itself (NOT `agent_owns_dialogs()`): official keeps clipboard
        // writes refused even after human takeover (`control === "reclaimed"`, `policy.ts:132-135`).
        if self.is_preview
            || self.prompts.agent_driven.load(Ordering::Acquire)
            || !self.context_ready.load(Ordering::Acquire)
            || (ask.text.is_some() && !self.clipboard_gate.is_focused())
        {
            return ask.deny_msg;
        }
        let top_raw = self.live_top_url(browser);
        let req_raw = ask.origin.as_deref().unwrap_or("");
        let allowed = if crate::extensions::manifest::is_extension_scheme(req_raw) {
            let req_id = crate::extensions::manifest::extension_id_from_url(req_raw);
            let top_id = crate::extensions::manifest::extension_id_from_url(&top_raw);
            !self.isolated
                && req_id.is_some()
                && req_id == top_id
                && req_id.is_some_and(|id| {
                    self.clipboard_gate.ext_has_clipboard_write(id)
                        && self.allowed_ext_ids.lock().unwrap().iter().any(|a| a == id)
                })
        } else {
            let top = crate::prompts::origin_of(&top_raw);
            let origin = crate::prompts::origin_of(req_raw);
            origin.is_some()
                && origin == top
                && origin.as_deref().is_some_and(crate::prompts::is_secure_origin)
        };
        if allowed {
            if let Some(text) = ask.text
                && !text.is_empty()
            {
                let _ = self.out_tx.send(EngineMsg::CopiedText { tab_id: self.tab_id, text });
            }
            ask.allow_msg
        } else {
            ask.deny_msg
        }
    }
}