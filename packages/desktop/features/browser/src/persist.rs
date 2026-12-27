//! Native per-window browser tab persistence (`browser.tabs`, `browser.tabs.rest`, and lazy
//! `browser.tabs.icons`) and hibernated startup restoration reconciled against `SideState`.
//!
//! Only non-isolated HTTP(S) web tabs (`ContextKind::Default` or `ContextKind::RemoteServer`
//! without proxy credentials) whose `browser:<id>` key is live in `SideState` are persisted.
//! `oc-preview://`, `workspace://`, `artifact://`, `file://`, `about:blank`, and
//! `ContextKind::Private` tabs are never written to disk.

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::{BTreeMap, HashMap};
    use std::hash::{DefaultHasher, Hash, Hasher};

    use browser_pane::{BrowserTab, ContextKind, RestoredTab};
    use opencode_kit::servers::ServerKey;
    use rustc_hash::{FxHashMap, FxHashSet};
    use serde::Deserialize;
    use serde_json::{Map, Number, Value};

    use super::super::host::{BrowserSurfaceHost, browser_panel_key};

    const SCHEMA_VERSION: u32 = 1;
    const MAX_PERSISTED_TABS: usize = 200;
    const MAX_PERSISTED_ICONS: usize = 64;
    const MAX_ICON_BYTES: usize = 8192;

    // `serde::Deserializer<'de> for &'de Value` yields `&'de str` directly for already-decoded
    // `Value::String` values and map keys, so `&'a str` avoids allocations even inside `Option` and
    // `BTreeMap` keys (where `#[serde(borrow)]` on `Cow<'a, str>` still allocates in `serde_derive`).
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct BorrowedBrowserTabs<'a> {
        #[serde(default)]
        v: u32,
        #[serde(default, borrow)]
        tabs: Vec<BorrowedBrowserTab<'a>>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct BorrowedBrowserTab<'a> {
        id: u64,
        #[serde(default)]
        server: Option<&'a str>,
        session_id: &'a str,
        #[serde(default)]
        strip_session_id: Option<&'a str>,
        url: &'a str,
        #[serde(default)]
        title: &'a str,
        #[serde(default)]
        zoom: Option<f64>,
        #[serde(default)]
        remote_server_id: Option<&'a str>,
        #[serde(default)]
        agent_driven: bool,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct BorrowedBrowserIcons<'a> {
        #[serde(default)]
        v: u32,
        #[serde(default, borrow)]
        icons: BTreeMap<&'a str, BorrowedBrowserIcon<'a>>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct BorrowedBrowserIcon<'a> {
        url: &'a str,
        icon: &'a str,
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

    fn resolve_restored_server(app: &dyn BrowserSurfaceHost, entry: &BorrowedBrowserTab<'_>) -> ServerKey {
        if let Some(raw) = entry.server.map(str::trim).filter(|s| !s.is_empty()) {
            return ServerKey::new(raw);
        }
        if let Some(raw) = entry.remote_server_id.map(str::trim).filter(|s| !s.is_empty()) {
            return ServerKey::new(raw);
        }
        if let Some(srv) = app.open_or_closed_tab_server(
            entry.session_id,
            entry.strip_session_id.filter(|s| !s.is_empty()),
        ) {
            return srv;
        }
        app.browser_server_for_session(Some(entry.session_id))
    }

    fn visit_persistable_browser_tabs<'a>(
        app: &'a dyn BrowserSurfaceHost,
        pred: &dyn Fn(&str) -> bool,
        limit: usize,
        mut visit: impl FnMut(&'a ServerKey, &'a str, &str, &'a BrowserTab),
    ) {
        let browser = app.browser_untracked();
        if browser.session_tabs.is_empty() || browser.host.tabs().is_empty() {
            return;
        }
        let active_srv = app.active_server();
        let mut owners: Vec<(&'a ServerKey, &'a str, &'a [u64])> = browser
            .session_tabs
            .iter()
            .map(|((srv, sid), ids)| (srv, sid.as_str(), ids.as_slice()))
            .collect();
        owners.sort_unstable_by(|a, b| a.0.as_str().cmp(b.0.as_str()).then_with(|| a.1.cmp(b.1)));
        let mut strip_map: Option<FxHashMap<u64, String>> = None;
        let mut seen: FxHashSet<u64> = FxHashSet::default();
        let mut count = 0usize;
        for (owner_srv, owner_sid, ids) in owners {
            let root_cow = if owner_srv == active_srv {
                std::borrow::Cow::Borrowed(app.panel_root(owner_sid))
            } else {
                app.tab_root_of( owner_srv, owner_sid)
            };
            let root = root_cow.as_ref();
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
                let actual_strip_sid = if app.strip_has_browser_tab_untracked(root, tab_id) {
                    root
                } else {
                    let map = strip_map.get_or_insert_with(|| app.build_browser_strip_map());
                    let Some(sid) = map.get(&tab_id).map(String::as_str) else {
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

    fn restore_browser_tabs_from_value(app: &mut dyn BrowserSurfaceHost, value: &Value) -> bool {
        if value.is_null() {
            return false;
        }
        let Ok(doc) = BorrowedBrowserTabs::deserialize(value) else {
            return false;
        };
        if doc.v != SCHEMA_VERSION || doc.tabs.is_empty() {
            return false;
        }
        struct PendingRestore<'a> {
            entry: BorrowedBrowserTab<'a>,
            owner_srv: ServerKey,
            strip_sid: String,
            claimed_id: Option<u64>,
        }
        let mut seen_ids: FxHashSet<u64> = FxHashSet::default();
        let mut pending: Vec<PendingRestore<'_>> = Vec::new();
        for entry in doc.tabs.into_iter().take(MAX_PERSISTED_TABS) {
            if entry.id == 0
                || entry.session_id.is_empty()
                || !seen_ids.insert(entry.id)
                || browser_pane::destination_origin(entry.url).is_none()
            {
                continue;
            }
            let owner_srv = resolve_restored_server(app, &entry);
            let already_present = {
                let b = app.browser_untracked();
                b.restored_id_map.contains_key(&entry.id)
                    || (b.host.tab(entry.id).is_some()
                        && b.tabs_for(&owner_srv, entry.session_id).is_some_and(|ids| ids.contains(&entry.id)))
            };
            if already_present {
                continue;
            }
            let strip_sid = app.strip_session_for_browser_tab(&owner_srv, entry.session_id, entry.strip_session_id, entry.id);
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
            item.claimed_id = app.browser_mut().host.try_claim_restored_tab_id(item.entry.id);
        }
        // Pass 2: allocate fresh collision-free IDs for any remaining colliding entries and restore all.
        let mut rekeys_by_strip: HashMap<String, HashMap<String, String>> = HashMap::new();
        for item in pending {
            let actual_id = item
                .claimed_id
                .unwrap_or_else(|| app.browser_mut().host.alloc_restored_tab_id());
            let context = match item.entry.remote_server_id.map(str::trim).filter(|s| !s.is_empty()) {
                Some(server_id) => ContextKind::RemoteServer {
                    server_id: server_id.to_owned(),
                    proxy: None,
                },
                None => ContextKind::Default,
            };
            app.browser_mut().host.restore_hibernated_tab_with_id(
                actual_id,
                RestoredTab {
                    url: item.entry.url.to_owned(),
                    title: item.entry.title.to_owned(),
                    favicon: None,
                    zoom: item.entry.zoom,
                    context,
                    agent_driven: item.entry.agent_driven,
                },
            );
            let vec = app.browser_mut().session_tabs
                .entry((item.owner_srv, item.entry.session_id.to_owned()))
                .or_default();
            if !vec.contains(&actual_id) {
                vec.push(actual_id);
            }
            if actual_id != item.entry.id {
                app.browser_mut().restored_id_map.insert(item.entry.id, actual_id);
                rekeys_by_strip.entry(item.strip_sid).or_default().insert(
                    browser_panel_key(item.entry.id),
                    browser_panel_key(actual_id),
                );
            }
        }
        let mut rekeyed = false;
        for (strip_sid, map) in &rekeys_by_strip {
            rekeyed |= app.rekey_session_tabs(strip_sid, map);
        }
        rekeyed
    }

    fn apply_browser_tab_icons(app: &mut dyn BrowserSurfaceHost, icons: &Value) {
        if !icons.is_null()
            && let Ok(doc) = BorrowedBrowserIcons::deserialize(icons)
            && doc.v == SCHEMA_VERSION
        {
            let mut to_apply: Vec<(u64, String)> = Vec::new();
            {
                let b = app.browser_untracked();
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
                        .is_some_and(|o| browser_pane::destination_origin(item.url).as_deref() == Some(o.as_str()));
                    if same_origin {
                        to_apply.push((actual_id, item.icon.to_owned()));
                    }
                }
            }
            for (tab_id, icon) in to_apply {
                app.browser_mut().host.set_hibernated_favicon(tab_id, icon);
            }
        }
        if !app.browser_untracked().restored_id_map.is_empty() {
            app.browser_mut().restored_id_map.clear();
        }
    }

    pub fn restore_browser_tabs(app: &mut dyn BrowserSurfaceHost, value: &Value) -> bool {
        restore_browser_tabs_from_value(app, value)
    }

    pub fn restore_browser_tabs_rest(app: &mut dyn BrowserSurfaceHost, tabs: &Value, icons: &Value) -> bool {
        let rekeyed = restore_browser_tabs_from_value(app, tabs);
        apply_browser_tab_icons(app, icons);
        rekeyed
    }

    pub fn browser_tabs_json_where(app: &dyn BrowserSurfaceHost, pred: &dyn Fn(&str) -> bool) -> Value {
        let mut tabs = Vec::new();
        visit_persistable_browser_tabs(app, pred, MAX_PERSISTED_TABS, |owner_srv, owner_sid, strip_sid, tab| {
            let has_strip = strip_sid != owner_sid;
            let zoom = persistable_zoom(tab.zoom);
            let remote_id = remote_server_id(&tab.context);
            let mut entry = Map::with_capacity(
                5 + usize::from(has_strip)
                    + usize::from(zoom.is_some())
                    + usize::from(remote_id.is_some())
                    + usize::from(tab.prompts.agent_driven),
            );
            entry.insert("id".to_owned(), Value::from(tab.id));
            entry.insert("server".to_owned(), Value::String(owner_srv.as_str().to_owned()));
            entry.insert("sessionId".to_owned(), Value::String(owner_sid.to_owned()));
            if has_strip {
                entry.insert("stripSessionId".to_owned(), Value::String(strip_sid.to_owned()));
            }
            entry.insert("url".to_owned(), Value::String(tab.url.clone()));
            entry.insert("title".to_owned(), Value::String(tab.title.clone()));
            if let Some(zoom) = zoom {
                entry.insert("zoom".to_owned(), Number::from_f64(zoom).map_or(Value::Null, Value::Number));
            }
            if let Some(remote_id) = remote_id {
                entry.insert("remoteServerId".to_owned(), Value::String(remote_id.to_owned()));
            }
            if tab.prompts.agent_driven {
                entry.insert("agentDriven".to_owned(), Value::Bool(true));
            }
            tabs.push(Value::Object(entry));
        });
        if tabs.is_empty() {
            return Value::Null;
        }
        let mut root = Map::with_capacity(2);
        root.insert("v".to_owned(), Value::from(SCHEMA_VERSION));
        root.insert("tabs".to_owned(), Value::Array(tabs));
        Value::Object(root)
    }

    pub fn browser_tabs_stamp_where(app: &dyn BrowserSurfaceHost, pred: &dyn Fn(&str) -> bool) -> Option<u64> {
        let mut h = DefaultHasher::new();
        let mut count = 0usize;
        visit_persistable_browser_tabs(app, pred, MAX_PERSISTED_TABS, |owner_srv, owner_sid, strip_sid, tab| {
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

    pub fn browser_tabs_icons_json(app: &dyn BrowserSurfaceHost) -> Value {
        let mut icons = Map::new();
        visit_persistable_browser_tabs(app, &|_| true, MAX_PERSISTED_TABS, |_, _, _, tab| {
            if icons.len() >= MAX_PERSISTED_ICONS {
                return;
            }
            if let Some(fav) = persistable_favicon(tab) {
                let mut entry = Map::with_capacity(2);
                entry.insert("url".to_owned(), Value::String(tab.url.clone()));
                entry.insert("icon".to_owned(), Value::String(fav.to_owned()));
                icons.insert(tab.id.to_string(), Value::Object(entry));
            }
        });
        if icons.is_empty() {
            return Value::Null;
        }
        // Keep the same lexicographical key order as the former `BTreeMap` under `preserve_order`.
        icons.sort_keys();
        let mut root = Map::with_capacity(2);
        root.insert("v".to_owned(), Value::from(SCHEMA_VERSION));
        root.insert("icons".to_owned(), Value::Object(icons));
        Value::Object(root)
    }

    pub fn browser_tabs_icons_stamp(app: &dyn BrowserSurfaceHost) -> Option<u64> {
        let mut h = DefaultHasher::new();
        let mut count = 0usize;
        visit_persistable_browser_tabs(app, &|_| true, MAX_PERSISTED_TABS, |_, _, _, tab| {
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

    pub fn browser_tabs_stamp(app: &dyn BrowserSurfaceHost) -> u64 {
        super::super::poll_fast::effective_browser_cell(app).1
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    browser_tabs_icons_json, browser_tabs_icons_stamp, browser_tabs_json_where,
    browser_tabs_stamp, browser_tabs_stamp_where, restore_browser_tabs, restore_browser_tabs_rest,
};
