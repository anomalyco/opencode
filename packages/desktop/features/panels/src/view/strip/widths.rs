//! Panel tab-strip typography constants, bounded 64-entry natural-advance measurement cache,
//! and flex width distribution (`tabs.css:501`).

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use opencode_ui::one_line::one_line;
use opencode_ui::style::{UI, UI_SMALL};
use rune::TextStyle;

use crate::TERMINAL_PLUGIN;
use crate::state::ResolvedEntry;

/// Leave room for a recognizable name between the icon and the trailing control.
pub(super) const TAB_MIN_W: f32 = 124.0;

/// A tab's words: Desktop's trigger sets `font-variant-numeric: tabular-nums` (`tabs.css:554`),
/// whose `tnum` in Inter changes letters' advances too (`New tab` 50.797 against 50.891).
pub const TAB_UI: TextStyle = UI.features("\"tnum\"");
pub(super) const TAB_SMALL: TextStyle = UI_SMALL.features("\"tnum\"");

/// File tab filename (`packages/gui-plugins/src/file/label.tsx:14`, `packages/ui/src/styles/theme.css:9,13,19`,
/// `packages/ui/src/navigation/tabs/tabs.css:556,561`): `13px`, `font-medium` (`--font-weight-medium: 530`),
/// `leading-[calc(var(--font-size-base)*1.5)]` (`14px * 1.5 = 21px`), `tracking-normal` (`0`), inheriting `tnum`.
pub(super) const FILE_TAB_UI: TextStyle = TextStyle::new(13.0, 530.0).lh(21.0).features("\"tnum\"");

/// What a closable tab takes after its label: the wrapper's 8 pt gap, the 20 pt close button and
/// the 4 pt end padding (`tabs-trigger-wrapper`, `tabs.css`).
pub(super) const CLOSE_END: f32 = 8.0 + 20.0 + 4.0;

/// Hard cap on cached tab-label / badge advances so long-lived multi-session apps stay bounded.
const CACHE_CAP: usize = 64;
/// Maximum UTF-8 byte length eligible for caching (`64 * 128 B = 8 KiB` hard string ceiling).
const MAX_CACHED_BYTES: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum StyleTag {
    TabUi = 0,
    FileTabUi = 1,
    TabSmall = 2,
}

struct MeasureEntry {
    style_tag: StyleTag,
    scale_bits: u32,
    text_hash: u64,
    text: String,
    advance: f32,
}

struct MeasureCache {
    font_epoch: u64,
    entries: VecDeque<MeasureEntry>,
    /// Locale- and scale-keyed natural width for the `"New tab"` pill.
    new_tab: Option<(u32, &'static str, f32)>,
}

thread_local! {
    static MEASURE_CACHE: RefCell<MeasureCache> = const {
        RefCell::new(MeasureCache {
            font_epoch: 0,
            entries: VecDeque::new(),
            new_tab: None,
        })
    };
    static REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn clear_on_rest() {
    MEASURE_CACHE.with_borrow_mut(|cache| {
        cache.entries.clear();
        cache.entries.shrink_to_fit();
        cache.new_tab = None;
    });
}

#[inline]
fn ensure_rest_hook() {
    REST_REGISTERED.with(|registered| {
        if !registered.replace(true) {
            rune::register_thread_rest_hook(clear_on_rest);
        }
    });
}

#[inline]
fn hash_str(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// Returns the cached horizontal advance of `text` under `style`, invalidated whenever Rune's
/// `font_epoch` or `device_scale` changes. Strings over `MAX_CACHED_BYTES` bypass caching so the
/// cache stays strictly `<= 8 KiB` and clears on idle rest; exact `(style_tag, scale_bits, text)`
/// comparison makes hash collisions impossible.
fn cached_advance(text: &str, style_tag: StyleTag, style: TextStyle) -> f32 {
    if text.len() > MAX_CACHED_BYTES {
        return rune::text::measure(text, &[], style, None).0;
    }
    ensure_rest_hook();
    let epoch = rune::text::font_epoch();
    let scale_bits = opencode_ui::scroller::device_scale().to_bits();
    let text_hash = hash_str(text);
    MEASURE_CACHE.with_borrow_mut(|cache| {
        if cache.font_epoch != epoch {
            cache.font_epoch = epoch;
            cache.entries.clear();
            cache.new_tab = None;
        }
        if let Some(idx) = cache.entries.iter().rposition(|e| {
            e.text_hash == text_hash
                && e.style_tag == style_tag
                && e.scale_bits == scale_bits
                && e.text.len() == text.len()
                && e.text == text
        }) {
            let advance = cache.entries[idx].advance;
            let len = cache.entries.len();
            if idx + 1 < len
                && let Some(item) = cache.entries.remove(idx)
            {
                cache.entries.push_back(item);
            }
            return advance;
        }
        let advance = rune::text::measure(text, &[], style, None).0;
        if cache.entries.len() >= CACHE_CAP {
            cache.entries.pop_front();
        }
        cache.entries.push_back(MeasureEntry {
            style_tag,
            scale_bits,
            text_hash,
            text: text.to_owned(),
            advance,
        });
        advance
    })
}

/// Cached natural width of the `"New tab"` pill, invalidated on font, scale, or locale changes.
pub(super) fn new_tab_natural() -> f32 {
    ensure_rest_hook();
    let epoch = rune::text::font_epoch();
    let scale_bits = opencode_ui::scroller::device_scale().to_bits();
    let locale_id = opencode_i18n::locale().id();
    MEASURE_CACHE.with_borrow_mut(|cache| {
        if cache.font_epoch != epoch {
            cache.font_epoch = epoch;
            cache.entries.clear();
            cache.new_tab = None;
        }
        if let Some((s, loc, w)) = cache.new_tab
            && s == scale_bits
            && loc == locale_id
        {
            return w;
        }
        let w = 10.0
            + rune::text::measure(opencode_i18n::t!("session.tab.new"), &[], TAB_UI, None).0
            + CLOSE_END;
        cache.new_tab = Some((scale_bits, locale_id, w));
        w
    })
}

/// The width tab `entry`'s content takes unshrunk (CSS `max-content`), as `tab_trigger` lays
/// it out: 10 in, the icon and 6, the title, the badge, then 8 to the close button and 4 from the
/// end, or 10 without one. A panel's own label (`lead`) is taken as the icon and the title it shows; a
/// terminal's or browser's title stops at 160 (`TerminalTabLabel`, `browser/renderer.tsx` `max-w-40`).
pub(super) fn tab_natural(entry: &ResolvedEntry, lead: bool) -> f32 {
    let (style_tag, style) = if !lead && entry.tab.file.is_some() {
        (StyleTag::FileTabUi, FILE_TAB_UI)
    } else {
        (StyleTag::TabUi, TAB_UI)
    };
    let title = cached_advance(&one_line(&entry.tab.title), style_tag, style).ceil();
    let body = match (lead, entry.tab.icon.as_ref()) {
        (true, _) if matches!(entry.plugin, TERMINAL_PLUGIN | "browser") => 22.0 + title.min(160.0),
        // `packages/gui-plugins/src/context/renderer.tsx:23`: `gap-2` (8 pt) between 16 pt ring and title.
        (true, _) if entry.plugin == "context" => 24.0 + title,
        (true, _) => 22.0 + title,
        (false, Some(_)) if entry.tab.file.is_some() => 16.0 + 8.0 + title,
        (false, Some(_)) => 16.0 + 6.0 + title,
        (false, None) => title,
    };
    let badge = entry.tab.badge.as_ref().map_or(0.0, |b| {
        6.0 + cached_advance(b, StyleTag::TabSmall, TAB_SMALL)
    });
    let start = if !lead && entry.tab.file.is_some() {
        8.0
    } else {
        10.0
    };
    let end = if entry.frozen || entry.tab.can_close() {
        CLOSE_END
    } else {
        10.0
    };
    start + body + badge + end
}

const SHORT_TAB_W: f32 = 72.0;
const DIVIDER_W: f32 = 17.0; // Hairline with an 8 pt gap on each side.

/// Below the normal drag minimum, keep the frozen order but share a single
/// viewport rather than leaving either group with an unusable sliver.
pub(super) fn separate_groups(room: f32) -> bool {
    room >= SHORT_TAB_W + DIVIDER_W + TAB_MIN_W
}

/// Share the room equally while both groups overflow. Reserve one readable
/// regular tab and return the full frozen content width for live flex layout.
pub(super) fn pane_widths(naturals: &[f32], frozen: usize, room: f32) -> (Vec<f32>, f32, bool) {
    let gap = |count: usize| 8.0 * count.saturating_sub(1) as f32;
    if frozen == 0 {
        let free = room - gap(naturals.len());
        let widths = strip_widths(naturals, free);
        let overflowing = widths.iter().sum::<f32>() > free + 0.5;
        return (widths, 0.0, overflowing);
    }
    let (fixed, rest) = naturals.split_at(frozen);
    let divider = if rest.is_empty() { 0.0 } else { DIVIDER_W };
    let budget = (room - divider).max(0.0);
    let cap = if rest.is_empty() {
        budget
    } else {
        (budget * 0.5).min(budget - TAB_MIN_W)
    };
    let mut widths = strip_widths(fixed, cap - gap(frozen));
    let natural = widths.iter().sum::<f32>() + gap(frozen);
    let frozen_w = natural.min(cap);
    let free = budget - frozen_w - gap(rest.len());
    widths.extend(strip_widths(rest, free));
    let overflowing = widths[frozen..].iter().sum::<f32>() > free + 0.5;
    (widths, natural, overflowing)
}

/// Share space evenly up to each tab's natural width. Once the remaining titles
/// hit the readability floor, let the group scroll instead of reducing them to initials.
fn strip_widths(naturals: &[f32], room: f32) -> Vec<f32> {
    let mut order: Vec<usize> = (0..naturals.len()).collect();
    order.sort_by(|&a, &b| naturals[a].total_cmp(&naturals[b]));
    let mut out = vec![TAB_MIN_W; naturals.len()];
    let (mut left, mut rest) = (room, naturals.len());
    for i in order {
        let w = naturals[i].max(SHORT_TAB_W).min((left / rest as f32).max(TAB_MIN_W));
        out[i] = w;
        left -= w;
        rest -= 1;
    }
    out
}
