//! Queue and resolve site permission requests, including agent timeouts.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use rune::time::Instant;

use super::{
    AGENT_PERMISSION_TIMEOUT_MS, InputGuard, PermissionGate, PermissionScope, QueuedPermission,
    QueuedPrompt, SitePermissions, SiteSetting, store,
};
use crate::protocol::{PermissionKind, PermissionPrompt};

fn permission_key(request: &PermissionPrompt, agent_driven: bool) -> String {
    let mut key = request.origin.clone();
    key.push('\n');
    for (i, kind) in request.kinds.iter().enumerate() {
        if i > 0 { key.push(','); }
        key.push_str(kind.as_str());
    }
    if agent_driven { key.push_str("\nagent"); }
    key
}

impl PermissionGate {
    pub fn wake_at(&self) -> Option<Instant> {
        let Self::Prompting { queue } = self else { return None };
        let head_guard = queue.front().and_then(|q| q.input.wake_at());
        queue.iter().filter_map(|q| q.expires_at).chain(head_guard).min()
    }

    /// Evaluates an incoming permission request against scope-partitioned kept + visit decisions.
    /// Returns `Some((allow, dismiss, persist))` to answer immediately without showing a bar, else enqueues.
    pub fn evaluate(
        &mut self,
        request: PermissionPrompt,
        agent_driven: bool,
        scope: &PermissionScope,
        kept: &SitePermissions,
        visit: &HashMap<(String, PermissionKind), SiteSetting>,
        now: Instant,
    ) -> Option<(bool, bool, bool)> {
        if request.kinds.is_empty()
            || request.origin != request.top_origin
            || !store::trustworthy_origin(&request.origin)
        {
            return Some((false, true, false));
        }
        let is_profile = matches!(scope, PermissionScope::Profile);
        let (mut all_allowed, mut all_kept) = (true, true);
        for &kind in &request.kinds {
            let kept_val = kept.get_scoped(scope, &request.origin, kind);
            let visit_val = visit.get(&(request.origin.clone(), kind)).copied();
            if kept_val == Some(SiteSetting::Block) { return Some((false, !is_profile, is_profile)); }
            if visit_val == Some(SiteSetting::Block) { return Some((false, true, false)); }
            if kept_val != Some(SiteSetting::Allow) { all_kept = false; }
            // Agent tabs never inherit kept user permissions (`site-permissions.ts`).
            if agent_driven || (kept_val != Some(SiteSetting::Allow) && visit_val != Some(SiteSetting::Allow)) {
                all_allowed = false;
            }
        }
        if all_allowed { return Some((true, false, all_kept && is_profile)); }
        let key = permission_key(&request, agent_driven);
        if let Self::Prompting { queue } = self && let Some(item) = queue.iter_mut().find(|q| q.key == key) {
            // Coalesce duplicate requests without resetting `InputGuard` so a spamming page
            // cannot keep buttons permanently locked or flicker an active prompt.
            item.extra_ids.push_back(request.id);
            item.asked = item.asked.saturating_add(1);
            return None;
        }
        self.push_entry(QueuedPermission {
            key,
            request,
            extra_ids: VecDeque::new(),
            asked: 1,
            agent_driven,
            input: InputGuard::arm(now),
            expires_at: agent_driven.then(|| now + Duration::from_millis(AGENT_PERMISSION_TIMEOUT_MS)),
        });
        None
    }

    pub fn dismiss_by_id(&mut self, id: u64, now: Instant) -> bool {
        let Self::Prompting { queue } = self else { return false };
        let (mut changed, mut remove_idx) = (false, None);
        for (idx, item) in queue.iter_mut().enumerate() {
            if item.request.id == id {
                changed = true;
                if let Some(next_id) = item.extra_ids.pop_front() {
                    item.request.id = next_id;
                } else {
                    remove_idx = Some(idx);
                }
                break;
            }
            if let Some(pos) = item.extra_ids.iter().position(|&eid| eid == id) {
                item.extra_ids.remove(pos);
                changed = true;
                break;
            }
        }
        if let Some(idx) = remove_idx {
            queue.remove(idx);
            if queue.is_empty() {
                *self = Self::Idle;
            } else if idx == 0 && let Some(next) = queue.front_mut() {
                next.input = InputGuard::arm(now);
            }
        }
        changed
    }

    pub fn tick(&mut self, now: Instant) -> (bool, Vec<u64>) {
        let Self::Prompting { queue } = self else { return (false, Vec::new()) };
        let (mut expired, mut head_changed, mut idx) = (Vec::new(), false, 0);
        while idx < queue.len() {
            if queue[idx].expires_at.is_some_and(|exp| now >= exp) {
                if let Some(item) = queue.remove(idx) {
                    head_changed |= idx == 0;
                    expired.extend(item.all_ids());
                }
            } else {
                idx += 1;
            }
        }
        if queue.is_empty() {
            *self = Self::Idle;
            return (!expired.is_empty(), expired);
        }
        let mut changed = !expired.is_empty();
        if let Some(head) = queue.front_mut() {
            if head_changed { head.input = InputGuard::arm(now); } else { changed |= head.input.tick(now); }
        }
        (changed, expired)
    }
}
