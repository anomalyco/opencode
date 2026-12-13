//! Platform-appropriate text field selection styling and cache invalidation.
//!
//! macOS text fields follow AppKit's `NSColor.selectedTextBackgroundColor` (read live by
//! `rune::system_accent()` and updated on `NSSystemColorsDidChangeNotification`) with un-inverted
//! text ink, and a subtle neutral highlight when unfocused. Windows, Linux, and web keep
//! Chromium's selection style.

use std::sync::Arc;

use rune::Color;

use crate::palette::Pal;

/// Cache key component for the active text selection highlight: on macOS, the raw RGBA bits of
/// `NSColor.selectedTextBackgroundColor` so changing System Settings › Appearance › Highlight
/// color invalidates cached palettes immediately; zero-sized elsewhere.
#[cfg(target_os = "macos")]
pub(crate) type SelectionKey = [u32; 4];

#[cfg(not(target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SelectionKey;

/// Snapshot of the platform text selection highlight captured once per palette lookup so the
/// cache key and built [`Pal`] always observe the exact same highlight color.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy)]
pub(crate) struct ActiveSelection(Color);

#[cfg(not(target_os = "macos"))]
#[derive(Clone, Copy)]
pub(crate) struct ActiveSelection;

/// Raw RGBA bit key for a macOS selection highlight color.
#[cfg(target_os = "macos")]
fn color_key(c: Color) -> [u32; 4] {
    [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()]
}

/// Raw RGBA bit key for macOS's live `selectedTextBackgroundColor`.
#[cfg(target_os = "macos")]
pub(crate) fn selection_key(dark: bool) -> [u32; 4] {
    color_key(rune::system_accent().selection(dark))
}

/// Captures the active platform selection highlight once for `dark`.
#[cfg(target_os = "macos")]
pub(crate) fn capture(dark: bool) -> ActiveSelection {
    ActiveSelection(rune::system_accent().selection(dark))
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn capture(_dark: bool) -> ActiveSelection {
    ActiveSelection
}

#[cfg(target_os = "macos")]
impl ActiveSelection {
    pub(crate) fn key(self) -> SelectionKey {
        color_key(self.0)
    }
}

#[cfg(not(target_os = "macos"))]
impl ActiveSelection {
    pub(crate) fn key(self) -> SelectionKey {
        SelectionKey
    }
}

/// Whether `key` still matches the active platform selection highlight for `dark`.
#[cfg(target_os = "macos")]
pub(crate) fn is_current_selection(key: SelectionKey, dark: bool) -> bool {
    key == selection_key(dark)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn is_current_selection(_key: SelectionKey, _dark: bool) -> bool {
    true
}

/// Selection style for text fields (`Pal::field_selection`).
///
/// On macOS, uses the captured `NSColor.selectedTextBackgroundColor` (`#b3d7ff` light / `#3f638b`
/// dark by default, following System Settings › Appearance › Highlight color) with un-inverted text
/// ink (`active_ink: None`), and a subtle neutral wash when unfocused (`inactive_ink: None`).
/// On Windows, Linux, and `wasm32`, keeps Chromium's default selection style.
#[cfg(target_os = "macos")]
pub(crate) fn field_selection(
    dark: bool,
    active: ActiveSelection,
    text: Color,
    alpha: impl Fn(Color, f32) -> Color,
) -> rune::SelectionStyle {
    let inactive = alpha(text, if dark { 0.16 } else { 0.12 });
    rune::SelectionStyle::new(active.0).inactive(inactive, None)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn field_selection(
    _dark: bool,
    _active: ActiveSelection,
    _text: Color,
    _alpha: impl Fn(Color, f32) -> Color,
) -> rune::SelectionStyle {
    rune::SelectionStyle::chromium()
}

/// Cache slot for one default-theme [`Pal`] entry (plain [`std::sync::OnceLock`] off macOS).
#[cfg(not(target_os = "macos"))]
pub(crate) struct PalSlot(std::sync::OnceLock<Arc<Pal>>);

#[cfg(not(target_os = "macos"))]
impl PalSlot {
    pub(crate) const fn new() -> Self {
        Self(std::sync::OnceLock::new())
    }

    pub(crate) fn get_or_build(
        &self,
        _dark: bool,
        active: ActiveSelection,
        build: impl FnOnce(ActiveSelection) -> Pal,
    ) -> Arc<Pal> {
        Arc::clone(self.0.get_or_init(|| Arc::new(build(active))))
    }

    pub(crate) fn is_populated(&self) -> bool {
        self.0.get().is_some()
    }
}

/// Cache slot for one default-theme [`Pal`] entry paired with its [`selection_key`] on macOS so
/// runtime Highlight color changes (or an early read before `system_accent()` initializes)
/// rebuild the slot instead of freezing a stale highlight.
#[cfg(target_os = "macos")]
pub(crate) struct PalSlot(std::sync::Mutex<Option<(SelectionKey, Arc<Pal>)>>);

#[cfg(target_os = "macos")]
impl PalSlot {
    pub(crate) const fn new() -> Self {
        Self(std::sync::Mutex::new(None))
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
