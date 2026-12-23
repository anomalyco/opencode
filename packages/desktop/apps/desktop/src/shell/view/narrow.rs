//! What gives way in a narrow window (p263). The composer's toolbar folds its pickers before
//! Send could clip, picking the fewest steps that fit the width its row had at the last layout
//! (a read that settles in the same frame), from the widths its pieces measure to. The session
//! header's fit is `header_fit`.

use opencode_ui::metrics_cache::StampCache;
use rune::{Family, OpticalSize, TextStyle};

const TEXT_W_CACHE_CAP: usize = 128;
const TEXT_W_MAX_BYTES: usize = 128;

fn canon_f32_bits(x: f32) -> u32 { if x == 0.0 { 0 } else if x.is_nan() { f32::NAN.to_bits() } else { x.to_bits() } }

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum OpticalSizeKey { Auto, FontDefault, Fixed(u32) }

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct StyleKey {
    size_bits: u32,
    weight_bits: u32,
    family: Family,
    line_height_bits: u32,
    tracking_bits: u32,
    variations: &'static str,
    features: &'static str,
    optical_size: OpticalSizeKey,
    italic: bool,
}

impl From<TextStyle> for StyleKey {
    fn from(style: TextStyle) -> Self {
        let TextStyle { size, weight, family, line_height, tracking, variations, features, optical_size, italic } = style;
        Self {
            size_bits: canon_f32_bits(size),
            weight_bits: canon_f32_bits(weight),
            family,
            line_height_bits: canon_f32_bits(line_height),
            tracking_bits: canon_f32_bits(tracking),
            variations,
            features,
            optical_size: match optical_size {
                OpticalSize::Auto => OpticalSizeKey::Auto,
                OpticalSize::FontDefault => OpticalSizeKey::FontDefault,
                OpticalSize::Fixed(pt) => OpticalSizeKey::Fixed(canon_f32_bits(pt)),
            },
            italic,
        }
    }
}

thread_local! { static TEXT_W: StampCache<(Box<str>, StyleKey), f32, TEXT_W_CACHE_CAP> = const { StampCache::new() }; }

/// Releases the narrow-chrome text-width cache and its backing map allocation.
pub(crate) fn clear_text_w_cache() { TEXT_W.try_with(StampCache::clear).ok(); }

/// Approximate heap bytes retained by the narrow-chrome text-width measurement cache.
#[cfg(feature = "perf-monitor")]
pub(crate) fn text_w_cache_bytes() -> usize {
    TEXT_W.try_with(|cache| cache.estimated_bytes(|(text, _)| text.len())).unwrap_or(0)
}

/// `text`'s width in `style`, as layout will set it on one line.
pub(super) fn text_w(text: &str, style: TextStyle) -> f32 {
    if text.len() > TEXT_W_MAX_BYTES { return rune::text::measure(text, &[], style, None).0; }
    TEXT_W
        .try_with(|cache| {
            cache.get_or_measure_with(
                (text, StyleKey::from(style)),
                |(cached, cs), (q, qs): &(&str, StyleKey)| cs == qs && &**cached == *q,
                |(q, qs)| (Box::from(q), qs),
                clear_text_w_cache,
                || { let w = rune::text::measure(text, &[], style, None).0; Some((w, !w.is_nan())) },
            )
        })
        .ok()
        .flatten()
        .unwrap_or_else(|| rune::text::measure(text, &[], style, None).0)
}

/// The fewest steps `0..=last` whose width fits `room` (`last` when none does). `need(k)` is the
/// row's width after `k` steps and only shrinks as `k` grows.
pub(super) fn steps(room: Option<f32>, last: usize, need: impl Fn(usize) -> f32) -> usize {
    let Some(room) = room else { return 0 };
    (0..=last).find(|&k| need(k) <= room + 0.5).unwrap_or(last)
}

/// How the composer's toolbar folds, a step at a time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Toolbar {
    /// The pickers' chevrons show.
    pub chevrons: bool,
    /// Effort has its own button; folded, it is chosen in the model picker (← →, ⇧⌘D).
    pub effort: bool,
    /// The agent's button: its name, an icon, or gone (⌘. still cycles it).
    pub agent: Agent,
    /// The model's name shows whole; otherwise it fades at its edge from `MODEL_FLOOR` down.
    pub model_whole: bool,
    /// The dictation mic shows (⇧⌘M still dictates).
    pub mic: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Agent {
    Name,
    Icon,
    Gone,
}

impl Toolbar {
    pub(crate) const FOLDS: usize = 6;

    /// The toolbar after `k` folds: chevrons, effort, the agent to an icon, the model's name
    /// fading, the mic, then the agent's icon.
    pub(crate) fn after(k: usize) -> Self {
        Toolbar {
            chevrons: k < 1,
            effort: k < 2,
            agent: match k { 0..=2 => Agent::Name, 3..=5 => Agent::Icon, _ => Agent::Gone },
            model_whole: k < 4,
            mic: k < 5,
        }
    }
}

/// How narrow the model's button gets before the toolbar folds further.
pub(super) const MODEL_FLOOR: f32 = 72.0;

