//! Bijective `tab_<uuid> <-> host_id` reconciliation for one [`SessionAttachment`]: wire tab
//! state, tab ownership checks, and the published-state hash.

use std::collections::hash_map::Entry;
use std::hash::{DefaultHasher, Hash, Hasher};

use browser_pane::tools::diagnostics::TabDiagnostics;
use opencode_kit::browser_rpc::{BrowserState, Tab, new_file_id, new_tab_id};

use super::{SessionAttachment, captures};
use crate::App;

impl SessionAttachment {
    /// Reconciles this session's `tab_<uuid> <-> host_tab_id` map against `BrowserHost` strictly
    /// scoped to `self.session_id`, excluding `ContextKind::Private` tabs.
    pub fn sync_tabs(&mut self, app: &mut App) -> (BrowserState, u64) {
        self.renderer_epoch
            .get_or_insert_with(|| app.workspace_panes.browser.host.renderer_epoch());
        let host_ids: Vec<u64> = app
            .workspace_panes
            .browser
            .tabs_for(&self.server_key, &self.session_id)
            .map(|ids| {
                ids.iter()
                    .copied()
                    .filter(|&id| {
                        app.workspace_panes
                            .browser
                            .host
                            .tab(id)
                            .is_some_and(|t| !matches!(t.context, browser_pane::ContextKind::Private))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let stale: Vec<u64> = self
            .host_to_wire
            .keys()
            .copied()
            .filter(|id| !host_ids.contains(id))
            .collect();
        let mut removed_ids: Vec<u64> = Vec::new();
        for host_id in stale {
            removed_ids.push(host_id);
            if let Some(wire) = self.host_to_wire.remove(&host_id) {
                self.wire_to_host.remove(&wire);
                if self.agent_tab_id.as_deref() == Some(wire.as_str()) {
                    self.agent_tab_id = None;
                }
            }
            self.generations.remove(&host_id);
            self.last_urls.remove(&host_id);
            self.refs.remove(&host_id);
            self.frames.remove(&host_id);
            self.cdp_bootstrapped.remove(&host_id);
            self.bootstrap_frame_reqs.retain(|(h, _, _)| *h != host_id);
            self.diagnostics.remove(&host_id);
            if let Some(dropped) = self.captures.remove(&host_id) {
                captures::offload_files(dropped);
            }
            self.capture_lru.retain(|(h, _)| *h != host_id);
            self.download_wire_ids.retain(|(hid, _), _| *hid != host_id);
            if let Some(rec) = self.cpu_started.remove(&host_id)
                && rec.auto_stopped.is_none()
                && app.workspace_panes.browser.host.tab_open_in_engine(host_id)
            {
                let _ = app.workspace_panes.browser.host.send_typed_cdp(host_id, "Profiler.stop", serde_json::json!({}), None);
                let _ = app.workspace_panes.browser.host.send_typed_cdp(host_id, "Profiler.disable", serde_json::json!({}), None);
            }
            self.heap_chunks.remove(&host_id);
            if self.trace_recording.as_ref().is_some_and(|r| r.host_id == host_id)
                && let Some(rec) = self.trace_recording.take()
                && rec.auto_stopped.is_none()
            {
                super::super::exec::profile::abort_trace(app, host_id);
            }
            super::super::exec::files::cleanup_tab_uploads(app, host_id);
            self.download_origins.retain(|(hid, _), _| *hid != host_id);
        }
        // Also prune any captures (for example restored from `preserved_captures`) whose tab
        // closed or turned private before `host_to_wire` registered it.
        if !self.captures.is_empty() {
            let stale_cap_tabs: Vec<u64> = self
                .captures
                .keys()
                .copied()
                .filter(|id| !host_ids.contains(id))
                .collect();
            if !stale_cap_tabs.is_empty() {
                let mut dropped = Vec::new();
                for hid in stale_cap_tabs {
                    if let Some(files) = self.captures.remove(&hid) {
                        dropped.extend(files);
                    }
                    self.capture_lru.retain(|(h, _)| *h != hid);
                }
                captures::offload_files(dropped);
                if self.captures.is_empty() {
                    self.captures.shrink_to_fit();
                    self.capture_lru.shrink_to_fit();
                }
            }
        }

        let mut added_ids: Vec<u64> = Vec::new();
        let mut tabs = Vec::with_capacity(host_ids.len());
        for host_id in &host_ids {
            let wire_id = self
                .host_to_wire
                .entry(*host_id)
                .or_insert_with(|| {
                    added_ids.push(*host_id);
                    let wid = self.restored_wire_tabs.remove(host_id).unwrap_or_else(new_tab_id);
                    self.wire_to_host.insert(wid.clone(), *host_id);
                    wid
                })
                .clone();
            let Some(tab) = app.workspace_panes.browser.host.tab(*host_id) else { continue };
            let url_changed = match self.last_urls.entry(*host_id) {
                Entry::Occupied(mut e) => {
                    let changed = e.get() != &tab.url && !tab.url.is_empty();
                    if changed {
                        e.insert(tab.url.clone());
                    }
                    changed
                }
                Entry::Vacant(v) => {
                    v.insert(tab.url.clone());
                    false
                }
            };
            if url_changed {
                self.bump_generation(*host_id);
                self.record_recording_url(*host_id, &tab.url);
            }
            let generation = *self.generations.entry(*host_id).or_insert(1);
            self.diagnostics
                .entry(*host_id)
                .or_insert_with(|| TabDiagnostics::new(self.diag_scope_seed ^ host_id));
            self.frames.entry(*host_id).or_default();
            for f in &tab.files {
                let key = (*host_id, f.id.clone());
                self.download_wire_ids.entry(key.clone()).or_insert_with(new_file_id);
                self.download_origins.entry(key).or_insert_with(|| {
                    let mut origins = if let Some(src) = f.source_url.as_ref().filter(|u| !u.is_empty()) {
                        vec![src.clone()]
                    } else {
                        self.frames
                            .get(host_id)
                            .and_then(|fr| fr.source_urls(&tab.url).ok())
                            .unwrap_or_else(|| if tab.url.is_empty() { Vec::new() } else { vec![tab.url.clone()] })
                    };
                    origins.sort_unstable();
                    origins.dedup();
                    origins
                });
            }
            tabs.push(build_wire_tab(&wire_id, tab, generation));
        }
        if !self.restored_wire_tabs.is_empty() {
            self.restored_wire_tabs.clear();
        }

        let active_wire = app
            .active_browser_tab_for_session_on(&self.server_key, &self.session_id)
            .and_then(|hid| self.host_to_wire.get(&hid).cloned());
        let focused_tab_id = self
            .agent_tab_id
            .as_ref()
            .filter(|id| self.wire_to_host.contains_key(id.as_str()))
            .cloned()
            .or(active_wire)
            .or_else(|| tabs.first().map(|t| t.id.clone()));

        if !removed_ids.is_empty() || !added_ids.is_empty() {
            let owner = self.owner_token();
            let router = &mut app.kernel.slots.get_mut(&super::super::BROWSER_RPC).router;
            for hid in removed_ids {
                router.unregister_tab(hid, &owner.key);
            }
            for hid in added_ids {
                router.register_tab(hid, owner.clone());
            }
        }
        let state = BrowserState { tabs, focused_tab_id };
        let hash = hash_state(&state);
        (state, hash)
    }

    pub fn resolve_tab(&self, app: &App, wire_tab_id: &str) -> Result<u64, String> {
        let Some(&host_id) = self.wire_to_host.get(wire_tab_id) else {
            return Err(
                "Browser tab is unavailable. Call browser.tabs.list({}) and use an existing tabID from this session; a closed tab is not replaced automatically."
                    .into(),
            );
        };
        if app.browser_tab_owner(host_id) != Some((&self.server_key, self.session_id.as_str())) {
            return Err(
                "Browser tab belongs to another session. Call browser.tabs.list({}) and use a tabID owned by this session."
                    .into(),
            );
        }
        let Some(tab) = app.workspace_panes.browser.host.tab(host_id) else {
            return Err(
                "Browser tab is unavailable. Call browser.tabs.list({}) and use an existing tabID from this session."
                    .into(),
            );
        };
        if matches!(tab.context, browser_pane::ContextKind::Private) {
            return Err("Agent browser tools cannot access private tabs.".into());
        }
        Ok(host_id)
    }

    pub fn wire_tab(&self, app: &App, host_id: u64) -> Option<Tab> {
        let wire_id = self.host_to_wire.get(&host_id)?;
        let tab = app.workspace_panes.browser.host.tab(host_id)?;
        let generation = *self.generations.get(&host_id).unwrap_or(&1);
        Some(build_wire_tab(wire_id, tab, generation))
    }
}

fn build_wire_tab(wire_id: &str, tab: &browser_pane::BrowserTab, generation: u64) -> Tab {
    Tab {
        id: wire_id.to_owned(),
        url: truncate_str(&tab.url, 16_384),
        title: truncate_str(&tab.title, 2_048),
        loading: tab.loading,
        load_error: tab.load_error.as_deref().map(|s| truncate_str(s, 2_048)),
        can_go_back: tab.can_go_back,
        can_go_forward: tab.can_go_forward,
        generation,
    }
}

fn truncate_str(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    s.chars().take(max).collect()
}

fn hash_state(state: &BrowserState) -> u64 {
    let mut h = DefaultHasher::new();
    state.focused_tab_id.hash(&mut h);
    state.tabs.len().hash(&mut h);
    for t in &state.tabs {
        t.id.hash(&mut h);
        t.url.hash(&mut h);
        t.title.hash(&mut h);
        t.loading.hash(&mut h);
        t.load_error.hash(&mut h);
        t.can_go_back.hash(&mut h);
        t.can_go_forward.hash(&mut h);
        t.generation.hash(&mut h);
    }
    h.finish()
}
