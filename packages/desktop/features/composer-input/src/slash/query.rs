//! The shared `/` command projection and its fuzzy ranking, for the composer's own query and for
//! other editors' queries, which never read or change the composer's suggestions or draft.

#[cfg(target_arch = "wasm32")]
use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_kit::servers::ServerKey;

use super::{ALIASES, Item, Projection, Slash, SlashHost, SlotKeyRef, SlotState, slash_list};

#[cfg(target_arch = "wasm32")]
thread_local! { static UNICODE_REQUESTER: Cell<Option<fn()>> = const { Cell::new(None) }; }

/// Registers the host callback invoked when a non-empty `/` query needs deferred Unicode folding.
#[cfg(target_arch = "wasm32")]
pub fn register_unicode_requester(request: fn()) { UNICODE_REQUESTER.with(|c| c.set(Some(request))); }

fn ensure_projection(host: &dyn SlashHost) {
    let stamp = host.builtin_slash_stamp();
    let locale = opencode_i18n::locale().id();
    let overrides = opencode_ui::keymap::overrides::version();
    #[cfg(target_arch = "wasm32")]
    let unicode_ready = opencode_search::has_unicode_ops();
    if stamp != 0 && host.slash().projection.borrow().as_ref().is_some_and(|p| {
        #[cfg(target_arch = "wasm32")]
        if p.unicode_ready != unicode_ready { return false; }
        p.stamp == stamp && p.locale == locale && p.overrides == overrides
    }) {
        return;
    }
    let mut list = slash_list(host);
    let mut cache = host.slash().projection.borrow_mut();
    if stamp == 0 && cache.as_ref().is_some_and(|p| {
        #[cfg(target_arch = "wasm32")]
        if p.unicode_ready != unicode_ready { return false; }
        p.locale == locale && p.list.as_ref() == list.as_slice()
    }) {
        return;
    }
    // Each key on its own row (`3 * i` the name, then its alias and its title), so a fuzzy match never
    // runs from one into the other (`co` isn't in "mcp" then "Toggle MCPs"), and a command
    // ranks by its better key, as fuzzysort's `keys` do.
    let mut arena = opencode_search::SearchArena::default();
    #[cfg(target_arch = "wasm32")]
    let mut non_ascii = false;
    for row in &mut list {
        row.row_key = format!("command-{}", row.id);
        row.label = format!("/{}", row.name);
        row.keycaps = opencode_ui::keymap::sequence::caps(&row.keys);
        #[cfg(target_arch = "wasm32")]
        if !non_ascii { non_ascii = !row.name.is_ascii() || !row.title.is_ascii(); }
        arena.push(&row.name);
        arena.push(ALIASES.iter().find(|(_, name)| row.builtin.is_some() && *name == row.name).map_or("", |(alias, _)| alias));
        arena.push(&row.title);
    }
    *cache = Some(Projection {
        stamp, locale, overrides,
        #[cfg(target_arch = "wasm32")] unicode_ready,
        #[cfg(target_arch = "wasm32")] non_ascii,
        list: Rc::from(list), arena, last_query: None,
    });
}

fn matched_indices(query: &str, list: &[Item], arena: &opencode_search::SearchArena) -> Vec<usize> {
    let mut seen = vec![false; list.len()];
    arena
        .query(query, list.len() * 3)
        .into_iter()
        .map(|r| r / 3)
        .filter(|&i| !std::mem::replace(&mut seen[i], true))
        .collect()
}

pub(super) type ProjectionMatches = (Rc<[Item]>, Option<Rc<[usize]>>);

/// Returns the shared command projection and, when `query` is non-empty, its cached ranked match
/// indices (`None` means every entry in `list` matches in order).
pub(super) fn resolve_matches(host: &dyn SlashHost, query: &str) -> Option<ProjectionMatches> {
    ensure_projection(host);
    let mut cache = host.slash().projection.borrow_mut();
    let proj = cache.as_mut()?;
    if query.is_empty() {
        return Some((Rc::clone(&proj.list), None));
    }
    if proj.last_query.as_ref().is_none_or(|(q, _)| q != query) {
        let indices = Rc::<[usize]>::from(matched_indices(query, &proj.list, &proj.arena));
        proj.last_query = Some((query.to_owned(), indices));
    }
    #[cfg(target_arch = "wasm32")]
    let trimmed = query.trim();
    #[cfg(target_arch = "wasm32")]
    let need_unicode = !proj.unicode_ready && !trimmed.is_empty() && (proj.non_ascii || !trimmed.is_ascii());
    let indices = proj.last_query.as_ref().map(|(_, ids)| Rc::clone(ids));
    let out = (Rc::clone(&proj.list), indices);
    drop(cache);
    #[cfg(target_arch = "wasm32")]
    if need_unicode && let Some(request) = UNICODE_REQUESTER.with(Cell::get) { request(); }
    Some(out)
}

/// Cached full `/` command list shared via `Rc<[Item]>`, reusing `Slash::projection` while
/// `SlashHost::builtin_slash_stamp` and server commands stay unchanged.
pub fn slash_list_shared(host: &dyn SlashHost) -> Rc<[Item]> {
    ensure_projection(host);
    host.slash()
        .projection
        .borrow()
        .as_ref()
        .map_or_else(|| Rc::<[Item]>::from([]), |p| Rc::clone(&p.list))
}

/// The commands the query finds by name or title, best first, as Desktop's `commandList`
/// filters them (`editor/interaction.ts:336-340`: fuzzysort over `trigger` and `title`); all
/// of them, in order, for no query.
pub fn slash_items(host: &dyn SlashHost) -> Vec<Item> {
    let Some(query) = host.slash_suggest().state.commands().map(|l| l.query.as_str()) else {
        return Vec::new();
    };
    slash_matches(host, query)
}

/// Matching `/` command row IDs for the active query without cloning full `Item` metadata.
pub fn slash_item_ids(host: &dyn SlashHost) -> Vec<String> {
    let Some(query) = host.slash_suggest().state.commands().map(|l| l.query.as_str()) else {
        return Vec::new();
    };
    let Some((list, indices)) = resolve_matches(host, query) else { return Vec::new() };
    match indices {
        None => list.iter().map(|c| c.id.clone()).collect(),
        Some(ids) => ids.iter().map(|&i| list[i].id.clone()).collect(),
    }
}

/// The commands `query` (without the leading `/`) finds, ranked as [`slash_items`] ranks the
/// composer's; all of them, in order, for no query. Independent of the composer's suggestion
/// state: `Projection::last_query` is keyed by its query text, so sharing it only costs a recompute.
pub fn slash_matches(host: &dyn SlashHost, query: &str) -> Vec<Item> {
    let Some((list, indices)) = resolve_matches(host, query) else { return Vec::new() };
    match indices {
        None => list.to_vec(),
        Some(ids) => ids.iter().map(|&i| list[i].clone()).collect(),
    }
}

impl Slash {
    /// Stamp of the server catalog [`slash_matches`] lists for `(server, dir)`: its fetch phase and
    /// the commands it serves, including ones retained while stale or failed, or the fixture's.
    pub fn catalog_stamp(&self, live: bool, server: &ServerKey, dir: &str) -> u64 {
        let mut h = DefaultHasher::new();
        live.hash(&mut h);
        #[cfg(target_arch = "wasm32")]
        opencode_search::has_unicode_ops().hash(&mut h);
        let commands = if live {
            let state = self.slots.get(&(server, dir) as &dyn SlotKeyRef).map_or(&SlotState::Idle, |e| &e.state);
            std::mem::discriminant(state).hash(&mut h);
            state.commands()
        } else {
            self.fixture.as_slice()
        };
        commands.len().hash(&mut h);
        for c in commands {
            (&c.name, &c.description).hash(&mut h);
        }
        h.finish()
    }

    /// Whether `poll_commands` would start a fetch for `(server, dir)` without a retry: never
    /// loaded, invalidated, or superseded, but not already loading or failed.
    pub fn catalog_awaits_fetch(&self, server: &ServerKey, dir: &str) -> bool {
        self.slots
            .get(&(server, dir) as &dyn SlotKeyRef)
            .is_none_or(|e| matches!(e.state, SlotState::Idle | SlotState::Stale { .. }))
    }
}
