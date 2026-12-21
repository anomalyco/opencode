//! Memoized model-picker item list (`Rc<[Item]>`) so repeated per-frame `picker_items()` calls
//! (hover poll, active resolution, dialog list, flyout validation, key handling) reuse the
//! grouped/ranked slice in O(1) with zero allocations.

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::rc::Rc;
use std::sync::Arc;

use rune::Tracked;
use rustc_hash::FxHasher;

use super::{Item, PickerCatalog, Pickers, PickersState};

thread_local! {
    static EMPTY_ITEMS: Rc<[Item]> = Rc::from([]);
}

/// Shared, zero-clone picker item list returned by [`super::PickerHost::picker_items`] and
/// [`super::PickerHost::picker_items_for`].
#[derive(Clone)]
pub struct PickerItems(Rc<[Item]>);

impl Default for PickerItems {
    #[inline]
    fn default() -> Self {
        Self::empty()
    }
}

impl PickerItems {
    /// Returns a shared empty item list with zero heap allocations.
    #[inline]
    pub fn empty() -> Self {
        EMPTY_ITEMS.with(|empty| Self(Rc::clone(empty)))
    }

    /// Freezes a freshly constructed `Vec<Item>` into a shared slice.
    #[inline]
    pub fn from_vec(items: Vec<Item>) -> Self {
        if items.is_empty() {
            Self::empty()
        } else {
            Self(Rc::from(items))
        }
    }

    /// Underlying shared slice reference.
    #[inline]
    pub fn as_rc(&self) -> &Rc<[Item]> {
        &self.0
    }
}

impl Deref for PickerItems {
    type Target = [Item];

    #[inline]
    fn deref(&self) -> &[Item] {
        &self.0
    }
}

impl AsRef<[Item]> for PickerItems {
    #[inline]
    fn as_ref(&self) -> &[Item] {
        &self.0
    }
}

/// Owning iterator over [`PickerItems`] (used by cold callers that consume `Item` by value, such
/// as narrow mobile drawers, while hot desktop callers borrow `&[Item]` via [`Deref`]).
pub struct PickerItemsIntoIter {
    items: Rc<[Item]>,
    index: usize,
}

impl Iterator for PickerItemsIntoIter {
    type Item = Item;

    #[inline]
    fn next(&mut self) -> Option<Item> {
        let item = self.items.get(self.index)?.clone();
        self.index += 1;
        Some(item)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.items.len().saturating_sub(self.index);
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for PickerItemsIntoIter {}

impl IntoIterator for PickerItems {
    type Item = Item;
    type IntoIter = PickerItemsIntoIter;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        PickerItemsIntoIter { items: self.0, index: 0 }
    }
}

impl<'a> IntoIterator for &'a PickerItems {
    type Item = &'a Item;
    type IntoIter = std::slice::Iter<'a, Item>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// Complete invalidation stamp for `model_items`, covering every catalog slice,
/// preference list (`favorites`, `recent`, `user` visibility), and active UI locale.
#[derive(Clone, Copy, PartialEq, Eq)]
struct ModelItemsStamp {
    catalog_id: u64,
    catalog_ver: u64,
    models_ptr: usize,
    providers_ptr: usize,
    prefs_hash: u64,
    prefs_lens: (usize, usize, usize),
    locale_id: &'static str,
}

impl ModelItemsStamp {
    fn capture(pk: &Pickers, cat: &PickerCatalog, state: &PickersState) -> Self {
        let prefs = &state.prefs;
        let mut h = FxHasher::default();
        prefs.favorites.hash(&mut h);
        prefs.recent.hash(&mut h);
        prefs.user.hash(&mut h);
        Self {
            catalog_id: Tracked::id(&pk.catalog),
            catalog_ver: Tracked::version(&pk.catalog),
            models_ptr: Arc::as_ptr(&cat.models.0).addr(),
            providers_ptr: Arc::as_ptr(&cat.providers.0).addr(),
            prefs_hash: h.finish(),
            prefs_lens: (prefs.favorites.len(), prefs.recent.len(), prefs.user.len()),
            locale_id: opencode_i18n::locale().id(),
        }
    }
}

struct CachedModelItems {
    stamp: ModelItemsStamp,
    query: String,
    provider_filter: Option<String>,
    current_provider: String,
    current_id: String,
    items: PickerItems,
}

/// Single-entry interior-mutable cache for ranked/grouped model picker items. Cleared on picker
/// close so zero bytes stay retained at rest.
#[derive(Default)]
pub(crate) struct ModelItemsCache(RefCell<Option<CachedModelItems>>);

impl ModelItemsCache {
    pub(crate) fn clear(&self) {
        *self.0.borrow_mut() = None;
    }

    fn get(
        &self,
        stamp: &ModelItemsStamp,
        query: &str,
        provider_filter: Option<&str>,
        current_provider: &str,
        current_id: &str,
    ) -> Option<PickerItems> {
        let borrow = self.0.borrow();
        let entry = borrow.as_ref()?;
        if entry.stamp == *stamp
            && entry.query == query
            && entry.provider_filter.as_deref() == provider_filter
            && entry.current_provider == current_provider
            && entry.current_id == current_id
        {
            Some(entry.items.clone())
        } else {
            None
        }
    }

    fn store(
        &self,
        stamp: ModelItemsStamp,
        query: &str,
        provider_filter: Option<&str>,
        current_provider: &str,
        current_id: &str,
        items: PickerItems,
    ) {
        let mut borrow = self.0.borrow_mut();
        match borrow.as_mut() {
            Some(entry) => {
                entry.stamp = stamp;
                query.clone_into(&mut entry.query);
                entry.provider_filter = provider_filter.map(str::to_owned);
                current_provider.clone_into(&mut entry.current_provider);
                current_id.clone_into(&mut entry.current_id);
                entry.items = items;
            }
            None => {
                *borrow = Some(CachedModelItems {
                    stamp,
                    query: query.to_owned(),
                    provider_filter: provider_filter.map(str::to_owned),
                    current_provider: current_provider.to_owned(),
                    current_id: current_id.to_owned(),
                    items,
                });
            }
        }
    }
}

impl Pickers {
    /// Returns the cached ranked/grouped model list when every catalog, preference, search query,
    /// active model, and locale input matches; otherwise builds via `build` and caches the result.
    pub(crate) fn cached_model_items(
        &self,
        current_provider: &str,
        current_id: &str,
        build: impl FnOnce() -> Vec<Item>,
    ) -> PickerItems {
        // Subscribe the enclosing `rune::region` to all three cells even on a cache hit.
        let cat = &*self.catalog;
        let state = &*self.state;
        let query = self.search.text.as_str();
        let stamp = ModelItemsStamp::capture(self, cat, state);
        let provider_filter = state.provider_filter.as_deref();
        if let Some(hit) = state.items_cache.get(&stamp, query, provider_filter, current_provider, current_id) {
            return hit;
        }
        let built = PickerItems::from_vec(build());
        state.items_cache.store(stamp, query, provider_filter, current_provider, current_id, built.clone());
        built
    }

    /// Drops the cached model-picker item slice without disturbing `Tracked` subscriptions.
    pub fn clear_items_cache(&self) {
        Tracked::untracked(&self.state).items_cache.clear();
    }

    /// Approximate heap bytes owned by window-scoped `PickersState` (excluding `self.catalog`,
    /// which is reported separately under `app.connect.catalogs`), without touching `Tracked`.
    pub fn state_estimated_bytes(&self) -> usize {
        fn model_bytes(m: &opencode_kit::model::ModelRef) -> usize {
            m.id.capacity()
                .saturating_add(m.provider.capacity())
                .saturating_add(m.variant.capacity())
        }
        let s = Tracked::untracked(&self.state);
        let mut total = s
            .provider_filter
            .as_ref()
            .map_or(0, String::capacity)
            .saturating_add(Tracked::untracked(&self.search).text.capacity())
            .saturating_add(s.selections.estimated_bytes())
            .saturating_add(s.prefs.estimated_bytes())
            .saturating_add(
                s.last_switched
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<opencode_kit::model::ModelRef>() + 1),
            )
            .saturating_add(
                s.choices
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<std::collections::HashMap<String, super::Choice>>() + 1),
            )
            .saturating_add(
                s.staged
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<String>() + 1),
            );
        if let super::menu::Target::Embedded { scope, selection } = s.menu.target() {
            total = total
                .saturating_add(scope.len())
                .saturating_add(size_of::<super::Selection>())
                .saturating_add(selection.agent.capacity())
                .saturating_add(model_bytes(&selection.model));
        }
        for (k, m) in &s.last_switched {
            total = total.saturating_add(k.capacity()).saturating_add(model_bytes(m));
        }
        for (scope, map) in &s.choices {
            total = total.saturating_add(scope.capacity()).saturating_add(
                map.capacity()
                    .saturating_mul(size_of::<String>() + size_of::<super::Choice>() + 1),
            );
            for (agent, choice) in map {
                total = total
                    .saturating_add(agent.capacity())
                    .saturating_add(model_bytes(&choice.model));
            }
        }
        for (k, v) in &s.staged {
            total = total.saturating_add(k.capacity()).saturating_add(v.capacity());
        }
        if let Some(saved) = s.presets_store.saved() {
            total = total.saturating_add(saved.len().saturating_mul(size_of::<super::presets::Preset>()));
            for p in saved {
                total = total
                    .saturating_add(p.provider_id.capacity())
                    .saturating_add(p.model_id.capacity())
                    .saturating_add(p.variant.as_ref().map_or(0, String::capacity))
                    .saturating_add(p.speed.as_ref().map_or(0, String::capacity));
            }
        }
        if let Some(manage) = &s.manage {
            total = total
                .saturating_add(manage.search.text.capacity())
                .saturating_add(manage.collapsed.capacity().saturating_mul(size_of::<String>() + 1))
                .saturating_add(manage.menu.as_ref().map_or(0, |m| m.provider.capacity()));
            for k in &manage.collapsed {
                total = total.saturating_add(k.capacity());
            }
        }
        total = total.saturating_add(
            s.collapsed_providers.capacity().saturating_mul(size_of::<String>() + 1),
        );
        for k in &s.collapsed_providers {
            total = total.saturating_add(k.capacity());
        }
        if let Ok(cache) = s.items_cache.0.try_borrow()
            && let Some(entry) = cache.as_ref()
        {
            total = total
                .saturating_add(entry.query.capacity())
                .saturating_add(entry.provider_filter.as_ref().map_or(0, String::capacity))
                .saturating_add(entry.current_provider.capacity())
                .saturating_add(entry.current_id.capacity())
                .saturating_add(entry.items.len().saturating_mul(size_of::<Item>()));
            for item in entry.items.iter() {
                total = total
                    .saturating_add(item.key.capacity())
                    .saturating_add(item.label.capacity())
                    .saturating_add(item.group.capacity())
                    .saturating_add(item.heading.capacity())
                    .saturating_add(item.note.capacity());
            }
        }
        total
    }
}