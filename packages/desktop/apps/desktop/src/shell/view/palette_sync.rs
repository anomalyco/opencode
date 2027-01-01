//! Per-window palette, contrast, readability, accessibility, and `RenderTier` thread-local sync
//! shared between `view::app` and isolated `RetainedRegion` builders.

use rune::Cx;

use crate::App;
use crate::palette::{Pal, pal};

/// Active shared palette paired with RAII guards restoring the thread-local `RenderTier` and
/// (for isolated `RetainedRegion` splices) the prior thread-local `a11y_active` flag.
#[must_use]
pub(crate) struct WindowPalette {
    pal: std::sync::Arc<Pal>,
    _render_tier: opencode_ui::style::RenderTierGuard,
    _system_accent: opencode_ui::SystemAccentGuard,
    _pal_scope: crate::palette::PalGuard,
    prev_a11y_active: Option<bool>,
}

impl Drop for WindowPalette {
    fn drop(&mut self) {
        if let Some(prev) = self.prev_a11y_active {
            opencode_ui::style::set_a11y_active(prev);
        }
    }
}

impl WindowPalette {
    /// Retained-safe counterpart to [`sync_window_palette`]: syncs per-window DPI, theme,
    /// contrast, readability, reduced motion, `RenderTier`, and this window's latched
    /// `a11y_active` flag without calling `cx.a11y_active()`, so isolated `RetainedRegion`
    /// splices stay window-isolated in multi-window runs and never trip
    /// `RetainedFallbackReason::WindowSettingsChanged`.
    pub(crate) fn sync_retained(s: &App, cx: &Cx<App>) -> Self {
        sync_retained_window_palette(s, cx)
    }
}

impl std::ops::Deref for WindowPalette {
    type Target = Pal;
    #[inline]
    fn deref(&self) -> &Pal { &self.pal }
}

/// Syncs per-window DPI, active theme, system contrast, readability, and accessibility
/// thread-locals for `cx` in root `view::app()`, latching this window's `a11y_active` flag for
/// subsequent isolated `RetainedRegion` splices, and returns the active shared palette with a
/// scoped `RenderTierGuard`.
pub(crate) fn sync_window_palette(s: &App, cx: &Cx<App>) -> WindowPalette {
    let a11y_active = cx.a11y_active();
    // Subscribe the root view so OS screen-reader toggles (e.g. `SPI_GETSCREENREADER`) trigger a
    // redraw immediately and let `speech::poll` refresh `speech::screen_reader`.
    let _ = cx.system_screen_reader();
    if let Some(slot) = s.kernel.slots.try_untracked(&crate::shell::perf::PERF) {
        slot.a11y_active.set(a11y_active);
    }
    opencode_ui::style::set_a11y_active(a11y_active);
    sync_window_palette_inner(s, cx, None)
}

/// Syncs per-window DPI, active theme, system contrast, readability, and this window's latched
/// `a11y_active` thread-local for `cx` inside isolated `RetainedRegion` builders without reading
/// `cx.a11y_active()` (which marks `a11y_read` and forces
/// `RetainedFallbackReason::WindowSettingsChanged`). Restores the prior thread-local
/// `a11y_active` value on drop so cross-window splices cannot leak accessibility state.
pub(crate) fn sync_retained_window_palette(s: &App, cx: &Cx<App>) -> WindowPalette {
    let prev_a11y = opencode_ui::style::a11y_active();
    let window_a11y = s
        .kernel
        .slots
        .try_untracked(&crate::shell::perf::PERF)
        .map_or(prev_a11y, |slot| slot.a11y_active.get());
    opencode_ui::style::set_a11y_active(window_a11y);
    sync_window_palette_inner(s, cx, Some(prev_a11y))
}

fn sync_window_palette_inner(
    s: &App,
    cx: &Cx<App>,
    prev_a11y_active: Option<bool>,
) -> WindowPalette {
    session_view::scroller::set_device_scale(cx.env().scale);
    opencode_ui::keycap::set_scale(cx.env().scale);
    // A system contrast theme paints the app in its colours alone, whatever theme is picked.
    match cx.system_contrast() {
        Some(c) => crate::themes::set_active(crate::themes::contrast(&c)),
        None => crate::themes::set_active(s.effective_theme_id()),
    }
    // macOS's Increase Contrast keeps the theme and draws its highlights as edges.
    crate::themes::set_raised_contrast(cx.system_increased_contrast());
    let dilated = matches!(s.settings.text_renderer.mode(), Some(rune::FontSmoothing::On | rune::FontSmoothing::Windfoil));
    opencode_ui::readability::set_frame(s.settings.readability(), dilated);
    opencode_ui::odometer::set_reduced_motion(s.effective_reduced_motion(cx.system_reduced_motion()));
    let _render_tier = opencode_ui::style::enter_render_tier(cx.render_tier());
    let _system_accent = opencode_ui::enter_system_accent(cx.core.system_accent);
    let resolved = pal(s.dark(cx));
    let _pal_scope = crate::palette::enter(&resolved);
    WindowPalette { pal: resolved, _render_tier, _system_accent, _pal_scope, prev_a11y_active }
}
