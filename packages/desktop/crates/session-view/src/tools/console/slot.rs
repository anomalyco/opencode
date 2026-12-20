//! Cached shell-command slot metrics reused while `timeline-estimate-width` holds layout during a
//! horizontal divider drag or panel width spring (mirrors `tools/diff/band.rs`).

use std::cell::{Cell, RefCell};

use opencode_ui::virtual_key::with_prefixed_key;
use rustc_hash::FxHashMap;

const LAST_SLOT_CAP: usize = 512;

/// Resolved placement of a folded shell command inside `command-area-{id}` (always physical LTR
/// because `console_shell` pins `.dir(rune::Direction::Ltr)`).
#[derive(Clone, Copy)]
pub(super) enum SlotLayout {
    /// Fixed widths from a live measurement (or preserved during a virtualized collapse in flight).
    Exact { offset: f32, w: f32, width: f32 },
    /// Flex widths holding the measured decoration trim (`width - w`) and physical left offset
    /// (`x - left`) while the row width animates during a held flight.
    Flex { offset: f32, trim: f32 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SlotEnv {
    rtl: bool,
    font_epoch: u64,
    readability: u16,
    scale_bits: u32,
}

#[derive(Clone, Copy)]
struct SlotMetrics {
    offset: f32,
    w: f32,
    width: f32,
}

impl SlotMetrics {
    #[inline]
    fn from_rects((x, w): (f32, f32), (left, width): (f32, f32)) -> Option<Self> {
        let m = Self {
            offset: x - left,
            w,
            width,
        };
        (m.offset.is_finite()
            && m.w.is_finite()
            && m.width.is_finite()
            && m.w >= 0.0
            && m.width >= 0.0)
            .then_some(m)
    }

    #[inline]
    fn into_layout(self, exact: bool) -> SlotLayout {
        if exact {
            SlotLayout::Exact {
                offset: self.offset,
                w: self.w,
                width: self.width,
            }
        } else {
            SlotLayout::Flex {
                offset: self.offset,
                trim: (self.width - self.w).max(0.0),
            }
        }
    }
}

#[derive(Clone, Copy)]
struct SlotEntry {
    env: SlotEnv,
    metrics: SlotMetrics,
}

thread_local! {
    /// Last live `command-slot` vs `command-area-{id}` metrics per tool `id`.
    static LAST_SLOT: RefCell<FxHashMap<Box<str>, SlotEntry>> = RefCell::new(FxHashMap::default());
    static LAST_SLOT_REST_HOOK: Cell<bool> = const { Cell::new(false) };
    /// Scratch slots filled by [`seed_slot`] / [`seed_area`] when seeding once on a mid-flight miss.
    static SEEDED_SLOT: Cell<Option<(f32, f32)>> = const { Cell::new(None) };
    static SEEDED_AREA: Cell<Option<(f32, f32)>> = const { Cell::new(None) };
}

/// Clears cached command-slot metrics and releases table capacity on rest.
pub(super) fn clear_on_rest() {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { clear_on_rest_impl() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::clear_on_rest() }
}

fn clear_on_rest_impl() {
    let _ = LAST_SLOT
        .try_with(|c| {
            if let Ok(mut m) = c.try_borrow_mut() {
                m.clear();
                m.shrink_to_fit();
            }
        })
        .is_ok();
    let _ = SEEDED_SLOT.try_with(|c| c.set(None)).is_ok();
    let _ = SEEDED_AREA.try_with(|c| c.set(None)).is_ok();
}

/// Approximate UI-thread heap bytes retained in `LAST_SLOT`.
pub(super) fn cache_bytes() -> usize {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { cache_bytes_impl() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::cache_bytes() }
}

fn cache_bytes_impl() -> usize {
    LAST_SLOT
        .try_with(|c| {
            c.try_borrow().map_or(0, |m| {
                m.capacity()
                    .saturating_mul(std::mem::size_of::<(Box<str>, SlotEntry)>())
                    .saturating_add(m.keys().map(|k| k.len()).sum::<usize>())
            })
        })
        .unwrap_or(0)
}

#[inline]
fn current_env() -> SlotEnv {
    SlotEnv {
        rtl: opencode_i18n::direction() == opencode_i18n::Direction::Rtl,
        font_epoch: rune::text::font_epoch(),
        readability: opencode_ui::readability::stamp(),
        scale_bits: crate::scroller::device_scale().to_bits(),
    }
}

fn keep_unit(_: [f32; 4]) {}

fn seed_slot(r: [f32; 4]) {
    let _ = SEEDED_SLOT.try_with(|c| c.set(Some((r[0], r[2])))).is_ok();
}

fn seed_area(r: [f32; 4]) {
    let _ = SEEDED_AREA.try_with(|c| c.set(Some((r[0], r[2])))).is_ok();
}

fn keep_both(id: &str, area_key: &str) {
    let _ = with_prefixed_key("tool-", id, |tool| {
        rune::memo::layout_in_with(tool, "command-slot", keep_unit).is_some()
    });
    let _ = crate::timeline::keep_layout_rect(area_key);
}

/// Seeds once from already-recorded layout rects via non-capturing `()` `Same::Static` projections
/// so later mid-flight position/width steps stay frozen and both keys remain warm for settle.
fn peek_and_keep(id: &str, area_key: &str) -> Option<SlotMetrics> {
    let _ = SEEDED_SLOT.try_with(|c| c.set(None)).is_ok();
    let _ = SEEDED_AREA.try_with(|c| c.set(None)).is_ok();
    let slot_ok = with_prefixed_key("tool-", id, |tool| {
        rune::memo::layout_in_with(tool, "command-slot", seed_slot).is_some()
    });
    let area_ok = rune::memo::layout_with(area_key, seed_area).is_some();
    let slot = SEEDED_SLOT.try_with(Cell::take).ok().flatten();
    let area = SEEDED_AREA.try_with(Cell::take).ok().flatten();
    if !slot_ok || !area_ok {
        return None;
    }
    SlotMetrics::from_rects(slot?, area?)
}

fn read_entry(id: &str, env: SlotEnv) -> Option<SlotMetrics> {
    LAST_SLOT
        .try_with(|c| c.try_borrow().ok().and_then(|m| m.get(id).copied()))
        .ok()
        .flatten()
        .filter(|e| e.env == env)
        .map(|e| e.metrics)
}

fn write_entry(id: &str, entry: SlotEntry) {
    let _ = LAST_SLOT_REST_HOOK
        .try_with(|done| {
            if !done.replace(true) {
                rune::register_thread_rest_hook(clear_on_rest_impl);
            }
        })
        .is_ok();
    let _ = LAST_SLOT
        .try_with(|c| {
            let Ok(mut m) = c.try_borrow_mut() else {
                return;
            };
            if let Some(slot) = m.get_mut(id) {
                *slot = entry;
                return;
            }
            if m.len() >= LAST_SLOT_CAP {
                m.clear();
            }
            m.insert(Box::from(id), entry);
        })
        .is_ok();
}

/// Measures `command-slot` inside `tool-{id}` against `area_key` (reading both rectangles before
/// testing either for a miss). While `timeline-estimate-width` is active, keeps both rects warm
/// without tracking subpixel geometry changes and reuses the last measured placement.
pub(super) fn measure(id: &str, area_key: &str, exact_when_held: bool) -> Option<SlotLayout> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { measure_impl(id, area_key, exact_when_held) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::measure(id, area_key, exact_when_held) }
}

fn measure_impl(id: &str, area_key: &str, exact_when_held: bool) -> Option<SlotLayout> {
    let env = current_env();
    if crate::timeline::held_width().is_some() {
        if let Some(cached) = read_entry(id, env) {
            keep_both(id, area_key);
            return Some(cached.into_layout(exact_when_held));
        }
        let seeded = peek_and_keep(id, area_key)?;
        write_entry(
            id,
            SlotEntry {
                env,
                metrics: seeded,
            },
        );
        return Some(seeded.into_layout(exact_when_held));
    }
    let slot = with_prefixed_key("tool-", id, |tool| {
        rune::memo::layout_in_with(tool, "command-slot", |r| (r[0], r[2]))
    });
    let area = rune::memo::layout_with(area_key, |r| (r[0], r[2]));
    let metrics = SlotMetrics::from_rects(slot?, area?)?;
    write_entry(id, SlotEntry { env, metrics });
    Some(metrics.into_layout(true))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split_bridge {
    use std::cell::Cell;

    use super::{SlotLayout, cache_bytes_impl, clear_on_rest_impl, measure_impl};
    use crate::diagram::DetailsSplitBridge;
    use crate::tools::log;

    #[derive(Clone, Copy)]
    struct SlotHooks {
        clear_on_rest: fn(),
        cache_bytes: fn() -> usize,
        measure: fn(&str, &str, bool) -> Option<SlotLayout>,
    }

    thread_local! {
        static HOOKS: Cell<Option<SlotHooks>> = const { Cell::new(None) };
    }

    impl DetailsSplitBridge {
        #[doc(hidden)]
        pub fn console_logs_install_slot() {
            HOOKS.set(Some(SlotHooks {
                clear_on_rest: clear_on_rest_impl,
                cache_bytes: cache_bytes_impl,
                measure: measure_impl,
            }));
        }
    }

    #[inline]
    pub(super) fn clear_on_rest() {
        if let Some(h) = HOOKS.get() {
            (h.clear_on_rest)();
        }
    }

    #[inline]
    pub(super) fn cache_bytes() -> usize {
        HOOKS.get().map_or(0, |h| (h.cache_bytes)())
    }

    pub(super) fn measure(id: &str, area_key: &str, exact_when_held: bool) -> Option<SlotLayout> {
        if let Some(h) = HOOKS.get() {
            return (h.measure)(id, area_key, exact_when_held);
        }
        log::split_bridge::defer_load_for_key(log::split_bridge::hash_key(b'm', "", id));
        None
    }
}
