//! CDP command reply handling: setup/Fetch confirmations, startup/reload/uninstall verification,
//! seed probe completion, and shim evaluation replies.

#![forbid(unsafe_code)]

use std::time::Instant;

use serde_json::{Value, json};

use super::super::integrity;
use super::super::manifest::is_valid_ext_id;
use super::super::{ExtEffect, ExtensionHost, SessionKind};
use super::{push_bounded, valid_chromium_id};

/// Explicit pre-resume debugger & `Fetch.enable` hold state machine (`AGENTS.md`).
/// Any pre-resume setup or `Fetch.enable` error transitions irreversibly to `FailedHold`
/// (`READER-7 #592 R1`), and debugger resume waits until post-load verification marks
/// `ext.loaded = true` (`READER-7 F2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum AttachGate {
    SettingUp {
        pending_cmds: u8,
        fetch_resume: Option<bool>,
        was_paused: bool,
    },
    AwaitingExtLoaded {
        should_resume: bool,
        was_paused: bool,
    },
    FailedHold {
        was_paused: bool,
    },
    Confirmed {
        was_paused: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum AttachGateEvent {
    QueueSetupCmd,
    SetupCmdReply { ok: bool, ext_loaded: bool },
    FetchEnableReply { ok: bool, should_resume: bool, ext_loaded: bool },
    ExtLoaded,
    AbortLoad,
    Reset { was_paused: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum AttachGateEffect {
    None,
    ResumeSession { send_debugger_resume: bool },
}

impl AttachGate {
    pub(in super::super) fn new(was_paused: bool) -> Self {
        Self::SettingUp { pending_cmds: 0, fetch_resume: None, was_paused }
    }

    pub(in super::super) fn was_paused(self) -> bool {
        match self {
            Self::SettingUp { was_paused, .. }
            | Self::AwaitingExtLoaded { was_paused, .. }
            | Self::FailedHold { was_paused }
            | Self::Confirmed { was_paused } => was_paused,
        }
    }

    pub(in super::super) fn is_confirmed(self) -> bool {
        matches!(self, Self::Confirmed { .. })
    }

    fn complete(should_resume: bool, was_paused: bool, ext_loaded: bool) -> (Self, AttachGateEffect) {
        if ext_loaded {
            (Self::Confirmed { was_paused }, AttachGateEffect::ResumeSession { send_debugger_resume: should_resume })
        } else {
            (Self::AwaitingExtLoaded { should_resume, was_paused }, AttachGateEffect::None)
        }
    }

    pub(in super::super) fn step(&mut self, event: AttachGateEvent) -> AttachGateEffect {
        let was_paused = self.was_paused();
        match event {
            AttachGateEvent::QueueSetupCmd => {
                if let Self::SettingUp { pending_cmds, .. } = self {
                    *pending_cmds = pending_cmds.saturating_add(1);
                }
                AttachGateEffect::None
            }
            AttachGateEvent::SetupCmdReply { ok: false, .. }
            | AttachGateEvent::FetchEnableReply { ok: false, .. } => {
                *self = Self::FailedHold { was_paused };
                AttachGateEffect::None
            }
            AttachGateEvent::SetupCmdReply { ok: true, ext_loaded } => {
                if let Self::SettingUp { pending_cmds, fetch_resume, .. } = self {
                    *pending_cmds = pending_cmds.saturating_sub(1);
                    if *pending_cmds == 0
                        && let Some(should_resume) = fetch_resume.take()
                    {
                        let (next, eff) = Self::complete(should_resume, was_paused, ext_loaded);
                        *self = next;
                        return eff;
                    }
                }
                AttachGateEffect::None
            }
            AttachGateEvent::FetchEnableReply { ok: true, should_resume, ext_loaded } => {
                if let Self::SettingUp { pending_cmds, fetch_resume, .. } = self {
                    if *pending_cmds == 0 {
                        let (next, eff) = Self::complete(should_resume, was_paused, ext_loaded);
                        *self = next;
                        return eff;
                    }
                    *fetch_resume = Some(should_resume);
                }
                AttachGateEffect::None
            }
            AttachGateEvent::ExtLoaded => {
                if let Self::AwaitingExtLoaded { should_resume, .. } = *self {
                    *self = Self::Confirmed { was_paused };
                    return AttachGateEffect::ResumeSession { send_debugger_resume: should_resume };
                }
                AttachGateEffect::None
            }
            AttachGateEvent::AbortLoad => {
                if matches!(self, Self::AwaitingExtLoaded { .. }) {
                    *self = Self::FailedHold { was_paused };
                }
                AttachGateEffect::None
            }
            AttachGateEvent::Reset { was_paused: next_paused } => {
                *self = Self::new(next_paused);
                AttachGateEffect::None
            }
        }
    }
}

/// Explicit shim evaluation lifecycle for an attached CDP session.
/// `shim.js` posts `{ op: "shim_ready" }` synchronously before `Runtime.evaluate` replies, so
/// `EvaluatingReady` marks the session shimmed while preserving `(eval_id, started_at)` for the
/// subsequent `Runtime.evaluate` reply (`Debugger.resume` on paused MV3 service workers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum ShimState {
    Unshimmed,
    Evaluating { eval_id: i64, started_at: Instant },
    EvaluatingReady { eval_id: i64, started_at: Instant },
    Ready,
}

impl ShimState {
    pub(in super::super) fn mark_ready(&mut self) {
        *self = match *self {
            Self::Evaluating { eval_id, started_at }
            | Self::EvaluatingReady { eval_id, started_at } => {
                Self::EvaluatingReady { eval_id, started_at }
            }
            Self::Unshimmed | Self::Ready => Self::Ready,
        };
    }

    pub(in super::super) fn is_ready(self) -> bool {
        matches!(self, Self::Ready | Self::EvaluatingReady { .. })
    }
}

impl ExtensionHost {
    fn purge_extension_core(&mut self, ext_id: &str) -> Vec<ExtEffect> {
        self.abort_loaded_resumes_for(ext_id);
        self.sw_wake.remove_extension(ext_id, true);
        if let Some(removed) = self.extensions.remove(ext_id)
            && let Some(staged) = removed.staged_dir
        {
            integrity::cleanup_staged_dir(&staged);
        }
        self.forget_notifications(ext_id)
    }

    fn teardown_failed_load(&mut self, expected_id: &str, loaded_id: &str) -> Vec<ExtEffect> {
        let notif_effects = self.purge_extension_core(expected_id);
        self.verified_startup.remove(expected_id);
        let stale_sids: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.ext_id == expected_id || s.ext_id == loaded_id)
            .map(|(sid, _)| sid.clone())
            .collect();
        for sid in stale_sids {
            self.detach_session(&sid);
        }
        if is_valid_ext_id(loaded_id) {
            let _ = self.send_cdp("Extensions.uninstall", json!({ "id": loaded_id }), None);
        }
        notif_effects
    }

    fn mark_extension_loaded(&mut self, ext_id: &str) {
        if let Some(ext) = self.extensions.get_mut(ext_id) {
            ext.is_unpacked = true;
            ext.loaded = true;
        }
        self.resume_sessions_loaded_for(ext_id);
    }

    pub(super) fn handle_cdp_reply(&mut self, id: i64, msg: &Value) -> Vec<ExtEffect> {
        let mut effects = Vec::new();
        if let Some(sid) = self.pending_setup_cmds.remove(&id) {
            let ext_loaded = self.session_ext_loaded(&sid);
            self.step_session_gate(
                &sid,
                AttachGateEvent::SetupCmdReply { ok: msg.get("error").is_none(), ext_loaded },
            );
            return effects;
        }
        if let Some((sid, should_resume)) = self.pending_fetch_resume.remove(&id) {
            let ext_loaded = self.session_ext_loaded(&sid);
            self.step_session_gate(
                &sid,
                AttachGateEvent::FetchEnableReply {
                    ok: msg.get("error").is_none(),
                    should_resume,
                    ext_loaded,
                },
            );
            return effects;
        }
        if let Some(bad_id) = self.pending_stub_cleanup.remove(&id) {
            if msg.get("error").is_none() {
                let _ = self.send_cdp("Extensions.uninstall", json!({ "id": bad_id }), None);
            }
            return effects;
        }
        if let Some(expected_id) = self.pending_startup_loads.remove(&id) {
            let ok = msg.get("error").is_none();
            let loaded_id = msg.pointer("/result/id").and_then(Value::as_str).unwrap_or("");
            // Post-load fail-closed verification: confirm Chromium actually cleared
            // `Extension::ALLOW_FILE_ACCESS` (`creation_flags & 4 == 0` and
            // `newAllowFileAccess == false`) AND granted zero permissions outside
            // `ALLOWED_CHROMIUM_PERMS` under `<loaded_id>` (`review-rd274.md` Round-3 §1a).
            let file_access_revoked =
                ok && loaded_id == expected_id && crate::context::verify_extension_file_access_disabled(loaded_id);
            if file_access_revoked {
                self.mark_extension_loaded(&expected_id);
                if let Some(snap) = self.action_snapshot(&expected_id) {
                    effects.push(ExtEffect::ActionUpdated(snap));
                }
                if let Some(pos) = self.queued_clicks.iter().position(|cid| cid == &expected_id) {
                    self.queued_clicks.remove(pos);
                    effects.extend(self.click_extension(&expected_id));
                }
            } else {
                self.actions.remove(&expected_id);
                self.queued_clicks.retain(|cid| cid != &expected_id);
                effects.extend(self.teardown_failed_load(&expected_id, loaded_id));
                if loaded_id != expected_id {
                    self.uninstall_inert_stub(&expected_id);
                }
                effects.push(ExtEffect::IntegrityFailed { ext_id: expected_id.clone() });
            }
            self.pending_filter_ids.remove(&expected_id);
            if self.pending_filter_ids.is_empty() && !self.filters_ready_emitted {
                self.filters_ready_emitted = true;
                effects.push(ExtEffect::FiltersReady);
            }
            if self.pending_startup_loads.is_empty() {
                effects.push(ExtEffect::ExtensionsSynced(self.list_actions()));
            }
            return effects;
        }
        if let Some(ext_id) = self.pending_uninstall_upgrade.remove(&id) {
            if msg.get("error").is_none() {
                if let Some(ext) = self.extensions.get_mut(&ext_id) {
                    ext.is_unpacked = true;
                }
                let cid = self.send_cdp("Extensions.uninstall", json!({ "id": ext_id }), None);
                self.pending_uninstall_cmd.insert(cid, ext_id);
            } else {
                effects.push(ExtEffect::ExtensionUninstalled {
                    ext_id,
                    ok: false,
                    error: msg.get("error").map(Value::to_string),
                });
            }
            return effects;
        }
        if let Some(ext_id) = self.pending_uninstall_cmd.remove(&id) {
            let ok = msg.get("error").is_none();
            if ok {
                effects.extend(self.purge_extension_core(&ext_id));
                self.actions.remove(&ext_id);
                self.context_menus.lock().unwrap().remove_extension(&ext_id);
                self.ext_tab_ids.remove(&ext_id);
                self.ext_last_known_session_id.remove(&ext_id);
                self.announced_active.remove(&ext_id);
                self.probe_in_flight.remove(&ext_id);
                self.subscribers.retain(|_, by_ext| {
                    by_ext.remove(&ext_id);
                    !by_ext.is_empty()
                });
            }
            effects.push(ExtEffect::ExtensionUninstalled {
                ext_id,
                ok,
                error: msg.get("error").map(Value::to_string),
            });
            return effects;
        }
        if let Some(expected_id) = self.pending_reload_cmd.remove(&id) {
            let ok = msg.get("error").is_none();
            let loaded_id = msg.pointer("/result/id").and_then(Value::as_str).unwrap_or("").to_owned();
            let file_access_revoked = ok
                && is_valid_ext_id(&loaded_id)
                && loaded_id == expected_id
                && crate::context::verify_extension_file_access_disabled(&loaded_id);
            if file_access_revoked {
                self.mark_extension_loaded(&expected_id);
                effects.push(ExtEffect::ExtensionReloaded { ext_id: loaded_id, ok: true, error: None });
            } else {
                effects.extend(self.teardown_failed_load(&expected_id, &loaded_id));
                effects.push(ExtEffect::ExtensionReloaded {
                    ext_id: expected_id,
                    ok: false,
                    error: msg
                        .get("error")
                        .map(Value::to_string)
                        .or_else(|| Some("Loaded ID mismatch or file:// access not revoked".into())),
                });
            }
            return effects;
        }
        if self.seed_eval_id == Some(id) {
            self.seed_eval_id = None;
            if let Some(seed_val) = msg.pointer("/result/result/value").and_then(Value::as_i64).and_then(valid_chromium_id) {
                self.seed_session_id = Some(seed_val);
                self.trigger_tab_id_probes_all();
            }
            effects.push(ExtEffect::CloseSeedProbe);
            return effects;
        }

        let matching = self.sessions.iter().find_map(|(sid, s)| match s.shim {
            ShimState::Evaluating { eval_id, started_at }
            | ShimState::EvaluatingReady { eval_id, started_at }
                if eval_id == id =>
            {
                Some((sid.clone(), started_at, s.gate.was_paused()))
            }
            _ => None,
        });
        if let Some((sid, started_at, was_paused)) = matching {
            let val = msg.pointer("/result/result/value").and_then(Value::as_str).unwrap_or("");
            if val == "WAIT" {
                if let Some(s) = self.sessions.get_mut(&sid) {
                    s.shim = ShimState::Unshimmed;
                }
                if was_paused {
                    self.send_cdp("Debugger.resume", json!({}), Some(&sid));
                }
            } else if val == "DENIED" {
                self.cleanup_detached_session(&sid);
                let mut batch = Vec::new();
                if was_paused {
                    batch.push(self.session_cmd(&sid, "Debugger.disable", json!({})));
                    batch.push(self.session_cmd(&sid, "Debugger.resume", json!({})));
                }
                batch.push(json!({ "id": self.alloc_id(), "method": "Target.detachFromTarget", "params": { "sessionId": sid } }));
                self.pipe.send_batch(&batch);
            } else {
                let mut is_sw = false;
                let mut ext_id = String::new();
                if let Some(sess) = self.sessions.get_mut(&sid) {
                    sess.shim = ShimState::Ready;
                    let total_us = sess.attach_started.elapsed().as_micros() as u64;
                    let eval_us = started_at.elapsed().as_micros() as u64;
                    is_sw = sess.kind == SessionKind::ServiceWorker;
                    ext_id = sess.ext_id.clone();
                    let (boots, attach_us, eval_samples) = if is_sw {
                        (&mut self.metrics.sw_boots, &mut self.metrics.sw_attach_to_resume_us, &mut self.metrics.sw_shim_eval_us)
                    } else {
                        (&mut self.metrics.page_boots, &mut self.metrics.page_attach_to_resume_us, &mut self.metrics.page_shim_eval_us)
                    };
                    *boots += 1;
                    push_bounded(attach_us, total_us);
                    push_bounded(eval_samples, eval_us);
                }
                if was_paused {
                    let batch = vec![
                        self.session_cmd(&sid, "EventBreakpoints.removeInstrumentationBreakpoint", json!({ "eventName": "scriptFirstStatement" })),
                        self.session_cmd(&sid, "Debugger.disable", json!({})),
                        self.session_cmd(&sid, "Debugger.resume", json!({})),
                    ];
                    self.pipe.send_batch(&batch);
                }
                if let Some(cid) = self.active_chromium_tab_id_for(&ext_id) {
                    self.push_to_session(&sid, &json!({ "kind": "active_tab", "tabId": cid }));
                }
                if is_sw {
                    effects.extend(self.maybe_start_seed_probe());
                    if let Some(ext) = self.extensions.get_mut(&ext_id) {
                        ext.boot_count += 1;
                        if ext.boot_count > 1 {
                            self.metrics.sw_restarts += 1;
                        }
                    }
                }
                self.trigger_tab_id_probe_for(&ext_id);
            }
        }
        effects
    }
}