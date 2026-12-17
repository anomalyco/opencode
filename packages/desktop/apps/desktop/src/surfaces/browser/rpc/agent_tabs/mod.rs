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
use rune::{Tracked, Tx};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{BROWSER_RPC, comes_back};
use crate::App;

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeferredReadiness {
    /// Authoritatively confirmed idle sub-agent: run cleanup now.
    Ready,
    /// Server is transiently unsynchronized/unavailable or a descendant is still active: keep marker.
    Wait,
    /// Authoritatively superseded (not a sub-agent, running again, or zero tabs left): drop marker.
    Drop,
}

/// Records `host_id` as an agent-opened page: web pages go into `opened` (eligible for both
/// reuse and sub-agent execution-end closing), non-private previews go into `opened_previews`
/// (eligible for reuse only, never sub-agent reaping), and private pages are never enrolled.
pub fn note_agent_opened_tab(app: &mut App, host_id: u64) {
    let (is_preview, takeovers) = {
        let browser = Tracked::untracked(&app.workspace_panes.browser);
        let Some(t) = browser.host.tab(host_id) else { return };
        if matches!(t.context, ContextKind::Private) {
            return;
        }
        let is_preview = t.preview.is_some()
            || t.preview_spec.is_some()
            || matches!(t.context, ContextKind::Preview { .. } | ContextKind::Artifact { .. });
        (is_preview, t.prompts.user_takeovers)
    };
    let tracker = &mut app.kernel.slots.get_mut(&BROWSER_RPC).agent_tabs;
    if is_preview {
        tracker.note_opened_preview(host_id, takeovers);
    } else {
        tracker.note_opened(host_id, takeovers);
    }
}

#[inline]
pub fn tab_user_takeovers(app: &App, host_id: u64) -> u64 {
    Tracked::untracked(&app.workspace_panes.browser)
        .host
        .tab(host_id)
        .map_or(0, |t| t.prompts.user_takeovers)
}

/// Advances the recorded `user_takeovers` baseline after an agent-initiated `back`, `forward`, or
/// `reload` (which share `BrowserHost::send_user_nav`), so the agent's own navigation is never
/// misclassified as a person taking over the tab.
pub fn note_agent_nav(app: &mut App, host_id: u64, before: u64) {
    let delta = tab_user_takeovers(app, host_id).wrapping_sub(before);
    if delta == 0 || !app.kernel.slots.untracked(&BROWSER_RPC).agent_tabs.is_tracked(host_id) {
        return;
    }
    app.kernel.slots.get_mut(&BROWSER_RPC).agent_tabs.note_agent_nav_delta(host_id, delta);
}

/// Marks `host_id` as claimed by the person (selected from the side strip or focused directly),
/// removing it from automatic sub-agent and `close_on_fail` cleanup.
pub fn on_user_selected_tab(app: &mut App, host_id: u64) {
    let relevant = {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        st.agent_tabs.is_tracked(host_id)
            || (!st.agent_tabs.is_user_claimed(host_id)
                && Tracked::untracked(&app.workspace_panes.browser)
                    .host
                    .tab(host_id)
                    .is_some_and(|t| t.prompts.agent_driven))
    };
    if !relevant {
        return;
    }
    app.kernel.slots.get_mut(&BROWSER_RPC).agent_tabs.claim_by_user(host_id);
}

/// Clears any work-deferred cleanup marker when a sub-agent begins a new execution.
pub fn on_execution_started(app: &mut App, server_key: &ServerKey, sid: &str) {
    if !app.kernel.slots.untracked(&BROWSER_RPC).agent_tabs.has_deferred() {
        return;
    }
    let key = (server_key.clone(), sid.to_owned());
    let is_def = app.kernel.slots.untracked(&BROWSER_RPC).agent_tabs.is_deferred(&key);
    if is_def {
        app.kernel.slots.get_mut(&BROWSER_RPC).agent_tabs.unmark_deferred(&key);
    }
}

/// Triggered on `session.execution.{succeeded,failed,interrupted}` (non-shutdown). Closes eligible
/// agent-opened pages for `sid` and any finished sub-agent ancestors whose entire subtree is now
/// idle. Main (root) sessions are never touched.
pub fn on_execution_ended(
    app: &mut App,
    server_key: &ServerKey,
    sid: &str,
    tx: Option<&mut Tx>,
) -> bool {
    let chain = collect_subagent_chain_here(app, sid);
    if chain.is_empty() {
        return false;
    }
    reap_subagent_chain(app, server_key, &chain, tx)
}

/// Triggered on `session.deleted` when a deleted child had a surviving sub-agent parent: if that
/// parent (or a higher sub-agent ancestor) already finished and was waiting on the deleted child,
/// closes its eligible agent-opened pages now that its subtree is idle.
pub fn on_descendant_removed(
    app: &mut App,
    server_key: &ServerKey,
    surviving_parent: &str,
    tx: Option<&mut Tx>,
) -> bool {
    let chain = collect_subagent_chain_here(app, surviving_parent);
    if chain.is_empty() {
        return false;
    }
    reap_subagent_chain(app, server_key, &chain, tx)
}

fn deferred_poll_stamp(app: &App) -> u64 {
    let active_synced = u64::from(Tracked::untracked(&app.stops).active_sync.synced());
    let parked = app.checkout.parked_browser_rpc_stamp();
    let browser_ver = crate::surfaces::browser::poll_fast::effective_browser_cell(app).1;
    let rpc_ver = app.kernel.slots.version(&BROWSER_RPC);
    let mut h = active_synced ^ parked.rotate_left(13) ^ browser_ver.rotate_left(27) ^ rpc_ver.rotate_left(41);
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let out = h ^ (h >> 31);
    if out == 0 { 1 } else { out }
}

/// Event-driven drain called from `browser_rpc::poll` only while `deferred_on_work` is non-empty
/// and its O(1) readiness stamp moved (a command/profiler/DevTools call finished or a server
/// reconnected/synced). Returns `true` when at least one tab was closed.
pub(super) fn drain_deferred_if_due(app: &mut App, tx: &mut Tx) -> bool {
    let (has_deferred, prev_stamp) = {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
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
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    st.agent_tabs
        .last_deferred_stamp
        .set(if st.agent_tabs.has_deferred() { post_stamp } else { 0 });
    changed
}

fn drain_deferred(app: &mut App, tx: &mut Tx) -> bool {
    let pending: Vec<(ServerKey, String)> = app
        .kernel
        .slots
        .untracked(&BROWSER_RPC)
        .agent_tabs
        .deferred_on_work
        .iter()
        .cloned()
        .collect();
    if pending.is_empty() {
        return false;
    }
    let active_srv = crate::servers::runtime::active(app).clone();
    let mut changed = false;
    for (srv, sid) in pending {
        match deferred_readiness(app, &active_srv, &srv, &sid) {
            DeferredReadiness::Ready => {
                changed |= reap_session_tabs(app, &srv, &sid, Some(&mut *tx));
            }
            DeferredReadiness::Wait => {}
            DeferredReadiness::Drop => {
                app.kernel
                    .slots
                    .get_mut(&BROWSER_RPC)
                    .agent_tabs
                    .unmark_deferred(&(srv, sid));
            }
        }
    }
    changed
}

fn deferred_readiness(
    app: &App,
    active_srv: &ServerKey,
    server_key: &ServerKey,
    sid: &str,
) -> DeferredReadiness {
    let has_tabs = Tracked::untracked(&app.workspace_panes.browser)
        .tabs_for(server_key, sid)
        .is_some_and(|ids| !ids.is_empty());
    if !has_tabs {
        return DeferredReadiness::Drop;
    }
    if server_key == active_srv {
        if !Tracked::untracked(&app.stops).active_sync.synced() {
            return DeferredReadiness::Wait;
        }
        if !is_subagent_here(app, sid) || session_self_active_here(app, sid) {
            return DeferredReadiness::Drop;
        }
        return if subtree_active_here(app, sid) {
            DeferredReadiness::Wait
        } else {
            DeferredReadiness::Ready
        };
    }
    deferred_readiness_parked(app, server_key, sid)
}

fn is_subagent_here(app: &App, sid: &str) -> bool {
    let parent = match app.session_untracked(sid) {
        Some(info) => info.parent.as_deref(),
        None => crate::session_state::known_parent_here(app, sid),
    };
    parent.is_some_and(|p| !p.is_empty() && p != sid)
}

fn collect_subagent_chain_here(app: &App, start_sid: &str) -> Vec<String> {
    let mut chain = Vec::new();
    for cur in app.ancestors(start_sid) {
        if !is_subagent_here(app, cur) {
            break;
        }
        chain.push(cur.to_owned());
    }
    chain
}

fn session_self_active_here(app: &App, sid: &str) -> bool {
    Tracked::untracked(&app.queue.starts).has(sid)
        || Tracked::untracked(&app.running).contains(sid)
        || crate::session::meta::status::inbox_active_for_untracked(app, sid)
        || Tracked::untracked(&app.pending).iter().any(|p| p.session() == sid)
        || Tracked::untracked(&app.requests).iter().any(|(x, _)| x == sid)
}

fn subtree_active_here(app: &App, sid: &str) -> bool {
    if Tracked::untracked(&app.queue.starts).has(sid) {
        return true;
    }
    let in_subtree = |x: &str| x == sid || app.descends(x, sid);
    Tracked::untracked(&app.running).iter().any(|x| in_subtree(x))
        || Tracked::untracked(&app.inboxes)
            .keys()
            .any(|x| crate::session::meta::status::inbox_active_for_untracked(app, x) && in_subtree(x))
        || Tracked::untracked(&app.pending).iter().any(|p| in_subtree(p.session()))
        || Tracked::untracked(&app.requests).iter().any(|(x, _)| in_subtree(x))
}

fn deferred_readiness_parked(app: &App, server_key: &ServerKey, sid: &str) -> DeferredReadiness {
    let starts = Tracked::untracked(&app.queue.starts);
    if starts.has(sid) {
        return DeferredReadiness::Drop;
    }
    let idles: FxHashMap<String, Option<i64>> = crate::servers::runtime::with_parked_session_data(
        app,
        server_key,
        |sessions, _| sessions.iter().map(|s| (s.id.to_string(), s.idle.get())).collect(),
    )
    .unwrap_or_default();
    let active_ids: Option<Vec<String>> = crate::servers::runtime::with_parked_browser_rpc_data(
        app,
        server_key,
        |synced, running, inboxes, pending, requests| {
            if !synced {
                return None;
            }
            let mut ids = Vec::new();
            for x in running {
                ids.push(x.clone());
            }
            for (x, inbox) in inboxes {
                let last_idle = idles.get(x).copied().flatten();
                if comes_back::inbox_has_work(inbox, running.contains(x), starts.has(x), last_idle) {
                    ids.push(x.clone());
                }
            }
            for p in pending {
                ids.push(p.session().to_owned());
            }
            for (x, _) in requests {
                ids.push(x.clone());
            }
            Some(ids)
        },
    )
    .flatten();
    let Some(active_ids) = active_ids else {
        // Parked server vault is unavailable or unsynchronized (e.g. reconnecting): keep marker.
        return DeferredReadiness::Wait;
    };
    if active_ids.iter().any(|x| x == sid) {
        return DeferredReadiness::Drop;
    }
    let states = Tracked::untracked(&app.services.session_states);
    let parked_check = crate::servers::runtime::with_parked_session_data(app, server_key, |sessions, _| {
        let is_child = match sessions.iter().find(|s| s.id == sid) {
            Some(info) => Some(info.parent.as_deref().is_some_and(|p| !p.is_empty() && p != sid)),
            None => states
                .parent(server_key.as_str(), sid)
                .map(|p| !p.is_empty() && p != sid)
                .or_else(|| (!sessions.is_empty()).then_some(false)),
        };
        let Some(is_child) = is_child else {
            return DeferredReadiness::Wait;
        };
        if !is_child {
            return DeferredReadiness::Drop;
        }
        let descendant_active = active_ids.iter().any(|start| {
            let mut cur = start.as_str();
            for _ in 0..32 {
                let parent = match sessions.iter().find(|s| s.id == cur) {
                    Some(info) => info.parent.as_deref(),
                    None => states.parent(server_key.as_str(), cur),
                };
                let Some(p) = parent.filter(|p| !p.is_empty() && *p != cur) else {
                    return false;
                };
                if p == sid {
                    return true;
                }
                cur = p;
            }
            false
        });
        if descendant_active {
            DeferredReadiness::Wait
        } else {
            DeferredReadiness::Ready
        }
    });
    parked_check.unwrap_or(DeferredReadiness::Wait)
}

fn reap_subagent_chain(
    app: &mut App,
    server_key: &ServerKey,
    chain: &[String],
    mut tx: Option<&mut Tx>,
) -> bool {
    let mut changed = false;
    for candidate in chain {
        if subtree_active_here(app, candidate) {
            continue;
        }
        changed |= reap_session_tabs(app, server_key, candidate, tx.as_deref_mut());
    }
    changed
}

fn reap_session_tabs(
    app: &mut App,
    server_key: &ServerKey,
    sid: &str,
    mut tx: Option<&mut Tx>,
) -> bool {
    let tab_ids: Vec<u64> = Tracked::untracked(&app.workspace_panes.browser)
        .tabs_for(server_key, sid)
        .map(|ids| ids.to_vec())
        .unwrap_or_default();
    let key = (server_key.clone(), sid.to_owned());
    if tab_ids.is_empty() {
        let was_def = app.kernel.slots.untracked(&BROWSER_RPC).agent_tabs.is_deferred(&key);
        if was_def {
            app.kernel.slots.get_mut(&BROWSER_RPC).agent_tabs.unmark_deferred(&key);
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

    let was_deferred = app.kernel.slots.untracked(&BROWSER_RPC).agent_tabs.is_deferred(&key);
    if saw_active_work && !was_deferred {
        let st = app.kernel.slots.get_mut(&BROWSER_RPC);
        st.agent_tabs.deferred_on_work.insert(key.clone());
        st.agent_tabs.last_deferred_stamp.set(0);
    } else if !saw_active_work && was_deferred {
        app.kernel.slots.get_mut(&BROWSER_RPC).agent_tabs.unmark_deferred(&key);
    }

    if closed > 0 {
        eprintln!("agent pages closed: {closed} page(s) after the agent finished");
        let wake = {
            let st = app.kernel.slots.get_mut(&BROWSER_RPC);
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