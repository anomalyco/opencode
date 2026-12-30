//! Sub-agent browser tab lifecycle and `close_on_fail` ownership revalidation.
//!
//! Closes web pages opened by a sub-agent once its execution and subtree finish while preserving
//! every page the person opened, selected, used, is viewing, or still needs. Main (root) sessions
//! are deliberately untouched because a single `tabs.open` call cannot distinguish an asked-for
//! page from an ephemeral lookup.

mod close;
mod reuse;

use std::cell::Cell;
use std::collections::BTreeSet;

use browser_pane::ContextKind;
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rustc_hash::{FxHashMap, FxHashSet};

use super::super::host::{BrowserRpcHost, DeferredSubagentReadiness as DeferredReadiness};

pub(super) use self::close::{
    PendingCloseTab, close_failed_open_if_eligible, drain_pending_close_tabs,
};
use self::close::{TabDisposition, classify_tab, close_silent_agent_tab};
pub(super) use self::reuse::find_reusable_agent_tab_for_rpc;
pub use self::reuse::find_reusable_agent_tab;

/// Per-window tracker of agent-opened browser tabs (`host_id -> baseline user_takeovers`),
/// agent-opened preview tabs (eligible for reuse, never sub-agent reaping),
/// user-claimed tabs (selected/focused by the person), and finished sub-agents temporarily
/// deferred while an RPC command/profiler finishes or a parked server reconnects.
#[derive(Default)]
pub(super) struct AgentTabTracker {
    pub(super) opened: FxHashMap<u64, u64>,
    pub(super) opened_previews: FxHashMap<u64, u64>,
    pub(super) user_claimed: FxHashSet<u64>,
    deferred_on_work: BTreeSet<(ServerKey, String)>,
    last_deferred_stamp: Cell<u64>,
}

impl AgentTabTracker {
    pub(super) fn note_opened(&mut self, host_id: u64, takeovers: u64) {
        self.user_claimed.remove(&host_id);
        self.opened_previews.remove(&host_id);
        self.opened.insert(host_id, takeovers);
    }

    pub(super) fn note_opened_preview(&mut self, host_id: u64, takeovers: u64) {
        self.user_claimed.remove(&host_id);
        self.opened.remove(&host_id);
        self.opened_previews.insert(host_id, takeovers);
    }

    pub(super) fn note_agent_nav_delta(&mut self, host_id: u64, delta: u64) {
        if let Some(base) = self.opened.get_mut(&host_id) {
            *base = base.wrapping_add(delta);
        }
        if let Some(base) = self.opened_previews.get_mut(&host_id) {
            *base = base.wrapping_add(delta);
        }
    }

    #[inline]
    pub(super) fn is_tracked(&self, host_id: u64) -> bool {
        self.opened.contains_key(&host_id) || self.opened_previews.contains_key(&host_id)
    }

    #[inline]
    pub(super) fn is_user_claimed(&self, host_id: u64) -> bool {
        self.user_claimed.contains(&host_id)
    }

    #[inline]
    pub(super) fn tracks_tab(&self, host_id: u64) -> bool {
        self.opened.contains_key(&host_id)
            || self.opened_previews.contains_key(&host_id)
            || self.user_claimed.contains(&host_id)
    }

    pub(super) fn claim_by_user(&mut self, host_id: u64) {
        self.opened.remove(&host_id);
        self.opened_previews.remove(&host_id);
        self.user_claimed.insert(host_id);
    }

    pub(super) fn forget_tab(&mut self, host_id: u64) {
        self.opened.remove(&host_id);
        self.opened_previews.remove(&host_id);
        self.user_claimed.remove(&host_id);
        if self.opened.is_empty() && self.opened.capacity() > 16 {
            self.opened.shrink_to_fit();
        }
        if self.opened_previews.is_empty() && self.opened_previews.capacity() > 16 {
            self.opened_previews.shrink_to_fit();
        }
        if self.user_claimed.is_empty() && self.user_claimed.capacity() > 16 {
            self.user_claimed.shrink_to_fit();
        }
    }

    #[inline]
    pub(super) fn has_deferred(&self) -> bool {
        !self.deferred_on_work.is_empty()
    }

    #[inline]
    pub(super) fn is_deferred(&self, key: &(ServerKey, String)) -> bool {
        self.deferred_on_work.contains(key)
    }

    pub(super) fn unmark_deferred(&mut self, key: &(ServerKey, String)) -> bool {
        let removed = self.deferred_on_work.remove(key);
        if self.deferred_on_work.is_empty() {
            self.last_deferred_stamp.set(0);
        }
        removed
    }

    pub(super) fn clear_deferred(&mut self) {
        self.deferred_on_work.clear();
        self.last_deferred_stamp.set(0);
    }

    pub(super) fn clear(&mut self) {
        self.opened.clear();
        self.opened.shrink_to_fit();
        self.opened_previews.clear();
        self.opened_previews.shrink_to_fit();
        self.user_claimed.clear();
        self.user_claimed.shrink_to_fit();
        self.clear_deferred();
    }
}

/// Records `host_id` as an agent-opened page: web pages go into `opened` (eligible for both
/// reuse and sub-agent execution-end closing), non-private previews go into `opened_previews`
/// (eligible for reuse only, never sub-agent reaping), and private pages are never enrolled.
pub fn note_agent_opened_tab(app: &mut dyn BrowserRpcHost, host_id: u64) {
    let (is_preview, takeovers) = {
        let browser = app.browser_untracked();
        let Some(t) = browser.host.tab(host_id) else { return };
        if matches!(t.context, ContextKind::Private) {
            return;
        }
        let is_preview = t.preview.is_some()
            || t.preview_spec.is_some()
            || matches!(t.context, ContextKind::Preview { .. } | ContextKind::Artifact { .. });
        (is_preview, t.prompts.user_takeovers)
    };
    let tracker = &mut app.rpc_mut().agent_tabs;
    if is_preview {
        tracker.note_opened_preview(host_id, takeovers);
    } else {
        tracker.note_opened(host_id, takeovers);
    }
}

#[inline]
pub fn tab_user_takeovers(app: &dyn BrowserRpcHost, host_id: u64) -> u64 {
    app.browser_untracked()
        .host
        .tab(host_id)
        .map_or(0, |t| t.prompts.user_takeovers)
}

/// Advances the recorded `user_takeovers` baseline after an agent-initiated `back`, `forward`, or
/// `reload` (which share `BrowserHost::send_user_nav`), so the agent's own navigation is never
/// misclassified as a person taking over the tab.
pub fn note_agent_nav(app: &mut dyn BrowserRpcHost, host_id: u64, before: u64) {
    let delta = tab_user_takeovers(app, host_id).wrapping_sub(before);
    if delta == 0 || !app.rpc_untracked().agent_tabs.is_tracked(host_id) {
        return;
    }
    app.rpc_mut().agent_tabs.note_agent_nav_delta(host_id, delta);
}

/// Marks `host_id` as claimed by the person (selected from the side strip or focused directly),
/// removing it from automatic sub-agent and `close_on_fail` cleanup.
pub fn on_user_selected_tab(app: &mut dyn BrowserRpcHost, host_id: u64) {
    super::comes_back::wake_tab_suspended(app, host_id);
    let relevant = {
        let st = app.rpc_untracked();
        st.agent_tabs.is_tracked(host_id)
            || (!st.agent_tabs.is_user_claimed(host_id)
                && app.browser_untracked()
                    .host
                    .tab(host_id)
                    .is_some_and(|t| t.prompts.agent_driven))
    };
    if !relevant {
        return;
    }
    app.rpc_mut().agent_tabs.claim_by_user(host_id);
}

/// Clears any work-deferred cleanup marker when a sub-agent begins a new execution.
pub fn on_execution_started(app: &mut dyn BrowserRpcHost, server_key: &ServerKey, sid: &str) {
    super::comes_back::wake_suspended(app, server_key, sid);
    if !app.rpc_untracked().agent_tabs.has_deferred() {
        return;
    }
    let key = (server_key.clone(), sid.to_owned());
    let is_def = app.rpc_untracked().agent_tabs.is_deferred(&key);
    if is_def {
        app.rpc_mut().agent_tabs.unmark_deferred(&key);
    }
}

/// Triggered on `session.execution.{succeeded,failed,interrupted}` (non-shutdown). Closes eligible
/// agent-opened pages for `sid` and any finished sub-agent ancestors whose entire subtree is now
/// idle. Main (root) sessions are never touched.
pub fn on_execution_ended(
    app: &mut dyn BrowserRpcHost,
    server_key: &ServerKey,
    sid: &str,
    tx: Option<&mut Tx>,
) -> bool {
    let chain = app.subagent_chain_here(sid);
    if chain.is_empty() {
        return false;
    }
    reap_subagent_chain(app, server_key, &chain, tx)
}

/// Triggered on `session.deleted` when a deleted child had a surviving sub-agent parent: if that
/// parent (or a higher sub-agent ancestor) already finished and was waiting on the deleted child,
/// closes its eligible agent-opened pages now that its subtree is idle.
pub fn on_descendant_removed(
    app: &mut dyn BrowserRpcHost,
    server_key: &ServerKey,
    surviving_parent: &str,
    tx: Option<&mut Tx>,
) -> bool {
    let chain = app.subagent_chain_here(surviving_parent);
    if chain.is_empty() {
        return false;
    }
    reap_subagent_chain(app, server_key, &chain, tx)
}

fn deferred_poll_stamp(app: &dyn BrowserRpcHost) -> u64 {
    let active_synced = u64::from(app.active_sync_synced());
    let parked = app.parked_browser_rpc_stamp();
    let browser_ver = app.effective_browser_cell().1;
    let rpc_ver = app.rpc_cell().1;
    let mut h = active_synced ^ parked.rotate_left(13) ^ browser_ver.rotate_left(27) ^ rpc_ver.rotate_left(41);
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let out = h ^ (h >> 31);
    if out == 0 { 1 } else { out }
}

/// Event-driven drain called from `browser_rpc::poll` only while `deferred_on_work` is non-empty
/// and its O(1) readiness stamp moved (a command/profiler/DevTools call finished or a server
/// reconnected/synced). Returns `true` when at least one tab was closed.
pub(super) fn drain_deferred_if_due(app: &mut dyn BrowserRpcHost, tx: &mut Tx) -> bool {
    let (has_deferred, prev_stamp) = {
        let st = app.rpc_untracked();
        (st.agent_tabs.has_deferred(), st.agent_tabs.last_deferred_stamp.get())
    };
    if !has_deferred {
        return false;
    }
    let stamp = deferred_poll_stamp(app);
    if prev_stamp == stamp {
        return false;
    }
    let changed = drain_deferred(app, tx);
    let post_stamp = deferred_poll_stamp(app);
    let st = app.rpc_untracked();
    st.agent_tabs
        .last_deferred_stamp
        .set(if st.agent_tabs.has_deferred() { post_stamp } else { 0 });
    changed
}

fn drain_deferred(app: &mut dyn BrowserRpcHost, tx: &mut Tx) -> bool {
    let pending: Vec<(ServerKey, String)> = app.rpc_untracked()
        .agent_tabs
        .deferred_on_work
        .iter()
        .cloned()
        .collect();
    if pending.is_empty() {
        return false;
    }
    let active_srv = app.active_server().clone();
    let mut changed = false;
    for (srv, sid) in pending {
        match deferred_readiness(app, &active_srv, &srv, &sid) {
            DeferredReadiness::Ready => {
                changed |= reap_session_tabs(app, &srv, &sid, Some(&mut *tx));
            }
            DeferredReadiness::Wait => {}
            DeferredReadiness::Drop => {
                app.rpc_mut()
                    .agent_tabs
                    .unmark_deferred(&(srv, sid));
            }
        }
    }
    changed
}

fn deferred_readiness(
    app: &dyn BrowserRpcHost,
    active_srv: &ServerKey,
    server_key: &ServerKey,
    sid: &str,
) -> DeferredReadiness {
    let has_tabs = app.browser_untracked()
        .tabs_for(server_key, sid)
        .is_some_and(|ids| !ids.is_empty());
    if !has_tabs {
        return DeferredReadiness::Drop;
    }
    if server_key == active_srv {
        if !app.active_sync_synced() {
            return DeferredReadiness::Wait;
        }
        if !app.is_child_session_on(server_key, sid) || app.session_self_active_here(sid) {
            return DeferredReadiness::Drop;
        }
        return if app.subtree_active_here(sid) {
            DeferredReadiness::Wait
        } else {
            DeferredReadiness::Ready
        };
    }
    app.parked_subagent_deferred_readiness(server_key, sid)
}

fn reap_subagent_chain(
    app: &mut dyn BrowserRpcHost,
    server_key: &ServerKey,
    chain: &[String],
    mut tx: Option<&mut Tx>,
) -> bool {
    let mut changed = false;
    for candidate in chain {
        if app.subtree_active_here(candidate) {
            continue;
        }
        changed |= reap_session_tabs(app, server_key, candidate, tx.as_deref_mut());
    }
    changed
}

fn reap_session_tabs(
    app: &mut dyn BrowserRpcHost,
    server_key: &ServerKey,
    sid: &str,
    mut tx: Option<&mut Tx>,
) -> bool {
    let tab_ids: Vec<u64> = app.browser_untracked()
        .tabs_for(server_key, sid)
        .map(|ids| ids.to_vec())
        .unwrap_or_default();
    let key = (server_key.clone(), sid.to_owned());
    if tab_ids.is_empty() {
        let was_def = app.rpc_untracked().agent_tabs.is_deferred(&key);
        if was_def {
            app.rpc_mut().agent_tabs.unmark_deferred(&key);
        }
        return false;
    }

    let mut closed = 0usize;
    let mut saw_active_work = false;
    for tab_id in tab_ids {
        match classify_tab(app, tab_id) {
            TabDisposition::Close => {
                close_silent_agent_tab(app, server_key, sid, tab_id, tx.as_deref_mut());
                closed += 1;
            }
            TabDisposition::DeferWork => saw_active_work = true,
            TabDisposition::Keep => {}
        }
    }

    let was_deferred = app.rpc_untracked().agent_tabs.is_deferred(&key);
    if saw_active_work && !was_deferred {
        let st = app.rpc_mut();
        st.agent_tabs.deferred_on_work.insert(key.clone());
        st.agent_tabs.last_deferred_stamp.set(0);
    } else if !saw_active_work && was_deferred {
        app.rpc_mut().agent_tabs.unmark_deferred(&key);
    }

    if closed > 0 {
        opencode_kernel::diag_eprintln!("agent pages closed: {closed} page(s) after the agent finished");
        let wake = {
            let st = app.rpc_mut();
            if st.sessions.contains_key(&key) {
                st.router.mark_sync_dirty(key);
            }
            st.reconcile_stamp.set(None);
            st.waker.clone()
        };
        if let Some(w) = wake {
            w();
        }
        true
    } else {
        false
    }
}