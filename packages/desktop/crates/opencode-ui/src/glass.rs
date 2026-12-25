//! Scoped translucent frosted HUD glass surface overrides for Focus Mode.
//!
//! Uses a thread-local RAII guard (matching [`crate::style::RenderTierGuard`] and
//! [`crate::field_selection::PalGuard`]) so `Pal` and `App` stay zero-cost outside the scope,
//! and constructs [`BackdropBlur`] lazily only when an active frosted surface is rendered.

use std::cell::Cell;

use rune::{BackdropBlur, Color, El, Shadow};

use crate::palette::{Pal, flat};

/// Floating HUD surface material in Focus Mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HudSurface {
    #[default]
    Solid,
    /// Adaptive vibrant frosted glass: brightens/darkens and saturates the backdrop before a
    /// translucent tint, tiered by surface size, with a dual specular rim.
    Frosted,
}

/// Visual thickness tier (larger surfaces read slightly thicker with deeper elevation).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GlassTier {
    Pill,
    Composer,
    Popover,
    /// Denser, near-opaque HUD surface for scannable picker/toolbar menus (model picker, `+` menu).
    Menu,
}

/// Active thread-local glass scope captured during a single render pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct GlassScope {
    pub surface: HudSurface,
    /// Whether the underlying browser content (or panel when non-browser) is dark.
    pub page_dark: bool,
    /// True when Reduce Transparency, forced high contrast, or settled software rendering is on.
    pub fallback_solid: bool,
    /// True for dense picker/toolbar menus that should use [`GlassTier::Menu`] instead of `Popover`.
    pub dense: bool,
}

impl GlassScope {
    pub const fn is_glass(self) -> bool {
        matches!(self.surface, HudSurface::Frosted)
    }

    /// Compact memo-hash stamp (`0` whenever `HudSurface::Solid`).
    pub const fn stamp(self) -> u8 {
        if !self.is_glass() {
            return 0;
        }
        1 | ((self.page_dark as u8) << 1)
            | ((self.fallback_solid as u8) << 2)
            | ((self.dense as u8) << 3)
    }
}

thread_local! {
    static SCOPE: Cell<GlassScope> = const { Cell::new(GlassScope { surface: HudSurface::Solid, page_dark: false, fallback_solid: false, dense: false }) };
}

/// Restores the previous [`GlassScope`] when dropped.
#[must_use]
pub struct GlassGuard(GlassScope);

impl Drop for GlassGuard {
    fn drop(&mut self) {
        SCOPE.set(self.0);
    }
}

/// Activates `scope` for the remainder of the current lexical block.
pub fn enter(scope: GlassScope) -> GlassGuard {
    GlassGuard(SCOPE.replace(scope))
}

#[inline]
pub fn is_active() -> bool {
    SCOPE.get().is_glass()
}

#[inline]
pub fn stamp() -> u8 {
    SCOPE.get().stamp()
}

/// Popover tier for `surface_shell`: [`GlassTier::Menu`] inside dense picker scopes, else `Popover`.
#[inline]
pub fn popover_tier() -> GlassTier {
    if SCOPE.get().dense { GlassTier::Menu } else { GlassTier::Popover }
}

fn srgb(hex: &str, alpha: f32) -> Color {
    rune::color::hex(hex).unwrap_or(Color::BLACK).alpha(alpha)
}

fn sh(y: f32, blur: f32, spread: f32, inset: bool, color: Color) -> Shadow {
    Shadow { x: 0.0, y, blur, spread, inset, color }
}

/// Surface fill tint for `(scope, tier)`.
pub fn tint(scope: GlassScope, tier: GlassTier) -> Color {
    if !scope.is_glass() {
        return Color::TRANSPARENT;
    }
    if scope.fallback_solid {
        return if scope.page_dark { srgb("#1c1c20", 0.94) } else { srgb("#ffffff", 0.94) };
    }
    match (scope.page_dark, tier) {
        (false, GlassTier::Pill) => srgb("#ffffff", 0.72),
        (false, GlassTier::Composer) => srgb("#ffffff", 0.76),
        (false, GlassTier::Popover) => srgb("#ffffff", 0.80),
        (false, GlassTier::Menu) => srgb("#ffffff", 0.95),
        (true, GlassTier::Pill) => srgb("#18181c", 0.52),
        (true, GlassTier::Composer) => srgb("#18181c", 0.58),
        (true, GlassTier::Popover) => srgb("#18181c", 0.64),
        (true, GlassTier::Menu) => srgb("#18181c", 0.93),
    }
}

fn blur_for(scope: GlassScope, tier: GlassTier) -> Option<BackdropBlur> {
    if !scope.is_glass() || scope.fallback_solid {
        return None;
    }
    let (sigma, sat, br, ct): (f32, f32, f32, f32) = match (scope.page_dark, tier) {
        (false, GlassTier::Pill) => (18.0, 1.80, 1.02, 1.0),
        (false, GlassTier::Composer) => (24.0, 1.80, 1.02, 1.0),
        (false, GlassTier::Popover) => (30.0, 1.75, 1.02, 1.0),
        (false, GlassTier::Menu) => (16.0, 1.35, 1.01, 1.0),
        (true, GlassTier::Pill) => (18.0, 2.20, 1.22, 1.10),
        (true, GlassTier::Composer) => (24.0, 2.20, 1.22, 1.10),
        (true, GlassTier::Popover) => (30.0, 2.10, 1.18, 1.08),
        (true, GlassTier::Menu) => (16.0, 1.60, 1.08, 1.04),
    };
    let mut b = BackdropBlur::new(sigma).saturate(sat);
    if (br - 1.0).abs() > 1e-3 {
        b = b.brightness(br);
    }
    if (ct - 1.0).abs() > 1e-3 {
        b = b.contrast(ct);
    }
    Some(b)
}

/// Applies the active frosted material's blur, tint fill, and specular rim to `el`.
/// Returns `el` unchanged when no glass scope is active.
pub fn apply(el: El, tier: GlassTier) -> El {
    let scope = SCOPE.get();
    if !scope.is_glass() {
        return el;
    }
    let mut out = el.fill(tint(scope, tier));
    if let Some(blur) = blur_for(scope, tier) {
        out = out.backdrop_blur(blur);
    }
    let soft = crate::style::settled_software();
    let add_drop = |e: El, y: f32, blur: f32, a: f32| {
        if soft { e } else { e.box_shadow(sh(y, blur, 0.0, false, Color::BLACK.alpha(a))) }
    };
    if !scope.page_dark {
        out = match tier {
            GlassTier::Pill => add_drop(add_drop(out, 2.0, 6.0, 0.05), 1.0, 2.0, 0.06),
            GlassTier::Composer => add_drop(add_drop(out, 6.0, 16.0, 0.06), 1.0, 3.0, 0.08),
            GlassTier::Popover | GlassTier::Menu => add_drop(add_drop(out, 8.0, 20.0, 0.08), 2.0, 6.0, 0.08),
        };
        return out
            .box_shadow(sh(0.0, 0.0, 0.5, false, Color::BLACK.alpha(0.12)))
            .box_shadow(sh(1.0, 0.0, 0.0, true, Color::WHITE.alpha(0.85)));
    }
    out = match tier {
        GlassTier::Pill => add_drop(out, 4.0, 12.0, 0.22),
        GlassTier::Composer => add_drop(add_drop(out, 10.0, 28.0, 0.28), 2.0, 6.0, 0.18),
        GlassTier::Popover | GlassTier::Menu => add_drop(add_drop(out, 14.0, 36.0, 0.34), 3.0, 8.0, 0.20),
    };
    // Dual rim: crisp outer dark hairline + inner perimeter + bright top specular edge.
    out.box_shadow(sh(0.0, 0.0, 0.5, false, Color::BLACK.alpha(0.45)))
        .box_shadow(sh(0.0, 0.0, 0.5, true, Color::WHITE.alpha(0.14)))
        .box_shadow(sh(1.0, 0.0, 0.0, true, Color::WHITE.alpha(0.30)))
}

/// Convenience helper applying [`GlassTier::Menu`] (near-opaque frosted menu styling).
pub fn apply_menu(el: El) -> El {
    apply(el, GlassTier::Menu)
}

/// Derives a frosted foreground palette matching `scope.page_dark` from `base` (pass `pal(true)`
/// when `scope.page_dark`, else `pal(false)`) with translucent inner washes so nested controls let
/// backdrop color shine through instead of punching opaque holes.
pub fn palette(base: &Pal, scope: GlassScope) -> Pal {
    if !scope.is_glass() {
        return *base;
    }
    let mut p = *base;
    let base_tint = tint(scope, if scope.dense { GlassTier::Menu } else { GlassTier::Composer });
    p.bg_base = base_tint;
    p.layer1 = base_tint;
    p.layer3 = if scope.page_dark { Color::WHITE.alpha(0.22) } else { Color::BLACK.alpha(0.11) };
    if !scope.page_dark {
        p.hover = Color::BLACK.alpha(0.05);
        p.pressed = Color::BLACK.alpha(0.09);
        p.row_active = Color::BLACK.alpha(0.07);
        p.layer2 = Color::BLACK.alpha(0.07);
        p.border = Color::BLACK.alpha(0.12);
        p.border_muted = Color::BLACK.alpha(0.08);
        p.q.border_strong = Color::BLACK.alpha(0.20);
        p.q.neutral = Color::BLACK.alpha(0.05);
        p.q.neutral_ring = Color::BLACK.alpha(0.14);
        p.code_bg = Color::BLACK.alpha(0.05);
        p.inline_code_bg = Color::BLACK.alpha(0.06);
        return p;
    }
    p.border = Color::WHITE.alpha(0.16);
    p.border_muted = Color::WHITE.alpha(0.12);
    p.q.border_strong = Color::WHITE.alpha(0.28);
    p.q.submit = srgb("#f4f4f5", 1.0);
    p.q.submit_text = srgb("#141416", 1.0);
    p.q.neutral = Color::WHITE.alpha(0.12);
    p.q.neutral_ring = Color::WHITE.alpha(0.24);
    p.code_bg = Color::BLACK.alpha(0.26);
    p.inline_code_bg = Color::WHITE.alpha(0.14);
    p.text = Color::WHITE.alpha(0.96);
    p.muted = Color::WHITE.alpha(0.72);
    p.faint = Color::WHITE.alpha(0.52);
    p.icon = Color::WHITE.alpha(0.92);
    p.icon_muted = Color::WHITE.alpha(0.72);
    p.icon_faint = Color::WHITE.alpha(0.48);
    p.hover = Color::WHITE.alpha(0.11);
    p.pressed = Color::WHITE.alpha(0.18);
    p.row_active = Color::WHITE.alpha(0.16);
    p.layer2 = Color::WHITE.alpha(0.16);
    p.diff.add_text = srgb("#7ae595", 1.0);
    p.diff.del_text = srgb("#ff8480", 1.0);
    p
}

/// Blends a neutral overlay fill while preserving translucency inside a glass scope.
pub fn row_fill_picked_active(p: &Pal) -> Color {
    if is_active() { p.pressed } else { flat(p.hover, p.layer2) }
}
