//! Cached pre-ranked, pre-sorted non-speed model order for Settings › Models (and Roles).
//!
//! Keeps a single-slot thread-local index slice keyed on `(ptr, len, stamp, locale)` — where
//! `stamp` hashes every model's `(is_speed, provider, group, name)` in slice order — so pointer
//! reuse (ABA), in-place mutations, and locale collation changes never serve stale ordering, while
//! search keystrokes and 60–120 Hz drag-paint sweeps skip per-model `to_lowercase()` allocations
//! and `O(N log N)` `rune::text::compare_names` sorting. Cleared on thread rest.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_kit::model::Model;

use super::POPULAR;

struct SortedModels {
    ptr: usize,
    len: usize,
    stamp: u64,
    locale: &'static str,
    order: Rc<[usize]>,
}

thread_local! {
    static SORTED_MODELS: RefCell<Option<SortedModels>> = const { RefCell::new(None) };
    static REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn clear_on_rest() {
    SORTED_MODELS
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

fn content_stamp(models: &[Model]) -> u64 {
    let mut h = DefaultHasher::new();
    models.len().hash(&mut h);
    for m in models {
        (m.is_speed(), m.provider(), m.group.as_str(), &*m.name).hash(&mut h);
    }
    h.finish()
}

/// Returns indices of non-speed entries in `models` ordered by popular provider, lowercased
/// provider display name, then locale-aware model name (`rune::text::compare_names`).
pub(super) fn sorted_non_speed_order(models: &[Model]) -> Rc<[usize]> {
    ensure_rest_hook();
    let ptr = models.as_ptr().addr();
    let len = models.len();
    let locale = opencode_i18n::locale().id();
    let stamp = content_stamp(models);
    if let Some(hit) = SORTED_MODELS.with_borrow(|slot| {
        slot.as_ref()
            .filter(|c| c.ptr == ptr && c.len == len && c.stamp == stamp && c.locale == locale)
            .map(|c| Rc::clone(&c.order))
    }) {
        return hit;
    }
    let mut ranked: Vec<((usize, String), usize)> = models
        .iter()
        .enumerate()
        .filter(|(_, m)| !m.is_speed())
        .map(|(idx, m)| {
            let key = match POPULAR.iter().position(|p| *p == m.provider()) {
                Some(at) => (at, String::new()),
                None => (POPULAR.len(), m.group.to_lowercase()),
            };
            (key, idx)
        })
        .collect();
    ranked.sort_by(|(ra, ia), (rb, ib)| {
        ra.cmp(rb)
            .then_with(|| rune::text::compare_names(&models[*ia].name, &models[*ib].name))
    });
    let order: Rc<[usize]> = ranked.into_iter().map(|(_, idx)| idx).collect();
    SORTED_MODELS.with_borrow_mut(|slot| {
        *slot = Some(SortedModels {
            ptr,
            len,
            stamp,
            locale,
            order: Rc::clone(&order),
        });
    });
    order
}
