//! Cached, pre-normalized Settings search index and `shown(s)` result slot.
//!
//! Mirrors `pages/shortcuts/cache.rs`: keeps a single-slot thread-local prepped index keyed on a
//! complete [`IndexStamp`] covering every input read by [`super::build_index`], plus a 1-slot
//! [`CachedShown`] so hovering or pressing Up/Down returns in `O(1)` without re-ranking.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_kit::servers::ServerKey;
use opencode_ui::keymap::overrides;

use super::{Entry, SHOWN, build_index, category, fuzzy, normalize, normalize_into};
use crate::host::{PluginPageMeta, PluginSearchItem, SettingsHost};
use crate::pages::servers::inventory::{self, Server};

/// Optional pre-fetched host snapshots supplied by `shell::view` so one frame does not
/// re-allocate `servers_inventory`, `plugin_pages`, or `plugin_search_entries` on cache checks.
#[derive(Default)]
pub(crate) struct Snapshot<'a> {
    pub(crate) servers: Option<&'a [Server]>,
    pub(crate) plugin_pages: Option<&'a [PluginPageMeta]>,
    pub(crate) plugin_search: Option<&'a [PluginSearchItem]>,
}

pub(super) type ResolvedPage<'a> = (&'a str, (String, Option<String>));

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
    catalog_ver: u64,
    leader_key: Option<String>,
    settings_bits: u8,
    pref_vis_hash: u64,
    local_server_disabled: bool,
    selected_server_key: ServerKey,
    active_server_key: ServerKey,
    servers_hash: u64,
    projects_hash: u64,
    plugin_pages_hash: u64,
    plugin_entries_hash: u64,
    unicode_ready: bool,
}

struct StampRef<'a> {
    locale: &'static str,
    overrides_ver: u64,
    catalog_ver: u64,
    leader_key: Option<&'a str>,
    settings_bits: u8,
    pref_vis_hash: u64,
    local_server_disabled: bool,
    selected_server_key: &'a ServerKey,
    active_server_key: &'a ServerKey,
    servers_hash: u64,
    projects_hash: u64,
    plugin_pages_hash: u64,
    plugin_entries_hash: u64,
    unicode_ready: bool,
}

impl IndexStamp {
    fn matches(&self, other: &StampRef<'_>) -> bool {
        self.locale == other.locale
            && self.overrides_ver == other.overrides_ver
            && self.catalog_ver == other.catalog_ver
            && self.leader_key.as_deref() == other.leader_key
            && self.settings_bits == other.settings_bits
            && self.pref_vis_hash == other.pref_vis_hash
            && self.local_server_disabled == other.local_server_disabled
            && self.selected_server_key == *other.selected_server_key
            && self.active_server_key == *other.active_server_key
            && self.servers_hash == other.servers_hash
            && self.projects_hash == other.projects_hash
            && self.plugin_pages_hash == other.plugin_pages_hash
            && self.plugin_entries_hash == other.plugin_entries_hash
            && self.unicode_ready == other.unicode_ready
    }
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
    static REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn clear_on_rest() {
    INDEX_CACHE
        .try_with(|c| {
            if let Ok(mut g) = c.try_borrow_mut() {
                *g = None;
            }
        })
        .ok();
    SHOWN_CACHE
        .try_with(|c| {
            if let Ok(mut g) = c.try_borrow_mut() {
                *g = None;
            }
        })
        .ok();
}

#[inline]
fn ensure_rest_hook() {
    REST_REGISTERED
        .try_with(|registered| {
            if !registered.replace(true) {
                rune::register_thread_rest_hook(clear_on_rest);
            }
        })
        .ok();
}

pub(super) struct IndexInputs<'a> {
    pub(super) servers: &'a [Server],
    pub(super) selected: &'a Server,
    pub(super) plugin_pages: &'a [PluginPageMeta],
    pub(super) plugin_search: &'a [PluginSearchItem],
    pub(super) resolved_pages: &'a [ResolvedPage<'a>],
    pub(super) active_server_key: &'a ServerKey,
}

fn pick_selected_ref<'a>(servers: &'a [Server], selected_key: &ServerKey, disabled: bool) -> Option<&'a Server> {
    servers
        .iter()
        .find(|x| x.key == *selected_key && !(disabled && x.key.is_sidecar()))
        .or_else(|| servers.iter().find(|x| !(disabled && x.key.is_sidecar())))
        .or_else(|| servers.first())
}

fn hash_servers(raw_servers: &[Server], selected_ref: Option<&Server>, active_server_key: &ServerKey) -> (u64, bool) {
    let mut sh = DefaultHasher::new();
    if let Some(selected) = selected_ref {
        raw_servers.len().hash(&mut sh);
        for srv in raw_servers {
            (&srv.key, srv.name.as_str(), srv.availability.can_index()).hash(&mut sh);
        }
        (&selected.key, selected.name.as_str(), selected.availability.can_index()).hash(&mut sh);
        (sh.finish(), selected.availability.can_index() && *active_server_key == selected.key)
    } else {
        // Matches `inventory::list` appending one `fallback_own()` when `servers_inventory` is empty.
        let fallback_key = ServerKey::sidecar();
        let fallback_name = opencode_i18n::t!("server.thisComputer");
        1usize.hash(&mut sh);
        (&fallback_key, fallback_name, true).hash(&mut sh);
        (&fallback_key, fallback_name, true).hash(&mut sh);
        (sh.finish(), active_server_key.is_sidecar())
    }
}

fn hash_plugin_search<'a>(s: &dyn SettingsHost, plugin_search: &'a [PluginSearchItem]) -> (u64, Vec<ResolvedPage<'a>>) {
    let mut resolved_pages: Vec<ResolvedPage<'a>> = Vec::new();
    let mut peh = DefaultHasher::new();
    plugin_search.len().hash(&mut peh);
    for e in plugin_search {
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
            let page_id = e.page.as_str();
            let idx = resolved_pages.iter().position(|(id, _)| *id == page_id).unwrap_or_else(|| {
                let resolved = s.resolve_plugin_page(page_id);
                resolved_pages.push((page_id, resolved));
                resolved_pages.len() - 1
            });
            let (_, (key, title)) = &resolved_pages[idx];
            (key.as_str(), title.as_deref()).hash(&mut peh);
        }
    }
    (peh.finish(), resolved_pages)
}

pub(super) fn cached_index_with(s: &dyn SettingsHost, snap: &Snapshot<'_>) -> CachedIndex {
    ensure_rest_hook();
    let locale = opencode_i18n::locale().id();
    let overrides_ver = overrides::version();
    let catalog_ver = s.commands_catalog_version();
    let cfg = s.settings();
    let leader_key = cfg.terminal_leader_key.as_deref();
    let settings_bits = u8::from(cfg.model_roles())
        | (u8::from(crate::pages::experimental::mcp_apps_visible(s)) << 4)
        | (u8::from(crate::pages::extensions::remote_gui_plugins_visible(s)) << 5)
        | (u8::from(crate::pages::devices::link_enabled(s)) << 6);

    let mut vh = DefaultHasher::new();
    for row in crate::preferences::all() {
        if row.search.is_some() {
            row.is_visible(s).hash(&mut vh);
        }
    }
    let pref_vis_hash = vh.finish();

    let selected_server_key = &s.settings_pages().server.key;
    let local_server_disabled = s.local_server_disabled();
    let active_server_key = s.active_server_key();

    let raw_servers_owned;
    let raw_servers = match snap.servers {
        Some(slice) => slice,
        None => {
            raw_servers_owned = s.servers_inventory();
            &raw_servers_owned
        }
    };
    let selected_ref = pick_selected_ref(raw_servers, selected_server_key, local_server_disabled);
    let (servers_hash, index_projects) = hash_servers(raw_servers, selected_ref, &active_server_key);

    let mut ph = DefaultHasher::new();
    index_projects.hash(&mut ph);
    if index_projects {
        let projects = s.projects();
        projects.len().hash(&mut ph);
        for p in projects {
            (p.directory.as_str(), p.name.as_str()).hash(&mut ph);
        }
    }
    let projects_hash = ph.finish();

    let plugin_pages_owned;
    let plugin_pages = match snap.plugin_pages {
        Some(slice) => slice,
        None => {
            plugin_pages_owned = s.plugin_pages();
            &plugin_pages_owned
        }
    };
    let mut pgh = DefaultHasher::new();
    plugin_pages.len().hash(&mut pgh);
    for p in plugin_pages {
        (p.id.as_str(), p.title.as_str(), p.in_about_group, p.in_server_group).hash(&mut pgh);
    }
    let plugin_pages_hash = pgh.finish();

    let plugin_search_owned;
    let plugin_search = match snap.plugin_search {
        Some(slice) => slice,
        None => {
            plugin_search_owned = s.plugin_search_entries();
            &plugin_search_owned
        }
    };
    let (plugin_entries_hash, resolved_pages) = hash_plugin_search(s, plugin_search);

    #[cfg(target_arch = "wasm32")]
    let unicode_ready = opencode_search::has_unicode_ops();
    #[cfg(not(target_arch = "wasm32"))]
    let unicode_ready = true;
    let stamp_ref = StampRef {
        locale,
        overrides_ver,
        catalog_ver,
        leader_key,
        settings_bits,
        pref_vis_hash,
        local_server_disabled,
        selected_server_key,
        active_server_key: &active_server_key,
        servers_hash,
        projects_hash,
        plugin_pages_hash,
        plugin_entries_hash,
        unicode_ready,
    };
    if catalog_ver != 0
        && let Some(hit) = INDEX_CACHE.with_borrow(|slot| slot.as_ref().filter(|c| c.stamp.matches(&stamp_ref)).cloned())
    {
        return hit;
    }

    let fallback;
    let (servers, selected) = match selected_ref {
        Some(selected) => (raw_servers, selected),
        None => {
            fallback = inventory::fallback_own();
            (std::slice::from_ref(&fallback), &fallback)
        }
    };
    let inputs = IndexInputs {
        servers,
        selected,
        plugin_pages,
        plugin_search,
        resolved_pages: &resolved_pages,
        active_server_key: &active_server_key,
    };
    let entries: Rc<[PreppedEntry]> = build_index(s, &inputs).into_iter().map(PreppedEntry::new).collect();
    let stamp = IndexStamp {
        locale,
        overrides_ver,
        catalog_ver,
        leader_key: leader_key.map(str::to_owned),
        settings_bits,
        pref_vis_hash,
        local_server_disabled,
        selected_server_key: selected_server_key.clone(),
        active_server_key,
        servers_hash,
        projects_hash,
        plugin_pages_hash,
        plugin_entries_hash,
        unicode_ready,
    };
    let built = CachedIndex { stamp, entries };
    INDEX_CACHE.with_borrow_mut(|slot| *slot = Some(built.clone()));
    built
}

pub(super) fn cached_index(s: &dyn SettingsHost) -> CachedIndex {
    cached_index_with(s, &Snapshot::default())
}

#[inline(never)]
fn score_prepped(query: &str, items: &[PreppedEntry], include: &dyn Fn(&Entry) -> bool) -> Vec<(usize, u8)> {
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

#[inline]
pub(super) fn rank_cached(
    s: &dyn SettingsHost,
    query: &str,
    max: usize,
    include: impl Fn(&Entry) -> bool,
) -> Vec<Entry> {
    rank_cached_dyn(s, query, max, &include)
}

#[inline(never)]
fn rank_cached_dyn(
    s: &dyn SettingsHost,
    query: &str,
    max: usize,
    include: &dyn Fn(&Entry) -> bool,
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
    shown_cached_with(s, &Snapshot::default())
}

pub(super) fn shown_cached_with(s: &dyn SettingsHost, snap: &Snapshot<'_>) -> (Rc<[Entry]>, bool) {
    let query = s.settings_pages().find.query.text.as_str();
    let cached = cached_index_with(s, snap);
    if let Some(hit) = SHOWN_CACHE.with_borrow(|slot| {
        slot.as_ref()
            .filter(|c| cached.stamp.catalog_ver != 0 && c.stamp == cached.stamp && c.query == query)
            .map(|c| (Rc::clone(&c.list), c.more))
    }) {
        return hit;
    }
    let scored = score_prepped(query, &cached.entries, &|_: &Entry| true);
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