//! Tab creation, teardown, LRU eviction, and async `resources/read` spawning for MCP Apps.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use browser_pane::{ContextKind, EngineStatus};
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rune::time::Instant;
use serde_json::json;

use super::host::McpAppsHost;
use super::machine::{Placement, TabEvent, ViewPhase, step_tab};
use super::panel;
use super::server::McpAppHttpServer;
use super::state::{
    LoadReply, MAX_ENTRIES, McpAppEntry, McpApps, ViewKey, active_visible_tab_ids, bump_panel_rev,
    bump_session_rev,
};

pub(super) fn spawn_resource_load(
    host: &dyn McpAppsHost,
    key: ViewKey,
    attempt: u64,
    mcp_server: String,
    uri: String,
) {
    let client = host.live_server_for_key(&key.server);
    let dir = host.session_dir(&key.server, &key.session);
    let (tx, ready, waker) = {
        let state = host.mcp_apps_untracked();
        (
            state.load_tx.clone(),
            Arc::clone(&state.load_ready),
            state.waker.clone(),
        )
    };
    let sid = key.session.clone();
    let deliver = |tx: &std::sync::mpsc::Sender<LoadReply>,
                   ready: &AtomicUsize,
                   waker: &Option<Arc<dyn Fn() + Send + Sync>>,
                   reply: LoadReply| {
        ready.fetch_add(1, Ordering::AcqRel);
        if tx.send(reply).is_ok() {
            if let Some(w) = waker {
                w();
            }
        } else {
            ready.fetch_sub(1, Ordering::AcqRel);
        }
    };
    let Some(client) = client else {
        deliver(
            &tx,
            &ready,
            &waker,
            LoadReply {
                key,
                attempt,
                result: Err("Server is not connected".into()),
            },
        );
        return;
    };
    let (tx_err, ready_err, waker_err, key_err) =
        (tx.clone(), Arc::clone(&ready), waker.clone(), key.clone());
    if let Err(err) = std::thread::Builder::new()
        .name("mcp-app-load".into())
        .spawn(move || {
            let result = opencode_kit::async_task::block_on_fast(client.mcp_app_resource(
                &mcp_server,
                dir.as_deref(),
                &sid,
                &uri,
            ));
            ready.fetch_add(1, Ordering::AcqRel);
            if tx
                .send(LoadReply {
                    key,
                    attempt,
                    result,
                })
                .is_ok()
            {
                if let Some(w) = waker {
                    w();
                }
            } else {
                ready.fetch_sub(1, Ordering::AcqRel);
            }
        })
    {
        deliver(
            &tx_err,
            &ready_err,
            &waker_err,
            LoadReply {
                key: key_err,
                attempt,
                result: Err(format!("Failed to spawn MCP App loader: {err}")),
            },
        );
    }
}

pub(super) fn register_document(
    host: &dyn McpAppsHost,
    html: Arc<str>,
    dark: bool,
    bg_hex: &str,
) -> Result<(String, String), String> {
    let srv = McpAppHttpServer::global()?;
    if let Some(w) = host.mcp_apps_untracked().waker.as_ref() {
        srv.set_waker(Arc::clone(w));
    }
    srv.register(html, dark, bg_hex)
}

/// Host appearance and locale snapshot shared across `has_pending_work` and `poll`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HostContext {
    pub(super) dark: bool,
    pub(super) bg_hex: Rc<str>,
    pub(super) locale: &'static str,
}

/// Every input read by [`current_host_context`] and `opencode_ui::palette::pal` when resolving
/// `bg_base` (`pal`'s OS accent selection key feeds only `Pal::field_selection`, never `bg_base`).
#[derive(Clone, Copy, PartialEq, Eq)]
struct HostContextKey {
    dark: bool,
    theme: usize,
    generation: u64,
    srgb: bool,
    raised: bool,
    readable: bool,
    locale: &'static str,
}

pub(super) struct CachedHostContext {
    key: HostContextKey,
    value: HostContext,
}

#[cfg(feature = "perf-monitor")]
impl CachedHostContext {
    pub(super) fn estimated_bytes(&self) -> usize {
        self.value.bg_hex.len()
    }
}

pub(super) fn current_host_context(host: &dyn McpAppsHost) -> HostContext {
    let dark = host.dark_untracked();
    let generation = opencode_ui::themes::generation();
    let theme = opencode_ui::themes::active();
    let key = HostContextKey {
        dark,
        theme,
        generation,
        srgb: rune::theme::blends_srgb(),
        raised: opencode_ui::themes::raised_contrast(),
        readable: opencode_ui::readability::active(),
        locale: opencode_i18n::locale().id(),
    };
    let slot = host.try_mcp_apps_untracked();
    if let Some(state) = slot {
        let cached = state.host_context.borrow();
        if let Some(entry) = cached.as_ref()
            && entry.key == key
        {
            return entry.value.clone();
        }
    }
    let value = HostContext {
        dark,
        bg_hex: Rc::from(opencode_ui::palette::pal(dark).bg_base.hex()),
        locale: key.locale,
    };
    if let Some(state) = slot
        && opencode_ui::themes::generation() == generation
        && opencode_ui::themes::active() == theme
    {
        *state.host_context.borrow_mut() = Some(CachedHostContext {
            key,
            value: value.clone(),
        });
    }
    value
}

pub(super) fn can_open_tab(host: &dyn McpAppsHost) -> bool {
    if host.use_mock_browser() {
        return true;
    }
    matches!(
        host.browser_host_untracked().status(),
        EngineStatus::Unchecked
            | EngineStatus::Installed
            | EngineStatus::Connecting
            | EngineStatus::Ready
    )
}

pub(super) fn is_entry_wanted(
    host: &dyn McpAppsHost,
    state: &McpApps,
    key: &ViewKey,
    entry: &McpAppEntry,
) -> bool {
    if *host.active_server() != key.server {
        return false;
    }
    match entry.placement {
        Placement::Inline => {
            host.active_session_id() == Some(key.session.as_str())
                && (state.mounted_inline.borrow().contains_key(key)
                    || state.held_for(key).is_some())
        }
        Placement::SidePanel => {
            let pkey = panel::panel_key(&key.tab_id);
            host.panel_shows(&key.session) && host.side_tab_visible(&pkey)
        }
    }
}

pub(super) fn open_tab(host: &mut dyn McpAppsHost, url: &str, title: &str) -> u64 {
    let prev_focused = host
        .browser_host_untracked()
        .focused_tab_id()
        .filter(|&id| !host.is_embed_tab(id));
    let tab_id = if host.use_mock_browser() {
        let browser = host.browser_host_mut();
        let id = browser.insert_mock_tab(url, title, EngineStatus::Ready);
        browser.set_mock_history(id, false, false);
        id
    } else {
        host.browser_host_mut().open_tab_with_context(
            url,
            Vec::new(),
            ContextKind::Private,
            false,
            true,
        )
    };
    if let Some(prev) = prev_focused {
        host.browser_host_mut().focus_tab(prev);
    }
    tab_id
}

pub(super) fn teardown_entry(host: &mut dyn McpAppsHost, entry: McpAppEntry) {
    if let ViewPhase::Ready(ready) = entry.phase {
        if let Some(srv) = McpAppHttpServer::try_global() {
            srv.push_rpc(
                &ready.token,
                &json!({
                    "jsonrpc": "2.0",
                    "id": "teardown",
                    "method": "ui/resource-teardown",
                    "params": { "reason": "unmounted" },
                }),
            );
            srv.revoke(&ready.token);
        }
        if let Some(tid) = ready.tab.tab_id()
            && host.browser_host_untracked().tab(tid).is_some()
        {
            host.browser_host_mut().close_tab(tid);
        }
    }
}

pub(super) fn remove_keys(
    host: &mut dyn McpAppsHost,
    keys: &[ViewKey],
    mut close_panel_tx: Option<&mut Tx>,
) {
    let mut removed = Vec::with_capacity(keys.len());
    let mut close_tabs: Vec<(String, String)> = Vec::new();
    let mut sessions: HashSet<(ServerKey, String)> = HashSet::new();
    let mut touched_panel = false;
    {
        let state = host.mcp_apps_mut();
        for k in keys {
            state.mounted_inline.borrow_mut().remove(k);
            let Some(entry) = state.entries.remove(k) else {
                continue;
            };
            if entry.model_context.is_some() {
                state.model_context_rev = state.model_context_rev.wrapping_add(1).max(1);
            }
            if entry.placement == Placement::SidePanel {
                touched_panel = true;
                close_tabs.push((k.session.clone(), panel::panel_key(&k.tab_id)));
            }
            if let Some(ready) = entry.ready() {
                state.token_to_key.remove(&ready.token);
                if let Some(tid) = ready.tab.tab_id() {
                    state.tab_to_key.remove(&tid);
                    if state.focused_tab == Some(tid) {
                        state.focused_tab = None;
                    }
                }
            }
            sessions.insert((k.server.clone(), k.session.clone()));
            removed.push(entry);
        }
        for (srv, sid) in &sessions {
            state
                .opened_side_sessions
                .remove(&(srv.clone(), sid.clone()));
        }
    }
    for entry in removed {
        teardown_entry(host, entry);
    }
    if let Some(tx) = close_panel_tx.as_deref_mut() {
        for (sid, pkey) in close_tabs {
            host.close_side_tab(&sid, &pkey, tx);
        }
    }
    for (srv, sid) in sessions {
        bump_session_rev(host, &srv, &sid);
    }
    if touched_panel {
        bump_panel_rev(host);
    }
    host.sync_visible_browser_tabs();
    if let Some(tx) = close_panel_tx {
        tx.instant();
    }
}

pub(super) fn evict_hidden_tabs(host: &mut dyn McpAppsHost, max_live: usize) {
    let visible = active_visible_tab_ids(host);
    let mut candidates: Vec<(ViewKey, u64, Instant)> = {
        let state = host.mcp_apps_untracked();
        state
            .entries
            .iter()
            .filter_map(|(k, e)| {
                let tid = e.ready()?.tab.tab_id()?;
                (!visible.contains(&tid)).then(|| (k.clone(), tid, e.last_used))
            })
            .collect()
    };
    let live_total = host.mcp_apps_untracked().tab_to_key.len();
    if live_total <= max_live || candidates.is_empty() {
        return;
    }
    candidates.sort_unstable_by_key(|(_, _, at)| *at);
    for (key, tid, _) in candidates.into_iter().take(live_total - max_live) {
        {
            let state = host.mcp_apps_mut();
            state.tab_to_key.remove(&tid);
            if state.focused_tab == Some(tid) {
                state.focused_tab = None;
            }
            if let Some(ready) = state.entries.get_mut(&key).and_then(McpAppEntry::ready_mut) {
                step_tab(&mut ready.tab, TabEvent::Detach(tid));
            }
        }
        if host.browser_host_untracked().tab(tid).is_some() {
            host.browser_host_mut().close_tab(tid);
        }
    }
}

pub(super) fn evict_excess_entries(host: &mut dyn McpAppsHost) {
    let visible = active_visible_tab_ids(host);
    let (total, mut candidates) = {
        let state = host.mcp_apps_untracked();
        let list: Vec<(ViewKey, Instant)> = state
            .entries
            .iter()
            .filter(|(_, e)| {
                e.placement == Placement::Inline
                    && e.ready()
                        .and_then(|r| r.tab.tab_id())
                        .is_none_or(|tid| !visible.contains(&tid))
            })
            .map(|(k, e)| (k.clone(), e.last_used))
            .collect();
        (state.entries.len(), list)
    };
    if total <= MAX_ENTRIES || candidates.is_empty() {
        return;
    }
    candidates.sort_unstable_by_key(|(_, at)| *at);
    let drop_keys: Vec<ViewKey> = candidates
        .into_iter()
        .take(total - MAX_ENTRIES)
        .map(|(k, _)| k)
        .collect();
    remove_keys(host, &drop_keys, None);
}

pub(super) fn is_drifted_url(current: &str, own_url: &str) -> bool {
    let t = current.trim();
    !(t.is_empty() || t.eq_ignore_ascii_case("about:blank") || t.starts_with(own_url))
}
