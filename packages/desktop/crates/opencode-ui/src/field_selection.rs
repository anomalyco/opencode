//! Platform-appropriate text field selection styling and cache invalidation.
//!
//! Text fields use a pastel wash of the OS accent color with un-inverted text ink across all
//! platforms (AppKit's `NSColor.selectedTextBackgroundColor` on macOS, 30% of the live OS accent
//! on Windows, Linux, and web), a theme-neutral wash when unfocused, and high-contrast
//! `bg_accent` + `text-text-contrast` in the system high-contrast theme.

use std::sync::{Arc, Mutex};

use rune::Color;

use crate::palette::Pal;

/// Cache key component for the active text selection highlight: the raw RGBA bits of the live OS
/// highlight/accent color so changing system accent settings invalidates cached palettes
/// immediately on every platform.
pub(crate) type SelectionKey = [u32; 4];

/// Snapshot of the platform text selection highlight captured once per palette lookup so the
/// cache key and built [`Pal`] always observe the exact same highlight color.
#[derive(Clone, Copy)]
pub(crate) struct ActiveSelection(Color);

/// Raw platform selection highlight before theme blending.
fn raw_selection(dark: bool) -> Color {
    #[cfg(target_os = "macos")]
    {
        rune::system_accent().selection(dark)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let c = rune::system_accent().accent(dark);
        Color { a: c.a * 0.3, ..c }
    }
}

/// Raw RGBA bit key for a selection highlight color.
fn color_key(c: Color) -> SelectionKey {
    [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()]
}

/// Raw RGBA bit key for the live platform selection highlight.
fn selection_key(dark: bool) -> SelectionKey {
    color_key(raw_selection(dark))
}

/// Captures the active platform selection highlight once for `dark`.
pub(crate) fn capture(dark: bool) -> ActiveSelection {
    ActiveSelection(raw_selection(dark))
}

impl ActiveSelection {
    pub(crate) fn key(self) -> SelectionKey {
        color_key(self.0)
    }
}

/// Whether `key` still matches the active platform selection highlight for `dark`.
pub(crate) fn is_current_selection(key: SelectionKey, dark: bool) -> bool {
    key == selection_key(dark)
}

/// Selection style for text fields (`Pal::field_selection`).
///
/// Uses `contrast` (`bg_accent` + `text-text-contrast`) in the high-contrast theme; otherwise uses
/// a pastel wash of the OS selection/accent color with un-inverted text ink (`active_ink: None`)
/// and a theme-neutral wash when unfocused (`inactive_ink: None`).
pub(crate) fn field_selection(
    dark: bool,
    active: ActiveSelection,
    contrast: Option<(Color, Color)>,
    alpha: impl Fn(Color, f32) -> Color,
) -> rune::SelectionStyle {
    if let Some((hi_bg, hi_fg)) = contrast {
        return rune::SelectionStyle::new(hi_bg).ink(hi_fg).inactive(hi_bg, Some(hi_fg));
    }
    let raw = active.0;
    let hi = if raw.a < 1.0 { alpha(Color { a: 1.0, ..raw }, raw.a) } else { raw };
    let inactive = if dark { alpha(Color::WHITE, 40.0 / 255.0) } else { alpha(Color::BLACK, 35.0 / 255.0) };
    rune::SelectionStyle::new(hi).inactive(inactive, None)
}

/// Cache slot for one default-theme [`Pal`] entry paired with its [`SelectionKey`] so runtime OS
/// accent or highlight changes (or an early read before `system_accent()` initializes) rebuild
/// the slot instead of freezing a stale highlight.
pub(crate) struct PalSlot(Mutex<Option<(SelectionKey, Arc<Pal>)>>);

impl PalSlot {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(None))
    }

    pub(crate) fn get_or_build(
        &self,
        dark: bool,
        active: ActiveSelection,
        build: impl FnOnce(ActiveSelection) -> Pal,
    ) -> Arc<Pal> {
        let key = active.key();
        {
            let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((cached_key, pal)) = guard.as_ref()
                && *cached_key == key
            {
                return Arc::clone(pal);
            }
        }
        let built = Arc::new(build(active));
        if is_current_selection(key, dark) {
            let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((cached_key, pal)) = guard.as_ref()
                && *cached_key == key
            {
                return Arc::clone(pal);
            }
            *guard = Some((key, Arc::clone(&built)));
        }
        built
    }

    pub(crate) fn is_populated(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }
}
