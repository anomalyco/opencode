//! Coordinate prompt state across tab input, navigation, and engine resets.

use std::hash::{Hash, Hasher};

use rune::time::Instant;

use super::{
    AuthGate, BlockedGuardReason, DialogGate, DocumentPromptState, MAX_SIGN_IN_ATTEMPTS,
    PermissionGate, PopupGate, REALM_TEXT_MAX, TabPromptState, sanitize_single_line_prompt,
};
use crate::protocol::AuthChallenge;

impl TabPromptState {
    pub fn record_document_input(&mut self) {
        self.user_takeovers = self.user_takeovers.wrapping_add(1);
        if !self.agent_driven { self.doc.document_input = true; }
    }

    pub fn set_blocked_guard_notice(&mut self, reason: BlockedGuardReason, now: Instant) {
        self.blocked_guard.show(reason, now);
    }

    pub fn clear_blocked_guard_notice(&mut self) { self.blocked_guard.clear(); }
    pub fn blocked_guard_armed(&self) -> bool { self.blocked_guard.is_armed() }

    /// Re-arms every open prompt/banner `InputGuard` when a tab is revealed or focused so prompts
    /// that opened while hidden never accept a click within 500 ms of becoming visible.
    pub fn rearm_visible(&mut self, now: Instant) {
        self.dialog.rearm(now);
        self.permission.rearm(now);
        self.auth.rearm(now);
        self.popup.rearm(now);
        self.blocked_guard.rearm(now);
    }

    /// Resets "stop further dialogs" strictly when the engine reports a new main-frame document
    /// load (`on_load_start`), never on `history.replaceState` / `pushState` / hash changes.
    pub fn on_snapshot_document(&mut self, snap_doc: u64) {
        if snap_doc > 0 && snap_doc != self.document {
            if self.document > 0 {
                self.dialog.on_document_committed();
                self.doc = DocumentPromptState::default();
            }
            self.document = snap_doc;
        }
    }

    pub fn has_blocking_modal(&self) -> bool {
        self.dialog.open().is_some() || self.auth.active().is_some()
    }

    /// The tab waits on the user: a page dialog, a permission request or a sign-in (official
    /// `PromptView`, `packages/gui-plugins/src/browser/ipc.ts:97-145`). A blocked pop-up is not one.
    pub fn waiting_on_user(&self) -> bool {
        self.has_blocking_modal() || self.permission.active().is_some()
    }

    pub fn wake_at(&self) -> Option<Instant> {
        [self.dialog.wake_at(), self.permission.wake_at(), self.auth.wake_at(), self.popup.wake_at(), self.blocked_guard.wake_at()]
            .into_iter()
            .flatten()
            .min()
    }

    pub fn reset_for_engine(&mut self) {
        self.dialog.reset();
        self.permission = PermissionGate::Idle;
        self.auth = AuthGate::Idle;
        self.popup = PopupGate::Idle;
        self.document = 0;
        self.doc = DocumentPromptState::default();
    }

    /// Context switched (`reopen_tab_as_preview` / `reopen_tab_as_web`): clears visit-scoped
    /// permissions, auth state, and notices while keeping `agent_driven` and `driver`.
    pub fn reset_for_context_switch(&mut self) {
        self.visit_permissions.clear();
        self.auth_attempts.clear();
        self.auth_dismissed.clear();
        self.agent_auth_required = None;
        self.clear_blocked_guard_notice();
        self.reset_for_engine();
    }

    /// User started a navigation/reload/back/forward: dismissed auth sites ask again (`prompt-machine.ts:182`).
    pub fn on_user_nav(&mut self) {
        self.user_takeovers = self.user_takeovers.wrapping_add(1);
        self.auth_attempts.clear();
        self.auth_dismissed.clear();
        self.popup.dismiss();
        self.doc.document_input = false;
    }

    /// Top-level URL changed: allow scripted dialogs again only on a new document (`new_document`:
    /// the change came with a load, not `history.replaceState`/`pushState` or a hash change, which
    /// a page could use to undo "stop dialogs"), clear visit permissions and auth/permission
    /// prompts on origin change (`prompt-machine.ts:189`, `dialog-machine.ts:182`).
    /// Returns `(cancel_permission_ids, cancel_auth_ids)` to settle in the engine.
    pub fn on_document_committed(&mut self, old_url: &str, new_url: &str, new_document: bool) -> (Vec<u64>, Vec<u64>) {
        if new_document { self.dialog.on_document_committed(); }
        self.popup.dismiss();
        self.agent_auth_required = None;
        self.doc = DocumentPromptState::default();
        self.clear_blocked_guard_notice();
        if crate::policy::destination_origin(old_url) == crate::policy::destination_origin(new_url) {
            return (Vec::new(), Vec::new());
        }
        self.visit_permissions.clear();
        self.auth_attempts.clear();
        self.auth_dismissed.clear();
        (self.permission.drain_all_ids(), self.auth.drain_all_ids())
    }

    pub fn auth_challenge(&mut self, mut challenge: AuthChallenge, now: Instant) -> Option<u64> {
        let key = format!("{}\n{}", challenge.origin, challenge.scheme.to_ascii_lowercase());
        if self.auth_dismissed.contains(&key) { return Some(challenge.id); }
        let next = self.auth_attempts.get(&key).copied().unwrap_or(0).saturating_add(1);
        if next > MAX_SIGN_IN_ATTEMPTS { return Some(challenge.id); }
        self.auth_attempts.insert(key.clone(), next);
        challenge.realm = sanitize_single_line_prompt(&challenge.realm, REALM_TEXT_MAX);
        challenge.host = sanitize_single_line_prompt(&challenge.host, REALM_TEXT_MAX);
        self.auth.push(key, challenge, next, now);
        None
    }

    /// Zero-allocation state hash for `Dep::Browser` invalidation (`ours.md` §3.2).
    pub fn hash_state(&self, h: &mut impl Hasher) {
        self.agent_driven.hash(h);
        self.driver.hash(h);
        self.blocked_guard.reason().hash(h);
        match &self.dialog {
            DialogGate::Idle { stopped, .. } => (0u8, *stopped).hash(h),
            DialogGate::Open { dialog, queue, repeat, input } => {
                (1u8, dialog.id, dialog.kind as u8, queue.len(), *repeat, input.is_live()).hash(h);
            }
        }
        match &self.permission {
            PermissionGate::Idle => 0u8.hash(h),
            PermissionGate::Prompting { queue } => if let Some(q) = queue.front() {
                (1u8, q.request.id, q.asked, queue.len(), q.agent_driven, q.input.is_live()).hash(h);
            },
        }
        match &self.auth {
            AuthGate::Idle => 0u8.hash(h),
            AuthGate::Prompting { queue } => if let Some(a) = queue.front() {
                (1u8, a.challenge.id, a.attempt, a.asked, queue.len(), a.input.is_live()).hash(h);
            },
        }
        match &self.popup {
            PopupGate::Idle => 0u8.hash(h),
            PopupGate::Blocked { url, count, input } => (1u8, url, *count, input.is_live()).hash(h),
        }
    }
}
