//! Cached, pre-normalized Settings search index and `shown(s)` result slot.
//!
//! Mirrors `pages/shortcuts/cache.rs`: keeps a single-slot thread-local prepped index keyed on a
//! complete [`IndexStamp`] covering every input read by [`super::build_index`], plus a 1-slot
//! [`CachedShown`] so hovering or pressing Up/Down returns in `O(1)` without re-ranking.

use std::cell::RefCell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_kit::servers::ServerKey;
use opencode_ui::keymap::overrides;

use super::{Entry, SHOWN, build_index, category, fuzzy, normalize, normalize_into};
use crate::host::{PluginPageMeta, PluginSearchItem, SettingsHost};
use crate::new_navigation::NavMode;
use crate::pages::servers::inventory::{self, Server};

/// One [`Entry`] paired with its pre-normalized search strings so ranking never re-normalizes
/// static titles, keywords, descriptions, owners, or section labels per keystroke.
pub(super) struct PreppedEntry {
    pub(super) entry: Entry,
    pub(super) title_norm: String,
    pub(super) primary_norm: String,
    pub(super) description_norm: String,
    pub(super) context_norm: String,
}

impl PreppedEntry {
    fn new(entry: Entry) -> Self {
        let title_norm = normalize(&entry.title);
        let mut primary_norm = title_norm.clone();
        normalize_into(&mut primary_norm, &entry.keywords);
        let description_norm = normalize(&entry.description);
        let mut context_norm = String::new();
        normalize_into(&mut context_norm, &entry.owner);
        if !entry.entity {
            normalize_into(&mut context_norm, &entry.where_);
        }
        Self { entry, title_norm, primary_norm, description_norm, context_norm }
    }
}

/// Complete structural stamp covering every input read by [`build_index`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct IndexStamp {
    locale: &'static str,
    overrides_ver: u64,
    settings_bits: u8,
    pref_vis_hash: u64,
    env_secrets: Option<bool>,
    local_server_disabled: bool,
    selected_server_key: ServerKey,
    active_server_key: ServerKey,
    servers_hash: u64,
    projects_hash: u64,
    plugin_pages_hash: u64,
    plugin_entries_hash: u64,
}

#[derive(Clone)]
pub(super) struct CachedIndex {
    pub(super) stamp: IndexStamp,
    pub(super) entries: Rc<[PreppedEntry]>,
}

struct CachedShown {
    stamp: IndexStamp,
    query: String,
    list: Rc<[Entry]>,
    more: bool,
}

thread_local! {
    static INDEX_CACHE: RefCell<Option<CachedIndex>> = const { RefCell::new(None) };
    static SHOWN_CACHE: RefCell<Option<CachedShown>> = const { RefCell::new(None) };
}

pub(super) struct IndexInputs {
    pub(super) servers: Vec<Server>,
    pub(super) selected: Server,
    pub(super) plugin_pages: Vec<PluginPageMeta>,
    pub(super) plugin_search: Vec<PluginSearchItem>,
    pub(super) active_server_key: ServerKey,
}

fn pick_selected(servers: &[Server], selected_key: &ServerKey, disabled: bool) -> Server {
    servers
        .iter()
        .find(|x| x.key == *selected_key && !(disabled && x.key.is_sidecar()))
        .or_else(|| servers.iter().find(|x| !(disabled && x.key.is_sidecar())))
        .or_else(|| servers.first())
        .cloned()
        .unwrap_or_else(inventory::fallback_own)
}

fn compute_stamp(s: &dyn SettingsHost) -> (IndexStamp, IndexInputs) {
    let locale = opencode_i18n::locale().id();
    let overrides_ver = overrides::version();
    let cfg = s.settings();
    let new_nav = cfg.new_navigation_enabled();
    let proto = !new_nav && cfg.navigation_prototype();
    let settings_bits = u8::from(cfg.model_roles())
        | (u8::from(new_nav) << 1)
        | (u8::from(proto) << 2)
        | (u8::from(cfg.new_navigation.mode != NavMode::Tabs) << 3);

    let mut vh = DefaultHasher::new();
    for row in crate::preferences::all() {
        if row.search.is_some() {
            row.is_visible(s).hash(&mut vh);
        }
    }
    let pref_vis_hash = vh.finish();

    let selected_server_key = s.settings_pages().server.key.clone();
    let env_secrets = s.env_secrets_flag(&selected_server_key);
    let local_server_disabled = s.local_server_disabled();
    let active_server_key = s.active_server_key();

    let servers = inventory::list(s);
    let selected = pick_selected(&servers, &selected_server_key, local_server_disabled);
    let mut sh = DefaultHasher::new();
    servers.len().hash(&mut sh);
    for srv in &servers {
        (&srv.key, srv.name.as_str(), srv.availability.can_index()).hash(&mut sh);
    }
    (&selected.key, selected.name.as_str(), selected.availability.can_index()).hash(&mut sh);
    let servers_hash = sh.finish();

    let mut ph = DefaultHasher::new();
    let index_projects = selected.availability.can_index() && active_server_key == selected.key;
    index_projects.hash(&mut ph);
    if index_projects {
        let projects = s.projects();
        projects.len().hash(&mut ph);
        for p in projects {
            (p.directory.as_str(), p.name.as_str()).hash(&mut ph);
        }
    }
    let projects_hash = ph.finish();

    let plugin_pages = s.plugin_pages();
    let mut pgh = DefaultHasher::new();
    plugin_pages.len().hash(&mut pgh);
    for p in &plugin_pages {
        (p.id.as_str(), p.title.as_str(), p.in_about_group, p.in_server_group).hash(&mut pgh);
    }
    let plugin_pages_hash = pgh.finish();

    let plugin_search = s.plugin_search_entries();
    let mut peh = DefaultHasher::new();
    plugin_search.len().hash(&mut peh);
    for e in &plugin_search {
        (
            e.owner.as_str(),
            e.page.as_str(),
            e.id.as_str(),
            e.title.as_str(),
            e.description.as_str(),
            e.keywords.as_str(),
        )
            .hash(&mut peh);
        if !matches!(e.page.as_str(), "general" | "plugins" | "servers") {
            let (key, title) = s.resolve_plugin_page(&e.page);
            (key.as_str(), title.as_deref()).hash(&mut peh);
        }
    }
    let plugin_entries_hash = peh.finish();

    let stamp = IndexStamp {
        locale,
        overrides_ver,
        settings_bits,
        pref_vis_hash,
        env_secrets,
        local_server_disabled,
        selected_server_key,
        active_server_key: active_server_key.clone(),
        servers_hash,
        projects_hash,
        plugin_pages_hash,
        plugin_entries_hash,
    };
    let inputs = IndexInputs { servers, selected, plugin_pages, plugin_search, active_server_key };
    (stamp, inputs)
}

pub(super) fn cached_index(s: &dyn SettingsHost) -> CachedIndex {
    let (stamp, inputs) = compute_stamp(s);
    if let Some(hit) = INDEX_CACHE.with_borrow(|slot| slot.as_ref().filter(|c| c.stamp == stamp).cloned()) {
        return hit;
    }
    let entries: Rc<[PreppedEntry]> = build_index(s, &inputs).into_iter().map(PreppedEntry::new).collect();
    let built = CachedIndex { stamp, entries };
    INDEX_CACHE.with_borrow_mut(|slot| *slot = Some(built.clone()));
    built
}

fn score_prepped(query: &str, items: &[PreppedEntry], include: impl Fn(&Entry) -> bool) -> Vec<(usize, u8)> {
    let value = normalize(query);
    if value.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(usize, u8)> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            if !include(&item.entry) {
                return None;
            }
            let title = item.title_norm.as_str();
            let primary = item.primary_norm.as_str();
            let description = item.description_norm.as_str();
            let named = value.split(' ').any(|t| primary.contains(t) || description.contains(t));
            let mut is_fuzzy: Option<bool> = None;
            let check_fuzzy = |slot: &mut Option<bool>| *slot.get_or_insert_with(|| fuzzy(&value, title));
            if !named && !check_fuzzy(&mut is_fuzzy) {
                return None;
            }
            let all_in = |hay: &str| value.split(' ').all(|t| hay.contains(t));
            let score = if title == value {
                5
            } else if all_in(title) {
                4
            } else if all_in(primary) {
                3
            } else {
                let context = item.context_norm.as_str();
                if value.split(' ').all(|t| primary.contains(t) || description.contains(t) || context.contains(t)) {
                    2
                } else if check_fuzzy(&mut is_fuzzy) {
                    1
                } else {
                    0
                }
            };
            (score > 0).then_some((idx, score))
        })
        .collect();
    scored.sort_by(|&(ai, sa), &(bi, sb)| {
        let (a, b) = (&items[ai].entry, &items[bi].entry);
        b.top.cmp(&a.top).then(sb.cmp(&sa)).then_with(|| rune::text::compare_names(&a.title, &b.title))
    });
    scored
}

pub(super) fn rank_cached(
    s: &dyn SettingsHost,
    query: &str,
    max: usize,
    include: impl Fn(&Entry) -> bool,
) -> Vec<Entry> {
    if query.trim().is_empty() || max == 0 {
        return Vec::new();
    }
    let cached = cached_index(s);
    score_prepped(query, &cached.entries, include)
        .into_iter()
        .take(max)
        .map(|(idx, _)| cached.entries[idx].entry.clone())
        .collect()
}

pub(super) fn shown_cached(s: &dyn SettingsHost) -> (Rc<[Entry]>, bool) {
    let query = s.settings_pages().find.query.text.as_str();
    let cached = cached_index(s);
    if let Some(hit) = SHOWN_CACHE.with_borrow(|slot| {
        slot.as_ref()
            .filter(|c| c.stamp == cached.stamp && c.query == query)
            .map(|c| (Rc::clone(&c.list), c.more))
    }) {
        return hit;
    }
    let scored = score_prepped(query, &cached.entries, |_| true);
    let more = scored.len() > SHOWN;
    let top = &scored[..scored.len().min(SHOWN)];
    let mut order: Vec<&'static str> = Vec::new();
    for &(idx, _) in top {
        let cat = category(&cached.entries[idx].entry);
        if !order.contains(&cat) {
            order.push(cat);
        }
    }
    let mut grouped = Vec::with_capacity(top.len());
    for c in order {
        for &(idx, _) in top {
            let e = &cached.entries[idx].entry;
            if category(e) == c {
                grouped.push(e.clone());
            }
        }
    }
    let list: Rc<[Entry]> = Rc::from(grouped);
    SHOWN_CACHE.with_borrow_mut(|slot| {
        *slot = Some(CachedShown {
            stamp: cached.stamp,
            query: query.to_owned(),
            list: Rc::clone(&list),
            more,
        });
    });
    (list, more)
}

pub(super) fn find_by_id(s: &dyn SettingsHost, id: &str) -> Option<Entry> {
    let cached = cached_index(s);
    cached.entries.iter().find(|p| p.entry.id == id).map(|p| p.entry.clone())
}