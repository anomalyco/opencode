//! Plugin-contributed `@` mention providers (`ctx.AddMentionProvider`), capped at 32 items
//! aggregate across providers with a 500 ms inter-callback budget and a 500 ms context-keyed TTL
//! cache. Selected notes are captured directly at selection time rather than read from a mutable
//! last-query map.

use std::cell::RefCell;

use opencode_kernel::Slot;
use opencode_plugin_runtime::js::map;
use opencode_plugin_spec as spec;
use rune::Tx;
use rune::time::Instant;
use rune_psychoscript::Data;
use rustc_hash::FxHashMap;

use crate::App;
use crate::plugin_host::cx;
use crate::plugin_host::runtime::engine;

const MAX_ITEMS: usize = 32;
const CACHE_TTL_MS: u128 = 500;
const MAX_RETAINED_NOTES: usize = 256;

#[derive(Clone)]
pub struct CachedNote {
    pub plugin: String,
    pub title: String,
    pub note: String,
}

#[derive(Default, PartialEq, Eq)]
struct CacheKey {
    query: String,
    session_id: Option<String>,
    directory: String,
    epoch: u64,
}

#[derive(Default)]
pub struct PluginMentionCache {
    last_key: CacheKey,
    last_at: Option<Instant>,
    items: Vec<crate::mentions::Item>,
    notes: FxHashMap<String, CachedNote>,
}

/// Kernel slot caching plugin `@` mention query results (zero `struct App` fields).
pub static PLUGIN_MENTIONS: Slot<RefCell<PluginMentionCache>> = Slot::new();

pub fn clear_plugin(app: &App, plugin_id: &str) {
    let Some(cell) = app.kernel.slots.try_untracked(&PLUGIN_MENTIONS) else { return };
    let mut cache = cell.borrow_mut();
    let prefix = format!("plugin:{plugin_id}:");
    cache.notes.retain(|k, _| !k.starts_with(&prefix));
    if cache.items.iter().any(|i| i.key.starts_with(&prefix)) {
        cache.last_at = None;
        cache.items.clear();
    }
}

pub fn take_note(app: &App, key: &str) -> Option<CachedNote> {
    app.kernel
        .slots
        .try_untracked(&PLUGIN_MENTIONS)
        .and_then(|c| c.borrow_mut().notes.remove(key))
}

pub fn attach_note(app: &mut App, entry: CachedNote, tx: &mut Tx) {
    let att_id = super::composer_state::next_attachment_id();
    let note_spec = spec::ComposerNoteAttachmentSpec {
        text: entry.note,
        title: Some(entry.title),
        href: None,
        origin: Some(entry.plugin.clone()),
    };
    super::composer_state::apply_attach_note(app, &entry.plugin, att_id, note_spec, tx);
}

pub fn query_items(app: &App, query: &str) -> Vec<crate::mentions::Item> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let has_any = plugins
        .running()
        .any(|(_, p)| !p.half.contribs.borrow().mention_providers.is_empty());
    if !has_any {
        return Vec::new();
    }
    let epoch = crate::plugin_host::epoch();
    let sid = app.active_session_id().map(str::to_owned);
    let dir = app.composer_directory();
    if let Some(cell) = app.kernel.slots.try_untracked(&PLUGIN_MENTIONS) {
        let cache = cell.borrow();
        if cache.last_key.query == query
            && cache.last_key.session_id == sid
            && cache.last_key.directory == dir
            && cache.last_key.epoch == epoch
            && cache.last_at.is_some_and(|t| t.elapsed().as_millis() < CACHE_TTL_MS)
        {
            return cache.items.clone();
        }
    }
    let Some(eng) = engine::ready(app) else { return Vec::new() };
    let ctx_data = map([
        ("sessionId", sid.clone().map_or(Data::Nil, Data::String)),
        ("directory", if dir.is_empty() { Data::Nil } else { Data::String(dir.clone()) }),
    ]);
    let mut out = Vec::new();
    let mut new_notes: Vec<(String, CachedNote)> = Vec::new();
    let started = Instant::now();
    for (_, p) in plugins.running() {
        if started.elapsed().as_millis() >= CACHE_TTL_MS || out.len() >= MAX_ITEMS {
            break;
        }
        let Some(script) = p.adopted_script() else { continue };
        let providers: Vec<_> = p
            .half
            .contribs
            .borrow()
            .mention_providers
            .iter()
            .filter_map(|c| Some((c.spec.id.clone(), c.spec.prefix.clone(), c.f("query")?.clone())))
            .collect();
        for (prov_id, prefix, query_fn) in providers {
            if started.elapsed().as_millis() >= CACHE_TTL_MS || out.len() >= MAX_ITEMS {
                break;
            }
            let effective = match prefix.as_deref() {
                Some(pfx) if !pfx.is_empty() => match query.strip_prefix(pfx) {
                    Some(rest) => rest,
                    None => continue,
                },
                _ => query,
            };
            let args = [Data::String(effective.to_owned()), ctx_data.clone()];
            let Some(Data::List(raw_items)) = cx::enter(app, || (eng.eval_fn)(script, &query_fn, &args)) else {
                continue;
            };
            for raw in raw_items {
                if out.len() >= MAX_ITEMS {
                    break;
                }
                let Ok(item) = opencode_plugin_runtime::js::decode_data::<spec::MentionItem>(&raw) else {
                    continue;
                };
                if item.id.is_empty() || item.label.is_empty() {
                    continue;
                }
                let key = format!("plugin:{}:{}:{}", p.manifest.id, prov_id, item.id);
                let content = item.text.unwrap_or_else(|| format!("@{}", item.label));
                if let Some(note) = item.note.filter(|n| !n.trim().is_empty()) {
                    new_notes.push((
                        key.clone(),
                        CachedNote { plugin: p.manifest.id.clone(), title: item.label.clone(), note },
                    ));
                }
                out.push(crate::mentions::Item {
                    key,
                    kind: crate::mentions::Kind::Reference,
                    label: item.label,
                    description: item.description.unwrap_or_default(),
                    content,
                    recent: false,
                });
            }
        }
    }
    if let Some(cell) = app.kernel.slots.try_untracked(&PLUGIN_MENTIONS) {
        let mut cache = cell.borrow_mut();
        cache.last_key = CacheKey { query: query.to_owned(), session_id: sid, directory: dir, epoch };
        cache.last_at = Some(Instant::now());
        cache.items = out.clone();
        if cache.notes.len().saturating_add(new_notes.len()) > MAX_RETAINED_NOTES {
            cache.notes.clear();
        }
        cache.notes.extend(new_notes);
    }
    out
}

pub fn estimated_bytes(app: &App) -> usize {
    let Some(cell) = app.kernel.slots.try_untracked(&PLUGIN_MENTIONS) else { return 0 };
    let cache = cell.borrow();
    let mut total = cache.last_key.query.capacity()
        + cache.last_key.directory.capacity()
        + cache.last_key.session_id.as_ref().map_or(0, String::capacity)
        + cache.items.capacity().saturating_mul(std::mem::size_of::<crate::mentions::Item>())
        + cache.notes.capacity().saturating_mul(std::mem::size_of::<String>() + std::mem::size_of::<CachedNote>() + 1);
    for (k, v) in &cache.notes {
        total = total.saturating_add(k.capacity() + v.plugin.capacity() + v.title.capacity() + v.note.capacity());
    }
    total
}