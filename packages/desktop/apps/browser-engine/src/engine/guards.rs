//! Controlled-tab permission guards, CDP dispatch, inspect/find, and passkey gates for `EngineManager`.

use std::sync::atomic::Ordering;

use cef::{CefString, ImplBrowser, ImplBrowserHost, ImplFrame};
use serde_json::{Value, json};

use super::extensions::tab_is_extension_surface;
use super::{EngineManager, ManagedTab};
use crate::handlers::CdpPending;
use crate::passkeys::AgentGate;
use crate::wire::{EngineMsg, HostMsg};

impl EngineManager {
    pub(super) fn handle_cdp_call(
        &mut self,
        tab_id: u64,
        request_id: u64,
        method: String,
        params: Value,
        session_id: Option<String>,
    ) {
        let Some(t) = self.tabs.get(&tab_id) else {
            return;
        };
        if !self.contexts.is_tab_ready(tab_id) {
            let reason = self.contexts.not_ready_reason(tab_id);
            let _ = self.out_tx.send(EngineMsg::CdpResponse {
                tab_id,
                request_id,
                ok: false,
                result: json!({ "message": reason }),
            });
            return;
        }
        // Reject any cross-session / OOPIF sessionId so external callers can never target
        // extension iframes or non-page targets (`review-rd274.md` §1).
        if session_id.is_some() {
            let _ = self.out_tx.send(EngineMsg::CdpResponse {
                tab_id,
                request_id,
                ok: false,
                result: json!({ "message": "Cross-session DevTools targeting is not permitted." }),
            });
            return;
        }
        // Fail closed on the entire tab whenever ANY frame (main OR sub-frame) is, or is about to
        // become, an extension frame — checked at dispatch time on both agent-driven tabs and
        // unflagged 3P plugin `DevtoolsAsync` tabs (`review-rd274.md` Round-4 ruling).
        if tab_is_extension_surface(t) {
            let _ = self.out_tx.send(EngineMsg::CdpResponse {
                tab_id,
                request_id,
                ok: false,
                result: json!({ "message": "Agent browser tools cannot read or act on extension pages or tabs with extension frames." }),
            });
            return;
        }
        // Official has no raw DOM or accessibility access at all; with extensions active, a raw
        // caller could reach content scripts' closed shadow roots, so only typed calls may.
        let raw_dom = self.extensions.is_some() && (method.starts_with("DOM.") || method.starts_with("Accessibility."));
        let reach = crate::cdp_ledger::grant_gated(t)
            .then(|| t.cdp_ledger.lock().unwrap().reach(&method, None, None, &params));
        let granted = reach.as_ref().is_some_and(|r| crate::cdp_ledger::granted_origin(t, &self.permissions, r).is_some());
        let checked = if granted {
            Err(crate::permissions::INHERITED_PERMISSION_MSG.to_owned())
        } else if raw_dom {
            Err("DOM and accessibility DevTools calls are not permitted while browser extensions are active.".to_owned())
        } else {
            browser_policy::check_cdp(&method, &params, true)
        };
        if let Err(err) = checked {
            let _ = self.out_tx.send(EngineMsg::CdpResponse {
                tab_id,
                request_id,
                ok: false,
                result: json!({ "message": err }),
            });
            return;
        }
        if method == "Page.handleJavaScriptDialog"
            && (t.prompts.has_leave_dialog() || t.prompts.is_covered())
        {
            let _ = self.out_tx.send(EngineMsg::CdpResponse {
                tab_id,
                request_id,
                ok: false,
                result: json!({ "message": "The user is answering a prompt over this page. Wait for them, or use another tab." }),
            });
            return;
        }
        // Route raw `Input.*` calls through the same serialized `InputGuard` as `TypedCdpCall` so
        // no raw caller can bypass hit-test, frame-owner, focused-frame, or prompt-cover checks.
        if method.starts_with("Input.") {
            if session_id.is_some() {
                let _ = self.out_tx.send(EngineMsg::CdpResponse {
                    tab_id,
                    request_id,
                    ok: false,
                    result: json!({ "message": "Input DevTools calls must target the page root session." }),
                });
                return;
            }
            t.cdp_ledger.lock().unwrap().app_attached = true;
            if let Err(msg) = t
                .input_guard
                .lock()
                .unwrap()
                .enqueue(crate::input_guard::InputCall::single(request_id, method, params))
            {
                let _ = self.out_tx.send(EngineMsg::CdpResponse {
                    tab_id,
                    request_id,
                    ok: false,
                    result: json!({ "message": msg }),
                });
                return;
            }
            crate::input_guard::pump(
                tab_id,
                &t.input_guard,
                &t.browser,
                &t.host,
                t.is_popup,
                t.isolated,
                t.preview.is_some(),
                &t.snap,
                &t.prompts,
                &self.permissions,
                &t.cdp_ledger,
                &t.emulation_scale,
                &t.cdp_id_map,
                &self.next_cdp_id,
                &self.out_tx,
            );
            return;
        }
        // The engine enabled `Runtime` when it armed the tab: disable it first so Chromium
        // reports the existing contexts to this caller too.
        let disable = {
            let mut ledger = t.cdp_ledger.lock().unwrap();
            ledger.app_attached = true;
            (method == "Runtime.enable").then(|| ledger.runtime_disable(None))
        };
        if let Some(disable) = disable {
            t.host.send_dev_tools_message(Some(disable.as_bytes()));
            for binding in [
                t.passkeys.binding_msg(None),
                Some(t.media_gate.binding_msg(None)),
                t.clipboard_gate.binding_msg(None),
            ]
            .into_iter()
            .flatten()
            {
                t.host.send_dev_tools_message(Some(binding.as_bytes()));
            }
        }
        let msg_id = self.next_cdp_id.fetch_add(1, Ordering::Relaxed);
        t.cdp_id_map.lock().unwrap().insert(
            msg_id,
            CdpPending::Raw {
                request_id,
                max_bytes: crate::cdp_ledger::max_cdp_response_bytes(&method),
                typed: None,
                reach,
                is_tracing_start: false,
            },
        );
        let payload = json!({
            "id": msg_id,
            "method": method,
            "params": params,
        });
        let raw = payload.to_string();
        if t.host.send_dev_tools_message(Some(raw.as_bytes())) != 1 {
            t.cdp_id_map.lock().unwrap().remove(&msg_id);
            let _ = self.out_tx.send(EngineMsg::CdpResponse {
                tab_id,
                request_id,
                ok: false,
                result: json!({ "error": "send_dev_tools_message rejected" }),
            });
        }
    }

    pub(super) fn handle_set_inspect(&self, tab_id: u64, enabled: bool) {
        let Some(t) = self.tabs.get(&tab_id).filter(|_| self.contexts.is_tab_ready(tab_id)) else {
            return;
        };
        if tab_is_extension_surface(t) {
            return;
        }
        let host = t.host.clone();
        if enabled {
            self.send_internal_cdp(&host, "DOM.enable", json!({}));
            self.send_internal_cdp(&host, "Overlay.enable", json!({}));
            self.send_internal_cdp(
                &host,
                "Overlay.setInspectMode",
                json!({
                    "mode": "searchForNode",
                    "highlightConfig": {
                        "showInfo": true,
                        "showStyles": true,
                        "showAccessibilityInfo": true,
                        "colorFormat": "hex",
                        "contrastAlgorithm": "aa",
                        "contentColor": { "r": 56, "g": 189, "b": 248, "a": 0.24 },
                        "paddingColor": { "r": 52, "g": 211, "b": 153, "a": 0.18 },
                        "borderColor": { "r": 251, "g": 191, "b": 36, "a": 0.90 },
                        "marginColor": { "r": 246, "g": 178, "b": 107, "a": 0.24 }
                    }
                }),
            );
        } else {
            self.send_internal_cdp(
                &host,
                "Overlay.setInspectMode",
                json!({ "mode": "none", "highlightConfig": {} }),
            );
            self.send_internal_cdp(&host, "Overlay.hideHighlight", json!({}));
        }
        let _ = self.out_tx.send(EngineMsg::InspectState {
            tab_id,
            active: enabled,
            picked: None,
        });
    }

    pub(super) fn handle_highlight_node(&self, tab_id: u64, backend_node_id: Option<i64>) {
        let Some(t) = self.tabs.get(&tab_id).filter(|_| self.contexts.is_tab_ready(tab_id)) else {
            return;
        };
        if tab_is_extension_surface(t) {
            return;
        }
        let host = t.host.clone();
        match backend_node_id {
            Some(id) => {
                self.send_internal_cdp(&host, "DOM.enable", json!({}));
                self.send_internal_cdp(&host, "Overlay.enable", json!({}));
                self.send_internal_cdp(
                    &host,
                    "Overlay.highlightNode",
                    json!({
                        "backendNodeId": id,
                        "highlightConfig": {
                            "showInfo": false,
                            "contentColor": { "r": 56, "g": 189, "b": 248, "a": 0.25 },
                            "borderColor": { "r": 56, "g": 189, "b": 248, "a": 0.9 }
                        }
                    }),
                );
            }
            None => {
                self.send_internal_cdp(&host, "Overlay.hideHighlight", json!({}));
            }
        }
    }

    pub(super) fn handle_find(
        &self,
        tab_id: u64,
        query: &str,
        forward: bool,
        match_case: bool,
        find_next: bool,
        user_initiated: bool,
    ) {
        let Some(t) = self.tabs.get(&tab_id) else {
            return;
        };
        if !self.contexts.is_tab_ready(tab_id) || (!user_initiated && tab_is_extension_surface(t)) {
            t.host.stop_finding(1);
            return;
        }
        if query.is_empty() {
            t.host.stop_finding(1);
        } else {
            t.host.find(
                Some(&CefString::from(query)),
                i32::from(forward),
                i32::from(match_case),
                i32::from(find_next),
            );
        }
    }

    /// Guard 1a (deny-by-default single dispatch choke point): exhaustively classifies every
    /// `HostMsg` with no `_ =>` catch-all. Non-exempt tab-addressed commands are checked against
    /// the tab's committed origin only (never destination, so navigating away always succeeds).
    pub(super) fn refuse_if_controlled_tab_blocked(&self, msg: &crate::wire::HostMsg) -> bool {
        use crate::wire::HostMsg as M;
        let (tab_id, req_id, is_find, is_menu) = match msg {
            // Engine-global / non-tab-addressed messages.
            M::Hello { .. }
            | M::ClickExtension { .. }
            | M::ListExtensions { .. }
            | M::UninstallExtension { .. }
            | M::ReloadExtension { .. }
            | M::CancelExtensionOpenTab { .. }
            | M::ExtensionMetrics { .. }
            | M::SetColorScheme { .. }
            | M::SetFrameRate { .. }
            | M::SetVisibleTabs { .. }
            | M::SetPartitionProxy { .. }
            | M::DropContext { .. }
            | M::DmabufFailed { .. }
            | M::ResetPermission { .. }
            | M::SyncSitePermissions { .. }
            | M::PreviewResponseHead { .. }
            | M::PreviewResponseChunk { .. }
            | M::PreviewResponseEnd { .. }
            // Profile cookie store messages from Settings > Browser (`#286`): not tab-addressed.
            | M::ProfileCookiesList { .. }
            | M::ProfileCookiesSet { .. }
            | M::ProfileCookieDelete { .. }
            | M::ProfileProbeCookies { .. }
            | M::ClearProfileData { .. }
            | M::SetShareSignIns { .. }
            | M::SyncRemoteCookies { .. }
            | M::Shutdown => return false,
            // Exempt tab-addressed lifecycle, cleanup, layout/zoom, human input, prompt answers,
            // and `OpenTab`/`Navigate`/`Back`/`Forward` (guarded by destination pre-check +
            // `refuse_history_nav_if_inherited` + Guard 2 commit check so a controlled tab already
            // on a granted origin can leave to any ungranted site via Navigate, Back, or Forward).
            M::OpenTab { .. }
            | M::Navigate { .. }
            | M::Back { .. }
            | M::Forward { .. }
            | M::CloseTab { .. }
            | M::FocusTab { .. }
            | M::SetTabUnthrottled { .. }
            | M::FreezeTab { .. }
            | M::HibernateTab { .. }
            | M::DropHiddenFrame { .. }
            | M::Stop { .. }
            | M::StopFind { .. }
            | M::SetTabPolicy { .. }
            | M::SetAgentDriven { .. }
            | M::SetZoom { .. }
            | M::SetAudioMuted { .. }
            | M::Resize { .. }
            | M::Emulate { .. }
            | M::MouseMove { .. }
            | M::MouseButton { .. }
            | M::Wheel { .. }
            | M::Key { .. }
            | M::EditCmd { .. }
            | M::CopySelection { .. }
            | M::ConfirmCut { .. }
            | M::ConfirmClipboardWrite { .. }
            | M::PasteText { .. }
            | M::Ime { .. }
            | M::FrameRead { .. }
            | M::CpuShmGrant { .. }
            | M::CpuShmDeny { .. }
            | M::CpuShmAck { .. }
            | M::CpuShmReset { .. }
            | M::AnswerDialog { .. }
            | M::AnswerPermission { .. }
            | M::AnswerAuth { .. }
            | M::AnswerDownloadSave { .. }
            | M::SetInspect { enabled: false, .. }
            | M::HighlightNode { backend_node_id: None, .. }
            | M::ContextMenuAction { action: None, .. }
            | M::ExtensionNotificationEvent { .. }
            | M::SetNotificationsEnabled { .. } => return false,
            // `user_initiated` is set only by the bundled find bar (`#312`), whose `FindResult`
            // never reaches agents or third-party plugins.
            M::Find { query, user_initiated, .. } if query.is_empty() || *user_initiated => return false,
            // Guarded tab-addressed commands (default for any new command added to `HostMsg`).
            M::CdpCall { tab_id, request_id, .. }
            | M::TypedCdpCall { tab_id, request_id, .. }
            | M::UploadFiles { tab_id, request_id, .. }
            | M::DropFiles { tab_id, request_id, .. }
            | M::SiteCookies { tab_id, request_id }
            | M::ClearSite { tab_id, request_id }
            | M::ClearSiteCache { tab_id, request_id } => (*tab_id, Some(*request_id), false, false),
            M::Reload { tab_id, .. } => (*tab_id, None, false, false),
            M::Find { tab_id, .. } => (*tab_id, None, true, false),
            M::SetInspect { tab_id, enabled: true }
            | M::HighlightNode { tab_id, backend_node_id: Some(_) } => (*tab_id, None, false, false),
            M::ContextMenuAction { tab_id, action: Some(_), .. } => (*tab_id, None, false, true),
        };
        let Some(t) = self.tabs.get(&tab_id) else {
            return false;
        };
        let Some(blocked_url) = self.permissions.tab_blocked_url(
            Some(&t.browser),
            t.isolated,
            t.preview.is_some(),
            &t.snap,
            &t.prompts,
        ) else {
            return false;
        };
        if is_find {
            t.host.stop_finding(1);
        }
        if is_menu {
            t.menu.cancel_all();
        }
        let _ = self.out_tx.send(EngineMsg::ControlledPermissionRefused {
            tab_id,
            url: blocked_url,
        });
        if let Some(request_id) = req_id {
            let _ = self.out_tx.send(EngineMsg::CdpResponse {
                tab_id,
                request_id,
                ok: false,
                result: json!({ "message": crate::permissions::INHERITED_PERMISSION_MSG }),
            });
        }
        true
    }

    pub(super) fn refuse_history_nav_if_inherited(&self, tab_id: u64, t: &ManagedTab, delta: i32) -> bool {
        if t.isolated || t.preview.is_some() || !t.prompts.agent_driven.load(Ordering::Acquire) {
            return false;
        }
        let can_nav = if delta < 0 {
            t.browser.can_go_back() != 0
        } else {
            t.browser.can_go_forward() != 0
        };
        if !can_nav {
            return false;
        }
        let Some(target) = crate::permissions::history_entry_url(&t.host, delta) else {
            // Fail closed if Chromium reports a history entry whose URL could not be inspected.
            let _ = self.out_tx.send(EngineMsg::ControlledPermissionRefused {
                tab_id,
                url: None,
            });
            return true;
        };
        if !self.permissions.has_inherited_default_grant(&target) {
            return false;
        }
        let _ = self.out_tx.send(EngineMsg::ControlledPermissionRefused {
            tab_id,
            url: Some(target),
        });
        true
    }

    /// Evicts Chromium's BFCache when at least one controlled `Default` tab exists alongside an
    /// inherited grant so neither `Back`/`Forward` nor JS `history.back()` can restore a cached
    /// granted document without passing `on_before_browse`. Zero-cost when no controlled `Default`
    /// tab or no inherited grant exists.
    pub(super) fn flush_bfcache_for_default_tabs(&self) {
        if !self.permissions.has_any_default_inherited_grant() {
            return;
        }
        if let Some(t) = self.tabs.values().find(|t| {
            !t.isolated && t.preview.is_none() && t.prompts.agent_driven.load(Ordering::Acquire)
        }) {
            self.send_internal_cdp(
                &t.host,
                "Memory.simulatePressureNotification",
                json!({ "level": "critical" }),
            );
        }
    }

    pub(super) fn handle_set_agent_driven(&mut self, tab_id: u64, agent_driven: bool) {
        if let Some(t) = self.tabs.get(&tab_id) {
            let was = t.prompts.agent_driven.swap(agent_driven, Ordering::AcqRel);
            t.prompts.user_reclaimed.store(false, Ordering::Release);
            t.snap.lock().unwrap().agent_driven = agent_driven;
            sync_file_choosers(t);
            sync_clipboard_gate(t);
            if agent_driven {
                // The person's unused media-gate Allow is theirs: the agent never inherits it.
                t.prompts.clear_media_gate_allows();
                // Agent-driven tabs permanently refuse WebAuthn/passkeys (`chromium.ts:834-845`).
                for raw in t.passkeys.enforce_messages() {
                    t.host.send_dev_tools_message(Some(raw.as_bytes()));
                }
                // Agent-driven tabs may never navigate to `chrome-extension://` pages.
                t.allowed_ext_ids.lock().unwrap().clear();
                if !was && !t.isolated && t.preview.is_none() {
                    self.flush_bfcache_for_default_tabs();
                }
            }
            if let Some(ext) = &mut self.extensions {
                ext.set_tab_agent_driven(tab_id, agent_driven);
            }
        }
    }

    /// An agent command first makes its tab refuse passkeys in the browser process, and runs only
    /// once Chromium answered `WebAuthn.enable` (official `afterRefusal`, `webauthn-gate.ts:121-127`,
    /// `chromium.ts:1552-1554`): held until then, refused if it failed. `None` when held or refused.
    pub(super) fn wait_for_passkey_refusal(&mut self, msg: HostMsg) -> Option<HostMsg> {
        let (tab_id, agent_only) = match &msg {
            HostMsg::CdpCall { tab_id, .. } => (*tab_id, true),
            HostMsg::TypedCdpCall { tab_id, .. } | HostMsg::UploadFiles { tab_id, .. } | HostMsg::DropFiles { tab_id, .. } => {
                (*tab_id, false)
            }
            _ => return Some(msg),
        };
        let Some(t) = self.tabs.get(&tab_id) else {
            return Some(msg);
        };
        if agent_only && !t.prompts.agent_driven.load(Ordering::Acquire) {
            return Some(msg);
        }
        for raw in t.passkeys.enforce_messages() {
            t.host.send_dev_tools_message(Some(raw.as_bytes()));
        }
        // A command after held ones waits behind them, so the tab's commands keep their order.
        if self.passkey_held.iter().any(|held| held_tab(held) == Some(tab_id)) {
            self.passkey_held.push(msg);
            return None;
        }
        match t.passkeys.agent_gate() {
            AgentGate::Go => Some(msg),
            AgentGate::Wait => {
                self.passkey_held.push(msg);
                None
            }
            AgentGate::Refuse => {
                self.refuse_passkeys_unrestricted(&msg);
                None
            }
        }
    }

    /// After CEF's work: stops each Windows tab whose `WebAuthn.enable` failed (official
    /// `end({ cause: "passkeys-unrestricted" })`, `chromium.ts:839`), then runs or refuses the
    /// agent commands whose tab has its answer.
    pub fn release_passkey_held(&mut self) {
        for t in self.tabs.values() {
            if t.passkeys.take_end() {
                t.browser.stop_load();
                if let Some(f) = t.browser.main_frame() {
                    f.load_url(Some(&CefString::from("about:blank")));
                }
            }
        }
        if self.passkey_held.is_empty() {
            return;
        }
        let mut waiting: Vec<u64> = Vec::new();
        for msg in std::mem::take(&mut self.passkey_held) {
            let tab_id = held_tab(&msg).unwrap_or_default();
            let gate = self.tabs.get(&tab_id).map(|t| t.passkeys.agent_gate());
            if waiting.contains(&tab_id) || gate == Some(AgentGate::Wait) {
                waiting.push(tab_id);
                self.passkey_held.push(msg);
                continue;
            }
            if gate == Some(AgentGate::Refuse) {
                self.refuse_passkeys_unrestricted(&msg);
                continue;
            }
            if !self.refuse_if_controlled_tab_blocked(&msg) {
                self.handle_msg(msg);
            }
        }
    }

    /// The refusal for an agent file upload or drop on a controlled tab where any frame's origin
    /// holds an inherited grant: the input or drop target can be in any frame (READER-9 #411 C3).
    pub(super) fn whole_tab_granted(&self, t: &ManagedTab) -> Option<&'static str> {
        let reach = crate::frame_authority::Reach::WholeTab;
        (crate::cdp_ledger::grant_gated(t) && crate::cdp_ledger::granted_origin(t, &self.permissions, &reach).is_some())
            .then_some(crate::permissions::INHERITED_PERMISSION_MSG)
    }

    fn refuse_passkeys_unrestricted(&self, msg: &HostMsg) {
        let (HostMsg::CdpCall { tab_id, request_id, .. }
        | HostMsg::TypedCdpCall { tab_id, request_id, .. }
        | HostMsg::UploadFiles { tab_id, request_id, .. }
        | HostMsg::DropFiles { tab_id, request_id, .. }) = msg
        else {
            return;
        };
        let _ = self.out_tx.send(EngineMsg::CdpResponse {
            tab_id: *tab_id,
            request_id: *request_id,
            ok: false,
            result: json!({ "message": crate::passkeys::PASSKEYS_UNRESTRICTED }),
        });
    }

    /// The person's own click or key took the tab back (`user_reclaimed` false -> true), or the
    /// agent acted again (true -> false): the renderer's file-chooser intercept follows.
    pub(super) fn set_user_reclaimed(&self, tab_id: u64, reclaimed: bool) {
        let Some(t) = self.tabs.get(&tab_id) else { return };
        let was = t.prompts.user_reclaimed.swap(reclaimed, Ordering::AcqRel);
        if was != reclaimed && t.prompts.agent_driven.load(Ordering::Acquire) {
            sync_file_choosers(t);
        }
    }

}

/// and every attached web OOPIF session: on while the agent owns the tab's dialogs or the tab is a
/// preview, off once the person has taken it back.
pub(super) fn sync_file_choosers(t: &ManagedTab) {
    let enabled = t.preview.is_some() || t.prompts.agent_owns_dialogs();
    let root = t.passkeys.file_chooser_intercept_msg(enabled, None);
    t.host.send_dev_tools_message(Some(root.as_bytes()));
    let child_sids = t.cdp_ledger.lock().unwrap().web_session_ids();
    for sid in child_sids {
        let raw = t.passkeys.file_chooser_intercept_msg(enabled, Some(&sid));
        t.host.send_dev_tools_message(Some(raw.as_bytes()));
    }
}

/// Keeps `TabClipboardGate` aligned with `is_preview || agent_driven` across all live
/// execution contexts and sessions (official `site-permissions.ts:152-157`, `policy.ts:132-135`,
/// READER-7 N5). Deliberately ignores `user_reclaimed` so human takeover never re-enables page
/// clipboard writes on an agent-driven tab.
pub(super) fn sync_clipboard_gate(t: &ManagedTab) {
    let blocked = t.preview.is_some() || t.prompts.agent_driven.load(Ordering::Acquire);
    if blocked {
        t.prompts.print_gated.store(true, Ordering::Release);
    }
    for raw in t.clipboard_gate.set_blocked_messages(blocked) {
        t.host.send_dev_tools_message(Some(raw.as_bytes()));
    }
}
fn held_tab(msg: &HostMsg) -> Option<u64> {
    match msg {
        HostMsg::CdpCall { tab_id, .. }
        | HostMsg::TypedCdpCall { tab_id, .. }
        | HostMsg::UploadFiles { tab_id, .. }
        | HostMsg::DropFiles { tab_id, .. } => Some(*tab_id),
        _ => None,
    }
}
