//! Default-world & off-origin `Runtime.bindingCalled` verification, `__ocExtCall` dispatch,
//! deterministic Chromium `tabId` seed/candidate probing, and deferred RPC flushing.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::super::manifest::extension_id_from_url;
use super::super::{
    ExpectedTarget, ExtEffect, ExtensionHost, PendingRpc, ProbeInFlight, SessionKind, rpc, sw_wake,
};
use super::valid_chromium_id;

const MAX_PENDING_RPCS: usize = 256;
const MAX_BINDING_PAYLOAD_BYTES: usize = 256 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

impl ExtensionHost {
    pub(super) fn handle_binding_event(&mut self, sid: &str, params: &Value) -> Vec<ExtEffect> {
        let mut effects = Vec::new();
        if params.get("name").and_then(Value::as_str) != Some("__ocExtCall") {
            return effects;
        }
        let Some(payload_str) = params.get("payload").and_then(Value::as_str) else {
            return effects;
        };
        if payload_str.len() > MAX_BINDING_PAYLOAD_BYTES {
            return effects;
        }
        let Ok(payload) = serde_json::from_str::<Value>(payload_str) else {
            return effects;
        };
        // Defense-in-depth (`review-rd274.md` §3):
        // 1. Require tracked `executionContextId` origin == `chrome-extension://<ext_id>`.
        // 2. For pages/popups, strictly require `isDefault == true && type == "default"`
        //    (rejecting content-script isolated worlds) AND main frame match.
        // 3. Drop invalid sub-frame / isolated-world calls without detaching the parent
        //    extension page (prevents a web iframe inside an extension page from DoS-ing it).
        let ctx_id = params.get("executionContextId").and_then(Value::as_i64);
        let check = (|| -> Option<(bool, bool)> {
            let sess = self.sessions.get(sid)?;
            let meta = ctx_id.and_then(|cid| self.execution_contexts.get(&(sid.to_owned(), cid)))?;
            let origin_ok = extension_id_from_url(&meta.origin) == Some(sess.ext_id.as_str());
            let world_ok = match sess.kind {
                SessionKind::ServiceWorker => true,
                SessionKind::FileGuardOnly | SessionKind::SeedProbe => false,
                SessionKind::ExtensionPage | SessionKind::PopupPage => {
                    let frame_ok = sess.main_frame_id.is_none() || meta.frame_id == sess.main_frame_id;
                    meta.is_default && meta.ctx_type == "default" && frame_ok
                }
            };
            let is_main_world_violation = sess.kind == SessionKind::ServiceWorker
                || (meta.is_default
                    && (sess.main_frame_id.is_none() || meta.frame_id == sess.main_frame_id));
            Some((origin_ok && world_ok, is_main_world_violation))
        })();
        match check {
            Some((true, _)) => effects.extend(self.handle_binding_call(sid, payload)),
            Some((false, true)) => self.detach_session(sid),
            _ => {}
        }
        effects
    }

    fn handle_binding_call(&mut self, sid: &str, payload: Value) -> Vec<ExtEffect> {
        let mut effects = Vec::new();
        let Some(sess_ext_id) = self.sessions.get(sid).map(|s| s.ext_id.clone()) else {
            return effects;
        };
        let op = payload.get("op").and_then(Value::as_str).unwrap_or("");
        match op {
            "shim_ready" => {
                if let Some(sess) = self.sessions.get_mut(sid) {
                    sess.shim.mark_ready();
                }
                if let Some(cid) = self.active_chromium_tab_id_for(&sess_ext_id) {
                    self.push_to_session(sid, &json!({ "kind": "active_tab", "tabId": cid }));
                }
                self.trigger_tab_id_probe_for(&sess_ext_id);
            }
            "subscribe" => {
                let Some(name) = payload.get("name").and_then(Value::as_str) else {
                    return effects;
                };
                // Exact allow-list of supported events (prevents unbounded `subscribers` OOM).
                if !rpc::is_supported_event(name)
                    || !self.extensions.get(&sess_ext_id).is_some_and(|e| rpc::is_event_allowed(&e.manifest, name))
                {
                    return effects;
                }
                let listen = payload.get("listen").and_then(Value::as_bool).unwrap_or(true);
                let is_sw = self.sessions.get(sid).is_some_and(|s| s.kind == SessionKind::ServiceWorker);
                let ext_version = self
                    .is_loaded_extension(&sess_ext_id)
                    .then(|| self.extensions.get(&sess_ext_id).map(|e| e.manifest.version.clone()))
                    .flatten();
                if listen {
                    self.subscribers
                        .entry(name.to_owned())
                        .or_default()
                        .entry(sess_ext_id.clone())
                        .or_default()
                        .insert(sid.to_owned());
                    if name == "tabs.onActivated" {
                        self.announce_active_tab_for(&sess_ext_id);
                    }
                    if is_sw
                        && sw_wake::is_wakeable_event(name)
                        && let Some(ref version) = ext_version
                    {
                        self.sw_wake.record_sw_listener(&sess_ext_id, version, name, true);
                        // Atomically drain and deliver any queued wake events for this event
                        // strictly once to the woken service worker session.
                        for (ev_name, ev_args) in self.sw_wake.take_matching(&sess_ext_id, name) {
                            let msg = json!({ "kind": "event", "name": ev_name, "args": ev_args });
                            self.push_to_session(sid, &msg);
                        }
                    }
                } else if let Some(by_ext) = self.subscribers.get_mut(name)
                    && let Some(set) = by_ext.get_mut(&sess_ext_id)
                {
                    set.remove(sid);
                    let any_sw_left = set.iter().any(|other| {
                        self.sessions.get(other).is_some_and(|s| s.kind == SessionKind::ServiceWorker)
                    });
                    if is_sw
                        && !any_sw_left
                        && sw_wake::is_wakeable_event(name)
                        && let Some(ref version) = ext_version
                    {
                        self.sw_wake.record_sw_listener(&sess_ext_id, version, name, false);
                    }
                    if set.is_empty() {
                        by_ext.remove(&sess_ext_id);
                    }
                    if by_ext.is_empty() {
                        self.subscribers.remove(name);
                    }
                }
            }
            "popup_size" => {
                if self.sessions.get(sid).is_some_and(|s| s.kind == SessionKind::PopupPage)
                    && let (Some(w), Some(h)) = (
                        payload.get("width").and_then(Value::as_u64),
                        payload.get("height").and_then(Value::as_u64),
                    )
                {
                    let clamped = (w.clamp(25, 800) as u32, h.clamp(25, 600) as u32);
                    let changed = self.sessions.get(sid).is_none_or(|s| s.last_popup_size != Some(clamped));
                    if changed && self.allow_popup_resize(&sess_ext_id) {
                        if let Some(s) = self.sessions.get_mut(sid) {
                            s.last_popup_size = Some(clamped);
                        }
                        effects.push(ExtEffect::PopupResized { ext_id: sess_ext_id, width: clamped.0, height: clamped.1 });
                    }
                }
            }
            "self_tab" => {
                // Binding an extension page's own Chromium tab ID (`tabs.ts:345-349`); strictly
                // restricted to `ExtensionPage` sessions and re-validated against `visible_tabs` +
                // `extension_id_from_url == ext_id` in `rpc.rs` so no page can forge another tab.
                if let Some(cid) = payload.get("id").and_then(Value::as_i64).and_then(valid_chromium_id)
                    && let Some(sess) = self.sessions.get_mut(sid)
                    && sess.kind == SessionKind::ExtensionPage
                {
                    sess.chromium_tab_id = Some(cid);
                }
            }
            "tab_seen" => {
                // Scoped strictly to `sess_ext_id` and bounded around `seed_session_id` so one
                // extension can never poison another extension's tab IDs (`review-rd294.md` #6).
                if let (Some(cid), Some(url)) = (
                    payload.get("id").and_then(Value::as_i64).and_then(valid_chromium_id),
                    payload.get("url").and_then(Value::as_str),
                ) {
                    self.reconcile_chromium_tab_id(&sess_ext_id, cid, url);
                }
            }
            "probe_tabs_reply" => {
                // Strictly require matching `ext_id`, `probe_id`, AND `sid` against `probe_in_flight`.
                let probe_id = payload.get("probeId").and_then(Value::as_i64);
                let matched = self
                    .probe_in_flight
                    .get(&sess_ext_id)
                    .is_some_and(|p| Some(p.probe_id) == probe_id && p.sid == sid);
                if !matched {
                    return effects;
                }
                let in_flight = self.probe_in_flight.remove(&sess_ext_id).unwrap();
                if let Some(found) = payload.get("found").and_then(Value::as_array) {
                    self.apply_probed_tabs_for(&sess_ext_id, found, &in_flight.candidates);
                }
                effects.extend(self.flush_pending_rpcs_for(&sess_ext_id));
            }
            "call" => {
                self.metrics.rpc_calls += 1;
                let req_id = payload.get("reqId").and_then(Value::as_i64).unwrap_or(0);
                let name = payload.get("name").and_then(Value::as_str).unwrap_or("").to_owned();
                let args = payload.get("args").and_then(Value::as_array).cloned().unwrap_or_default();
                let needs_tab_ids = matches!(
                    name.as_str(),
                    "tabs.query" | "tabs.get" | "tabs.getCurrent" | "windows.get"
                        | "windows.getCurrent" | "windows.getLastFocused" | "windows.getAll"
                );
                if needs_tab_ids
                    && self.has_unbound_visible_tab_for(&sess_ext_id)
                    && self.seed_session_id.is_some()
                    && self.pending_rpcs.len() < MAX_PENDING_RPCS
                {
                    self.pending_rpcs.push(PendingRpc {
                        session_id: sid.to_owned(),
                        ext_id: sess_ext_id.clone(),
                        req_id,
                        name,
                        args,
                    });
                    self.trigger_tab_id_probe_for(&sess_ext_id);
                    return effects;
                }
                effects.extend(self.dispatch_rpc(sid, &sess_ext_id, req_id, &name, &args));
            }
            _ => {}
        }
        effects
    }

    fn fail_probe_session(&mut self, ext_id: &str, stale_sid: String, effects: &mut Vec<ExtEffect>) {
        self.failed_probe_sessions.insert(stale_sid);
        self.trigger_tab_id_probe_for(ext_id);
        if !self.probe_in_flight.contains_key(ext_id) {
            effects.extend(self.flush_pending_rpcs_for(ext_id));
        }
    }

    pub(in super::super) fn tick_timeouts(&mut self) -> Vec<ExtEffect> {
        let mut effects = Vec::new();
        let expired: Vec<(String, String)> = self
            .probe_in_flight
            .iter()
            .filter(|(_, p)| p.sent_at.elapsed() >= PROBE_TIMEOUT)
            .map(|(ext_id, p)| (ext_id.clone(), p.sid.clone()))
            .collect();
        for (ext_id, stale_sid) in expired {
            self.probe_in_flight.remove(&ext_id);
            self.fail_probe_session(&ext_id, stale_sid, &mut effects);
        }
        effects
    }

    pub(in super::super) fn on_frame_dropped(&mut self) -> Vec<ExtEffect> {
        let mut effects = Vec::new();
        let dropped: Vec<(String, ProbeInFlight)> = self.probe_in_flight.drain().collect();
        for (ext_id, probe) in dropped {
            self.fail_probe_session(&ext_id, probe.sid, &mut effects);
        }
        effects
    }

    pub(in super::super) fn maybe_start_seed_probe(&mut self) -> Vec<ExtEffect> {
        if self.seed_probe_started || self.seed_session_id.is_some() {
            return Vec::new();
        }
        let Some(first_ext_id) = self.extensions.iter().find(|(_, e)| e.loaded).map(|(id, _)| id.clone()) else {
            return Vec::new();
        };
        self.seed_probe_started = true;
        self.expected_targets.push_back(ExpectedTarget::SeedProbe { ext_id: first_ext_id.clone() });
        vec![ExtEffect::OpenSeedProbe { url: format!("chrome-extension://{first_ext_id}/manifest.json") }]
    }

    pub(in super::super) fn trigger_tab_id_probes_all(&mut self) {
        let ext_ids: Vec<String> = self.extensions.keys().cloned().collect();
        for ext_id in ext_ids {
            self.trigger_tab_id_probe_for(&ext_id);
        }
    }

    pub(super) fn trigger_tab_id_probe_for(&mut self, ext_id: &str) {
        if self.probe_in_flight.contains_key(ext_id) {
            return;
        }
        let Some(seed) = self.seed_session_id else {
            return;
        };
        if !self.has_unbound_visible_tab_for(ext_id) {
            return;
        }
        // Strictly probe using a shimmed session belonging to `ext_id` itself so a low-privilege
        // extension can never supply or poison another extension's `chromium_tab_id` map.
        let Some(sid) = self
            .sessions
            .iter()
            .find(|(id, s)| {
                s.ext_id == ext_id
                    && s.is_shimmed()
                    && !matches!(s.kind, SessionKind::SeedProbe | SessionKind::FileGuardOnly)
                    && !self.failed_probe_sessions.contains(*id)
            })
            .map(|(sid, _)| sid.clone())
        else {
            return;
        };
        // Bounded candidate window (<= 49 IDs, saturating arithmetic — zero overflow / OOM).
        let base = self.ext_last_known_session_id.get(ext_id).copied().unwrap_or(0).max(seed);
        let lo = base.saturating_sub(16).max(1);
        let hi = base.saturating_add(32);
        let candidates: Vec<i32> = (lo..=hi).collect();
        let probe_id = self.next_probe_id;
        self.next_probe_id += 1;
        self.probe_in_flight.insert(
            ext_id.to_owned(),
            ProbeInFlight { probe_id, sid: sid.clone(), sent_at: Instant::now(), candidates: candidates.clone() },
        );
        self.push_to_session(&sid, &json!({ "kind": "probe_tabs", "probeId": probe_id, "candidates": candidates }));
    }

    fn apply_probed_tabs_for(&mut self, ext_id: &str, found: &[Value], allowed_candidates: &[i32]) {
        let already_used: HashSet<i32> = self
            .ext_tab_ids
            .get(ext_id)
            .map(|m| m.values().copied().collect())
            .unwrap_or_default();
        let mut available: Vec<(i32, String)> = found
            .iter()
            .take(64)
            .filter_map(|v| {
                let id = i32::try_from(v.get("id")?.as_i64()?).ok()?;
                if !allowed_candidates.contains(&id) || already_used.contains(&id) {
                    return None;
                }
                let url = v.get("url").and_then(Value::as_str).unwrap_or("").to_owned();
                if url.is_empty() || url.starts_with("chrome-extension://") {
                    return None;
                }
                Some((id, url))
            })
            .collect();
        let map = self.ext_tab_ids.entry(ext_id.to_owned()).or_default();
        let last_known = self.ext_last_known_session_id.entry(ext_id.to_owned()).or_insert(0);
        for tab in &self.tabs {
            if tab.agent_driven || tab.lifecycle.is_discarded() || map.contains_key(&tab.engine_tab_id) {
                continue;
            }
            if let Some(pos) = available.iter().position(|(_, u)| !u.is_empty() && u == &tab.url) {
                let (cid, _) = available.remove(pos);
                map.insert(tab.engine_tab_id, cid);
                *last_known = (*last_known).max(cid);
            }
        }
        // Only fall back to positional matching when there is unambiguously a single remaining
        // unbound visible tab and a single remaining candidate ID.
        let remaining_unbound: Vec<u64> = self
            .tabs
            .iter()
            .filter(|t| !t.agent_driven && !t.lifecycle.is_discarded() && !map.contains_key(&t.engine_tab_id))
            .map(|t| t.engine_tab_id)
            .collect();
        if remaining_unbound.len() == 1 && available.len() == 1 {
            let (cid, _) = available.remove(0);
            map.insert(remaining_unbound[0], cid);
            *last_known = (*last_known).max(cid);
        }
        if let Some(cid) = self.active_chromium_tab_id_for(ext_id) {
            self.broadcast_active_tab_for(ext_id, cid);
        }
        self.announce_active_tab_for(ext_id);
    }

    fn reconcile_chromium_tab_id(&mut self, ext_id: &str, cid: i32, url: &str) {
        let Some(seed) = self.seed_session_id else {
            return;
        };
        let prev_last = self.ext_last_known_session_id.get(ext_id).copied().unwrap_or(0);
        let min_ok = seed.saturating_sub(16).max(1);
        let max_ok = prev_last.max(seed).saturating_add(64);
        if cid < min_ok || cid > max_ok {
            return;
        }
        let map = self.ext_tab_ids.entry(ext_id.to_owned()).or_default();
        if map.values().any(|&v| v == cid) {
            return;
        }
        if let Some(tab) = self.tabs.iter().find(|t| {
            !t.agent_driven
                && !t.lifecycle.is_discarded()
                && !map.contains_key(&t.engine_tab_id)
                && (t.url == url || t.url == "about:blank")
        }) {
            map.insert(tab.engine_tab_id, cid);
            let last_known = self.ext_last_known_session_id.entry(ext_id.to_owned()).or_insert(0);
            *last_known = (*last_known).max(cid);
            self.announce_active_tab_for(ext_id);
        }
    }

    fn flush_pending_rpcs_for(&mut self, ext_id: &str) -> Vec<ExtEffect> {
        let mut ready = Vec::new();
        let mut keep = Vec::new();
        for rpc in std::mem::take(&mut self.pending_rpcs) {
            if rpc.ext_id == ext_id {
                ready.push(rpc);
            } else {
                keep.push(rpc);
            }
        }
        self.pending_rpcs = keep;
        let mut effects = Vec::new();
        for rpc in ready {
            effects.extend(self.dispatch_rpc(&rpc.session_id, &rpc.ext_id, rpc.req_id, &rpc.name, &rpc.args));
        }
        effects
    }
}