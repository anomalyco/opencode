use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub use crate::tool_info::titlecase;

/// `Locale.duration`: `850ms`, `12.4s`, `3m 5s`, `2h 10m`, `1d 4h`.
pub fn duration(input: f64) -> String {
    if input < 1000.0 {
        return format!("{}ms", opencode_api_types::js::number_to_string(input));
    }
    if input < 60_000.0 {
        return format!("{}s", to_fixed_1(input / 1000.0));
    }
    let input = input.floor() as u64;
    if input < 3_600_000 {
        return format!("{}m {}s", input / 60_000, input % 60_000 / 1000);
    }
    if input < 86_400_000 {
        return format!("{}h {}m", input / 3_600_000, input % 3_600_000 / 60_000);
    }
    format!("{}d {}h", input / 86_400_000, input % 86_400_000 / 3_600_000)
}

/// `stringWidth`: the cells `text` takes, grapheme by grapheme, so it agrees with [`truncate_width`]'s cuts. (A whole
/// string can measure less: `unicode-width` draws lam-alef, `لا`, as one cell; Bun and the terminal take two.)
pub fn string_width(text: &str) -> usize {
    text.graphemes(true).map(UnicodeWidthStr::width).sum()
}

/// `Locale.truncateWidth`: `text` in `width` cells, cut between graphemes and ending in `…` when cut.
pub fn truncate_width(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if string_width(text) <= width {
        return text.to_owned();
    }
    if width == 1 {
        return "…".to_owned();
    }
    format!("{}…", take_width(text, width - 1))
}

/// `Locale.takeWidth`: the graphemes of `text` that fit in `width` cells.
pub fn take_width(text: &str, width: usize) -> &str {
    if width == 0 {
        return "";
    }
    let mut used = 0;
    let end = text.grapheme_indices(true).find_map(|(index, grapheme)| {
        used += grapheme.width();
        (used > width).then_some(index)
    });
    &text[..end.unwrap_or(text.len())]
}

/// `SessionTurn.cacheHitPercent`: `cache.read / (input + cache.read + cache.write) * 100`, or `None`
/// when the step has no finite positive prompt tokens (non-finite inputs and `f64` sum overflow return
/// `None` instead of `NaN`/overflowed `0`, so `NaN` never renders or breaks `PartialEq` memoization).
/// Keeps one decimal (floored) between 99% and 100% so near-full warm cache hits stay distinct from 100%.
pub fn cache_hit_percent(input: f64, cache_read: f64, cache_write: f64) -> Option<f64> {
    if !input.is_finite() || !cache_read.is_finite() || !cache_write.is_finite() {
        return None;
    }
    let read = cache_read.max(0.0);
    let write = cache_write.max(0.0);
    let input = input.max(0.0);
    let prompt = input + read + write;
    if !prompt.is_finite() || prompt <= 0.0 {
        return None;
    }
    let raw = (read / prompt) * 100.0;
    if !raw.is_finite() {
        return None;
    }
    if (99.0..100.0).contains(&raw) { Some((raw * 10.0).floor() / 10.0) } else { Some(raw.round()) }
}

/// Formats a percentage as JavaScript template interpolation does (e.g. `99%`, `99.5%`, `100%`).
pub fn format_percent(value: f64) -> String {
    format!("{}%", opencode_api_types::js::number_to_string(value))
}

/// `value.toFixed(1)`: like `{:.1}`, except that an exact tie rounds up, not to even.
fn to_fixed_1(value: f64) -> String {
    let exact = format!("{value:.60}");
    let tail = &exact[exact.find('.').map_or(exact.len(), |dot| dot + 2)..];
    if tail.starts_with('5') && tail[1..].bytes().all(|digit| digit == b'0') {
        return format!("{:.1}", value + 0.05);
    }
    format!("{value:.1}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_width_keeps_whole_graphemes_and_nothing_at_zero() {
        assert_eq!(take_width("\u{301}a", 0), "");
        assert_eq!(take_width("ab界c", 3), "ab");
        assert_eq!(take_width("ab界c", 4), "ab界");
    }

    #[test]
    fn duration_matches_locale_duration() {
        assert_eq!(duration(850.0), "850ms");
        assert_eq!(duration(12_400.0), "12.4s");
        // `toFixed` rounds an exact tie up; 1.45 is just below its tie.
        assert_eq!(duration(1_250.0), "1.3s");
        assert_eq!(duration(2_250.0), "2.3s");
        assert_eq!(duration(1_450.0), "1.4s");
        assert_eq!(duration(1_350.0), "1.4s");
        assert_eq!(duration(185_000.0), "3m 5s");
        assert_eq!(duration(7_800_000.0), "2h 10m");
        assert_eq!(duration(100_800_000.0), "1d 4h");
    }

    #[test]
    fn cache_hit_percent_matches_session_turn() {
        let cases: &[(f64, f64, f64, Option<&str>)] = &[
            (0.0, 0.0, 0.0, None),
            (1000.0, 0.0, 0.0, Some("0%")),
            (100.0, 900.0, 0.0, Some("90%")),
            (100.0, 99_900.0, 0.0, Some("99.9%")),
            (0.0, 10_000.0, 0.0, Some("100%")),
            (500.0, 99_500.0, 0.0, Some("99.5%")),
            (1200.0, 3000.0, 0.0, Some("71%")),
            (20_000.0, 4500.0, 0.0, Some("18%")),
            (1000.0, 1.0, 0.0, Some("0%")),
            (15.0, 985.0, 0.0, Some("99%")),
            (16.0, 984.0, 0.0, Some("98%")),
            (91.0, 9909.0, 0.0, Some("99%")),
            (90.0, 9910.0, 0.0, Some("99.1%")),
            (1.0, 99_999.0, 0.0, Some("99.9%")),
            (-50.0, 100.0, 0.0, Some("100%")),
            (100.0, -10.0, 0.0, Some("0%")),
            (0.0, -10.0, 0.0, None),
            (0.0, 0.0, 5000.0, Some("0%")),
            (500.0, 500.0, 1000.0, Some("25%")),
            (101.0, 9899.0, 0.0, Some("99%")),
            (100.0, 9900.0, 0.0, Some("99%")),
            (96.0, 9904.0, 0.0, Some("99%")),
            (5.0, 9995.0, 0.0, Some("99.9%")),
            (-0.0, 100.0, 0.0, Some("100%")),
        ];
        for &(input, read, write, want) in cases {
            let got = cache_hit_percent(input, read, write).map(format_percent);
            assert_eq!(got.as_deref(), want, "({input}, {read}, {write})");
        }
        // Intentional safety guard: non-finite inputs and overflowing prompt sums yield `None`
        // (TS would return `NaN` or overflowed `0`).
        assert_eq!(cache_hit_percent(f64::NAN, 100.0, 0.0), None);
        assert_eq!(cache_hit_percent(100.0, f64::INFINITY, 0.0), None);
        assert_eq!(cache_hit_percent(f64::MAX, f64::MAX, 0.0), None);
        assert_eq!(cache_hit_percent(f64::MAX, 0.0, 0.0), Some(0.0));
    }
}
