//! Native per-window browser tab persistence (`browser.tabs`, `browser.tabs.rest`, and lazy
//! `browser.tabs.icons`) and hibernated startup restoration reconciled against `SideState`.
//!
//! Only non-isolated HTTP(S) web tabs (`ContextKind::Default` or `ContextKind::RemoteServer`
//! without proxy credentials) whose `browser:<id>` key is live in `SideState` are persisted.
//! `oc-preview://`, `workspace://`, `artifact://`, `file://`, `about:blank`, and
//! `ContextKind::Private` tabs are never written to disk.

#[cfg(target_arch = "wasm32")]
mod web {
    use serde_json::Value;
    use crate::App;

    impl App {
        pub fn restore_browser_tabs(&mut self, _: &Value) -> bool { false }
        pub fn restore_browser_tabs_rest(&mut self, _: &Value, _: &Value) -> bool { false }
        pub fn browser_tabs_json_where(&self, _: &dyn Fn(&str) -> bool) -> Value { Value::Null }
        pub fn browser_tabs_stamp_where(&self, _: &dyn Fn(&str) -> bool) -> Option<u64> { Some(0) }
        pub fn browser_tabs_icons_json(&self) -> Value { Value::Null }
        pub fn browser_tabs_icons_stamp(&self) -> Option<u64> { Some(0) }
        pub fn browser_tabs_stamp(&self) -> u64 { 0 }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::hash::{DefaultHasher, Hash, Hasher};

    use browser_pane::{BrowserTab, ContextKind, RestoredTab};
    use opencode_kit::servers::ServerKey;
    use serde::{Deserialize, Serialize};
    use serde_json::Value;

    use super::super::PLUGIN;
    use crate::App;
    use crate::panels::tabs::SessionTabState;
    use crate::panels::{SIDE, SideState, panel_key};

    const SCHEMA_VERSION: u32 = 1;
    const MAX_PERSISTED_TABS: usize = 200;
    const MAX_PERSISTED_ICONS: usize = 64;
    const MAX_ICON_BYTES: usize = 8192;

    fn is_false(b: &bool) -> bool {
        !*b
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct PersistedBrowserTabs {
        #[serde(default)]
        v: u32,
        #[serde(default)]
        tabs: Vec<PersistedBrowserTab>,
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct PersistedBrowserTab {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server: Option<String>,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        strip_session_id: Option<String>,
        url: String,
        #[serde(default)]
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zoom: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote_server_id: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        agent_driven: bool,
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct PersistedBrowserIcons {
        #[serde(default)]
        v: u32,
        #[serde(default)]
        icons: BTreeMap<String, PersistedBrowserIcon>,
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct PersistedBrowserIcon {
        url: String,
        icon: String,
    }

    #[inline]
    fn parse_browser_tab_key(key: &str) -> Option<u64> {
        key.strip_prefix(PLUGIN)
            .and_then(|rest| rest.strip_prefix(':'))
            .and_then(|raw| raw.parse::<u64>().ok())
    }

    #[inline]
    fn is_browser_tab_key(key: &str, tab_id: u64) -> bool {
        parse_browser_tab_key(key) == Some(tab_id)
    }

    fn tab_state_has_browser_key(tab_state: &SessionTabState, tab_id: u64) -> bool {
        let t = &tab_state.tabs;
        t.all.iter().any(|k| is_browser_tab_key(k, tab_id))
            || t.active.as_deref().is_some_and(|k| is_browser_tab_key(k, tab_id))
            || t.selected.values().any(|k| is_browser_tab_key(k, tab_id))
            || t.panes.keys().any(|k| is_browser_tab_key(k, tab_id))
            || tab_state.preview.as_deref().is_some_and(|k| is_browser_tab_key(k, tab_id))
    }

    /// Deterministic `browser_tab_id -> actual SideState strip session id` lookup built across all
    /// sessions in `SideState` (recovers cold child-session tabs whose parent closed and fell out
    /// of `App::panel_root`).
    fn build_browser_strip_map(side: &SideState) -> HashMap<u64, &str> {
        let mut sids: Vec<&str> = side.sessions.keys().map(String::as_str).collect();
        sids.sort_unstable();
        let mut map = HashMap::new();
        for sid in sids {
            let st = &side.sessions[sid];
            let t = &st.tab_state.tabs;
            let keys = t
                .all
                .iter()
                .map(String::as_str)
                .chain(t.active.as_deref())
                .chain(t.selected.values().map(String::as_str))
                .chain(t.panes.keys().map(String::as_str))
                .chain(st.tab_state.preview.as_deref());
            for key in keys {
                if let Some(id) = parse_browser_tab_key(key) {
                    map.entry(id).or_insert(sid);
                }
            }
        }
        map
    }

    fn is_persistable_tab(tab: &BrowserTab) -> bool {
        tab.preview.is_none()
            && tab.preview_spec.is_none()
            && matches!(tab.context, ContextKind::Default | ContextKind::RemoteServer { .. })
            && browser_pane::destination_origin(&tab.url).is_some()
    }

    fn persistable_zoom(zoom: f64) -> Option<f64> {
        (zoom.is_finite() && (0.25..=5.0).contains(&zoom) && (zoom - 1.0).abs() > 0.001).then_some(zoom)
    }

    fn persistable_favicon(tab: &BrowserTab) -> Option<&str> {
        tab.favicon
            .as_deref()
            .filter(|fav| fav.starts_with("data:image/") && fav.len() <= MAX_ICON_BYTES)
    }

    fn remote_server_id(ctx: &ContextKind) -> Option<&str> {
        match ctx {
            ContextKind::RemoteServer { server_id, .. } if !server_id.trim().is_empty() => Some(server_id.trim()),
            _ => None,
        }
    }

    fn resolve_restored_server(app: &App, entry: &PersistedBrowserTab) -> ServerKey {
        if let Some(raw) = entry.server.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return ServerKey::new(raw);
        }
        if let Some(raw) = entry.remote_server_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return ServerKey::new(raw);
        }
        let from_tabs = |sid: &str| {
            app.tabs.iter().find(|t| !t.is_draft() && t.id == sid).map(|t| t.server.clone())
        };
        if let Some(srv) = from_tabs(&entry.session_id) {
            return srv;
        }
        if let Some(strip) = entry.strip_session_id.as_deref().filter(|s| !s.is_empty())
            && let Some(srv) = from_tabs(strip)
        {
            return srv;
        }
        if let crate::Route::Session { server, id } = &*app.route
            && (id == &entry.session_id || entry.strip_session_id.as_deref() == Some(id.as_str()))
        {
            return server.clone();
        }
        let from_closed = |sid: &str| {
            app.gestures
                .closed
                .entries()
                .filter(|e| !e.tab.is_draft() && e.tab.id == sid)
                .last()
                .map(|e| e.tab.server.clone())
        };
        if let Some(srv) = from_closed(&entry.session_id) {
            return srv;
        }
        if let Some(strip) = entry.strip_session_id.as_deref().filter(|s| !s.is_empty())
            && let Some(srv) = from_closed(strip)
        {
            return srv;
        }
        app.browser_server_for_session(Some(&entry.session_id))
    }

    fn find_strip_session(
        app: &App,
        side: &SideState,
        owner_srv: &ServerKey,
        owner_sid: &str,
        strip_hint: Option<&str>,
        tab_id: u64,
    ) -> Option<String> {
        if let Some(hint) = strip_hint
            && side.sessions.get(hint).is_some_and(|st| tab_state_has_browser_key(&st.tab_state, tab_id))
        {
            return Some(hint.to_owned());
        }
        let root_cow = if *owner_srv == *crate::servers::runtime::active(app) {
            std::borrow::Cow::Borrowed(app.panel_root(owner_sid))
        } else {
            crate::session_state::tab_root_of(app, owner_srv, owner_sid)
        };
        let root = root_cow.as_ref();
        if side.sessions.get(root).is_some_and(|st| tab_state_has_browser_key(&st.tab_state, tab_id)) {
            return Some(root.to_owned());
        }
        if owner_sid != root
            && side.sessions.get(owner_sid).is_some_and(|st| tab_state_has_browser_key(&st.tab_state, tab_id))
        {
            return Some(owner_sid.to_owned());
        }
        let mut sids: Vec<&str> = side.sessions.keys().map(String::as_str).collect();
        sids.sort_unstable();
        sids.into_iter()
            .find(|&sid| tab_state_has_browser_key(&side.sessions[sid].tab_state, tab_id))
            .map(str::to_owned)
    }

    impl App {
        fn visit_persistable_browser_tabs<'a>(
            &'a self,
            pred: &dyn Fn(&str) -> bool,
            limit: usize,
            mut visit: impl FnMut(&'a ServerKey, &'a str, &str, &'a BrowserTab),
        ) {
            let browser = rune::Tracked::untracked(&self.workspace_panes.browser);
            if browser.session_tabs.is_empty() || browser.host.tabs().is_empty() {
                return;
            }
            let side = self.kernel.slots.untracked(&SIDE);
            let active_srv = crate::servers::runtime::active(self);
            let mut owners: Vec<(&'a ServerKey, &'a str, &'a [u64])> = browser
                .session_tabs
                .iter()
                .map(|((srv, sid), ids)| (srv, sid.as_str(), ids.as_slice()))
                .collect();
            owners.sort_unstable_by(|a, b| a.0.as_str().cmp(b.0.as_str()).then_with(|| a.1.cmp(b.1)));
            let mut strip_map: Option<HashMap<u64, &'a str>> = None;
            let mut seen: HashSet<u64> = HashSet::new();
            let mut count = 0usize;
            for (owner_srv, owner_sid, ids) in owners {
                let root_cow = if owner_srv == active_srv {
                    std::borrow::Cow::Borrowed(self.panel_root(owner_sid))
                } else {
                    crate::session_state::tab_root_of(self, owner_srv, owner_sid)
                };
                let root = root_cow.as_ref();
                let root_st = side.sessions.get(root);
                for &tab_id in ids {
                    if count >= limit {
                        return;
                    }
                    if browser.closing_tabs.contains(&tab_id) || !seen.insert(tab_id) {
                        continue;
                    }
                    let Some(tab) = browser.host.tab(tab_id) else {
                        continue;
                    };
                    if !is_persistable_tab(tab) {
                        continue;
                    }
                    let actual_strip_sid = if root_st.is_some_and(|st| tab_state_has_browser_key(&st.tab_state, tab_id)) {
                        root
                    } else {
                        let map = strip_map.get_or_insert_with(|| build_browser_strip_map(side));
                        let Some(&sid) = map.get(&tab_id) else {
                            continue;
                        };
                        sid
                    };
                    if !pred(actual_strip_sid) {
                        continue;
                    }
                    visit(owner_srv, owner_sid, actual_strip_sid, tab);
                    count += 1;
                }
            }
        }

        fn restore_browser_tabs_from_value(&mut self, value: &Value) -> bool {
            if value.is_null() {
                return false;
            }
            let Ok(doc) = serde_json::from_value::<PersistedBrowserTabs>(value.clone()) else {
                return false;
            };
            if doc.v != SCHEMA_VERSION || doc.tabs.is_empty() {
                return false;
            }
            struct PendingRestore {
                entry: PersistedBrowserTab,
                owner_srv: ServerKey,
                strip_sid: String,
                claimed_id: Option<u64>,
            }
            let mut seen_ids: HashSet<u64> = HashSet::new();
            let mut pending: Vec<PendingRestore> = Vec::new();
            for entry in doc.tabs.into_iter().take(MAX_PERSISTED_TABS) {
                if entry.id == 0
                    || entry.session_id.is_empty()
                    || !seen_ids.insert(entry.id)
                    || browser_pane::destination_origin(&entry.url).is_none()
                {
                    continue;
                }
                let owner_srv = resolve_restored_server(self, &entry);
                let already_present = {
                    let b = rune::Tracked::untracked(&self.workspace_panes.browser);
                    b.restored_id_map.contains_key(&entry.id)
                        || (b.host.tab(entry.id).is_some()
                            && b.tabs_for(&owner_srv, &entry.session_id).is_some_and(|ids| ids.contains(&entry.id)))
                };
                if already_present {
                    continue;
                }
                let strip_sid = {
                    let side = self.kernel.slots.untracked(&SIDE);
                    find_strip_session(self, side, &owner_srv, &entry.session_id, entry.strip_session_id.as_deref(), entry.id)
                };
                if let Some(strip_sid) = strip_sid {
                    pending.push(PendingRestore { entry, owner_srv, strip_sid, claimed_id: None });
                }
            }
            if pending.is_empty() {
                return false;
            }
            // Pass 1: claim every free preferred ID across the batch before allocating any fallback IDs
            // so a colliding entry (e.g. 1 -> 2) can never steal another incoming entry's preferred ID.
            for item in &mut pending {
                item.claimed_id = self.workspace_panes.browser.host.try_claim_restored_tab_id(item.entry.id);
            }
            // Pass 2: allocate fresh collision-free IDs for any remaining colliding entries and restore all.
            let mut rekeys_by_strip: HashMap<String, HashMap<String, String>> = HashMap::new();
            for item in pending {
                let actual_id = item
                    .claimed_id
                    .unwrap_or_else(|| self.workspace_panes.browser.host.alloc_restored_tab_id());
                let context = match item.entry.remote_server_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(server_id) => ContextKind::RemoteServer {
                        server_id: server_id.to_owned(),
                        proxy: None,
                    },
                    None => ContextKind::Default,
                };
                self.workspace_panes.browser.host.restore_hibernated_tab_with_id(
                    actual_id,
                    RestoredTab {
                        url: item.entry.url,
                        title: item.entry.title,
                        favicon: None,
                        zoom: item.entry.zoom,
                        context,
                        agent_driven: item.entry.agent_driven,
                    },
                );
                let vec = self
                    .workspace_panes
                    .browser
                    .session_tabs
                    .entry((item.owner_srv, item.entry.session_id))
                    .or_default();
                if !vec.contains(&actual_id) {
                    vec.push(actual_id);
                }
                if actual_id != item.entry.id {
                    self.workspace_panes.browser.restored_id_map.insert(item.entry.id, actual_id);
                    rekeys_by_strip.entry(item.strip_sid).or_default().insert(
                        panel_key(PLUGIN, &item.entry.id.to_string()),
                        panel_key(PLUGIN, &actual_id.to_string()),
                    );
                }
            }
            let mut rekeyed = false;
            if !rekeys_by_strip.is_empty() {
                let side = self.kernel.slots.get_mut(&SIDE);
                for (strip_sid, map) in &rekeys_by_strip {
                    rekeyed |= side.rekey_session_tabs(strip_sid, map);
                }
            }
            rekeyed
        }

        fn apply_browser_tab_icons(&mut self, icons: &Value) {
            if !icons.is_null()
                && let Ok(doc) = serde_json::from_value::<PersistedBrowserIcons>(icons.clone())
                && doc.v == SCHEMA_VERSION
            {
                let mut to_apply: Vec<(u64, String)> = Vec::new();
                {
                    let b = rune::Tracked::untracked(&self.workspace_panes.browser);
                    for (raw_id, item) in doc.icons.into_iter().take(MAX_PERSISTED_ICONS) {
                        let Ok(saved_id) = raw_id.parse::<u64>() else { continue };
                        if !item.icon.starts_with("data:image/") || item.icon.len() > MAX_ICON_BYTES {
                            continue;
                        }
                        let actual_id = b.restored_id_map.get(&saved_id).copied().unwrap_or(saved_id);
                        let Some(tab) = b.host.tab(actual_id) else { continue };
                        if tab.favicon.is_some() {
                            continue;
                        }
                        let same_origin = browser_pane::destination_origin(&tab.url)
                            .is_some_and(|o| browser_pane::destination_origin(&item.url).as_deref() == Some(o.as_str()));
                        if same_origin {
                            to_apply.push((actual_id, item.icon));
                        }
                    }
                }
                for (tab_id, icon) in to_apply {
                    self.workspace_panes.browser.host.set_hibernated_favicon(tab_id, icon);
                }
            }
            if !rune::Tracked::untracked(&self.workspace_panes.browser).restored_id_map.is_empty() {
                self.workspace_panes.browser.restored_id_map.clear();
            }
        }

        pub fn restore_browser_tabs(&mut self, value: &Value) -> bool {
            self.restore_browser_tabs_from_value(value)
        }

        pub fn restore_browser_tabs_rest(&mut self, tabs: &Value, icons: &Value) -> bool {
            let rekeyed = self.restore_browser_tabs_from_value(tabs);
            self.apply_browser_tab_icons(icons);
            rekeyed
        }

        pub fn browser_tabs_json_where(&self, pred: &dyn Fn(&str) -> bool) -> Value {
            let mut tabs = Vec::new();
            self.visit_persistable_browser_tabs(pred, MAX_PERSISTED_TABS, |owner_srv, owner_sid, strip_sid, tab| {
                tabs.push(PersistedBrowserTab {
                    id: tab.id,
                    server: Some(owner_srv.as_str().to_owned()),
                    session_id: owner_sid.to_owned(),
                    strip_session_id: (strip_sid != owner_sid).then(|| strip_sid.to_owned()),
                    url: tab.url.clone(),
                    title: tab.title.clone(),
                    zoom: persistable_zoom(tab.zoom),
                    remote_server_id: remote_server_id(&tab.context).map(str::to_owned),
                    agent_driven: tab.prompts.agent_driven,
                });
            });
            if tabs.is_empty() {
                return Value::Null;
            }
            serde_json::to_value(PersistedBrowserTabs { v: SCHEMA_VERSION, tabs }).unwrap_or(Value::Null)
        }

        pub fn browser_tabs_stamp_where(&self, pred: &dyn Fn(&str) -> bool) -> Option<u64> {
            let mut h = DefaultHasher::new();
            let mut count = 0usize;
            self.visit_persistable_browser_tabs(pred, MAX_PERSISTED_TABS, |owner_srv, owner_sid, strip_sid, tab| {
                count += 1;
                tab.id.hash(&mut h);
                owner_srv.as_str().hash(&mut h);
                owner_sid.hash(&mut h);
                (strip_sid != owner_sid).then_some(strip_sid).hash(&mut h);
                tab.url.hash(&mut h);
                tab.title.hash(&mut h);
                persistable_zoom(tab.zoom).map(f64::to_bits).hash(&mut h);
                remote_server_id(&tab.context).hash(&mut h);
                tab.prompts.agent_driven.hash(&mut h);
            });
            count.hash(&mut h);
            Some(h.finish())
        }

        pub fn browser_tabs_icons_json(&self) -> Value {
            let mut icons = BTreeMap::new();
            self.visit_persistable_browser_tabs(&|_| true, MAX_PERSISTED_TABS, |_, _, _, tab| {
                if icons.len() >= MAX_PERSISTED_ICONS {
                    return;
                }
                if let Some(fav) = persistable_favicon(tab) {
                    icons.insert(
                        tab.id.to_string(),
                        PersistedBrowserIcon {
                            url: tab.url.clone(),
                            icon: fav.to_owned(),
                        },
                    );
                }
            });
            if icons.is_empty() {
                return Value::Null;
            }
            serde_json::to_value(PersistedBrowserIcons { v: SCHEMA_VERSION, icons }).unwrap_or(Value::Null)
        }

        pub fn browser_tabs_icons_stamp(&self) -> Option<u64> {
            let mut h = DefaultHasher::new();
            let mut count = 0usize;
            self.visit_persistable_browser_tabs(&|_| true, MAX_PERSISTED_TABS, |_, _, _, tab| {
                if count >= MAX_PERSISTED_ICONS {
                    return;
                }
                if let Some(fav) = persistable_favicon(tab) {
                    count += 1;
                    tab.id.hash(&mut h);
                    tab.url.hash(&mut h);
                    fav.hash(&mut h);
                }
            });
            count.hash(&mut h);
            Some(h.finish())
        }

        pub fn browser_tabs_stamp(&self) -> u64 {
            super::super::poll_fast::effective_browser_cell(self).1
        }
    }
}