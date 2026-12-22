#![forbid(unsafe_code)]
//! `REST_GEN`-fenced off-thread SVG pre-sanitization buffer for embedded built-in plugins.
//!
//! `Origin::prewarm_icons` populates this side buffer from background precompile workers without
//! locking live `POOL` or bumping `NAMED`, so a cancelled precompile can never publish stale
//! icons. [`super::replace_plugin`] consumes matching entries on the UI thread (freeing them
//! immediately), and [`super::trim`] drains the buffer with zero retained allocation while
//! advancing [`REST_GEN`] under the mutex to reject late inserts from in-flight workers.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::svg::SanitizedIcon;

/// Hard cap on buffered pre-sanitized static SVGs awaiting [`super::replace_plugin`].
const MAX_ENTRIES: usize = 128;

type PrewarmKey = (usize, usize);
type PrewarmEntry = Result<SanitizedIcon, String>;

/// Buffered sanitization outcomes keyed by `(svg.as_ptr().addr(), svg.len())` of non-empty
/// `&'static str` embedded files.
static PREWARM: Mutex<Vec<(PrewarmKey, PrewarmEntry)>> = Mutex::new(Vec::new());

/// Monotonic trim counter incremented while holding [`PREWARM`] inside [`clear_on_trim`].
/// Callers snapshot this value via [`rest_generation`] before dispatching worker tasks; workers
/// drop results instead of inserting when a trim cycle began in the meantime.
static REST_GEN: AtomicU64 = AtomicU64::new(0);

/// Fast-path hint mirroring `!PREWARM.is_empty()`, updated strictly while holding [`PREWARM`].
static HAS_ENTRIES: AtomicBool = AtomicBool::new(false);

#[inline]
fn entry_key(svg: &str) -> PrewarmKey {
    (svg.as_ptr().addr(), svg.len())
}

fn lock_prewarm() -> MutexGuard<'static, Vec<(PrewarmKey, PrewarmEntry)>> {
    PREWARM.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Returns the current [`super::trim`] generation for fencing off-thread `Origin::prewarm_icons`
/// batches so icons parsed before a trim cycle are discarded instead
/// of inserted afterward.
#[inline]
pub fn rest_generation() -> u64 {
    REST_GEN.load(Ordering::Acquire)
}

/// Pre-sanitizes non-empty embedded `icons/<name>.svg` entries from `files` into [`PREWARM`],
/// stopping immediately if [`clear_on_trim`] advances [`REST_GEN`] past `rest_gen` or
/// [`MAX_ENTRIES`] is reached. All parsing and any dropped unused or displaced results happen
/// outside [`PREWARM`].
pub(crate) fn prewarm_static_files_at(
    files: &'static [(&'static str, &'static str)],
    rest_gen: u64,
) {
    if files.is_empty() || REST_GEN.load(Ordering::Acquire) != rest_gen {
        return;
    }
    for &(path, svg) in files {
        if svg.is_empty() || crate::sources::icon_name(path).is_none() {
            continue;
        }
        if REST_GEN.load(Ordering::Acquire) != rest_gen {
            return;
        }
        let key = entry_key(svg);
        if HAS_ENTRIES.load(Ordering::Acquire) {
            let map = lock_prewarm();
            if REST_GEN.load(Ordering::Acquire) != rest_gen {
                return;
            }
            if map.iter().any(|(k, _)| *k == key) {
                continue;
            }
            if map.len() >= MAX_ENTRIES {
                return;
            }
        }
        let result = crate::svg::sanitize(svg);
        if REST_GEN.load(Ordering::Acquire) != rest_gen {
            return;
        }
        let unused = {
            let mut map = lock_prewarm();
            if REST_GEN.load(Ordering::Acquire) != rest_gen {
                drop(map);
                drop(result);
                return;
            }
            if map.iter().any(|(k, _)| *k == key) || map.len() >= MAX_ENTRIES {
                Some(result)
            } else {
                map.push((key, result));
                HAS_ENTRIES.store(true, Ordering::Release);
                None
            }
        };
        drop(unused);
    }
}

/// Removes and returns a buffered sanitization result for `svg` when its non-empty `(addr, len)`
/// matches a live `'static` entry inserted by [`prewarm_static_files_at`].
///
/// Soundness for non-static callers (such as temporary heap `String`s from `Origin::Dir`): only
/// non-empty `&'static str` slices are ever inserted, so their byte ranges remain permanently
/// occupied (in `.rodata` or a leaked allocation) for the process lifetime and cannot alias a
/// reclaimed heap buffer. Empty strings are skipped so `NonNull::dangling()` never collides.
pub(crate) fn take(svg: &str) -> Option<PrewarmEntry> {
    if svg.is_empty() || !HAS_ENTRIES.load(Ordering::Acquire) {
        return None;
    }
    let key = entry_key(svg);
    let mut map = lock_prewarm();
    let hit = map.iter().position(|(k, _)| *k == key).map(|idx| map.swap_remove(idx).1);
    if map.is_empty() {
        HAS_ENTRIES.store(false, Ordering::Release);
    }
    hit
}

/// Drops any buffered entries matching `entries` after [`super::replace_plugin`] hits its
/// unchanged per-plugin fingerprint fast path, freeing them outside [`PREWARM`].
pub(crate) fn discard(entries: &[(&str, &str)]) {
    if entries.is_empty() || !HAS_ENTRIES.load(Ordering::Acquire) {
        return;
    }
    let mut dropped = Vec::new();
    {
        let mut map = lock_prewarm();
        if map.is_empty() {
            return;
        }
        for &(_, svg) in entries {
            if !svg.is_empty() {
                let key = entry_key(svg);
                if let Some(idx) = map.iter().position(|(k, _)| *k == key) {
                    dropped.push(map.swap_remove(idx).1);
                }
            }
        }
        if map.is_empty() {
            HAS_ENTRIES.store(false, Ordering::Release);
        }
    }
    drop(dropped);
}

/// Clears all buffered entries (resetting map allocation to `0` bytes) and increments [`REST_GEN`]
/// under [`PREWARM`] even when already empty so in-flight workers cannot insert stale entries
/// afterward. Drained entries drop outside [`PREWARM`].
pub(crate) fn clear_on_trim() {
    let drained = {
        let mut map = lock_prewarm();
        REST_GEN.fetch_add(1, Ordering::AcqRel);
        HAS_ENTRIES.store(false, Ordering::Release);
        std::mem::take(&mut *map)
    };
    drop(drained);
}

/// Approximate heap bytes retained by [`PREWARM`] (non-blocking; skips while locked).
pub(crate) fn estimated_bytes() -> usize {
    if !HAS_ENTRIES.load(Ordering::Relaxed) {
        return 0;
    }
    let Ok(map) = PREWARM.try_lock() else {
        return 0;
    };
    let mut total = map
        .capacity()
        .saturating_mul(std::mem::size_of::<(PrewarmKey, PrewarmEntry)>());
    for (_, entry) in map.iter() {
        let cap = match entry {
            Ok(clean) => clean.body.capacity(),
            Err(why) => why.capacity(),
        };
        total = total.saturating_add(cap);
    }
    total
}
